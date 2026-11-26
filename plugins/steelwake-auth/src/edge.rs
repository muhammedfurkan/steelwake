//! Shared helpers for layers that answer a request before the application pipeline does.

use http::HeaderValue;
use steelwake_core::{AppError, HttpBody};

/// The request ID to put on an edge response: the caller's `X-Request-Id` if it is short and plain, otherwise a random one.
pub(crate) fn request_id(headers: &http::HeaderMap) -> String {
    if let Some(id) = headers
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .filter(|v| {
            !v.is_empty()
                && v.len() <= 64
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        })
    {
        return id.to_owned();
    }
    let mut raw = [0u8; 8];
    if getrandom::fill(&mut raw).is_err() {
        return "edge".to_owned();
    }
    raw.iter().map(|b| format!("{b:02x}")).collect()
}

/// A problem+json response for a request rejected at the edge.
pub(crate) fn reject(error: AppError, headers: &http::HeaderMap) -> http::Response<HttpBody> {
    let id = request_id(headers);
    let mut response = error.into_problem_response(&id);
    if let Ok(value) = HeaderValue::from_str(&id) {
        response.headers_mut().insert("x-request-id", value);
    }
    response
}
