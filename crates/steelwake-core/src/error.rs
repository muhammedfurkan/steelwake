//! The application error model.
//!
//! [`AppError`] separates what the client may see (status, stable code, safe
//! detail, field issues) from what only operators may see (the source chain).
//! The public body is an RFC 9457 `application/problem+json` document built at
//! the service boundary, where the request ID is injected.

use std::borrow::Cow;
use std::error::Error as StdError;
use std::fmt;

use crate::response::JsonBuffer;
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use serde::Serialize;
#[cfg(test)]
use serde_json::{Map, Value, json};

use crate::codes::{self, ErrorCode};
use crate::secret::RedactedHeaders;

/// Boxed, thread-safe error used for internal causes.
pub type BoxError = Box<dyn StdError + Send + Sync + 'static>;

/// Steelwake's result type: `Result<T>` means `Result<T, AppError>`.
pub type Result<T, E = AppError> = std::result::Result<T, E>;

/// One field-level problem inside an [`AppError`] (never contains the rejected value).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldIssue {
    /// Deterministic path to the field, such as `email` or `items[2].name`.
    pub path: String,
    /// Stable machine-readable issue code, such as `length`.
    pub code: Cow<'static, str>,
    /// Safe human-readable message.
    pub message: Cow<'static, str>,
}

impl FieldIssue {
    /// Creates a field issue.
    pub fn new(
        path: impl Into<String>,
        code: impl Into<Cow<'static, str>>,
        message: impl Into<Cow<'static, str>>,
    ) -> Self {
        Self {
            path: path.into(),
            code: code.into(),
            message: message.into(),
        }
    }
}

/// The error type returned by handlers and framework APIs.
///
/// `Display` shows only the public code and detail. The internal cause is
/// available through [`std::error::Error::source`] and is only logged, or
/// exposed when the explicit `expose_error_causes` policy is enabled.
struct ErrorInner {
    code: &'static str,
    title: &'static str,
    status: StatusCode,
    detail: Cow<'static, str>,
    source: Option<BoxError>,
    issues: Vec<FieldIssue>,
    headers: HeaderMap,
}

impl fmt::Debug for ErrorInner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ErrorInner")
            .field("code", &self.code)
            .field("title", &self.title)
            .field("status", &self.status)
            .field("detail", &self.detail)
            .field("source", &self.source)
            .field("issues", &self.issues)
            .field("headers", &RedactedHeaders(&self.headers))
            .finish()
    }
}

/// The error type returned by handlers and framework APIs.
///
/// Boxed internally so that `Result<T, AppError>` stays small on hot paths.
#[derive(Debug)]
pub struct AppError {
    inner: Box<ErrorInner>,
}

impl AppError {
    /// Creates an error from a registered [`ErrorCode`] with a safe public detail.
    pub fn from_code(code: &'static ErrorCode, detail: impl Into<Cow<'static, str>>) -> Self {
        Self {
            inner: Box::new(ErrorInner {
                code: code.id,
                title: code.title,
                status: code.status,
                detail: detail.into(),
                source: None,
                issues: Vec::new(),
                headers: HeaderMap::new(),
            }),
        }
    }

    /// Creates an application-defined error. `code` should not start with `SWK-`.
    pub fn custom(
        status: StatusCode,
        code: &'static str,
        detail: impl Into<Cow<'static, str>>,
    ) -> Self {
        Self {
            inner: Box::new(ErrorInner {
                code,
                title: status.canonical_reason().unwrap_or("Error"),
                status,
                detail: detail.into(),
                source: None,
                issues: Vec::new(),
                headers: HeaderMap::new(),
            }),
        }
    }

    /// `400 Bad Request`.
    pub fn bad_request(detail: impl Into<Cow<'static, str>>) -> Self {
        Self::from_code(&codes::BAD_REQUEST, detail)
    }

