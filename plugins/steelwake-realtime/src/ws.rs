//! WebSocket upgrade and session.

use std::future::Future;
use std::net::SocketAddr;
use std::ops::ControlFlow;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use http::header::{
    CONNECTION, HeaderName, HeaderValue, ORIGIN, SEC_WEBSOCKET_ACCEPT, SEC_WEBSOCKET_KEY,
    SEC_WEBSOCKET_PROTOCOL, SEC_WEBSOCKET_VERSION, UPGRADE,
};
use http::{Method, StatusCode, Version};
use hyper::upgrade::OnUpgrade;
use hyper_util::rt::TokioIo;
use steelwake_core::codes::{ErrorCode, ErrorPhase};
use steelwake_core::{AppError, Context, PeerAddr, Response, Result, Shutdown};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Error as WsError;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::frame::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{Role, WebSocketConfig as WsLibConfig};
use tokio_util::sync::CancellationToken;

/// `426 Upgrade Required` for a WebSocket version other than 13 (the response advertises 13).
static UPGRADE_REQUIRED: ErrorCode = ErrorCode::new(
    "SWKRT-001",
    "Upgrade Required",
    StatusCode::UPGRADE_REQUIRED,
    ErrorPhase::Runtime,
);

use crate::{Permit, Realtime, WebSocketConfig, millis};

#[derive(Debug, Clone)]
pub(crate) struct WsSettings {
    allowed_origins: Vec<String>,
    allow_missing_origin: bool,
    protocols: Vec<String>,
    max_message_bytes: usize,
    max_frame_bytes: usize,
    send_queue: usize,
    recv_queue: usize,
    send_timeout: Duration,
    heartbeat: Duration,
    pong_timeout: Duration,
    close_timeout: Duration,
    max_lifetime: Option<Duration>,
}

impl From<&WebSocketConfig> for WsSettings {
    fn from(c: &WebSocketConfig) -> Self {
        Self {
            allowed_origins: c
                .allowed_origins
                .iter()
                .map(|o| o.to_ascii_lowercase())
                .collect(),
            allow_missing_origin: c.allow_missing_origin,
            protocols: c.protocols.clone(),
            max_message_bytes: c.max_message_bytes,
            max_frame_bytes: c.max_frame_bytes,
            send_queue: c.send_queue,
            recv_queue: c.recv_queue,
            send_timeout: millis(c.send_timeout_ms),
            heartbeat: millis(c.heartbeat_interval_ms),
            pong_timeout: millis(c.pong_timeout_ms),
            close_timeout: millis(c.close_timeout_ms),
            max_lifetime: c.max_lifetime_ms.map(millis),
        }
    }
}

/// An application message. Control frames (ping, pong, close) are handled by the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    /// UTF-8 text.
    Text(String),
    /// Binary data.
    Binary(Bytes),
}

/// Why a message could not be sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SendError {
    /// The connection is over.
    Closed,
    /// The peer is not draining the socket: the send queue stayed full for `send_timeout_ms`, so the session was dropped.
    SlowConsumer,
    /// The queue is full right now (`try_send` only).
    Full,
}

impl std::fmt::Display for SendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Closed => "the WebSocket is closed",
            Self::SlowConsumer => "the WebSocket peer is not reading",
            Self::Full => "the WebSocket send queue is full",
        })
    }
}

impl std::error::Error for SendError {}

enum Outgoing {
    Data(Message),
    Close(u16, String),
}

/// The handler's end of a session.
#[derive(Debug)]
pub struct WebSocket {
    tx: mpsc::Sender<Outgoing>,
    rx: mpsc::Receiver<Message>,
    ended: CancellationToken,
    send_timeout: Duration,
    peer: Option<SocketAddr>,
    protocol: Option<String>,
}

impl std::fmt::Debug for Outgoing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Outgoing")
    }
}

