//! The Redis handle: a namespaced cache on one shared, auto-reconnecting connection.

use std::future::Future;
use std::sync::RwLock;
use std::time::Duration;

use redis::aio::{ConnectionManager, ConnectionManagerConfig, MultiplexedConnection};
use redis::{AsyncConnectionConfig, Client};
use serde::Serialize;
use serde::de::DeserializeOwned;
use steelwake_core::{AppError, Result, codes};

use crate::config::{FailurePolicy, MAX_TTL_MS, RedisConfig};

/// Longest key (without the namespace) accepted.
const MAX_KEY_BYTES: usize = 512;
/// Keys deleted per `UNLINK` while clearing a namespace.
const CLEAR_BATCH: usize = 500;
/// Upper bound for the number of `SCAN` rounds in one `clear_namespace` call (a runaway guard).
const CLEAR_MAX_ROUNDS: usize = 100_000;

/// A namespaced cache over Redis.
///
/// * Every key is stored as `<namespace>:<key>`; two handles with different namespaces never see or delete each other's keys.
/// * Every write has a TTL; there is no way to store a value forever.
/// * One shared multiplexed connection serves all cache operations. It reconnects with bounded exponential backoff.
///   **No raw commands are exposed on it**, so a blocking command cannot stall other requests; use
///   [`Redis::dedicated`] for `BLPOP`, `SUBSCRIBE` and the like.
/// * Every operation is bounded by `operation_timeout_ms`, including the wait for a reconnect.
/// * [`FailurePolicy`] decides what a failure means for `get`/`set`/`delete`/`get_or_set`:
///   fail-open treats the cache as absent, fail-closed returns `503`/`504`.
///   `ping`, `clear_namespace`, `dedicated` and the `*_strict` writes (`set_strict`, `set_bytes_strict`,
///   `delete_strict`) always return their errors.
/// * **Fail-open is wrong for cached authorisation data** (roles, permissions, sessions, revocation lists): a delete
///   that fails is reported as success and the stale grant survives until its TTL. Use fail-closed for such a
///   handle, or invalidate with `delete_strict`.
/// * The namespace is a naming convenience, not a security boundary: [`Redis::dedicated`] gives raw access to the
///   whole server, and anything that can reach Redis can read every namespace. Use separate Redis users/instances
///   for data that must be isolated.
#[derive(Debug)]
pub struct Redis {
    manager: RwLock<Option<ConnectionManager>>,
    client: Client,
    prefix: String,
    policy: FailurePolicy,
    default_ttl: Duration,
    op_timeout: Duration,
    connect_timeout: Duration,
    max_value_bytes: usize,
}

/// Why one Redis call failed, before the policy decides what to do about it.
enum Failure {
    Closed,
    Timeout,
    Redis(redis::RedisError),
}

impl Failure {
    fn is_timeout(&self) -> bool {
        match self {
            Failure::Timeout => true,
            Failure::Redis(error) => error.is_timeout(),
            Failure::Closed => false,
        }
    }

    /// Redis is (temporarily) not able to answer: retry later is the right advice to the client.
    fn is_unavailable(&self) -> bool {
        match self {
            Failure::Closed | Failure::Timeout => true,
            Failure::Redis(error) => {
                error.is_io_error()
                    || error.is_connection_refusal()
                    || error.is_connection_dropped()
                    || matches!(
                        error.code(),
                        Some("LOADING" | "TRYAGAIN" | "CLUSTERDOWN" | "MASTERDOWN" | "BUSY")
                    )
            }
        }
    }

    /// `504` for a timeout, `503` + `Retry-After` when Redis is unavailable, otherwise `500` (cause hidden).
    fn into_error(self) -> AppError {
        let error = if self.is_timeout() {
            AppError::deadline_exceeded()
        } else if self.is_unavailable() {
            AppError::overloaded()
        } else {
            AppError::internal("redis error")
        };
        match self {
            Failure::Redis(source) => error.with_source(source),
            Failure::Closed | Failure::Timeout => error,
        }
    }