    /// `401 Unauthorized`, with a `WWW-Authenticate` challenge.
    pub fn unauthorized(challenge: &'static str) -> Self {
        let mut err = Self::from_code(&codes::UNAUTHORIZED, "Authentication is required.");
        err.inner.headers.insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static(challenge),
        );
        err
    }

    /// `403 Forbidden`.
    pub fn forbidden(detail: impl Into<Cow<'static, str>>) -> Self {
        Self::from_code(&codes::FORBIDDEN, detail)
    }

    /// `404 Not Found`.
    pub fn not_found(detail: impl Into<Cow<'static, str>>) -> Self {
        Self::from_code(&codes::NOT_FOUND, detail)
    }

    /// `408 Request Timeout`: the peer stopped sending the request body.
    pub fn body_read_timeout() -> Self {
        Self::from_code(
            &codes::BODY_READ_TIMEOUT,
            "The request body stopped arriving and the read timed out.",
        )
    }

    /// `409 Conflict`.
    pub fn conflict(detail: impl Into<Cow<'static, str>>) -> Self {
        Self::from_code(&codes::CONFLICT, detail)
    }

    /// `413 Payload Too Large`.
    pub fn payload_too_large(limit: usize) -> Self {
        Self::from_code(
            &codes::PAYLOAD_TOO_LARGE,
            format!("The request body exceeds the {limit} byte limit."),
        )
    }

    /// `415 Unsupported Media Type`.
    pub fn unsupported_media_type(expected: &'static str) -> Self {
        Self::from_code(
            &codes::UNSUPPORTED_MEDIA_TYPE,
            format!("Expected content type {expected}."),
        )
    }

    /// `422 Unprocessable Content` with no field issues yet.
    pub fn unprocessable(detail: impl Into<Cow<'static, str>>) -> Self {
        Self::from_code(&codes::UNPROCESSABLE, detail)
    }

    /// `429 Too Many Requests`, optionally with `Retry-After` seconds.
    pub fn too_many_requests(retry_after_secs: Option<u64>) -> Self {
        let mut err = Self::from_code(&codes::TOO_MANY_REQUESTS, "Too many requests.");
        if let Some(secs) = retry_after_secs {
            err.inner
                .headers
                .insert(header::RETRY_AFTER, HeaderValue::from(secs));
        }
        err
    }

    /// `500 Internal Server Error` whose public detail is fixed and whose cause is kept internal.
    pub fn internal(cause: impl Into<BoxError>) -> Self {
        let mut err = Self::from_code(&codes::INTERNAL, "An internal error occurred.");
        err.inner.source = Some(cause.into());
        err
    }

    /// `503 Service Unavailable` with `Retry-After: 1`.
    pub fn overloaded() -> Self {
        let mut err = Self::from_code(&codes::OVERLOADED, "The server is at capacity.");
        err.inner
            .headers
            .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        err
    }

    /// `504 Gateway Timeout`.
    pub fn deadline_exceeded() -> Self {
        Self::from_code(
            &codes::DEADLINE_EXCEEDED,
            "The request deadline was exceeded.",
        )
    }

    /// A copy of everything public (code, status, detail, issues, headers), without the internal cause.
    pub(crate) fn duplicate_public(&self) -> Self {
        Self {
            inner: Box::new(ErrorInner {
                code: self.inner.code,
                title: self.inner.title,
                status: self.inner.status,
                detail: self.inner.detail.clone(),
                source: None,
                issues: self.inner.issues.clone(),
                headers: self.inner.headers.clone(),
            }),
        }
    }

    /// Attaches an internal cause (kept out of the public body).
    #[must_use]
    pub fn with_source(mut self, cause: impl Into<BoxError>) -> Self {
        self.inner.source = Some(cause.into());
        self
    }

    /// Replaces the safe public detail.
    #[must_use]
    pub fn with_detail(mut self, detail: impl Into<Cow<'static, str>>) -> Self {
        self.inner.detail = detail.into();
        self
    }

    /// Adds a field issue.
    #[must_use]
    pub fn with_issue(mut self, issue: FieldIssue) -> Self {
        self.inner.issues.push(issue);
        self
    }

    /// Adds a response header (for example `Allow`).
    #[must_use]
    pub fn with_header(mut self, name: HeaderName, value: HeaderValue) -> Self {
        self.inner.headers.insert(name, value);
        self
    }

    /// Stable code such as `SWK-E120`.
    pub fn code(&self) -> &'static str {
        self.inner.code
    }

    /// HTTP status.
    pub fn status(&self) -> StatusCode {
        self.inner.status
    }

    /// Safe public detail.
    pub fn detail(&self) -> &str {
        &self.inner.detail
    }

    /// Field issues, in insertion order.
    pub fn issues(&self) -> &[FieldIssue] {
        &self.inner.issues
    }

    /// Extra headers sent with the problem response.
    pub fn headers(&self) -> &HeaderMap {
        &self.inner.headers
    }

    /// The internal cause chain rendered as `a: b: c`, for logs only.
    pub fn cause_chain(&self) -> Option<String> {
        let first = self.inner.source.as_deref()?;
        let mut out = first.to_string();
        let mut next = first.source();
        while let Some(err) = next {
            out.push_str(": ");
            out.push_str(&err.to_string());
            next = err.source();
        }
        Some(out)
    }

    /// Renders this error as a complete `application/problem+json` response with the safe public body (no causes).
    /// For code that must answer a request *outside* the pipeline, such as an outer layer rejecting at the edge;
    /// inside handlers and hooks just return the error.
    pub fn into_problem_response(self, request_id: &str) -> http::Response<crate::body::HttpBody> {
        let (headers, body) = self.render(request_id, false);
        let mut response = http::Response::new(crate::body::HttpBody::from(body));
        *response.status_mut() = self.status();
        response.headers_mut().extend(headers);
        response
    }

    /// Renders the RFC 9457 problem document with its headers: the error's own headers plus
    /// `content-type: application/problem+json` (which replaces any content type the error carried).
    pub(crate) fn render(&self, request_id: &str, expose_cause: bool) -> (HeaderMap, JsonBuffer) {
        let body = self.render_body(request_id, expose_cause);
        let mut headers = self.inner.headers.clone();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/problem+json"),
        );
        (headers, body)
    }

    /// Moves the error's own headers out, leaving it without any. For the service boundary, which owns the error
    /// and so needs no clone.
    pub(crate) fn take_headers(&mut self) -> HeaderMap {
        std::mem::take(&mut self.inner.headers)
    }

    /// Renders the RFC 9457 problem document. `expose_cause` is the explicit
    /// development-only policy that adds the internal cause chain to the body.
    ///
    /// The document is serialised straight from borrowed fields. Its keys are in alphabetical order, the order the
    /// map-based implementation it replaced produced, so the bytes on the wire did not change (a test compares both).
    /// It shares the response serializer's scratch buffer.
    pub(crate) fn render_body(&self, request_id: &str, expose_cause: bool) -> JsonBuffer {
        let code = self.inner.code;
        let debug_cause = if expose_cause {
            self.cause_chain()
        } else {
            None
        };
        let problem = Problem {
            code,
            debug_cause: debug_cause.as_deref(),
            detail: &self.inner.detail,
            errors: (!self.inner.issues.is_empty()).then(|| {
                self.inner
                    .issues
                    .iter()
                    .map(|issue| IssueView {
                        code: &issue.code,
                        message: &issue.message,
                        path: &issue.path,
                    })
                    .collect()
            }),
            instance: Prefixed("urn:steelwake:request:", request_id),
            request_id,
            status: self.inner.status.as_u16(),
            title: self.inner.title,
            type_uri: if code.starts_with("SWK-") {
                Prefixed("urn:steelwake:error:", code)
            } else {
                Prefixed("about:blank", "")
            },
        };

        if let Cow::Borrowed(detail) = self.inner.detail {
            if problem.errors.is_none()
                && problem.debug_cause.is_none()
                && detail.len() + code.len() + self.inner.title.len() <= 512
                && request_id
                    .bytes()
                    .all(|b| b >= 32 && b != b'"' && b != b'\\')
            {
                let key = (code, self.inner.title, problem.status, detail);
                if let Ok(Some(body)) = SIMPLE_PROBLEM.try_with(|slot| {
                    let mut cache = slot.try_borrow_mut().ok()?;
                    if let Some(entry) = cache.template.as_ref().filter(|entry| entry.key == key) {
                        return Some(entry.body(request_id));
                    }
                    // One-off errors use the ordinary serializer. Build a template only on a repeated miss.
                    if cache.last_miss.replace(key) != Some(key) {
                        return None;
                    }
                    cache.template = ProblemTemplate::new(key, &problem);
                    cache.template.as_ref().map(|entry| entry.body(request_id))
                }) {
                    return body;
                }
            }
        }

        crate::response::serialize_json(&problem)
            .unwrap_or_else(|_| JsonBuffer(FALLBACK_BODY.to_vec()))
    }
}

