//! The PostgreSQL side: schema, enqueue, claim, lease fencing and dead letters.
//!
//! All time comparisons use the database clock (`now()`), so workers on different machines never disagree about whether a
//! lease has expired. A claim is one statement (`FOR UPDATE SKIP LOCKED`), so concurrent workers never wait for each other
//! and never receive the same job at the same time. Every outcome (ack, retry, release, extend) carries the **fencing token**
//! of the claim: a worker whose lease was reclaimed cannot overwrite the newer owner's state.

use std::time::Duration;

use serde::Serialize;
use serde_json::Value;
use sqlx::Row;
use steelwake_core::{AppError, Result, codes};
use steelwake_postgres::{DbResultExt, Postgres};

/// The table and indexes. Idempotent (`IF NOT EXISTS`); also usable inside the application's own migrations.
pub const SCHEMA_SQL: &str = r"
CREATE SEQUENCE IF NOT EXISTS steelwake_job_tokens;
CREATE TABLE IF NOT EXISTS steelwake_jobs (
    id              BIGSERIAL PRIMARY KEY,
    queue           TEXT        NOT NULL,
    payload         JSONB       NOT NULL,
    state           TEXT        NOT NULL CHECK (state IN ('ready', 'running', 'done', 'dead')),
    attempts        INTEGER     NOT NULL DEFAULT 0,
    max_attempts    INTEGER     NOT NULL CHECK (max_attempts BETWEEN 1 AND 100),
    run_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    lease_until     TIMESTAMPTZ,
    lease_token     BIGINT,
    idempotency_key TEXT,
    last_error      TEXT,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    finished_at     TIMESTAMPTZ
);
CREATE UNIQUE INDEX IF NOT EXISTS steelwake_jobs_idempotency ON steelwake_jobs (queue, idempotency_key) WHERE idempotency_key IS NOT NULL;
CREATE INDEX IF NOT EXISTS steelwake_jobs_poll ON steelwake_jobs (queue, run_at, id) WHERE state IN ('ready', 'running');
";

pub(crate) const MAX_ERROR_CHARS: usize = 500;

/// What an enqueue did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Enqueued {
    /// The job's ID (the existing job's, for a duplicate).
    pub id: i64,
    /// `true` if the idempotency key already existed and nothing was inserted.
    pub duplicate: bool,
}

/// Per-state counts of one queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct QueueStats {
    /// Waiting (including delayed and waiting for a retry).
    pub ready: i64,
    /// Claimed by a worker (including jobs whose lease has expired but were not yet reclaimed).
    pub running: i64,
    /// Finished successfully.
    pub done: i64,
    /// Dead letters.
    pub dead: i64,
}

/// A dead-lettered job.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DeadLetter {
    /// Job ID.
    pub id: i64,
    /// The payload as enqueued.
    pub payload: Value,
    /// Attempts made.
    pub attempts: i32,
    /// The last failure message, truncated.
    pub last_error: Option<String>,
}

/// One claimed job, as the worker sees it.
#[derive(Debug, Clone)]
pub(crate) struct Claimed {
    pub(crate) id: i64,
    pub(crate) payload: Value,
    pub(crate) attempts: i32,
    pub(crate) max_attempts: i32,
    pub(crate) token: i64,
    pub(crate) idempotency_key: Option<String>,
}

pub(crate) fn truncate(message: &str) -> String {
    message.chars().take(MAX_ERROR_CHARS).collect()
}

fn millis(d: Duration) -> i64 {
    i64::try_from(d.as_millis()).unwrap_or(i64::MAX)
}

/// Thin wrapper around the pool; everything here is one SQL statement or a short transaction.
#[derive(Debug, Clone)]
pub(crate) struct Store {
    pub(crate) pg: Postgres,
}

impl Store {
    pub(crate) async fn ensure_schema(&self) -> Result<()> {
        let mut tx = self.pg.pool().begin().await.db()?;
        // Serialise concurrent first starts: CREATE ... IF NOT EXISTS is not race-free on its own.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext('steelwake_jobs_schema'))")
            .execute(&mut *tx)
            .await
            .db()?;
        sqlx::raw_sql(SCHEMA_SQL).execute(&mut *tx).await.db()?;
        tx.commit().await.db()?;
        Ok(())
    }

