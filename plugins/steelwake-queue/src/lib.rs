//! Durable jobs and a cron scheduler on PostgreSQL.
//!
//! **Delivery is at-least-once, never exactly-once.** A job is claimed under a *lease*; if the worker crashes, hangs, loses its
//! database connection or is cut off, the lease expires and the job is delivered again (the attempt counter goes up).
//! A handler must therefore be idempotent, and [`EnqueueOptions::idempotency_key`] makes *enqueueing* safe to repeat (it does
//! not make *processing* exactly-once). A worker that finishes after its lease was taken over is *fenced*: its result is
//! discarded and logged, the new owner's outcome stands.
//!
//! * [`Queue`]: enqueue (with idempotency key, delay, attempt budget), statistics, dead letters, requeue, purge.
//! * [`Worker`]: bounded concurrency, automatic lease renewal while a handler runs, jittered exponential retry
//!   ([`backoff_delay`]), dead letter after the last attempt or on [`JobError::Fatal`], panic isolation, graceful drain.
//! * [`Scheduler`] and [`Schedule`]: five-field cron in an **explicit IANA time zone** with documented DST behaviour
//!   ([`cron`]); fire times are enqueued under idempotency keys, so several replicas never duplicate a run.
//! * [`install`]: starts workers and the scheduler with the app and drains them at shutdown.
//!
//! A handler run is bounded by [`WorkerConfig::job_timeout`] (default 15 minutes): lease renewal alone would keep a hung
//! handler's job claimed forever.
//!
//! Things to know when operating it:
//!
//! * **Idempotency keys** are unique per queue and compared by key only: a second enqueue with the same key and a
//!   *different* payload is a duplicate and its payload is discarded. A dead job keeps its key ([`Queue::purge_finished`]
//!   only removes finished jobs), so enqueueing that key again is a duplicate of the dead job until it is run again with
//!   [`Queue::requeue_dead`]. The prefix `schedule:` is reserved for the [`Scheduler`] and refused in user keys.
//! * [`Queue::requeue_dead`] takes a bare job ID and is **not queue-scoped**: expose it only to operators who may touch
//!   every queue.
//! * A job whose attempts are used up is dead-lettered by the claim path even if its previous worker is still running:
//!   a handler whose heartbeat stalled for longer than the lease (a long GC pause, a lost database connection) can have
//!   a *live* job dead-lettered under it. Its result is then fenced out and discarded.
//! * The `steelwake_jobs` table is created and queried **unqualified**, so it lives in the first schema of the
//!   connection's `search_path`. Give the queue role a `search_path` you control (not one that includes a schema other
//!   roles can create objects in).
//!
//! Not provided: exactly-once processing, priorities, `LISTEN/NOTIFY` wake-ups (workers poll), rate limiting,
//! cross-queue transactions, a web UI.

pub mod cron;
mod schedule;
mod store;
mod worker;

pub use jiff;
pub use schedule::{MAX_CATCH_UP_AGE, MissedPolicy, Schedule, Scheduler};
pub use store::{DeadLetter, Enqueued, QueueStats, SCHEMA_SQL};
pub use worker::{DrainReport, Job, JobError, Worker, WorkerConfig, WorkerHandle, backoff_delay};

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use serde::Serialize;
use steelwake_core::{App, AppError, Result};
use steelwake_postgres::Postgres;
use tokio_util::sync::CancellationToken;

use crate::store::Store;

const MAX_QUEUE_NAME: usize = 64;
const MAX_KEY_BYTES: usize = 200;
/// Idempotency keys the scheduler derives from `schedule:<name>:<fire time>`; users may not choose them (a user key
/// of that shape would suppress a scheduled run).
pub(crate) const RESERVED_KEY_PREFIX: &str = "schedule:";
const MAX_DELAY: Duration = Duration::from_secs(365 * 24 * 3600);

/// Queue-wide limits.
#[derive(Debug, Clone)]
pub struct QueueConfig {
    /// Largest accepted payload once serialised (1 byte – 16 MiB, default 256 KiB).
    pub max_payload_bytes: usize,
    /// Attempts a job gets unless the enqueue says otherwise (1–100, default 5).
    pub default_max_attempts: u32,
}

impl Default for QueueConfig {
    fn default() -> Self {
        Self {
            max_payload_bytes: 256 * 1024,
            default_max_attempts: 5,
        }
    }
}

