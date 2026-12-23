//! Rate limiting per client, per authenticated caller or per any key the application chooses.
//!
//! The algorithm is GCRA (a token bucket that stores one timestamp per key): a key may send
//! [`RateLimitConfig::max_requests`] at once and then regains that many evenly over [`RateLimitConfig::window_ms`].
//!
//! * **State is in this process.** Two instances of the application each allow the full limit; a limit that must hold
//!   across instances belongs at the proxy or in a shared store.
//! * **Memory is bounded** by [`RateLimitConfig::max_keys`]. When that many keys are active, new keys share one common
//!   bucket: a flood of addresses can neither grow the table nor switch the limit off, but new clients then compete with it.
//! * Keys are stored as 64-bit hashes with a random per-limiter seed, never as text, so an e-mail address used as a key does
//!   not stay in memory. Two keys can in theory share a bucket.
//! * An IPv6 client is its /64 network, because one subscriber usually controls all of it.

use std::collections::HashMap;
use std::hash::{BuildHasher, Hash, RandomState};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use futures_util::future::{Ready, ready};
use serde::Deserialize;
use steelwake_core::{AppError, FieldIssue, Flow, HookRequest, PeerAddr, Result, codes};

use crate::principal::Principal;
use crate::proxy::{ClientInfo, canonical};

const NANOS_PER_MS: u64 = 1_000_000;
const NANOS_PER_SEC: u64 = 1_000_000_000;
const MAX_WINDOW_MS: u64 = 24 * 3_600_000;
/// A full table is searched for idle keys at most this often, so a flood cannot make every request pay for the search.
const PRUNE_INTERVAL: u64 = NANOS_PER_SEC;

fn default_max_keys() -> usize {
    65_536
}

/// Rate limiter settings. Unknown keys are rejected when loaded from configuration.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RateLimitConfig {
    /// Requests a key may send at once, and per window on average (1 – 1 000 000).
    pub max_requests: u32,
    /// The window in milliseconds (1 ms – 24 h).
    pub window_ms: u64,
    /// Most keys tracked at a time (1 – 10 000 000). Default 65 536.
    #[serde(default = "default_max_keys")]
    pub max_keys: usize,
}

impl RateLimitConfig {
    /// `max_requests` per `window_ms`, with the default table size.
    pub fn new(max_requests: u32, window_ms: u64) -> Self {
        Self {
            max_requests,
            window_ms,
            max_keys: default_max_keys(),
        }
    }

    /// Checks every field; one [`FieldIssue`] per problem.
    ///
    /// # Errors
    /// `SWK-E004`.
    pub fn validate(&self) -> Result<()> {
        let checks = [
            (
                (1..=1_000_000).contains(&self.max_requests),
                "max_requests",
                "must be between 1 and 1000000",
            ),
            (
                (1..=MAX_WINDOW_MS).contains(&self.window_ms),
                "window_ms",
                "must be between 1 millisecond and 24 hours",
            ),
            (
                (1..=10_000_000).contains(&self.max_keys),
                "max_keys",
                "must be between 1 and 10000000",
            ),
        ];
        if checks.iter().all(|(ok, ..)| *ok) {
            return Ok(());
        }
        let mut error = AppError::from_code(
            &codes::INVALID_CONFIG,
            "The rate limit configuration is invalid.",
        );
        for (_, path, message) in checks.into_iter().filter(|(ok, ..)| !ok) {
            error = error.with_issue(FieldIssue::new(
                format!("auth.rate_limit.{path}"),
                "range",
                message,
            ));
        }
        Err(error)
    }
}

/// What a bucket belongs to. The variants keep an application key from ever colliding with an address.
#[derive(Hash)]
enum Key<'a> {
    Client(IpAddr),
    Subject(&'a str, &'a str),
    Custom(&'a str),
    Overflow,
}

#[derive(Debug, Default)]
struct Table {
    /// Key hash → the time (nanoseconds since `epoch`) at which the bucket is full again.
    full_at: HashMap<u64, u64>,
    next_prune: u64,
}

/// A rate limiter. Share one (`Arc`) between the routes that should count together; use separate ones for separate limits.
///
/// ```
/// use std::sync::Arc;
/// use steelwake_auth::{RateLimitConfig, RateLimiter, public};
/// use steelwake_core::Module;
///
/// # fn main() -> steelwake_core::Result<()> {
/// // At most 5 login attempts at once per client address, then one every 12 seconds.
/// let logins = Arc::new(RateLimiter::new(&RateLimitConfig::new(5, 60_000))?);
/// let module = Module::new("login")
///     .prefix("/login")
///     .on_request(logins.per_client())
///     .on_request(public())
///     .post("/", || async { "ok" });
/// # let _ = module;
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct RateLimiter {
    /// Time in which a bucket regains one request.
    interval: u64,
    /// How far ahead of now a bucket may be and still accept a request.
    tolerance: u64,
    max_keys: usize,
    epoch: Instant,
    seed: RandomState,
    table: Mutex<Table>,
}

