use super::{
    problem::Problem,
    session::{Browser, Principal, reply},
};
use axum::{
    extract::{RawQuery, State},
    http::HeaderMap,
    response::Response,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Duration, Utc};
use ring::hmac;
use serde_json::{Value, json};
use sqlx::{Postgres, Transaction};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::SystemTime,
};
use url::form_urlencoded;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct SensorRow {
    sensor_id: Uuid,
    display_name: String,
    type_code: String,
    canonical_unit: String,
    sampling_period_ms: i32,
    desired_enabled: bool,
    confirmed_enabled: Option<bool>,
    last_heartbeat_at: Option<DateTime<Utc>>,
    last_observed_at: Option<DateTime<Utc>>,
    command_id: Option<Uuid>,
    version: Option<i64>,
    requested_enabled: Option<bool>,
    command_status: Option<String>,
    expires_at: Option<DateTime<Utc>>,
}

pub(super) async fn role(
    tx: &mut Transaction<'_, Postgres>,
    principal: &Principal,
) -> Result<String, Problem> {
    sqlx::query("SELECT set_config('iot.tenant_id', $1, true)")
        .bind(principal.tenant_id.to_string())
        .execute(&mut **tx)
        .await
        .map_err(|_| Problem::unavailable())?;
    sqlx::query_scalar(
        "SELECT m.role FROM registry.operator_memberships m
         JOIN registry.tenants t USING (tenant_id) JOIN registry.operators o USING (operator_id)
         WHERE m.tenant_id=$1 AND m.operator_id=$2 AND t.status='active' AND o.status='active'",
    )
    .bind(principal.tenant_id)
    .bind(principal.operator_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|_| Problem::unavailable())?
    .ok_or_else(Problem::forbidden)
}

async fn read_transaction(browser: &Browser) -> Result<Transaction<'_, Postgres>, Problem> {
    let mut tx = browser
        .pool
        .begin()
        .await
        .map_err(|_| Problem::unavailable())?;
    sqlx::query("SET TRANSACTION READ ONLY")
        .execute(&mut *tx)
        .await
        .map_err(|_| Problem::unavailable())?;
    sqlx::query("SET LOCAL statement_timeout = '5s'")
        .execute(&mut *tx)
        .await
        .map_err(|_| Problem::unavailable())?;
    Ok(tx)
}

