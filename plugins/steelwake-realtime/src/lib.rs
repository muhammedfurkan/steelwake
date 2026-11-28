//! Bounded WebSocket and Server-Sent Events for Steelwake.
//!
//! * [`Realtime`] (installed with [`install`]) owns the limits: one **connection cap** shared by WebSocket sessions
//!   and SSE streams (a request over the cap is `503` with `Retry-After`), a **per-peer cap**
//!   (`max_per_peer`, default 16, keyed by the TCP peer IP: over it is `429`) and the per-protocol settings.
//! * [`Realtime::upgrade`] validates an RFC 6455 upgrade (method, headers, key, version → `426`), applies the **origin
//!   policy** and negotiates a sub-protocol; [`WebSocketUpgrade::on_upgrade`] returns the `101` and runs your handler on
//!   the server's tracked task set. Authentication belongs in a `steelwake-auth` hook on the route: it runs before the
//!   handler, so an unauthenticated upgrade is `401`/`403` and never reaches the `101`. **Every route that calls
//!   [`Realtime::upgrade`] or [`Realtime::sse`] needs such a hook**: the connection caps are shared and the per-peer cap
//!   is by IP address, so an anonymous route lets one client (or many) hold slots that real users need.
//!   Behind a reverse proxy the TCP peer is the proxy, so every client shares one `max_per_peer` budget: raise it or
//!   set it to `0` there and enforce per-user limits in the application.
//! * A [`WebSocket`] session is **bounded** everywhere: messages and frames are size-limited (`1009`/`1007`), the
//!   send and receive queues are bounded, a peer that does not drain its socket is dropped after `send_timeout_ms`
//!   ([`SendError::SlowConsumer`]), a peer that stops answering pings is dropped after `pong_timeout_ms`, and your handler
//!   future is **cancelled** (dropped) when the connection ends for any reason: peer close, error, heartbeat, shutdown.
//! * [`Realtime::sse`] returns an [`SseSender`] and the streaming response; the queue is bounded, heartbeats are
//!   comment lines, a client that does not read is dropped like above, and `closed()` tells the producer the client is gone.
//! * Both integrate with graceful shutdown ([`steelwake_core::Shutdown`]): WebSocket peers get a `1001 Going Away` close frame,
//!   SSE streams end cleanly, and the server waits for them (up to `shutdown_deadline`).
//!
//! **Memory per session** (default settings): the library read buffer is a fixed 8 KiB (its own default is 128 KiB), the
//! two queues are empty until used, and a message being received can grow to `max_message_bytes` (1 MiB). A typical idle
//! session therefore costs roughly 10-20 KiB of user-space memory (an estimate from the buffer sizes, not a measurement;
//! kernel socket buffers come on top); the bounded worst case is about
//! `(recv_queue + 1) x max_message_bytes` inbound plus `send_queue` messages outbound, so size `max_connections`,
//! `max_message_bytes` and the queue lengths together (1000 sessions at the worst case would be about 33 GiB, which is
//! why a per-peer cap, authentication before the upgrade and a smaller `max_message_bytes` matter).
//!
//! Not provided: WebSocket over HTTP/2 (RFC 8441), per-message compression, resumable streams or any delivery
//! guarantee (SSE event ids are for the client to echo back in `Last-Event-ID`; replay is up to the application),
//! clustering/fan-out across processes.

mod sse;
mod ws;

pub use sse::{Event, SseError, SseSender, last_event_id};
pub use ws::{Message, SendError, WebSocket, WebSocketUpgrade};

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde::Deserialize;
use steelwake_core::{App, AppError, FieldIssue, Result, codes};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

fn default_max_connections() -> usize {
    1_000
}