type ProblemKey = (&'static str, &'static str, u16, &'static str);

thread_local! {
    // Only static, size-bounded error metadata is retained. Request IDs are always inserted afresh.
    static SIMPLE_PROBLEM: std::cell::RefCell<ProblemCache> = const {
        std::cell::RefCell::new(ProblemCache { template: None, last_miss: None })
    };
}

struct ProblemCache {
    template: Option<ProblemTemplate>,
    last_miss: Option<ProblemKey>,
}

pub(crate) struct ProblemTemplate {
    key: ProblemKey,
    json: Vec<u8>,
    instance: usize,
    id: usize,
}

impl ProblemTemplate {
    fn new(key: ProblemKey, problem: &Problem<'_>) -> Option<Self> {
        let empty = Problem {
            request_id: "",
            instance: Prefixed("urn:steelwake:request:", ""),
            errors: None,
            debug_cause: None,
            code: problem.code,
            detail: problem.detail,
            title: problem.title,
            status: problem.status,
            type_uri: Prefixed(problem.type_uri.0, problem.type_uri.1),
        };
        Self::from_json(key, serde_json::to_vec(&empty).ok()?)
    }

    #[cfg(feature = "server")]
    pub(crate) fn fixed(code: &'static ErrorCode, detail: &'static str) -> Option<Self> {
        let key = (code.id, code.title, code.status.as_u16(), detail);
        let error = AppError::from_code(code, detail);
        Self::from_json(key, error.render_body("", false).as_ref().to_vec())
    }

    fn from_json(key: ProblemKey, json: Vec<u8>) -> Option<Self> {
        // Match JSON field boundaries in the canonical serialization. Quotes inside field values are escaped.
        let marker = br#","instance":"urn:steelwake:request:","request_id":"","status":"#;
        let start = json
            .windows(marker.len())
            .position(|bytes| bytes == marker)?;
        let instance = start + br#","instance":"urn:steelwake:request:"#.len();
        let id = instance + br#"","request_id":""#.len();
        Some(Self {
            key,
            json,
            instance,
            id,
        })
    }

    pub(crate) fn body_len(&self, id: &str) -> usize {
        self.json.len() + 2 * id.len()
    }

    pub(crate) fn body(&self, request_id: &str) -> JsonBuffer {
        let mut buf = JsonBuffer::new(self.body_len(request_id));
        self.append(&mut buf.0, request_id);
        buf
    }

    pub(crate) fn append(&self, out: &mut Vec<u8>, request_id: &str) {
        out.extend_from_slice(&self.json[..self.instance]);
        out.extend_from_slice(request_id.as_bytes());
        out.extend_from_slice(&self.json[self.instance..self.id]);
        out.extend_from_slice(request_id.as_bytes());
        out.extend_from_slice(&self.json[self.id..]);
    }
}

/// The body sent when the problem document cannot be serialised (plain strings and numbers cannot fail).
const FALLBACK_BODY: &[u8] = br#"{"title":"Internal server error","status":500}"#;

/// The problem document, fields in alphabetical order.
#[derive(Serialize)]
struct Problem<'a> {
    code: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    debug_cause: Option<&'a str>,
    detail: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    errors: Option<Vec<IssueView<'a>>>,
    instance: Prefixed<'a>,
    request_id: &'a str,
    status: u16,
    title: &'a str,
    #[serde(rename = "type")]
    type_uri: Prefixed<'a>,
}

