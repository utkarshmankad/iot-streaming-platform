use crate::{
    SharedSpool, canonical_uuid, now_ms,
    registry::{Assignment, Scope, Snapshot},
    retry_delay_ms,
    spool::{Admission, Reading},
};
use iot_contracts::telemetry::{TelemetryEvent, TelemetryReceipt, telemetry_receipt::Outcome};
use prost::Message;
use reqwest::Url;
use rumqttc::v5::{
    AsyncClient, Event, Incoming, MqttOptions,
    mqttbytes::{
        QoS,
        v5::{Filter, Publish},
    },
};
use sha2::{Digest, Sha256};
use std::{str, sync::Arc, time::Duration};
use tokio::sync::{mpsc, watch};

pub struct Received {
    pub publish: Publish,
    pub received_ms: i64,
}

pub struct Channels {
    pub client: AsyncClient,
    pub acknowledgments: mpsc::Receiver<Received>,
    pub heartbeats: mpsc::Receiver<Received>,
}

pub fn start(
    scope: Arc<Scope>,
    broker: &Url,
    spool: SharedSpool,
    cache: watch::Receiver<Option<Arc<Snapshot>>>,
) -> Channels {
    use std::sync::atomic::Ordering::Relaxed;

    let mut options = MqttOptions::new(
        format!("iot-ingress-{}", scope.mqtt_principal),
        broker.host_str().expect("validated broker host"),
        broker.port().unwrap_or(1883),
    );
    options
        .set_credentials(scope.mqtt_principal, &scope.mqtt_password)
        .set_clean_start(true)
        .set_session_expiry_interval(Some(0))
        .set_connection_timeout(3)
        .set_keep_alive(Duration::from_secs(10))
        .set_max_packet_size(Some(8192));
    let (client, mut connection) = AsyncClient::new(options, 128);
    let (incoming, queue) = mpsc::channel(2048);
    let (acks, acknowledgments) = mpsc::channel(256);
    let (beats, heartbeats) = mpsc::channel(512);
    let subscriber = client.clone();
    let tenant = scope.tenant;
    tokio::spawn(async move {
        let mut retry_ms = 500;
        let mut had_connection = false;
        loop {
            match connection.poll().await {
                Ok(Event::Incoming(Incoming::ConnAck(_))) => {
                    retry_ms = 500;
                    scope.health.mqtt_connected.store(true, Relaxed);
                    if had_connection {
                        scope.health.mqtt_reconnects.fetch_add(1, Relaxed);
                    }
                    had_connection = true;
                    let filters = [
                        ("telemetry", QoS::AtLeastOnce),
                        ("command-ack", QoS::AtLeastOnce),
                        ("heartbeat", QoS::AtMostOnce),
                    ]
                    .map(|(end, qos)| Filter::new(format!("iot/v1/{tenant}/+/+/{end}"), qos));
                    let _ = subscriber.try_subscribe_many(filters);
                }
                Ok(Event::Incoming(Incoming::Publish(publish))) if !publish.retain => {
                    let topic = str::from_utf8(&publish.topic).unwrap_or_default();
                    let target = match (topic.rsplit('/').next(), publish.qos) {
                        (Some("telemetry"), QoS::AtLeastOnce) => &incoming,
                        (Some("command-ack"), QoS::AtLeastOnce) => &acks,
                        (Some("heartbeat"), QoS::AtMostOnce) => &beats,
                        _ => continue,
                    };
                    // The simulator retains the reading until it receives its application receipt.
                    if target
                        .try_send(Received {
                            publish,
                            received_ms: now_ms(),
                        })
                        .is_err()
                    {
                        scope.health.mqtt_overflow.fetch_add(1, Relaxed);
                    }
                }
                Err(_) => {
                    scope.health.mqtt_connected.store(false, Relaxed);
                    tokio::time::sleep(Duration::from_millis(retry_delay_ms(tenant, retry_ms)))
                        .await;
                    retry_ms = (retry_ms * 2).min(30_000);
                }
                _ => {}
            }
        }
    });
    tokio::spawn(ingest(tenant, client.clone(), queue, spool, cache));
    Channels {
        client,
        acknowledgments,
        heartbeats,
    }
}

async fn ingest(
    tenant: &str,
    client: AsyncClient,
    mut incoming: mpsc::Receiver<Received>,
    spool: SharedSpool,
    cache: watch::Receiver<Option<Arc<Snapshot>>>,
) {
    while let Some(first) = incoming.recv().await {
        let mut frames = vec![first];
        // Batch writes so the SD card doesn't have to sync for every individual reading.
        tokio::time::sleep(Duration::from_millis(60)).await;
        while frames.len() < 64 {
            let Ok(received) = incoming.try_recv() else {
                break;
            };
            frames.push(received);
        }
        let snapshot = cache.borrow().clone();
        if let Some(snapshot) = snapshot
            && let Err(error) = admit_batch(tenant, &client, &spool, &snapshot, frames).await
        {
            crate::log_sqlite("ingest", tenant, &error);
        }
    }
}