impl WebSocket {
    /// The next message from the peer; `None` once the connection is over (the peer closed, the connection broke,
    /// it missed its heartbeat, or the server is shutting down).
    pub async fn recv(&mut self) -> Option<Message> {
        self.rx.recv().await
    }

    /// Queues `message` for the peer, waiting up to `send_timeout_ms` for space. A peer that leaves the queue full that
    /// long is a slow consumer: the session is dropped and [`SendError::SlowConsumer`] returned.
    ///
    /// # Errors
    /// See [`SendError`].
    pub async fn send(&self, message: Message) -> std::result::Result<(), SendError> {
        match self
            .tx
            .send_timeout(Outgoing::Data(message), self.send_timeout)
            .await
        {
            Ok(()) => Ok(()),
            Err(mpsc::error::SendTimeoutError::Closed(_)) => Err(SendError::Closed),
            Err(mpsc::error::SendTimeoutError::Timeout(_)) => {
                self.ended.cancel();
                Err(SendError::SlowConsumer)
            }
        }
    }

    /// Queues `message` without waiting.
    ///
    /// # Errors
    /// [`SendError::Full`] when the queue is full (the session stays open) or [`SendError::Closed`].
    pub fn try_send(&self, message: Message) -> std::result::Result<(), SendError> {
        self.tx
            .try_send(Outgoing::Data(message))
            .map_err(|e| match e {
                mpsc::error::TrySendError::Full(_) => SendError::Full,
                mpsc::error::TrySendError::Closed(_) => SendError::Closed,
            })
    }

    /// Starts the close handshake with `code` (`1000` normal) and `reason`, then ends the session.
    ///
    /// The reason is cut to at most 123 **bytes** (the RFC 6455 limit for a control frame), on a character boundary.
    /// Only codes that may appear on the wire are sent: `1000`-`1003`, `1007`-`1014`, `3000`-`3999` and `4000`-`4999`.
    /// Any other code (`1004`, `1005`, `1006`, `1015`, below `1000`, `1016`-`2999`, `5000` and up) is a programming
    /// error and is replaced by `1011` (internal error).
    pub async fn close(self, code: u16, reason: &str) {
        let (code, reason) = wire_close(code, reason);
        let _ = self
            .tx
            .send_timeout(Outgoing::Close(code, reason), self.send_timeout)
            .await;
    }

    /// Resolves when the connection is over. Rarely needed: the handler future is dropped at that moment anyway.
    pub async fn closed(&self) {
        self.ended.cancelled().await;
    }

    /// The TCP peer address (behind a proxy this is the proxy: see `steelwake-auth`'s trusted-proxy policy).
    pub fn peer_addr(&self) -> Option<SocketAddr> {
        self.peer
    }

    /// The negotiated sub-protocol.
    pub fn protocol(&self) -> Option<&str> {
        self.protocol.as_deref()
    }
}

/// A validated upgrade request. [`WebSocketUpgrade::on_upgrade`] turns it into the `101` response.
#[derive(Debug)]
pub struct WebSocketUpgrade {
    response: Response,
    on_upgrade: OnUpgrade,
    permit: Permit,
    protocol: Option<String>,
    settings: Arc<WsSettings>,
    shutdown: Shutdown,
    peer: Option<SocketAddr>,
}

fn header_has_token(headers: &http::HeaderMap, name: HeaderName, token: &str) -> bool {
    headers.get_all(name).iter().any(|v| {
        v.to_str()
            .is_ok_and(|v| v.split(',').any(|t| t.trim().eq_ignore_ascii_case(token)))
    })
}

fn bad_upgrade(detail: &'static str) -> AppError {
    AppError::bad_request(detail)
}