#[derive(Serialize)]
struct IssueView<'a> {
    code: &'a str,
    message: &'a str,
    path: &'a str,
}

/// A string made of two parts, serialised without joining them first.
struct Prefixed<'a>(&'static str, &'a str);

impl Serialize for Prefixed<'_> {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_str(&format_args!("{}{}", self.0, self.1))
    }
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.inner.code, self.inner.detail)
    }
}

impl StdError for AppError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.inner
            .source
            .as_deref()
            .map(|e| e as &(dyn StdError + 'static))
    }
}

#[cfg(test)]
mod render_tests {
    use super::*;

    /// The implementation `render` replaced: a `serde_json::Map` document.
    fn reference(error: &AppError, request_id: &str, expose_cause: bool) -> Vec<u8> {
        let mut body = Map::new();
        let type_uri = if error.inner.code.starts_with("SWK-") {
            format!("urn:steelwake:error:{}", error.inner.code)
        } else {
            "about:blank".to_owned()
        };
        body.insert("type".into(), Value::String(type_uri));
        body.insert("title".into(), Value::String(error.inner.title.to_owned()));
        body.insert("status".into(), json!(error.inner.status.as_u16()));
        body.insert(
            "detail".into(),
            Value::String(error.inner.detail.to_string()),
        );
        body.insert(
            "instance".into(),
            Value::String(format!("urn:steelwake:request:{request_id}")),
        );
        body.insert("code".into(), Value::String(error.inner.code.to_owned()));
        body.insert("request_id".into(), Value::String(request_id.to_owned()));
        if !error.inner.issues.is_empty() {
            let issues: Vec<Value> = error
                .inner
                .issues
                .iter()
                .map(|i| json!({"path": i.path, "code": i.code, "message": i.message}))
                .collect();
            body.insert("errors".into(), Value::Array(issues));
        }
        if expose_cause {
            if let Some(chain) = error.cause_chain() {
                body.insert("debug_cause".into(), Value::String(chain));
            }
        }
        serde_json::to_vec(&Value::Object(body)).unwrap()
    }

