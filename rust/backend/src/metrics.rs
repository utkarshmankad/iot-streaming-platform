use axum::{
    Extension,
    extract::Request,
    http::{StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use prometheus::{
    Encoder, Gauge, Histogram, HistogramOpts, HistogramVec, IntCounterVec, Registry, TextEncoder,
};
use sqlx::PgPool;
use std::{
    io,
    sync::Arc,
    time::{Duration, Instant},
};
use uuid::Uuid;

const FLEET: &[(&str, &str)] = &[
    ("iot_sensor_enabled", "Enabled sensors"),
    ("iot_sensor_stale", "Enabled sensors with stale readings"),
    (
        "iot_sensor_offline",
        "Enabled sensors with overdue heartbeats",
    ),
    ("iot_command_pending", "Unexpired pending commands"),
    (
        "iot_command_oldest_pending_seconds",
        "Age of the oldest unexpired pending command",
    ),
    (
        "iot_aggregate_last_refresh_seconds",
        "Unix time of the most recent aggregate refresh",
    ),
    (
        "iot_wal_archive_enabled",
        "Whether continuous WAL archiving is enabled",
    ),
    (
        "iot_wal_last_archive_seconds",
        "Unix time of the most recent WAL archive",
    ),
    (
        "iot_wal_archive_failures",
        "WAL archive failures since the database stats reset",
    ),
    (
        "iot_wal_oldest_pending_seconds",
        "Unix time of the oldest pending WAL file",
    ),
];
const COMMAND_OUTCOMES: &[&str] = &["applied", "expired", "failed", "superseded"];

pub struct Metrics {
    registry: Registry,
    started: Instant,
    uptime: Gauge,
    database_available: Gauge,
    health: Vec<Gauge>,
    command_outcomes: Vec<Gauge>,
    ingest_events: IntCounterVec,
    ingest_bytes: IntCounterVec,
    ingest_latency: Histogram,
    ack_latency: Histogram,
    trend_latency: HistogramVec,
}

impl Metrics {
    pub fn new(pool: PgPool) -> io::Result<Arc<Self>> {
        let metrics = Arc::new(Self::register().map_err(io::Error::other)?);
        tokio::spawn(metrics.clone().refresh(pool));
        Ok(metrics)
    }

    fn register() -> prometheus::Result<Self> {
        let registry = Registry::new();
        let uptime = prometheus::register_gauge_with_registry!(
            "process_uptime_seconds",
            "Backend process uptime",
            registry
        )?;
        let database_available = prometheus::register_gauge_with_registry!(
            "iot_database_available",
            "Whether the fleet health query succeeded",
            registry
        )?;
        let health = FLEET
            .iter()
            .map(|(name, help)| prometheus::register_gauge_with_registry!(*name, *help, registry))
            .collect::<prometheus::Result<Vec<_>>>()?;
        let outcomes = prometheus::register_gauge_vec_with_registry!(
            "iot_command_outcomes",
            "Durable command counts by terminal outcome",
            &["outcome"],
            registry
        )?;
        let command_outcomes = COMMAND_OUTCOMES
            .iter()
            .map(|outcome| outcomes.with_label_values(&[*outcome]))
            .collect();
        let ingest_events = prometheus::register_int_counter_vec_with_registry!(
            "iot_ingest_events_total",
            "Telemetry entries by tenant and outcome",
            &["tenant", "outcome"],
            registry
        )?;
        let ingest_bytes = prometheus::register_int_counter_vec_with_registry!(
            "iot_ingest_committed_bytes_total",
            "Bytes committed by tenant",
            &["tenant"],
            registry
        )?;
        let ingest_latency = Histogram::with_opts(
            HistogramOpts::new(
                "iot_ingest_gateway_to_commit_seconds",
                "Gateway receipt to database commit",
            )
            .buckets(vec![
                0.025, 0.05, 0.1, 0.2, 0.3, 0.5, 0.75, 1.0, 1.5, 2.0, 2.5, 3.0,
            ]),
        )?;
        registry.register(Box::new(ingest_latency.clone()))?;
        let ack_latency = Histogram::with_opts(
            HistogramOpts::new(
                "iot_command_ack_seconds",
                "Command creation to receipt of an applied acknowledgment",
            )
            .buckets(vec![5.0]),
        )?;
        registry.register(Box::new(ack_latency.clone()))?;
        let trend_latency = HistogramVec::new(
            HistogramOpts::new("http_server_requests_seconds", "Trend request latency")
                .buckets(vec![0.5]),
            &["uri", "method", "status"],
        )?;
        registry.register(Box::new(trend_latency.clone()))?;
        let metrics = Self {
            registry,
            started: Instant::now(),
            uptime,
            database_available,
            health,
            command_outcomes,
            ingest_events,
            ingest_bytes,
            ingest_latency,
            ack_latency,
            trend_latency,
        };
        metrics.set_health(None);
        Ok(metrics)
    }

    async fn refresh(self: Arc<Self>, pool: PgPool) {
        let mut interval = tokio::time::interval(Duration::from_secs(15));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            let data = tokio::time::timeout(Duration::from_secs(5), sqlx::query_scalar::<_, Vec<f64>>(
                "SELECT ARRAY[
                   enabled_sensors::float8,stale_sensors::float8,offline_sensors::float8,
                   ready_commands::float8,oldest_command_seconds,aggregate_refresh_seconds,
                   wal_archiving::float8,last_wal_archive_seconds,wal_archive_failures::float8,
                   telemetry.wal_pending_since()::float8,
                   applied_commands::float8,expired_commands::float8,failed_commands::float8,superseded_commands::float8
                 ] FROM telemetry.platform_health()",
            ).fetch_one(&pool)).await.ok().and_then(Result::ok);
            self.set_health(data.as_deref());
        }
    }

    fn set_health(&self, data: Option<&[f64]>) {
        self.database_available
            .set(if data.is_some() { 1.0 } else { 0.0 });
        for (index, gauge) in self.health.iter().chain(&self.command_outcomes).enumerate() {
            gauge.set(
                data.and_then(|values| values.get(index))
                    .copied()
                    .unwrap_or(f64::NAN),
            );
        }
    }

    pub fn record_ingest(&self, tenant: Uuid, outcome: &str, bytes: Option<(u64, f64)>) {
        let tenant = tenant.to_string();
        self.ingest_events
            .with_label_values(&[&tenant, outcome])
            .inc();
        if let Some((payload_bytes, seconds)) = bytes {
            self.ingest_bytes
                .with_label_values(&[&tenant])
                .inc_by(payload_bytes);
            self.ingest_latency.observe(seconds);
        }
    }

    pub fn record_acknowledgment(&self, seconds: f64) {
        self.ack_latency.observe(seconds);
    }

    fn text(&self) -> prometheus::Result<String> {
        self.uptime.set(self.started.elapsed().as_secs_f64());
        let raw = TextEncoder::new().encode_to_string(&self.registry.gather())?;
        // Existing alert rules and local samplers use Micrometer's decimal bound labels.
        Ok(["1", "2", "3", "5"].iter().fold(raw, |body, number| {
            body.replace(&format!("le=\"{number}\""), &format!("le=\"{number}.0\""))
        }))
    }
}