impl RateLimiter {
    /// Validates `config`.
    ///
    /// # Errors
    /// `SWK-E004` for a value out of range.
    pub fn new(config: &RateLimitConfig) -> Result<Self> {
        config.validate()?;
        let max = u64::from(config.max_requests);
        // Rounded up: never more than `max_requests` per window on average.
        let interval = (config.window_ms * NANOS_PER_MS).div_ceil(max);
        Ok(Self {
            interval,
            tolerance: interval * (max - 1),
            max_keys: config.max_keys,
            epoch: Instant::now(),
            seed: RandomState::new(),
            table: Mutex::new(Table::default()),
        })
    }

    /// Counts one request against `key`, for limits the hooks cannot express (per account name on a login route, say).
    /// Combine it with a per-client limit: a per-account limit alone lets anybody lock an account out.
    ///
    /// # Errors
    /// `429` (`SWK-E160`) with `Retry-After` when the key is over its limit.
    pub fn check(&self, key: &str) -> Result<()> {
        self.take(&Key::Custom(key))
    }

    /// A hook that limits each client address: [`ClientInfo::ip`] when [`crate::ProxyLayer`] is installed, otherwise the TCP
    /// peer. **Behind a reverse proxy without `ProxyLayer` every client is the proxy** and shares one bucket.
    pub fn per_client(
        self: &Arc<Self>,
    ) -> impl Fn(HookRequest) -> Ready<Result<Flow>> + Send + Sync + 'static {
        let limiter = Arc::clone(self);
        move |request: HookRequest| {
            ready(
                limiter
                    .take(&client_key(&request))
                    .and_then(|()| request.proceed()),
            )
        }
    }

    /// A hook that limits each authenticated caller (issuer and subject), and anonymous callers by address as
    /// [`RateLimiter::per_client`] does. It must run after [`crate::authenticate`], so declare it in a module or after
    /// [`crate::install`].
    pub fn per_principal(
        self: &Arc<Self>,
    ) -> impl Fn(HookRequest) -> Ready<Result<Flow>> + Send + Sync + 'static {
        let limiter = Arc::clone(self);
        move |request: HookRequest| {
            let taken = match request.extensions().get::<Principal>() {
                Some(p) => limiter.take(&Key::Subject(&p.issuer, &p.subject)),
                None => limiter.take(&client_key(&request)),
            };
            ready(taken.and_then(|()| request.proceed()))
        }
    }

    fn take(&self, key: &Key<'_>) -> Result<()> {
        let now = u64::try_from(self.epoch.elapsed().as_nanos()).unwrap_or(u64::MAX);
        self.take_at(key, now).map_err(|wait| {
            tracing::debug!(target: "steelwake_auth", "rate limit exceeded");
            AppError::too_many_requests(Some(wait.div_ceil(NANOS_PER_SEC).max(1)))
        })
    }

    /// `Err` holds the nanoseconds until the key may send again.
    fn take_at(&self, key: &Key<'_>, now: u64) -> std::result::Result<(), u64> {
        // The table is consistent after every statement below, so a poisoned lock is still usable.
        let mut table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        let mut slot = self.seed.hash_one(key);
        if !table.full_at.contains_key(&slot) && table.full_at.len() >= self.max_keys {
            if now >= table.next_prune {
                table.full_at.retain(|_, full_at| *full_at > now);
                table.next_prune = now.saturating_add(PRUNE_INTERVAL);
            }
            if table.full_at.len() >= self.max_keys {
                slot = self.seed.hash_one(Key::Overflow);
            }
        }
        let full_at = table.full_at.get(&slot).copied().unwrap_or(0).max(now);
        let ahead = full_at - now;
        if ahead > self.tolerance {
            return Err(ahead - self.tolerance);
        }
        table
            .full_at
            .insert(slot, full_at.saturating_add(self.interval));
        Ok(())
    }
}

/// Access with an explicit clock for `fuzz/fuzz_targets/rate_limit.rs`. `cargo fuzz` sets `cfg(fuzzing)`; no other build has this.
#[cfg(fuzzing)]
#[doc(hidden)]
#[allow(missing_docs, clippy::missing_errors_doc)]
impl RateLimiter {
    pub fn fuzz_custom(&self, key: &str, now: u64) -> std::result::Result<(), u64> {
        self.take_at(&Key::Custom(key), now)
    }

    pub fn fuzz_subject(
        &self,
        issuer: &str,
        subject: &str,
        now: u64,
    ) -> std::result::Result<(), u64> {
        self.take_at(&Key::Subject(issuer, subject), now)
    }

    pub fn fuzz_client(&self, ip: IpAddr, now: u64) -> std::result::Result<(), u64> {
        self.take_at(&Key::Client(ip), now)
    }

    pub fn fuzz_tracked(&self) -> usize {
        let table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        table.full_at.len()
    }
}