    #[test]
    fn cached_static_problems_keep_request_ids_and_details_separate() {
        for error in [
            AppError::not_found("missing"),
            AppError::not_found("a different detail"),
            AppError::unprocessable("invalid"),
        ] {
            for id in ["first", "different-length", "quotes \"", "last"] {
                assert_eq!(
                    error.render_body(id, false).as_ref(),
                    reference(&error, id, false)
                );
            }
            SIMPLE_PROBLEM.with_borrow(|entry| {
                assert_eq!(
                    entry.template.as_ref().map(|template| template.key.3),
                    Some(error.detail())
                );
            });
        }
    }

    #[test]
    fn the_serialised_problem_is_byte_identical_to_the_map_based_one() {
        let long = "x".repeat(3000);
        let errors = vec![
            AppError::not_found("No route matches this path."),
            AppError::bad_request("Quotes \" and \\ and \n newline and \u{1F600} and \u{0007}"),
            AppError::unprocessable("invalid item")
                .with_issue(FieldIssue::new("name", "length", "Must not be empty."))
                .with_issue(FieldIssue::new(
                    "items[2].qty",
                    "range",
                    "Between 1 and 100 \"inclusive\".",
                ))
                .with_issue(FieldIssue::new("ünïcode/ключ", "x", long.clone())),
            AppError::internal("db password hunter2 failed").with_source("inner cause"),
            AppError::payload_too_large(10),
            AppError::deadline_exceeded(),
        ];
        for error in &errors {
            for request_id in ["0123456789abcdef0123456789abcdef", "a-b_c.d", ""] {
                for expose in [false, true] {
                    let (headers, bytes) = error.render(request_id, expose);
                    assert_eq!(
                        bytes.as_ref(),
                        reference(error, request_id, expose).as_slice(),
                        "request_id={request_id:?} expose={expose} error={error}"
                    );
                    assert_eq!(headers[header::CONTENT_TYPE], "application/problem+json");
                }
            }
        }
        // A code outside the SWK- registry keeps the `about:blank` type, as before.
        let custom = AppError::from_code(&crate::codes::NOT_FOUND, "x");
        assert_eq!(
            custom.render("id", false).1.as_ref(),
            reference(&custom, "id", false).as_slice()
        );
    }

