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
use std::task::Poll;
use std::time::Duration;

use hyper::server::conn::http1;
use hyper_util::rt::TokioIo;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::app::{App, RunningApp};
use crate::codes;
use crate::config::ServerConfig;
use crate::error::{AppError, Result};
use crate::fast::{ConnService, ConnShared};
use crate::h1::{self, Replay, Resume};
use crate::lazy_timer::LazyTimer;
use crate::service::AppService;
use crate::signals::{ConnInfo, Shutdown};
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
    ///
    /// # Errors
    ///
    /// Returns the error of [`App::build`] if the app cannot be built, `SWK-E005` if `addr` cannot be
    /// bound, and the error of [`RunningApp::serve`] otherwise.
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

impl App {
    /// [`App::listen`], serving connections on `workers` dedicated threads instead of the ambient runtime's pool.
    ///
    /// See [`RunningApp::serve_thread_per_core`] for what that means and when it pays.
    ///
    /// # Errors
    /// As [`App::listen`], and `SWK-E008` if a worker thread cannot be started.
    pub async fn listen_thread_per_core(
        self,
        addr: impl Into<ListenAddr>,
        workers: usize,
    ) -> Result<()> {
        let addr = addr.into().socket_addr();
        let running = self.build().await?;
        let listener = TcpListener::bind(addr).await.map_err(|err| {
            AppError::from_code(&codes::BIND_FAILED, format!("Could not bind {addr}."))
                .with_source(err)
        })?;
        tracing::info!(%addr, workers, "listening (thread per core)");

        let trigger = running.clone();
        tokio::spawn(async move {
            wait_for_signal().await;
            trigger.shutdown();
        });
        running.serve_thread_per_core(listener, workers).await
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
    ///
    /// # Errors
    ///
    /// Does not fail once running: errors from accepting a connection are logged and retried, and the
    /// future resolves with `Ok(())` after the drain. The `Result` is shared with the other `serve_*`
    /// entry points, which can fail at startup.
    pub async fn serve(self, listener: TcpListener) -> Result<()> {
        self.serve_inner(listener, None, None).await
    }

    /// Like [`RunningApp::serve`], but every connection is served by one of `workers` dedicated threads, each running
    /// its own single-threaded Tokio runtime ("thread per core"). One task accepts and deals connections out round
    /// robin; after that a connection never leaves its thread, so there is no work stealing, no cross-core wake-up and
    /// no shared run queue, and tasks a handler spawns run on the same thread. Handlers must not block it (the usual
    /// rule, with less slack: a blocked worker stalls its share of the connections).
    ///
    /// This lowers the CPU a request costs (about a third less user-space time in this repository's benchmark) and
    /// pays when the server is CPU-bound and the load is spread over many connections. A few very busy connections
    /// are better off on the work-stealing pool that [`RunningApp::serve`] uses. Lifecycle hooks and providers keep
    /// running on the caller's runtime; shutdown behaves exactly as for `serve`.
    ///
    /// # Errors
    /// `SWK-E008` if a worker thread cannot be started, or `workers` is zero.
    pub async fn serve_thread_per_core(self, listener: TcpListener, workers: usize) -> Result<()> {
        let pool = Workers::start(workers)?;
        let result = self
            .serve_inner(listener, None, Some(Arc::clone(&pool)))
            .await;
        pool.stop();
        result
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
        self.serve_inner(listener, Some((acceptor, tls.handshake_deadline())), None)
            .await
    }

    async fn serve_inner(
        self,
        listener: TcpListener,
        tls: Option<TlsParts>,
        workers: Option<Arc<Workers>>,
    ) -> Result<()> {
        let config = self.service.config().clone();
        let tracker = TaskTracker::new();
        let force_stop = CancellationToken::new();
        let signals = Shutdown::new(self.shutdown.clone(), force_stop.clone(), tracker.clone());
        let connections = Arc::new(Semaphore::new(config.max_connections));

        loop {
            let (stream, peer, permit) = match self.accept_next(&listener, &connections).await {
                Accepted::Stop => break,
                Accepted::Retry => continue,
                Accepted::Connection(stream, peer, permit) => (stream, peer, permit),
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
            let tls_parts = tls.clone();
            launch_connection(&tracker, workers.as_deref(), tls_parts, stream, conn);
        }

        // Stop accepting and free the port before draining.
        drop(listener);
        drain(&tracker, &force_stop, config.shutdown_deadline).await;
        // Connections are gone; now release providers, in reverse initialisation order.
        self.close().await;
        Ok(())
    }

    /// Waits for a free connection slot and the next accepted connection, or for shutdown.
    async fn accept_next(&self, listener: &TcpListener, connections: &Arc<Semaphore>) -> Accepted {
        let permit = tokio::select! {
            biased;
            () = self.shutdown.cancelled() => return Accepted::Stop,
            permit = Arc::clone(connections).acquire_owned() => match permit {
                Ok(permit) => permit,
                Err(_closed) => return Accepted::Stop,
            },
        };
        tokio::select! {
            biased;
            () = self.shutdown.cancelled() => Accepted::Stop,
            accepted = listener.accept() => match accepted {
                Ok((stream, peer)) => Accepted::Connection(stream, peer, permit),
                Err(err) => {
                    // Typically EMFILE or ECONNABORTED: log, back off briefly, keep serving.
                    tracing::warn!(error = %err, "accept failed");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    Accepted::Retry
                }
            },
        }
    }
}

/// What one turn of the accept loop produced.
enum Accepted {
    /// Shutdown was signalled (or the connection limiter closed): leave the loop.
    Stop,
    /// Accepting failed and was logged: try again.
    Retry,
    /// A connection and the slot it occupies.
    Connection(TcpStream, SocketAddr, tokio::sync::OwnedSemaphorePermit),
}

/// Starts serving one accepted connection, over TLS when configured.
fn launch_connection(
    tracker: &TaskTracker,
    workers: Option<&Workers>,
    tls: Option<TlsParts>,
    stream: TcpStream,
    conn: Conn,
) {
    match tls {
        None => {
            let stall = conn.config.write_stall_timeout;
            launch(tracker, workers, stream, move |stream| {
                serve_http1(WriteStall::new(stream, stall), conn)
            });
        }
        #[cfg(feature = "tls")]
        Some(parts) => {
            launch(tracker, workers, stream, move |stream| {
                serve_tls_connection(stream, parts, conn)
            });
        }
        #[cfg(not(feature = "tls"))]
        Some(never) => match never {},
    }
}

/// Waits for the connections to finish, and cancels what is left once `deadline` has passed.
async fn drain(tracker: &TaskTracker, force_stop: &CancellationToken, deadline: Duration) {
    tracker.close();
    if tokio::time::timeout(deadline, tracker.wait())
        .await
        .is_err()
    {
        tracing::warn!("shutdown deadline reached; cancelling remaining connections");
        force_stop.cancel();
        tracker.wait().await;
    }
}

/// Spawns the task serving `stream`: on the ambient runtime, or on one of the dedicated worker threads. A stream is
/// registered with the reactor of the runtime that created it, so for a worker it is taken out of the acceptor's
/// reactor here and registered with the worker's own inside the task.
fn launch<F>(
    tracker: &TaskTracker,
    workers: Option<&Workers>,
    stream: TcpStream,
    serve: impl FnOnce(TcpStream) -> F + Send + 'static,
) where
    F: Future<Output = ()> + Send + 'static,
{
    let Some(workers) = workers else {
        tracker.spawn(serve(stream));
        return;
    };
    let std_stream = match stream.into_std() {
        Ok(stream) => stream,
        Err(err) => {
            tracing::debug!(error = %err, "could not hand a connection to a worker");
            return;
        }
    };
    workers.spawn(tracker.track_future(async move {
        match TcpStream::from_std(std_stream) {
            Ok(stream) => serve(stream).await,
            Err(err) => {
                tracing::debug!(error = %err, "could not register a connection with its worker");
            }
        }
    }));
}

/// The dedicated threads of [`RunningApp::serve_thread_per_core`], one single-threaded runtime each.
struct Workers {
    handles: Vec<tokio::runtime::Handle>,
    stops: Vec<Arc<tokio::sync::Notify>>,
    threads: std::sync::Mutex<Vec<std::thread::JoinHandle<()>>>,
    next: std::sync::atomic::AtomicUsize,
}

impl Workers {
    fn start(count: usize) -> Result<Arc<Self>> {
        let failed = |why: String| {
            AppError::from_code(&codes::SERVE_FAILED, "Could not start the worker threads.")
                .with_source(why)
        };
        if count == 0 {
            return Err(failed("the number of workers must be at least 1".into()));
        }
        let mut handles = Vec::with_capacity(count);
        let mut stops = Vec::with_capacity(count);
        let mut threads = Vec::with_capacity(count);
        for index in 0..count {
            let stop = Arc::new(tokio::sync::Notify::new());
            let (ready_tx, ready_rx) = std::sync::mpsc::channel();
            let thread_stop = Arc::clone(&stop);
            let thread = std::thread::Builder::new()
                .name(format!("steelwake-worker-{index}"))
                .spawn(move || {
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build();
                    match runtime {
                        Ok(runtime) => {
                            let _ = ready_tx.send(Ok(runtime.handle().clone()));
                            runtime.block_on(thread_stop.notified());
                        }
                        Err(err) => {
                            let _ = ready_tx.send(Err(err.to_string()));
                        }
                    }
                })
                .map_err(|err| failed(err.to_string()))?;
            threads.push(thread);
            stops.push(stop);
            match ready_rx.recv() {
                Ok(Ok(handle)) => handles.push(handle),
                Ok(Err(why)) => return Err(failed(why)),
                Err(_) => return Err(failed("a worker thread exited early".into())),
            }
        }
        Ok(Arc::new(Self {
            handles,
            stops,
            threads: std::sync::Mutex::new(threads),
            next: std::sync::atomic::AtomicUsize::new(0),
        }))
    }

    fn spawn<F>(&self, future: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let index =
            self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % self.handles.len();
        self.handles[index].spawn(future);
    }

    /// Ends the worker runtimes (their connections are gone by now) and joins the threads.
    fn stop(&self) {
        for stop in &self.stops {
            stop.notify_one();
        }
        let threads = std::mem::take(
            &mut *self
                .threads
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        for thread in threads {
            let _ = thread.join();
        }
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
    /// The Hyper service of this connection (see [`crate::fast`]).
    fn hyper_service(&self) -> ConnService {
        ConnService(Arc::new(ConnShared {
            app: self.service.clone(),
            conn: Arc::new(ConnInfo {
                peer: self.peer,
                signals: self.signals.clone(),
            }),
        }))
    }
}

/// Lets a connection task poll its cancellation futures only when one of them has actually woken it.
///
/// `CancellationToken::cancelled()` checks the token under a lock each time it is polled, and a connection task is
/// polled on every request. The cancellation futures are therefore polled with this gate's waker instead of the task's:
/// waking the gate marks it and wakes the task, and the task polls them only when it finds the mark.
struct CancelGate {
    woken: std::sync::atomic::AtomicBool,
    task: futures_util::task::AtomicWaker,
}

impl CancelGate {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            // The first poll registers the futures with the gate's waker.
            woken: std::sync::atomic::AtomicBool::new(true),
            task: futures_util::task::AtomicWaker::new(),
        })
    }

    fn take_woken(&self) -> bool {
        self.woken.load(std::sync::atomic::Ordering::Acquire)
            && self.woken.swap(false, std::sync::atomic::Ordering::AcqRel)
    }
}

impl std::task::Wake for CancelGate {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.woken.store(true, std::sync::atomic::Ordering::Release);
        self.task.wake();
    }
}