    fn describe(&self) -> &'static str {
        match self {
            Failure::Closed => "closed",
            Failure::Timeout => "timeout",
            Failure::Redis(error) if error.is_timeout() => "timeout",
            Failure::Redis(error) if error.is_connection_refusal() => "connection_refused",
            Failure::Redis(error) if error.is_connection_dropped() => "connection_dropped",
            Failure::Redis(error) if error.is_io_error() => "io",
            Failure::Redis(_) => "error",
        }
    }
}

/// Builds the client: plain for `redis://` and `unix://`, TLS (rustls, server certificate and host name always
/// verified) for `rediss://`, with the configured CA bundle and optional client identity.
fn open_client(config: &RedisConfig) -> Result<Client> {
    let url = config.url.expose().as_str();
    let invalid_url = |_| AppError::from_code(&codes::INVALID_CONFIG, "The Redis URL is invalid.");
    if !config.uses_tls() {
        return Client::open(url).map_err(invalid_url);
    }
    let read = |path: &str, what: &'static str| {
        std::fs::read(path).map_err(|error| {
            AppError::from_code(
                &codes::INVALID_CONFIG,
                format!("Could not read the Redis {what} file ({}).", error.kind()),
            )
        })
    };
    let root_cert = config
        .tls_ca_file
        .as_deref()
        .map(|path| read(path, "tls_ca_file"))
        .transpose()?;
    let client_tls = match (&config.tls_client_cert_file, &config.tls_client_key_file) {
        (Some(cert), Some(key)) => Some(redis::ClientTlsConfig {
            client_cert: read(cert, "tls_client_cert_file")?,
            client_key: read(key, "tls_client_key_file")?,
        }),
        _ => None,
    };
    Client::build_with_tls(
        url,
        redis::TlsCertificates {
            client_tls,
            root_cert,
        },
    )
    .map_err(|error| {
        // The message names the problem (for instance an unparsable PEM) but never the URL.
        AppError::from_code(
            &codes::INVALID_CONFIG,
            "The Redis TLS settings are invalid.",
        )
        .with_source(error)
    })
}

impl Redis {
    /// Validates `config` and connects, failing within `connect_timeout_ms`.
    ///
    /// # Errors
    /// `SWK-E004` for invalid configuration; `SWK-E009` if Redis cannot be reached in time.
    /// The message never contains the URL or password.
    pub async fn connect(config: &RedisConfig) -> Result<Self> {
        config.validate()?;
        let client = open_client(config)?;
        let connect_timeout = Duration::from_millis(config.connect_timeout_ms);
        let op_timeout = Duration::from_millis(config.operation_timeout_ms);
        let manager_config = ConnectionManagerConfig::new()
            .set_connection_timeout(Some(connect_timeout))
            .set_response_timeout(Some(op_timeout))
            .set_number_of_retries(config.reconnect_retries as usize)
            .set_min_delay(Duration::from_millis(config.reconnect_min_delay_ms))
            .set_max_delay(Duration::from_millis(config.reconnect_max_delay_ms));
        let failed = || {
            AppError::from_code(
                &codes::PROVIDER_INIT_FAILED,
                "Could not connect to Redis (check the host, port, credentials and that the server is running).",
            )
        };
        let manager = tokio::time::timeout(
            connect_timeout,
            ConnectionManager::new_with_config(client.clone(), manager_config),
        )
        .await
        .map_err(|elapsed| failed().with_source(elapsed))?
        .map_err(|e| failed().with_source(e))?;
        Ok(Self {
            manager: RwLock::new(Some(manager)),
            client,
            prefix: format!("{}:", config.namespace),
            policy: config.failure_policy,
            default_ttl: Duration::from_millis(config.default_ttl_ms),
            op_timeout,
            connect_timeout,
            max_value_bytes: config.max_value_bytes,
        })
    }

    /// The configured failure policy.
    pub fn policy(&self) -> FailurePolicy {
        self.policy
    }

    /// The namespace prefix every key carries (`<namespace>:`).
    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    fn full_key(&self, key: &str) -> Result<String> {
        if key.is_empty() || key.len() > MAX_KEY_BYTES || key.chars().any(char::is_control) {
            return Err(AppError::bad_request(
                "A cache key must be 1-512 bytes without control characters.",
            ));
        }
        Ok(format!("{}{key}", self.prefix))
    }

