use axum::{
    Json,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Serialize;
use uuid::Uuid;

pub struct Problem(StatusCode, &'static str, &'static str);

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Details {
    code: &'static str,
    message: &'static str,
    request_id: Uuid,
}

impl Problem {
    pub fn bad(code: &'static str, message: &'static str) -> Self {
        Self(StatusCode::BAD_REQUEST, code, message)
    }

    pub fn invalid_request() -> Self {
        Self::bad("INVALID_REQUEST", "Check the request parameters.")
    }

    pub fn unauthenticated() -> Self {
        Self(
            StatusCode::UNAUTHORIZED,
            "AUTHENTICATION_REQUIRED",
            "Sign in to continue.",
        )
    }

    pub fn forbidden() -> Self {
        Self(
            StatusCode::FORBIDDEN,
            "FORBIDDEN",
            "Access to this tenant is unavailable.",
        )
    }

    pub fn invalid_csrf() -> Self {
        Self(
            StatusCode::FORBIDDEN,
            "INVALID_CSRF",
            "Refresh the CSRF token and try again.",
        )
    }

    pub fn missing() -> Self {
        Self(
            StatusCode::NOT_FOUND,
            "RESOURCE_NOT_FOUND",
            "A requested sensor is unavailable.",
        )
    }

    pub fn trend_rate_limit() -> Self {
        Self(
            StatusCode::TOO_MANY_REQUESTS,
            "TREND_RATE_LIMIT",
            "Try this tenant's trend query again in a minute.",
        )
    }

    pub fn session_changed() -> Self {
        Self(
            StatusCode::CONFLICT,
            "SESSION_CHANGED",
            "The browser session changed.",
        )
    }

    pub fn recovery_hold() -> Self {
        Self(
            StatusCode::SERVICE_UNAVAILABLE,
            "RECOVERY_HOLD",
            "Sensor controls are held during recovery.",
        )
    }

    pub fn idempotency_conflict() -> Self {
        Self(
            StatusCode::CONFLICT,
            "IDEMPOTENCY_CONFLICT",
            "This key has a different requested state.",
        )
    }

    pub fn command_missing() -> Self {
        Self(
            StatusCode::NOT_FOUND,
            "RESOURCE_NOT_FOUND",
            "The command is unavailable.",
        )
    }

    pub fn unavailable() -> Self {
        Self(
            StatusCode::SERVICE_UNAVAILABLE,
            "SERVICE_UNAVAILABLE",
            "The service is temporarily unavailable.",
        )
    }
}

impl IntoResponse for Problem {
    fn into_response(self) -> Response {
        let Self(status, code, message) = self;
        let mut response = (
            status,
            [(header::CACHE_CONTROL, "no-store")],
            Json(Details {
                code,
                message,
                request_id: Uuid::new_v4(),
            }),
        )
            .into_response();
        if status == StatusCode::TOO_MANY_REQUESTS {
            response.headers_mut().insert(
                header::RETRY_AFTER,
                axum::http::HeaderValue::from_static("60"),
            );
        }
        response
    }
}
