use crate::{database, registry};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::{env, fs};
use tempfile::NamedTempFile;
use uuid::Uuid;

const DEMO_SQL: &str = include_str!("../../../backend/src/main/resources/db/demo/registry.sql");

#[derive(sqlx::FromRow)]
struct AssignmentRow {
    tenant_id: Uuid,
    credential_ref: String,
    device_id: Uuid,
    mqtt_principal_ref: String,
    broker_client_id: String,
    sensor_id: Uuid,
    type_code: String,
    sampling_period_ms: i32,
}

pub async fn run() -> io::Result<()> {
    let token_a = database::required("IOT_REGISTRY_GATEWAY_A_TOKEN")?;
    let token_b = database::required("IOT_REGISTRY_GATEWAY_B_TOKEN")?;
    if token_a == token_b || !registry::valid_token(&token_a) || !registry::valid_token(&token_b) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "distinct generated registry gateway credentials are required",
        ));
    }
    let streams = env::var("IOT_REGISTRY_STREAMS_PER_TYPE")
        .unwrap_or_else(|_| "1".into())
        .parse::<u16>()
        .ok()
        .filter(|count| (1..=1000).contains(count))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "streams per type must be 1–1000",
            )
        })?;
    let target = env::var_os("IOT_REGISTRY_ACL")
        .map_or_else(|| PathBuf::from("/var/lib/iot/registry.acl"), PathBuf::from);
    let target = std::path::absolute(target)?;
    let pool = database::pool("iot_migrate", "IOT_REGISTRY_MIGRATE_PASSWORD").await?;
    let rows = provision(&pool, streams, &token_a, &token_b)
        .await
        .map_err(|_| {
            io::Error::other(
                "registry provisioning failed; apply the existing database migrations first",
            )
        })?;
    let (acl, assignments) = projection(rows);
    write_projection(&target.with_file_name("simulator.tsv"), &assignments)?;
    write_projection(&target, &acl)
}

async fn provision(
    pool: &PgPool,
    streams: u16,
    token_a: &str,
    token_b: &str,
) -> Result<Vec<AssignmentRow>, sqlx::Error> {
    let mut transaction = pool.begin().await?;
    sqlx::query("SELECT set_config('iot.demo_streams_per_type', $1, true)")
        .bind(streams.to_string())
        .execute(&mut *transaction)
        .await?;
    sqlx::raw_sql(DEMO_SQL).execute(&mut *transaction).await?;
    for (name, token) in [("gateway-a", token_a), ("gateway-b", token_b)] {
        let digest = Sha256::digest(token.as_bytes());
        sqlx::query(
            "INSERT INTO registry.gateway_credentials (token_digest, tenant_id, gateway_id)
             SELECT $1, tenant_id, gateway_id FROM registry.gateways WHERE credential_ref=$2
             ON CONFLICT (tenant_id, gateway_id) DO UPDATE SET token_digest=excluded.token_digest",
        )
        .bind(&digest[..])
        .bind(name)
        .execute(&mut *transaction)
        .await?;
    }
    let rows = sqlx::query_as::<_, AssignmentRow>(
        "SELECT g.tenant_id, g.credential_ref, d.device_id, d.mqtt_principal_ref,
                d.broker_client_id, s.sensor_id, s.type_code, s.sampling_period_ms
         FROM registry.gateways g JOIN registry.tenants t USING (tenant_id)
         JOIN registry.devices d ON d.tenant_id=g.tenant_id AND d.gateway_id=g.gateway_id
         JOIN registry.sensors s ON s.tenant_id=d.tenant_id AND s.device_id=d.device_id
         WHERE t.status='active' AND g.status='active' AND d.status='active' AND s.status='active'
         ORDER BY g.tenant_id, g.gateway_id, d.device_id, s.sensor_id",
    )
    .fetch_all(&mut *transaction)
    .await?;
    transaction.commit().await?;
    Ok(rows)
}

fn projection(rows: Vec<AssignmentRow>) -> (String, String) {
    let mut assignments = String::new();
    let mut principals = BTreeMap::from([(
        "scaffold_health".into(),
        vec![
            "topic read iot/scaffold/health".into(),
            "topic read $SYS/broker/#".into(),
        ],
    )]);
    for row in rows {
        let root = format!(
            "iot/v1/{}/{}/{}/",
            row.tenant_id, row.device_id, row.sensor_id
        );
        if matches!(row.mqtt_principal_ref.as_str(), "device-a" | "device-b") {
            assignments.push_str(&format!(
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                row.tenant_id,
                row.device_id,
                row.broker_client_id,
                row.mqtt_principal_ref,
                row.sensor_id,
                row.type_code,
                row.sampling_period_ms
            ));
        }
        let gateway = principals.entry(row.credential_ref).or_default();
        for kind in ["telemetry", "heartbeat", "command-ack"] {
            gateway.push(format!("topic read {root}{kind}"));
        }
        for kind in ["receipt", "command"] {
            gateway.push(format!("topic write {root}{kind}"));
        }
        let device = principals.entry(row.mqtt_principal_ref).or_default();
        for kind in ["telemetry", "heartbeat", "command-ack"] {
            device.push(format!("topic write {root}{kind}"));
        }
        for kind in ["receipt", "command"] {
            device.push(format!("topic read {root}{kind}"));
        }
    }
    let mut acl = String::new();
    for (name, rules) in principals {
        acl.push_str(&format!("user {name}\n"));
        for rule in rules {
            acl.push_str(&rule);
            acl.push('\n');
        }
        acl.push('\n');
    }
    (acl, assignments)
}

fn write_projection(path: &Path, content: &str) -> io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "registry projection path needs a parent",
        )
    })?;
    fs::create_dir_all(parent)?;
    let mut pending = NamedTempFile::new_in(parent)?;
    pending.write_all(content.as_bytes())?;
    pending
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o640))?;
    pending.persist(path).map_err(|error| error.error)?;
    Ok(())
}
