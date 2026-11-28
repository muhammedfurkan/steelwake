//! Workers: bounded concurrency, lease renewal, retries with jitter, dead letters, panic isolation and drain.

use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use serde::de::DeserializeOwned;
use serde_json::Value;
use steelwake_core::{FieldIssue, Result};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::store::{Claimed, Store, invalid};
use crate::{Queue, valid_queue_name};

/// How a handler failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobError {
    /// Try again later, after the worker's jittered exponential backoff (dead-lettered when attempts run out).
    Retry(String),
    /// Try again after exactly this long (still dead-lettered when attempts run out).
    RetryAfter(Duration, String),
    /// Never retry: dead-letter now (bad input, a permanent business error).
    Fatal(String),
}

impl JobError {
    /// [`JobError::Retry`] from anything displayable.
    pub fn retry(error: impl std::fmt::Display) -> Self {
        Self::Retry(error.to_string())
    }
    /// [`JobError::Fatal`] from anything displayable.
    pub fn fatal(error: impl std::fmt::Display) -> Self {
        Self::Fatal(error.to_string())
    }
}

/// A delivered job.
#[derive(Debug, Clone)]
pub struct Job {
    /// Job ID.
    pub id: i64,
    /// The queue it came from.
    pub queue: String,
    /// Which delivery this is (1 for the first). A value above 1 means an earlier attempt failed, timed out or crashed.
    pub attempt: u32,
    /// The attempt budget.
    pub max_attempts: u32,
    /// The idempotency key it was enqueued with, if any.
    pub idempotency_key: Option<String>,
    /// The payload as enqueued.
    pub payload: Value,
}

impl Job {
    /// Deserialises the payload; a payload that does not match is a [`JobError::Fatal`] (retrying cannot fix it).
    ///
    /// # Errors
    /// [`JobError::Fatal`].
    pub fn json<T: DeserializeOwned>(&self) -> std::result::Result<T, JobError> {
        serde_json::from_value(self.payload.clone()).map_err(|_| {
            JobError::Fatal("the payload does not match the expected shape".to_owned())
        })
    }
}

/// Worker settings.
#[derive(Debug, Clone)]
pub struct WorkerConfig {
    /// The queue to consume.
    pub queue: String,
    /// Jobs processed at once (1–256, default 4).
    pub concurrency: usize,
    /// How long a claim lasts without renewal (50 ms – 1 day, default 30 s). While a handler runs the worker renews it every third of this.
    pub lease: Duration,
    /// Wait between polls when the queue is empty (10 ms – 1 min, default 500 ms).
    pub poll_interval: Duration,
    /// First retry delay ceiling; it doubles per attempt (default 1 s).
    pub base_backoff: Duration,
    /// Retry delay ceiling (default 5 min).
    pub max_backoff: Duration,
    /// How long [`WorkerHandle::drain`] waits for running handlers before releasing their jobs (default 30 s).
    pub drain_deadline: Duration,
    /// Renew the lease while a handler runs (default true). Turning it off means a handler must finish within `lease`.
    pub heartbeat: bool,
    /// Longest one handler run may take (10 ms – 1 day, default 15 minutes); `None` = unlimited. Lease renewal keeps a
    /// *hung* handler's job claimed forever, so without this bound a stuck future pins a concurrency slot (and its
    /// job) until the process restarts. When it elapses the handler future is **dropped** and the job fails with
    /// `the handler exceeded job_timeout` (retried with backoff, dead-lettered when attempts run out). Set it above
    /// the slowest legitimate run.
    pub job_timeout: Option<Duration>,
}

impl WorkerConfig {
    /// Defaults for `queue`.
    pub fn new(queue: impl Into<String>) -> Self {
        Self {
            queue: queue.into(),
            concurrency: 4,
            lease: Duration::from_secs(30),
            poll_interval: Duration::from_millis(500),
            base_backoff: Duration::from_secs(1),
            max_backoff: Duration::from_secs(300),
            drain_deadline: Duration::from_secs(30),
            heartbeat: true,
            job_timeout: Some(Duration::from_secs(15 * 60)),
        }
    }

