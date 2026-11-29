//! Checksummed, locked migrations. `SQLx` stores a SHA-384 checksum per applied migration, refuses a
//! changed or missing one, refuses a dirty (half-applied) database and serialises concurrent runs with
//! an advisory lock. Each migration runs in its own transaction.

use std::borrow::Cow;
use std::fmt;
use std::path::Path;

use sqlx::migrate::{Migrate, MigrateError, Migration, MigrationType, Migrator};

use crate::pool::Postgres;

/// Why a migration command failed. Messages never include connection details.
#[derive(Debug)]
pub enum MigrationError {
    /// An applied migration's file differs from what was applied (version).
    ChecksumMismatch(i64),
    /// The database has an applied migration this build does not know (version).
    MissingMigration(i64),
    /// A previous migration failed half way (version); fix it by hand before continuing.
    Dirty(i64),
    /// Reading the migration files failed.
    Source(String),
    /// Anything else (SQL error, connection).
    Database(String),
}

impl fmt::Display for MigrationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ChecksumMismatch(v) => {
                write!(f, "migration {v} was changed after it was applied")
            }
            Self::MissingMigration(v) => write!(
                f,
                "the database has migration {v}, which is not in this build"
            ),
            Self::Dirty(v) => write!(
                f,
                "migration {v} failed part way and left the database dirty"
            ),
            Self::Source(m) => write!(f, "cannot read migrations: {m}"),
            Self::Database(m) => write!(f, "migration failed: {m}"),
        }
    }
}

impl std::error::Error for MigrationError {}

impl From<MigrateError> for MigrationError {
    fn from(error: MigrateError) -> Self {
        match error {
            MigrateError::VersionMismatch(v) => Self::ChecksumMismatch(v),
            MigrateError::VersionMissing(v) => Self::MissingMigration(v),
            MigrateError::Dirty(v) => Self::Dirty(v),
            MigrateError::Source(e) => Self::Source(e.to_string()),
            other => Self::Database(first_line(&other.to_string())),
        }
    }
}

fn first_line(text: &str) -> String {
    text.lines()
        .next()
        .unwrap_or("")
        .chars()
        .take(200)
        .collect()
}

fn db_error(error: &sqlx::Error) -> MigrationError {
    MigrationError::Database(match error.as_database_error() {
        Some(db) => format!(
            "{} (SQLSTATE {})",
            first_line(db.message()),
            db.code().as_deref().unwrap_or("?")
        ),
        None => "the database could not be reached".to_owned(),
    })
}

/// One migration and what the database says about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationStatus {
    /// Version number (the file name prefix).
    pub version: i64,
    /// Description (the rest of the file name).
    pub description: String,
    /// Hex SHA-384 of the SQL as shipped with this build.
    pub checksum: String,
    /// Whether the database has it.
    pub applied: bool,
    /// Applied, but with a different checksum.
    pub checksum_mismatch: bool,
}

/// What [`Migrations::up`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationReport {
    /// Versions that were still pending when the call started, ascending. If another process ran
    /// the same migrations at the same time (the lock serialises them), it may have applied some.
    pub applied: Vec<i64>,
    /// Versions that were already applied.
    pub already_applied: usize,
}

/// A set of migrations known to this build.
#[derive(Debug)]
pub struct Migrations {
    migrator: Migrator,
}

impl Migrations {
    /// Reads `NNNN_description.sql` files from a directory at runtime.
    ///
    /// # Errors
    /// If the directory or a file cannot be read, or a file name is malformed.
    pub async fn from_dir(dir: impl AsRef<Path>) -> Result<Self, MigrationError> {
        let migrator = Migrator::new(dir.as_ref())
            .await
            .map_err(MigrationError::from)?;
        Ok(Self { migrator })
    }

    /// Migrations compiled into the binary, as `(version, description, sql)` (use `include_str!`).
    pub fn embedded(list: &'static [(i64, &'static str, &'static str)]) -> Self {
        let migrations: Vec<Migration> = list
            .iter()
            .map(|(version, description, sql)| {
                Migration::new(
                    *version,
                    Cow::Borrowed(*description),
                    MigrationType::Simple,
                    Cow::Borrowed(*sql),
                    false,
                )
            })
            .collect();
        Self {
            migrator: Migrator {
                migrations: Cow::Owned(migrations),
                ignore_missing: false,
                locking: true,
                no_tx: false,
            },
        }
    }

    /// Every known migration with its applied/checksum state. Read-only: it never creates the
    /// bookkeeping table (that happens under the lock in [`up`](Self::up)), so it is safe to call concurrently.
    ///
    /// # Errors
    /// On a database error or a dirty database.
    pub async fn status(&self, pg: &Postgres) -> Result<Vec<MigrationStatus>, MigrationError> {
        let mut conn = pg.pool().acquire().await.map_err(|e| db_error(&e))?;
        let table_exists: bool =
            sqlx::query_scalar("SELECT to_regclass('_sqlx_migrations') IS NOT NULL")
                .fetch_one(&mut *conn)
                .await
                .map_err(|e| db_error(&e))?;
        let applied = if table_exists {
            if let Some(version) = conn.dirty_version().await.map_err(MigrationError::from)? {
                return Err(MigrationError::Dirty(version));
            }
            conn.list_applied_migrations()
                .await
                .map_err(MigrationError::from)?
        } else {
            Vec::new()
        };
        Ok(self
            .migrator
            .iter()
            .map(|m| {
                let found = applied.iter().find(|a| a.version == m.version);
                MigrationStatus {
                    version: m.version,
                    description: m.description.to_string(),
                    checksum: m.checksum.iter().map(|b| format!("{b:02x}")).collect(),
                    applied: found.is_some(),
                    checksum_mismatch: found.is_some_and(|a| a.checksum != m.checksum),
                }
            })
            .collect())
    }

    /// Applies every pending migration in order. Safe to run concurrently and repeatedly.
    ///
    /// # Errors
    /// A changed (checksum), missing or dirty migration, or a SQL error (that migration is rolled back).
    pub async fn up(&self, pg: &Postgres) -> Result<MigrationReport, MigrationError> {
        let before = self.status(pg).await?;
        if let Some(changed) = before.iter().find(|s| s.checksum_mismatch) {
            return Err(MigrationError::ChecksumMismatch(changed.version));
        }
        let mut conn = pg.pool().acquire().await.map_err(|e| db_error(&e))?;
        let outcome = self.migrator.run_direct(&mut *conn).await;
        if outcome.is_err() {
            // `SQLx` returns early on a failure without releasing its session-level advisory lock, which
            // would stay held by this pooled connection and block the next run until the statement
            // timeout. Release it explicitly and retire the connection so nothing can leak it.
            if self.migrator.locking {
                let _ = conn.unlock().await;
            }
            conn.close_on_drop();
        }
        drop(conn);
        outcome.map_err(|e| match e {
            MigrateError::Execute(inner) => db_error(&inner),
            MigrateError::ExecuteMigration(inner, version) => match db_error(&inner) {
                MigrationError::Database(message) => {
                    MigrationError::Database(format!("migration {version} failed: {message}"))
                }
                other => other,
            },
            other => other.into(),
        })?;
        let already = before.iter().filter(|s| s.applied).count();
        let applied = before
            .iter()
            .filter(|s| !s.applied)
            .map(|s| s.version)
            .collect();
        Ok(MigrationReport {
            applied,
            already_applied: already,
        })
    }
}