impl Realtime {
    /// Validates a WebSocket upgrade request and reserves a connection slot.
    ///
    /// **Authenticate before calling this**: put a `steelwake-auth` hook on the route. This method checks the origin
    /// policy and the caps, not who the caller is, and the caps are global and per peer IP (not per user).
    ///
    /// Checks, in order: `GET` over HTTP/1.1, `Connection: upgrade`, `Upgrade: websocket`,
    /// `Sec-WebSocket-Version: 13` (else `426` advertising `13`), a 16-byte base64 `Sec-WebSocket-Key`, the **origin
    /// policy** (`403`), the connection caps (`503` global, `429` per peer IP), and that the connection really can be upgraded.
    ///
    /// # Errors
    /// `400`, `403`, `426`, `429` or `503` as above. Authentication is not checked here: put a `steelwake-auth` hook on the
    /// route so it runs before this.
    pub fn upgrade(&self, ctx: &mut Context) -> Result<WebSocketUpgrade> {
        let settings = Arc::new(self.ws.clone());
        if ctx.method() != Method::GET {
            return Err(bad_upgrade("A WebSocket upgrade must use GET."));
        }
        if ctx.version() != Version::HTTP_11 {
            return Err(bad_upgrade(
                "WebSockets require HTTP/1.1 (WebSocket over HTTP/2 is not supported).",
            ));
        }
        let headers = ctx.headers();
        let key = handshake_key(headers)?;
        check_origin(headers, &settings)?;
        let protocol = negotiate_protocol(headers, &settings)?;

        let peer = ctx.extensions().get::<PeerAddr>().map(|p| p.0);
        let permit = self.acquire(peer.map(|p| p.ip()))?;
        let on_upgrade = ctx
            .extensions_mut()
            .remove::<OnUpgrade>()
            .ok_or_else(|| bad_upgrade("This connection cannot be upgraded."))?;
        let shutdown = ctx.extensions().get::<Shutdown>().cloned().ok_or_else(|| {
            AppError::internal("no server shutdown handle: WebSockets need the network server")
        })?;

        Ok(WebSocketUpgrade {
            response: switching_protocols(&key, protocol.as_deref())?,
            on_upgrade,
            permit,
            protocol,
            settings,
            shutdown,
            peer,
        })
    }
}

/// Checks the handshake headers (`Connection`, `Upgrade`, version, key) and returns the validated
/// `Sec-WebSocket-Key`.
fn handshake_key(headers: &http::HeaderMap) -> Result<String> {
    if !header_has_token(headers, CONNECTION, "upgrade")
        || !header_has_token(headers, UPGRADE, "websocket")
    {
        return Err(bad_upgrade("This endpoint requires a WebSocket upgrade."));
    }
    // Duplicated version or key headers are ambiguous (which one counts?): refuse them.
    if headers.get_all(SEC_WEBSOCKET_VERSION).iter().count() > 1
        || headers.get_all(SEC_WEBSOCKET_KEY).iter().count() > 1
    {
        return Err(bad_upgrade("Duplicated WebSocket handshake headers."));
    }
    if headers
        .get(SEC_WEBSOCKET_VERSION)
        .and_then(|v| v.to_str().ok())
        != Some("13")
    {
        return Err(
            AppError::from_code(&UPGRADE_REQUIRED, "Unsupported WebSocket version.")
                .with_header(SEC_WEBSOCKET_VERSION, HeaderValue::from_static("13")),
        );
    }
    headers
        .get(SEC_WEBSOCKET_KEY)
        .and_then(|v| v.to_str().ok())
        .filter(|k| {
            k.len() == 24
                && k.ends_with("==")
                && k.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
        })
        .map(str::to_owned)
        .ok_or_else(|| bad_upgrade("The Sec-WebSocket-Key header is missing or malformed."))
}

