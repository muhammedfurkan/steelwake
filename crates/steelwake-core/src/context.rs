//! The per-request [`Context`] and its body-free [`RequestHead`].

use std::any::Any;
use std::ops::{Deref, DerefMut};
use std::str::FromStr;
use std::sync::Arc;

use bytes::Bytes;
use http::header::{CONTENT_LENGTH, CONTENT_TYPE};
use http::{Extensions, HeaderMap, Method, Uri, Version, request::Parts};
use serde::de::DeserializeOwned;

use crate::body::HttpBody;
use crate::codes;
use crate::config::ServerConfig;
use crate::error::{AppError, Result};
use crate::router::RouteCore;

/// Everything about a request except its body: method, URI, headers,
/// extensions, decoded path parameters, the provider registry and the request ID.
///
/// Parts-only extractors receive `&mut RequestHead`, so they cannot touch the body.
#[derive(Debug)]
pub struct RequestHead {
    pub(crate) parts: Parts,
    pub(crate) params: Vec<(String, String)>,
    /// The route this request matched: its scope, hooks and the server configuration, behind one reference count.
    pub(crate) core: Arc<RouteCore>,
    pub(crate) request_id: Arc<str>,
}

impl RequestHead {
    /// The HTTP method.
    pub fn method(&self) -> &Method {
        &self.parts.method
    }

    /// The raw request URI.
    pub fn uri(&self) -> &Uri {
        &self.parts.uri
    }

    /// The raw (still percent-encoded) path.
    pub fn path(&self) -> &str {
        self.parts.uri.path()
    }

    /// The HTTP version.
    pub fn version(&self) -> Version {
        self.parts.version
    }

    /// The request headers.
    pub fn headers(&self) -> &HeaderMap {
        &self.parts.headers
    }

    /// Typed per-request extensions.
    pub fn extensions(&self) -> &Extensions {
        &self.parts.extensions
    }

    /// Mutable per-request extensions.
    pub fn extensions_mut(&mut self) -> &mut Extensions {
        &mut self.parts.extensions
    }

    /// The validated or generated request ID.
    pub fn request_id(&self) -> &str {
        &self.request_id
    }

    /// Decoded path parameters in route order.
    pub fn params(&self) -> &[(String, String)] {
        &self.params
    }

    /// Parses the path parameter `name` with [`FromStr`].
    ///
    /// A value that does not parse is a `400`; the value is never echoed. A
    /// name the route does not declare is a programming error (`500`).
    pub fn param<T>(&self, name: &str) -> Result<T>
    where
        T: FromStr,
        T::Err: std::error::Error + Send + Sync + 'static,
    {
        let Some((_, raw)) = self.params.iter().find(|(key, _)| key == name) else {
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
    pub fn query<T: DeserializeOwned>(&self) -> Result<T> {
        serde_urlencoded::from_str(self.parts.uri.query().unwrap_or("")).map_err(|err| {
            AppError::from_code(&codes::INVALID_QUERY, "The query string is invalid.")
                .with_source(err)
        })
    }

    /// Returns the registered singleton `T`.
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
        RequestHead {
            parts: http::Request::new(()).into_parts().0,
            params: Vec::new(),
            core: Arc::clone(&self.core),
            request_id: Arc::clone(&self.request_id),
        }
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
    pub fn take_body(&mut self) -> Result<HttpBody> {
        self.body.take().ok_or_else(|| {
            AppError::from_code(
                &codes::BODY_ALREADY_CONSUMED,
                "The request body was already consumed.",
            )
        })
    }

    /// Reads the whole body into memory, bounded by `max_body_bytes`.
    pub async fn bytes(&mut self) -> Result<Bytes> {
        let limit = self.head.config().max_body_bytes;
        reject_declared_oversize(&self.head.parts.headers, limit)?;
        self.take_body()?.read_to_bytes(limit).await
    }

    /// Reads and deserialises a JSON body.
    ///
    /// `415` for a non-JSON content type, `413` past the JSON limit, `400` for
    /// malformed JSON and `422` when the JSON does not match `T`.
    pub async fn json<T: DeserializeOwned>(&mut self) -> Result<T> {
        if !is_json_content_type(&self.head.parts.headers) {
            return Err(AppError::unsupported_media_type("application/json"));
        }
        let limit = self.head.config().json_limit();
        reject_declared_oversize(&self.head.parts.headers, limit)?;
        let bytes = self.take_body()?.read_to_bytes(limit).await?;
        serde_json::from_slice(&bytes).map_err(|err| {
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
}

/// Rejects a declared `Content-Length` over `limit` before reading anything.
fn reject_declared_oversize(headers: &HeaderMap, limit: usize) -> Result<()> {
    let declared = headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok());
    match declared {
        Some(len) if len > limit as u64 => Err(AppError::payload_too_large(limit)),
        _ => Ok(()),
    }
}

/// `application/json` or any `application/*+json` type, parameters ignored.
fn is_json_content_type(headers: &HeaderMap) -> bool {
    let Some(value) = headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()) else {
        return false;
    };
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
