use crate::{
    metrics::Metrics,
    registry::{self, Assignment},
    wire,
};
use axum::{
    Extension,
    body::Body,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Utc};
use iot_contracts::telemetry::{
    TelemetryBatch, TelemetryBatchEntry, TelemetryBatchResponse, TelemetryBatchResult,
    TelemetryEvent, telemetry_batch_result::Outcome,
};
use prost::Message;
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Transaction};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
};
use uuid::Uuid;

pub const PATH: &str = "/internal/v1/telemetry/batches";
const MAX_BATCH: usize = 250;
const MAX_BYTES: usize = 1_100_000;
const MAX_EVENT: usize = 4096;
const FUTURE_MS: i64 = 120_000;
// PostgreSQL's earliest supported observation, with room for a full TimescaleDB chunk.
const EARLIEST_OBSERVATION: i64 = -210_863_347_200_000;
const CONTRACT: &str = "iot.telemetry.v1.TelemetryEvent";

#[derive(Clone, Copy, Eq, Hash, Ord, PartialEq, PartialOrd)]
struct Key(Uuid, Uuid);

struct Reading {
    key: Key,
    fingerprint: [u8; 32],
    observed: DateTime<Utc>,
    gateway: DateTime<Utc>,
    value: f64,
    bytes: i32,
}

#[derive(sqlx::FromRow)]
struct Sensor {
    sensor_id: Uuid,
    device_id: Uuid,
    type_code: String,
    protobuf_contract: Option<String>,
    validator_revision: Option<String>,
    min_value: Option<f64>,
    max_value: Option<f64>,
}

pub async fn batch(
    State(pool): State<PgPool>,
    Extension(metrics): Extension<Arc<Metrics>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let start = wire::now_ms();
    if !wire::protobuf_content_type(&headers) {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }
    if !wire::accepts_protobuf(&headers) {
        return StatusCode::NOT_ACCEPTABLE.into_response();
    }
    if registry::bearer_token(&headers).is_none() {
        return unauthorized();
    }
    let input: TelemetryBatch = match wire::read(body, MAX_BYTES).await {
        Ok(batch) => batch,
        Err(status) => return status.into_response(),
    };
    if input.entries.len() > MAX_BATCH {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let mut ids = HashSet::new();
    if input.entries.is_empty()
        || !input.entries.iter().all(|entry| {
            let id = entry.correlation_id.as_str();
            id.encode_utf16().count() <= 64 && !id.chars().all(java_whitespace) && ids.insert(id)
        })
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    match ingest(&pool, &headers, input, start, &metrics).await {
        Ok(Some(reply)) => (
            [(header::CONTENT_TYPE, wire::PROTOBUF)],
            reply.encode_to_vec(),
        )
            .into_response(),
        Ok(None) => unauthorized(),
        Err(_) => {
            eprintln!("gateway telemetry transaction failed");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                [(header::RETRY_AFTER, "1")],
            )
                .into_response()
        }
    }
}

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, "Bearer")],
    )
        .into_response()
}

fn java_whitespace(ch: char) -> bool {
    // Java String.isBlank uses Character.isWhitespace, which excludes nonbreaking spaces.
    matches!(ch, '\u{0009}'..='\u{000d}' | '\u{001c}'..='\u{0020}' | '\u{1680}' |
        '\u{2000}'..='\u{2006}' | '\u{2008}'..='\u{200a}' |
        '\u{2028}' | '\u{2029}' | '\u{205f}' | '\u{3000}')
}

