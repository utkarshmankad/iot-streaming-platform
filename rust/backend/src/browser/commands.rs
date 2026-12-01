use super::{
    command_store::{self, Ack, Draft},
    problem::Problem,
    reads,
    session::{Browser, reply},
};
use crate::{metrics::Metrics, registry, wire};
use axum::{
    Extension, Json,
    body::Body,
    extract::{Path, State, rejection::JsonRejection},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Utc};
use iot_contracts::control::{
    PendingCommand, PendingCommands, SamplingAcknowledgment, SamplingCommand,
};
use prost::Message;
use serde::Deserialize;
use serde_json::json;
use sqlx::{PgPool, Postgres, Transaction};
use std::{sync::Arc, time::SystemTime};
use uuid::Uuid;

#[derive(Deserialize)]
pub struct Toggle {
    enabled: Option<bool>,
}

pub async fn create(
    State(browser): State<Arc<Browser>>,
    headers: HeaderMap,
    Path(sensor): Path<String>,
    input: Result<Json<Toggle>, JsonRejection>,
) -> Result<Response, Problem> {
    let (_, principal) = browser.principal(&headers, true)?;
    let sensor = Uuid::parse_str(&sensor).map_err(|_| Problem::invalid_request())?;
    let key = headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok())
        .ok_or_else(Problem::invalid_request)?;
    let Json(toggle) = input.map_err(|_| Problem::invalid_request())?;
    let tenant = principal.tenant_id;
    if headers
        .get("x-iot-tenant")
        .is_some_and(|value| value.as_bytes() != tenant.to_string().as_bytes())
    {
        return Err(Problem::session_changed());
    }
    let mut tx = transaction(&browser.pool)
        .await
        .map_err(|_| Problem::unavailable())?;
    if reads::role(&mut tx, &principal).await? != "operator" {
        return Err(Problem::forbidden());
    }
    if browser.restore_hold {
        return Err(Problem::recovery_hold());
    }
    let enabled = toggle
        .enabled
        .filter(|_| {
            (1..=128).contains(&key.len()) && key.bytes().all(|b| (b'!'..=b'~').contains(&b))
        })
        .ok_or_else(|| {
            Problem::bad(
                "INVALID_COMMAND",
                "Provide a sampling state and a valid idempotency key.",
            )
        })?;
    let command = command_store::create(
        &mut tx,
        Draft {
            tenant,
            operator: principal.operator_id,
            sensor,
            key,
            enabled,
            ttl_ms: browser.command_ttl_ms,
        },
    )
    .await
    .map_err(|_| Problem::unavailable())?
    .ok_or_else(Problem::missing)?;
    if command.requested_enabled != enabled {
        return Err(Problem::idempotency_conflict());
    }
    tx.commit().await.map_err(|_| Problem::unavailable())?;
    let mut response = reply(json!({
        "commandId":command.command_id,"sensorId":command.sensor_id,"version":command.version,
        "requestedEnabled":enabled,"status":"pending","createdAt":command.created_at,"expiresAt":command.expires_at
    }));
    *response.status_mut() = StatusCode::ACCEPTED;
    let location = HeaderValue::from_str(&format!("/api/v1/commands/{}", command.command_id))
        .map_err(|_| Problem::unavailable())?;
    response.headers_mut().insert(header::LOCATION, location);
    Ok(response)
}

