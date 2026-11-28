//! Argon2id password hashing with safe limits. No custom crypto: the `argon2` crate (`RustCrypto`) does the work.
//!
//! * PHC-format hashes with a random 16-byte salt per password.
//! * Memory/time/parallelism are validated (OWASP floor: 19 MiB, 2 passes, 1 lane) and capped.
//! * Hashing runs on the blocking pool behind a semaphore, so a burst of logins cannot starve the runtime
//!   or exhaust memory; a caller that cannot get a slot within `queue_timeout_ms` gets `503`, not a hang.
//! * [`Passwords::hash`] refuses passwords longer than `max_len` **before** hashing (a 10 MB "password" must not cost
//!   CPU). [`Passwords::verify`] never accepts one but still does a full verification (of its first `max_len` bytes)
//!   so the response time does not tell an attacker whether the account exists.
//! * [`Passwords::needs_rehash`] tells you when a stored hash is weaker than the current settings.
//! * [`Passwords::verify_dummy`] burns the same work for an unknown user (timing equalisation). It uses the
//!   **current** settings while `verify` uses the settings stored in each hash, so the two cost the same only for
//!   hashes that are not older than the current settings; rehash after login ([`Passwords::needs_rehash`]) and
//!   keep an old-parameter hash population small when you change the cost.

use std::sync::Arc;
use std::time::Duration;

use argon2::password_hash::{
    PasswordHash, PasswordHasher, PasswordVerifier, SaltString, rand_core::OsRng,
};
use argon2::{Algorithm, Argon2, Params, Version};
use serde::Deserialize;
use steelwake_core::{AppError, FieldIssue, Result, codes};
use tokio::sync::Semaphore;

const MAX_MEMORY_KIB: u32 = 1024 * 1024; // 1 GiB
const MAX_ITERATIONS: u32 = 10;
const MAX_PARALLELISM: u32 = 16;

fn default_memory() -> u32 {
    19 * 1024
}
fn default_iterations() -> u32 {
    2
}
fn default_parallelism() -> u32 {
    1
}
fn default_concurrency() -> usize {
    4
}
fn default_queue_ms() -> u64 {
    2_000
}
fn default_min_len() -> usize {
    8
}
fn default_max_len() -> usize {
    256
}

/// Argon2id settings.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PasswordConfig {
    /// Memory cost in KiB (8 MiB – 1 GiB). Default 19 MiB.
    #[serde(default = "default_memory")]
    pub memory_kib: u32,
    /// Passes (1–10). Default 2.
    #[serde(default = "default_iterations")]
    pub iterations: u32,
    /// Lanes (1–16). Default 1.
    #[serde(default = "default_parallelism")]
    pub parallelism: u32,
    /// Hashes computed at the same time (1–64). Default 4.
    #[serde(default = "default_concurrency")]
    pub max_concurrent: usize,
    /// How long a caller waits for a slot before `503`.
    #[serde(default = "default_queue_ms")]
    pub queue_timeout_ms: u64,
    /// Shortest accepted password in bytes (8–1024). Default 8.
    #[serde(default = "default_min_len")]
    pub min_len: usize,
    /// Longest accepted password in bytes (`min_len`–1024). Default 256.
    #[serde(default = "default_max_len")]
    pub max_len: usize,
}

impl Default for PasswordConfig {
    fn default() -> Self {
        Self {
            memory_kib: default_memory(),
            iterations: default_iterations(),
            parallelism: default_parallelism(),
            max_concurrent: default_concurrency(),
            queue_timeout_ms: default_queue_ms(),
            min_len: default_min_len(),
            max_len: default_max_len(),
        }
    }
}

impl PasswordConfig {
    /// Checks every field.
    ///
    /// # Errors
    /// `SWK-E004`, one issue per field.
    pub fn validate(&self) -> Result<()> {
        let mut issues = Vec::new();
        let mut bad = |path: &str, message: &'static str| {
            issues.push(FieldIssue::new(
                format!("auth.password.{path}"),
                "range",
                message,
            ));
        };
        if !(8 * 1024..=MAX_MEMORY_KIB).contains(&self.memory_kib) {
            bad(
                "memory_kib",
                "must be between 8192 (8 MiB) and 1048576 (1 GiB)",
            );
        }
        if !(1..=MAX_ITERATIONS).contains(&self.iterations) {
            bad("iterations", "must be between 1 and 10");
        }
        if !(1..=MAX_PARALLELISM).contains(&self.parallelism) {
            bad("parallelism", "must be between 1 and 16");
        }
        if !(1..=64).contains(&self.max_concurrent) {
            bad("max_concurrent", "must be between 1 and 64");
        }
        if !(1..=60_000).contains(&self.queue_timeout_ms) {
            bad("queue_timeout_ms", "must be between 1 and 60000");
        }
        if !(8..=1024).contains(&self.min_len) {
            bad("min_len", "must be between 8 and 1024");
        }
        if self.max_len < self.min_len || self.max_len > 1024 {
            bad("max_len", "must be between min_len and 1024");
        }
        if issues.is_empty() {
            return Ok(());
        }
        let mut error = AppError::from_code(
            &codes::INVALID_CONFIG,
            "The password configuration is invalid.",
        );
        for issue in issues {
            error = error.with_issue(issue);
        }
        Err(error)
    }
}

/// Hashes and verifies passwords.
#[derive(Debug, Clone)]
pub struct Passwords {
    config: PasswordConfig,
    params: Params,
    gate: Arc<Semaphore>,
}

