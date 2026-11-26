# ADR 0018 — Durable queue and scheduler (`steelwake-queue`)

Status: accepted

## Decision

A PostgreSQL-backed job queue, worker runtime and cron scheduler in a new plugin crate. It depends on `steelwake-postgres` (the pool) and adds `jiff` (time-zone arithmetic with the **bundled** tz database, `tzdb-bundle-always`, so behaviour never depends on the host's `/usr/share/zoneinfo`).

### Delivery semantics: at-least-once, never exactly-once
A job is claimed under a **lease**. If the worker crashes, hangs, loses its database connection or is cut off, the lease expires and the job is delivered **again** (the handler sees `Job::attempt > 1`). A handler must be idempotent. `EnqueueOptions::idempotency_key` makes *enqueueing* safe to repeat; it does **not** make *processing* exactly-once. The crate documents this on its first line and the tests show the cases that produce duplicates (crash, lost lease).

### Table and states (`SCHEMA_SQL`, created by the explicit, idempotent `Queue::ensure_schema` — nothing creates tables implicitly, and `install` does not call it)
`steelwake_jobs(id, queue, payload jsonb, state ready|running|done|dead, attempts, max_attempts, run_at, lease_until, lease_token, idempotency_key, last_error, created_at, finished_at)`, a partial unique index on `(queue, idempotency_key)` and a partial polling index. A sequence `steelwake_job_tokens` supplies fencing tokens. Applications that prefer their own migrations can apply the same SQL.

### Claiming, leases and fencing
* **One statement claims**: `UPDATE … FROM (SELECT … FOR UPDATE SKIP LOCKED LIMIT n)`; concurrent workers neither wait for nor receive the same job. A job is claimable when `ready` and due, or `running` with an expired lease and attempts left.
* **All time comparisons use the database clock** (`now()`), so workers on different machines (or with skewed clocks) agree on expiry. Delays and lease lengths are passed as milliseconds and added to `now()` in SQL.
* **Fencing**: every claim gets a fresh `lease_token`. `extend`, `ack`, `fail` and `release` all carry the token in their `WHERE`; a worker whose lease was taken over (a "zombie") has its late result **discarded and logged**, the new owner's outcome stands. Pinned by `a_zombie_worker_that_finishes_late_is_fenced_off`.
* **Heartbeat**: while a handler runs the worker renews the lease every third of its length (`WorkerConfig::heartbeat`, default on). A failed renewal because of a database hiccup does not cancel the handler (the next beat may work); a renewal that finds the token gone (`false`) cancels the handler, because someone else owns the job now.
* **Exhausted attempts**: a `running` job whose lease expired at `attempts = max_attempts` is *not* run again; the next claim dead-letters it (`last_error = 'the lease expired after the last allowed attempt'`). A crash cannot exceed the attempt budget.

### Retry and dead letters
Handler results: `Ok` → `done`; `JobError::Retry` → `ready` after **full-jitter exponential backoff** (`backoff_delay`: uniform in `0..=min(max_backoff, base × 2^(attempt-1))`; the draw comes from `getrandom`); `RetryAfter(d)` → exactly `d`; `Fatal` → `dead` at once (a payload that does not deserialise through `Job::json` is Fatal); a **panic** is caught (`catch_unwind`) and treated as a retry with `last_error = 'the handler panicked'` (the panic text is not stored). `last_error` stores the handler's message **truncated to 500 characters** — applications that put secrets into error text store them; the queue does not redact. `Queue::requeue_dead` gives a dead letter a fresh attempt budget; `purge_finished` deletes old `done` rows.

### Idempotency keys
Unique per queue (not global). A key lives as long as its row: it **survives completion** (a late repeat of the enqueue is still a duplicate) until `purge_finished` removes the finished job. Dead letters keep their keys until requeued or removed by the operator. A key may be at most 200 bytes without control characters. `enqueue` returns `Enqueued { id, duplicate }`; 50 concurrent enqueues with one key produce one job (test).

### Graceful shutdown
`WorkerHandle::drain` stops claiming, waits up to `drain_deadline` for running handlers, then **cancels** the rest and **releases** their jobs (state `ready`, `run_at = now()`, and `attempts` is decremented because the interrupted attempt is not a failure), so another worker takes them at once instead of after the lease. `abort_without_cleanup` is a test hook that simulates a dead process (no ack, no release). `install` starts the workers at build and drains them (and stops the scheduler) in the app's shutdown, **before** the PostgreSQL pool closes (tested: the in-flight job's acknowledgement reaches the database).