pub async fn sensors(
    State(browser): State<Arc<Browser>>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Result<Response, Problem> {
    let (session, principal) = browser.principal(&headers, false)?;
    let query =
        form_urlencoded::parse(query.as_deref().unwrap_or_default().as_bytes()).collect::<Vec<_>>();
    let limit = query_value(&query, "limit")
        .filter(|s| !s.is_empty())
        .unwrap_or("50")
        .parse::<i32>()
        .map_err(|_| Problem::invalid_request())?;
    if !(1..=200).contains(&limit) {
        return Err(Problem::bad(
            "INVALID_LIMIT",
            "Page size must be between 1 and 200.",
        ));
    }
    let mut tx = read_transaction(&browser).await?;
    role(&mut tx, &principal).await?;
    let tenant = principal.tenant_id;
    let after = query_value(&query, "cursor")
        .map(|cursor| decode_cursor(cursor, tenant, session))
        .transpose()?;
    let rows = sqlx::query_as::<_, SensorRow>(
        "SELECT s.sensor_id,s.display_name,s.type_code,t.canonical_unit,s.sampling_period_ms,
                coalesce(st.desired_enabled,true) AS desired_enabled,st.confirmed_enabled,
                st.last_heartbeat_at,st.last_observed_at,
                c.command_id,c.version,c.requested_enabled,c.status AS command_status,c.expires_at
         FROM registry.sensors s JOIN registry.sensor_types t USING(type_code)
         LEFT JOIN registry.sensor_state st USING(tenant_id,sensor_id)
         LEFT JOIN registry.commands c ON c.tenant_id=s.tenant_id AND c.sensor_id=s.sensor_id
           AND c.version=st.command_version
         WHERE s.tenant_id=$1 AND s.status='active' AND ($2::uuid IS NULL OR s.sensor_id > $2)
         ORDER BY s.sensor_id LIMIT $3",
    )
    .bind(tenant)
    .bind(after)
    .bind(limit + 1)
    .fetch_all(&mut *tx)
    .await
    .map_err(|_| Problem::unavailable())?;
    let limit = usize::try_from(limit).map_err(|_| Problem::invalid_request())?;
    let more = rows.len() > limit;
    let page = &rows[..rows.len().min(limit)];
    let ids: Vec<_> = page.iter().map(|row| row.sensor_id).collect();
    let observed: HashMap<_, _> = if ids.is_empty() {
        HashMap::new()
    } else {
        sqlx::query_as::<_, (Uuid, Option<DateTime<Utc>>)>(
            "SELECT sensor_id,observed_at FROM telemetry.browser_last_observations($1::uuid[])",
        )
        .bind(ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(|_| Problem::unavailable())?
        .into_iter()
        .collect()
    };
    tx.commit().await.map_err(|_| Problem::unavailable())?;
    let now = DateTime::from(SystemTime::now());
    let items: Vec<_> = page
        .iter()
        .map(|row| sensor_view(row, observed.get(&row.sensor_id).copied().flatten(), now))
        .collect();
    let next = page
        .last()
        .filter(|_| more)
        .map(|row| encode_cursor(tenant, row.sensor_id, session));
    Ok(reply(json!({"items":items,"nextCursor":next})))
}

fn sensor_view(row: &SensorRow, observed: Option<DateTime<Utc>>, now: DateTime<Utc>) -> Value {
    let last = row.last_observed_at.max(observed);
    let connectivity = match row.last_heartbeat_at {
        None => "unknown",
        Some(at) if at > now - Duration::seconds(15) => "online",
        Some(_) => "offline",
    };
    let samples = match (row.confirmed_enabled, last) {
        (Some(false), _) => "paused",
        (_, None) => "unknown",
        (_, Some(at)) if at > now - Duration::seconds(10) => "fresh",
        _ => "stale",
    };
    let command = row.command_id.map(|id| {
        let status = row.command_status.as_deref();
        let status = if status == Some("pending") && row.expires_at.is_some_and(|expiry| now >= expiry) {
            Some("expired")
        } else { status };
        json!({"commandId":id,"version":row.version,"requestedEnabled":row.requested_enabled,"status":status})
    });
    json!({
        "sensorId":row.sensor_id,"displayName":row.display_name,"type":row.type_code,
        "unit":row.canonical_unit,"samplingPeriodMs":row.sampling_period_ms,
        "desiredEnabled":row.desired_enabled,"confirmedEnabled":row.confirmed_enabled,
        "connectivity":connectivity,"sampleStatus":samples,"lastObservedAt":last,
        "lastHeartbeatAt":row.last_heartbeat_at,"latestCommand":command
    })
}

fn cursor_key(session: Uuid) -> hmac::Key {
    hmac::Key::new(hmac::HMAC_SHA256, session.to_string().as_bytes())
}

fn encode_cursor(tenant: Uuid, last: Uuid, session: Uuid) -> String {
    let mut payload = [0; 64];
    payload[..16].copy_from_slice(tenant.as_bytes());
    payload[16..32].copy_from_slice(last.as_bytes());
    let tag = hmac::sign(&cursor_key(session), &payload[..32]);
    payload[32..].copy_from_slice(tag.as_ref());
    URL_SAFE_NO_PAD.encode(payload)
}

fn decode_cursor(cursor: &str, tenant: Uuid, session: Uuid) -> Result<Uuid, Problem> {
    let invalid = || {
        Problem::bad(
            "INVALID_CURSOR",
            "Start pagination again for the current tenant.",
        )
    };
    if cursor.len() != 86 {
        return Err(invalid());
    }
    let payload = URL_SAFE_NO_PAD.decode(cursor).map_err(|_| invalid())?;
    if payload.len() != 64
        || &payload[..16] != tenant.as_bytes()
        || hmac::verify(&cursor_key(session), &payload[..32], &payload[32..]).is_err()
    {
        return Err(invalid());
    }
    Uuid::from_slice(&payload[16..32]).map_err(|_| invalid())
}

type Query<'a> = [(std::borrow::Cow<'a, str>, std::borrow::Cow<'a, str>)];

fn query_value<'a>(query: &'a Query<'_>, key: &str) -> Option<&'a str> {
    query
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.as_ref())
}

#[derive(sqlx::FromRow)]
struct Bucket {
    sensor_id: Uuid,
    bucket_start: DateTime<Utc>,
    bucket_end: DateTime<Utc>,
    samples: i64,
    minimum: Option<f64>,
    maximum: Option<f64>,
    mean: Option<f64>,
    partial: bool,
    last_observed_at: Option<DateTime<Utc>>,
    covered_until: Option<DateTime<Utc>>,
    recent_refreshed_at: Option<DateTime<Utc>>,
    repair_pending: bool,
}

fn invalid_range() -> Problem {
    Problem::bad(
        "INVALID_RANGE",
        "Specify an aligned UTC range within the last 30 days.",
    )
}

fn invalid_sensors() -> Problem {
    Problem::bad("INVALID_SENSORS", "Specify one to ten distinct sensor IDs.")
}

pub async fn trends(
    State(browser): State<Arc<Browser>>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Result<Response, Problem> {
    let (_, principal) = browser.principal(&headers, false)?;
    let now: DateTime<Utc> = SystemTime::now().into();
    let query =
        form_urlencoded::parse(query.as_deref().unwrap_or_default().as_bytes()).collect::<Vec<_>>();
    let bucket = query_value(&query, "bucket").ok_or_else(Problem::invalid_request)?;
    let (seconds, interval) = match bucket {
        "15m" => (900, "15 minutes"),
        "1h" => (3600, "1 hour"),
        "1d" => (86400, "1 day"),
        "1w" => (604800, "1 week"),
        _ => return Err(Problem::bad("INVALID_BUCKET", "Choose 15m, 1h, 1d or 1w.")),
    };
    let from = timestamp(query_value(&query, "from").ok_or_else(Problem::invalid_request)?)?;
    let to = timestamp(query_value(&query, "to").ok_or_else(Problem::invalid_request)?)?;
    let remainder =
        |seconds_since_epoch: i64| (seconds_since_epoch - 946_857_600).rem_euclid(seconds);
    let aligned = |value: DateTime<Utc>| {
        value.timestamp_subsec_nanos() == 0 && remainder(value.timestamp()) == 0
    };
    let upper = now.timestamp() - remainder(now.timestamp()) + seconds;
    if !aligned(from)
        || !aligned(to)
        || from >= to
        || from < now - Duration::days(30)
        || to.timestamp() > upper
        || to - from > Duration::days(30)
    {
        return Err(invalid_range());
    }
    let ids = query
        .iter()
        .filter(|(key, _)| key == "sensorId")
        .map(|(_, value)| crate::wire::canonical_uuid(value).ok_or_else(invalid_sensors))
        .collect::<Result<Vec<_>, _>>()?;
    if ids.is_empty() || ids.len() > 10 || ids.iter().collect::<HashSet<_>>().len() != ids.len() {
        return Err(invalid_sensors());
    }

    let mut tx = read_transaction(&browser).await?;
    role(&mut tx, &principal).await?;
    let tenant = principal.tenant_id;
    browser.reserve_trend(tenant, now.timestamp().div_euclid(60))?;
    let sensors: HashMap<_, _> = sqlx::query_as::<_, (Uuid, String, String)>(
        "SELECT s.sensor_id,s.type_code,t.canonical_unit FROM registry.sensors s
         JOIN registry.sensor_types t USING(type_code)
         WHERE s.tenant_id=$1 AND s.status='active' AND s.sensor_id=ANY($2::uuid[])",
    )
    .bind(tenant)
    .bind(&ids)
    .fetch_all(&mut *tx)
    .await
    .map_err(|_| Problem::unavailable())?
    .into_iter()
    .map(|(id, kind, unit)| (id, (kind, unit)))
    .collect();
    if sensors.len() != ids.len() {
        return Err(Problem::missing());
    }
    let rows = sqlx::query_as::<_, Bucket>(
        "SELECT sensor_id,bucket_start,bucket_end,samples,minimum,maximum,mean,partial,
                last_observed_at,covered_until,recent_refreshed_at,repair_pending
         FROM telemetry.read_trend_buckets($1::uuid[],$2,$3,$4::text::interval,$5)
         ORDER BY sensor_id,bucket_start",
    )
    .bind(&ids)
    .bind(from)
    .bind(to)
    .bind(interval)
    .bind(now)
    .fetch_all(&mut *tx)
    .await
    .map_err(|_| Problem::unavailable())?;
    tx.commit().await.map_err(|_| Problem::unavailable())?;
    let mut by_sensor: HashMap<Uuid, Vec<Bucket>> = HashMap::new();
    for row in rows {
        by_sensor.entry(row.sensor_id).or_default().push(row);
    }
    let series: Vec<_> = ids
        .iter()
        .filter_map(|id| {
            let (kind, unit) = sensors.get(id)?;
            Some(trend_series(
                *id,
                kind,
                unit,
                by_sensor.remove(id).unwrap_or_default(),
                now,
            ))
        })
        .collect();
    Ok(reply(
        json!({"from":from,"to":to,"bucket":bucket,"generatedAt":now,"series":series}),
    ))
}

fn timestamp(value: &str) -> Result<DateTime<Utc>, Problem> {
    DateTime::parse_from_rfc3339(value)
        .map(|at| at.to_utc())
        .map_err(|_| invalid_range())
}

fn trend_series(id: Uuid, kind: &str, unit: &str, rows: Vec<Bucket>, now: DateTime<Utc>) -> Value {
    let observed = rows.iter().filter_map(|row| row.last_observed_at).max();
    let refreshed = rows.iter().filter_map(|row| row.recent_refreshed_at).max();
    let boundary = rows.iter().filter_map(|row| row.covered_until).max();
    let state = if rows.iter().any(|row| row.repair_pending) {
        "repair_pending"
    } else if refreshed.is_some_and(|at| at < now - Duration::seconds(120)) {
        "stale"
    } else if observed.is_some() {
        "fresh"
    } else {
        "unknown"
    };
    let buckets: Vec<_> = rows
        .into_iter()
        .map(|row| {
            json!({
                "start":row.bucket_start,"end":row.bucket_end,"count":row.samples,"min":row.minimum,
                "max":row.maximum,"mean":row.mean,"partial":row.partial
            })
        })
        .collect();
    json!({"sensorId":id,"type":kind,"unit":unit,"freshness":{
        "state":state,"lastObservedAt":observed,"recentRefreshedAt":refreshed,"materializedThrough":boundary
    },"buckets":buckets})
}