    #[test]
    fn characters_that_need_escaping_and_empty_parts_stay_byte_identical() {
        let details = [
            "",
            "del \u{7f} char",
            "line sep \u{2028} and para sep \u{2029}",
            "controls \u{0}\u{1}\u{8}\u{9}\u{a}\u{c}\u{d}\u{1f}",
            "slash / and quote \" and backslash \\",
            "emoji \u{1F600} and ключ and ünï",
        ];
        let request_ids = [
            "",
            "a\"b\\c",
            "tab\tnewline\n",
            "del\u{7f}",
            "sep\u{2028}",
            "ключ-\u{1F600}",
        ];
        for detail in details {
            let error = AppError::bad_request(detail.to_owned());
            for request_id in request_ids {
                for expose in [false, true] {
                    assert_eq!(
                        error.render_body(request_id, expose).as_ref(),
                        reference(&error, request_id, expose).as_slice(),
                        "detail={detail:?} request_id={request_id:?}"
                    );
                    // The thin wrapper agrees with the body producer.
                    assert_eq!(
                        error.render(request_id, expose).1,
                        error.render_body(request_id, expose)
                    );
                }
            }
        }
    }

    #[test]
    fn the_service_keeps_every_value_of_an_error_header_and_forces_problem_json() {
        let mut error = AppError::unauthorized("Bearer realm=\"a\"")
            .with_header(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"))
            .with_header(header::RETRY_AFTER, HeaderValue::from_static("7"));
        error.inner.headers.append(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static("Basic realm=\"b\""),
        );
        let config = crate::config::ServerConfig::default();
        let expected_body = error.render_body("req-1", false);
        let response = crate::service::render(
            crate::response::Response::from_error(error),
            "req-1",
            &config,
        );
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let challenges: Vec<_> = response
            .headers()
            .get_all(header::WWW_AUTHENTICATE)
            .iter()
            .map(|v| v.to_str().unwrap().to_owned())
            .collect();
        assert_eq!(challenges, ["Bearer realm=\"a\"", "Basic realm=\"b\""]);
        let content_types: Vec<_> = response
            .headers()
            .get_all(header::CONTENT_TYPE)
            .iter()
            .collect();
        assert_eq!(content_types, ["application/problem+json"]);
        assert_eq!(response.headers()[header::RETRY_AFTER], "7");
        assert_eq!(response.headers().len(), 4);
        // Rendering the already rendered response again is a no-op.
        let again = crate::service::render(response, "req-2", &config);
        assert_eq!(again.headers().len(), 4);
        let body = again.into_http().into_body();
        assert_eq!(
            http_body::Body::size_hint(&body).exact(),
            Some(expected_body.len() as u64)
        );
    }

    mod random {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #[test]
            fn any_text_serialises_like_the_map_based_reference(
                detail in any::<String>(),
                request_id in any::<String>(),
                path in any::<String>(),
                message in any::<String>(),
                expose in any::<bool>(),
                with_issue in any::<bool>(),
            ) {
                let mut error = AppError::bad_request(detail).with_source("cause");
                if with_issue {
                    error = error.with_issue(FieldIssue::new(path, "code", message));
                }
                let actual = error.render_body(&request_id, expose);
                let expected = reference(&error, &request_id, expose);
                prop_assert_eq!(actual.as_ref(), expected.as_slice());
            }
        }
    }
}