/// How the first stage of [`drive`] ended.
enum Stage<T> {
    Finished(T),
    Forced,
    Graceful,
}

/// Drives one connection until it ends, shutdown is signalled (graceful, then forced) or the force-stop fires.
/// Returns what the connection produced, or `None` when it was cut off by the force-stop.
async fn drive<F, T>(
    connection: F,
    graceful: impl FnOnce(Pin<&mut F>),
    signals: &Shutdown,
) -> Option<T>
where
    F: Future<Output = T>,
{
    // `signals` belongs to this connection (see `Shutdown::for_connection`): waiting on the root tokens instead would
    // take one lock shared by every connection each time this task is polled, that is, on every request.
    let force = signals.force();
    let graceful_signal = signals.graceful();
    tokio::pin!(connection);

    let gate = CancelGate::new();
    let gate_waker = std::task::Waker::from(Arc::clone(&gate));
    let forced = force.cancelled();
    let graceful_requested = graceful_signal.cancelled();
    tokio::pin!(forced, graceful_requested);
    let mut registered = None::<std::task::Waker>;
    let stage = std::future::poll_fn(|cx| {
        // Polls of the same connection usually come from the same task. Avoid writing the
        // AtomicWaker on each one, but register again if the future moves to another task.
        if !registered
            .as_ref()
            .is_some_and(|waker| waker.will_wake(cx.waker()))
        {
            gate.task.register(cx.waker());
            registered = Some(cx.waker().clone());
        }
        if let Poll::Ready(result) = connection.as_mut().poll(cx) {
            return Poll::Ready(Stage::Finished(result));
        }
        if gate.take_woken() {
            // AtomicWaker::wake takes the registered waker. Re-arm it before polling the signals.
            gate.task.register(cx.waker());
            let mut cancel_cx = std::task::Context::from_waker(&gate_waker);
            if forced.as_mut().poll(&mut cancel_cx).is_ready() {
                return Poll::Ready(Stage::Forced);
            }
            if graceful_requested.as_mut().poll(&mut cancel_cx).is_ready() {
                return Poll::Ready(Stage::Graceful);
            }
        }
        Poll::Pending
    })
    .await;
    match stage {
        Stage::Finished(result) => Some(result),
        Stage::Forced => None,
        Stage::Graceful => {
            graceful(connection.as_mut());
            tokio::select! {
                result = connection.as_mut() => Some(result),
                () = force.cancelled() => None,
            }
        }
    }
}

