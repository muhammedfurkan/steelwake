//! Errors. Nothing the provider or the browser sent is echoed back: the reason a sign-in failed is logged as a short label
//! (never a token, code, state or claim value) and the caller sees a generic message.

use http::StatusCode;
use steelwake_core::AppError;

/// `SWKOI-001` 400: the state is missing, unknown, expired, already used, or not bound to this browser.
pub(crate) fn state_invalid() -> AppError {
    AppError::custom(
        StatusCode::BAD_REQUEST,
        "SWKOI-001",
        "The sign-in attempt is not valid or has expired.",
    )
}

/// `SWKOI-002` 403: the provider reported that the user did not complete the sign-in.
pub(crate) fn provider_denied() -> AppError {
    AppError::custom(
        StatusCode::FORBIDDEN,
        "SWKOI-002",
        "The identity provider did not complete the sign-in.",
    )
}

/// `SWKOI-003` 502: the provider could not be reached or answered with something unusable.
pub(crate) fn provider_failure() -> AppError {
    AppError::custom(
        StatusCode::BAD_GATEWAY,
        "SWKOI-003",
        "The identity provider failed or answered unexpectedly.",
    )
}

/// `SWKOI-004` 401: the provider rejected the code, or the ID token failed validation.
pub(crate) fn rejected() -> AppError {
    AppError::custom(
        StatusCode::UNAUTHORIZED,
        "SWKOI-004",
        "The sign-in was not accepted.",
    )
}

/// `SWKOI-005` 503: too many sign-ins are in flight.
pub(crate) fn too_many() -> AppError {
    AppError::custom(
        StatusCode::SERVICE_UNAVAILABLE,
        "SWKOI-005",
        "Too many sign-ins are in progress; try again shortly.",
    )
}

/// `SWKOI-006` 504: the provider did not answer in time.
pub(crate) fn timeout() -> AppError {
    AppError::custom(
        StatusCode::GATEWAY_TIMEOUT,
        "SWKOI-006",
        "The identity provider did not answer in time.",
    )
}
