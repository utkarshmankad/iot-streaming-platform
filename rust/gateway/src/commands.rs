use crate::{Link, PROTOBUF, canonical_uuid, mqtt::Received, now_ms, read_bounded};
use iot_contracts::control::{PendingCommands, SamplingAcknowledgment};
use prost::Message;
use reqwest::{Method, StatusCode, header};
use rumqttc::v5::{AsyncClient, mqttbytes::QoS};
use std::{str, time::Duration};
use tokio::sync::mpsc;

const POLL_INTERVAL: Duration = Duration::from_millis(500);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(4);

pub fn start(link: Link, mqtt: AsyncClient, inbound: mpsc::Receiver<Received>) {
    tokio::spawn(buffer_acks(link.clone(), inbound));
    tokio::spawn(send_acks(link.clone()));
    tokio::spawn(poll(link, mqtt));
}

async fn buffer_acks(link: Link, mut inbound: mpsc::Receiver<Received>) {
    while let Some(received) = inbound.recv().await {
        if received.publish.payload.len() > 4096 {
            continue;
        }
        let Ok(ack) = SamplingAcknowledgment::decode(received.publish.payload.as_ref()) else {
            continue;
        };
        let topic = str::from_utf8(&received.publish.topic)
            .ok()
            .and_then(|topic| topic.strip_suffix("/command-ack"));
        let assigned = link.cache.borrow().as_ref().is_some_and(|snapshot| {
            topic
                .and_then(|topic| snapshot.assignments.get(topic))
                .is_some_and(|route| route.sensor == ack.sensor_id)
        });
        if assigned
            && ack.schema_version == 1
            && (1..=i64::MAX as u64).contains(&ack.version)
            && canonical_uuid(&ack.command_id)
            && ack.enabled.is_some()
            && ack.applied_at_ms > 0
            && let Err(error) = link
                .spool
                .lock()
                .await
                .queue_ack(
                    link.scope.tenant,
                    &ack.command_id,
                    &received.publish.payload,
                )
                .await
        {
            crate::log_sqlite("acknowledgment write", link.scope.tenant, &error);
        }
    }
}

async fn send_acks(link: Link) {
    let mut interval = tokio::time::interval(Duration::from_millis(60));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        if link.cache.borrow().is_none() {
            continue;
        }
        let next = link.spool.lock().await.next_ack(link.scope.tenant).await;
        let ack = match next {
            Ok(Some(ack)) => ack,
            Ok(None) => continue,
            Err(error) => {
                crate::log_sqlite("acknowledgment read", link.scope.tenant, &error);
                tokio::time::sleep(POLL_INTERVAL).await;
                continue;
            }
        };
        if !canonical_uuid(&ack.command) {
            eprintln!(
                "Gateway found an invalid queued command ID for tenant {}",
                link.scope.tenant
            );
            tokio::time::sleep(POLL_INTERVAL).await;
            continue;
        }
        let path = format!("/internal/v1/commands/{}/ack", ack.command);
        let sent = link
            .request(Method::POST, &path)
            .timeout(REQUEST_TIMEOUT)
            .header(header::CONTENT_TYPE, PROTOBUF)
            .body(ack.payload)
            .send()
            .await;
        if sent.is_ok_and(|response| {
            matches!(
                response.status(),
                StatusCode::NO_CONTENT
                    | StatusCode::BAD_REQUEST
                    | StatusCode::NOT_FOUND
                    | StatusCode::CONFLICT
            )
        }) {
            match link
                .spool
                .lock()
                .await
                .finish_ack(link.scope.tenant, &ack.command)
                .await
            {
                Ok(()) => continue,
                Err(error) => {
                    crate::log_sqlite("acknowledgment cleanup", link.scope.tenant, &error)
                }
            }
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

async fn poll(link: Link, mqtt: AsyncClient) {
    let mut interval = tokio::time::interval(POLL_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        if link.cache.borrow().is_none() {
            continue;
        }
        let request = link
            .request(Method::GET, "/internal/v1/commands/pending")
            .header(header::ACCEPT, PROTOBUF)
            .timeout(REQUEST_TIMEOUT);
        let Ok(response) = request.send().await else {
            continue;
        };
        if response.status() != StatusCode::OK || !crate::protobuf_reply(&response) {
            continue;
        }
        let Some(body) = read_bounded(response, 128_000).await else {
            continue;
        };
        let Ok(page) = PendingCommands::decode(body.as_slice()) else {
            continue;
        };
        if page.commands.len() > 100 {
            continue;
        }
        let snapshot = link.cache.borrow();
        let Some(snapshot) = snapshot.as_ref() else {
            continue;
        };
        for entry in page.commands {
            let Some(command) = entry.command else {
                continue;
            };
            let prefix = format!(
                "iot/v1/{}/{}/{}",
                link.scope.tenant, entry.device_id, command.sensor_id
            );
            if command.schema_version == 1
                && (1..=i64::MAX as u64).contains(&command.version)
                && canonical_uuid(&command.command_id)
                && command.enabled.is_some()
                && command.expires_at_ms > now_ms()
                && snapshot.assignments.contains_key(&prefix)
            {
                let _ = mqtt.try_publish(
                    format!("{prefix}/command"),
                    QoS::AtLeastOnce,
                    false,
                    command.encode_to_vec(),
                );
            }
        }
    }
}
