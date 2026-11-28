//! Redis for Steelwake: a namespaced cache with mandatory TTLs, bounded reconnect and an explicit failure policy.
//!
//! * [`RedisConfig`]: validated configuration with a [`Secret`](steelwake_core::Secret) URL, bounded timeouts and a
//!   **required** [`FailurePolicy`] (`fail_open` or `fail_closed`; there is no default).
//! * [`Redis`]: typed `get`/`set`/`delete`/`ttl`/`get_or_set`, `ping`, `clear_namespace`. Keys are namespaced,
//!   every write has a TTL, every call is bounded by `operation_timeout_ms`.
//! * The shared connection exposes no raw commands, so a blocking command cannot stall other requests;
//!   [`Redis::dedicated`] opens a separate connection for `BLPOP`/pub-sub.
//! * [`install`]: registers the handle as a provider and releases the connection on shutdown.
//!
//! TLS (`rediss://`, rustls with `ring`) is supported: the server certificate and host name are always verified,
//! with an optional CA bundle and client identity (see [`RedisConfig`]). A URL that carries a password over plain
//! `redis://` to a host that is not loopback is refused unless [`RedisConfig::allow_plaintext`] is set.
//!
//! **`fail_open` is for pure caches.** A failed `delete` is reported as success, so cached authorisation data
//! (roles, sessions, revocations) would outlive its invalidation: use `fail_closed` for it or
//! [`Redis::delete_strict`] / [`Redis::set_strict`], which always return the error.

mod client;
mod config;
#[cfg(feature = "testing")]
pub mod testing;

pub use client::Redis;
pub use config::{FailurePolicy, RedisConfig};
pub use redis;

use std::sync::Arc;

use steelwake_core::{App, Result};

/// Registers [`RedisConfig`] and a [`Redis`] provider on `app` and closes the connection at shutdown.
///
/// The connection is made during `build` (fail fast: an unreachable Redis is `SWK-E009`).
///
/// # Errors
/// Returns an error if the configuration is invalid or a provider of these types is already registered.
pub fn install(app: &mut App, config: RedisConfig) -> Result<&mut App> {
    config.validate()?;
    app.provide(config)?;
    app.provide_with(|config: Arc<RedisConfig>| async move { Redis::connect(&config).await })?;
    app.on_shutdown::<Redis, _, _>(|redis: Arc<Redis>| async move {
        redis.close();
    });
    Ok(app)
}