/// Serves one HTTP/1.1 connection: the lean loop of [`crate::h1`] for the requests it understands, Hyper for the
/// rest (and for the remainder of the connection once it has taken over).
async fn serve_http1<IO>(mut io: IO, conn: Conn)
where
    IO: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let service = conn.hyper_service();
    let closing = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let outcome = {
        let fast = h1::run(&mut io, &service, &conn.config, &closing);
        let flag = Arc::clone(&closing);
        let stop = move |_: Pin<&mut _>| flag.store(true, std::sync::atomic::Ordering::Relaxed);
        drive(fast, stop, &conn.signals).await
    };
    let (prefix, first) = match outcome {
        None | Some(h1::Outcome::Done) => return,
        Some(h1::Outcome::Handover { prefix, first }) => (prefix, first),
    };
    let connection = http1::Builder::new()
        .timer(LazyTimer::new())
        .header_read_timeout(conn.config.header_read_timeout)
        // One `send` per response instead of a `writev` of head and body: faster for the small responses that
        // dominate, and a large body costs one extra in-memory copy next to the kernel's own.
        .writev(false)
        .max_header_size(conn.config.max_header_bytes)
        .max_buf_size(conn.config.max_header_bytes)
        .serve_connection(
            TokioIo::new(Replay::new(prefix, io)),
            Resume::new(service, first),
        )
        // WebSocket (and any other `Upgrade`) hands the IO to the handler that asked for it.
        .with_upgrades();
    let result = drive(
        connection,
        hyper::server::conn::http1::UpgradeableConnection::graceful_shutdown,
        &conn.signals,
    )
    .await;
    if let Some(Err(err)) = result {
        tracing::debug!(error = %err, "connection ended with error");
    }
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
    if tls.get_ref().1.alpn_protocol() == Some(b"h2") {
        serve_http2(TokioIo::new(tls), conn).await;
    } else {
        serve_http1(tls, conn).await;
    }
}

