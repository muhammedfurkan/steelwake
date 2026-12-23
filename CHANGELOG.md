# Changelog

All notable changes are recorded here. Steelwake is a **0.x developer preview**: the API can change between minor versions.
The format follows [Keep a Changelog](https://keepachangelog.com/); verification evidence is in
`docs/verification-status.md`.

## Unreleased

### Added
- libFuzzer targets for the rate limiter and the revocation list (`fuzz/`), each compared with a simple model.
- `scripts/external-s3.sh`: conformance runs against Versity S3 Gateway and LocalStack, and `aws` and `r2` for Amazon S3 and Cloudflare R2 with your own bucket.

### Documentation
- `RevocationList::revoke_subject`: a token without an `iat` claim that expires more than 30 days after the revocation can be accepted again once a
  full list has forgotten the subject. Tokens from `JwtIssuer` always carry `iat`; make sure that any other issuer sets it. Found by the new fuzz target.

## 0.2.0 (2026-12-23)

Minor release: opt-in rate limits and token revocation in `steelwake-auth`. No public item was removed or changed. Still a developer
preview: no human or third-party security audit has taken place.

### Upgrading from 0.1
- Set every `steelwake*` dependency to `"0.2"`, all of them together: Cargo does not move from `0.1` to `0.2` on its own, and crates of the
  two versions do not work together. No code change is needed.
- `steelwake new` from this version creates projects that depend on `0.2`.

### Added
- `steelwake-auth`: `RateLimiter` with hooks per client address and per caller, and `check(key)` for any other key. Over the limit the
  answer is `429` `SWK-E160` with `Retry-After`. Opt-in, bounded in memory, counted per process (ADR 0032).
- `steelwake-auth`: token revocation with `install_with_revocations`, the `Revocations` trait and the in-process `RevocationList` (one token,
  or every token of a subject). `Principal::issued_at` holds the token's `iat`. Plain `install` is unchanged (ADR 0032).
- A page on versioning and stability, with what is missing before Steelwake is called production-ready. CI compares the public API of the
  published crates with their latest release.

### Fixed
- `steelwake-redis`: a connection attempt that runs into `connect_timeout_ms` now carries the timeout as the error's source.
- `steelwake-redis` tests: the intermittent TLS failures came from a connect timeout too short for loading the macOS trust store on a busy machine.
- Guide: it said that adapters make no network call at build time. PostgreSQL and Redis connect during `build`, on purpose. It also
  said that every adapter has `install(app, config)`; the arguments differ per adapter, and `steelwake-telemetry` has `Telemetry::install`.

## 0.1.3 (2026-12-17)

Patch release: dependency updates for security advisories and a yanked `serde`. Lockfile only; no API changes.

### Security
- Lockfile: `serde_json` 1.0.154 → 1.0.157 (RUSTSEC-2026-0649, -0650, -0659: `RawValue` validation skipped when deserialized
  from a `Map`, stack overflow on crafted input that bypassed the nesting limit, undefined behaviour on a non-ASCII key for a
  `bool`-keyed map) and `lettre` 0.11.24 → 0.11.26 (RUSTSEC-2026-0665 to -0669). `steelwake-email` sends over SMTP only and sets
  no custom header names, so the `FileTransport`, header-name and wasm advisories do not reach it; whether the SMTP command
  injection one can be reached through its address handling was not analysed. `cargo deny check` failed on both crates.

### Changed
- Lockfile: `serde`, `serde_core` and `serde_derive` 1.0.229 → 1.0.230; 1.0.229 was yanked after 0.1.2 was published, so
  `cargo install steelwake-cli --locked` warned about it. The `benchmarks/` and `fuzz/` lockfiles get the same updates (and the
  fuzz lockfile now records the workspace crates at their real version instead of 0.0.0).

## 0.1.2 (2026-12-04)

Patch release: a three-state type for `PATCH` bodies. Additive; no existing behaviour changes.

### Added
- `Patch<T>` (in `steelwake` and `steelwake::schema`): a body field that is `Absent` (key missing: keep the value), `Null` (clear it) or `Value`
  (replace it). `Option<T>` cannot express this, because serde reads a missing key and `null` as the same `None`, so a client that sent
  `null` to clear a field was silently ignored while the schema and the generated TypeScript type (`field?: T | null`) said `null` was accepted.
  The `Schema` derive marks a `Patch` field optional and nullable and `Validate` checks it only when it carries a value; a `Patch` field
  without `#[serde(default)]` is a compile error. See "PATCH: keep, clear or replace a field" in the schema guide.
- The CRUD example has a `PATCH /users/{id}` route (`updateUser`) with a nullable `nickname`; the SDK check (`scripts/verify-sdk.sh`) drives
  the three cases through the generated TypeScript client against a live server and checks what goes on the wire.

### Known limitations
- A plain `Option<T>` field in a `PATCH` body still treats `null` like a missing key, although its schema accepts `null`. Use `Patch<T>`.
- An `Option<T>` field of a response type is described as not required (and nullable) even though the server always writes the key.

## 0.1.1 (2026-12-04)

Patch release: a migration fix and crates.io documentation. No API changes.

### Changed
- crates.io pages: every published crate now ships its own `README.md` (the `steelwake` facade uses the repository README), a `documentation` link (docs.rs; the CLI links its guide page) and, where missing, `keywords` and `categories`. The 0.1.0 pages have no README because no crate directory contained one. A crates.io page only changes when a new version is published.

### Fixed
- `steelwake-postgres`: a failed migration no longer leaves the migration advisory lock held by a pooled connection (SQLx returns early without releasing it). The next `Migrations::up` used to wait for the statement timeout (30 s by default, a 504 in a request path) whenever the pool handed it a different connection. The lock is now released and the connection retired on failure.

## 0.1.0 (developer preview)

The first release. Experimental: read `SECURITY.md` in the repository for what has and has not been reviewed.

### Defaults and behaviour you will notice
These came out of the security review and are deliberate; each has a setting or a documented reason.
* **Time limits:** a request body must make progress within `body_read_timeout` (10 s, else `408` `SWK-E106`); HTTP/2 connections get a
  10 s first-stream deadline, a 5 min idle timeout and a 1 h maximum age; WebSocket sessions close after `max_lifetime_ms` (1 h);
  queue jobs time out after `job_timeout` (15 min); `/readyz` results are cached for `readiness_cache_ms` (1 s).
* **Per-peer realtime budget:** `max_per_peer` is 16. Behind a proxy every client shares one peer address unless trusted-proxy handling is configured.
* **Stricter validation:** wildcard captures reject `.` and `..` (`400`); `TrustedProxies` rejects a `/0` network; `Access::any_role([])` denies;
  catch-up `max_age` for schedules is at most 7 days; the `schedule:` idempotency prefix is reserved.
* **Credentials never travel in the clear by accident:** a Redis password over plain `redis://` to a non-loopback host and an OTLP bearer
  token over `http://` to a non-loopback host are refused unless you opt in (`allow_plaintext`); a production Postgres connection over the
  network needs `verify-full` (or `verify-ca` together with `ssl_root_cert`).
* **Login endpoints need external rate limiting;** the framework does not provide it.
* **`steelwake new`** now depends on the published crates by default (`--steelwake-path` is only for working on Steelwake itself).

### Added
* **Core:** routing, typed extractors, modules, providers and scopes, hooks, Tower layers, configuration, RFC 9457 errors with stable
  codes (`docs/errors.md`), limits and load shedding, TLS and HTTP/2, graceful shutdown, `steelwake-testing`.
* **Schemas and tooling:** `Schema` and `Validate` derives, OpenAPI 3.1 generation, TypeScript SDK generation, compatibility checks.
* **CLI and agents:** the `steelwake` command, a deterministic agent manifest, an MCP stdio server (read-only by default).
* **Adapters:** PostgreSQL, Redis, authentication (JWT, RBAC, passwords, CORS, CSRF, trusted proxies), realtime (WebSocket, SSE),
  telemetry, durable queue and scheduler, S3-compatible storage, SMTP email, OpenID Connect relying party.
* **Security:** threat model, raw-socket framing tests, property-based fuzz smoke tests, libFuzzer targets for the HTTP pipeline,
  JWT verification and storage keys (`fuzz/`, nightly only).
* **Documentation:** user guide, migration guides (Axum, Fastify, Fiber), architecture, feature matrix, verification status,
  decision records, a developer documentation site (Sphinx with the Read the Docs theme, English and Turkish, plus rustdoc, published with GitHub Pages).
* **Benchmarks:** a reproducible harness comparing Steelwake with Hyper, Axum, Actix Web, Fiber and Fastify, with raw results and charts.
* **Verification tooling:** a Linux gate in Docker (`scripts/linux/`) and opt-in suites against real services: S3 conformance
  (RustFS, SeaweedFS, Garage), OpenID Connect against Dex, and an SMTP check against a real provider (`scripts/external-*.sh`).

### Fixed
* Core, from the independent security review: streamed request bodies (larger than 32 KiB, or chunked) have an idle timeout (`body_read_timeout`, default 10 s, `408` `SWK-E106`) so a stalled upload no longer holds an
  in-flight slot until `handler_deadline`; HTTP/2 connections have a first-request deadline, an idle timeout and a maximum age (`http2_first_stream_timeout`, `http2_idle_timeout`, `http2_max_connection_age`; graceful `GOAWAY`);
  wildcard captures reject `.` and `..` segments, encoded or not (`SWK-E101`, ADR 0003); configuration rejects timeouts above 24 hours and connection or in-flight limits above `Semaphore::MAX_PERMITS` instead of panicking at
  startup or per connection; `Debug` output of requests, responses and errors prints `<redacted>` for `Authorization`, `Proxy-Authorization`, `Cookie` and `Set-Cookie` values and no longer prints raw head bytes;
  the `write_stall_timeout` documentation no longer suggests a throughput floor.
* MCP sandbox (`--allow-exec`): the process-group kill used `kill -KILL -<pgid>`, which procps-ng `kill` on Linux mis-parses for
  four-digit group ids and then signals every process of the user. It is now `kill -s KILL -- -<pgid>`, with a regression test.

### Changed
* Request headers are built on first access and the request-ID response header is written by the connection loop (ADR 0030): 0.1–0.5 µs less user CPU per request in
  thread-per-core mode on every route; thread-per-core Steelwake is 1.01–1.18× of the multi-threaded raw Hyper and ahead of Axum everywhere, still 0.92–1.01× of a bare thread-per-core Hyper
  on five routes (`benchmarks/results/2026-11-27-linux-epyc-5/`); not a promise.
* HTTP/1.1 connection loop (ADR 0029): a small loop on `httparse` serves the plain request itself (head, small body, buffered response) and hands everything
  else to Hyper unchanged, together with the bytes already read; a response only Hyper can write is written by Hyper with the handler having run once. On the CPU-pinned Linux VM,
  server-bound, Steelwake in thread-per-core mode is 1.05–1.28× of the multi-threaded raw Hyper (ahead on every route) and ahead of Axum on every route in both runtimes;
  it is still 2–5 % behind a bare thread-per-core Hyper on five routes (`benchmarks/results/2026-11-27-linux-epyc-4/`); not a promise. New dependencies: `httparse`, `httpdate` (already in the tree through Hyper).
* Renamed twice before any release: the first working title to Gunwale (ADR 0023), then Gunwale to Steelwake (ADR 0026): crates `steelwake-*`,
  binary `steelwake`, variables `STEELWAKE_*`, error-code prefixes `SWK*-`.
* Licensed under MIT (ADR 0024).
* Per-request hot path: shutdown signals are per connection and in-flight admission is an atomic counter
  (ADR 0022). On the macOS benchmark machine this moved Steelwake from 0.77–0.87× to 0.95–1.00× of raw
  Hyper and Axum (`benchmarks/results/`). On a CPU-pinned Linux VM it is at 0.69–0.87× of raw Hyper, so the 5 % overhead goal is not
  met there (see `benchmarks/results/2026-11-26-linux-epyc/`); not a promise.
* Request path (ADR 0027): a short path for requests that need no outer layer, route layer or request/send/response hook (the
  general pipeline is unchanged and is what the test client uses), a lazy HTTP/1 header-read timer, `writev(false)`, and
  an opt-in thread-per-core runtime, `App::listen_thread_per_core(port, workers)`. On the CPU-pinned Linux VM Steelwake moved from
  0.69–0.87× to 0.80–0.97× of raw Hyper (default runtime) and is at or ahead of Axum on most routes; it is **still behind raw
  Hyper and Actix**, and the 5 % overhead goal is not met (`benchmarks/results/2026-11-26-linux-epyc-2/`); not a promise.
* `steelwake-auth` no longer packages its test key pairs.

### Known issues and limitations
* Not published. The name has no trademark clearance; a desk review (ADR 0025) found same-name businesses and a RubyGems package, and the maintainer decision is open.
* The SQLite adapter is excluded from the workspace because of RUSTSEC-2026-0459 (ADR 0020).
* MySQL, SeaORM, GraphQL and gRPC adapters are not provided; there are no external AI adapters.
* Storage was verified against `rclone serve s3`, RustFS, SeaweedFS and Garage (not Amazon S3, R2 or MinIO); email against `mailpit` and one real SMTP
  provider (one message accepted over STARTTLS; inbox delivery not confirmed by the test); OpenID Connect against a protocol double and Dex's mock connector (no production provider).
* Verified on macOS arm64 and Linux aarch64. CI (GitHub Actions) ran green on Linux (container gate with PostgreSQL, Redis, rclone, mailpit), macOS and Windows on x86_64 for the commit that added ADR 0027; the Windows job needed a fix to the MCP sandbox environment first. Windows has only been exercised through that CI job (the crates that need no external service).
* No rate limiting, no token revocation, only short libFuzzer smoke runs, no independent security review.
* MSRV 1.85 is checked for the libraries (the CLI is excluded).
* Request path, second round (ADR 0028): errors are rendered in one pass (headers moved, body written into a reused buffer), the peer
  address and shutdown signals are put into a request's extensions on first access instead of on every request, and the boxed handler
  future is smaller. Thread-per-core user CPU per request fell by 6–25 % depending on the route; on the CPU-pinned Linux VM Steelwake in
  thread-per-core mode is ahead of Axum on every route of the server-bound run and level with or ahead of the multi-threaded raw Hyper on four of six routes, but
  **still behind a thread-per-core Hyper and Actix** (`benchmarks/results/2026-11-27-linux-epyc-3/`); not a promise. A different allocator
  (`mimalloc`) and fat LTO were measured and do not help.
* Quality: workspace lints for documentation and readability (`missing_errors_doc`, `missing_panics_doc`, `doc_markdown`, `too_many_lines`,
  `cognitive_complexity`, rustdoc lints) fail the gate and CI; long functions were split; `.githooks/` and `scripts/install-hooks.sh`
  provide a pre-commit (format, clippy, documentation checks) and pre-push (quick gate) hook.
