//! `SQLx` errors to application errors, without leaking SQL text, URLs or schema names.

use sqlx::error::DatabaseError;
use steelwake_core::{AppError, Result};

/// SQLSTATE classes that mean "the database is not available right now" (retryable).
fn is_unavailable(code: &str) -> bool {
    matches!(
        code,
        "53300" | "57P01" | "57P02" | "57P03" | "40001" | "40P01"
    ) || code.starts_with("08")
}

/// The violated constraint's name for a unique/foreign-key/check violation, so the caller can map it to a field.
pub fn constraint_of(error: &sqlx::Error) -> Option<&str> {
    error
        .as_database_error()
        .and_then(DatabaseError::constraint)
}

/// Maps a `SQLx` error to the client-safe [`AppError`]; the original is kept as the internal cause.
///
/// | database condition | response |
/// |---|---|
/// | no row (`fetch_one`) | 404 |
/// | unique / foreign-key violation (`23505`, `23503`) | 409 |
/// | not-null / check violation (`23502`, `23514`) | 422 |
/// | statement timeout / cancel (`57014`) | 504 |
/// | pool timeout, pool closed, I/O, connection class, too many connections, shutdown, deadlock/serialization | 503 with `Retry-After` |
/// | anything else | 500 (cause hidden) |
pub fn map_error(error: sqlx::Error) -> AppError {
    let mapped = match &error {
        sqlx::Error::RowNotFound => AppError::not_found("The requested record was not found."),
        sqlx::Error::PoolTimedOut
        | sqlx::Error::PoolClosed
        | sqlx::Error::Io(_)
        | sqlx::Error::WorkerCrashed => AppError::overloaded(),
        sqlx::Error::Database(db) => match db.code().as_deref() {
            Some("23505") => {
                AppError::conflict("A record with the same unique value already exists.")
            }
            Some("23503") => {
                AppError::conflict("The record refers to, or is referenced by, another record.")
            }
            Some("23502" | "23514") => {
                AppError::unprocessable("The data violates a database constraint.")
            }
            Some("57014") => AppError::deadline_exceeded(),
            Some(code) if is_unavailable(code) => AppError::overloaded(),
            _ => AppError::internal("database error"),
        },
        _ => AppError::internal("database error"),
    };
    mapped.with_source(error)
}

/// `.db()` on a `SQLx` result: `query.fetch_one(pool).await.db()?`.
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