/// Per-enqueue options.
#[derive(Debug, Clone, Default)]
pub struct EnqueueOptions {
    /// Enqueueing the same key to the same queue twice inserts once. The key is kept until the finished job is purged
    /// ([`Queue::purge_finished`]); at most 200 bytes without control characters. The prefix `schedule:` is reserved for
    /// the [`Scheduler`] and refused. Only the key is compared: a duplicate with a different payload is dropped.
    pub idempotency_key: Option<String>,
    /// Do not deliver before this much time has passed (at most one year).
    pub delay: Option<Duration>,
    /// Attempts including the first (1–100); default [`QueueConfig::default_max_attempts`].
    pub max_attempts: Option<u32>,
}

impl EnqueueOptions {
    /// With an idempotency key.
    #[must_use]
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.idempotency_key = Some(key.into());
        self
    }
    /// With a delay.
    #[must_use]
    pub fn delay(mut self, delay: Duration) -> Self {
        self.delay = Some(delay);
        self
    }
    /// With an attempt budget.
    #[must_use]
    pub fn max_attempts(mut self, attempts: u32) -> Self {
        self.max_attempts = Some(attempts);
        self
    }
}

/// The queue handle (cheap to clone; shares the PostgreSQL pool).
#[derive(Debug, Clone)]
pub struct Queue {
    pub(crate) store: Store,
    config: QueueConfig,
}

pub(crate) fn valid_queue_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_QUEUE_NAME
        && name.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.')
        })
}

impl Queue {
    /// Wraps a PostgreSQL pool.
    ///
    /// # Errors
    /// `SWK-E004` for out-of-range limits.
    pub fn new(pg: Postgres, config: QueueConfig) -> Result<Self> {
        if !(1..=16 * 1024 * 1024).contains(&config.max_payload_bytes)
            || !(1..=100).contains(&config.default_max_attempts)
        {
            return Err(store::invalid(
                "The queue limits are out of range (payload 1 byte-16 MiB, attempts 1-100).",
            ));
        }
        Ok(Self {
            store: Store { pg },
            config,
        })
    }

    /// Creates the table and indexes if they do not exist ([`SCHEMA_SQL`]). Explicit and idempotent: nothing calls it for you
    /// in production (put [`SCHEMA_SQL`] in your own migration instead if you prefer).
    ///
    /// # Errors
    /// The mapped database error.
    pub async fn ensure_schema(&self) -> Result<()> {
        self.store.ensure_schema().await
    }

    /// Adds a job.
    ///
    /// # Errors
    /// `400` for an invalid queue name, key, delay or attempt budget or an oversized payload; the mapped database error otherwise.
    pub async fn enqueue<T: Serialize>(
        &self,
        queue: &str,
        payload: &T,
        options: EnqueueOptions,
    ) -> Result<Enqueued> {
        if options
            .idempotency_key
            .as_deref()
            .is_some_and(|key| key.starts_with(RESERVED_KEY_PREFIX))
        {
            return Err(AppError::bad_request(
                "Idempotency keys starting with 'schedule:' are reserved for the scheduler.",
            ));
        }
        self.enqueue_unchecked(queue, payload, options).await
    }

    /// [`Queue::enqueue`] without the reserved-prefix check (the scheduler's own keys).
    pub(crate) async fn enqueue_unchecked<T: Serialize>(
        &self,
        queue: &str,
        payload: &T,
        options: EnqueueOptions,
    ) -> Result<Enqueued> {
        if !valid_queue_name(queue) {
            return Err(AppError::bad_request(
                "A queue name is 1-64 characters of a-z, 0-9, '_', '-' and '.'.",
            ));
        }
        if let Some(key) = &options.idempotency_key {
            if key.is_empty() || key.len() > MAX_KEY_BYTES || key.chars().any(char::is_control) {
                return Err(AppError::bad_request(
                    "An idempotency key is 1-200 bytes without control characters.",
                ));
            }
        }
        let attempts = options
            .max_attempts
            .unwrap_or(self.config.default_max_attempts);
        if !(1..=100).contains(&attempts) {
            return Err(AppError::bad_request(
                "max_attempts must be between 1 and 100.",
            ));
        }
        let delay = options.delay.unwrap_or_default();
        if delay > MAX_DELAY {
            return Err(AppError::bad_request("A delay may be at most one year."));
        }
        let value = serde_json::to_value(payload)
            .map_err(|_| AppError::bad_request("The payload is not serialisable as JSON."))?;
        let size = serde_json::to_vec(&value).map_or(usize::MAX, |bytes| bytes.len());
        if size > self.config.max_payload_bytes {
            return Err(AppError::payload_too_large(self.config.max_payload_bytes));
        }
        self.store
            .insert(
                queue,
                &value,
                options.idempotency_key.as_deref(),
                delay,
                attempts,
            )
            .await
    }