/// Origin policy: browsers always send Origin, and WebSocket connections are not subject to the same-origin policy,
/// so an unlisted Origin must be refused here or any web page could open a socket with the visitor's cookies.
fn check_origin(headers: &http::HeaderMap, settings: &WsSettings) -> Result<()> {
    match headers.get(ORIGIN) {
        Some(origin) => {
            let allowed = origin.to_str().ok().is_some_and(|o| {
                settings
                    .allowed_origins
                    .iter()
                    .any(|a| *a == o.to_ascii_lowercase())
            });
            if !allowed {
                tracing::debug!(target: "steelwake_realtime", "WebSocket upgrade refused: origin not allowed");
                return Err(AppError::forbidden(
                    "This origin is not allowed to open a WebSocket.",
                ));
            }
        }
        None if !settings.allow_missing_origin => {
            return Err(AppError::forbidden("An Origin header is required."));
        }
        None => {}
    }
    Ok(())
}

/// Picks the first offered sub-protocol the server supports; an offer with no supported entry is refused when the
/// server lists protocols at all.
fn negotiate_protocol(headers: &http::HeaderMap, settings: &WsSettings) -> Result<Option<String>> {
    let protocol = headers
        .get_all(SEC_WEBSOCKET_PROTOCOL)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .find(|offered| settings.protocols.iter().any(|p| p == offered))
        .map(str::to_owned);
    if !settings.protocols.is_empty()
        && protocol.is_none()
        && headers.contains_key(SEC_WEBSOCKET_PROTOCOL)
    {
        return Err(bad_upgrade(
            "None of the offered WebSocket sub-protocols is supported.",
        ));
    }
    Ok(protocol)
}

/// The `101 Switching Protocols` response for an accepted handshake.
fn switching_protocols(key: &str, protocol: Option<&str>) -> Result<Response> {
    let mut response = Response::empty(StatusCode::SWITCHING_PROTOCOLS)
        .with_header(UPGRADE, HeaderValue::from_static("websocket"))
        .with_header(CONNECTION, HeaderValue::from_static("Upgrade"))
        .with_header(
            SEC_WEBSOCKET_ACCEPT,
            HeaderValue::from_str(&derive_accept_key(key.as_bytes()))
                .map_err(AppError::internal)?,
        );
    if let Some(protocol) = protocol {
        response = response.with_header(
            SEC_WEBSOCKET_PROTOCOL,
            HeaderValue::from_str(protocol).map_err(AppError::internal)?,
        );
    }
    Ok(response)
}

impl WebSocketUpgrade {
    /// The sub-protocol that will be negotiated.
    pub fn protocol(&self) -> Option<&str> {
        self.protocol.as_deref()
    }

    /// Returns the `101` response and, once it has been sent, runs `handler` with the session.
    ///
    /// The handler future is **dropped** when the connection ends for any reason, so state it owns is cleaned up by
    /// `Drop`. It runs on the server's tracked tasks: shutdown signals the session, sends `1001 Going Away` and waits.
    pub fn on_upgrade<F, Fut>(self, handler: F) -> Response
    where
        F: FnOnce(WebSocket) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let Self {
            response,
            on_upgrade,
            permit,
            protocol,
            settings,
            shutdown,
            peer,
        } = self;
        let spawner = shutdown.clone();
        spawner.spawn(async move {
            let upgraded = match on_upgrade.await {
                Ok(upgraded) => upgraded,
                Err(error) => {
                    tracing::debug!(target: "steelwake_realtime", %error, "WebSocket upgrade did not complete");
                    return;
                }
            };
            let _permit = permit;
            run_session(TokioIo::new(upgraded), settings, shutdown, peer, protocol, handler).await;
        });
        response
    }
}

fn close_code_for(error: &WsError) -> Option<CloseCode> {
    match error {
        WsError::Capacity(_) => Some(CloseCode::Size),
        WsError::Utf8(_) => Some(CloseCode::Invalid),
        WsError::Protocol(_) => Some(CloseCode::Protocol),
        _ => None,
    }
}

/// Per-session read buffer, allocated eagerly by the WebSocket library.
const READ_BUFFER_BYTES: usize = 8 * 1024;