pub async fn status(
    State(browser): State<Arc<Browser>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, Problem> {
    let (_, principal) = browser.principal(&headers, false)?;
    let id = Uuid::parse_str(&id).map_err(|_| Problem::invalid_request())?;
    let mut tx = transaction(&browser.pool)
        .await
        .map_err(|_| Problem::unavailable())?;
    reads::role(&mut tx, &principal).await?;
    let now = SystemTime::now().into();
    let command = command_store::expire_and_read(&mut tx, principal.tenant_id, id, now)
        .await
        .map_err(|_| Problem::unavailable())?
        .ok_or_else(Problem::command_missing)?;
    tx.commit().await.map_err(|_| Problem::unavailable())?;
    let status = command.status_at(now);
    let resolved = command
        .resolved_at
        .or_else(|| (status == "expired").then_some(command.expires_at));
    let mut body = json!({
        "commandId":command.command_id,"sensorId":command.sensor_id,"version":command.version,
        "requestedEnabled":command.requested_enabled,"status":status,"createdAt":command.created_at,
        "expiresAt":command.expires_at,"confirmedEnabled":command.actual_enabled,"resolvedAt":resolved
    });
    if let Some(reason) = command_store::reason(status) {
        body["reasonCode"] = json!(reason);
    }
    Ok(reply(body))
}

pub async fn pending(State(browser): State<Arc<Browser>>, headers: HeaderMap) -> Response {
    if !wire::accepts_protobuf(&headers) {
        return StatusCode::NOT_ACCEPTABLE.into_response();
    }
    if browser.restore_hold {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    match pending_reply(&browser.pool, headers).await {
        Ok(Some(bytes)) => ([(header::CONTENT_TYPE, wire::PROTOBUF)], bytes).into_response(),
        Ok(None) => StatusCode::UNAUTHORIZED.into_response(),
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

async fn pending_reply(pool: &PgPool, headers: HeaderMap) -> Result<Option<Vec<u8>>, sqlx::Error> {
    if registry::bearer_token(&headers).is_none() {
        return Ok(None);
    }
    let mut tx = transaction(pool).await?;
    let Some(scope) = registry::authorize(&mut tx, &headers).await? else {
        return Ok(None);
    };
    let mut response = PendingCommands::default();
    for row in command_store::pending(&mut tx, scope, SystemTime::now().into()).await? {
        let version = u64::try_from(row.version)
            .map_err(|_| sqlx::Error::Protocol("invalid command version".into()))?;
        response.commands.push(PendingCommand {
            device_id: row.device_id.to_string(),
            command: Some(SamplingCommand {
                schema_version: 1,
                command_id: row.command_id.to_string(),
                sensor_id: row.sensor_id.to_string(),
                version,
                enabled: Some(row.requested_enabled),
                expires_at_ms: row.expires_at.timestamp_millis(),
            }),
        });
    }
    tx.commit().await?;
    Ok(Some(response.encode_to_vec()))
}

pub async fn acknowledge(
    State(browser): State<Arc<Browser>>,
    Extension(metrics): Extension<Arc<Metrics>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Body,
) -> StatusCode {
    if !wire::protobuf_content_type(&headers) {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE;
    }
    let Ok(id) = Uuid::parse_str(&id) else {
        return StatusCode::BAD_REQUEST;
    };
    if browser.restore_hold {
        return StatusCode::SERVICE_UNAVAILABLE;
    }
    match apply_ack(&browser.pool, headers, id, body, &metrics).await {
        Ok(status) => status,
        Err(_) => StatusCode::SERVICE_UNAVAILABLE,
    }
}

async fn apply_ack(
    pool: &PgPool,
    headers: HeaderMap,
    id: Uuid,
    body: Body,
    metrics: &Metrics,
) -> Result<StatusCode, sqlx::Error> {
    if registry::bearer_token(&headers).is_none() {
        return Ok(StatusCode::UNAUTHORIZED);
    }
    let mut tx = transaction(pool).await?;
    let Some(scope) = registry::authorize(&mut tx, &headers).await? else {
        return Ok(StatusCode::UNAUTHORIZED);
    };
    let ack: SamplingAcknowledgment = match wire::read(body, 4096).await {
        Ok(ack) => ack,
        Err(status) => return Ok(status),
    };
    let received: DateTime<Utc> = SystemTime::now().into();
    if ack.schema_version != 1
        || ack.command_id != id.to_string()
        || wire::canonical_uuid(&ack.sensor_id).is_none()
        || ack.version == 0
        || i64::try_from(ack.version).is_err()
        || ack.enabled.is_none()
        || ack.applied_at_ms <= 0
    {
        return Ok(StatusCode::BAD_REQUEST);
    }
    let outcome = command_store::acknowledge(&mut tx, scope, id, &ack, received).await?;
    tx.commit().await?;
    Ok(match outcome {
        Ack::Accepted(timing) => {
            if let Some(seconds) = timing {
                metrics.record_acknowledgment(seconds);
            }
            StatusCode::NO_CONTENT
        }
        Ack::Missing => StatusCode::NOT_FOUND,
        Ack::Conflict => StatusCode::CONFLICT,
    })
}

async fn transaction(pool: &PgPool) -> Result<Transaction<'_, Postgres>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET LOCAL statement_timeout = '5s'")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}
