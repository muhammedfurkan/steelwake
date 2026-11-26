//! Test utilities for Steelwake applications.
//!
//! [`TestClient`] drives a built app **in-process** through the very same
//! [`AppService`] the network server uses; [`TestServer`] (feature `server`)
//! runs it on a real ephemeral loopback socket. Both expose the same
//! [`RequestBuilder`], so parity between the two transports is one assertion.
//!
//! ```
//! use steelwake_core::prelude::*;
//! use steelwake_testing::TestClient;
//!
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() {
//! let mut app = App::new();
//! app.get("/", || async { "Hello World" }).unwrap();
//! let client = TestClient::new(&app.build().await.unwrap());
//! let response = client.get("/").send().await.unwrap();
//! assert_eq!(response.status(), StatusCode::OK);
//! assert_eq!(response.text(), "Hello World");
//! # }
//! ```

use std::fmt;

use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use http_body_util::{BodyExt, StreamBody};
use serde::Serialize;
use serde::de::DeserializeOwned;
use steelwake_core::{AppService, HttpBody, RunningApp};
use tower::ServiceExt;

#[cfg(feature = "server")]
mod server;
#[cfg(feature = "server")]
pub use server::TestServer;

/// A test-harness failure (invalid request construction or transport error).
#[derive(Debug)]
pub struct TestError(String);

impl TestError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for TestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TestError {}

/// How a request reaches the app.
#[derive(Clone)]
pub(crate) enum Transport {
    InProcess(AppService),
    #[cfg(feature = "server")]
    Socket(std::net::SocketAddr),
}

/// An in-process client over the built app's service.
#[derive(Clone)]
pub struct TestClient {
    transport: Transport,
}

impl TestClient {
    /// Creates a client for a built app. Requests run through the same service
    /// pipeline as real HTTP; nothing is bypassed.
    pub fn new(app: &RunningApp) -> Self {
        Self {
            transport: Transport::InProcess(app.service()),
        }
    }

    /// Starts a request with an arbitrary method.
    pub fn request(&self, method: Method, path: &str) -> RequestBuilder {
        RequestBuilder::new(self.transport.clone(), method, path)
    }

    /// `GET`.
    pub fn get(&self, path: &str) -> RequestBuilder {
        self.request(Method::GET, path)
    }

    /// `HEAD`.
    pub fn head(&self, path: &str) -> RequestBuilder {
        self.request(Method::HEAD, path)
    }

    /// `POST`.
    pub fn post(&self, path: &str) -> RequestBuilder {
        self.request(Method::POST, path)
    }

    /// `PUT`.
    pub fn put(&self, path: &str) -> RequestBuilder {
        self.request(Method::PUT, path)
    }

    /// `PATCH`.
    pub fn patch(&self, path: &str) -> RequestBuilder {
        self.request(Method::PATCH, path)
    }

    /// `DELETE`.
    pub fn delete(&self, path: &str) -> RequestBuilder {
        self.request(Method::DELETE, path)
    }

    /// `OPTIONS`.
    pub fn options(&self, path: &str) -> RequestBuilder {
        self.request(Method::OPTIONS, path)
    }
}

enum Payload {
    Empty,
    Bytes(Bytes),
    /// Sent without a `Content-Length` (chunked on the wire).
    Chunks(Vec<Bytes>),
}

/// Builds one request. Construction errors surface from [`RequestBuilder::send`].
pub struct RequestBuilder {
    transport: Transport,
    method: Method,
    path: String,
    headers: HeaderMap,
    payload: Payload,
    peer: Option<std::net::SocketAddr>,
    error: Option<TestError>,
}

impl RequestBuilder {
    pub(crate) fn new(transport: Transport, method: Method, path: &str) -> Self {
        Self {
            transport,
            method,
            path: path.to_owned(),
            headers: HeaderMap::new(),
            payload: Payload::Empty,
            peer: None,
            error: None,
        }
    }

    /// Sets the TCP peer address the app sees (`steelwake::PeerAddr`) for an **in-process** request, to
    /// exercise trusted-proxy policies. The default is `127.0.0.1:49152`. A request over a real socket
    /// always has the socket's own peer, so using this on a [`TestServer`] request is an error.
    #[must_use]
    pub fn peer(mut self, addr: &str) -> Self {
        match addr.parse() {
            Ok(addr) => self.peer = Some(addr),
            Err(_) => self.error = Some(TestError::new(format!("invalid peer address `{addr}`"))),
        }
        self
    }

    /// Adds a header.
    #[must_use]
    pub fn header(mut self, name: &str, value: &str) -> Self {
        match (HeaderName::try_from(name), HeaderValue::try_from(value)) {
            (Ok(name), Ok(value)) => {
                self.headers.append(name, value);
            }
            _ => self.error = Some(TestError::new(format!("invalid header `{name}`"))),
        }
        self
    }

    /// Sets a raw body.
    #[must_use]
    pub fn body(mut self, body: impl Into<Bytes>) -> Self {
        self.payload = Payload::Bytes(body.into());
        self
    }

    /// Sets a JSON body and `Content-Type: application/json`.
    #[must_use]
    pub fn json<T: Serialize + ?Sized>(mut self, value: &T) -> Self {
        match serde_json::to_vec(value) {
            Ok(bytes) => {
                self.headers.insert(
                    http::header::CONTENT_TYPE,
                    HeaderValue::from_static("application/json"),
                );
                self.payload = Payload::Bytes(Bytes::from(bytes));
            }
            Err(err) => self.error = Some(TestError::new(format!("cannot serialise body: {err}"))),
        }
        self
    }

    /// Sends the body as separate chunks without a declared length.
    #[must_use]
    pub fn chunked(mut self, chunks: Vec<Bytes>) -> Self {
        self.payload = Payload::Chunks(chunks);
        self
    }

    /// Sends the request and collects the whole response.
    ///
    /// # Errors
    ///
    /// Returns a [`TestError`] if building the request failed earlier (for example a body that
    /// could not be serialised), the method, URI or headers do not form a valid HTTP request,
    /// the response body cannot be read, or, for a socket request, the connection, handshake or
    /// exchange fails or `peer()` was set on it (a socket request has its real peer).
    pub async fn send(self) -> Result<TestResponse, TestError> {
        if let Some(err) = self.error {
            return Err(err);
        }
        let body = match self.payload {
            Payload::Empty => HttpBody::empty(),
            Payload::Bytes(bytes) => HttpBody::from_bytes(bytes),
            Payload::Chunks(chunks) => {
                let frames = chunks
                    .into_iter()
                    .map(|c| Ok::<_, std::convert::Infallible>(http_body::Frame::data(c)));
                HttpBody::new(StreamBody::new(futures_util::stream::iter(frames)))
            }
        };
        match self.transport {
            Transport::InProcess(service) => {
                let mut builder = http::Request::builder().method(self.method).uri(&self.path);
                for (name, value) in &self.headers {
                    builder = builder.header(name, value);
                }
                let mut request = builder
                    .body(body)
                    .map_err(|err| TestError::new(format!("invalid request: {err}")))?;
                let peer = self
                    .peer
                    .unwrap_or_else(|| std::net::SocketAddr::from(([127, 0, 0, 1], 49152)));
                request
                    .extensions_mut()
                    .insert(steelwake_core::PeerAddr(peer));
                let response = service
                    .oneshot(request)
                    .await
                    .map_err(|never| match never {})?;
                let (parts, body) = response.into_parts();
                let bytes = body
                    .collect()
                    .await
                    .map_err(|err| TestError::new(format!("response body failed: {err}")))?
                    .to_bytes();
                Ok(TestResponse {
                    status: parts.status,
                    headers: parts.headers,
                    body: bytes,
                })
            }
            #[cfg(feature = "server")]
            Transport::Socket(addr) => {
                if self.peer.is_some() {
                    return Err(TestError::new(
                        "peer() only applies to in-process requests; a socket request has its real peer",
                    ));
                }
                server::send_over_socket(addr, self.method, &self.path, self.headers, body).await
            }
        }
    }
}

/// A fully collected response.
#[derive(Debug, Clone)]
pub struct TestResponse {
    pub(crate) status: StatusCode,
    pub(crate) headers: HeaderMap,
    pub(crate) body: Bytes,
}

impl TestResponse {
    /// The status code.
    pub fn status(&self) -> StatusCode {
        self.status
    }

    /// All headers.
    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    /// A header as text, if present and valid UTF-8.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }

    /// The body bytes.
    pub fn bytes(&self) -> &Bytes {
        &self.body
    }

    /// The body as lossy UTF-8 text.
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    /// Deserialises the body as JSON.
    ///
    /// # Errors
    ///
    /// Returns a [`TestError`] if the body is not valid JSON for `T`.
    pub fn json<T: DeserializeOwned>(&self) -> Result<T, TestError> {
        serde_json::from_slice(&self.body)
            .map_err(|err| TestError::new(format!("response is not the expected JSON: {err}")))
    }
}
