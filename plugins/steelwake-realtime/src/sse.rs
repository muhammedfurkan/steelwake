//! Server-Sent Events: a bounded queue between the producer and the response body.

use std::convert::Infallible;
use std::time::Duration;

use bytes::Bytes;
use futures_util::stream;
use http::header::{CACHE_CONTROL, CONTENT_TYPE, HeaderName, HeaderValue};
use http_body::Frame;
use http_body_util::StreamBody;
use steelwake_core::{Context, HttpBody, PeerAddr, Response, Result, Shutdown};
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::{Permit, Realtime, SseConfig, millis};

#[derive(Debug, Clone)]
pub(crate) struct SseSettings {
    queue: usize,
    heartbeat: Duration,
    max_event_bytes: usize,
    retry: Option<Duration>,
    send_timeout: Duration,
    max_lifetime: Option<Duration>,
}

impl From<&SseConfig> for SseSettings {
    fn from(c: &SseConfig) -> Self {
        Self {
            queue: c.queue,
            heartbeat: millis(c.heartbeat_interval_ms),
            max_event_bytes: c.max_event_bytes,
            retry: c.retry_ms.map(millis),
            send_timeout: millis(c.send_timeout_ms),
            max_lifetime: c.max_lifetime_ms.map(millis),
        }
    }
}

/// Why an event could not be sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SseError {
    /// The client disconnected, the stream ended (shutdown, lifetime) or was dropped as a slow consumer.
    Closed,
    /// The client is not draining the stream: the queue stayed full for `send_timeout_ms`, so the stream was closed.
    SlowConsumer,
    /// The queue is full right now (`try_send` only).
    Full,
    /// The serialised event exceeds `max_event_bytes`.
    TooLarge,
    /// The `id` or `event` field contains a line break or NUL.
    InvalidField,
}

impl std::fmt::Display for SseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Closed => "the event stream is closed",
            Self::SlowConsumer => "the client is not reading the event stream",
            Self::Full => "the event queue is full",
            Self::TooLarge => "the event is larger than the configured limit",
            Self::InvalidField => "an event field contains a line break",
        })
    }
}

impl std::error::Error for SseError {}

/// One server-sent event.
///
/// ```
/// use steelwake_realtime::Event;
/// let event = Event::data("hello\nworld").id("42").event("greeting");
/// # let _ = event;
/// ```
#[derive(Debug, Clone, Default)]
pub struct Event {
    data: Option<String>,
    id: Option<String>,
    event: Option<String>,
    retry: Option<Duration>,
    comment: Option<String>,
}

impl Event {
    /// An event carrying `data` (line breaks become several `data:` lines).
    pub fn data(data: impl Into<String>) -> Self {
        Self {
            data: Some(data.into()),
            ..Self::default()
        }
    }

    /// A comment line (clients ignore it): useful for keep-alives you control yourself.
    pub fn comment(text: impl Into<String>) -> Self {
        Self {
            comment: Some(text.into()),
            ..Self::default()
        }
    }

    /// The event id, echoed by the client in `Last-Event-ID` when it reconnects. Not persisted by this crate.
    #[must_use]
    pub fn id(mut self, id: impl Into<String>) -> Self {
        self.id = Some(id.into());
        self
    }

    /// The event type (`event:` field).
    #[must_use]
    pub fn event(mut self, name: impl Into<String>) -> Self {
        self.event = Some(name.into());
        self
    }

    /// Advises the client's reconnection delay.
    #[must_use]
    pub fn retry(mut self, delay: Duration) -> Self {
        self.retry = Some(delay);
        self
    }

    fn encode(&self, limit: usize) -> std::result::Result<Bytes, SseError> {
        let bad = |s: &str| s.bytes().any(|b| matches!(b, b'\n' | b'\r' | 0));
        if self.id.as_deref().is_some_and(bad) || self.event.as_deref().is_some_and(bad) {
            return Err(SseError::InvalidField);
        }
        let mut out = String::new();
        if let Some(comment) = &self.comment {
            for line in comment.split(['\n', '\r']) {
                out.push_str(": ");
                out.push_str(line);
                out.push('\n');
            }
        }
        if let Some(event) = &self.event {
            out.push_str("event: ");
            out.push_str(event);
            out.push('\n');
        }
        if let Some(id) = &self.id {
            out.push_str("id: ");
            out.push_str(id);
            out.push('\n');
        }
        if let Some(retry) = self.retry {
            out.push_str(&format!("retry: {}\n", retry.as_millis()));
        }
        if let Some(data) = &self.data {
            // \r\n, \r and \n are all line terminators in the SSE grammar.
            let normalised = data.replace("\r\n", "\n").replace('\r', "\n");
            for line in normalised.split('\n') {
                out.push_str("data: ");
                out.push_str(line);
                out.push('\n');
            }
        }
        out.push('\n');
        if out.len() > limit {
            return Err(SseError::TooLarge);
        }
        Ok(Bytes::from(out))
    }
}

/// The producing end of one SSE stream. Dropping it ends the stream cleanly.
#[derive(Debug)]
pub struct SseSender {
    tx: mpsc::Sender<Event>,
    closed: CancellationToken,
    settings: SseSettings,
}

impl SseSender {
    /// Queues `event`, waiting up to `send_timeout_ms` for space. A client that leaves the queue full for that long
    /// is a slow consumer: the stream is closed and [`SseError::SlowConsumer`] returned.
    ///
    /// # Errors
    /// See [`SseError`].
    pub async fn send(&self, event: Event) -> std::result::Result<(), SseError> {
        event.encode(self.settings.max_event_bytes)?; // reject early, before queueing
        match self
            .tx
            .send_timeout(event, self.settings.send_timeout)
            .await
        {
            Ok(()) => Ok(()),
            Err(mpsc::error::SendTimeoutError::Closed(_)) => Err(SseError::Closed),
            Err(mpsc::error::SendTimeoutError::Timeout(_)) => {
                self.closed.cancel();
                Err(SseError::SlowConsumer)
            }
        }
    }