    /// Checks every field.
    ///
    /// # Errors
    /// `SWK-E004`.
    pub fn validate(&self) -> Result<()> {
        let mut issues = Vec::new();
        let mut bad = |path: &str, message: &'static str| {
            issues.push(FieldIssue::new(format!("worker.{path}"), "range", message));
        };
        if !valid_queue_name(&self.queue) {
            bad(
                "queue",
                "must be 1-64 characters of a-z, 0-9, '_', '-' and '.'",
            );
        }
        if !(1..=256).contains(&self.concurrency) {
            bad("concurrency", "must be between 1 and 256");
        }
        let within = |d: Duration, lo: Duration, hi: Duration| d >= lo && d <= hi;
        if !within(
            self.lease,
            Duration::from_millis(50),
            Duration::from_secs(86_400),
        ) {
            bad("lease", "must be between 50 ms and 1 day");
        }
        if !within(
            self.poll_interval,
            Duration::from_millis(10),
            Duration::from_secs(60),
        ) {
            bad("poll_interval", "must be between 10 ms and 1 minute");
        }
        if self.base_backoff.is_zero()
            || self.base_backoff > self.max_backoff
            || self.max_backoff > Duration::from_secs(86_400)
        {
            bad(
                "backoff",
                "base_backoff must be positive and not exceed max_backoff (at most one day)",
            );
        }
        if self.drain_deadline > Duration::from_secs(3600) {
            bad("drain_deadline", "must be at most one hour");
        }
        if self
            .job_timeout
            .is_some_and(|t| !within(t, Duration::from_millis(10), Duration::from_secs(86_400)))
        {
            bad("job_timeout", "must be between 10 ms and 1 day (or None)");
        }
        if issues.is_empty() {
            return Ok(());
        }
        let mut error = invalid("The worker configuration is invalid.");
        for issue in issues {
            error = error.with_issue(issue);
        }
        Err(error)
    }
}

/// Retry delay for the failed `attempt` (1-based): a uniformly random value in `0..=min(max, base × 2^(attempt-1))`
/// ("full jitter"), where `unit` in `[0, 1]` is the random draw. Full jitter spreads retries of many jobs that failed
/// together instead of re-synchronising them.
pub fn backoff_delay(attempt: u32, base: Duration, max: Duration, unit: f64) -> Duration {
    let exponent = attempt.saturating_sub(1).min(30);
    let ceiling = base.saturating_mul(1u32 << exponent).min(max);
    let unit = if unit.is_nan() {
        0.0
    } else {
        unit.clamp(0.0, 1.0)
    };
    ceiling.mul_f64(unit)
}

fn random_unit() -> f64 {
    let mut bytes = [0u8; 8];
    if getrandom::fill(&mut bytes).is_err() {
        return 0.5;
    }
    (u64::from_le_bytes(bytes) >> 11) as f64 / (1u64 << 53) as f64
}

/// What a drain did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DrainReport {
    /// Jobs whose handlers finished (successfully or not) before the deadline.
    pub finished: usize,
    /// Jobs cut off at the deadline and released for immediate redelivery.
    pub released: usize,
}

/// A running worker.
pub struct WorkerHandle {
    stop: CancellationToken,
    finished: Arc<AtomicUsize>,
    released: Arc<AtomicUsize>,
    main: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    drain_deadline: Duration,
}

impl std::fmt::Debug for WorkerHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerHandle").finish_non_exhaustive()
    }
}

impl WorkerHandle {
    /// Stops claiming, waits up to `drain_deadline` for running handlers, then cancels the rest and releases their jobs.
    /// Safe to call twice; the second call returns the same report.
    pub async fn drain(&self) -> DrainReport {
        self.stop.cancel();
        let main = self
            .main
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(main) = main {
            // The loop itself enforces the deadline; this outer bound only protects against a stuck database call.
            let _ = tokio::time::timeout(self.drain_deadline + Duration::from_secs(30), main).await;
        }
        DrainReport {
            finished: self.finished.load(Ordering::SeqCst),
            released: self.released.load(Ordering::SeqCst),
        }
    }

    /// Stops immediately as a crash would: no ack, no release, no waiting. For tests of crash recovery.
    pub fn abort_without_cleanup(&self) {
        // Do not cancel `force`: that would make the running jobs release themselves, which a crash does not do.
        self.stop.cancel();
        let main = self
            .main
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(main) = main {
            main.abort();
        }
    }
}

/// Starts workers.
pub struct Worker;

type Handler =
    Arc<dyn Fn(Job) -> BoxFuture<'static, std::result::Result<(), JobError>> + Send + Sync>;

impl Worker {
    /// Spawns the poll loop on the current Tokio runtime.
    pub fn start<F, Fut>(queue: Queue, config: WorkerConfig, handler: F) -> WorkerHandle
    where
        F: Fn(Job) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = std::result::Result<(), JobError>> + Send + 'static,
    {
        let handler: Handler = Arc::new(move |job| Box::pin(handler(job)));
        let (stop, force) = (CancellationToken::new(), CancellationToken::new());
        let (finished, released) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let drain_deadline = config.drain_deadline;
        let main = tokio::spawn(run(
            queue,
            config,
            handler,
            stop.clone(),
            force,
            Arc::clone(&finished),
            Arc::clone(&released),
        ));
        WorkerHandle {
            stop,
            finished,
            released,
            main: std::sync::Mutex::new(Some(main)),
            drain_deadline,
        }
    }
}

