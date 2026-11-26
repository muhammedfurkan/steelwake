# ADR 0013 — PostgreSQL plugin (`steelwake-postgres`)

Status: accepted

## Decision
* **SQLx, not an ORM.** `sqlx` 0.8 with `runtime-tokio`, `postgres` and `migrate` only (no derive/macros, no `any`, no TLS). Values are always bound
  (`query("… $1").bind(x)`); the crate offers no API that formats SQL. A hostile-string test stores `x'); DROP TABLE …` as data.
* **Config** (`PostgresConfig`): `Secret<String>` URL (redacted in `Debug`/`Serialize`), `max_connections` 1–1000, `min_connections`, and **always bounded** timeouts
  (1 ms–1 h): acquire, connect, `statement_timeout` (set server-side per connection through the startup `options`, together with `idle_in_transaction_session_timeout`),
  idle, max lifetime; `application_name`; `auto_migrate`; `production`. `validate()` reports one `FieldIssue` per bad field under `SWK-E004` and never echoes the URL.
* **Lifecycle.** `install(app, config, migrations)` registers the config and a `Postgres` provider whose factory connects during `build` (fail fast: `SWK-E009`
  within `connect_timeout_ms`, message without host, database or password) and an `on_shutdown` hook that closes the pool (10 s deadline).
* **Errors** (`map_error`, `.db()`): no row → 404; `23505`/`23503` → 409; `23502`/`23514` → 422; `57014` → 504; pool timeout/closed, I/O, connection class, too many
  connections, admin shutdown, deadlock/serialization → 503 with `Retry-After`; everything else → 500 with the cause kept internal. `constraint_of` lets the app name the
  field (the example maps `users_email_key` to `email`). SQL text, constraint and table names never reach the body (tested).
* **Transactions.** `Postgres::transaction(|tx| Box::pin(async move { … }))`: commit on `Ok`, rollback on `Err`, on panic and when the future is dropped (cancelled request).
* **Migrations.** SQLx's migrator: SHA-384 checksum per applied migration, refusal of a changed (`ChecksumMismatch`) or missing migration, dirty-state detection, one
  transaction per migration, advisory lock for concurrent runs. `Migrations::embedded(&[(version, name, sql)])` (compiled in) or `from_dir`. `status()` is read-only (it
  does not create the bookkeeping table: a first version did, without the lock, and the concurrency test caught the race). **Never automatic in production**: `auto_migrate`
  with `production` is a validation error, and the example's `example-postgres-migrate up` refuses `STEELWAKE_ENV=production` without `--allow-production`.
* **Tests use a real, disposable server** (`steelwake_postgres::testing`, feature `testing`): `initdb` in a temp directory, random localhost TCP port (no Unix socket: the temp path can
  exceed the macOS 104-byte limit), trust auth, `fsync` off, stopped and deleted on drop; port races retry. If the PostgreSQL binaries are missing the tests **fail**, not skip.
  `STEELWAKE_PG_BIN_DIR` overrides discovery. No test uses a configured or remote URL.

## Consequences
* **TLS was added later.** This ADR describes the first version, whose connection was plaintext (fine on a trusted network or via a local proxy, not for a managed database over the internet). TLS (rustls) is covered by ADR 0016 and is then
  wired into this crate; until then this is documented in the crate docs and not advertised as production-ready for remote databases.
* The keyset pagination in the example needs an ordered unique key; offset pagination is not provided.
* `Migrations::up` reports versions that were pending when it started; with concurrent runners another process may have applied some of them.
* Only PostgreSQL is covered; SQLite/MySQL are later work.
