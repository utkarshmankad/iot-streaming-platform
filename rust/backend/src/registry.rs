use crate::wire::{PROTOBUF, accepts_protobuf};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use iot_contracts::registry::{RegistryDevice, RegistrySchema, RegistrySensor, RegistrySnapshot};
use prost::Message;
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

pub const PATH: &str = "/internal/v1/registry";

pub struct Assignment {
    pub tenant: Uuid,
    pub gateway: Uuid,
}

pub fn valid_token(token: &str) -> bool {
    token.len() == 48
        && token
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let authorization = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (prefix, token) = authorization.split_once(' ')?;
    prefix.eq_ignore_ascii_case("Bearer").then_some(token)
}

pub async fn authorize(
    transaction: &mut Transaction<'_, Postgres>,
    headers: &HeaderMap,
) -> Result<Option<Assignment>, sqlx::Error> {
    let Some(token) = bearer_token(headers).filter(|token| valid_token(token)) else {
        return Ok(None);
    };
    let digest = Sha256::digest(token.as_bytes());
    let Some((tenant, gateway)) = sqlx::query_as::<_, (Uuid, Uuid)>(
        "SELECT tenant_id, gateway_id FROM registry.gateway_credentials WHERE token_digest = $1",
    )
    .bind(&digest[..])
    .fetch_optional(&mut **transaction)
    .await?
    else {
        return Ok(None);
    };
    // This setting is transaction-local and is reset as the transaction ends.
    sqlx::query("SELECT set_config('iot.tenant_id', $1, true)")
        .bind(tenant.to_string())
        .execute(&mut **transaction)
        .await?;
    let active = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT FROM registry.gateways g JOIN registry.tenants t USING (tenant_id)
          WHERE g.tenant_id=$1 AND g.gateway_id=$2 AND g.status='active' AND t.status='active')",
    )
    .bind(tenant)
    .bind(gateway)
    .fetch_one(&mut **transaction)
    .await?;
    Ok(active.then_some(Assignment { tenant, gateway }))
}

#[derive(sqlx::FromRow)]
struct SnapshotRow {
    device_id: Uuid,
    broker_client_id: String,
    sensor_id: Option<Uuid>,
    type_code: Option<String>,
    canonical_unit: Option<String>,
    sampling_period_ms: Option<i32>,
    schema_version: Option<i32>,
    protobuf_contract: Option<String>,
    validator_revision: Option<String>,
    min_value: Option<f64>,
    max_value: Option<f64>,
}

async fn snapshot(
    pool: &PgPool,
    headers: &HeaderMap,
) -> Result<Option<RegistrySnapshot>, sqlx::Error> {
    if !bearer_token(headers).is_some_and(valid_token) {
        return Ok(None);
    }
    let mut transaction = pool.begin().await?;
    sqlx::query("SET TRANSACTION READ ONLY")
        .execute(&mut *transaction)
        .await?;
    let Some(assignment) = authorize(&mut transaction, headers).await? else {
        return Ok(None);
    };
    let rows = sqlx::query_as::<_, SnapshotRow>(
        "SELECT d.device_id, d.broker_client_id, s.sensor_id, s.type_code,
                t.canonical_unit, s.sampling_period_ms, v.schema_version, v.protobuf_contract,
                v.validator_revision, v.min_value, v.max_value
         FROM registry.devices d
         LEFT JOIN registry.sensors s
           ON s.tenant_id=d.tenant_id AND s.device_id=d.device_id AND s.status='active'
         LEFT JOIN registry.sensor_types t ON t.type_code=s.type_code
         LEFT JOIN registry.sensor_schema_versions v ON v.type_code=t.type_code AND v.accepted
         WHERE d.tenant_id=$1 AND d.gateway_id=$2 AND d.status='active'
         ORDER BY d.device_id, s.sensor_id, v.schema_version",
    )
    .bind(assignment.tenant)
    .bind(assignment.gateway)
    .fetch_all(&mut *transaction)
    .await?;
    transaction.commit().await?;

    let mut devices: Vec<RegistryDevice> = Vec::new();
    for row in rows {
        let device_id = row.device_id.to_string();
        if devices
            .last()
            .is_none_or(|device| device.device_id != device_id)
        {
            devices.push(RegistryDevice {
                device_id,
                broker_client_id: row.broker_client_id,
                sensors: Vec::new(),
            });
        }
        if let (Some(sensor_id), Some(device)) = (row.sensor_id, devices.last_mut()) {
            let sensor_id = sensor_id.to_string();
            if device
                .sensors
                .last()
                .is_none_or(|sensor| sensor.sensor_id != sensor_id)
            {
                device.sensors.push(RegistrySensor {
                    sensor_id,
                    type_code: row.type_code.ok_or_else(incomplete_registry)?,
                    unit: row.canonical_unit.ok_or_else(incomplete_registry)?,
                    sampling_period_ms: positive_u32(row.sampling_period_ms)?,
                    accepted_schemas: Vec::new(),
                });
            }
            if let Some(sensor) = device.sensors.last_mut()
                && row.schema_version.is_some()
            {
                sensor.accepted_schemas.push(RegistrySchema {
                    version: positive_u32(row.schema_version)?,
                    protobuf_contract: row.protobuf_contract.ok_or_else(incomplete_registry)?,
                    validator_revision: row.validator_revision.ok_or_else(incomplete_registry)?,
                    min_value: row.min_value.ok_or_else(incomplete_registry)?,
                    max_value: row.max_value.ok_or_else(incomplete_registry)?,
                });
            }
        }
    }
    Ok(Some(RegistrySnapshot {
        format_version: 1,
        tenant_id: assignment.tenant.to_string(),
        gateway_id: assignment.gateway.to_string(),
        devices,
    }))
}

fn positive_u32(value: Option<i32>) -> Result<u32, sqlx::Error> {
    value
        .and_then(|number| u32::try_from(number).ok())
        .ok_or_else(incomplete_registry)
}

fn incomplete_registry() -> sqlx::Error {
    sqlx::Error::Protocol("incomplete registry row".into())
}

pub async fn get(State(pool): State<PgPool>, headers: HeaderMap) -> Response {
    if !accepts_protobuf(&headers) {
        return StatusCode::NOT_ACCEPTABLE.into_response();
    }
    let payload = match snapshot(&pool, &headers).await {
        Ok(Some(snapshot)) => snapshot.encode_to_vec(),
        Ok(None) => {
            return (
                StatusCode::UNAUTHORIZED,
                [(header::WWW_AUTHENTICATE, "Bearer")],
            )
                .into_response();
        }
        Err(_) => {
            eprintln!("gateway registry request failed");
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
    };
    let etag = format!("\"{:x}\"", Sha256::digest(&payload));
    if headers
        .get(header::IF_NONE_MATCH)
        .is_some_and(|version| version.as_bytes() == etag.as_bytes())
    {
        return (StatusCode::NOT_MODIFIED, [(header::ETAG, etag)]).into_response();
    }
    (
        [
            (header::ETAG, etag),
            (header::CONTENT_TYPE, PROTOBUF.to_owned()),
        ],
        payload,
    )
        .into_response()
}