/// Everything a spawned job task needs; cloning is a handful of reference-count bumps.
#[derive(Clone)]
struct Shared {
    queue: Queue,
    config: Arc<WorkerConfig>,
    handler: Handler,
    force: CancellationToken,
    finished: Arc<AtomicUsize>,
    released: Arc<AtomicUsize>,
}

async fn run(
    queue: Queue,
    config: WorkerConfig,
    handler: Handler,
    stop: CancellationToken,
    force: CancellationToken,
    finished: Arc<AtomicUsize>,
    released: Arc<AtomicUsize>,
) {
    let shared = Shared {
        queue,
        config: Arc::new(config),
        handler,
        force,
        finished,
        released,
    };
    let permits = Arc::new(Semaphore::new(shared.config.concurrency));
    let mut tasks: JoinSet<()> = JoinSet::new();
    loop {
        while tasks.try_join_next().is_some() {}
        let Some(held) = acquire_permits(&permits, shared.config.concurrency, &stop).await else {
            break;
        };
        let limit = i64::try_from(held.len()).unwrap_or(1);
        let claimed = claim_jobs(&shared, limit).await;
        if claimed.is_empty() {
            drop(held);
            tokio::select! {
                () = stop.cancelled() => break,
                () = tokio::time::sleep(shared.config.poll_interval) => {}
            }
            continue;
        }
        // Claimed fewer jobs than permits held: the surplus permits are dropped with `held`'s remaining entries.
        for (job, permit) in claimed.into_iter().zip(held) {
            spawn_job(&mut tasks, &shared, job, permit);
        }
    }
    // Drain: no new claims; running handlers get `drain_deadline`, then are cancelled and their jobs released.
    let drained = tokio::time::timeout(shared.config.drain_deadline, async {
        while tasks.join_next().await.is_some() {}
    })
    .await;
    if drained.is_err() {
        shared.force.cancel();
        while tasks.join_next().await.is_some() {}
    }
}

/// Waits for one free permit (`None` once stopped or the semaphore is closed), then takes as many more as are free
/// without waiting, up to `concurrency`.
async fn acquire_permits(
    permits: &Arc<Semaphore>,
    concurrency: usize,
    stop: &CancellationToken,
) -> Option<Vec<OwnedSemaphorePermit>> {
    let first = tokio::select! {
        biased;
        () = stop.cancelled() => return None,
        permit = Arc::clone(permits).acquire_owned() => match permit { Ok(p) => p, Err(_) => return None },
    };
    let mut held = vec![first];
    while held.len() < concurrency {
        match Arc::clone(permits).try_acquire_owned() {
            Ok(p) => held.push(p),
            Err(_) => break,
        }
    }
    Some(held)
}

/// Claims up to `limit` jobs; a store failure is logged and treated as "nothing to do" so the worker backs off.
async fn claim_jobs(shared: &Shared, limit: i64) -> Vec<Claimed> {
    let config = &shared.config;
    match shared
        .queue
        .store
        .claim(&config.queue, limit, config.lease)
        .await
    {
        Ok(claimed) => claimed,
        Err(error) => {
            tracing::warn!(queue = %config.queue, code = error.code(), "claiming jobs failed; backing off");
            Vec::new()
        }
    }
}

/// Runs one claimed job on its own task; the permit is held until the job is done.
fn spawn_job(tasks: &mut JoinSet<()>, shared: &Shared, job: Claimed, permit: OwnedSemaphorePermit) {
    let shared = shared.clone();
    tasks.spawn(async move {
        let outcome = process(
            &shared.queue,
            &shared.config,
            &shared.handler,
            job,
            &shared.force,
        )
        .await;
        match outcome {
            Outcome::Released => {
                shared.released.fetch_add(1, Ordering::SeqCst);
            }
            Outcome::Done => {
                shared.finished.fetch_add(1, Ordering::SeqCst);
            }
        }
        drop(permit);
    });
}

enum Outcome {
    Done,
    Released,
}

enum Ended {
    Finished(std::thread::Result<std::result::Result<(), JobError>>),
    LeaseLost,
    TimedOut,
    Forced,
}