    /// Queues `event` without waiting.
    ///
    /// # Errors
    /// [`SseError::Full`] if the queue is full (the stream stays open), or the errors of [`SseSender::send`].
    pub fn try_send(&self, event: Event) -> std::result::Result<(), SseError> {
        event.encode(self.settings.max_event_bytes)?;
        self.tx.try_send(event).map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => SseError::Full,
            mpsc::error::TrySendError::Closed(_) => SseError::Closed,
        })
    }

    /// Resolves when the stream is over: the client disconnected, shutdown ended it, its lifetime elapsed or it was
    /// dropped as a slow consumer. Use it to stop producing for a gone client.
    pub async fn closed(&self) {
        self.closed.cancelled().await;
    }

    /// Whether the stream is over.
    pub fn is_closed(&self) -> bool {
        self.closed.is_cancelled() || self.tx.is_closed()
    }
}

/// The client's `Last-Event-ID` (set by `EventSource` when it reconnects), if present and sane (at most 128 bytes, no
/// control characters). Whether anything can be replayed is up to the application.
pub fn last_event_id(ctx: &Context) -> Option<String> {
    ctx.headers()
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .filter(|v| v.len() <= 128 && !v.chars().any(char::is_control))
        .map(str::to_owned)
}

struct State {
    rx: mpsc::Receiver<Event>,
    settings: SseSettings,
    shutdown: Option<Shutdown>,
    closed: CancellationToken,
    heartbeat: tokio::time::Interval,
    deadline: Option<Instant>,
    opening: Vec<Bytes>,
    _permit: Permit,
    // Cancels `closed` when the body is dropped: the client went away (or the stream ended).
    _guard: tokio_util::sync::DropGuard,
}

async fn next_frame(
    mut state: State,
) -> Option<(std::result::Result<Frame<Bytes>, Infallible>, State)> {
    if let Some(first) = state.opening.pop() {
        return Some((Ok(Frame::data(first)), state));
    }
    let lifetime = async {
        match state.deadline {
            Some(deadline) => tokio::time::sleep_until(deadline).await,
            None => std::future::pending().await,
        }
    };
    let shutdown = async {
        match &state.shutdown {
            Some(s) => s.requested().await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        biased;
        () = state.closed.cancelled() => None,
        () = shutdown => None,
        () = lifetime => None,
        event = state.rx.recv() => {
            let event = event?;
            // Events were validated when queued; a failure here can only be a bug, so end the stream rather than panic.
            let bytes = event.encode(state.settings.max_event_bytes).ok()?;
            Some((Ok(Frame::data(bytes)), state))
        }
        _ = state.heartbeat.tick() => {
            Some((Ok(Frame::data(Bytes::from_static(b": keep-alive\n\n"))), state))
        }
    }
}

impl Realtime {
    /// Starts an SSE stream: returns the producer handle and the streaming response (`text/event-stream`).
    ///
    /// The response is written as the producer sends; nothing is buffered beyond the bounded queue. It also
    /// counts against the connection caps until the client disconnects or the stream ends.
    ///
    /// **Authenticate before calling this**: put a `steelwake-auth` hook on the route. The caps are global and per
    /// peer IP, not per user, and an anonymous stream is a held connection.
    ///
    /// # Errors
    /// `503` with `Retry-After` when the global connection cap is reached, `429` with `Retry-After` when the peer IP
    /// already holds `max_per_peer` connections.
    pub fn sse(&self, ctx: &Context) -> Result<(SseSender, Response)> {
        let peer = ctx.extensions().get::<PeerAddr>().map(|p| p.0.ip());
        let permit = self.acquire(peer)?;
        let settings = self.sse.clone();
        let (tx, rx) = mpsc::channel(settings.queue);
        let closed = CancellationToken::new();
        let mut heartbeat = tokio::time::interval(settings.heartbeat);
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // `interval` fires immediately once: consume that so the first keep-alive is a full period away.
        heartbeat.reset();
        // Emission order: the advised retry delay, then a comment that flushes the response headers.
        let mut opening = Vec::new();
        if let Some(retry) = settings.retry {
            opening.push(Bytes::from(format!("retry: {}\n\n", retry.as_millis())));
        }
        opening.push(Bytes::from_static(b": stream open\n\n"));
        opening.reverse(); // `pop()` takes from the end
        let state = State {
            rx,
            deadline: settings.max_lifetime.map(|l| Instant::now() + l),
            settings: settings.clone(),
            shutdown: ctx.extensions().get::<Shutdown>().cloned(),
            closed: closed.clone(),
            heartbeat,
            opening,
            _permit: permit,
            _guard: closed.clone().drop_guard(),
        };
        let body = StreamBody::new(stream::unfold(state, next_frame));
        let http = http::Response::builder()
            .status(http::StatusCode::OK)
            .header(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"))
            .header(CACHE_CONTROL, HeaderValue::from_static("no-store"))
            .header(
                HeaderName::from_static("x-accel-buffering"),
                HeaderValue::from_static("no"),
            )
            .body(HttpBody::new(body))
            .map_err(steelwake_core::AppError::internal)?;
        Ok((
            SseSender {
                tx,
                closed,
                settings,
            },
            Response::from_http(http),
        ))
    }
}
