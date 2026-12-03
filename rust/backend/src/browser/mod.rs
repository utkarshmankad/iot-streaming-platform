mod command_store;
mod commands;
mod problem;
mod reads;
mod session;

use axum::{
    Router,
    routing::{get, post},
};
use sqlx::PgPool;
use std::{io, sync::Arc};

pub fn routes(pool: PgPool) -> io::Result<Router<PgPool>> {
    let browser = Arc::new(session::Browser::new(pool)?);
    Ok(Router::new()
        .route("/api/v1/sensors", get(reads::sensors))
        .route("/api/v1/sensors/{sensor}/commands", post(commands::create))
        .route("/api/v1/commands/{id}", get(commands::status))
        .route("/internal/v1/commands/pending", get(commands::pending))
        .route(
            "/internal/v1/commands/{id}/ack",
            post(commands::acknowledge),
        )
        .route("/api/v1/trends", get(reads::trends))
        .route("/api/v1/session/csrf", get(session::csrf))
        .route(
            "/api/v1/session",
            get(session::current)
                .post(session::login)
                .delete(session::logout),
        )
        .route(
            "/api/v1/session/tenant",
            axum::routing::put(session::switch_tenant),
        )
        .with_state(browser))
}
