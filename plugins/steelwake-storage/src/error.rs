//! Mapping `object_store` failures onto Steelwake errors. Only the *kind* of failure is logged or returned: the library's own
//! messages can contain the endpoint, the bucket and request details.

use http::StatusCode;
use steelwake_core::AppError;

pub(crate) fn invalid(detail: &'static str) -> AppError {
    AppError::custom(StatusCode::BAD_REQUEST, "SWKST-001", detail)
}

enum Cause {
    Timeout,
    Connect,
    Other,
}

fn classify(error: &object_store::Error) -> Cause {
    let mut source: Option<&(dyn std::error::Error + 'static)> = std::error::Error::source(error);
    while let Some(current) = source {
        if let Some(request) = current.downcast_ref::<reqwest::Error>() {
            if request.is_timeout() {
                return Cause::Timeout;
            }
            if request.is_connect() {
                return Cause::Connect;
            }
        }
        source = current.source();
    }
    Cause::Other
}

pub(crate) fn map_error(error: &object_store::Error, operation: &'static str) -> AppError {
    use object_store::Error as E;
    let (status, code, detail, kind) = match error {
        E::NotFound { .. } => (
            StatusCode::NOT_FOUND,
            "SWKST-002",
            "The object does not exist.",
            "not_found",
        ),
        E::PermissionDenied { .. } | E::Unauthenticated { .. } => (
            StatusCode::BAD_GATEWAY,
            "SWKST-003",
            "The storage service refused the application's credentials or permissions.",
            "forbidden",
        ),
        E::Precondition { .. } | E::NotModified { .. } => (
            StatusCode::PRECONDITION_FAILED,
            "SWKST-006",
            "A storage precondition failed.",
            "precondition",
        ),
        E::AlreadyExists { .. } => (
            StatusCode::CONFLICT,
            "SWKST-008",
            "The object already exists.",
            "exists",
        ),
        E::InvalidPath { .. } => (
            StatusCode::BAD_REQUEST,
            "SWKST-001",
            "The key is not valid.",
            "invalid_path",
        ),
        _ => match classify(error) {
            Cause::Timeout => (
                StatusCode::GATEWAY_TIMEOUT,
                "SWKST-004",
                "The storage service did not answer in time.",
                "timeout",
            ),
            Cause::Connect => (
                StatusCode::SERVICE_UNAVAILABLE,
                "SWKST-005",
                "The storage service is unreachable.",
                "connect",
            ),
            Cause::Other => (
                StatusCode::BAD_GATEWAY,
                "SWKST-007",
                "The storage service failed.",
                "failed",
            ),
        },
    };
    if status.is_server_error() {
        tracing::warn!(operation, kind, "storage operation failed");
    }
    AppError::custom(status, code, detail)
}
