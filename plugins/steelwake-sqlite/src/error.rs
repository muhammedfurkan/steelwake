//! SQLx/SQLite errors to application errors, without leaking SQL text, file paths or schema names.

use sqlx::error::DatabaseError;
use steelwake_core::{AppError, Result};

/// The violated constraint's name, when SQLite reports one (it reports the column list for unique violations).
pub fn constraint_of(error: &sqlx::Error) -> Option<&str> {
    error
        .as_database_error()
        .and_then(DatabaseError::constraint)
}

/// Maps a SQLx error to the client-safe [`AppError`]; the original is kept as the internal cause.
///
/// | database condition | response |
/// |---|---|
/// | no row (`fetch_one`) | 404 |
/// | unique / primary-key / foreign-key violation | 409 |
/// | not-null / check violation | 422 |
/// | `SQLITE_BUSY` / `SQLITE_LOCKED`, pool timeout, pool closed, I/O | 503 with `Retry-After` |
/// | anything else (including read-only and corruption) | 500 (cause hidden) |
pub fn map_error(error: sqlx::Error) -> AppError {
    let mapped = match &error {
        sqlx::Error::RowNotFound => AppError::not_found("The requested record was not found."),
        sqlx::Error::PoolTimedOut
        | sqlx::Error::PoolClosed
        | sqlx::Error::Io(_)
        | sqlx::Error::WorkerCrashed => AppError::overloaded(),
        sqlx::Error::Database(db) => {
            // The *extended* result code ("2067"), or the primary one ("19") for older builds.
            let code = db.code().map(|c| c.into_owned());
            match code.as_deref() {
                // SQLITE_CONSTRAINT_UNIQUE, SQLITE_CONSTRAINT_PRIMARYKEY, SQLITE_CONSTRAINT_FOREIGNKEY
                Some("2067" | "1555" | "787") => {
                    AppError::conflict("The record conflicts with an existing record.")
                }
                // SQLITE_CONSTRAINT_NOTNULL, SQLITE_CONSTRAINT_CHECK
                Some("1299" | "275") => {
                    AppError::unprocessable("The data violates a database constraint.")
                }
                // SQLITE_BUSY, SQLITE_LOCKED (and their extended variants)
                Some("5" | "6" | "261" | "262" | "517" | "518" | "773" | "774") => {
                    AppError::overloaded()
                }
                _ => AppError::internal("database error"),
            }
        }
        _ => AppError::internal("database error"),
    };
    mapped.with_source(error)
}

/// `.db()` on a SQLx result: `query.fetch_one(db.pool()).await.db()?`.
pub trait DbResultExt<T> {
    /// Converts the error with [`map_error`].
    ///
    /// # Errors
    /// The mapped [`AppError`].
    fn db(self) -> Result<T>;
}

impl<T> DbResultExt<T> for std::result::Result<T, sqlx::Error> {
    fn db(self) -> Result<T> {
        self.map_err(map_error)
    }
}
