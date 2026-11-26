//! The Hyper/Tokio network server (feature `server`).
//!
//! Accepts connections up to `max_connections`, serves each on a tracked task
//! with HTTP/1.1 header-read timeouts, and shuts down gracefully: stop
//! accepting and release the port first, let in-flight work drain for
//! `shutdown_deadline`, then cancel whatever remains.

use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use tokio::net::TcpListener;
#[cfg(feature = "tls")]
use tokio::net::TcpStream;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tower::ServiceExt;

use crate::app::{App, RunningApp};
use crate::codes;
use crate::config::ServerConfig;
use crate::context::PeerAddr;
use crate::error::{AppError, Result};
use crate::service::AppService;
use crate::signals::Shutdown;
use crate::stall::WriteStall;

/// Where `listen` binds. A bare port binds loopback only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListenAddr(SocketAddr);

impl ListenAddr {
    /// The socket address.
    pub fn socket_addr(self) -> SocketAddr {
        self.0
    }
}

impl From<u16> for ListenAddr {
    fn from(port: u16) -> Self {
        Self(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port))
    }
}

impl From<SocketAddr> for ListenAddr {
    fn from(addr: SocketAddr) -> Self {
        Self(addr)
    }
}

impl From<(IpAddr, u16)> for ListenAddr {
    fn from((ip, port): (IpAddr, u16)) -> Self {
        Self(SocketAddr::new(ip, port))
    }
}

impl App {
    /// Builds the app, binds `addr` (loopback for a bare port) and serves until
    /// SIGINT/SIGTERM, then shuts down gracefully.
    pub async fn listen(self, addr: impl Into<ListenAddr>) -> Result<()> {
        let addr = addr.into().socket_addr();
        let running = self.build().await?;
        let listener = TcpListener::bind(addr).await.map_err(|err| {
            AppError::from_code(&codes::BIND_FAILED, format!("Could not bind {addr}."))
                .with_source(err)
        })?;
        tracing::info!(%addr, "listening");

        let trigger = running.clone();
        tokio::spawn(async move {
            wait_for_signal().await;
            trigger.shutdown();
        });
        running.serve(listener).await
    }
}

#[cfg(feature = "tls")]
impl App {
    /// [`App::listen`] terminating TLS (HTTP/2 or HTTP/1.1 by ALPN).
    ///
    /// # Errors
    /// As [`App::listen`], and `SWK-E004` for an unusable TLS configuration.
    pub async fn listen_tls(
        self,
        addr: impl Into<ListenAddr>,
        tls: crate::tls::TlsConfig,
    ) -> Result<()> {
        let addr = addr.into().socket_addr();
        let running = self.build().await?;
        let listener = TcpListener::bind(addr).await.map_err(|err| {
            AppError::from_code(&codes::BIND_FAILED, format!("Could not bind {addr}."))
                .with_source(err)
        })?;
        tracing::info!(%addr, "listening (TLS)");
        let trigger = running.clone();
        tokio::spawn(async move {
            wait_for_signal().await;
            trigger.shutdown();
        });
        running.serve_tls(listener, tls).await
    }
}

