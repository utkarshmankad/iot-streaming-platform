use crate::{SharedSpool, now_ms, registry::Scope};
use axum::{
    extract::State,
    http::{StatusCode, header},
    response::IntoResponse,
};
use std::{
    fmt::Write,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering::Relaxed},
    },
    time::Instant,
};

#[derive(Default)]
pub struct ChannelHealth {
    pub registry_contact_ms: AtomicI64,
    pub mqtt_connected: AtomicBool,
    pub mqtt_reconnects: AtomicU64,
    pub mqtt_overflow: AtomicU64,
    pub delivery_retries: AtomicU64,
}

#[derive(Clone)]
pub struct Metrics {
    spool: SharedSpool,
    spool_path: PathBuf,
    scopes: [Arc<Scope>; 2],
    started: Instant,
}

impl Metrics {
    pub fn new(spool: SharedSpool, spool_path: PathBuf, scopes: [Arc<Scope>; 2]) -> Self {
        Self {
            spool,
            spool_path,
            scopes,
            started: Instant::now(),
        }
    }
}

pub async fn scrape(State(metrics): State<Metrics>) -> Result<impl IntoResponse, StatusCode> {
    let space = rustix::fs::statvfs(&metrics.spool_path)
        .map(|disk| disk.f_bavail.saturating_mul(disk.f_frsize))
        .unwrap_or_default();
    let mut content = format!(
        "iot_gateway_spool_storage_available_bytes {space}\nprocess_uptime_seconds {}\n",
        metrics.started.elapsed().as_secs_f64(),
    );
    let now = now_ms();
    let mut spool = metrics.spool.lock().await;
    for scope in &metrics.scopes {
        let tenant = scope.tenant;
        let stats = spool
            .stats(tenant)
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        let age = |time| now.saturating_sub(time).max(0) as f64 / 1000.0;
        let oldest = if stats.oldest_ms == 0 {
            0.0
        } else {
            age(stats.oldest_ms)
        };
        let contact = scope.health.registry_contact_ms.load(Relaxed);
        let registry_age = if contact == 0 {
            "NaN".to_owned()
        } else {
            age(contact).to_string()
        };
        for (metric, value) in [
            ("spool_events", stats.events),
            ("spool_bytes", stats.bytes),
            ("spool_capacity_bytes", spool.capacity()),
            ("accepted_events_total", stats.accepted),
            ("accepted_bytes_total", stats.accepted_bytes),
            ("duplicate_events_total", stats.duplicates),
            ("delivered_events_total", stats.delivered),
            ("backpressure_events_total", stats.backpressure),
            ("rejected_events_total", stats.rejected),
            (
                "mqtt_connected",
                i64::from(scope.health.mqtt_connected.load(Relaxed)),
            ),
        ] {
            writeln!(
                content,
                "iot_gateway_{metric}{{tenant=\"{tenant}\"}} {value}"
            )
            .expect("write string");
        }
        for (metric, value) in [
            (
                "mqtt_reconnects_total",
                scope.health.mqtt_reconnects.load(Relaxed),
            ),
            (
                "mqtt_inbox_overflow_events_total",
                scope.health.mqtt_overflow.load(Relaxed),
            ),
            (
                "delivery_retries_total",
                scope.health.delivery_retries.load(Relaxed),
            ),
        ] {
            writeln!(
                content,
                "iot_gateway_{metric}{{tenant=\"{tenant}\"}} {value}"
            )
            .expect("write string");
        }
        writeln!(
            content,
            "iot_gateway_spool_oldest_seconds{{tenant=\"{tenant}\"}} {oldest}"
        )
        .expect("write string");
        writeln!(
            content,
            "iot_gateway_registry_age_seconds{{tenant=\"{tenant}\"}} {registry_age}"
        )
        .expect("write string");
    }
    Ok((
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        content,
    ))
}