    /// Counts per state.
    ///
    /// # Errors
    /// The mapped database error.
    pub async fn stats(&self, queue: &str) -> Result<QueueStats> {
        self.store.stats(queue).await
    }

    /// Dead-lettered jobs (oldest first, at most `limit` ≤ 1000).
    ///
    /// # Errors
    /// The mapped database error.
    pub async fn dead_letters(&self, queue: &str, limit: u32) -> Result<Vec<DeadLetter>> {
        self.store
            .dead_letters(queue, i64::from(limit.clamp(1, 1000)))
            .await
    }

    /// Puts a dead letter back in the queue with a fresh attempt budget. `false` if it is not a dead letter.
    ///
    /// `id` is a bare job ID: this is **not scoped to a queue**, so whoever can call it can requeue a dead job of any
    /// queue. Check that the job belongs to the queue the caller may manage (see [`Queue::dead_letters`]) first.
    ///
    /// # Errors
    /// The mapped database error.
    pub async fn requeue_dead(&self, id: i64) -> Result<bool> {
        self.store.requeue_dead(id).await
    }

    /// Deletes successfully finished jobs older than `older_than` (and with them their idempotency keys).
    ///
    /// # Errors
    /// The mapped database error.
    pub async fn purge_finished(&self, queue: &str, older_than: Duration) -> Result<u64> {
        self.store.purge_finished(queue, older_than).await
    }
}

/// What [`install`] runs.
pub struct QueueRuntime {
    workers: Vec<WorkerHandle>,
    scheduler_stop: CancellationToken,
    scheduler: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl std::fmt::Debug for QueueRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QueueRuntime")
            .field("workers", &self.workers.len())
            .finish_non_exhaustive()
    }
}

/// A worker declaration for [`install`].
pub struct WorkerSpec {
    config: WorkerConfig,
    handler:
        Arc<dyn Fn(Job) -> BoxFuture<'static, std::result::Result<(), JobError>> + Send + Sync>,
}

impl WorkerSpec {
    /// A worker for `config.queue` running `handler`.
    pub fn new<F, Fut>(config: WorkerConfig, handler: F) -> Self
    where
        F: Fn(Job) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = std::result::Result<(), JobError>> + Send + 'static,
    {
        Self {
            config,
            handler: Arc::new(move |job| Box::pin(handler(job))),
        }
    }
}

/// Registers a [`Queue`] provider (over the app's [`Postgres`]) and, when given, starts `workers` and `schedules` at
/// build and drains them at shutdown (in-flight jobs get `drain_deadline`, then are released for redelivery). The schema is **not**
/// created here: call [`Queue::ensure_schema`] or apply [`SCHEMA_SQL`] first.
///
/// # Errors
/// A [`Queue`] is already registered, or the worker/schedule settings are invalid.
pub fn install(
    app: &mut App,
    config: QueueConfig,
    workers: Vec<WorkerSpec>,
    schedules: Vec<Schedule>,
) -> Result<()> {
    for spec in &workers {
        spec.config.validate()?;
    }
    let compiled = schedules
        .iter()
        .map(Schedule::validate)
        .collect::<Result<Vec<_>>>()?;
    drop(compiled);
    app.provide_with(move |pg: Arc<Postgres>| {
        let config = config.clone();
        async move { Queue::new((*pg).clone(), config) }
    })?;
    let workers = std::sync::Mutex::new(Some((workers, schedules)));
    app.provide_with(move |queue: Arc<Queue>| {
        let taken = workers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        async move {
            let (specs, schedules) = taken.unwrap_or_default();
            let started: Vec<WorkerHandle> = specs
                .into_iter()
                .map(|spec| {
                    Worker::start((*queue).clone(), spec.config, move |job| {
                        (spec.handler)(job)
                    })
                })
                .collect();
            let scheduler_stop = CancellationToken::new();
            let scheduler = if schedules.is_empty() {
                None
            } else {
                Some(Scheduler::new((*queue).clone(), schedules)?.spawn(scheduler_stop.clone()))
            };
            Ok(QueueRuntime {
                workers: started,
                scheduler_stop,
                scheduler: std::sync::Mutex::new(scheduler),
            })
        }
    })?;
    app.on_shutdown::<QueueRuntime, _, _>(|runtime: Arc<QueueRuntime>| async move {
        runtime.scheduler_stop.cancel();
        let scheduler = runtime
            .scheduler
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(scheduler) = scheduler {
            let _ = scheduler.await;
        }
        for worker in &runtime.workers {
            let report = worker.drain().await;
            tracing::info!(
                finished = report.finished,
                released = report.released,
                "queue worker drained"
            );
        }
    });
    Ok(())
}
