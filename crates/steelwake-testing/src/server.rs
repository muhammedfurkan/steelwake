//! A real-socket test server on an ephemeral loopback port.

use std::net::SocketAddr;
use std::time::Duration;

use http::{HeaderMap, Method};
use http_body_util::BodyExt;
use hyper_util::rt::TokioIo;
use steelwake_core::{App, AppError, HttpBody, RunningApp};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

use crate::{RequestBuilder, TestError, TestResponse, Transport};

/// An app served on `127.0.0.1:<ephemeral>` for the lifetime of the value.
///
/// Dropping without [`TestServer::shutdown`] signals shutdown but does not wait.
pub struct TestServer {
    addr: SocketAddr,
    app: RunningApp,
    task: Option<JoinHandle<Result<(), AppError>>>,
}

impl TestServer {
    /// Builds `app` and serves it on a fresh ephemeral loopback port.
    ///
    /// # Errors
    ///
    /// Returns the [`AppError`] from [`App::build`] (invalid configuration or declaration, or a
    /// failing provider factory), or an internal error if the loopback listener cannot be bound.
    pub async fn start(app: App) -> Result<Self, AppError> {
        let running = app.build().await?;
        Self::serve(running).await
    }

    /// Serves an already built app.
    ///
    /// # Errors
    ///
    /// Returns an internal [`AppError`] if the loopback listener cannot be bound or its local
    /// address cannot be read.
    pub async fn serve(running: RunningApp) -> Result<Self, AppError> {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(AppError::internal)?;
        let addr = listener.local_addr().map_err(AppError::internal)?;
        let task = tokio::spawn(running.clone().serve(listener));
        Ok(Self {
            addr,
            app: running,
            task: Some(task),
        })
    }

    /// The bound address.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The running app handle (for shutdown tests).
    pub fn app(&self) -> &RunningApp {
        &self.app
    }

    /// Starts a request over a real TCP connection.
    pub fn request(&self, method: Method, path: &str) -> RequestBuilder {
        RequestBuilder::new(Transport::Socket(self.addr), method, path)
    }

    /// `GET` over a real socket.
    pub fn get(&self, path: &str) -> RequestBuilder {
        self.request(Method::GET, path)
    }

    /// `POST` over a real socket.
    pub fn post(&self, path: &str) -> RequestBuilder {
        self.request(Method::POST, path)
    }

    /// `HEAD` over a real socket.
    pub fn head(&self, path: &str) -> RequestBuilder {
        self.request(Method::HEAD, path)
    }

    /// Sends raw bytes on a fresh connection and returns everything the server
    /// writes until it closes the connection or `timeout` elapses.
    ///
    /// # Errors
    ///
    /// Returns a [`TestError`] if the connection cannot be opened or the bytes cannot be
    /// written. Hitting `timeout` is not an error: the bytes received so far are returned.
    pub async fn raw(&self, bytes: &[u8], timeout: Duration) -> Result<Vec<u8>, TestError> {
        let mut stream = TcpStream::connect(self.addr)
            .await
            .map_err(|e| TestError::new(format!("connect failed: {e}")))?;
        stream
            .write_all(bytes)
            .await
            .map_err(|e| TestError::new(format!("write failed: {e}")))?;
        let mut out = Vec::new();
        let _ = tokio::time::timeout(timeout, stream.read_to_end(&mut out)).await;
        Ok(out)
    }

    /// Signals shutdown and waits until the server has drained and released the port.
    ///
    /// # Errors
    ///
    /// Returns the [`AppError`] the serving task ended with, or an internal error if that task
    /// panicked or was cancelled.
    pub async fn shutdown(mut self) -> Result<(), AppError> {
        self.app.shutdown();
        match self.task.take() {
            Some(task) => task.await.map_err(AppError::internal)?,
            None => Ok(()),
        }
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.app.shutdown();
    }
}

pub(crate) async fn send_over_socket(
    addr: SocketAddr,
    method: Method,
    path: &str,
    headers: HeaderMap,
    body: HttpBody,
) -> Result<TestResponse, TestError> {
    let stream = TcpStream::connect(addr)
        .await
        .map_err(|e| TestError::new(format!("connect failed: {e}")))?;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|e| TestError::new(format!("handshake failed: {e}")))?;
    tokio::spawn(async move {
        let _ = connection.await;
    });

    let mut builder = http::Request::builder()
        .method(method)
        .uri(path)
        .header(http::header::HOST, addr.to_string());
    for (name, value) in &headers {
        builder = builder.header(name, value);
    }
    let request = builder
        .body(body)
        .map_err(|e| TestError::new(format!("invalid request: {e}")))?;
    let response = sender
        .send_request(request)
        .await
        .map_err(|e| TestError::new(format!("request failed: {e}")))?;
    let (parts, body) = response.into_parts();
    let bytes = body
        .collect()
        .await
        .map_err(|e| TestError::new(format!("response body failed: {e}")))?
        .to_bytes();
    Ok(TestResponse {
        status: parts.status,
        headers: parts.headers,
        body: bytes,
    })
}