async fn ingest(
    pool: &PgPool,
    headers: &HeaderMap,
    batch: TelemetryBatch,
    start: Result<i64, sqlx::Error>,
    metrics: &Metrics,
) -> Result<Option<TelemetryBatchResponse>, sqlx::Error> {
    let now = start?;
    let received = DateTime::<Utc>::from_timestamp_millis(now)
        .ok_or_else(|| sqlx::Error::Protocol("invalid server time".into()))?;
    let mut tx = pool.begin().await?;
    sqlx::query("SET LOCAL statement_timeout = '5s'")
        .execute(&mut *tx)
        .await?;
    let Some(assignment) = registry::authorize(&mut tx, headers).await? else {
        return Ok(None);
    };
    let tenant = assignment.tenant.to_string();
    let mut results = Vec::with_capacity(batch.entries.len());
    let mut scoped = Vec::new();
    let mut ids = HashSet::new();
    for entry in &batch.entries {
        let index = results.len();
        results.push(TelemetryBatchResult {
            correlation_id: entry.correlation_id.clone(),
            ..Default::default()
        });
        if entry.tenant_id != tenant {
            reject(&mut results[index], "unassigned-sensor");
        } else if let (Some(sensor), Some(device)) = (
            wire::canonical_uuid(&entry.sensor_id),
            wire::canonical_uuid(&entry.device_id),
        ) {
            ids.insert(sensor);
            scoped.push((index, entry, sensor, device));
        } else {
            reject(&mut results[index], "invalid-topic-identity");
        }
    }
    let sensors = registered(&mut tx, &assignment, ids.into_iter().collect()).await?;
    let mut valid = Vec::new();
    for (index, entry, sensor, device) in scoped {
        match validate(entry, sensor, device, sensors.get(&sensor), now) {
            Ok(reading) => valid.push((index, reading)),
            Err(reason) => reject(&mut results[index], reason),
        }
    }
    if !valid.is_empty() {
        persist(&mut tx, assignment.tenant, received, &valid, &mut results).await?;
    }
    tx.commit().await?;
    let committed_ms = wire::now_ms().unwrap_or(now);
    for (_, reading) in valid
        .iter()
        .filter(|(index, _)| results[*index].outcome == Outcome::Committed as i32)
    {
        metrics.record_ingest(
            assignment.tenant,
            "committed",
            Some((
                reading.bytes as u64,
                (committed_ms - reading.gateway.timestamp_millis()).max(0) as f64 / 1000.0,
            )),
        );
    }
    for result in &results {
        match result.outcome() {
            Outcome::Duplicate => metrics.record_ingest(assignment.tenant, "duplicate", None),
            Outcome::Rejected => metrics.record_ingest(assignment.tenant, "rejected", None),
            _ => {}
        }
    }
    Ok(Some(TelemetryBatchResponse { results }))
}

async fn registered(
    tx: &mut Transaction<'_, Postgres>,
    a: &Assignment,
    ids: Vec<Uuid>,
) -> Result<HashMap<Uuid, Sensor>, sqlx::Error> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = sqlx::query_as::<_, Sensor>(
        "SELECT s.sensor_id, s.device_id, s.type_code,
                v.protobuf_contract, v.validator_revision, v.min_value, v.max_value
         FROM registry.sensors s JOIN registry.devices d
           ON d.tenant_id=s.tenant_id AND d.device_id=s.device_id
         LEFT JOIN registry.sensor_schema_versions v
           ON v.type_code=s.type_code AND v.schema_version=1 AND v.accepted
         WHERE s.tenant_id=$1 AND d.gateway_id=$2 AND s.sensor_id=ANY($3::uuid[])
           AND s.status='active' AND d.status='active'",
    )
    .bind(a.tenant)
    .bind(a.gateway)
    .bind(ids)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .into_iter()
        .map(|sensor| (sensor.sensor_id, sensor))
        .collect())
}

