//! Stable diagnostic codes.
//!
//! Startup (build-time) codes are `SWK-E0xx`; runtime (per-request) codes are
//! `SWK-E1xx`. Codes are part of the public contract: never reuse or renumber.

use http::StatusCode;

/// Whether a code is raised while building the app or while serving a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ErrorPhase {
    /// Raised by registration, `App::build` or `listen`; the process should not start.
    Startup,
    /// Raised while handling a request.
    Runtime,
}

/// A registered diagnostic code with its default HTTP status and title.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ErrorCode {
    /// Stable identifier such as `SWK-E120`.
    pub id: &'static str,
    /// Short, stable, human-readable title (RFC 9457 `title`).
    pub title: &'static str,
    /// Default HTTP status (meaningful for runtime codes; `500` for startup codes).
    pub status: StatusCode,
    /// Startup or runtime.
    pub phase: ErrorPhase,
}

impl ErrorCode {
    /// Defines a code. Application-defined codes should use their own prefix, not `SWK-`.
    pub const fn new(
        id: &'static str,
        title: &'static str,
        status: StatusCode,
        phase: ErrorPhase,
    ) -> Self {
        Self {
            id,
            title,
            status,
            phase,
        }
    }
}

macro_rules! codes {
    ($( $(#[$m:meta])* $name:ident = ($id:literal, $title:literal, $status:ident, $phase:ident); )*) => {
        $( $(#[$m])* pub static $name: ErrorCode =
            ErrorCode::new($id, $title, StatusCode::$status, ErrorPhase::$phase); )*

        /// Every framework-defined code, in numeric order.
        pub static ALL: &[&ErrorCode] = &[ $( &$name ),* ];
    };
}

codes! {
    /// A route pattern is syntactically invalid.
    INVALID_ROUTE_PATH = ("SWK-E001", "Invalid route path", INTERNAL_SERVER_ERROR, Startup);
    /// The same method and path were registered twice.
    DUPLICATE_ROUTE = ("SWK-E002", "Duplicate route", INTERNAL_SERVER_ERROR, Startup);
    /// Two route patterns are ambiguous with each other.
    AMBIGUOUS_ROUTE = ("SWK-E003", "Ambiguous route", INTERNAL_SERVER_ERROR, Startup);
    /// Configuration failed validation.
    INVALID_CONFIG = ("SWK-E004", "Invalid configuration", INTERNAL_SERVER_ERROR, Startup);
    /// Binding the listen address failed.
    BIND_FAILED = ("SWK-E005", "Bind failed", INTERNAL_SERVER_ERROR, Startup);
    /// A handler requires a provider that is not registered.
    MISSING_PROVIDER = ("SWK-E006", "Missing provider", INTERNAL_SERVER_ERROR, Startup);
    /// The same provider type was registered twice.
    DUPLICATE_PROVIDER = ("SWK-E007", "Duplicate provider", INTERNAL_SERVER_ERROR, Startup);
    /// The server loop failed.
    SERVE_FAILED = ("SWK-E008", "Server failed", INTERNAL_SERVER_ERROR, Startup);
    /// A provider factory failed during startup.
    PROVIDER_INIT_FAILED = ("SWK-E009", "Provider initialisation failed", INTERNAL_SERVER_ERROR, Startup);
    /// Two modules with the same name share a parent.
    DUPLICATE_MODULE = ("SWK-E010", "Duplicate module", INTERNAL_SERVER_ERROR, Startup);
    /// A provider or export conflicts with another provider visible in the same scope.
    CONFLICTING_PROVIDER = ("SWK-E011", "Conflicting provider", INTERNAL_SERVER_ERROR, Startup);
    /// Provider dependencies form a cycle.
    DEPENDENCY_CYCLE = ("SWK-E012", "Dependency cycle", INTERNAL_SERVER_ERROR, Startup);
    /// A module name or prefix is invalid.
    INVALID_MODULE = ("SWK-E013", "Invalid module", INTERNAL_SERVER_ERROR, Startup);
    /// A module exports a type it neither provides nor re-exports.
    INVALID_EXPORT = ("SWK-E014", "Invalid export", INTERNAL_SERVER_ERROR, Startup);
    /// A shutdown hook targets a provider the same module does not register.
    UNKNOWN_SHUTDOWN_TARGET = ("SWK-E015", "Unknown shutdown target", INTERNAL_SERVER_ERROR, Startup);

    /// Route documentation refers to a route that is not registered.
    UNKNOWN_DOCUMENTED_ROUTE = ("SWK-E016", "Documentation for unknown route", INTERNAL_SERVER_ERROR, Startup);
    /// Route documentation is invalid or inconsistent (operation id, parameters, responses).
    INVALID_ROUTE_DOC = ("SWK-E017", "Invalid route documentation", INTERNAL_SERVER_ERROR, Startup);
    /// Two different types share one schema component name.
    SCHEMA_NAME_COLLISION = ("SWK-E018", "Schema name collision", INTERNAL_SERVER_ERROR, Startup);

    /// A configuration file could not be read or parsed.
    CONFIG_SOURCE = ("SWK-E020", "Configuration source error", INTERNAL_SERVER_ERROR, Startup);
    /// A configuration value has the wrong type, or is out of range for its field.
    CONFIG_INVALID_VALUE = ("SWK-E021", "Invalid configuration value", INTERNAL_SERVER_ERROR, Startup);
    /// A required configuration value is missing.
    CONFIG_MISSING = ("SWK-E022", "Missing configuration value", INTERNAL_SERVER_ERROR, Startup);
    /// A configuration key is not recognised (strict mode).
    CONFIG_UNKNOWN_KEY = ("SWK-E023", "Unknown configuration key", INTERNAL_SERVER_ERROR, Startup);
    /// An environment variable, `.env` line or override key is malformed or conflicts with another.
    CONFIG_BAD_NAME = ("SWK-E024", "Malformed configuration name", INTERNAL_SERVER_ERROR, Startup);

    /// The request is malformed.
    BAD_REQUEST = ("SWK-E100", "Bad request", BAD_REQUEST, Runtime);
    /// The request path has a malformed or forbidden percent-encoding.
    MALFORMED_PATH = ("SWK-E101", "Malformed request path", BAD_REQUEST, Runtime);
    /// The request body is not valid JSON.
    MALFORMED_JSON = ("SWK-E102", "Malformed JSON", BAD_REQUEST, Runtime);
    /// The query string could not be parsed into the requested type.
    INVALID_QUERY = ("SWK-E103", "Invalid query string", BAD_REQUEST, Runtime);
    /// A path parameter could not be parsed into the requested type.
    INVALID_PATH_PARAM = ("SWK-E104", "Invalid path parameter", BAD_REQUEST, Runtime);
    /// Reading the request body failed.
    BODY_READ_FAILED = ("SWK-E105", "Request body could not be read", BAD_REQUEST, Runtime);
    /// The peer stopped sending the request body for longer than `body_read_timeout`.
    BODY_READ_TIMEOUT = ("SWK-E106", "Request body timed out", REQUEST_TIMEOUT, Runtime);
    /// Credentials are missing or invalid.
    UNAUTHORIZED = ("SWK-E110", "Unauthorized", UNAUTHORIZED, Runtime);
    /// The caller lacks permission.
    FORBIDDEN = ("SWK-E111", "Forbidden", FORBIDDEN, Runtime);
    /// No route or resource matched.
    NOT_FOUND = ("SWK-E120", "Not found", NOT_FOUND, Runtime);
    /// The path exists but not for this method.
    METHOD_NOT_ALLOWED = ("SWK-E121", "Method not allowed", METHOD_NOT_ALLOWED, Runtime);
    /// The request conflicts with current state.
    CONFLICT = ("SWK-E130", "Conflict", CONFLICT, Runtime);
    /// The request body exceeds the configured limit.
    PAYLOAD_TOO_LARGE = ("SWK-E140", "Payload too large", PAYLOAD_TOO_LARGE, Runtime);
    /// The request media type is not supported.
    UNSUPPORTED_MEDIA_TYPE = ("SWK-E141", "Unsupported media type", UNSUPPORTED_MEDIA_TYPE, Runtime);
    /// The body is well-formed but does not match the expected shape.
    UNPROCESSABLE = ("SWK-E150", "Unprocessable content", UNPROCESSABLE_ENTITY, Runtime);
    /// The caller is rate limited.
    TOO_MANY_REQUESTS = ("SWK-E160", "Too many requests", TOO_MANY_REQUESTS, Runtime);
    /// An unexpected internal error occurred.
    INTERNAL = ("SWK-E170", "Internal server error", INTERNAL_SERVER_ERROR, Runtime);
    /// A handler tried to read the request body twice.
    BODY_ALREADY_CONSUMED = ("SWK-E171", "Request body already consumed", INTERNAL_SERVER_ERROR, Runtime);
    /// A service was requested at runtime but is not registered.
    SERVICE_UNAVAILABLE_PROVIDER = ("SWK-E172", "Service not registered", INTERNAL_SERVER_ERROR, Runtime);
    /// The server is at its in-flight request limit.
    OVERLOADED = ("SWK-E180", "Service overloaded", SERVICE_UNAVAILABLE, Runtime);
    /// The handler deadline elapsed.
    DEADLINE_EXCEEDED = ("SWK-E181", "Deadline exceeded", GATEWAY_TIMEOUT, Runtime);
}
