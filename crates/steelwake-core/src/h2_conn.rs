//! Connection-level time limits for HTTP/2 (feature `tls`).
//!
//! Hyper's HTTP/2 server has no limit on how long a connection may sit without sending a request, nor on how long it
//! may live: a peer that completes the TLS handshake and then says nothing, or only answers PINGs, would hold one of
//! the `max_connections` slots for as long as it likes. This module adds, around Hyper's connection future and without
//! touching the HTTP/1 path:
//!
//! * a deadline for the client preface and the first request (the connection is closed: nothing is in flight),
//! * an idle timeout (no request in flight, response bodies included) ending in a graceful `GOAWAY`,
//! * a maximum connection age, also ending in a graceful `GOAWAY`.
//!
//! After a graceful `GOAWAY` the requests that are in flight may finish; the connection is closed when they have, or
//! after `grace` (the handler deadline) if they have not.
//!
//! PING and SETTINGS frames, and `WINDOW_UPDATE`s, are not activity: only requests are.

use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use hyper::body::Incoming;
use pin_project_lite::pin_project;
use tokio::time::{Instant, Sleep};

use crate::body::HttpBody;
use crate::fast::{CallFuture, ConnService};
use crate::lazy_timer::deadline_after;

/// How many requests of one connection are in flight, and a counter that moves whenever that changes.
#[derive(Default)]
pub(crate) struct Activity {
    active: AtomicUsize,
    events: AtomicU64,
}

impl Activity {
    fn begin(self: &Arc<Self>) -> ActivityGuard {
        self.active.fetch_add(1, Ordering::AcqRel);
        self.events.fetch_add(1, Ordering::AcqRel);
        ActivityGuard(Arc::clone(self))
    }
}

/// One request in flight; dropped when its response (body included, if it streams) is done or abandoned.
pub(crate) struct ActivityGuard(Arc<Activity>);

impl Drop for ActivityGuard {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::AcqRel);
        self.0.events.fetch_add(1, Ordering::AcqRel);
    }
}

/// [`ConnService`] that counts the requests in flight.
#[derive(Clone)]
pub(crate) struct TrackedService {
    inner: ConnService,
    activity: Arc<Activity>,
}

impl TrackedService {
    pub(crate) fn new(inner: ConnService, activity: Arc<Activity>) -> Self {
        Self { inner, activity }
    }
}

impl hyper::service::Service<http::Request<Incoming>> for TrackedService {
    type Response = http::Response<HttpBody>;
    type Error = Infallible;
    type Future = Tracked;

    fn call(&self, request: http::Request<Incoming>) -> Tracked {
        let guard = self.activity.begin();
        Tracked {
            fut: self.inner.call(request),
            guard: Some(guard),
        }
    }
}

pin_project! {
    /// The future of one request. A response that streams keeps the request counted as in flight until its body is
    /// finished (a long-lived stream is not an idle connection); a buffered one is done once it is handed over.
    pub(crate) struct Tracked {
        #[pin]
        fut: CallFuture,
        guard: Option<ActivityGuard>,
    }
}

impl Future for Tracked {
    type Output = Result<http::Response<HttpBody>, Infallible>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.project();
        let result = std::task::ready!(this.fut.poll(cx));
        let guard = this.guard.take();
        Poll::Ready(result.map(|response| match guard {
            Some(guard) if response.body().buffered_len().is_none() => {
                let (parts, body) = response.into_parts();
                http::Response::from_parts(parts, body.holding(guard))
            }
            _ => response,
        }))
    }
}

/// The limits of [`Lifecycle`].
#[derive(Clone, Copy)]
pub(crate) struct Limits {
    pub(crate) first_stream: Duration,
    pub(crate) idle: Duration,
    pub(crate) max_age: Duration,
    /// How long requests in flight may take to finish after a graceful `GOAWAY` that this module sent.
    pub(crate) grace: Duration,
}

pin_project! {
    /// Hyper's HTTP/2 connection future with the limits of [`Limits`] enforced around it.
    pub(crate) struct Lifecycle<C> {
        #[pin]
        conn: C,
        shutdown: fn(Pin<&mut C>),
        activity: Arc<Activity>,
        limits: Limits,
        started: Instant,
        seen_events: u64,
        idle_since: Instant,
        // A graceful shutdown has been requested (by a limit or by the server).
        closing: bool,
        // When the connection is closed whether or not requests are still in flight (set by a limit).
        hard_stop: Option<Instant>,
        sleep: Option<Pin<Box<Sleep>>>,
    }
}

impl<C> Lifecycle<C> {
    pub(crate) fn new(
        conn: C,
        shutdown: fn(Pin<&mut C>),
        activity: Arc<Activity>,
        limits: Limits,
    ) -> Self {
        let now = Instant::now();
        Self {
            conn,
            shutdown,
            activity,
            limits,
            started: now,
            seen_events: 0,
            idle_since: now,
            closing: false,
            hard_stop: None,
            sleep: None,
        }
    }

    /// The server is shutting down: ask the peer to finish what it has in flight.
    pub(crate) fn graceful_shutdown(self: Pin<&mut Self>) {
        let this = self.project();
        if !*this.closing {
            *this.closing = true;
            (*this.shutdown)(this.conn);
        }
    }
}

impl<C, E> Future for Lifecycle<C>
where
    C: Future<Output = Result<(), E>>,
{
    type Output = Result<(), E>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut this = self.project();
        loop {
            if let Poll::Ready(done) = this.conn.as_mut().poll(cx) {
                return Poll::Ready(done);
            }
            let now = Instant::now();
            let events = this.activity.events.load(Ordering::Acquire);
            if events != *this.seen_events {
                *this.seen_events = events;
                *this.idle_since = now;
            }
            let active = this.activity.active.load(Ordering::Acquire);

            let next = if *this.closing {
                *this.hard_stop
            } else if now >= deadline_after(*this.started, this.limits.max_age) {
                // Too old: ask the peer to go, and cut it off if it does not within the grace period.
                *this.closing = true;
                *this.hard_stop = Some(deadline_after(now, this.limits.grace));
                (*this.shutdown)(this.conn.as_mut());
                continue;
            } else if events == 0 {
                let due = deadline_after(*this.started, this.limits.first_stream);
                if now >= due {
                    // No client preface or no request in time: nothing is in flight, so just close.
                    return Poll::Ready(Ok(()));
                }
                Some(due.min(deadline_after(*this.started, this.limits.max_age)))
            } else if active == 0 {
                let due = deadline_after(*this.idle_since, this.limits.idle);
                if now >= due {
                    *this.closing = true;
                    *this.hard_stop = Some(deadline_after(now, this.limits.grace));
                    (*this.shutdown)(this.conn.as_mut());
                    continue;
                }
                Some(due.min(deadline_after(*this.started, this.limits.max_age)))
            } else {
                Some(deadline_after(*this.started, this.limits.max_age))
            };

            let Some(next) = next else {
                return Poll::Pending;
            };
            if now >= next {
                return Poll::Ready(Ok(()));
            }
            let sleep = this
                .sleep
                .get_or_insert_with(|| Box::pin(tokio::time::sleep_until(next)));
            if sleep.deadline() != next {
                sleep.as_mut().reset(next);
            }
            // Registers this task for the wake-up; the sleep cannot be ready because `next` is in the future.
            let _ = sleep.as_mut().poll(cx);
            return Poll::Pending;
        }
    }
}
