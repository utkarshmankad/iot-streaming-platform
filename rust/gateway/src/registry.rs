use crate::{PROTOBUF, canonical_uuid, metrics::ChannelHealth, millis, now_ms, read_bounded};
use iot_contracts::{
    registry::{CachedRegistry, RegistrySnapshot},
    sensor_limits,
};
use prost::Message;
use reqwest::{Client, StatusCode, Url, header};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering::Relaxed},
    time::Duration,
};
use tokio::sync::watch;

const MAX_BYTES: usize = 1024 * 1024;
const GATEWAY: &str = "00000000-0000-4000-8000-000000000001";
const CONTRACT: &str = "iot.telemetry.v1.TelemetryEvent";

pub struct Scope {
    pub tenant: &'static str,
    pub token: String,
    pub mqtt_principal: &'static str,
    pub mqtt_password: String,
    pub cache_path: PathBuf,
    pub health: ChannelHealth,
}

#[derive(Clone)]
pub struct Assignment {
    pub device: String,
    pub sensor: String,
    pub type_range: (f64, f64),
    pub registry_range: (f64, f64),
}

pub struct Snapshot {
    etag: String,
    pub assignments: HashMap<String, Assignment>,
}

fn verify(tenant: &str, etag: &str, body: &[u8]) -> Option<Snapshot> {
    if body.len() > MAX_BYTES || etag != format!("\"{:x}\"", Sha256::digest(body)) {
        return None;
    }
    let snapshot = RegistrySnapshot::decode(body).ok()?;
    if snapshot.format_version != 1
        || snapshot.tenant_id != tenant
        || snapshot.gateway_id != GATEWAY
    {
        return None;
    }
    let mut devices = HashSet::new();
    let mut sensors = HashSet::new();
    let mut assignments = HashMap::new();
    for device in snapshot.devices {
        if !canonical_uuid(&device.device_id)
            || !devices.insert(device.device_id.clone())
            || device.broker_client_id.trim().is_empty()
        {
            return None;
        }
        for sensor in device.sensors {
            if !canonical_uuid(&sensor.sensor_id)
                || !sensors.insert(sensor.sensor_id.clone())
                || sensor.type_code.trim().is_empty()
                || sensor.unit.trim().is_empty()
                || sensor.sampling_period_ms == 0
            {
                return None;
            }
            let mut versions = HashSet::new();
            for schema in &sensor.accepted_schemas {
                if schema.version == 0
                    || !versions.insert(schema.version)
                    || schema.protobuf_contract.trim().is_empty()
                    || schema.validator_revision.trim().is_empty()
                    || !schema.min_value.is_finite()
                    || !schema.max_value.is_finite()
                    || schema.min_value > schema.max_value
                {
                    return None;
                }
            }
            if let (Some(type_range), Some(schema)) = (
                sensor_limits(&sensor.type_code),
                sensor.accepted_schemas.iter().find(|schema| {
                    schema.version == 1
                        && schema.protobuf_contract == CONTRACT
                        && schema.validator_revision == "1"
                }),
            ) {
                assignments.insert(
                    format!("iot/v1/{tenant}/{}/{}", device.device_id, sensor.sensor_id),
                    Assignment {
                        device: device.device_id.clone(),
                        sensor: sensor.sensor_id,
                        type_range,
                        registry_range: (schema.min_value, schema.max_value),
                    },
                );
            }
        }
    }
    Some(Snapshot {
        etag: etag.to_owned(),
        assignments,
    })
}

pub fn cached(scope: &Scope) -> Option<Arc<Snapshot>> {
    let mut body = Vec::new();
    let file = File::open(&scope.cache_path).ok()?;
    let contact = file
        .metadata()
        .and_then(|meta| meta.modified())
        .map_or(0, millis);
    file.take((MAX_BYTES + 101) as u64)
        .read_to_end(&mut body)
        .ok()?;
    if body.len() > MAX_BYTES + 100 {
        return None;
    }
    let envelope = CachedRegistry::decode(body.as_slice()).ok()?;
    let verified = verify(scope.tenant, &envelope.etag, &envelope.body)?;
    scope.health.registry_contact_ms.store(contact, Relaxed);
    Some(Arc::new(verified))
}