fn validate(
    entry: &TelemetryBatchEntry,
    sensor: Uuid,
    device: Uuid,
    registration: Option<&Sensor>,
    now: i64,
) -> Result<Reading, &'static str> {
    let registration = registration
        .filter(|registered| registered.device_id == device)
        .ok_or("unassigned-sensor")?;
    if registration.protobuf_contract.as_deref() != Some(CONTRACT)
        || registration.validator_revision.as_deref() != Some("1")
    {
        return Err("unsupported-schema");
    }
    let receipt = entry.gateway_received_at_ms;
    if receipt <= 0 || receipt > now + FUTURE_MS {
        return Err("invalid-gateway-receipt-time");
    }
    let (min, max) = match registration.type_code.as_str() {
        "temperature" => (-100.0, 100.0),
        "humidity" | "oxygen" => (0.0, 100.0),
        "pressure" => (0.0, 2000.0),
        "pm25" => (0.0, 100_000.0),
        "light" => (0.0, 1_000_000.0),
        _ => return Err("Unsupported sensor type"),
    };
    let len = entry.payload.len();
    if len > MAX_EVENT {
        return Err("payload-too-large");
    }
    let event =
        TelemetryEvent::decode(entry.payload.as_slice()).map_err(|_| "malformed-protobuf")?;
    if event.schema_version != Some(1) {
        return Err("unsupported-schema");
    }
    if event.sensor_id != entry.sensor_id {
        return Err("sensor-mismatch");
    }
    let key = Key(
        sensor,
        wire::canonical_uuid(&event.event_id).ok_or("invalid-event-id")?,
    );
    let observed = event
        .observed_at_ms
        .filter(|ms| *ms <= now + FUTURE_MS)
        .ok_or("invalid-observation-time")?;
    let value = event
        .value
        .filter(|value| value.is_finite() && *value >= min && *value <= max)
        .ok_or("invalid-reading")?;
    if observed < EARLIEST_OBSERVATION {
        return Err("invalid-observation-time");
    }
    if value < registration.min_value.ok_or("unsupported-schema")?
        || value > registration.max_value.ok_or("unsupported-schema")?
    {
        return Err("registry-reading-range");
    }
    let value = if value == 0.0 { 0.0 } else { value };
    let mut hash = Sha256::new();
    hash.update(1_u32.to_be_bytes());
    hash.update(key.0.as_bytes());
    hash.update(key.1.as_bytes());
    hash.update(observed.to_be_bytes());
    hash.update(value.to_be_bytes());
    Ok(Reading {
        key,
        fingerprint: hash.finalize().into(),
        observed: DateTime::<Utc>::from_timestamp_millis(observed)
            .ok_or("invalid-observation-time")?,
        gateway: DateTime::<Utc>::from_timestamp_millis(receipt)
            .ok_or("invalid-gateway-receipt-time")?,
        value,
        bytes: i32::try_from(len).map_err(|_| "payload-too-large")?,
    })
}