async fn wait_for_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let Ok(mut term) = signal(SignalKind::terminate()) else {
            let _ = tokio::signal::ctrl_c().await;
            return;
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

impl RunningApp {
    /// Serves HTTP/1.1 on an existing listener until [`RunningApp::shutdown`].
    ///
    /// Returns after in-flight requests drained (or were cancelled at
    /// `shutdown_deadline`); the listener, and so the port, is released as soon
    /// as shutdown is signalled. Connections upgraded to WebSocket are handed to
    /// tasks spawned through [`crate::Shutdown::spawn`], which the drain also waits for.
    pub async fn serve(self, listener: TcpListener) -> Result<()> {
        self.serve_inner(listener, None).await
    }

    /// Like [`RunningApp::serve`] but terminating TLS; HTTP/2 or HTTP/1.1 is chosen by ALPN.
    ///
    /// A handshake that does not finish within the configured timeout, or that fails certificate or protocol
    /// checks, closes that connection only.
    ///
    /// # Errors
    /// `SWK-E004` if the TLS configuration cannot be turned into an acceptor.
    #[cfg(feature = "tls")]
    pub async fn serve_tls(self, listener: TcpListener, tls: crate::tls::TlsConfig) -> Result<()> {
        let acceptor = tls.acceptor()?;
        self.serve_inner(listener, Some((acceptor, tls.handshake_deadline())))
            .await
    }

    async fn serve_inner(self, listener: TcpListener, tls: Option<TlsParts>) -> Result<()> {
        let config = self.service.config().clone();
        let tracker = TaskTracker::new();
        let force_stop = CancellationToken::new();
        let signals = Shutdown::new(self.shutdown.clone(), force_stop.clone(), tracker.clone());
        let connections = Arc::new(Semaphore::new(config.max_connections));

        loop {
            let permit = tokio::select! {
                biased;
                () = self.shutdown.cancelled() => break,
                permit = Arc::clone(&connections).acquire_owned() => match permit {
                    Ok(permit) => permit,
                    Err(_closed) => break,
                },
            };
            let (stream, peer) = tokio::select! {
                biased;
                () = self.shutdown.cancelled() => break,
                accepted = listener.accept() => match accepted {
                    Ok(pair) => pair,
                    Err(err) => {
                        // Typically EMFILE or ECONNABORTED: log, back off briefly, keep serving.
                        tracing::warn!(error = %err, "accept failed");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                },
            };
            tracing::trace!(%peer, "connection accepted");
            // Best effort: small writes should not wait for Nagle.
            let _ = stream.set_nodelay(true);
            let conn = Conn {
                peer,
                service: self.service.clone(),
                config: config.clone(),
                signals: signals.for_connection(),
                _permit: permit,
            };
            // Without the `tls` feature the parts type is `Infallible` (Copy): the clone is then redundant, not wrong.
            #[cfg_attr(not(feature = "tls"), allow(clippy::clone_on_copy))]
            match tls.clone() {
                None => {
                    let io = TokioIo::new(WriteStall::new(stream, config.write_stall_timeout));
                    tracker.spawn(serve_http1(io, conn));
                }
                #[cfg(feature = "tls")]
                Some(parts) => {
                    tracker.spawn(serve_tls_connection(stream, parts, conn));
                }
                #[cfg(not(feature = "tls"))]
                Some(never) => match never {},
            }
        }

        // Stop accepting and free the port before draining.
        drop(listener);
        tracker.close();
        if tokio::time::timeout(config.shutdown_deadline, tracker.wait())
            .await
            .is_err()
        {
            tracing::warn!("shutdown deadline reached; cancelling remaining connections");
            force_stop.cancel();
            tracker.wait().await;
        }
        // Connections are gone; now release providers, in reverse initialisation order.
        self.close().await;
        Ok(())
    }
}

#[cfg(feature = "tls")]
type TlsParts = (tokio_rustls::TlsAcceptor, Duration);
#[cfg(not(feature = "tls"))]
type TlsParts = std::convert::Infallible;

/// Everything one connection task needs besides the IO.
struct Conn {
    peer: SocketAddr,
    service: AppService,
    config: ServerConfig,
    signals: Shutdown,
    _permit: OwnedSemaphorePermit,
}

impl Conn {
    /// The app service plus the facts handlers may read from the request extensions: the TCP peer and the
    /// shutdown signals.
    fn hyper_service(
        &self,
    ) -> TowerToHyperService<
        tower::util::MapRequest<
            AppService,
            impl FnMut(http::Request<Incoming>) -> http::Request<Incoming> + Clone + use<>,
        >,
    > {
        let peer = self.peer;
        let signals = self.signals.clone();
        TowerToHyperService::new(self.service.clone().map_request(
            move |mut request: http::Request<Incoming>| {
                request.extensions_mut().insert(PeerAddr(peer));
                request.extensions_mut().insert(signals.clone());
                request
            },
        ))
    }
}

/// Drives one hyper connection until it ends, shutdown is signalled (graceful, then forced) or the
/// force-stop fires.
async fn drive<F>(connection: F, graceful: impl FnOnce(Pin<&mut F>), signals: &Shutdown)
where
    F: Future<Output = std::result::Result<(), hyper::Error>>,
{
    // `signals` belongs to this connection (see `Shutdown::for_connection`): waiting on the root tokens instead would
    // take one lock shared by every connection each time this task is polled, that is, on every request.
    let force = signals.force();
    let graceful_signal = signals.graceful();
    tokio::pin!(connection);
    let result = tokio::select! {
        result = connection.as_mut() => result,
        () = force.cancelled() => return,
        () = graceful_signal.cancelled() => {
            graceful(connection.as_mut());
            tokio::select! {
                result = connection.as_mut() => result,
                () = force.cancelled() => return,
            }
        }
    };
    if let Err(err) = result {
        tracing::debug!(error = %err, "connection ended with error");
    }
}

async fn serve_http1<IO>(io: IO, conn: Conn)
where
    IO: hyper::rt::Read + hyper::rt::Write + Unpin + Send + 'static,
{
    let connection = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(conn.config.header_read_timeout)
        .max_header_size(conn.config.max_header_bytes)
        .max_buf_size(conn.config.max_header_bytes)
        .serve_connection(io, conn.hyper_service())
        // WebSocket (and any other `Upgrade`) hands the IO to the handler that asked for it.
        .with_upgrades();
    drive(connection, |c| c.graceful_shutdown(), &conn.signals).await;
}

/// HTTP/2 limits, fixed rather than configurable: they bound what one connection may cost.
#[cfg(feature = "tls")]
mod h2_limits {
    use std::time::Duration;

    /// Concurrent streams per connection.
    pub(super) const MAX_CONCURRENT_STREAMS: u32 = 100;
    /// Streams a client may reset before we accept them (rapid-reset mitigation).
    pub(super) const MAX_PENDING_ACCEPT_RESET_STREAMS: usize = 20;
    /// Streams reset by us because of errors before the connection is closed.
    pub(super) const MAX_LOCAL_ERROR_RESET_STREAMS: usize = 256;
    pub(super) const INITIAL_STREAM_WINDOW: u32 = 256 * 1024;
    pub(super) const INITIAL_CONNECTION_WINDOW: u32 = 1024 * 1024;
    pub(super) const MAX_SEND_BUF: usize = 1024 * 1024;
    pub(super) const KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(30);
    pub(super) const KEEP_ALIVE_TIMEOUT: Duration = Duration::from_secs(10);
}

#[cfg(feature = "tls")]
async fn serve_tls_connection(stream: TcpStream, (acceptor, timeout): TlsParts, conn: Conn) {
    let stream = WriteStall::new(stream, conn.config.write_stall_timeout);
    let tls = match tokio::time::timeout(timeout, acceptor.accept(stream)).await {
        Err(_elapsed) => {
            tracing::debug!(peer = %conn.peer, "TLS handshake timed out");
            return;
        }
        Ok(Err(err)) => {
            tracing::debug!(peer = %conn.peer, error = %err, "TLS handshake failed");
            return;
        }
        Ok(Ok(tls)) => tls,
    };
    let http2 = tls.get_ref().1.alpn_protocol() == Some(b"h2");
    let io = TokioIo::new(tls);
    if http2 {
        serve_http2(io, conn).await;
    } else {
        serve_http1(io, conn).await;
    }
}

#[cfg(feature = "tls")]
async fn serve_http2<IO>(io: IO, conn: Conn)
where
    IO: hyper::rt::Read + hyper::rt::Write + Unpin + Send + 'static,
{
    use h2_limits::*;
    let connection = hyper::server::conn::http2::Builder::new(hyper_util::rt::TokioExecutor::new())
        .timer(TokioTimer::new())
        .max_concurrent_streams(MAX_CONCURRENT_STREAMS)
        .max_pending_accept_reset_streams(MAX_PENDING_ACCEPT_RESET_STREAMS)
        .max_local_error_reset_streams(MAX_LOCAL_ERROR_RESET_STREAMS)
        .initial_stream_window_size(INITIAL_STREAM_WINDOW)
        .initial_connection_window_size(INITIAL_CONNECTION_WINDOW)
        .max_send_buf_size(MAX_SEND_BUF)
        .max_header_list_size(u32::try_from(conn.config.max_header_bytes).unwrap_or(u32::MAX))
        .keep_alive_interval(KEEP_ALIVE_INTERVAL)
        .keep_alive_timeout(KEEP_ALIVE_TIMEOUT)
        .serve_connection(io, conn.hyper_service());
    drive(connection, |c| c.graceful_shutdown(), &conn.signals).await;
}
