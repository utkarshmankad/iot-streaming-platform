#![forbid(unsafe_code)]

mod commands;
mod delivery;
mod heartbeat;
mod metrics;
mod mqtt;
mod registry;
mod spool;

use axum::{Json, Router, routing::get};
use reqwest::{Client, Method, RequestBuilder, Response, Url, header};
use spool::Spool;
use std::{
    collections::BTreeMap,
    env,
    error::Error,
    hash::{DefaultHasher, Hash, Hasher},
    io,
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::{Mutex, watch};
use uuid::Uuid;

const PROTOBUF: &str = "application/x-protobuf";
const TENANTS: [&str; 2] = [
    "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
    "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
];
type SharedSpool = Arc<Mutex<Spool>>;

#[derive(Clone)]
struct Link {
    scope: Arc<registry::Scope>,
    client: Client,
    endpoint: Url,
    cache: watch::Receiver<Option<Arc<registry::Snapshot>>>,
    spool: SharedSpool,
}

impl Link {
    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        let url = self.endpoint.join(path).expect("valid internal API path");
        self.client
            .request(method, url)
            .bearer_auth(&self.scope.token)
    }
}

pub async fn router() -> Result<Router, Box<dyn Error + Send + Sync>> {
    let app = Router::new().route("/actuator/health/readiness", get(readiness));
    let Some(registry_url) = env::var_os("IOT_REGISTRY_URL") else {
        return Ok(app);
    };
    let endpoint = Url::parse(
        registry_url
            .to_str()
            .ok_or_else(|| io::Error::other("invalid registry URL"))?,
    )?;
    if !matches!(endpoint.scheme(), "http" | "https") || endpoint.host_str().is_none() {
        return Err(io::Error::other("expected an HTTP registry endpoint").into());
    }
    let mqtt_url =
        env::var("IOT_GATEWAY_MQTT_URI").unwrap_or_else(|_| "tcp://mosquitto:1883".to_owned());
    let broker = Url::parse(&mqtt_url)?;
    if broker.scheme() != "tcp" || broker.host_str().is_none() {
        return Err(io::Error::other("expected a TCP MQTT broker endpoint").into());
    }
    let capacity = env::var("IOT_GATEWAY_MAX_BYTES_PER_TENANT")
        .unwrap_or_else(|_| "5000000000".to_owned())
        .parse()?;
    let path = env::var_os("IOT_GATEWAY_SPOOL")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/var/lib/iot/gateway.sqlite"));
    let directory = env::var_os("IOT_REGISTRY_CACHE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/var/lib/iot/registry"));
    let scopes = [
        registry::Scope {
            tenant: TENANTS[0],
            token: required("IOT_REGISTRY_GATEWAY_A_TOKEN")?,
            mqtt_principal: "gateway-a",
            mqtt_password: required("IOT_GATEWAY_MQTT_A_PASSWORD")?,
            cache_path: directory.join("demo-a.pb"),
            health: metrics::ChannelHealth::default(),
        },
        registry::Scope {
            tenant: TENANTS[1],
            token: required("IOT_REGISTRY_GATEWAY_B_TOKEN")?,
            mqtt_principal: "gateway-b",
            mqtt_password: required("IOT_GATEWAY_MQTT_B_PASSWORD")?,
            cache_path: directory.join("demo-b.pb"),
            health: metrics::ChannelHealth::default(),
        },
    ];
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = Client::builder()
        .timeout(Duration::from_secs(5))
        .connect_timeout(Duration::from_secs(3))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let spool = Arc::new(Mutex::new(Spool::open(&path, capacity).await?));
    let scopes = scopes.map(Arc::new);
    for scope in &scopes {
        let (sender, cache) = watch::channel(registry::cached(scope));
        tokio::spawn(registry::refresh(
            scope.clone(),
            client.clone(),
            endpoint.clone(),
            sender,
        ));
        let link = Link {
            scope: scope.clone(),
            client: client.clone(),
            endpoint: endpoint.clone(),
            cache,
            spool: spool.clone(),
        };
        let mqtt = mqtt::start(scope.clone(), &broker, spool.clone(), link.cache.clone());
        tokio::spawn(delivery::run(link.clone()));
        tokio::spawn(heartbeat::run(link.clone(), mqtt.heartbeats));
        commands::start(link, mqtt.client, mqtt.acknowledgments);
    }
    Ok(app.merge(
        Router::new()
            .route("/actuator/prometheus", get(metrics::scrape))
            .with_state(metrics::Metrics::new(spool, path, scopes)),
    ))
}

fn required(name: &str) -> io::Result<String> {
    env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| io::Error::other(format!("missing required gateway setting {name}")))
}

async fn readiness() -> Json<BTreeMap<&'static str, &'static str>> {
    Json(BTreeMap::from([("status", "UP")]))
}

fn now_ms() -> i64 {
    millis(SystemTime::now())
}

fn retry_delay_ms(tenant: &str, backoff_ms: u64) -> u64 {
    let mut hash = DefaultHasher::new();
    (tenant, backoff_ms).hash(&mut hash);
    backoff_ms + hash.finish() % 250
}

fn millis(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|delta| i64::try_from(delta.as_millis()).ok())
        .unwrap_or_default()
}

fn canonical_uuid(value: &str) -> bool {
    Uuid::parse_str(value).is_ok_and(|id| id.to_string() == value)
}

fn protobuf_reply(response: &Response) -> bool {
    response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|media| media.split(';').next())
        .is_some_and(|media| media.trim().eq_ignore_ascii_case(PROTOBUF))
}

fn log_sqlite(stage: &str, tenant: &str, error: &sqlx::Error) {
    let code = error
        .as_database_error()
        .and_then(|db| db.code())
        .unwrap_or("unknown".into());
    eprintln!("Gateway SQLite {stage} failed for tenant {tenant}: {code}");
}

async fn read_bounded(mut response: Response, limit: usize) -> Option<Vec<u8>> {
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return None;
    }
    let mut body = Vec::new();
    while let Some(bytes) = response.chunk().await.ok()? {
        if bytes.len() > limit - body.len() {
            return None;
        }
        body.extend_from_slice(&bytes);
    }
    Some(body)
}