/// The frame-level library settings for a session.
fn library_config(settings: &WsSettings) -> WsLibConfig {
    WsLibConfig::default()
        // The library allocates this per session up front (default 128 KiB); a socket reads in chunks this size and
        // larger frames simply accumulate, so a small value only costs a few more reads.
        .read_buffer_size(READ_BUFFER_BYTES)
        .max_message_size(Some(settings.max_message_bytes))
        .max_frame_size(Some(settings.max_frame_bytes))
        // Every frame is flushed as soon as it is written, so nothing is buffered between sends; the maximum only
        // has to stay above the (zero) buffer size, which the library asserts.
        .write_buffer_size(0)
        .max_write_buffer_size(
            settings
                .max_message_bytes
                .saturating_mul(2)
                .saturating_add(64 * 1024),
        )
}

/// The longest close reason that fits a control frame (125 bytes of payload minus the 2-byte code).
const MAX_CLOSE_REASON_BYTES: usize = 123;

/// Applies the rules of RFC 6455 section 7.4 to an application's close code and reason.
fn wire_close(code: u16, reason: &str) -> (u16, String) {
    let code = if CloseCode::from(code).is_allowed() {
        code
    } else {
        tracing::warn!(target: "steelwake_realtime", code, "WebSocket::close called with a close code that is not valid on the wire; sending 1011");
        u16::from(CloseCode::Error)
    };
    let mut end = reason.len().min(MAX_CLOSE_REASON_BYTES);
    while !reason.is_char_boundary(end) {
        end -= 1;
    }
    (code, reason[..end].to_owned())
}

fn close_frame(code: CloseCode, reason: &str) -> WsMessage {
    WsMessage::Close(Some(CloseFrame {
        code,
        reason: reason.to_owned().into(),
    }))
}

