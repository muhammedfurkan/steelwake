//! Mapping SMTP failures onto Steelwake errors. Only the kind and the numeric reply code are logged or returned: reply text and
//! addresses can contain personal data, and nothing here ever sees the body or the credentials.

use http::StatusCode;
use lettre::transport::smtp::Error as SmtpError;
use steelwake_core::AppError;

pub(crate) fn invalid(detail: &'static str) -> AppError {
    AppError::custom(StatusCode::BAD_REQUEST, "SWKEM-001", detail)
}

/// Whether trying again could help.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Retry {
    Yes,
    No,
}

/// A failed TLS handshake surfaces from lettre as a plain connection error whose cause is a `rustls::Error` wrapped in an
/// `io::Error`; find it so that a certificate problem is reported as one (and is not retried).
fn is_certificate_failure(error: &SmtpError) -> bool {
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(current) = source {
        if current.is::<rustls::Error>() {
            return true;
        }
        if let Some(io) = current.downcast_ref::<std::io::Error>() {
            if io
                .get_ref()
                .is_some_and(<dyn std::error::Error + Send + Sync>::is::<rustls::Error>)
            {
                return true;
            }
        }
        source = current.source();
    }
    false
}

pub(crate) fn classify(error: &SmtpError) -> (Retry, AppError, &'static str, Option<String>) {
    let code = error.status().map(|c| c.to_string());
    let credentials_rejected = matches!(code.as_deref(), Some("534" | "535" | "538"));
    if error.is_permanent() && credentials_rejected {
        return (
            Retry::No,
            AppError::custom(
                StatusCode::BAD_GATEWAY,
                "SWKEM-004",
                "The mail server refused the application's credentials.",
            ),
            "auth",
            code,
        );
    }
    if error.is_permanent() {
        return (
            Retry::No,
            AppError::custom(
                StatusCode::BAD_GATEWAY,
                "SWKEM-003",
                "The mail server refused the message.",
            ),
            "permanent",
            code,
        );
    }
    if error.is_tls() || is_certificate_failure(error) {
        return (
            Retry::No,
            AppError::custom(
                StatusCode::BAD_GATEWAY,
                "SWKEM-007",
                "The TLS connection to the mail server could not be established or verified.",
            ),
            "tls",
            code,
        );
    }
    if error.is_timeout() {
        return (
            Retry::Yes,
            AppError::custom(
                StatusCode::GATEWAY_TIMEOUT,
                "SWKEM-006",
                "The mail server did not answer in time.",
            ),
            "timeout",
            code,
        );
    }
    if error.is_transient() {
        return (
            Retry::Yes,
            AppError::custom(
                StatusCode::SERVICE_UNAVAILABLE,
                "SWKEM-005",
                "The mail server is temporarily unable to accept the message.",
            ),
            "transient",
            code,
        );
    }
    if error.is_client() {
        // A configuration or protocol problem on our side (for example the server does not offer STARTTLS): trying again will not change it.
        return (
            Retry::No,
            AppError::custom(
                StatusCode::BAD_GATEWAY,
                "SWKEM-008",
                "The mail client could not talk to the mail server.",
            ),
            "client",
            code,
        );
    }
    (
        Retry::Yes,
        AppError::custom(
            StatusCode::SERVICE_UNAVAILABLE,
            "SWKEM-005",
            "The mail server is unreachable.",
        ),
        "connection",
        code,
    )
}

/// The overall deadline of one attempt elapsed (a server that accepts the connection and then says nothing is not covered by the
/// per-command timeout of the SMTP client, so every attempt also runs under its own deadline).
pub(crate) fn timed_out() -> (Retry, AppError, &'static str, Option<String>) {
    (
        Retry::Yes,
        AppError::custom(
            StatusCode::GATEWAY_TIMEOUT,
            "SWKEM-006",
            "The mail server did not answer in time.",
        ),
        "timeout",
        None,
    )
}