pub async fn scrape(Extension(metrics): Extension<Arc<Metrics>>) -> Response {
    match metrics.text() {
        Ok(body) => (
            [(header::CONTENT_TYPE, TextEncoder::new().format_type())],
            body,
        )
            .into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

pub async fn record_http(
    Extension(metrics): Extension<Arc<Metrics>>,
    request: Request,
    next: Next,
) -> Response {
    if request.uri().path() != "/api/v1/trends" {
        return next.run(request).await;
    }
    let start = Instant::now();
    let method = request.method().as_str().to_owned();
    let response = next.run(request).await;
    metrics
        .trend_latency
        .with_label_values(&["/api/v1/trends", &method, response.status().as_str()])
        .observe(start.elapsed().as_secs_f64());
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exports_bounds_used_by_the_existing_alerts() {
        let metrics = Metrics::register().expect("register metrics");
        metrics.record_ingest(Uuid::nil(), "committed", Some((42, 0.25)));
        metrics.record_acknowledgment(0.75);
        let evidence = metrics.text().expect("encode metrics");
        assert!(evidence.contains("iot_ingest_gateway_to_commit_seconds_bucket{le=\"3.0\"} 1"));
        assert!(evidence.contains("iot_command_ack_seconds_bucket{le=\"5.0\"} 1"));
        assert!(evidence.contains("iot_database_available 0"));
    }
}