impl Passwords {
    /// Validates the settings.
    ///
    /// # Errors
    /// `SWK-E004`.
    pub fn new(config: PasswordConfig) -> Result<Self> {
        config.validate()?;
        let params = Params::new(
            config.memory_kib,
            config.iterations,
            config.parallelism,
            None,
        )
        .map_err(|_| {
            AppError::from_code(&codes::INVALID_CONFIG, "The Argon2 parameters are invalid.")
        })?;
        Ok(Self {
            gate: Arc::new(Semaphore::new(config.max_concurrent)),
            config,
            params,
        })
    }

    fn argon2(&self) -> Argon2<'static> {
        Argon2::new(Algorithm::Argon2id, Version::V0x13, self.params.clone())
    }

    async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let permit = tokio::time::timeout(
            Duration::from_millis(self.config.queue_timeout_ms),
            Arc::clone(&self.gate).acquire_owned(),
        )
        .await
        .map_err(|_| AppError::overloaded())?
        .map_err(|_| AppError::overloaded())?;
        let handle = tokio::task::spawn_blocking(move || {
            let result = work();
            drop(permit);
            result
        });
        handle
            .await
            .map_err(|_| AppError::internal("password task failed"))?
    }

    /// Hashes `password` and returns the PHC string (`$argon2id$v=19$m=…,t=…,p=…$salt$hash`).
    ///
    /// # Errors
    /// `422` for a password outside `min_len..=max_len`; `503` when the hashing queue is full; `500` otherwise.
    pub async fn hash(&self, password: &str) -> Result<String> {
        if password.len() < self.config.min_len || password.len() > self.config.max_len {
            return Err(AppError::unprocessable(
                "The password length is not acceptable.",
            ));
        }
        let argon2 = self.argon2();
        let password = password.to_owned();
        self.run(move || {
            let salt = SaltString::generate(&mut OsRng);
            argon2
                .hash_password(password.as_bytes(), &salt)
                .map(|h| h.to_string())
                .map_err(|_| AppError::internal("password hashing failed"))
        })
        .await
    }

    /// Checks `password` against a stored PHC hash. A wrong password is `Ok(false)`.
    ///
    /// A password longer than `max_len` is always `Ok(false)`, but it is verified (its first `max_len` bytes
    /// against the stored hash, with the stored hash's cost) before the answer is discarded, so it takes as long
    /// as any other wrong password. A stored hash that is not Argon2id, or whose cost parameters exceed this
    /// crate's caps, is an error (`500`), never a silent pass.
    ///
    /// # Errors
    /// `503` when the queue is full; `500` for a malformed or over-cost stored hash.
    pub async fn verify(&self, password: &str, stored: &str) -> Result<bool> {
        let parsed = PasswordHash::new(stored)
            .map_err(|_| AppError::internal("stored password hash is malformed"))?;
        if parsed.algorithm.as_str() != "argon2id" {
            return Err(AppError::internal("stored password hash is not Argon2id"));
        }
        if parsed.hash.is_none() || parsed.salt.is_none() {
            return Err(AppError::internal(
                "stored password hash has no salt or digest",
            ));
        }
        let stored_params = Params::try_from(&parsed)
            .map_err(|_| AppError::internal("stored password hash has invalid parameters"))?;
        if stored_params.m_cost() > MAX_MEMORY_KIB
            || stored_params.t_cost() > MAX_ITERATIONS
            || stored_params.p_cost() > MAX_PARALLELISM
        {
            return Err(AppError::internal(
                "stored password hash cost exceeds the allowed caps",
            ));
        }
        // Over-long input is verified like any other (cut to `max_len` so a huge body is not copied) and then
        // refused: an early `Ok(false)` would be a timing oracle for "this account exists".
        let over_long = password.len() > self.config.max_len;
        let stored = stored.to_owned();
        let password = password.as_bytes()[..password.len().min(self.config.max_len)].to_vec();
        let matched = self
            .run(move || {
                let parsed = PasswordHash::new(&stored)
                    .map_err(|_| AppError::internal("stored password hash is malformed"))?;
                match Argon2::default().verify_password(&password, &parsed) {
                    Ok(()) => Ok(true),
                    Err(argon2::password_hash::Error::Password) => Ok(false),
                    Err(_) => Err(AppError::internal("password verification failed")),
                }
            })
            .await?;
        Ok(matched && !over_long)
    }

    /// Whether `stored` was made with weaker settings than the current ones (or is not Argon2id): rehash after a
    /// successful login.
    pub fn needs_rehash(&self, stored: &str) -> bool {
        let Ok(parsed) = PasswordHash::new(stored) else {
            return true;
        };
        if parsed.algorithm.as_str() != "argon2id" {
            return true;
        }
        let Ok(old) = Params::try_from(&parsed) else {
            return true;
        };
        old.m_cost() < self.params.m_cost()
            || old.t_cost() < self.params.t_cost()
            || old.p_cost() < self.params.p_cost()
    }

    /// Spends the same work as a real verification, for the "user not found" branch of a login, so response time
    /// does not reveal which accounts exist. The result is always `false`.
    ///
    /// It hashes with the **current** settings; [`Passwords::verify`] uses the settings stored in the hash, so a
    /// not-yet-rehashed hash made with weaker settings answers faster than this. Rehash after login to close that gap.
    ///
    /// # Errors
    /// As [`Passwords::verify`].
    pub async fn verify_dummy(&self, password: &str) -> Result<bool> {
        let argon2 = self.argon2();
        let password = password
            .chars()
            .take(self.config.max_len)
            .collect::<String>();
        self.run(move || {
            let salt = SaltString::generate(&mut OsRng);
            let _ = argon2.hash_password(password.as_bytes(), &salt);
            Ok(false)
        })
        .await
    }
}
