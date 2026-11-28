//! The per-request [`Context`] and its body-free [`RequestHead`].

use std::any::Any;
use std::fmt;
use std::ops::{Deref, DerefMut};
use std::str::FromStr;
use std::sync::{Arc, OnceLock};

use bytes::Bytes;
use http::header::{CONTENT_LENGTH, CONTENT_TYPE};
use http::{Extensions, HeaderMap, Method, Uri, Version, request::Parts};
use serde::de::DeserializeOwned;

use crate::body::HttpBody;
use crate::codes;
use crate::config::ServerConfig;
use crate::error::{AppError, Result};
use crate::router::{PathParams, RouteCore};
use crate::secret::RedactedHeaders;
#[cfg(feature = "server")]
pub(crate) use crate::signals::ConnInfo;

/// Everything about a request except its body: method, URI, headers,
/// extensions, decoded path parameters, the provider registry and the request ID.
///
/// Parts-only extractors receive `&mut RequestHead`, so they cannot touch the body.
///
/// `Debug` never prints the values of `Authorization`, `Proxy-Authorization`, `Cookie` or `Set-Cookie` headers.
pub struct RequestHead {
    method: Method,
    uri: Uri,
    version: Version,
    headers: RequestHeaders,
    extensions: Extensions,
    params: PathParams,
    /// The route this request matched: its scope, hooks and the server configuration, behind one reference count.
    pub(crate) core: Arc<RouteCore>,
    pub(crate) request_id: Arc<str>,
    /// The connection this request arrived on, when its [`PeerAddr`] and [`crate::Shutdown`] have not been put into
    /// `extensions` yet. Invariant: `conn.is_some()` implies `extensions` is empty and untouched. They are
    /// materialised on the first access (see [`RequestHead::extensions`]), so a request that never looks at its
    /// extensions never pays for the map.
    pub(crate) conn: Option<Arc<ConnInfo>>,
    /// The map [`RequestHead::extensions`] built from `conn` for a shared reference.
    merged: OnceLock<Extensions>,
}

/// Ready headers and lazy HTTP/1.1 headers are mutually exclusive. The lazy case keeps
/// the bytes for extractors that eventually ask for the full map.
enum RequestHeaders {
    Ready(HeaderMap),
    #[cfg(feature = "server")]
    Lazy {
        raw: LazyHead,
        built: OnceLock<Box<HeaderMap>>,
    },
}

/// The raw head of a request whose header map has not been built, and what the body extractors need to know about its
/// headers without building it.
#[cfg(feature = "server")]
pub(crate) struct LazyHead {
    /// The request head as received, request line and headers.
    pub(crate) head: bytes::Bytes,
    /// The first `Content-Length`, if it parses.
    pub(crate) content_length: Option<u32>,
    /// Whether the first `Content-Type` is a JSON type.
    pub(crate) json: bool,
}

#[cfg(feature = "server")]
impl fmt::Debug for LazyHead {
    /// The head holds credentials in the clear: only its length is shown.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LazyHead")
            .field("head_len", &self.head.len())
            .field("content_length", &self.content_length)
            .field("json", &self.json)
            .finish()
    }
}

impl fmt::Debug for RequestHeaders {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ready(headers) => f
                .debug_tuple("Ready")
                .field(&RedactedHeaders(headers))
                .finish(),
            #[cfg(feature = "server")]
            Self::Lazy { raw, built } => f
                .debug_struct("Lazy")
                .field("raw", raw)
                .field(
                    "built",
                    &built.get().map(|headers| RedactedHeaders(headers)),
                )
                .finish(),
        }
    }
}

impl fmt::Debug for RequestHead {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RequestHead")
            .field("method", &self.method)
            .field("uri", &self.uri)
            .field("version", &self.version)
            .field("headers", &self.headers)
            .field("params", &self.params)
            .field("request_id", &self.request_id)
            .finish_non_exhaustive()
    }
}

/// Without the network server there is no connection to describe: this type has no values, so `conn` is always `None`.
#[cfg(not(feature = "server"))]
#[derive(Debug)]
pub(crate) enum ConnInfo {}