### Scheduler and time zones
* Five-field cron (own parser, no dependency): lists, ranges, steps, month/weekday names, `0` and `7` = Sunday, the Vixie rule (**day-of-month OR day-of-week when both are restricted**). Errors are `SWK-E004` naming the field (`cron.minute`, …) and never echo the expression. No seconds, `@daily` macros, `?`, `L`, `W`, `#`.
* **An explicit IANA zone name is required** (`Schedule::timezone`); there is no default and no "local" zone. Unknown/empty names are `SWK-E004`.
* **DST policy ("compatible")**: a local time in a *gap* (spring forward) fires **once**, at the instant after the gap (02:30 on 2024-03-10 in New York → 03:30 EDT = 07:30Z); a local time in a *fold* (fall back) fires **once**, at its **first** occurrence (01:30 on 2024-11-03 → 05:30Z, not again at 06:30Z). A schedule meant to run in both repetitions of an hour (`0 * * * *`) therefore **loses the repeated hour**; use UTC for interval-style jobs. Fixtures pin New York, London, Istanbul (no DST), Lord Howe (30-minute DST), Kolkata (+05:30), leap day, month-end, and the dom/dow rule.
* **Idempotency across replicas**: every fire becomes a job with the key `schedule:<name>:<unix seconds>`, so any number of scheduler instances (replicas, restarts, overlapping windows) produce one job per fire time. `Scheduler::tick(from, to)` (`from` exclusive, `to` inclusive) is the deterministic core and is what the tests drive; `spawn` calls it once a second.
* **Missed fires**: `MissedPolicy::Skip` (default) ignores fire times from before the scheduler started; `CatchUpLatest { max_age }` enqueues only the **latest** missed fire of each schedule at start. One `tick` enqueues at most 1000 fires per schedule (a longer gap is cut off and logged), so an outage cannot flood the table.

### Limits and validation
Queue name `[a-z0-9_.-]{1,64}`; payload ≤ `max_payload_bytes` (default 256 KiB, `413`); `max_attempts` 1–100; delay ≤ 1 year; worker `concurrency` 1–256, `lease` 50 ms–1 day, `poll_interval` 10 ms–1 min, backoff base > 0 and ≤ max ≤ 1 day, `drain_deadline` ≤ 1 h. Invalid input is `400` (enqueue) or `SWK-E004` (configuration) and nothing reaches the table.

## Evidence (all against a real, disposable PostgreSQL 18)
Crash of a worker (job redelivered with `attempt = 2` only after the lease), exhausted-attempt crash (dead letter, handler never run), zombie fencing, heartbeat vs a lease five times shorter than the job, 200 jobs × 4 workers exactly once, **database crash** (`pg_ctl stop -m immediate` mid-job, restart with crash recovery: the job ends `done`, none lost/dead), graceful and forced drain, panic isolation, retries/dead letters/requeue, DST fixtures through the scheduler, replica idempotency, catch-up with two replicas, `install` + drain-before-pool-close.

## Consequences
* Workers **poll** (`poll_interval`); there is no `LISTEN/NOTIFY` wake-up, so latency is up to one interval and an idle queue costs one indexed query per interval per worker.
* The queue shares the application's PostgreSQL pool: heavy job traffic competes with request traffic for connections (size `max_connections` accordingly; each running job uses a connection only briefly for claim/renew/ack).
* A handler is cancelled only at its next `await` after a lost lease or a forced drain; CPU-bound or blocking handlers cannot be interrupted and may finish (and be fenced) after losing the lease.
* Time-zone data is bundled with `jiff-tzdb`, so a tz rule change needs a dependency update, not an OS update.
* **Not provided:** exactly-once processing, priorities, per-job timeouts other than the lease, rate limiting, unique-while-running semantics other than the idempotency key, cross-queue transactions, enqueueing inside the caller's database transaction (the job is inserted with the queue's own pool connection, so "enqueue iff my business transaction commits" is **not** guaranteed — the transactional-outbox pattern is the application's to build), a web UI, multi-database backends.
* Verified only with PostgreSQL 18 on macOS over loopback. `fsync=off`/`synchronous_commit=off` in the throwaway server mean the crash test waits for the WAL writer before it kills the server; durability of committed jobs across an OS crash is PostgreSQL's, not tested here.