#[cfg(feature = "tls")]
async fn serve_http2<IO>(io: IO, conn: Conn)
where
    IO: hyper::rt::Read + hyper::rt::Write + Unpin + Send + 'static,
{
    use h2_limits::*;
    let activity = Arc::new(crate::h2_conn::Activity::default());
    let service = crate::h2_conn::TrackedService::new(conn.hyper_service(), Arc::clone(&activity));
    let connection = hyper::server::conn::http2::Builder::new(hyper_util::rt::TokioExecutor::new())
        .timer(hyper_util::rt::TokioTimer::new())
        .max_concurrent_streams(MAX_CONCURRENT_STREAMS)
        .max_pending_accept_reset_streams(MAX_PENDING_ACCEPT_RESET_STREAMS)
        .max_local_error_reset_streams(MAX_LOCAL_ERROR_RESET_STREAMS)
        .initial_stream_window_size(INITIAL_STREAM_WINDOW)
        .initial_connection_window_size(INITIAL_CONNECTION_WINDOW)
        .max_send_buf_size(MAX_SEND_BUF)
        .max_header_list_size(u32::try_from(conn.config.max_header_bytes).unwrap_or(u32::MAX))
        .keep_alive_interval(KEEP_ALIVE_INTERVAL)
        .keep_alive_timeout(KEEP_ALIVE_TIMEOUT)
        .serve_connection(io, service);
    let limits = crate::h2_conn::Limits {
        first_stream: conn.config.http2_first_stream_timeout,
        idle: conn.config.http2_idle_timeout,
        max_age: conn.config.http2_max_connection_age,
        grace: conn.config.handler_deadline,
    };
    let lifecycle = crate::h2_conn::Lifecycle::new(
        connection,
        hyper::server::conn::http2::Connection::graceful_shutdown,
        activity,
        limits,
    );
    let result = drive(
        lifecycle,
        crate::h2_conn::Lifecycle::graceful_shutdown,
        &conn.signals,
    )
    .await;
    if let Some(Err(err)) = result {
        tracing::debug!(error = %err, "connection ended with error");
    }
}