    fn ttl_ms(ttl: Duration) -> Result<u64> {
        let ms = u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX);
        if ms == 0 || ms > MAX_TTL_MS {
            return Err(AppError::bad_request(
                "A cache TTL must be between 1 millisecond and 30 days.",
            ));
        }
        Ok(ms)
    }

    fn manager(&self) -> std::result::Result<ConnectionManager, Failure> {
        self.manager
            .read()
            .map_err(|_| Failure::Closed)?
            .clone()
            .ok_or(Failure::Closed)
    }

    /// Runs one bounded call on the shared connection.
    async fn call<T, Fut>(
        &self,
        f: impl FnOnce(ConnectionManager) -> Fut,
    ) -> std::result::Result<T, Failure>
    where
        Fut: Future<Output = redis::RedisResult<T>>,
    {
        let manager = self.manager()?;
        match tokio::time::timeout(self.op_timeout, f(manager)).await {
            Err(_) => Err(Failure::Timeout),
            Ok(Err(error)) => Err(Failure::Redis(error)),
            Ok(Ok(value)) => Ok(value),
        }
    }

    /// Applies the failure policy: `Ok(fallback)` when fail-open, the mapped error when fail-closed.
    fn apply_policy<T>(&self, op: &'static str, failure: Failure, fallback: T) -> Result<T> {
        self.settle(op, failure, fallback, false)
    }

    /// Like [`Redis::apply_policy`], with `strict` forcing the error whatever the policy says.
    fn settle<T>(
        &self,
        op: &'static str,
        failure: Failure,
        fallback: T,
        strict: bool,
    ) -> Result<T> {
        tracing::warn!(
            target: "steelwake_redis",
            op,
            kind = failure.describe(),
            policy = ?self.policy,
            strict,
            "redis operation failed"
        );
        match self.policy {
            FailurePolicy::FailOpen if !strict => Ok(fallback),
            FailurePolicy::FailOpen | FailurePolicy::FailClosed => Err(failure.into_error()),
        }
    }

    /// Reads raw bytes. A missing or expired key is `Ok(None)`.
    ///
    /// # Errors
    /// Invalid key; with fail-closed, `503`/`504` when Redis fails.
    pub async fn get_bytes(&self, key: &str) -> Result<Option<Vec<u8>>> {
        let key = self.full_key(key)?;
        let result = self
            .call(|mut conn| async move {
                redis::cmd("GET")
                    .arg(&key)
                    .query_async::<Option<Vec<u8>>>(&mut conn)
                    .await
            })
            .await;
        match result {
            Ok(value) => Ok(value),
            Err(failure) => self.apply_policy("get", failure, None),
        }
    }

    /// Stores raw bytes for exactly `ttl` (1 ms – 30 days).
    ///
    /// # Errors
    /// Invalid key, TTL or oversized value (`400`); with fail-closed, `503`/`504` when Redis fails.
    pub async fn set_bytes(&self, key: &str, value: &[u8], ttl: Duration) -> Result<()> {
        self.store_bytes("set", key, value, ttl, false).await
    }

    /// [`Redis::set_bytes`] that reports a Redis failure **whatever the failure policy** (`503`/`504`).
    ///
    /// Use it when a skipped write is a correctness problem rather than a cache miss.
    ///
    /// # Errors
    /// Invalid key, TTL or oversized value (`400`); `503`/`504` when Redis fails, even under fail-open.
    pub async fn set_bytes_strict(&self, key: &str, value: &[u8], ttl: Duration) -> Result<()> {
        self.store_bytes("set_strict", key, value, ttl, true).await
    }

    async fn store_bytes(
        &self,
        op: &'static str,
        key: &str,
        value: &[u8],
        ttl: Duration,
        strict: bool,
    ) -> Result<()> {
        let key = self.full_key(key)?;
        let ms = Self::ttl_ms(ttl)?;
        if value.len() > self.max_value_bytes {
            return Err(AppError::bad_request(
                "The value is larger than the configured cache limit.",
            ));
        }
        let result = self
            .call(|mut conn| async move {
                redis::cmd("SET")
                    .arg(&key)
                    .arg(value)
                    .arg("PX")
                    .arg(ms)
                    .query_async::<()>(&mut conn)
                    .await
            })
            .await;
        match result {
            Ok(()) => Ok(()),
            Err(failure) => self.settle(op, failure, (), strict),
        }
    }

    /// Reads and deserialises a JSON value. A value that no longer deserialises (the type changed
    /// between deployments) is treated as a miss and removed, never as an error.
    ///
    /// # Errors
    /// As [`Redis::get_bytes`].
    pub async fn get<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        let Some(bytes) = self.get_bytes(key).await? else {
            return Ok(None);
        };
        if let Ok(value) = serde_json::from_slice(&bytes) {
            Ok(Some(value))
        } else {
            tracing::warn!(target: "steelwake_redis", "cached value did not deserialise; treated as a miss");
            self.delete(key).await?;
            Ok(None)
        }
    }

    /// Serialises `value` as JSON and stores it for `ttl`.
    ///
    /// # Errors
    /// As [`Redis::set_bytes`]; a value that cannot be serialised is `500`.
    pub async fn set<T: Serialize>(&self, key: &str, value: &T, ttl: Duration) -> Result<()> {
        let bytes = serde_json::to_vec(value).map_err(AppError::internal)?;
        self.set_bytes(key, &bytes, ttl).await
    }

    /// [`Redis::set`] that reports a Redis failure whatever the failure policy (see [`Redis::set_bytes_strict`]).
    ///
    /// # Errors
    /// As [`Redis::set_bytes_strict`]; a value that cannot be serialised is `500`.
    pub async fn set_strict<T: Serialize>(
        &self,
        key: &str,
        value: &T,
        ttl: Duration,
    ) -> Result<()> {
        let bytes = serde_json::to_vec(value).map_err(AppError::internal)?;
        self.set_bytes_strict(key, &bytes, ttl).await
    }

    /// [`Redis::set`] with the configured `default_ttl_ms`.
    ///
    /// # Errors
    /// As [`Redis::set`].
    pub async fn set_default<T: Serialize>(&self, key: &str, value: &T) -> Result<()> {
        self.set(key, value, self.default_ttl).await
    }

    /// Removes a key; returns whether it existed (always `false` when a fail-open failure skipped it).
    ///
    /// **Under fail-open a failed delete is reported as success** (`Ok(false)`), so the entry may stay in the cache
    /// until its TTL. That is fine for a pure cache and wrong for authorisation data (roles, sessions, revocations):
    /// invalidate those with [`Redis::delete_strict`].
    ///
    /// # Errors
    /// Invalid key; with fail-closed, `503`/`504` when Redis fails.
    pub async fn delete(&self, key: &str) -> Result<bool> {
        self.remove("delete", key, false).await
    }

    /// [`Redis::delete`] that reports a Redis failure **whatever the failure policy** (`503`/`504`), so a caller
    /// invalidating cached authorisation data knows when the invalidation did not happen.
    ///
    /// # Errors
    /// Invalid key; `503`/`504` when Redis fails, even under fail-open.
    pub async fn delete_strict(&self, key: &str) -> Result<bool> {
        self.remove("delete_strict", key, true).await
    }

    async fn remove(&self, op: &'static str, key: &str, strict: bool) -> Result<bool> {
        let key = self.full_key(key)?;
        let result = self
            .call(|mut conn| async move {
                redis::cmd("UNLINK")
                    .arg(&key)
                    .query_async::<u64>(&mut conn)
                    .await
            })
            .await;
        match result {
            Ok(count) => Ok(count > 0),
            Err(failure) => self.settle(op, failure, false, strict),
        }
    }

    /// Remaining time to live; `None` if the key is missing.
    ///
    /// # Errors
    /// As [`Redis::get_bytes`].
    pub async fn ttl(&self, key: &str) -> Result<Option<Duration>> {
        let key = self.full_key(key)?;
        let result = self
            .call(|mut conn| async move {
                redis::cmd("PTTL")
                    .arg(&key)
                    .query_async::<i64>(&mut conn)
                    .await
            })
            .await;
        match result {
            // -2: no such key. -1 (no expiry) cannot happen for keys written here.
            Ok(ms) => Ok(u64::try_from(ms).ok().map(Duration::from_millis)),
            Err(failure) => self.apply_policy("ttl", failure, None),
        }
    }

    /// Returns the cached value or computes it with `load` and caches it for `ttl`.
    ///
    /// A failing cache never hides the loader: with fail-open the loader's value is returned
    /// even if reading or writing the cache failed; with fail-closed the cache failure is returned.
    /// The loader's own error is returned as is and nothing is cached.
    /// Concurrent callers for the same key each run the loader (no stampede protection yet).
    ///
    /// # Errors
    /// The loader's error, or a cache failure under fail-closed.
    pub async fn get_or_set<T, F, Fut>(&self, key: &str, ttl: Duration, load: F) -> Result<T>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        if let Some(hit) = self.get::<T>(key).await? {
            return Ok(hit);
        }
        let value = load().await?;
        self.set(key, &value, ttl).await?;
        Ok(value)
    }

    /// Checks that Redis answers within the operation timeout.
    ///
    /// # Errors
    /// `503`/`504` regardless of the failure policy: a health check must tell the truth.
    pub async fn ping(&self) -> Result<()> {
        self.call(
            |mut conn| async move { redis::cmd("PING").query_async::<String>(&mut conn).await },
        )
        .await
        .map(|_| ())
        .map_err(Failure::into_error)
    }

    /// Deletes every key of this namespace and returns how many were removed.
    ///
    /// Uses `SCAN` with a literal prefix and `UNLINK` in batches: never `KEYS` or `FLUSHALL`, so it does not
    /// block Redis and cannot touch another namespace (namespaces cannot contain `:` or glob characters).
    ///
    /// # Errors
    /// `503`/`504` regardless of the failure policy.
    pub async fn clear_namespace(&self) -> Result<u64> {
        let pattern = format!("{}*", self.prefix);
        let mut cursor: u64 = 0;
        let mut removed = 0;
        for _ in 0..CLEAR_MAX_ROUNDS {
            let (next, keys) = self
                .call(|mut conn| {
                    let pattern = pattern.clone();
                    async move {
                        redis::cmd("SCAN")
                            .arg(cursor)
                            .arg("MATCH")
                            .arg(pattern)
                            .arg("COUNT")
                            .arg(CLEAR_BATCH)
                            .query_async::<(u64, Vec<String>)>(&mut conn)
                            .await
                    }
                })
                .await
                .map_err(Failure::into_error)?;
            if !keys.is_empty() {
                removed += self
                    .call(|mut conn| async move {
                        redis::cmd("UNLINK")
                            .arg(&keys)
                            .query_async::<u64>(&mut conn)
                            .await
                    })
                    .await
                    .map_err(Failure::into_error)?;
            }
            cursor = next;
            if cursor == 0 {
                return Ok(removed);
            }
        }
        Err(AppError::internal("namespace scan did not finish"))
    }

    /// Opens a **separate** connection for blocking commands (`BLPOP`, `BRPOP`, …) or pub/sub.
    ///
    /// It is not shared, has no response timeout (the command's own timeout applies), and is closed when dropped.
    /// Keys used on it are not namespaced automatically: build them with [`Redis::prefix`].
    ///
    /// # Errors
    /// `503`/`504` if the connection cannot be made within `connect_timeout_ms`.
    pub async fn dedicated(&self) -> Result<MultiplexedConnection> {
        let config = AsyncConnectionConfig::new()
            .set_connection_timeout(Some(self.connect_timeout))
            .set_response_timeout(None);
        match tokio::time::timeout(
            self.connect_timeout,
            self.client
                .get_multiplexed_async_connection_with_config(&config),
        )
        .await
        {
            Err(_) => Err(Failure::Timeout.into_error()),
            Ok(Err(error)) => Err(Failure::Redis(error).into_error()),
            Ok(Ok(conn)) => Ok(conn),
        }
    }

    /// Releases the shared connection. Later operations behave as a failed Redis (per the failure policy).
    /// Operations already running finish first. Safe to call more than once.
    pub fn close(&self) {
        if let Ok(mut slot) = self.manager.write() {
            slot.take();
        }
    }
}