async fn process(
    queue: &Queue,
    config: &WorkerConfig,
    handler: &Handler,
    claimed: Claimed,
    force: &CancellationToken,
) -> Outcome {
    let store = &queue.store;
    let (id, token) = (claimed.id, claimed.token);
    let job = Job {
        id,
        queue: config.queue.clone(),
        attempt: u32::try_from(claimed.attempts).unwrap_or(u32::MAX),
        max_attempts: u32::try_from(claimed.max_attempts).unwrap_or(u32::MAX),
        idempotency_key: claimed.idempotency_key.clone(),
        payload: claimed.payload.clone(),
    };
    let attempt = job.attempt;
    let ended = run_handler(store, config, handler, job, id, token, force).await;
    match ended {
        Ended::Finished(Ok(Ok(()))) => ack_job(store, id, token, attempt).await,
        Ended::Finished(Ok(Err(error))) => {
            fail_job(store, config, &claimed, error, attempt).await;
        }
        Ended::Finished(Err(_panic)) => {
            retry_after_backoff(store, config, &claimed, "the handler panicked").await;
        }
        Ended::TimedOut => {
            tracing::warn!(
                job = id,
                attempt,
                "the handler exceeded job_timeout and was cancelled"
            );
            retry_after_backoff(store, config, &claimed, "the handler exceeded job_timeout").await;
        }
        Ended::LeaseLost => {
            tracing::warn!(
                job = id,
                attempt,
                "the job lease was lost (another worker owns it now); the handler was cancelled"
            );
        }
        Ended::Forced => {
            let _ = store.release(id, token).await;
            return Outcome::Released;
        }
    }
    Outcome::Done
}

/// Fails the job so it is retried after the worker's backoff (or dead-lettered when its attempts are used up).
async fn retry_after_backoff(store: &Store, config: &WorkerConfig, claimed: &Claimed, why: &str) {
    let (id, token) = (claimed.id, claimed.token);
    let delay = backoff_delay(
        u32::try_from(claimed.attempts).unwrap_or(1),
        config.base_backoff,
        config.max_backoff,
        random_unit(),
    );
    if store.fail(id, token, delay, why, false).await.is_err() {
        tracing::warn!(
            job = id,
            why,
            "could not record the failure of a handler run"
        );
    }
}

/// Drives the handler to completion while renewing the lease; stops early when the lease is lost, the run exceeds
/// `job_timeout` or the worker is forced down. The handler is *called* inside the unwind guard too, so a closure that
/// panics before it returns its future is a failed run like any other panic.
async fn run_handler(
    store: &Store,
    config: &WorkerConfig,
    handler: &Handler,
    job: Job,
    id: i64,
    token: i64,
    force: &CancellationToken,
) -> Ended {
    let work = match std::panic::catch_unwind(AssertUnwindSafe(|| handler(job))) {
        Ok(work) => work,
        Err(panic) => return Ended::Finished(Err(panic)),
    };
    let work = AssertUnwindSafe(work).catch_unwind();
    tokio::pin!(work);
    let timeout = async {
        match config.job_timeout {
            Some(limit) => tokio::time::sleep(limit).await,
            None => std::future::pending().await,
        }
    };
    tokio::pin!(timeout);
    let mut beat = tokio::time::interval((config.lease / 3).max(Duration::from_millis(10)));
    beat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    beat.reset();
    loop {
        tokio::select! {
            result = &mut work => break Ended::Finished(result),
            () = force.cancelled() => break Ended::Forced,
            () = &mut timeout => break Ended::TimedOut,
            _ = beat.tick(), if config.heartbeat => {
                match store.extend(id, token, config.lease).await {
                    Ok(true) => {}
                    Ok(false) => break Ended::LeaseLost,
                    // A database hiccup is not a lost lease: keep working, the next beat may succeed.
                    Err(_) => tracing::warn!(job = id, "renewing a job lease failed"),
                }
            }
        }
    }
}

/// Records a successful run.
async fn ack_job(store: &Store, id: i64, token: i64, attempt: u32) {
    match store.ack(id, token).await {
        Ok(true) => {}
        Ok(false) => tracing::warn!(
            job = id,
            attempt,
            "the lease was lost before the job finished: the result is discarded (the job will be, or was, delivered again)"
        ),
        Err(_) => tracing::warn!(
            job = id,
            attempt,
            "could not record the job as done; it will be delivered again when its lease expires"
        ),
    }
}

/// Records a handler failure: retry (jittered or explicit delay) or dead-letter.
async fn fail_job(
    store: &Store,
    config: &WorkerConfig,
    claimed: &Claimed,
    error: JobError,
    attempt: u32,
) {
    let (id, token) = (claimed.id, claimed.token);
    let (delay, message, fatal) = match error {
        JobError::Retry(m) => (
            backoff_delay(
                u32::try_from(claimed.attempts).unwrap_or(1),
                config.base_backoff,
                config.max_backoff,
                random_unit(),
            ),
            m,
            false,
        ),
        JobError::RetryAfter(d, m) => (d, m, false),
        JobError::Fatal(m) => (Duration::ZERO, m, true),
    };
    match store.fail(id, token, delay, &message, fatal).await {
        Ok(Some(state)) => tracing::debug!(job = id, attempt, state, "job failed"),
        Ok(None) => tracing::warn!(
            job = id,
            attempt,
            "the lease was lost before the failure could be recorded"
        ),
        Err(_) => tracing::warn!(
            job = id,
            attempt,
            "could not record a job failure; it will be delivered again when its lease expires"
        ),
    }
}