/// WebSocket settings.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebSocketConfig {
    /// Exact origins (`https://app.example.com`) allowed to open a socket. A request **with** an `Origin` header
    /// from any other origin is `403` (this is what stops cross-site WebSocket hijacking).
    #[serde(default)]
    pub allowed_origins: Vec<String>,
    /// Accept upgrades without an `Origin` header (non-browser clients). Default `true`.
    #[serde(default = "yes")]
    pub allow_missing_origin: bool,
    /// Sub-protocols the server speaks, in preference order; the first one the client offers is chosen.
    #[serde(default)]
    pub protocols: Vec<String>,
    /// Largest accepted message in bytes (1 – 64 MiB). Default 1 MiB. Larger: close `1009`.
    #[serde(default = "default_max_message")]
    pub max_message_bytes: usize,
    /// Largest accepted frame in bytes (1 – `max_message_bytes`). Default 64 KiB.
    #[serde(default = "default_max_frame")]
    pub max_frame_bytes: usize,
    /// Messages queued towards the peer (1 – 4096). Default 32. The queue is bounded by **count, not bytes**: it can
    /// hold `send_queue` messages of whatever size the handler sends, so cap what a handler may send.
    #[serde(default = "default_queue")]
    pub send_queue: usize,
    /// Messages queued towards the handler (1 – 4096). Default 32. Bounded by count: the worst case is `recv_queue` messages
    /// of `max_message_bytes` each (plus one being assembled), per session.
    #[serde(default = "default_queue")]
    pub recv_queue: usize,
    /// How long a send may wait for queue space or socket progress before the peer is a slow consumer and is dropped.
    #[serde(default = "default_send_timeout")]
    pub send_timeout_ms: u64,
    /// Ping interval (100 ms – 1 h). Default 20 s.
    #[serde(default = "default_heartbeat")]
    pub heartbeat_interval_ms: u64,
    /// How long a peer may stay silent after a ping before it is dropped (100 ms – 1 h). Default 10 s.
    #[serde(default = "default_pong_timeout")]
    pub pong_timeout_ms: u64,
    /// How long a close handshake may take. Default 2 s.
    #[serde(default = "default_close_timeout")]
    pub close_timeout_ms: u64,
    /// Longest a session may live (1 s – 24 h), after which the server closes it with `1001` and the client reconnects
    /// (and is authenticated again). Default 1 hour; `None` = unlimited.
    #[serde(default = "default_ws_lifetime")]
    pub max_lifetime_ms: Option<u64>,
}

fn yes() -> bool {
    true
}
fn default_max_message() -> usize {
    1024 * 1024
}
fn default_max_frame() -> usize {
    64 * 1024
}
fn default_queue() -> usize {
    32
}
fn default_send_timeout() -> u64 {
    5_000
}
fn default_heartbeat() -> u64 {
    20_000
}
fn default_pong_timeout() -> u64 {
    10_000
}
fn default_close_timeout() -> u64 {
    2_000
}
fn default_ws_lifetime() -> Option<u64> {
    Some(3_600_000)
}
fn default_max_per_peer() -> usize {
    16
}

impl Default for WebSocketConfig {
    fn default() -> Self {
        Self {
            allowed_origins: Vec::new(),
            allow_missing_origin: true,
            protocols: Vec::new(),
            max_message_bytes: default_max_message(),
            max_frame_bytes: default_max_frame(),
            send_queue: default_queue(),
            recv_queue: default_queue(),
            send_timeout_ms: default_send_timeout(),
            heartbeat_interval_ms: default_heartbeat(),
            pong_timeout_ms: default_pong_timeout(),
            close_timeout_ms: default_close_timeout(),
            max_lifetime_ms: default_ws_lifetime(),
        }
    }
}

/// Server-Sent Events settings.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SseConfig {
    /// Events queued towards the client (1 – 4096). Default 64.
    #[serde(default = "default_sse_queue")]
    pub queue: usize,
    /// How often a `: keep-alive` comment is written (100 ms – 1 h). Default 15 s.
    #[serde(default = "default_sse_heartbeat")]
    pub heartbeat_interval_ms: u64,
    /// Largest serialised event in bytes (1 – 16 MiB). Default 64 KiB.
    #[serde(default = "default_sse_event")]
    pub max_event_bytes: usize,
    /// Reconnection delay advised to clients with a `retry:` field (10 ms – 1 h); `None` sends none.
    #[serde(default = "default_sse_retry")]
    pub retry_ms: Option<u64>,
    /// How long a send may wait for queue space or socket progress before the client is a slow consumer and is dropped.
    #[serde(default = "default_send_timeout")]
    pub send_timeout_ms: u64,
    /// Longest a stream may live (1 s – 24 h), after which it ends and the client reconnects. `None` = unlimited.
    #[serde(default)]
    pub max_lifetime_ms: Option<u64>,
}

fn default_sse_queue() -> usize {
    64
}
fn default_sse_heartbeat() -> u64 {
    15_000
}
fn default_sse_event() -> usize {
    64 * 1024
}
fn default_sse_retry() -> Option<u64> {
    Some(3_000)
}

impl Default for SseConfig {
    fn default() -> Self {
        Self {
            queue: default_sse_queue(),
            heartbeat_interval_ms: default_sse_heartbeat(),
            max_event_bytes: default_sse_event(),
            retry_ms: default_sse_retry(),
            send_timeout_ms: default_send_timeout(),
            max_lifetime_ms: None,
        }
    }
}