#[cfg(not(feature = "server"))]
impl ConnInfo {
    fn to_extensions(&self) -> Extensions {
        match *self {}
    }
}

pub(crate) fn parse_query<T: DeserializeOwned>(uri: &Uri) -> Result<T> {
    serde_urlencoded::from_str(uri.query().unwrap_or("")).map_err(|err| {
        AppError::from_code(&codes::INVALID_QUERY, "The query string is invalid.").with_source(err)
    })
}

impl RequestHead {
    /// A head with no connection information; the extensions are whatever `parts` carries.
    pub(crate) fn new(
        parts: Parts,
        params: Vec<(String, String)>,
        core: Arc<RouteCore>,
        request_id: Arc<str>,
    ) -> Self {
        Self {
            method: parts.method,
            uri: parts.uri,
            version: parts.version,
            headers: RequestHeaders::Ready(parts.headers),
            extensions: parts.extensions,
            params: PathParams(params),
            core,
            request_id,
            conn: None,
            merged: OnceLock::new(),
        }
    }

    /// This head's headers are the ones in `head` (the raw request head), and are built when first looked at.
    #[cfg(feature = "server")]
    pub(crate) fn with_lazy_headers(mut self, lazy: LazyHead) -> Self {
        debug_assert!(
            matches!(&self.headers, RequestHeaders::Ready(headers) if headers.is_empty())
        );
        self.headers = RequestHeaders::Lazy {
            raw: lazy,
            built: OnceLock::new(),
        };
        self
    }

    /// The declared `Content-Length`, without building the header map when it is not built.
    fn declared_length(&self) -> Option<u64> {
        match &self.headers {
            RequestHeaders::Ready(headers) => declared_length(headers),
            #[cfg(feature = "server")]
            RequestHeaders::Lazy { raw, .. } => raw.content_length.map(u64::from),
        }
    }

    /// Whether the content type is a JSON type, without building the header map when it is not built.
    fn has_json_content_type(&self) -> bool {
        match &self.headers {
            RequestHeaders::Ready(headers) => is_json_content_type(headers),
            #[cfg(feature = "server")]
            RequestHeaders::Lazy { raw, .. } => raw.json,
        }
    }

    #[cfg(feature = "server")]
    /// A head whose extensions (empty `parts.extensions`) are to show the connection's [`PeerAddr`] and [`crate::Shutdown`],
    /// built only when something looks at them.
    pub(crate) fn with_conn(
        parts: Parts,
        params: Vec<(String, String)>,
        core: Arc<RouteCore>,
        request_id: Arc<str>,
        conn: Arc<ConnInfo>,
    ) -> Self {
        debug_assert!(parts.extensions.is_empty());
        Self {
            conn: Some(conn),
            ..Self::new(parts, params, core, request_id)
        }
    }

    /// The HTTP method.
    pub fn method(&self) -> &Method {
        &self.method
    }

    /// The raw request URI.
    pub fn uri(&self) -> &Uri {
        &self.uri
    }

    /// The raw (still percent-encoded) path.
    pub fn path(&self) -> &str {
        self.uri.path()
    }

    /// The HTTP version.
    pub fn version(&self) -> Version {
        self.version
    }

    /// The request headers.
    pub fn headers(&self) -> &HeaderMap {
        match &self.headers {
            RequestHeaders::Ready(headers) => headers,
            #[cfg(feature = "server")]
            RequestHeaders::Lazy { raw, built } => {
                built.get_or_init(|| Box::new(crate::h1::build_headers(&raw.head)))
            }
        }
    }

    /// Typed per-request extensions. On the network server they hold the connection's [`PeerAddr`] and
    /// `Shutdown` (built on first access).
    pub fn extensions(&self) -> &Extensions {
        match &self.conn {
            Some(conn) => self.merged.get_or_init(|| conn.to_extensions()),
            None => &self.extensions,
        }
    }

