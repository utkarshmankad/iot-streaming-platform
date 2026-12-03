use crate::{registry, wire};
use axum::{
    body::Body,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use chrono::{DateTime, Utc};
use iot_contracts::telemetry::{SensorHeartbeatBatch, SensorHeartbeatObservation};
use sqlx::PgPool;
use uuid::Uuid;

pub const PATH: &str = "/internal/v1/sensor-heartbeats";
const MAX_BYTES: usize = 64_000;
const MAX_OBSERVATIONS: usize = 250;
const OFFLINE_MS: i64 = 15_000;
const FUTURE_MS: i64 = 120_000;

pub async fn observe(State(pool): State<PgPool>, headers: HeaderMap, body: Body) -> StatusCode {
    if !wire::protobuf_content_type(&headers) {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE;
    }
    match observe_batch(&pool, headers, body).await {
        Ok(status) => status,
        Err(_) => {
            eprintln!("gateway heartbeat request failed");
            StatusCode::SERVICE_UNAVAILABLE
        }
    }
}

async fn observe_batch(
    pool: &PgPool,
    headers: HeaderMap,
    body: Body,
) -> Result<StatusCode, sqlx::Error> {
    if registry::bearer_token(&headers).is_none() {
        return Ok(StatusCode::UNAUTHORIZED);
    }
    let mut tx = pool.begin().await?;
    sqlx::query("SET LOCAL statement_timeout = '5s'")
        .execute(&mut *tx)
        .await?;
    let Some(assignment) = registry::authorize(&mut tx, &headers).await? else {
        return Ok(StatusCode::UNAUTHORIZED);
    };

    let batch: SensorHeartbeatBatch = match wire::read(body, MAX_BYTES).await {
        Ok(batch) => batch,
        Err(status) => return Ok(status),
    };
    if batch.observations.len() > MAX_OBSERVATIONS {
        return Ok(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let now = wire::now_ms()?;
    let mut sensors = Vec::new();
    let mut devices = Vec::new();
    let mut effective = Vec::new();
    let mut source = Vec::new();
    for (sensor, device, observed_ms) in batch
        .observations
        .iter()
        .filter_map(|item| validated(item, now))
    {
        if let (Some(observed), Some(capped)) = (
            DateTime::<Utc>::from_timestamp_millis(observed_ms),
            DateTime::<Utc>::from_timestamp_millis(observed_ms.min(now)),
        ) {
            sensors.push(sensor);
            devices.push(device);
            effective.push(capped);
            source.push(observed);
        }
    }

    if !sensors.is_empty() {
        // Pick the newest eligible heartbeat for each sensor after verifying the device and gateway.
        sqlx::query(
            "INSERT INTO registry.sensor_state
               (tenant_id, sensor_id, last_heartbeat_at, last_heartbeat_source_at)
             SELECT DISTINCT ON (s.sensor_id) s.tenant_id, s.sensor_id, i.effective, i.source
             FROM unnest($1::uuid[], $2::uuid[], $3::timestamptz[], $4::timestamptz[])
               AS i(sensor_id, device_id, effective, source)
             JOIN registry.sensors s ON s.tenant_id=$5 AND s.sensor_id=i.sensor_id AND s.device_id=i.device_id
             JOIN registry.devices d ON d.tenant_id=s.tenant_id AND d.device_id=s.device_id
             WHERE d.gateway_id=$6 AND s.status='active' AND d.status='active'
             ORDER BY s.sensor_id, i.source DESC
             ON CONFLICT (tenant_id, sensor_id) DO UPDATE
             SET last_heartbeat_at=greatest(registry.sensor_state.last_heartbeat_at, excluded.last_heartbeat_at),
                 last_heartbeat_source_at=excluded.last_heartbeat_source_at
             WHERE registry.sensor_state.last_heartbeat_source_at IS NULL
                OR registry.sensor_state.last_heartbeat_source_at < excluded.last_heartbeat_source_at",
        )
        .bind(&sensors).bind(&devices).bind(&effective).bind(&source)
        .bind(assignment.tenant).bind(assignment.gateway)
        .execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

fn validated(item: &SensorHeartbeatObservation, now: i64) -> Option<(Uuid, Uuid, i64)> {
    let heartbeat = item.heartbeat.as_ref()?;
    if heartbeat.schema_version != 1
        || heartbeat.observed_at_ms <= now - OFFLINE_MS
        || heartbeat.observed_at_ms > now + FUTURE_MS
        || i64::try_from(heartbeat.applied_command_version).is_err()
    {
        return None;
    }
    let sensor = wire::canonical_uuid(&heartbeat.sensor_id)?;
    let device = wire::canonical_uuid(&item.device_id)?;
    Some((sensor, device, heartbeat.observed_at_ms))
}
