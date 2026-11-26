//! SQLite settings and validation.

use serde::Deserialize;
use steelwake_core::{AppError, FieldIssue, Result, codes};

/// `PRAGMA synchronous`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Synchronous {
    /// Fsync at every commit: durable across an operating-system crash.
    Full,
    /// With WAL: durable across an application crash, a power loss may lose the last commits (never corrupt). The default.
    Normal,
    /// No fsync: only for throw-away databases.
    Off,
}

const fn yes() -> bool {
    true
}
const fn default_pool() -> u32 {
    5
}
const fn default_acquire() -> u64 {
    5_000
}
const fn default_busy() -> u64 {
    5_000
}
const fn default_sync() -> Synchronous {
    Synchronous::Normal
}

/// SQLite settings. Unknown keys are rejected when loaded through strict configuration.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SqliteConfig {
    /// A file path or `:memory:`. Not a URL: no `sqlite:` scheme, no `?query`, no NUL.
    pub path: String,
    /// Create the file when it does not exist (default **false**: a typo in the path is an error, not a new empty database).
    #[serde(default)]
    pub create_if_missing: bool,
    /// Open read-only.
    #[serde(default)]
    pub read_only: bool,
    /// Enforce foreign keys (default true; SQLite's own default is off).
    #[serde(default = "yes")]
    pub foreign_keys: bool,
    /// Largest pool size (1–64, default 5). WAL allows many readers and one writer.
    #[serde(default = "default_pool")]
    pub max_connections: u32,
    /// How long a caller waits for a free connection (50 ms – 5 min, default 5 s).
    #[serde(default = "default_acquire")]
    pub acquire_timeout_ms: u64,
    /// How long a statement waits for another connection's lock before failing with `SQLITE_BUSY` (0 – 5 min, default 5 s).
    #[serde(default = "default_busy")]
    pub busy_timeout_ms: u64,
    /// Durability level.
    #[serde(default = "default_sync")]
    pub synchronous: Synchronous,
}

impl SqliteConfig {
    /// A config for `path` with safe defaults (file must exist).
    pub fn new(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            create_if_missing: false,
            read_only: false,
            foreign_keys: true,
            max_connections: default_pool(),
            acquire_timeout_ms: default_acquire(),
            busy_timeout_ms: default_busy(),
            synchronous: default_sync(),
        }
    }

    /// An in-memory database (shared between the pool's connections, gone when the pool closes).
    pub fn memory() -> Self {
        Self::new(":memory:")
    }

    /// Allows creating the file.
    #[must_use]
    pub fn create_if_missing(mut self) -> Self {
        self.create_if_missing = true;
        self
    }

    pub(crate) fn is_memory(&self) -> bool {
        self.path == ":memory:"
    }

    /// Checks every field.
    ///
    /// # Errors
    /// `SWK-E004` naming each offending field (never its value).
    pub fn validate(&self) -> Result<()> {
        let mut issues = Vec::new();
        let mut bad = |path: &str, message: &'static str| {
            issues.push(FieldIssue::new(
                format!("sqlite.{path}"),
                "invalid",
                message,
            ))
        };
        let path = self.path.as_str();
        let looks_like_uri = path.starts_with("sqlite:")
            || path.starts_with("file:")
            || path.contains('?')
            || path.contains('#');
        if path.is_empty()
            || path.len() > 4096
            || path.contains('\0')
            || path.chars().any(char::is_control)
            || looks_like_uri
        {
            bad(
                "path",
                "must be a plain file path or ':memory:' (no URL, query string or control characters)",
            );
        }
        if self.is_memory() && (self.read_only || self.create_if_missing) {
            bad(
                "path",
                "':memory:' cannot be combined with read_only or create_if_missing",
            );
        }
        if self.read_only && self.create_if_missing {
            bad("read_only", "cannot be combined with create_if_missing");
        }
        if !(1..=64).contains(&self.max_connections) {
            bad("max_connections", "must be between 1 and 64");
        }
        if !(50..=300_000).contains(&self.acquire_timeout_ms) {
            bad("acquire_timeout_ms", "must be between 50 ms and 5 minutes");
        }
        if self.busy_timeout_ms > 300_000 {
            bad("busy_timeout_ms", "must be at most 5 minutes");
        }
        if issues.is_empty() {
            return Ok(());
        }
        let mut error = AppError::from_code(
            &codes::INVALID_CONFIG,
            "The SQLite configuration is invalid.",
        );
        for issue in issues {
            error = error.with_issue(issue);
        }
        Err(error)
    }
}