async fn admit_batch(
    tenant: &str,
    client: &AsyncClient,
    spool: &SharedSpool,
    snapshot: &Snapshot,
    frames: Vec<Received>,
) -> sqlx::Result<()> {
    let mut readings = Vec::with_capacity(frames.len());
    let mut topics = Vec::with_capacity(frames.len());
    let mut spool = spool.lock().await;
    for received in frames {
        let topic = str::from_utf8(&received.publish.topic)
            .ok()
            .and_then(|topic| topic.strip_suffix("/telemetry"));
        let Some((topic, assignment)) =
            topic.and_then(|topic| Some((topic, snapshot.assignments.get(topic)?)))
        else {
            spool.invalid(tenant, "unassigned-topic").await?;
            continue;
        };
        let payload = &received.publish.payload;
        if payload.len() > 4096 {
            spool.invalid(tenant, "payload-too-large").await?;
            continue;
        }
        let Ok(event) = TelemetryEvent::decode(payload.as_ref()) else {
            spool.invalid(tenant, "malformed-protobuf").await?;
            continue;
        };
        let fingerprint = Sha256::digest(payload);
        if let Err(reason) = validate(&event, assignment, received.received_ms) {
            spool.invalid(tenant, reason).await?;
            if canonical_uuid(&event.event_id) {
                receipt(
                    client,
                    topic,
                    &event.event_id,
                    &fingerprint,
                    Outcome::Rejected,
                    reason,
                );
            }
            continue;
        }
        topics.push(topic.to_owned());
        readings.push(Reading {
            device: assignment.device.clone(),
            sensor: event.sensor_id,
            event: event.event_id,
            payload: payload.to_vec(),
            fingerprint: fingerprint.to_vec(),
            received_ms: received.received_ms,
        });
    }
    if readings.is_empty() {
        return Ok(());
    }
    let result = spool.admit(tenant, &readings).await;
    drop(spool);
    match result {
        Ok(admissions) => {
            for ((topic, reading), Admission { outcome, reason }) in
                topics.iter().zip(&readings).zip(admissions)
            {
                receipt(
                    client,
                    topic,
                    &reading.event,
                    &reading.fingerprint,
                    outcome,
                    reason,
                );
            }
            Ok(())
        }
        Err(error) => {
            for (topic, reading) in topics.iter().zip(&readings) {
                receipt(
                    client,
                    topic,
                    &reading.event,
                    &reading.fingerprint,
                    Outcome::Retryable,
                    "spool-unavailable",
                );
            }
            Err(error)
        }
    }
}

fn validate(
    event: &TelemetryEvent,
    route: &Assignment,
    received_ms: i64,
) -> Result<(), &'static str> {
    if event.schema_version != Some(1) {
        return Err("unsupported-schema");
    }
    if event.sensor_id != route.sensor {
        return Err("sensor-mismatch");
    }
    if !canonical_uuid(&event.event_id) {
        return Err("invalid-event-id");
    }
    if event
        .observed_at_ms
        .is_none_or(|ms| ms > received_ms.saturating_add(120_000))
    {
        return Err("invalid-observation-time");
    }
    let value = event
        .value
        .filter(|value| (route.type_range.0..=route.type_range.1).contains(value))
        .ok_or("invalid-reading")?;
    if !(route.registry_range.0..=route.registry_range.1).contains(&value) {
        return Err("registry-reading-range");
    }
    Ok(())
}

fn receipt(
    client: &AsyncClient,
    topic: &str,
    event: &str,
    hash: &[u8],
    outcome: Outcome,
    reason: &str,
) {
    let message = TelemetryReceipt {
        schema_version: 1,
        event_id: event.to_owned(),
        fingerprint: hash.to_vec(),
        outcome: outcome as i32,
        reason_code: reason.to_owned(),
    };
    let _ = client.try_publish(
        format!("{topic}/receipt"),
        QoS::AtLeastOnce,
        false,
        message.encode_to_vec(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_presence_identity_and_registry_limits() {
        let route = Assignment {
            device: "00000000-0000-4000-8000-000000000001".to_owned(),
            sensor: "00000000-0000-4000-8000-000000000002".to_owned(),
            type_range: (0.0, 100.0),
            registry_range: (0.0, 25.0),
        };
        let mut event = TelemetryEvent {
            schema_version: Some(1),
            sensor_id: route.sensor.clone(),
            event_id: "00000000-0000-4000-8000-000000000003".to_owned(),
            observed_at_ms: Some(40),
            value: Some(0.0),
        };
        assert_eq!(validate(&event, &route, 40), Ok(()));
        event.value = None;
        assert_eq!(validate(&event, &route, 40), Err("invalid-reading"));
        event.value = Some(26.0);
        assert_eq!(validate(&event, &route, 40), Err("registry-reading-range"));
        event.schema_version = None;
        assert_eq!(validate(&event, &route, 40), Err("unsupported-schema"));
    }
}