/// Sleeps until `deadline`, or forever when there is none (a `select!` branch that is currently switched off).
async fn sleep_until_opt(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

/// The socket pump of one session: both halves of the socket, the queues to and from the handler, and the
/// bookkeeping the loop in [`run_session`] dispatches on.
struct Pump<IO> {
    sink: SplitSink<WebSocketStream<IO>, WsMessage>,
    stream: SplitStream<WebSocketStream<IO>>,
    in_tx: mpsc::Sender<Message>,
    out_rx: mpsc::Receiver<Outgoing>,
    settings: Arc<WsSettings>,
    /// One inbound message that the handler's queue had no room for yet. While it is held the socket is not read
    /// (TCP backpressure reaches the peer) but outgoing messages keep flowing, so a handler that is busy sending
    /// cannot deadlock against the receive queue. It is bounded by `send_timeout`.
    pending: Option<(Message, Instant)>,
    awaiting_pong: Option<Instant>,
    closing_until: Option<Instant>,
    shutdown_sent: bool,
    /// When the session reaches `max_lifetime_ms`; `None` once the close for it has been sent (or when unlimited).
    lifetime_deadline: Option<Instant>,
    counter: u32,
}

impl<IO> Pump<IO>
where
    IO: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    /// A frame write that may not stall forever: a peer that is not reading must not pin this task.
    async fn write(&mut self, message: WsMessage, timeout: Duration) -> bool {
        matches!(
            tokio::time::timeout(timeout, self.sink.send(message)).await,
            Ok(Ok(()))
        )
    }

    /// Sends `message` and starts the close timer; `Break` when the write fails.
    async fn start_closing(&mut self, message: WsMessage) -> ControlFlow<()> {
        if !self.write(message, self.settings.close_timeout).await {
            return ControlFlow::Break(());
        }
        self.closing_until = Some(Instant::now() + self.settings.close_timeout);
        ControlFlow::Continue(())
    }

    fn receive_deadline(&self) -> Option<Instant> {
        self.pending
            .as_ref()
            .map(|(_, since)| *since + self.settings.send_timeout)
    }

    async fn on_shutdown(&mut self) -> ControlFlow<()> {
        self.shutdown_sent = true;
        self.start_closing(close_frame(CloseCode::Away, "server shutting down"))
            .await
    }

    async fn on_lifetime_elapsed(&mut self) -> ControlFlow<()> {
        self.lifetime_deadline = None;
        self.start_closing(close_frame(CloseCode::Away, "session lifetime elapsed"))
            .await
    }

    /// The handler is not consuming: stop reading instead of buffering without bound.
    async fn on_receiver_too_slow(&mut self) -> ControlFlow<()> {
        let _ = self
            .write(
                close_frame(CloseCode::Policy, "receiver too slow"),
                self.settings.close_timeout,
            )
            .await;
        ControlFlow::Break(())
    }

    async fn on_incoming(
        &mut self,
        incoming: Option<std::result::Result<WsMessage, WsError>>,
    ) -> ControlFlow<()> {
        match incoming {
            None | Some(Ok(WsMessage::Close(_))) => ControlFlow::Break(()),
            Some(Err(error)) => {
                tracing::debug!(target: "steelwake_realtime", %error, "WebSocket read failed");
                if let Some(code) = close_code_for(&error) {
                    let _ = self
                        .write(
                            close_frame(code, "invalid frame"),
                            self.settings.close_timeout,
                        )
                        .await;
                }
                ControlFlow::Break(())
            }
            Some(Ok(message)) => {
                self.awaiting_pong = None; // any traffic proves the peer is alive
                let forwarded = match message {
                    WsMessage::Text(text) => Some(Message::Text(text.to_string())),
                    WsMessage::Binary(bytes) => Some(Message::Binary(bytes)),
                    // Pings are answered by the protocol layer, pongs only count as liveness.
                    _ => None,
                };
                if let Some(message) = forwarded {
                    match self.in_tx.try_send(message) {
                        Ok(()) => {}
                        Err(mpsc::error::TrySendError::Full(message)) => {
                            self.pending = Some((message, Instant::now()));
                        }
                        Err(mpsc::error::TrySendError::Closed(_)) => return ControlFlow::Break(()), // the handler is gone
                    }
                }
                ControlFlow::Continue(())
            }
        }
    }

    async fn on_outgoing(&mut self, outgoing: Option<Outgoing>) -> ControlFlow<()> {
        match outgoing {
            // The handler finished and dropped its end: close normally.
            None => self.start_closing(close_frame(CloseCode::Normal, "")).await,
            Some(Outgoing::Data(message)) => {
                let frame = match message {
                    Message::Text(text) => WsMessage::text(text),
                    Message::Binary(bytes) => WsMessage::Binary(bytes),
                };
                if self.write(frame, self.settings.send_timeout).await {
                    ControlFlow::Continue(())
                } else {
                    tracing::debug!(target: "steelwake_realtime", "WebSocket write failed or stalled; dropping the peer");
                    ControlFlow::Break(())
                }
            }
            Some(Outgoing::Close(code, reason)) => {
                self.start_closing(close_frame(CloseCode::from(code), &reason))
                    .await
            }
        }
    }

    async fn on_heartbeat(&mut self) -> ControlFlow<()> {
        if let Some(sent) = self.awaiting_pong {
            if sent.elapsed() >= self.settings.pong_timeout {
                tracing::debug!(target: "steelwake_realtime", "WebSocket peer missed its heartbeat; dropping it");
                return ControlFlow::Break(());
            }
        } else {
            self.counter = self.counter.wrapping_add(1);
            let ping = WsMessage::Ping(Bytes::copy_from_slice(&self.counter.to_be_bytes()));
            if !self.write(ping, self.settings.send_timeout).await {
                return ControlFlow::Break(());
            }
            self.awaiting_pong = Some(Instant::now());
        }
        ControlFlow::Continue(())
    }
}

