use crate::{
    Link, PROTOBUF, log_sqlite, now_ms, protobuf_reply, read_bounded, retry_delay_ms,
    spool::{Delivery, Queued},
};
use iot_contracts::telemetry::{
    TelemetryBatch, TelemetryBatchEntry, TelemetryBatchResponse, telemetry_batch_result::Outcome,
};
use prost::Message;
use reqwest::{Method, StatusCode, header};
use std::{collections::HashSet, sync::atomic::Ordering::Relaxed, time::Duration};

const MAX_REQUEST: usize = 1_100_000;
const MAX_RESPONSE: usize = 128_000;

pub async fn run(link: Link) {
    let tenant = link.scope.tenant;
    let mut interval = tokio::time::interval(Duration::from_millis(60));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut limit = 250;
    let mut prefer_replay = false;
    let mut backoff_ms = 1_000;
    let mut next_attempt = 0;
    loop {
        interval.tick().await;
        let now = now_ms();
        if now < next_attempt || link.cache.borrow().is_none() {
            continue;
        }
        let batch = link
            .spool
            .lock()
            .await
            .next(tenant, now, limit, prefer_replay)
            .await;
        let events = match batch {
            Ok(events) => events,
            Err(error) => {
                log_sqlite("select for replay", tenant, &error);
                next_attempt = now.saturating_add(1_000);
                continue;
            }
        };
        if events.is_empty()
            || (events.len() < limit as usize
                && events
                    .iter()
                    .all(|event| event.received_ms > now.saturating_sub(1_000)))
        {
            continue;
        }
        prefer_replay = !prefer_replay;
        let response = upload(&link, &events).await;
        let outcomes = match &response {
            Upload::Accepted(response) => dispositions(response, &events),
            Upload::TooLarge if events.len() > 1 => {
                limit = limit.min((events.len() / 2) as i64);
                continue;
            }
            Upload::TooLarge => Some(vec![Delivery {
                id: events[0].id,
                rejection: Some("batch-entry-too-large"),
            }]),
            Upload::Retry => None,
        };
        let mut spool = link.spool.lock().await;
        if let Some(outcomes) = outcomes {
            match spool.finish(tenant, &outcomes).await {
                Ok(()) => {
                    backoff_ms = 1_000;
                    continue;
                }
                Err(error) => log_sqlite("confirm delivery", tenant, &error),
            }
        }
        if let Err(error) = spool.retry(tenant, &events, now_ms()).await {
            log_sqlite("schedule replay", tenant, &error);
        }
        drop(spool);
        link.scope.health.delivery_retries.fetch_add(1, Relaxed);
        if backoff_ms == 1_000 {
            eprintln!("Gateway batch delivery deferred for tenant {tenant}");
        }
        next_attempt = now_ms().saturating_add(retry_delay_ms(tenant, backoff_ms) as i64);
        backoff_ms = (backoff_ms * 2).min(30_000);
    }
}

enum Upload {
    Accepted(TelemetryBatchResponse),
    TooLarge,
    Retry,
}

async fn upload(link: &Link, events: &[Queued]) -> Upload {
    let body = TelemetryBatch {
        entries: events
            .iter()
            .map(|event| TelemetryBatchEntry {
                correlation_id: event.id.to_string(),
                tenant_id: link.scope.tenant.to_owned(),
                device_id: event.device.clone(),
                sensor_id: event.sensor.clone(),
                payload: event.payload.clone(),
                gateway_received_at_ms: event.received_ms,
            })
            .collect(),
    }
    .encode_to_vec();
    if body.len() > MAX_REQUEST {
        return Upload::TooLarge;
    }
    let response = link
        .request(Method::POST, "/internal/v1/telemetry/batches")
        .header(header::CONTENT_TYPE, PROTOBUF)
        .header(header::ACCEPT, PROTOBUF)
        .body(body)
        .send()
        .await;
    let Ok(response) = response else {
        return Upload::Retry;
    };
    if response.status() == StatusCode::PAYLOAD_TOO_LARGE {
        return Upload::TooLarge;
    }
    if response.status() != StatusCode::OK || !protobuf_reply(&response) {
        return Upload::Retry;
    }
    let Some(bytes) = read_bounded(response, MAX_RESPONSE).await else {
        return Upload::Retry;
    };
    TelemetryBatchResponse::decode(bytes.as_slice()).map_or(Upload::Retry, Upload::Accepted)
}

fn dispositions<'a>(
    response: &'a TelemetryBatchResponse,
    events: &[Queued],
) -> Option<Vec<Delivery<'a>>> {
    let mut outstanding: HashSet<_> = events.iter().map(|event| event.id).collect();
    let mut validated = Vec::with_capacity(events.len());
    for result in &response.results {
        let id = result.correlation_id.parse::<i64>().ok()?;
        if result.correlation_id != id.to_string() || !outstanding.remove(&id) {
            return None;
        }
        let rejection = match result.outcome() {
            Outcome::Committed | Outcome::Duplicate => None,
            Outcome::Rejected => Some(valid_reason(&result.reason_code)),
            _ => return None,
        };
        validated.push(Delivery { id, rejection });
    }
    outstanding.is_empty().then_some(validated)
}

fn valid_reason(reason: &str) -> &str {
    if (1..=64).contains(&reason.len())
        && reason
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    {
        reason
    } else {
        "backend-rejected"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iot_contracts::telemetry::TelemetryBatchResult;

    #[test]
    fn requires_one_terminal_disposition_per_queued_entry() {
        let events = [4, 9].map(|id| Queued {
            id,
            device: String::new(),
            sensor: String::new(),
            payload: Vec::new(),
            received_ms: 0,
            attempts: 0,
        });
        let disposition = |id: i64, outcome: Outcome| TelemetryBatchResult {
            correlation_id: id.to_string(),
            outcome: outcome as i32,
            reason_code: "retention-expired".to_owned(),
        };
        let mut response = TelemetryBatchResponse {
            results: vec![disposition(4, Outcome::Duplicate)],
        };
        assert!(dispositions(&response, &events).is_none());
        response.results.push(disposition(4, Outcome::Committed));
        assert!(dispositions(&response, &events).is_none());
        response.results[1] = disposition(9, Outcome::Rejected);
        let finish = dispositions(&response, &events).expect("complete response");
        assert_eq!(finish[0].rejection, None);
        assert_eq!(finish[1].rejection, Some("retention-expired"));
    }
}
