//! Readiness checks: named, bounded, concurrent, and silent about *why* they failed.

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::{BoxFuture, join_all};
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

/// The registered checks.
#[derive(Default)]
pub(crate) struct Readiness {
    checks: Mutex<Vec<(String, Check)>>,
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
        Ok(())
    }

    /// Runs every check concurrently, each bounded by `timeout`.
    pub(crate) async fn run(&self, timeout: Duration) -> BTreeMap<String, CheckStatus> {
        let checks: Vec<(String, Check)> = self
            .checks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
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
}