    pub(crate) async fn insert(
        &self,
        queue: &str,
        payload: &Value,
        idempotency_key: Option<&str>,
        delay: Duration,
        max_attempts: u32,
    ) -> Result<Enqueued> {
        let inserted = sqlx::query(
            "INSERT INTO steelwake_jobs (queue, payload, state, max_attempts, run_at, idempotency_key)
             VALUES ($1, $2, 'ready', $3, now() + ($4::bigint * interval '1 millisecond'), $5)
             ON CONFLICT (queue, idempotency_key) WHERE idempotency_key IS NOT NULL DO NOTHING
             RETURNING id",
        )
        .bind(queue)
        .bind(payload)
        .bind(i32::try_from(max_attempts).unwrap_or(100))
        .bind(millis(delay))
        .bind(idempotency_key)
        .fetch_optional(self.pg.pool())
        .await
        .db()?;
        if let Some(row) = inserted {
            return Ok(Enqueued {
                id: row.get("id"),
                duplicate: false,
            });
        }
        let existing: i64 = sqlx::query_scalar(
            "SELECT id FROM steelwake_jobs WHERE queue = $1 AND idempotency_key = $2",
        )
        .bind(queue)
        .bind(idempotency_key)
        .fetch_one(self.pg.pool())
        .await
        .db()?;
        Ok(Enqueued {
            id: existing,
            duplicate: true,
        })
    }

    /// Dead-letters jobs whose lease expired after their last allowed attempt (they will never run again).
    pub(crate) async fn reap_exhausted(&self, queue: &str) -> Result<u64> {
        let result = sqlx::query(
            "UPDATE steelwake_jobs SET state = 'dead', lease_until = NULL, finished_at = now(),
                    last_error = COALESCE(last_error, 'the lease expired after the last allowed attempt')
             WHERE queue = $1 AND state = 'running' AND lease_until < now() AND attempts >= max_attempts",
        )
        .bind(queue)
        .execute(self.pg.pool())
        .await
        .db()?;
        Ok(result.rows_affected())
    }