/// Everything [`Realtime`] needs.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RealtimeConfig {
    /// Live WebSocket sessions plus SSE streams allowed at once (1 – 100 000). Default 1000.
    #[serde(default = "default_connections_field")]
    pub max_connections: usize,
    /// Live WebSocket sessions plus SSE streams one peer IP may hold at once (0 – 100 000; IPv6 peers are counted per
    /// `/64`). Over it is `429` with `Retry-After`. Default 16; `0` = no per-peer cap. The peer is the TCP peer, so
    /// behind a reverse proxy it is the proxy: raise this or set `0` there.
    #[serde(default = "default_max_per_peer")]
    pub max_per_peer: usize,
    /// WebSocket settings.
    #[serde(default)]
    pub websocket: WebSocketConfig,
    /// SSE settings.
    #[serde(default)]
    pub sse: SseConfig,
}

fn default_connections_field() -> usize {
    default_max_connections()
}

impl Default for RealtimeConfig {
    fn default() -> Self {
        Self {
            max_connections: default_max_connections(),
            max_per_peer: default_max_per_peer(),
            websocket: WebSocketConfig::default(),
            sse: SseConfig::default(),
        }
    }
}

fn valid_origin(origin: &str) -> bool {
    origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"))
        .is_some_and(|rest| {
            !rest.is_empty()
                && !rest
                    .bytes()
                    .any(|b| matches!(b, b'/' | b'?' | b'#' | b'@' | b' '))
        })
}

fn valid_protocol(token: &str) -> bool {
    !token.is_empty()
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

impl RealtimeConfig {
    /// Checks every field.
    ///
    /// # Errors
    /// `SWK-E004`, one issue per bad field.
    pub fn validate(&self) -> Result<()> {
        let mut issues = Vec::new();
        let mut bad = |path: &str, message: &'static str| {
            issues.push(FieldIssue::new(
                format!("realtime.{path}"),
                "range",
                message,
            ));
        };
        let ws = &self.websocket;
        let sse = &self.sse;
        if !(1..=100_000).contains(&self.max_connections) {
            bad("max_connections", "must be between 1 and 100000");
        }
        if self.max_per_peer > 100_000 {
            bad("max_per_peer", "must be between 0 (unlimited) and 100000");
        }
        if ws
            .max_lifetime_ms
            .is_some_and(|l| !(1_000..=86_400_000).contains(&l))
        {
            bad(
                "websocket.max_lifetime_ms",
                "must be between 1 second and 24 hours",
            );
        }
        if ws.allowed_origins.iter().any(|o| !valid_origin(o)) {
            bad(
                "websocket.allowed_origins",
                "each origin must be scheme://host[:port] (http or https, no path)",
            );
        }
        if ws.protocols.iter().any(|p| !valid_protocol(p)) {
            bad("websocket.protocols", "must be valid sub-protocol tokens");
        }
        if !(1..=64 * 1024 * 1024).contains(&ws.max_message_bytes) {
            bad(
                "websocket.max_message_bytes",
                "must be between 1 byte and 64 MiB",
            );
        }
        if ws.max_frame_bytes == 0 || ws.max_frame_bytes > ws.max_message_bytes {
            bad(
                "websocket.max_frame_bytes",
                "must be between 1 and max_message_bytes",
            );
        }
        for (path, value) in [
            ("websocket.send_queue", ws.send_queue),
            ("websocket.recv_queue", ws.recv_queue),
            ("sse.queue", sse.queue),
        ] {
            if !(1..=4096).contains(&value) {
                bad(path, "must be between 1 and 4096");
            }
        }
        for (path, value) in [
            ("websocket.send_timeout_ms", ws.send_timeout_ms),
            ("websocket.close_timeout_ms", ws.close_timeout_ms),
            ("sse.send_timeout_ms", sse.send_timeout_ms),
        ] {
            if !(1..=3_600_000).contains(&value) {
                bad(path, "must be between 1 ms and 1 hour");
            }
        }
        for (path, value) in [
            ("websocket.heartbeat_interval_ms", ws.heartbeat_interval_ms),
            ("websocket.pong_timeout_ms", ws.pong_timeout_ms),
            ("sse.heartbeat_interval_ms", sse.heartbeat_interval_ms),
        ] {
            if !(100..=3_600_000).contains(&value) {
                bad(path, "must be between 100 ms and 1 hour");
            }
        }
        if !(1..=16 * 1024 * 1024).contains(&sse.max_event_bytes) {
            bad("sse.max_event_bytes", "must be between 1 byte and 16 MiB");
        }
        if sse.retry_ms.is_some_and(|r| !(10..=3_600_000).contains(&r)) {
            bad("sse.retry_ms", "must be between 10 ms and 1 hour");
        }
        if sse
            .max_lifetime_ms
            .is_some_and(|l| !(1_000..=86_400_000).contains(&l))
        {
            bad(
                "sse.max_lifetime_ms",
                "must be between 1 second and 24 hours",
            );
        }
        if issues.is_empty() {
            return Ok(());
        }
        let mut error = AppError::from_code(
            &codes::INVALID_CONFIG,
            "The realtime configuration is invalid.",
        );
        for issue in issues {
            error = error.with_issue(issue);
        }
        Err(error)
    }
}

