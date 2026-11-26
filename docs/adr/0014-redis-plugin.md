# ADR 0014 — Redis plugin (`steelwake-redis`)

Status: accepted

## Decision
* **`redis` 1.2 (redis-rs), `tokio-comp` + `connection-manager` only.** No TLS, no cluster, no RESP3 push yet. The shared connection is a `ConnectionManager`
  (one multiplexed connection that reconnects by itself with bounded exponential backoff: `reconnect_retries` 0–20, `reconnect_min_delay_ms`..`reconnect_max_delay_ms`).
* **The failure policy has no default.** `RedisConfig.failure_policy` is `fail_open` or `fail_closed` and must be written down (a missing key is a deserialisation error that names the field).
  `get`/`set`/`delete`/`ttl`/`get_or_set` follow it: fail-open turns a Redis failure into a miss / skipped write (logged at `warn` with the failure kind, never the URL);
  fail-closed returns `504` for a timeout and `503` + `Retry-After` when Redis is unavailable (I/O, refused, dropped, `LOADING`, `TRYAGAIN`, `CLUSTERDOWN`, `MASTERDOWN`, `BUSY`), `500` (cause hidden) otherwise.
  Caller mistakes (bad key, bad TTL, oversize value) are `400` under both policies. `ping` and `clear_namespace` always report failures: a health check must not lie.
* **Every call is bounded** by `operation_timeout_ms` (default 500 ms, 1 ms–1 h), also while the manager is reconnecting (outer `tokio::time::timeout` plus the client's own response timeout).
* **Namespaces.** Keys are stored as `<namespace>:<key>`. A namespace is `[A-Za-z0-9_.-]{1,64}`: no `:` and no glob characters, so `SCAN MATCH <ns>:*` can never match another namespace
  (`alpha:*` does not match `alphabet:`, `alpha-2:`, `Alpha:` or a bare `alpha`; tested). Keys are 1–512 bytes without control characters and are never interpreted as patterns.
  `clear_namespace` uses `SCAN` + `UNLINK` in batches of 500 (never `KEYS`/`FLUSHALL`) with a round cap.
* **TTL is mandatory.** Writes are `SET key value PX <ms>` with 1 ms–30 days; there is no API to store without expiry. `default_ttl_ms` backs `set_default`. A value larger than `max_value_bytes` (default 1 MiB) is refused.
* **Safe miss semantics.** A cached value that no longer deserialises (type changed between deployments) is a miss and is deleted. `get_or_set` never lets a broken cache hide the loader (fail-open returns the loader's value),
  returns the loader's own error unchanged and caches nothing on it. No stampede protection yet (documented).
* **No blocking command on the shared connection.** The handle exposes no raw commands at all; `Redis::dedicated()` opens a separate connection (no response timeout) for `BLPOP`/pub-sub, closed when dropped.
* **Lifecycle.** `install(app, config)` registers the config and a `Redis` provider that connects during `build` (fail fast `SWK-E009` within `connect_timeout_ms`, message without host or password) and an
  `on_shutdown` hook calling `close()`, which drops the manager so the server-side connection goes away; later calls fail like an outage (`503`) instead of hanging.
* **Tests use a real, disposable server** (`steelwake_redis::testing::TestRedis`, feature `testing`): `redis-server` on a random `127.0.0.1` port, no persistence, temp dir, killed on drop; `stop()`/`restart()` on the same port simulate an
  outage. Missing binary = test **failure**, not skip. `STEELWAKE_REDIS_BIN` overrides discovery. A stalled server is produced with `CLIENT PAUSE ... ALL`.
* **Dependency licence.** `redis` pulls in `xxhash-rust` (BSL-1.0, Boost; permissive, OSI-approved). Added to the `deny.toml` allow-list with that reason; `cargo deny check` is ok.

## Consequences
* **No TLS (`rediss://`).** Plaintext only (validation rejects other schemes), like Postgres in this first version (TLS: ADR 0016).
* One shared connection means a very large value (up to `max_value_bytes`) delays other calls on it for its transfer time; this is the usual multiplexing trade-off.
* Fail-open hides a dead cache from callers; operators must watch the `steelwake_redis` `warn` logs (metrics: ADR 0017) and `ping` in readiness checks.
* Data is lost on a Redis restart without persistence; this crate is a cache, not storage. Queues/locks built on Redis (ADR 0018) need their own semantics.