    pub(crate) async fn claim(
        &self,
        queue: &str,
        limit: i64,
        lease: Duration,
    ) -> Result<Vec<Claimed>> {
        self.reap_exhausted(queue).await?;
        let rows = sqlx::query(
            "WITH next AS (
                 SELECT id FROM steelwake_jobs
                 WHERE queue = $1
                   AND ((state = 'ready' AND run_at <= now())
                     OR (state = 'running' AND lease_until < now() AND attempts < max_attempts))
                 ORDER BY run_at, id
                 FOR UPDATE SKIP LOCKED
                 LIMIT $2
             )
             UPDATE steelwake_jobs j
             SET state = 'running', attempts = j.attempts + 1,
                 lease_until = now() + ($3::bigint * interval '1 millisecond'),
                 lease_token = nextval('steelwake_job_tokens')
             FROM next WHERE j.id = next.id
             RETURNING j.id, j.payload, j.attempts, j.max_attempts, j.lease_token, j.idempotency_key",
        )
        .bind(queue)
        .bind(limit)
        .bind(millis(lease))
        .fetch_all(self.pg.pool())
        .await
        .db()?;
        let mut claimed: Vec<Claimed> = rows
            .iter()
            .map(|row| Claimed {
                id: row.get("id"),
                payload: row.get("payload"),
                attempts: row.get("attempts"),
                max_attempts: row.get("max_attempts"),
                token: row.get("lease_token"),
                idempotency_key: row.get("idempotency_key"),
            })
            .collect();
        claimed.sort_by_key(|c| c.id);
        Ok(claimed)
    }

    /// Extends a held lease. `false` means the lease was lost (someone else owns the job now).
    pub(crate) async fn extend(&self, id: i64, token: i64, lease: Duration) -> Result<bool> {
        let result = sqlx::query(
            "UPDATE steelwake_jobs SET lease_until = now() + ($3::bigint * interval '1 millisecond')
             WHERE id = $1 AND lease_token = $2 AND state = 'running'",
        )
        .bind(id)
        .bind(token)
        .bind(millis(lease))
        .execute(self.pg.pool())
        .await
        .db()?;
        Ok(result.rows_affected() == 1)
    }

    /// Marks the job done. `false` means the lease was lost and the result is discarded.
    pub(crate) async fn ack(&self, id: i64, token: i64) -> Result<bool> {
        let result = sqlx::query(
            "UPDATE steelwake_jobs SET state = 'done', finished_at = now(), lease_until = NULL, last_error = NULL
             WHERE id = $1 AND lease_token = $2 AND state = 'running'",
        )
        .bind(id)
        .bind(token)
        .execute(self.pg.pool())
        .await
        .db()?;
        Ok(result.rows_affected() == 1)
    }

    /// Schedules another attempt after `delay`, or dead-letters the job when it has none left (or `fatal`).
    /// Returns the new state, or `None` if the lease was lost.
    pub(crate) async fn fail(
        &self,
        id: i64,
        token: i64,
        delay: Duration,
        error: &str,
        fatal: bool,
    ) -> Result<Option<&'static str>> {
        let row = sqlx::query(
            "UPDATE steelwake_jobs SET
                 state = CASE WHEN $5 OR attempts >= max_attempts THEN 'dead' ELSE 'ready' END,
                 run_at = CASE WHEN $5 OR attempts >= max_attempts THEN run_at ELSE now() + ($3::bigint * interval '1 millisecond') END,
                 finished_at = CASE WHEN $5 OR attempts >= max_attempts THEN now() ELSE NULL END,
                 lease_until = NULL, last_error = $4
             WHERE id = $1 AND lease_token = $2 AND state = 'running'
             RETURNING state",
        )
        .bind(id)
        .bind(token)
        .bind(millis(delay))
        .bind(truncate(error))
        .bind(fatal)
        .fetch_optional(self.pg.pool())
        .await
        .db()?;
        Ok(row.map(|r| {
            if r.get::<String, _>("state") == "dead" {
                "dead"
            } else {
                "ready"
            }
        }))
    }

    /// Gives the job back immediately (used when a worker is forced to stop mid-job).
    pub(crate) async fn release(&self, id: i64, token: i64) -> Result<bool> {
        let result = sqlx::query(
            "UPDATE steelwake_jobs SET state = 'ready', run_at = now(), lease_until = NULL, attempts = GREATEST(attempts - 1, 0),
                    last_error = 'released: the worker was stopped'
             WHERE id = $1 AND lease_token = $2 AND state = 'running'",
        )
        .bind(id)
        .bind(token)
        .execute(self.pg.pool())
        .await
        .db()?;
        Ok(result.rows_affected() == 1)
    }

    pub(crate) async fn stats(&self, queue: &str) -> Result<QueueStats> {
        let rows = sqlx::query(
            "SELECT state, count(*) AS n FROM steelwake_jobs WHERE queue = $1 GROUP BY state",
        )
        .bind(queue)
        .fetch_all(self.pg.pool())
        .await
        .db()?;
        let mut stats = QueueStats::default();
        for row in rows {
            let n: i64 = row.get("n");
            match row.get::<String, _>("state").as_str() {
                "ready" => stats.ready = n,
                "running" => stats.running = n,
                "done" => stats.done = n,
                "dead" => stats.dead = n,
                _ => {}
            }
        }
        Ok(stats)
    }

    pub(crate) async fn dead_letters(&self, queue: &str, limit: i64) -> Result<Vec<DeadLetter>> {
        let rows = sqlx::query(
            "SELECT id, payload, attempts, last_error FROM steelwake_jobs WHERE queue = $1 AND state = 'dead' ORDER BY id LIMIT $2",
        )
        .bind(queue)
        .bind(limit)
        .fetch_all(self.pg.pool())
        .await
        .db()?;
        Ok(rows
            .iter()
            .map(|r| DeadLetter {
                id: r.get("id"),
                payload: r.get("payload"),
                attempts: r.get("attempts"),
                last_error: r.get("last_error"),
            })
            .collect())
    }

    pub(crate) async fn requeue_dead(&self, id: i64) -> Result<bool> {
        let result = sqlx::query(
            "UPDATE steelwake_jobs SET state = 'ready', attempts = 0, run_at = now(), finished_at = NULL, lease_until = NULL
             WHERE id = $1 AND state = 'dead'",
        )
        .bind(id)
        .execute(self.pg.pool())
        .await
        .db()?;
        Ok(result.rows_affected() == 1)
    }

    pub(crate) async fn purge_finished(&self, queue: &str, older_than: Duration) -> Result<u64> {
        let result = sqlx::query(
            "DELETE FROM steelwake_jobs WHERE queue = $1 AND state = 'done' AND finished_at < now() - ($2::bigint * interval '1 millisecond')",
        )
        .bind(queue)
        .bind(millis(older_than))
        .execute(self.pg.pool())
        .await
        .db()?;
        Ok(result.rows_affected())
    }
}

pub(crate) fn invalid(detail: &'static str) -> AppError {
    AppError::from_code(&codes::INVALID_CONFIG, detail)
}
