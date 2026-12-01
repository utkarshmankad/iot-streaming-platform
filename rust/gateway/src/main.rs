#![forbid(unsafe_code)]

use axum::{Json, Router, routing::get};
use std::{collections::BTreeMap, io};
use tokio::net::TcpListener;

#[tokio::main(flavor = "current_thread")]
async fn main() -> io::Result<()> {
    let app = Router::new().route(
        "/actuator/health/readiness",
        get(async || Json(BTreeMap::from([("status", "UP")]))),
    );
    let listener = TcpListener::bind("0.0.0.0:8080").await?;
    axum::serve(listener, app).await
}