/// The shared limits and settings for WebSocket sessions and SSE streams.
#[derive(Debug)]
pub struct Realtime {
    pub(crate) ws: ws::WsSettings,
    pub(crate) sse: sse::SseSettings,
    permits: Arc<Semaphore>,
    max_connections: usize,
    peers: Arc<PeerLimiter>,
}

/// Connections per peer. IPv4-mapped IPv6 addresses count as their IPv4 address and IPv6 is counted per `/64`, so one
/// host cannot multiply its budget by rotating addresses inside its own prefix.
#[derive(Debug)]
struct PeerLimiter {
    max: usize,
    counts: Mutex<HashMap<IpAddr, usize>>,
}

impl PeerLimiter {
    fn key(ip: IpAddr) -> IpAddr {
        match ip.to_canonical() {
            IpAddr::V6(v6) => {
                let mut octets = v6.octets();
                octets[8..].fill(0);
                IpAddr::V6(octets.into())
            }
            v4 => v4,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<IpAddr, usize>> {
        self.counts.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn try_take(&self, ip: IpAddr) -> bool {
        let mut counts = self.lock();
        let held = counts.entry(Self::key(ip)).or_insert(0);
        if *held >= self.max {
            return false;
        }
        *held += 1;
        true
    }

    fn release(&self, ip: IpAddr) {
        let mut counts = self.lock();
        let key = Self::key(ip);
        if let Some(held) = counts.get_mut(&key) {
            *held = held.saturating_sub(1);
            if *held == 0 {
                counts.remove(&key);
            }
        }
    }
}

/// One connection slot: the global permit plus the peer's share. Both are returned on drop.
#[derive(Debug)]
pub(crate) struct Permit {
    _global: OwnedSemaphorePermit,
    peer: Option<(Arc<PeerLimiter>, IpAddr)>,
}

impl Drop for Permit {
    fn drop(&mut self) {
        if let Some((limiter, ip)) = self.peer.take() {
            limiter.release(ip);
        }
    }
}

impl Realtime {
    /// Validates `config`.
    ///
    /// # Errors
    /// `SWK-E004` when the configuration fails [`RealtimeConfig::validate`].
    #[allow(
        clippy::needless_pass_by_value,
        reason = "public constructor: callers hand over the config they built, and a reference would break them"
    )]
    pub fn new(config: RealtimeConfig) -> Result<Self> {
        config.validate()?;
        Ok(Self {
            ws: ws::WsSettings::from(&config.websocket),
            sse: sse::SseSettings::from(&config.sse),
            permits: Arc::new(Semaphore::new(config.max_connections)),
            max_connections: config.max_connections,
            peers: Arc::new(PeerLimiter {
                max: if config.max_per_peer == 0 {
                    usize::MAX
                } else {
                    config.max_per_peer
                },
                counts: Mutex::new(HashMap::new()),
            }),
        })
    }

    /// Connections currently counted against the cap.
    pub fn open_connections(&self) -> usize {
        self.max_connections
            .saturating_sub(self.permits.available_permits())
    }

    /// Reserves a connection slot for `peer` (the TCP peer of the request, when known): `503` with `Retry-After` when
    /// the global cap is reached, `429` with `Retry-After` when this peer already holds its share.
    pub(crate) fn acquire(&self, peer: Option<IpAddr>) -> Result<Permit> {
        let global = Arc::clone(&self.permits)
            .try_acquire_owned()
            .map_err(|_| AppError::overloaded())?;
        let peer = match peer {
            Some(ip) if self.peers.max != usize::MAX => {
                if !self.peers.try_take(ip) {
                    tracing::debug!(target: "steelwake_realtime", "connection refused: per-peer cap reached");
                    return Err(AppError::too_many_requests(Some(1)));
                }
                Some((Arc::clone(&self.peers), ip))
            }
            _ => None,
        };
        Ok(Permit {
            _global: global,
            peer,
        })
    }
}

pub(crate) fn millis(ms: u64) -> Duration {
    Duration::from_millis(ms)
}

/// Registers a [`Realtime`] provider built from `config`.
///
/// # Errors
/// `SWK-E004` for an invalid configuration, or if a [`Realtime`] is already registered.
pub fn install(app: &mut App, config: RealtimeConfig) -> Result<&mut App> {
    let realtime = Realtime::new(config)?;
    app.provide(realtime)
}
