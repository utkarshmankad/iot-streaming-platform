use crate::{registry::Assignment, wire};
use chrono::{DateTime, Duration, Utc};
use iot_contracts::control::SamplingAcknowledgment;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

#[derive(sqlx::FromRow)]
pub(super) struct Command {
    pub command_id: Uuid,
    pub sensor_id: Uuid,
    pub device_id: Uuid,
    pub version: i64,
    pub requested_enabled: bool,
    pub status: String,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub resolved_at: Option<DateTime<Utc>>,
    pub applied_at: Option<DateTime<Utc>>,
    pub actual_enabled: Option<bool>,
}

impl Command {
    pub fn status_at(&self, at: DateTime<Utc>) -> &str {
        if self.status == "pending" && at >= self.expires_at {
            "expired"
        } else {
            &self.status
        }
    }
}

pub(super) fn reason(status: &str) -> Option<&'static str> {
    match status {
        "superseded" => Some("NEWER_COMMAND"),
        "expired" => Some("COMMAND_EXPIRED"),
        "failed" => Some("STATE_MISMATCH"),
        _ => None,
    }
}

pub(super) struct Draft<'a> {
    pub tenant: Uuid,
    pub operator: Uuid,
    pub sensor: Uuid,
    pub key: &'a str,
    pub enabled: bool,
    pub ttl_ms: i64,
}

pub(super) async fn create(
    tx: &mut Transaction<'_, Postgres>,
    draft: Draft<'_>,
) -> Result<Option<Command>, sqlx::Error> {
    let Draft {
        tenant,
        operator,
        sensor,
        key,
        enabled,
        ttl_ms,
    } = draft;
    let Some((device, gateway)) = sqlx::query_as::<_, (Uuid, Uuid)>(
        "SELECT d.device_id,d.gateway_id FROM registry.sensors s
         JOIN registry.devices d USING (tenant_id,device_id)
         JOIN registry.gateways g USING (tenant_id,gateway_id)
         WHERE s.tenant_id=$1 AND s.sensor_id=$2 AND s.status='active'
           AND d.status='active' AND g.status='active'",
    )
    .bind(tenant)
    .bind(sensor)
    .fetch_optional(&mut **tx)
    .await?
    else {
        return Ok(None);
    };

    sqlx::query("INSERT INTO registry.sensor_state (tenant_id,sensor_id) VALUES ($1,$2) ON CONFLICT DO NOTHING")
        .bind(tenant).bind(sensor).execute(&mut **tx).await?;
    let last = lock_sensor(tx, tenant, sensor).await?;
    let prior = sqlx::query_as::<_, Command>(
        "SELECT * FROM registry.commands
         WHERE tenant_id=$1 AND operator_id=$2 AND sensor_id=$3 AND idempotency_key=$4",
    )
    .bind(tenant)
    .bind(operator)
    .bind(sensor)
    .bind(key)
    .fetch_optional(&mut **tx)
    .await?;
    if prior.is_some() {
        return Ok(prior);
    }

    let now = DateTime::<Utc>::from_timestamp_millis(wire::now_ms()?)
        .ok_or_else(|| sqlx::Error::Protocol("invalid command creation time".into()))?;
    sqlx::query(
        "UPDATE registry.commands
         SET status=CASE WHEN expires_at<=$1 THEN 'expired' ELSE 'superseded' END,
             resolved_at=least(expires_at,$1),
             reason_code=CASE WHEN expires_at<=$1 THEN 'COMMAND_EXPIRED' ELSE 'NEWER_COMMAND' END
         WHERE tenant_id=$2 AND sensor_id=$3 AND status='pending'",
    )
    .bind(now)
    .bind(tenant)
    .bind(sensor)
    .execute(&mut **tx)
    .await?;
    let version = last
        .checked_add(1)
        .ok_or_else(|| sqlx::Error::Protocol("command version limit reached".into()))?;
    sqlx::query("UPDATE registry.sensor_state SET command_version=$1,desired_enabled=$2 WHERE tenant_id=$3 AND sensor_id=$4")
        .bind(version).bind(enabled).bind(tenant).bind(sensor).execute(&mut **tx).await?;
    let command = sqlx::query_as::<_, Command>(
        "INSERT INTO registry.commands
          (tenant_id,command_id,sensor_id,device_id,gateway_id,operator_id,idempotency_key,
           version,requested_enabled,created_at,expires_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) RETURNING *",
    )
    .bind(tenant)
    .bind(Uuid::new_v4())
    .bind(sensor)
    .bind(device)
    .bind(gateway)
    .bind(operator)
    .bind(key)
    .bind(version)
    .bind(enabled)
    .bind(now)
    .bind(now + Duration::milliseconds(ttl_ms))
    .fetch_one(&mut **tx)
    .await?;
    Ok(Some(command))
}

async fn lock_sensor(
    tx: &mut Transaction<'_, Postgres>,
    tenant: Uuid,
    sensor: Uuid,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT command_version FROM registry.sensor_state WHERE tenant_id=$1 AND sensor_id=$2 FOR UPDATE",
    ).bind(tenant).bind(sensor).fetch_one(&mut **tx).await
}