    /// Mutable per-request extensions.
    pub fn extensions_mut(&mut self) -> &mut Extensions {
        if let Some(conn) = self.conn.take() {
            // Keep the map a shared read already built, so that what was seen stays what is there.
            self.extensions = self.merged.take().unwrap_or_else(|| conn.to_extensions());
        }
        &mut self.extensions
    }

    /// The validated or generated request ID.
    pub fn request_id(&self) -> &str {
        &self.request_id
    }

    /// Decoded path parameters in route order.
    pub fn params(&self) -> &[(String, String)] {
        &self.params.0
    }

    /// Parses the path parameter `name` with [`FromStr`].
    ///
    /// A value that does not parse is a `400`; the value is never echoed. A
    /// name the route does not declare is a programming error (`500`).
    ///
    /// # Errors
    ///
    /// Returns `400` (`INVALID_PATH_PARAM`) when the value does not parse as `T`, and a `500` internal
    /// error when the route declares no path parameter called `name`.
    pub fn param<T>(&self, name: &str) -> Result<T>
    where
        T: FromStr,
        T::Err: std::error::Error + Send + Sync + 'static,
    {
        let Some((_, raw)) = self.params.0.iter().find(|(key, _)| key == name) else {
            return Err(AppError::internal(format!(
                "route declares no path parameter `{name}`"
            )));
        };
        raw.parse::<T>().map_err(|err| {
            AppError::from_code(
                &codes::INVALID_PATH_PARAM,
                format!("Path parameter `{name}` is invalid."),
            )
            .with_source(err)
        })
    }

    /// Deserialises the query string (`application/x-www-form-urlencoded` rules).
    ///
    /// # Errors
    ///
    /// Returns `400` (`INVALID_QUERY`) when the query string cannot be deserialised into `T`.
    pub fn query<T: DeserializeOwned>(&self) -> Result<T> {
        parse_query(&self.uri)
    }

    /// Returns the registered singleton `T`.
    ///
    /// # Errors
    ///
    /// Returns a `503` (`SERVICE_UNAVAILABLE_PROVIDER`) error when no provider of type `T` is
    /// visible to this route's scope.
    pub fn service<T: Any + Send + Sync>(&self) -> Result<Arc<T>> {
        self.core.scope.get::<T>().ok_or_else(|| {
            AppError::from_code(
                &codes::SERVICE_UNAVAILABLE_PROVIDER,
                "A required service is not available.",
            )
            .with_source(format!(
                "service `{}` is not registered",
                std::any::type_name::<T>()
            ))
        })
    }

    pub(crate) fn config(&self) -> &ServerConfig {
        &self.core.config
    }

    /// An empty stand-in used while the real head is lent to a hook. Allocates nothing.
    pub(crate) fn hollow(&self) -> RequestHead {
        RequestHead::new(
            http::Request::new(()).into_parts().0,
            Vec::new(),
            Arc::clone(&self.core),
            Arc::clone(&self.request_id),
        )
    }
}

/// An owned request: its [`RequestHead`] plus a body that can be read exactly once.
///
/// `Context` dereferences to [`RequestHead`], so `ctx.method()`, `ctx.param()`
/// and friends are available directly.
#[derive(Debug)]
pub struct Context {
    pub(crate) head: RequestHead,
    body: Option<HttpBody>,
}

impl Deref for Context {
    type Target = RequestHead;

    fn deref(&self) -> &RequestHead {
        &self.head
    }
}

impl DerefMut for Context {
    fn deref_mut(&mut self) -> &mut RequestHead {
        &mut self.head
    }
}

impl Context {
    pub(crate) fn from_parts(head: RequestHead, body: Option<HttpBody>) -> Self {
        Self { head, body }
    }

    /// Moves the whole request out, leaving an empty shell (used by the `Context` extractor).
    pub(crate) fn take(&mut self) -> Context {
        let shell = Context {
            head: self.head.hollow(),
            body: None,
        };
        std::mem::replace(self, shell)
    }

    /// Takes the raw streaming body. The body can be taken only once.
    ///
    /// # Errors
    ///
    /// Returns `BODY_ALREADY_CONSUMED` when the body was already taken.
    pub fn take_body(&mut self) -> Result<HttpBody> {
        self.body.take().ok_or_else(|| {
            AppError::from_code(
                &codes::BODY_ALREADY_CONSUMED,
                "The request body was already consumed.",
            )
        })
    }