/// What woke the session loop.
enum Event {
    /// The session is over (cancelled, close handshake timed out, or the handler is gone).
    Over,
    /// Already dealt with inside the select.
    Handled,
    Shutdown,
    Lifetime,
    ReceiverTooSlow,
    Incoming(Option<std::result::Result<WsMessage, WsError>>),
    Outgoing(Option<Outgoing>),
    Heartbeat,
}

async fn run_session<IO, F, Fut>(
    io: IO,
    settings: Arc<WsSettings>,
    shutdown: Shutdown,
    peer: Option<SocketAddr>,
    protocol: Option<String>,
    handler: F,
) where
    IO: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    F: FnOnce(WebSocket) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let socket =
        WebSocketStream::from_raw_socket(io, Role::Server, Some(library_config(&settings))).await;
    let (sink, stream) = socket.split();

    let (out_tx, out_rx) = mpsc::channel::<Outgoing>(settings.send_queue);
    let (in_tx, in_rx) = mpsc::channel::<Message>(settings.recv_queue);
    let ended = CancellationToken::new();
    let handle = WebSocket {
        tx: out_tx,
        rx: in_rx,
        ended: ended.clone(),
        send_timeout: settings.send_timeout,
        peer,
        protocol,
    };
    // The handler runs as its own tracked task and is dropped (cancelled) the moment the session ends.
    shutdown.spawn({
        let ended = ended.clone();
        async move {
            tokio::select! {
                () = handler(handle) => {}
                () = ended.cancelled() => {}
            }
        }
    });

    let mut heartbeat = tokio::time::interval(settings.heartbeat);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    heartbeat.reset();
    let lifetime_deadline = settings.max_lifetime.map(|l| Instant::now() + l);
    let mut pump = Pump {
        sink,
        stream,
        in_tx,
        out_rx,
        settings,
        pending: None,
        awaiting_pong: None,
        closing_until: None,
        shutdown_sent: false,
        lifetime_deadline,
        counter: 0,
    };

    loop {
        // The branches only name what happened (the futures borrow the pump's fields until the select ends);
        // the handling follows, with the pump free to borrow as a whole.
        let event = tokio::select! {
            biased;
            () = ended.cancelled() => Event::Over,
            () = shutdown.requested(), if !pump.shutdown_sent => Event::Shutdown,
            () = sleep_until_opt(pump.closing_until) => Event::Over,
            () = sleep_until_opt(pump.lifetime_deadline), if pump.closing_until.is_none() => Event::Lifetime,
            () = sleep_until_opt(pump.receive_deadline()) => Event::ReceiverTooSlow,
            room = pump.in_tx.reserve(), if pump.pending.is_some() => match room {
                Ok(slot) => {
                    if let Some((message, _)) = pump.pending.take() {
                        slot.send(message);
                    }
                    Event::Handled
                }
                Err(_) => Event::Over, // the handler is gone
            },
            incoming = pump.stream.next(), if pump.pending.is_none() => Event::Incoming(incoming),
            outgoing = pump.out_rx.recv(), if pump.closing_until.is_none() => Event::Outgoing(outgoing),
            _ = heartbeat.tick() => Event::Heartbeat,
        };
        let flow = match event {
            Event::Over => ControlFlow::Break(()),
            Event::Handled => ControlFlow::Continue(()),
            Event::Shutdown => pump.on_shutdown().await,
            Event::Lifetime => pump.on_lifetime_elapsed().await,
            Event::ReceiverTooSlow => pump.on_receiver_too_slow().await,
            Event::Incoming(incoming) => pump.on_incoming(incoming).await,
            Event::Outgoing(outgoing) => pump.on_outgoing(outgoing).await,
            Event::Heartbeat => pump.on_heartbeat().await,
        };
        if flow.is_break() {
            break;
        }
    }
    // Wake the handler (it is dropped) and release the slot; the socket closes as the pump drops.
    ended.cancel();
}
