//! Readiness checks: named, bounded, concurrent, and silent about *why* they failed.

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::future::{BoxFuture, FutureExt, Shared, join_all};
use steelwake_core::{AppError, Result, codes};

pub(crate) const MAX_CHECKS: usize = 32;

type Check = Arc<dyn Fn() -> BoxFuture<'static, std::result::Result<(), String>> + Send + Sync>;

/// How one check came out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckStatus {
    /// It returned `Ok`.
    Ok,
    /// It returned an error (the detail is dropped, never logged or exposed by this crate).
    Failed,
    /// It did not finish within the check timeout.
    Timeout,
}

impl CheckStatus {
    /// The word used in the readiness body.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Failed => "failed",
            Self::Timeout => "timeout",
        }
    }
}

type Results = Arc<BTreeMap<String, CheckStatus>>;
type Flight = Shared<BoxFuture<'static, Results>>;

/// The last finished evaluation and the one in progress, if any.
#[derive(Default)]
struct Cache {
    last: Option<(Instant, Results)>,
    in_flight: Option<Flight>,
}

/// The registered checks, plus the short-lived result cache that keeps `/readyz` from being an amplifier: however many
/// requests arrive, the checks run at most once at a time and (with a non-zero TTL) at most once per TTL.
#[derive(Default)]
pub(crate) struct Readiness {
    checks: Mutex<Vec<(String, Check)>>,
    cache: Arc<Mutex<Cache>>,
}

impl std::fmt::Debug for Readiness {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Readiness").finish_non_exhaustive()
    }
}

pub(crate) fn valid_check_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name
            .bytes()
            .enumerate()
            .all(|(i, b)| b.is_ascii_lowercase() || b == b'_' || (i > 0 && b.is_ascii_digit()))
}

impl Readiness {
    pub(crate) fn add<F, Fut, E>(&self, name: &str, check: F) -> Result<()>
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = std::result::Result<(), E>> + Send + 'static,
        E: std::fmt::Display,
    {
        let invalid = |detail: &'static str| AppError::from_code(&codes::INVALID_CONFIG, detail);
        if !valid_check_name(name) {
            return Err(invalid(
                "A readiness check name is 1-32 characters of a-z, 0-9 and '_', not starting with a digit.",
            ));
        }
        let mut checks = self
            .checks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if checks.len() >= MAX_CHECKS {
            return Err(invalid("At most 32 readiness checks may be registered."));
        }
        if checks.iter().any(|(n, _)| n == name) {
            return Err(invalid(
                "A readiness check with this name is already registered.",
            ));
        }
        let check: Check = Arc::new(move || {
            let future = check();
            Box::pin(async move { future.await.map_err(|e| e.to_string()) })
        });
        checks.push((name.to_owned(), check));
        drop(checks);
        // A new check must show up in the next report, not after the TTL.
        lock(&self.cache).last = None;
        Ok(())
    }

    fn snapshot(&self) -> Vec<(String, Check)> {
        lock(&self.checks).clone()
    }

    /// Runs every check concurrently, each bounded by `timeout`, ignoring the cache.
    pub(crate) async fn run(&self, timeout: Duration) -> BTreeMap<String, CheckStatus> {
        run_all(self.snapshot(), timeout).await
    }

    /// The checks' results for `/readyz`: the last result if it is younger than `ttl`; otherwise a fresh run that
    /// every concurrent caller shares (one evaluation in flight at a time, whatever the request rate).
    pub(crate) async fn run_cached(
        &self,
        timeout: Duration,
        ttl: Duration,
    ) -> BTreeMap<String, CheckStatus> {
        let flight = {
            let mut cache = lock(&self.cache);
            if let Some((at, results)) = &cache.last {
                if at.elapsed() < ttl {
                    return BTreeMap::clone(results);
                }
            }
            if let Some(flight) = &cache.in_flight {
                flight.clone()
            } else {
                let checks = self.snapshot();
                let state = Arc::clone(&self.cache);
                let flight: Flight = async move {
                    let results = Arc::new(run_all(checks, timeout).await);
                    let mut cache = lock(&state);
                    cache.last = Some((Instant::now(), Arc::clone(&results)));
                    cache.in_flight = None;
                    results
                }
                .boxed()
                .shared();
                cache.in_flight = Some(flight.clone());
                flight
            }
        };
        let results: Results = flight.await;
        BTreeMap::clone(&results)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

async fn run_all(checks: Vec<(String, Check)>, timeout: Duration) -> BTreeMap<String, CheckStatus> {
    let results = join_all(checks.into_iter().map(|(name, check)| async move {
        let status = match tokio::time::timeout(timeout, check()).await {
            Ok(Ok(())) => CheckStatus::Ok,
            Ok(Err(_detail)) => {
                // The failure text belongs to the check (it may name hosts or contain driver output): it is dropped
                // here, only the check's name is logged. A check that wants details logs them itself.
                tracing::debug!(check = %name, "readiness check failed");
                CheckStatus::Failed
            }
            Err(_) => CheckStatus::Timeout,
        };
        (name, status)
    }))
    .await;
    results.into_iter().collect()
}