    /// Reads the whole body into memory, bounded by `max_body_bytes`.
    ///
    /// # Errors
    ///
    /// Returns `413` when the declared `Content-Length` or the streamed body exceeds `max_body_bytes`,
    /// `BODY_ALREADY_CONSUMED` when the body was already taken, and `BODY_READ_FAILED` when reading fails.
    pub async fn bytes(&mut self) -> Result<Bytes> {
        let limit = self.head.config().max_body_bytes;
        reject_declared_oversize(self.head.declared_length(), limit)?;
        self.take_body()?.read_to_bytes(limit).await
    }

    /// Reads and deserialises a JSON body.
    ///
    /// `415` for a non-JSON content type, `413` past the JSON limit, `400` for
    /// malformed JSON and `422` when the JSON does not match `T`.
    ///
    /// # Errors
    ///
    /// Returns `415` for a non-JSON content type, `413` past the JSON limit, `400` for malformed JSON,
    /// `422` when the JSON does not match `T`, and `BODY_ALREADY_CONSUMED` when the body was already taken.
    pub async fn json<T: DeserializeOwned>(&mut self) -> Result<T> {
        if !self.head.has_json_content_type() {
            return Err(AppError::unsupported_media_type("application/json"));
        }
        let limit = self.head.config().json_limit();
        reject_declared_oversize(self.head.declared_length(), limit)?;
        let bytes = self.take_body()?.read_to_bytes(limit).await?;
        parse_json(&bytes)
    }
}

pub(crate) fn parse_json<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    serde_json::from_slice(bytes).map_err(|err| {
        use serde_json::error::Category;
        match err.classify() {
            Category::Data => AppError::from_code(
                &codes::UNPROCESSABLE,
                "The request body does not match the expected shape.",
            )
            .with_source(err),
            Category::Syntax | Category::Eof | Category::Io => AppError::from_code(
                &codes::MALFORMED_JSON,
                "The request body is not valid JSON.",
            )
            .with_source(err),
        }
    })
}

/// Rejects a declared `Content-Length` over `limit` before reading anything.
fn reject_declared_oversize(declared: Option<u64>, limit: usize) -> Result<()> {
    match declared {
        Some(len) if len > limit as u64 => Err(AppError::payload_too_large(limit)),
        _ => Ok(()),
    }
}

/// The declared `Content-Length` of a request, if it has one that parses.
fn declared_length(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
}

/// `application/json` or any `application/*+json` type, parameters ignored.
fn is_json_content_type(headers: &HeaderMap) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(is_json_media_type)
}

/// [`is_json_content_type`] for the value of the header.
pub(crate) fn is_json_media_type(value: &str) -> bool {
    let essence = value
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    essence == "application/json"
        || (essence.starts_with("application/")
            && essence.ends_with("+json")
            && essence.len() > "application/+json".len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::HeaderValue;

    fn headers(ct: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(CONTENT_TYPE, HeaderValue::from_str(ct).unwrap());
        h
    }

    #[test]
    fn json_content_type_table() {
        for ok in [
            "application/json",
            "Application/JSON",
            "application/json; charset=utf-8",
            "application/problem+json",
            "application/vnd.api+json",
        ] {
            assert!(is_json_content_type(&headers(ok)), "{ok}");
        }
        for bad in [
            "text/plain",
            "application/jsonx",
            "application/+json",
            "application/",
            "json",
            "",
        ] {
            assert!(!is_json_content_type(&headers(bad)), "{bad}");
        }
        assert!(!is_json_content_type(&HeaderMap::new()));
    }
}

/// The remote socket address of the TCP peer, put in the request extensions by the network server
/// (and by `steelwake-testing`'s clients). It is the *connection* peer, which behind a proxy is the proxy:
/// use a trusted-proxy policy (`steelwake-auth`) to derive the client address; never read `X-Forwarded-For` directly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerAddr(pub std::net::SocketAddr);
