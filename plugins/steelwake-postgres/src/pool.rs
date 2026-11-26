//! The pool handle.

use std::str::FromStr;
use std::time::Duration;

use futures_util::future::BoxFuture;
use sqlx::PgConnection;
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};
use steelwake_core::{AppError, Result, codes};

use crate::config::PostgresConfig;
use crate::error::{DbResultExt, map_error};

/// A snapshot of pool usage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PoolStats {
    /// Open connections (busy + idle).
    pub size: u32,
    /// Idle connections.
    pub idle: usize,
    /// Configured maximum.
    pub max: u32,
}

/// A `SQLx` `PostgreSQL` pool with bounded timeouts.
#[derive(Debug, Clone)]
pub struct Postgres {
    pool: PgPool,
    max: u32,
    acquire_timeout: Duration,
}

impl Postgres {
    /// Validates `config` and connects, failing within `connect_timeout_ms`.
    ///
    /// Every connection gets a server-side `statement_timeout` and `idle_in_transaction_session_timeout`
    /// and the configured `application_name`.
    ///
    /// # Errors
    /// `SWK-E004` for invalid configuration; `SWK-E009` if the database cannot be reached in time.
    /// The message never contains the URL or password.
    pub async fn connect(config: &PostgresConfig) -> Result<Self> {
        config.validate()?;
        let mut options = PgConnectOptions::from_str(config.url.expose())
            .map_err(|_| {
                AppError::from_code(&codes::INVALID_CONFIG, "The PostgreSQL URL is invalid.")
            })?
            .application_name(&config.application_name)
            .options([
                ("statement_timeout", config.statement_timeout_ms.to_string()),
                (
                    "idle_in_transaction_session_timeout",
                    config.statement_timeout_ms.to_string(),
                ),
            ]);
        if let Some(mode) = config.ssl_mode {
            options = options.ssl_mode(mode.to_sqlx());
        }
        if let Some(path) = &config.ssl_root_cert {
            options = options.ssl_root_cert(path);
        }
        if let (Some(cert), Some(key)) = (&config.ssl_client_cert, &config.ssl_client_key) {
            options = options.ssl_client_cert(cert).ssl_client_key(key);
        }
        let acquire_timeout = Duration::from_millis(config.acquire_timeout_ms);
        let pool_options = PgPoolOptions::new()
            .max_connections(config.max_connections)
            .min_connections(config.min_connections)
            .acquire_timeout(acquire_timeout)
            .idle_timeout(Some(Duration::from_millis(config.idle_timeout_ms)))
            .max_lifetime(Some(Duration::from_millis(config.max_lifetime_ms)));
        let failed = || {
            AppError::from_code(
                &codes::PROVIDER_INIT_FAILED,
                "Could not connect to PostgreSQL (check the host, port, credentials and that the server is running).",
            )
        };
        let pool = tokio::time::timeout(
            Duration::from_millis(config.connect_timeout_ms),
            pool_options.connect_with(options),
        )
        .await
        .map_err(|_| failed())?
        .map_err(|e| failed().with_source(e))?;
        Ok(Self {
            pool,
            max: config.max_connections,
            acquire_timeout,
        })
    }

    /// The underlying pool, for `sqlx::query(..).fetch_*(pg.pool())`.
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Runs `f` inside a transaction: commit if it returns `Ok`, roll back if it returns `Err` (or panics or is dropped).
    ///
    /// ```no_run
    /// # use steelwake_core::Result;
    /// # use steelwake_postgres::{DbResultExt, Postgres, sqlx};
    /// # async fn demo(pg: Postgres) -> Result<()> {
    /// pg.transaction(|tx| Box::pin(async move {
    ///     sqlx::query("INSERT INTO t (a) VALUES ($1)").bind(1).execute(&mut *tx).await.db()?;
    ///     Ok(())
    /// })).await?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    /// The closure's error, or the mapped database error from begin/commit.
    pub async fn transaction<T, F>(&self, f: F) -> Result<T>
    where
        T: Send,
        F: for<'c> FnOnce(&'c mut PgConnection) -> BoxFuture<'c, Result<T>> + Send,
    {
        let mut tx = self.pool.begin().await.db()?;
        match f(&mut tx).await {
            Ok(value) => {
                tx.commit().await.db()?;
                Ok(value)
            }
            Err(error) => {
                if let Err(rollback) = tx.rollback().await {
                    tracing::warn!(error = %rollback, "transaction rollback failed");
                }
                Err(error)
            }
        }
    }

    /// `SELECT 1` within the acquire timeout plus one second.
    ///
    /// # Errors
    /// The mapped database error, or 503 when the pool or the query is too slow.
    pub async fn ping(&self) -> Result<()> {
        let query = sqlx::query_scalar::<_, i32>("SELECT 1").fetch_one(&self.pool);
        match tokio::time::timeout(self.acquire_timeout + Duration::from_secs(1), query).await {
            Ok(result) => result.map(|_| ()).map_err(map_error),
            Err(_) => Err(AppError::overloaded()),
        }
    }

    /// Current pool usage.
    pub fn stats(&self) -> PoolStats {
        PoolStats {
            size: self.pool.size(),
            idle: self.pool.num_idle(),
            max: self.max,
        }
    }

    /// Whether [`close`](Self::close) has been called.
    pub fn is_closed(&self) -> bool {
        self.pool.is_closed()
    }

    /// Stops handing out connections and closes them once they are returned.
    pub async fn close(&self) {
        self.pool.close().await;
    }
}