fn persist(path: &Path, envelope: CachedRegistry) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("registry cache needs a parent directory"))?;
    fs::create_dir_all(parent)?;
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    staged.write_all(&envelope.encode_to_vec())?;
    staged.as_file().sync_all()?;
    staged.persist(path)?;
    Ok(())
}

pub async fn refresh(
    scope: Arc<Scope>,
    client: Client,
    endpoint: Url,
    cache: watch::Sender<Option<Arc<Snapshot>>>,
) {
    let mut interval = tokio::time::interval(Duration::from_secs(30));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        let etag = cache
            .borrow()
            .as_ref()
            .map(|snapshot| snapshot.etag.clone());
        let mut request = client
            .get(endpoint.clone())
            .bearer_auth(&scope.token)
            .header(header::ACCEPT, PROTOBUF);
        if let Some(etag) = &etag {
            request = request.header(header::IF_NONE_MATCH, etag);
        }
        let Ok(response) = request.send().await else {
            continue;
        };
        match response.status() {
            StatusCode::OK => {
                let etag = response
                    .headers()
                    .get(header::ETAG)
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_owned);
                if let Some(etag) = etag
                    && let Some(body) = read_bounded(response, MAX_BYTES).await
                    && let Some(snapshot) = verify(scope.tenant, &etag, &body)
                {
                    let path = scope.cache_path.clone();
                    let persisted = tokio::task::spawn_blocking(move || {
                        persist(&path, CachedRegistry { etag, body })
                    })
                    .await;
                    match persisted {
                        Ok(Ok(())) => {
                            cache.send_replace(Some(Arc::new(snapshot)));
                            scope.health.registry_contact_ms.store(now_ms(), Relaxed);
                        }
                        _ => eprintln!(
                            "Gateway could not persist registry cache for tenant {}",
                            scope.tenant
                        ),
                    }
                }
            }
            StatusCode::NOT_MODIFIED if etag.is_some() => {
                scope.health.registry_contact_ms.store(now_ms(), Relaxed);
            }
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                cache.send_replace(None);
                scope.health.registry_contact_ms.store(0, Relaxed);
                if let Err(error) = fs::remove_file(&scope.cache_path)
                    && error.kind() != io::ErrorKind::NotFound
                {
                    eprintln!(
                        "Gateway could not remove revoked registry cache for tenant {}",
                        scope.tenant
                    );
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TENANTS;

    #[test]
    fn accepts_only_cache_bytes_bound_to_the_expected_scope() -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        let scope = Scope {
            tenant: TENANTS[0],
            token: String::new(),
            mqtt_principal: "gateway-a",
            mqtt_password: String::new(),
            cache_path: directory.path().join("demo-a.pb"),
            health: ChannelHealth::default(),
        };
        let mut snapshot = RegistrySnapshot {
            tenant_id: scope.tenant.to_owned(),
            gateway_id: GATEWAY.to_owned(),
            format_version: 1,
            devices: Vec::new(),
        };
        let body = snapshot.encode_to_vec();
        let etag = format!("\"{:x}\"", Sha256::digest(&body));
        persist(
            &scope.cache_path,
            CachedRegistry {
                etag: etag.clone(),
                body,
            },
        )?;
        assert!(cached(&scope).is_some());

        snapshot.tenant_id = TENANTS[1].to_owned();
        let body = snapshot.encode_to_vec();
        assert!(verify(scope.tenant, &etag, &body).is_none());
        let etag = format!("\"{:x}\"", Sha256::digest(&body));
        assert!(verify(scope.tenant, &etag, &body).is_none());
        Ok(())
    }
}