async fn persist(
    tx: &mut Transaction<'_, Postgres>,
    tenant: Uuid,
    received: DateTime<Utc>,
    valid: &[(usize, Reading)],
    results: &mut [TelemetryBatchResult],
) -> Result<(), sqlx::Error> {
    let mut first = BTreeMap::new();
    for (_, r) in valid {
        first.entry(r.key).or_insert(r);
    }
    let sensors: Vec<_> = first.keys().map(|k| k.0).collect();
    let events: Vec<_> = first.keys().map(|k| k.1).collect();
    let hashes: Vec<_> = first.values().map(|r| r.fingerprint.to_vec()).collect();
    let mut claimed: HashSet<_> = sqlx::query_as::<_, (Uuid, Uuid)>(
        "INSERT INTO telemetry.event_receipts (tenant_id,sensor_id,event_id,fingerprint)
         SELECT $1,i.sensor,i.event,i.fingerprint
         FROM unnest($2::uuid[], $3::uuid[], $4::bytea[]) AS i(sensor,event,fingerprint)
         ORDER BY i.sensor,i.event
         ON CONFLICT (tenant_id,sensor_id,event_id) DO NOTHING RETURNING sensor_id,event_id",
    )
    .bind(tenant)
    .bind(sensors)
    .bind(events)
    .bind(hashes)
    .fetch_all(&mut **tx)
    .await?
    .into_iter()
    .map(|(sensor, event)| Key(sensor, event))
    .collect();

    let missing: Vec<_> = first.keys().filter(|k| !claimed.contains(k)).collect();
    let mut prior = HashMap::new();
    if !missing.is_empty() {
        // READ COMMITTED sees a competing receipt after its transaction resolves.
        let sensors: Vec<_> = missing.iter().map(|k| k.0).collect();
        let events: Vec<_> = missing.iter().map(|k| k.1).collect();
        prior = sqlx::query_as::<_, (Uuid, Uuid, Vec<u8>)>(
            "SELECT ledger.sensor_id,ledger.event_id,ledger.fingerprint
             FROM telemetry.event_receipts ledger
             JOIN unnest($1::uuid[], $2::uuid[]) AS i(sensor,event)
               ON ledger.sensor_id=i.sensor AND ledger.event_id=i.event
             WHERE ledger.tenant_id=$3",
        )
        .bind(sensors)
        .bind(events)
        .bind(tenant)
        .fetch_all(&mut **tx)
        .await?
        .into_iter()
        .map(|(sensor, event, bytes)| (Key(sensor, event), bytes))
        .collect();
        if prior.len() != missing.len() {
            return Err(sqlx::Error::Protocol(
                "a resolved receipt is unavailable".into(),
            ));
        }
    }
    if !claimed.is_empty() {
        let mut inserted: Vec<_> = first
            .values()
            .copied()
            .filter(|r| claimed.contains(&r.key))
            .collect();
        insert_readings(tx, tenant, received, &mut inserted).await?;
    }
    for (index, reading) in valid {
        let result = &mut results[*index];
        if claimed.remove(&reading.key) {
            result.outcome = Outcome::Committed as i32;
        } else {
            let canonical = prior
                .get(&reading.key)
                .map(Vec::as_slice)
                .unwrap_or(&first[&reading.key].fingerprint);
            if canonical == reading.fingerprint {
                result.outcome = Outcome::Duplicate as i32;
            } else {
                reject(result, "event-conflict");
            }
        }
    }
    Ok(())
}

async fn insert_readings(
    tx: &mut Transaction<'_, Postgres>,
    tenant: Uuid,
    received: DateTime<Utc>,
    rows: &mut [&Reading],
) -> Result<(), sqlx::Error> {
    // Match Java UUID.compareTo ordering for repair-bucket locks in mixed deployments.
    rows.sort_by_key(|row| {
        let (high, low) = row.key.0.as_u64_pair();
        (high as i64, low as i64, row.observed)
    });
    let sensors: Vec<_> = rows.iter().map(|r| r.key.0).collect();
    let events: Vec<_> = rows.iter().map(|r| r.key.1).collect();
    let observed: Vec<_> = rows.iter().map(|r| r.observed).collect();
    let gateway: Vec<_> = rows.iter().map(|r| r.gateway).collect();
    let values: Vec<_> = rows.iter().map(|r| r.value).collect();
    let lengths: Vec<_> = rows.iter().map(|r| r.bytes).collect();
    sqlx::query(
        "INSERT INTO telemetry.readings (tenant_id,sensor_id,event_id,observed_at,
           gateway_received_at,backend_received_at,schema_version,value,payload_bytes)
         SELECT $1,i.sensor,i.event,i.observed,i.gateway,$2,1,i.value,i.bytes
         FROM unnest($3::uuid[], $4::uuid[], $5::timestamptz[], $6::timestamptz[], $7::float8[], $8::int[])
           WITH ORDINALITY AS i(sensor,event,observed,gateway,value,bytes,position)
         ORDER BY i.position",
    ).bind(tenant).bind(received).bind(sensors).bind(events).bind(observed).bind(gateway)
        .bind(values).bind(lengths).execute(&mut **tx).await?;
    Ok(())
}

fn reject(result: &mut TelemetryBatchResult, reason: &str) {
    result.outcome = Outcome::Rejected as i32;
    result.reason_code = reason.to_owned();
}
