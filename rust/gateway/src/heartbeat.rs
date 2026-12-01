use crate::{Link, PROTOBUF, mqtt::Received, now_ms};
use iot_contracts::telemetry::{
    SensorHeartbeatBatch, SensorHeartbeatObservation, TelemetryHeartbeat,
};
use prost::Message;
use reqwest::{Method, header};
use std::{collections::HashMap, str, time::Duration};
use tokio::sync::mpsc;

pub async fn run(mut link: Link, mut inbound: mpsc::Receiver<Received>) {
    let mut latest: HashMap<String, SensorHeartbeatObservation> = HashMap::new();
    let mut interval = tokio::time::interval(Duration::from_millis(500));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            frame = inbound.recv() => {
                let Some(frame) = frame else { return };
                if link.cache.has_changed().unwrap_or(false) {
                    latest.clear();
                }
                let snapshot = link.cache.borrow_and_update();
                if let Some(snapshot) = snapshot.as_ref()
                    && let Some(observation) = observe(snapshot, frame)
                {
                    let heartbeat = observation.heartbeat.as_ref().expect("validated heartbeat");
                    let existing = latest.get(&heartbeat.sensor_id);
                    if (existing.is_some() || latest.len() < 250)
                        && existing.and_then(|row| row.heartbeat.as_ref())
                            .is_none_or(|row| row.observed_at_ms < heartbeat.observed_at_ms)
                    {
                        latest.insert(heartbeat.sensor_id.clone(), observation);
                    }
                }
            }
            _ = interval.tick() => {
                if link.cache.has_changed().unwrap_or(false) {
                    latest.clear();
                }
                if latest.is_empty() {
                    continue;
                }
                let body = SensorHeartbeatBatch { observations: latest.drain().map(|(_, row)| row).collect() }.encode_to_vec();
                // A later heartbeat supersedes a lost report, so stale batches aren't retried.
                let _ = link.request(Method::POST, "/internal/v1/sensor-heartbeats")
                    .header(header::CONTENT_TYPE, PROTOBUF).timeout(Duration::from_secs(3))
                    .body(body).send().await;
            }
        }
    }
}

fn observe(
    snapshot: &crate::registry::Snapshot,
    frame: Received,
) -> Option<SensorHeartbeatObservation> {
    if frame.publish.payload.len() > 4096 {
        return None;
    }
    let topic = str::from_utf8(&frame.publish.topic)
        .ok()?
        .strip_suffix("/heartbeat")?;
    let route = snapshot.assignments.get(topic)?;
    let heartbeat = TelemetryHeartbeat::decode(frame.publish.payload.as_ref()).ok()?;
    let now = now_ms();
    (heartbeat.schema_version == 1
        && heartbeat.sensor_id == route.sensor
        && heartbeat.observed_at_ms > now.saturating_sub(15_000)
        && heartbeat.observed_at_ms <= now.saturating_add(120_000))
    .then(|| SensorHeartbeatObservation {
        device_id: route.device.clone(),
        heartbeat: Some(heartbeat),
    })
}
