//! PostgreSQL for Steelwake.
//!
//! * [`PostgresConfig`]: validated configuration with a [`Secret`](steelwake_core::Secret) URL and bounded timeouts.
//! * [`Postgres`]: a `SQLx` pool with bounded connect/acquire/statement timeouts, [`Postgres::transaction`]
//!   (commit on `Ok`, rollback on `Err` or drop), health check and graceful close.
//! * [`DbResultExt::db`] / [`map_error`]: `SQLx` errors to [`steelwake_core::AppError`] without leaking SQL, URLs or schema names.
//! * [`Migrations`]: checksummed, advisory-locked migrations run by an **explicit** call; never on start in production.
//! * [`install`]: registers the pool as a provider and closes it on shutdown.
//!
//! Always bind values (`sqlx::query("… $1").bind(x)`); never format user input into SQL.
//! TLS (rustls) is configured with [`SslMode`]: `verify-full` for production. When `production` is set, the
//! configuration requires `verify-full` for any connection that leaves the machine; `verify-ca` is accepted only with
//! `ssl_root_cert` (a private CA), because against the system trust store it does not check the host name.
//! `SQLx`'s own default is `prefer`, which an active attacker can downgrade to plain text.
//!
//! Related facts for operators: the `testing` feature starts a throwaway server with `trust` authentication on
//! `127.0.0.1`: never use it on a shared host. Queue tables (`steelwake_jobs`) and migration bookkeeping are created
//! and queried **unqualified**, so they live in the first schema of the connection's `search_path`: give the
//! application role a `search_path` you control.

mod config;
mod error;
mod migrate;
mod pool;
#[cfg(feature = "testing")]
pub mod testing;

pub use config::{PostgresConfig, SslMode};
pub use error::{DbResultExt, constraint_of, map_error};
pub use migrate::{MigrationError, MigrationReport, MigrationStatus, Migrations};
pub use pool::{PoolStats, Postgres};
pub use sqlx;

use std::sync::Arc;
use std::time::Duration;

use steelwake_core::{App, AppError, Result};

/// How long shutdown waits for the pool to close before giving up.
const CLOSE_DEADLINE: Duration = Duration::from_secs(10);

/// Registers [`PostgresConfig`] and a [`Postgres`] provider on `app` and closes the pool at shutdown.
///
/// The pool is created during `build` (fail fast: an unreachable database is `SWK-E009`).
/// If `config.auto_migrate` is set, `migrations` run once after connecting; that is refused by
/// validation when `config.production` is set.
///
/// # Errors
/// Returns an error if the configuration is invalid or a provider of these types is already registered.
pub fn install(
    app: &mut App,
    config: PostgresConfig,
    migrations: Option<Migrations>,
) -> Result<&mut App> {
    config.validate()?;
    app.provide(config)?;
    let migrations = migrations.map(Arc::new);
    app.provide_with(move |config: Arc<PostgresConfig>| {
        let migrations = migrations.clone();
        async move {
            let pg = Postgres::connect(&config).await?;
            if config.auto_migrate {
                if let Some(migrations) = migrations {
                    migrations.up(&pg).await.map_err(AppError::internal)?;
                }
            }
            Ok(pg)
        }
    })?;
    app.on_shutdown::<Postgres, _, _>(|pg: Arc<Postgres>| async move {
        if tokio::time::timeout(CLOSE_DEADLINE, pg.close())
            .await
            .is_err()
        {
            tracing::warn!("closing the PostgreSQL pool timed out");
        }
    });
    Ok(app)
}
