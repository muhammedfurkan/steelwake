//! SQLite for Steelwake, on SQLx.
//!
//! * [`SqliteConfig`]: a plain file path or `:memory:` (no URLs, no query strings, so a configuration value cannot smuggle in
//!   `ATTACH`-like options), **files are created only when `create_if_missing` is set**, WAL and foreign keys on by default,
//!   a bounded `busy_timeout`, a bounded pool with an acquire timeout.
//! * [`Sqlite::transaction`]: commits on `Ok`, rolls back on `Err`, a panic or when the future is **dropped** (cancellation).
//! * [`map_error`] / [`DbResultExt`]: constraint violations are `409`/`422`, a locked database or an exhausted pool is `503` with
//!   `Retry-After`, a missing row is `404`; SQL text and file paths never reach the response.
//!
//! SQLite is a single-writer database: concurrent writers queue for the lock and fail with `503` after `busy_timeout_ms`.
//! There is no statement timeout (SQLite has none); a runaway query is bounded only by the caller dropping the future.
//! **Not provided:** migrations (use `sqlx::migrate!` or your own runner), encryption at rest, replication, user-defined
//! functions or extensions loading.

mod config;
mod error;

pub use config::{SqliteConfig, Synchronous};
pub use error::{DbResultExt, constraint_of, map_error};
pub use sqlx;

use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use steelwake_core::{App, AppError, Result, codes};

/// How long shutdown waits for the pool to close.
const CLOSE_DEADLINE: Duration = Duration::from_secs(10);

/// A SQLite connection pool with bounded timeouts. Cheap to clone.
#[derive(Debug, Clone)]
pub struct Sqlite {
    pool: SqlitePool,
}

impl Sqlite {
    /// Validates `config` and opens the database.
    ///
    /// # Errors
    /// `SWK-E004` for invalid settings; `SWK-E009` if the database cannot be opened (missing file without
    /// `create_if_missing`, unwritable directory, not a database). The message never contains the path.
    pub async fn connect(config: &SqliteConfig) -> Result<Self> {
        config.validate()?;
        let memory = config.is_memory();
        let mut options = if memory {
            // Parsing the URL (rather than `.in_memory(true)`) is what gives this pool a *uniquely named* shared-cache database:
            // every pool connection sees the same data, and another pool gets its own.
            <SqliteConnectOptions as std::str::FromStr>::from_str("sqlite::memory:").map_err(
                |_| {
                    AppError::from_code(
                        &codes::PROVIDER_INIT_FAILED,
                        "Could not open the in-memory SQLite database.",
                    )
                },
            )?
        } else {
            SqliteConnectOptions::new().filename(&config.path)
        }
        .create_if_missing(config.create_if_missing)
        .read_only(config.read_only)
        .foreign_keys(config.foreign_keys)
        .busy_timeout(Duration::from_millis(config.busy_timeout_ms))
        .synchronous(match config.synchronous {
            Synchronous::Full => SqliteSynchronous::Full,
            Synchronous::Normal => SqliteSynchronous::Normal,
            Synchronous::Off => SqliteSynchronous::Off,
        });
        if !memory && !config.read_only {
            options = options.journal_mode(SqliteJournalMode::Wal);
        }
        let pool_options = SqlitePoolOptions::new()
            .max_connections(config.max_connections)
            // A shared in-memory database vanishes when its last connection closes.
            .min_connections(u32::from(memory))
            .acquire_timeout(Duration::from_millis(config.acquire_timeout_ms))
            .idle_timeout(if memory {
                None
            } else {
                Some(Duration::from_secs(600))
            });
        let failed = || {
            AppError::from_code(
                &codes::PROVIDER_INIT_FAILED,
                "Could not open the SQLite database (check that the file exists or create_if_missing is set, and that the directory is writable).",
            )
        };
        let pool = tokio::time::timeout(
            Duration::from_millis(config.acquire_timeout_ms.max(1_000)),
            pool_options.connect_with(options),
        )
        .await
        .map_err(|_| failed())?
        .map_err(|e| failed().with_source(e))?;
        Ok(Self { pool })
    }

    /// The underlying pool, for `sqlx::query(..).fetch_*(db.pool())`.
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Runs `f` in a transaction: commit on `Ok`, roll back on `Err`, a panic, or when the returned future is dropped.
    ///
    /// The transaction starts with `BEGIN` (deferred): the write lock is taken at the first write, so a read-then-write
    /// transaction can fail with `SQLITE_BUSY` if another writer got there first. Use `BEGIN IMMEDIATE` through
    /// [`Sqlite::transaction_immediate`] when the transaction writes.
    ///
    /// # Errors
    /// The closure's error, or the mapped database error from begin/commit.
    pub async fn transaction<T, F>(&self, f: F) -> Result<T>
    where
        T: Send,
        F: for<'c> FnOnce(&'c mut sqlx::SqliteConnection) -> BoxFuture<'c, Result<T>> + Send,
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

    /// Like [`Sqlite::transaction`] but starts with `BEGIN IMMEDIATE`, taking the write lock up front (so lock contention is
    /// reported at the start, not half-way through).
    ///
    /// # Errors
    /// As [`Sqlite::transaction`].
    pub async fn transaction_immediate<T, F>(&self, f: F) -> Result<T>
    where
        T: Send,
        F: for<'c> FnOnce(&'c mut sqlx::SqliteConnection) -> BoxFuture<'c, Result<T>> + Send,
    {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.db()?;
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

    /// `SELECT 1`, bounded by the pool's acquire timeout plus the busy timeout.
    ///
    /// # Errors
    /// The mapped database error.
    pub async fn ping(&self) -> Result<()> {
        sqlx::query("SELECT 1").execute(&self.pool).await.db()?;
        Ok(())
    }

    /// Closes the pool, waiting for checked-out connections to come back.
    pub async fn close(&self) {
        if tokio::time::timeout(CLOSE_DEADLINE, self.pool.close())
            .await
            .is_err()
        {
            tracing::warn!("closing the SQLite pool timed out");
        }
    }
}

/// Registers [`SqliteConfig`] and a [`Sqlite`] provider on `app` and closes the pool at shutdown. The database is opened during
/// `build` (fail fast).
///
/// # Errors
/// Invalid configuration or an already registered provider.
pub fn install(app: &mut App, config: SqliteConfig) -> Result<&mut App> {
    config.validate()?;
    app.provide(config)?;
    app.provide_with(|config: Arc<SqliteConfig>| async move { Sqlite::connect(&config).await })?;
    app.on_shutdown::<Sqlite, _, _>(|db: Arc<Sqlite>| async move { db.close().await });
    Ok(app)
}