fn client_key(request: &HookRequest) -> Key<'static> {
    let extensions = request.extensions();
    let ip = extensions.get::<ClientInfo>().map(|c| c.ip).or_else(|| {
        extensions
            .get::<PeerAddr>()
            .map(|peer| canonical(peer.0.ip()))
    });
    Key::Client(match ip {
        Some(IpAddr::V6(ip)) => IpAddr::V6(Ipv6Addr::from(u128::from(ip) & (u128::MAX << 64))),
        Some(ip) => ip,
        None => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // test code: failing loudly is the point

    use super::*;

    const SEC: u64 = NANOS_PER_SEC;

    fn limiter(max_requests: u32, window_ms: u64, max_keys: usize) -> RateLimiter {
        let mut config = RateLimitConfig::new(max_requests, window_ms);
        config.max_keys = max_keys;
        RateLimiter::new(&config).unwrap()
    }

    #[test]
    fn a_burst_then_an_even_refill() {
        let l = limiter(3, 3_000, 10);
        let key = Key::Custom("a");
        for _ in 0..3 {
            assert_eq!(l.take_at(&key, 0), Ok(()));
        }
        assert_eq!(l.take_at(&key, 0), Err(SEC));
        assert_eq!(l.take_at(&key, SEC - 1), Err(1));
        assert_eq!(l.take_at(&key, SEC), Ok(()));
        assert_eq!(l.take_at(&key, SEC), Err(SEC), "one regained, one spent");
        // A long pause refills the bucket to its size, not beyond.
        let later = 100 * SEC;
        for _ in 0..3 {
            assert_eq!(l.take_at(&key, later), Ok(()));
        }
        assert!(l.take_at(&key, later).is_err());
    }

    #[test]
    fn a_refused_request_costs_nothing() {
        let l = limiter(1, 1_000, 10);
        let key = Key::Custom("a");
        assert_eq!(l.take_at(&key, 0), Ok(()));
        for _ in 0..1_000 {
            assert!(l.take_at(&key, SEC / 2).is_err());
        }
        assert_eq!(l.take_at(&key, SEC), Ok(()));
    }

    #[test]
    fn a_window_that_does_not_divide_evenly_never_allows_more() {
        let l = limiter(999_999, 1, 10);
        let key = Key::Custom("a");
        let allowed = (0..1_100_000)
            .filter(|_| l.take_at(&key, 0).is_ok())
            .count();
        assert_eq!(allowed, 999_999);
    }

    #[test]
    fn keys_of_different_kinds_do_not_share_a_bucket() {
        let l = limiter(1, 1_000, 10);
        assert!(l.take_at(&Key::Custom("a"), 0).is_ok());
        assert!(l.take_at(&Key::Custom("b"), 0).is_ok());
        assert!(l.take_at(&Key::Subject("", "a"), 0).is_ok());
        assert!(l.take_at(&Key::Subject("a", ""), 0).is_ok());
        assert!(l.take_at(&Key::Custom("a"), 0).is_err());
    }

    #[test]
    fn a_flood_of_keys_stays_bounded_and_limited() {
        let l = limiter(2, 10_000, 100);
        let allowed = (0..10_000)
            .filter(|i| l.take_at(&Key::Custom(&format!("k{i}")), 1).is_ok())
            .count();
        assert_eq!(allowed, 102, "100 own buckets plus one shared bucket of 2");
        assert_eq!(l.table.lock().unwrap().full_at.len(), 101);
        // A key that already has a bucket keeps it during the flood.
        assert!(l.take_at(&Key::Custom("k0"), 1).is_ok());
        // Idle keys make room again.
        assert!(l.take_at(&Key::Custom("new"), 60 * SEC).is_ok());
        assert_eq!(l.table.lock().unwrap().full_at.len(), 1);
    }

    #[test]
    fn concurrent_callers_never_exceed_the_limit() {
        let l = Arc::new(limiter(100, 3_600_000, 10));
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let l = Arc::clone(&l);
                std::thread::spawn(move || (0..100).filter(|_| l.check("shared").is_ok()).count())
            })
            .collect();
        let allowed: usize = threads.into_iter().map(|t| t.join().unwrap()).sum();
        assert_eq!(allowed, 100);
    }

    #[test]
    fn out_of_range_settings_are_refused() {
        for (max_requests, window_ms, max_keys) in [
            (0, 1_000, 10),
            (1_000_001, 1_000, 10),
            (1, 0, 10),
            (1, MAX_WINDOW_MS + 1, 10),
            (1, 1_000, 0),
        ] {
            let config = RateLimitConfig {
                max_requests,
                window_ms,
                max_keys,
            };
            assert_eq!(config.validate().unwrap_err().issues().len(), 1);
        }
        assert!(
            serde_json::from_str::<RateLimitConfig>(
                r#"{"max_requests":1,"window_ms":1,"windw":2}"#
            )
            .is_err()
        );
    }
}
