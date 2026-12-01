use axum::{
    body::{Body, to_bytes},
    http::{HeaderMap, StatusCode, header},
};
use http_body_util::LengthLimitError;
use prost::Message;
use std::{
    error::Error,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

pub const PROTOBUF: &str = "application/x-protobuf";

pub fn protobuf_content_type(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case(PROTOBUF))
}

pub fn accepts_protobuf(headers: &HeaderMap) -> bool {
    if !headers.contains_key(header::ACCEPT) {
        return true;
    }
    headers
        .get_all(header::ACCEPT)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|range| {
            let mut parts = range.split(';').map(str::trim);
            let media = parts.next().unwrap_or_default();
            let supported = [PROTOBUF, "application/*", "*/*"]
                .iter()
                .any(|candidate| media.eq_ignore_ascii_case(candidate));
            supported
                && parts
                    .filter_map(|part| part.split_once('='))
                    .filter(|(key, _)| key.trim().eq_ignore_ascii_case("q"))
                    .all(|(_, value)| {
                        value
                            .trim()
                            .parse::<f32>()
                            .is_ok_and(|q| q > 0.0 && q <= 1.0)
                    })
        })
}

pub async fn read<M: Message + Default>(body: Body, limit: usize) -> Result<M, StatusCode> {
    let bytes = match tokio::time::timeout(Duration::from_secs(5), to_bytes(body, limit)).await {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(error))
            if error
                .source()
                .is_some_and(|cause| cause.is::<LengthLimitError>()) =>
        {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }
        _ => return Err(StatusCode::BAD_REQUEST),
    };
    M::decode(bytes).map_err(|_| StatusCode::BAD_REQUEST)
}

pub fn now_ms() -> Result<i64, sqlx::Error> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| i64::try_from(elapsed.as_millis()).ok())
        .ok_or_else(|| sqlx::Error::Protocol("invalid server time".into()))
}

pub fn canonical_uuid(value: &str) -> Option<Uuid> {
    let id = Uuid::parse_str(value).ok()?;
    (id.to_string() == value).then_some(id)
}