async fn find(
    tx: &mut Transaction<'_, Postgres>,
    tenant: Uuid,
    id: Uuid,
) -> Result<Option<Command>, sqlx::Error> {
    sqlx::query_as("SELECT * FROM registry.commands WHERE tenant_id=$1 AND command_id=$2")
        .bind(tenant)
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
}

pub(super) async fn expire_and_read(
    tx: &mut Transaction<'_, Postgres>,
    tenant: Uuid,
    id: Uuid,
    now: DateTime<Utc>,
) -> Result<Option<Command>, sqlx::Error> {
    sqlx::query(
        "UPDATE registry.commands
         SET status='expired',resolved_at=expires_at,reason_code='COMMAND_EXPIRED'
         WHERE tenant_id=$1 AND command_id=$2 AND status='pending' AND expires_at<=$3",
    )
    .bind(tenant)
    .bind(id)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    find(tx, tenant, id).await
}

pub(super) async fn pending(
    tx: &mut Transaction<'_, Postgres>,
    scope: Assignment,
    now: DateTime<Utc>,
) -> Result<Vec<Command>, sqlx::Error> {
    sqlx::query(
        "UPDATE registry.commands
         SET status='expired',resolved_at=expires_at,reason_code='COMMAND_EXPIRED'
         WHERE tenant_id=$1 AND gateway_id=$2 AND status='pending' AND expires_at<=$3",
    )
    .bind(scope.tenant)
    .bind(scope.gateway)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    sqlx::query_as(
        "SELECT c.* FROM registry.commands c
         JOIN registry.sensors s USING (tenant_id,sensor_id,device_id)
         JOIN registry.devices d USING (tenant_id,device_id,gateway_id)
         WHERE c.tenant_id=$1 AND c.gateway_id=$2 AND c.status='pending' AND c.expires_at>$3
           AND s.status='active' AND d.status='active'
         ORDER BY c.expires_at,c.command_id LIMIT 100",
    )
    .bind(scope.tenant)
    .bind(scope.gateway)
    .bind(now)
    .fetch_all(&mut **tx)
    .await
}

pub(super) enum Ack {
    Accepted(Option<f64>),
    Missing,
    Conflict,
}

pub(super) async fn acknowledge(
    tx: &mut Transaction<'_, Postgres>,
    scope: Assignment,
    id: Uuid,
    ack: &SamplingAcknowledgment,
    received: DateTime<Utc>,
) -> Result<Ack, sqlx::Error> {
    let Some(sensor) = sqlx::query_scalar::<_, Uuid>(
        "SELECT c.sensor_id FROM registry.commands c
         JOIN registry.sensors s USING (tenant_id,sensor_id,device_id)
         JOIN registry.devices d USING (tenant_id,device_id,gateway_id)
         WHERE c.tenant_id=$1 AND c.command_id=$2 AND c.gateway_id=$3
           AND s.status='active' AND d.status='active'",
    )
    .bind(scope.tenant)
    .bind(id)
    .bind(scope.gateway)
    .fetch_optional(&mut **tx)
    .await?
    else {
        return Ok(Ack::Missing);
    };
    lock_sensor(tx, scope.tenant, sensor).await?;
    let command = find(tx, scope.tenant, id)
        .await?
        .ok_or(sqlx::Error::RowNotFound)?;
    let Some(applied) = DateTime::<Utc>::from_timestamp_millis(ack.applied_at_ms) else {
        return Ok(Ack::Conflict);
    };
    if ack.sensor_id != sensor.to_string()
        || i64::try_from(ack.version).ok() != Some(command.version)
        || applied < command.created_at
        || applied >= command.expires_at
        || applied > received
    {
        return Ok(Ack::Conflict);
    }
    let actual = ack
        .enabled
        .ok_or_else(|| sqlx::Error::Protocol("acknowledgment lost its state".into()))?;
    if let Some(prior_at) = command.applied_at {
        return Ok(
            if prior_at == applied && command.actual_enabled == Some(actual) {
                Ack::Accepted(None)
            } else {
                Ack::Conflict
            },
        );
    }
    let status = match command.status_at(received) {
        "pending" if actual == command.requested_enabled => "applied",
        "pending" => "failed",
        status => status,
    };
    let resolved = command.resolved_at.unwrap_or(if status == "expired" {
        command.expires_at
    } else {
        received
    });
    sqlx::query(
        "UPDATE registry.commands
         SET status=$1,resolved_at=$2,reason_code=$3,ack_received_at=$4,applied_at=$5,actual_enabled=$6
         WHERE tenant_id=$7 AND command_id=$8",
    ).bind(status).bind(resolved).bind(reason(status)).bind(received).bind(applied).bind(actual)
        .bind(scope.tenant).bind(id).execute(&mut **tx).await?;
    sqlx::query(
        "UPDATE registry.sensor_state SET confirmed_enabled=$1,applied_version=$2
         WHERE tenant_id=$3 AND sensor_id=$4 AND applied_version<$2",
    )
    .bind(actual)
    .bind(command.version)
    .bind(scope.tenant)
    .bind(sensor)
    .execute(&mut **tx)
    .await?;
    let latency = (status == "applied")
        .then(|| (received - command.created_at).num_milliseconds().max(0) as f64 / 1000.0);
    Ok(Ack::Accepted(latency))
}
