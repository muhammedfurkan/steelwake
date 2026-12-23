# Feature matrix

Status words: **verified** = exercised by automated tests that were run (see `docs/verification-status.md`); **partly** = some
paths verified, the gap is named; **not provided**. "Verified against" names the real thing the tests talked to. Everything was
run on **macOS (Apple M2 Pro, arm64) and, for the test gate, a Linux aarch64 Docker VM, over loopback only**; the CI workflows in `.github/` run on GitHub (Linux, macOS and Windows; the Windows job
covers only the crates that need no external service) and Windows was never run locally. MSRV 1.85 is checked with `cargo +1.85.0 check --workspace --lib --locked --exclude steelwake-cli` (the CLI is excluded
from the MSRV job). Versions 0.1.0 to 0.1.3 and 0.2.0 are published on crates.io and tagged (`v0.1.0` to `v0.1.3`, `v0.2.0`).

## Core (`steelwake`, `steelwake-core`)
| Capability | Status | Verified against / notes |
|---|---|---|
| Routing (static > param > wildcard, 404/405/HEAD/OPTIONS, malformed paths) | verified | in-process and real sockets; hostile path corpus + random paths |
| Typed handlers and extractors (`Path`, `Query`, `Body`, `Json`, `Service`, `State`, `Context`) | verified | |
| Request limits, timeouts, load shedding, sanitised errors (RFC 9457) | verified | declared and chunked bodies, 413/504/503, panics sanitised |
| HTTP/1.1 framing attacks | verified (behaviour pinned) | `wire_attacks.rs`; `hyper` tolerates `Transfer-Encoding: chunked, chunked` (docs/threat-model.md) |
| TLS and HTTP/2 (`tls` feature) | verified | rustls with `ring`; test CA fixtures; HTTP/2 stream/header limits configured; a rapid-reset (CVE-2023-44487 shape) test sends 5000 open-and-reset streams and expects GOAWAY and a server that still serves (`crates/steelwake/tests/tls.rs`) |
| Modules, scopes, providers, exports, cycle/missing-dependency detection before listen | verified | |
| Hooks and Tower layers (order, short circuit, observation once) | verified | |
| Graceful shutdown, rollback in reverse order, port release | verified | |
| Configuration (layered, strict, secrets redacted) | verified | |
| Schema derive, validation, OpenAPI 3.1, TypeScript SDK | verified | OpenAPI validated independently; SDK compiled with `tsc` and called against a sample, including a `PATCH` that keeps, clears and replaces a nullable field (`Patch<T>`) |
| Compatibility checks between OpenAPI versions | verified | |

## Tooling
| Capability | Status | Notes |
|---|---|---|
| CLI (`new`, `make module`, `routes`, `modules`, `check`, `doctor`, `generate`, `manifest`, `dev`, `build`, `test`) | verified | generated templates build; overwrite/traversal/symlink protections tested; `--format json` envelope and exit codes stable |
| Agent manifest | verified | deterministic, secret-free, stale flag; no resource initialisation |
| MCP server (stdio) | verified | read-only by default; `--allow-write` / `--allow-exec` opt-ins; traversal, symlink, cap and cancellation tests; handshake checked with a client script |
| Evaluation of the manifest/MCP server with coding agents against a baseline | **not run** | no number is claimed |

## Adapters
| Adapter | Status | Verified against | Known limits |
|---|---|---|---|
| `steelwake-postgres` (sqlx, rustls/ring) | verified | real disposable PostgreSQL 18 (also over TLS), migrations, transactions, crash/restart | pool is the sqlx pool; no ORM |
| `steelwake-redis` | verified | real disposable Redis (also over TLS), failure behaviour | cluster support only as far as `redis`' own |
| `steelwake-auth` (JWT, RBAC, passwords, CORS, CSRF, trusted proxies, rate limits, token revocation) | verified | adversarial tests (alg confusion, expiry, role denial, spoofed proxy headers, key floods, a failing revocation store) | rate limits and the built-in revocation list are per process and lost on restart; no OAuth server |
| `steelwake-oidc` (relying party, code flow + PKCE) | verified against a protocol double **and one real provider (Dex, mock connector)** | 24 tests + fuzz smoke + mutation checks; opt-in sign-in against Dex in Docker | no production provider (Google, Entra, Okta, Keycloak); no UserInfo/logout/JWE; see ADR 0020 |
| `steelwake-realtime` (WebSocket, SSE) | verified | real sockets: bounded queues, disconnect cleanup, TLS | |
| `steelwake-telemetry` (tracing, health, OTLP) | verified | real OTLP receiver; redaction tests | |
| `steelwake-queue` (PostgreSQL job queue + cron scheduler) | verified | real PostgreSQL 18 incl. a database crash mid-job | at-least-once only; polling; not part of the caller's transaction |
| `steelwake-storage` (S3-compatible) | verified against 6 implementations | `rclone serve s3` (SigV4 verified), fault-injecting proxy, TLS; opt-in conformance run against **RustFS, SeaweedFS, Garage and Versity S3 Gateway** in Docker, against **Cloudflare R2** (the real service, once), and the AWS emulator LocalStack (with two differences, ADR 0019) | no object was ever stored in Amazon S3: only its address, TLS and refusal of a wrong key were checked; MinIO **not** tested (it no longer publishes images); no listing/copy/conditional writes |
| `steelwake-email` (SMTP) | partly | `mailpit` incl. STARTTLS/implicit TLS; one real provider over STARTTLS (opt-in) | one real provider accepted one message (delivery unconfirmed); no delivery guarantee; duplicates possible on a lost final reply |
| `steelwake-sqlite` | **not in the workspace** | tested while a member (11 tests) | excluded because of RUSTSEC-2026-0459; maintainer decision: stays excluded (ADR 0020) |
| MySQL/MariaDB, SeaORM, GraphQL, gRPC | **not provided** | – | no server installed / MSRV above 1.85 (ADR 0020) |
| External AI/model adapters | **not provided** | – | project rule: no external AI services at runtime |

## Platform and toolchain
| | Status |
|---|---|
| macOS arm64, Rust 1.99.1 | verified (everything above) |
| MSRV 1.85 | library check only (`--lib`, CLI excluded) |
| Linux aarch64 (Docker) | all gate steps PASS, 534 tests passed (after fixing a process-group kill defect in the MCP sandbox) |
| Linux x86_64 (Ubuntu 26.04 server) | all gate steps PASS, 701 tests passed, 4 ignored (2026-12-23) |
| Windows | **CI only** (a Windows CI job runs the crates that need no external service; never run locally). Known gap by construction: the MCP `--allow-exec` sandbox kills the whole process group only on Unix (`#[cfg(unix)]`); on Windows a cancelled or timed-out command kills `cargo` but not necessarily the test binary it started |
| Minimal-feature builds | verified (`cargo test -p steelwake --no-default-features`, core minimal) |
