#![forbid(unsafe_code)]

mod browser;
mod database;
mod heartbeat;
mod metrics;
mod provision;
mod registry;
mod telemetry;
mod wire;

use axum::{
    Extension, Json, Router,
    extract::State,
    http::StatusCode,
    middleware,
    routing::{get, post},
};
use sqlx::PgPool;
use std::{collections::BTreeMap, env, io};
use tokio::net::TcpListener;

#[tokio::main(flavor = "current_thread")]
async fn main() -> io::Result<()> {
    let arguments: Vec<_> = env::args().skip(1).collect();
    match arguments.as_slice() {
        [] => {}
        [command] if command == "provision-registry" => return provision::run().await,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unknown backend command",
            ));
        }
    }

    let app = if env::var_os("IOT_REGISTRY_JDBC_URL").is_some() {
        let pool = database::pool("iot_app", "IOT_REGISTRY_APP_PASSWORD").await?;
        let metrics = metrics::Metrics::new(pool.clone())?;
        Router::new()
            .route("/actuator/prometheus", get(metrics::scrape))
            .route("/actuator/health/readiness", get(database_readiness))
            .route(registry::PATH, get(registry::get))
            .route(heartbeat::PATH, post(heartbeat::observe))
            .route(telemetry::PATH, post(telemetry::batch))
            .merge(browser::routes(pool.clone())?)
            .layer(middleware::from_fn(metrics::record_http))
            .layer(Extension(metrics))
            .with_state(pool)
    } else {
        Router::new().route("/actuator/health/readiness", get(readiness))
    };
    let listener = TcpListener::bind("0.0.0.0:8080").await?;
    axum::serve(listener, app).await
}

async fn readiness() -> Json<BTreeMap<&'static str, &'static str>> {
    Json(BTreeMap::from([("status", "UP")]))
}

async fn database_readiness(
    State(pool): State<PgPool>,
) -> (StatusCode, Json<BTreeMap<&'static str, &'static str>>) {
    if sqlx::query("SELECT 1 FROM registry.gateways LIMIT 0")
        .execute(&pool)
        .await
        .is_ok()
    {
        (StatusCode::OK, readiness().await)
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(BTreeMap::from([("status", "DOWN")])),
        )
    }
}
