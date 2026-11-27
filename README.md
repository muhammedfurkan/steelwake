# Steelwake

**Simple by design. Powerful by Rust.**

A backend framework for Rust on [Hyper](https://hyper.rs), [Tokio](https://tokio.rs) and [Tower](https://github.com/tower-rs/tower).
Typed handlers, modules with scoped dependency injection, request validation, OpenAPI 3.1 and a TypeScript SDK generated from your
routes, stable machine-readable error codes, and a manifest and MCP server that let coding agents inspect your project without
running it.

![license: MIT](https://img.shields.io/badge/license-MIT-blue.svg)
![MSRV: 1.85](https://img.shields.io/badge/MSRV-1.85-orange.svg)
![status: release candidate](https://img.shields.io/badge/status-release%20candidate-yellow.svg)

> **Status: release candidate under evaluation. Not released, not published, not production-ready.**
> Nothing is on crates.io, the name has no trademark clearance, and there has been no independent security review.
> What was verified, on which platform and against which real service, is listed in [Verification](#verification).

## Highlights

* **Explicit by design.** Routes, modules, providers and hooks are declared, validated at `build` and frozen before the first
  request: no reflection, no global service locator, no hidden network calls. A missing dependency or a duplicate route fails at
  startup, not in production.
* **Typed handlers.** Plain `async fn`s with extractors (`Path`, `Query`, `Body`, `Json`, `Service`, `Context`).
* **Modules and scoped services.** A provider is visible to its module and children; siblings only see what a module exports.
* **Validation and OpenAPI.** `#[derive(Schema, Validate)]` drives request validation, an OpenAPI 3.1 document and a generated
  TypeScript client from the same declarations.
* **Errors you can program against.** RFC 9457 `application/problem+json` with a stable code (`SWK-E150`), a request id and
  field-level issues. Codes are documented in the [error reference](docs/errors.md) and never renumbered.
* **Secure, bounded defaults.** Body and header limits, timeouts, load shedding with `Retry-After`, sanitised 5xx responses,
  HTTP/2 and TLS (rustls with `ring`), authentication that **denies by default** routes without an access rule.
* **Adapters, opt-in.** PostgreSQL, Redis, JWT/RBAC, WebSocket and SSE, telemetry, a durable job queue, S3-compatible storage,
  SMTP and OpenID Connect. The core depends on none of them.
* **Agent-ready tooling.** `steelwake manifest` produces a deterministic, secret-free description of the app; `steelwake mcp serve`
  exposes it over the Model Context Protocol, read-only unless you opt in.
* **Safe Rust.** `unsafe_code = "forbid"` in every first-party crate; MSRV 1.85 for the libraries.

## Quick start

Steelwake is not published yet, so build the command-line tool from a checkout:

```bash
git clone <this repository> steelwake && cd steelwake
cargo install --path crates/steelwake-cli --locked     # installs the `steelwake` binary

steelwake new my-api --template minimal --steelwake-path "$PWD"
cd my-api && cargo run
```

```bash
curl http://127.0.0.1:3000/
# Hello World
```

`--template modular` scaffolds a layout with one module per feature (`steelwake make module billing` adds another).

## Examples

All snippets below are compiled as documentation tests (`cargo test --doc -p steelwake`); the complete programs live in
[`examples/`](examples/).

### Hello world

```rust,no_run
use steelwake::prelude::*;

#[tokio::main]
async fn main() -> Result<()> {
    let mut app = App::new();
    app.get("/", || async { "Hello World" })?;
    app.get("/users/{id}", get_user)?;
    app.listen(3000).await
}

async fn get_user(ctx: Context) -> Result<Response> {
    let id = ctx.param::<u64>("id")?;
    Response::json(&serde_json::json!({ "id": id }))
}
```

### Typed API with validation and a stable error format

```rust,no_run
use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use steelwake::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize, Schema)]
struct User {
    id: u64,
    name: String,
    email: String,
}

#[derive(Deserialize, Schema, Validate)]
#[serde(deny_unknown_fields)]
struct NewUser {
    #[validate(length(min = 1, max = 100))]
    name: String,
    #[validate(email, length(max = 254))]
    email: String,
}

#[derive(Default)]
struct Users(Mutex<BTreeMap<u64, User>>);

async fn create(
    Service(users): Service<Users>,
    ValidatedBody(input): ValidatedBody<NewUser>,
) -> Result<(StatusCode, Json<User>)> {
    let mut map = users.0.lock().unwrap_or_else(PoisonError::into_inner);
    if map.values().any(|u| u.email == input.email) {
        return Err(AppError::conflict("A user with this email already exists."));
    }
    let id = map.len() as u64 + 1;
    let user = User { id, name: input.name, email: input.email };
    map.insert(id, user.clone());
    Ok((StatusCode::CREATED, Json(user)))
}

async fn fetch(Service(users): Service<Users>, Path(id): Path<u64>) -> Result<Json<User>> {
    let map = users.0.lock().unwrap_or_else(PoisonError::into_inner);
    map.get(&id).cloned().map(Json).ok_or_else(|| AppError::not_found("User not found."))
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut app = App::new();
    app.provide(Users::default())?;
    app.post("/users", create)?;
    app.get("/users/{id}", fetch)?;
    app.listen(3000).await
}
```

An invalid request body is answered with `422` and a body you can parse:

```text
POST /users   {"name": "", "email": "not-an-email"}

HTTP/1.1 422 Unprocessable Entity
content-type: application/problem+json
x-request-id: c16244a56bf6e6d388d9877eefa71052

{
  "code": "SWK-E150",
  "detail": "The request body failed validation.",
  "errors": [
    { "code": "length", "message": "must be between 1 and 100 characters", "path": "name" },
    { "code": "email",  "message": "must be a valid email address",         "path": "email" }
  ],
  "instance": "urn:steelwake:request:c16244a56bf6e6d388d9877eefa71052",
  "request_id": "c16244a56bf6e6d388d9877eefa71052",
  "status": 422,
  "title": "Unprocessable content",
  "type": "urn:steelwake:error:SWK-E150"
}
```

The complete version with `PUT`, `DELETE`, pagination and OpenAPI route documentation is [`examples/crud`](examples/crud).

### Modules, scoped services and hooks

```rust,no_run
use std::sync::Arc;

use steelwake::prelude::*;

struct Config {
    greeting: &'static str,
}

struct Greeter {
    config: Arc<Config>,
}

async fn greet(Service(greeter): Service<Greeter>) -> String {
    greeter.config.greeting.to_owned()
}

/// Everything under /admin needs a header; the hook runs before any handler of the module.
fn admin_module(token: &'static str) -> Module {
    Module::new("admin")
        .prefix("/admin")
        .on_request(move |req: HookRequest| {
            let allowed = req.headers().get("x-admin-token").and_then(|v| v.to_str().ok()) == Some(token);
            std::future::ready(if allowed {
                req.proceed()
            } else {
                Err(AppError::forbidden("Admin token required."))
            })
        })
        .get("/stats", || async { "ok" })
}

#[tokio::main]
async fn main() -> Result<()> {
    // The factory's argument types are its dependencies: a missing one is reported by `build`, before the server listens.
    let greetings = Module::new("greetings")
        .prefix("/greetings")
        .provide(Config { greeting: "hello" })
        .provide_with(|config: Arc<Config>| async move { Ok(Greeter { config }) })
        .get("/", greet);

    let mut app = App::new();
    app.register(greetings)?;
    app.register(admin_module("s3cret"))?;
    app.listen(3000).await
}
```

[`examples/modular`](examples/modular) shows a `users` module that keeps its store private and exports only a narrow service,
a sibling `admin` module that can use that service but never the store, and a plugin that counts requests.

### Testing without a socket

`steelwake-testing` calls the same Tower service the server uses, so an in-process test and a real request behave identically:

```rust
use steelwake::prelude::*;
use steelwake_testing::TestClient;

#[tokio::main]
async fn main() -> Result<()> {
    let mut app = App::new();
    app.get("/", || async { "Hello World" })?;

    let client = TestClient::new(&app.build().await?);
    let response = client.get("/").send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.text(), "Hello World");
    Ok(())
}
```

## Command-line tool

| Command | What it does |
|---|---|
| `steelwake new NAME [--template minimal\|modular]` | Create a project; never overwrites files without `--force`, never follows symlinks. |
| `steelwake make module NAME` | Add a module and register it in the marked block of `src/modules/mod.rs`. |
| `steelwake routes`, `modules`, `check` | Inspect and validate the declared app **without starting it**. |
| `steelwake doctor` | Check the toolchain, the project and its configuration. |
| `steelwake generate openapi\|typescript` | OpenAPI 3.1 document or TypeScript client. |
| `steelwake manifest generate\|check\|show` | Deterministic, secret-free description of the app for tools and agents. |
| `steelwake mcp serve` | Model Context Protocol server over stdio; read-only unless `--allow-write` / `--allow-exec`. |
| `steelwake dev`, `build`, `test` | Rebuild on change and `cargo` wrappers. |

Every command accepts `--format json` (a stable envelope and exit codes), `--quiet`, `--dry-run` and `--project DIR`.

## Crates

| Crate | Purpose |
|---|---|
| `steelwake` | Facade and prelude (`server` and `tls` features). |
| `steelwake-core` | App, router, extractors, errors, modules, hooks, configuration, OpenAPI, manifest. |
| `steelwake-macros` | `Schema` and `Validate` derives. |
| `steelwake-cli` | The `steelwake` command. |
| `steelwake-testing` | In-process test client and a real-socket test server. |
| `steelwake-postgres` / `steelwake-redis` | PostgreSQL (sqlx) and Redis adapters with pools, readiness checks and TLS. |
| `steelwake-auth` | JWT, RBAC, passwords, CORS, CSRF, trusted proxies. |
| `steelwake-realtime` | WebSocket and Server-Sent Events with bounded queues. |
| `steelwake-telemetry` | Tracing spans, health endpoints, OTLP export. |
| `steelwake-queue` | Durable PostgreSQL job queue and cron scheduler. |
| `steelwake-storage` / `steelwake-email` / `steelwake-oidc` | S3-compatible storage, SMTP, OpenID Connect relying party. |

An SQLite adapter exists in `plugins/steelwake-sqlite` but is excluded from the workspace because of an open advisory in its bundled
SQLite ([RUSTSEC-2026-0459](https://rustsec.org/advisories/RUSTSEC-2026-0459), [ADR 0020](docs/adr/0020-optional-adapters.md)).

## Benchmarks

### Full Linux field

Seven implementations competed on all six routes in five repetitions on the same EPYC-Rome VM. Steelwake finished strictly ahead of every rival in **22/30 races**. Each race ran one fresh process per participant in a seeded shuffled order. The servers shared the same two-vCPU allocation, and the load generator used six separate vCPUs and 96 keep-alive connections. Fastify used one Node process. The Rust servers used two workers and Fiber used `GOMAXPROCS=2`.

| Route | Steelwake req/s | Fastest rival (median req/s) | Difference | First-place finishes | Ranks across repetitions |
|---|---:|---|---:|---:|---|
| GET / | 177,858 | Actix Web (162,812) | +9.2% | 4/5 | 1 · 1 · 1 · 1 · 3 |
| GET /json | 166,385 | Hyper TPC (168,288) | -1.1% | 2/5 | 2 · 1 · 2 · 1 · 2 |
| GET /users/42?verbose=true | 174,288 | Hyper TPC (166,440) | +4.7% | 5/5 | 1 · 1 · 1 · 1 · 1 |
| POST /items (201) | 165,771 | Hyper TPC (147,390) | +12.5% | 5/5 | 1 · 1 · 1 · 1 · 1 |
| POST /items (422) | 158,555 | Hyper TPC (161,036) | -1.5% | 2/5 | 2 · 2 · 2 · 1 · 1 |
| GET /nope (404) | 185,338 | Hyper TPC (170,029) | +9.0% | 4/5 | 1 · 1 · 2 · 1 · 1 |

The rival column compares medians. Ranks and first-place counts use individual repetitions. [All framework rates, race winners, latencies and raw measurements](benchmarks/results/2026-11-27-linux-epyc-9/field/results.md).

![Throughput margin over the fastest rival in each race](benchmarks/results/2026-11-27-linux-epyc-9/field/races.svg)

### Latest Linux comparison with thread-per-core Hyper

Steelwake led Hyper in **21 of 30 paired throughput measurements** on the shared EPYC-Rome VM.
Each server used two workers on vCPUs 8–9. The load generator used six threads on vCPUs 10–15 and 96 persistent HTTP/1.1 connections.
Each pair used fresh release processes, one second of warm-up and four measured seconds. Server order alternated.
The table shows medians of five runs and the number of repetitions in which Steelwake was faster.

| Route | Steelwake req/s | Hyper req/s | Median difference | Paired wins | Worst pair |
|---|---:|---:|---:|---:|---:|
| GET / | 173,269 | 163,367 | +6.1% | 4/5 | -3.6% |
| GET /json | 165,086 | 169,814 | -2.8% | 1/5 | -6.1% |
| GET /users/42?verbose=true | 165,403 | 162,635 | +1.7% | 3/5 | -6.3% |
| POST /items · 201 | 159,822 | 137,462 | +16.3% | 5/5 | +11.1% |
| POST /items · 422 | 162,112 | 159,634 | +1.6% | 3/5 | -5.2% |
| GET /nope · 404 | 184,111 | 169,423 | +8.7% | 5/5 | +3.8% |

![Paired throughput differences for all six routes](benchmarks/results/2026-11-27-linux-epyc-9/paired.svg)

Hyper serves pre-encoded JSON on the JSON GET route and empty error bodies. Steelwake serializes its JSON response and emits problem documents with request IDs.
[Raw measurements, candidate results and methodology](benchmarks/results/2026-11-27-linux-epyc-9/results.md).

### Earlier cross-framework measurements

A closed-loop HTTP benchmark of the same six routes on Steelwake, raw Hyper, Axum, Actix Web, Fiber (Go) and Fastify (Node), release
builds, 4 server workers, 64 keep-alive connections, median of 5 runs of 8 s, loopback. First on macOS (Apple M2 Pro, not pinned), then on Linux.

![Requests per second by route and framework](benchmarks/results/2026-11-26-run2/throughput.svg)

| Framework | `GET /` | `GET /json` | `GET /users/42?verbose=true` | `POST /items` (valid) | `POST /items` (422) | `GET /nope` (404) | Peak RSS | Start-up |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Hyper (hand-routed) | 184.1k | 183.8k | 183.5k | 183.8k | 183.7k | 183.9k | 4 MiB | 17 ms |
| Axum 0.8 | 184.6k | 184.6k | 184.6k | 183.9k | 183.1k | 183.8k | 6 MiB | 25 ms |
| **Steelwake** | **182.9k** | **181.8k** | **182.8k** | **181.6k** | **173.8k** | **180.1k** | 5–6 MiB | 24 ms |
| Fiber 2.52 (Go) | 179.5k | 179.2k | 179.7k | 179.3k | 180.3k | 180.2k | 13–18 MiB | 52 ms |
| Actix Web 4.20 | 170.0k | 172.2k | 172.2k | 173.4k | 173.0k | 170.6k | 5 MiB | 24 ms |
| Fastify 5.12 (Node) | 90.1k | 89.2k | 86.5k | 74.3k | 63.8k | 92.6k | 76–96 MiB | 382 ms |

Requests per second, higher is better. On this macOS machine Steelwake lands at 0.95 to 1.00 times raw Hyper and Axum on these routes, with p99 latency between
0.56 and 0.67 ms against 0.49 to 0.51 ms for Hyper. Full tables with ranges, p50/p95/p99 and memory are in
[`benchmarks/results/2026-11-26-run2/results.md`](benchmarks/results/2026-11-26-run2/results.md).

**Read before quoting these numbers.** One machine with other applications running; server and load generator share it. The fastest
servers are capped by the load generator (Hyper and Axum reach about 184k req/s with this one and do not rise with more
threads), so a remaining gap may be larger than shown. The handlers are trivial, the load is closed-loop (coordinated omission),
there is no TLS and no network. Nothing here is a promise or a claim about your workload. Method, limits and the reproduction
commands are in [`benchmarks/README.md`](benchmarks/README.md); raw data is kept next to each result, and
[ADR 0022](docs/adr/0022-hot-path-contention.md) explains the one performance change made after the first run (0.77–0.87× before it).

### Linux

The same harness on a Linux virtual machine (AMD EPYC-Rome, KVM, 16 vCPUs shared with other services, Ubuntu 24.04): server on 4 pinned
vCPUs, load generator on 4 others, median of 5 runs of 8 s.

![Requests per second by route and framework on Linux](benchmarks/results/2026-11-26-linux-epyc/throughput.svg)

| Framework | `GET /` | `GET /json` | `GET /users/42?verbose=true` | `POST /items` (valid) | `POST /items` (422) | `GET /nope` (404) | Peak RSS | Start-up |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Hyper (hand-routed) | 187.9k | 194.1k | 191.8k | 176.8k | 187.6k | 188.2k | 4–5 MiB | 8 ms |
| Axum 0.8 | 180.6k | 180.9k | 175.6k | 173.1k | 178.0k | 188.9k | 5–7 MiB | 8 ms |
| **Steelwake** | **163.2k** | **155.8k** | **160.2k** | **148.7k** | **130.1k** | **142.5k** | 5–6 MiB | 8 ms |
| Fiber 2.52 (Go) | 183.2k | 177.3k | 168.9k | 154.6k | 169.8k | 181.3k | 8–15 MiB | 8 ms |
| Actix Web 4.20 | 178.3k | 185.3k | 183.1k | 173.7k | 186.3k | 187.1k | 5 MiB | 8 ms |
| Fastify 5.12 (Node) | 23.5k | 22.4k | 19.9k | 15.4k | 12.8k | 27.5k | 94–109 MiB | 254 ms |

Here Steelwake is at **0.69 to 0.87 times raw Hyper** (0.73 to 0.91 times Axum), so the design goal of at most 5 % overhead is **not met
on this machine**. The macOS run above was capped by the load generator and hid the gap. The slowest routes are the error paths (422:
0.69×, 404: 0.76×). This was the starting point for [ADR 0027](docs/adr/0027-request-path-performance.md); the results after it follow below. The machine is shared with other
services, so treat the numbers as indicative. Data: [`benchmarks/results/2026-11-26-linux-epyc/`](benchmarks/results/2026-11-26-linux-epyc/results.md).

#### After the request-path work (ADR 0027)

Same VM, same protocol, after the changes in [ADR 0027](docs/adr/0027-request-path-performance.md): a short path for the common request, a lazy header timer and an opt-in
thread-per-core runtime (`App::listen_thread_per_core`). Two setups, each the median of 5 runs of 8 s, quotient to raw Hyper on the
default multi-threaded runtime. Rows marked thread-per-core run on the same layout (one single-threaded runtime per worker).

![Requests per second by route and framework on Linux, after ADR 0027](benchmarks/results/2026-11-26-linux-epyc-2/standard/throughput.svg)

*Standard setup* (4 server workers on 4 pinned vCPUs, load generator on 4 others, 64 connections). The load generator is the limit here
(about 180–190k req/s), so differences of a few percent are noise:

| Server | `GET /` | `GET /json` | `GET /users/42?verbose=true` | `POST /items` (valid) | `POST /items` (422) | `GET /nope` (404) |
|---|---:|---:|---:|---:|---:|---:|
| Hyper (hand-routed) | 1.00× | 1.00× | 1.00× | 1.00× | 1.00× | 1.00× |
| Hyper, thread-per-core | 1.00× | 0.96× | 0.96× | 1.02× | 0.94× | 0.99× |
| Axum 0.8 | 1.02× | 0.96× | 0.91× | 0.96× | 0.94× | 0.98× |
| Actix Web 4.20 | 1.01× | 0.95× | 0.94× | 0.99× | 1.02× | 0.97× |
| **Steelwake** | 0.97× | 0.93× | 0.92× | 0.94× | 0.80× | 0.90× |
| **Steelwake, thread-per-core** | 0.97× | 0.98× | 0.92× | 0.99× | 0.94× | 0.96× |

*Server-bound setup* (2 server workers on 2 pinned vCPUs, load generator with 6 threads on 6 others, 96 connections), where the server,
not the load generator, is the limit:

| Server | `GET /` | `GET /json` | `GET /users/42?verbose=true` | `POST /items` (valid) | `POST /items` (422) | `GET /nope` (404) |
|---|---:|---:|---:|---:|---:|---:|
| Hyper (hand-routed) | 1.00× | 1.00× | 1.00× | 1.00× | 1.00× | 1.00× |
| Hyper, thread-per-core | 1.10× | 1.12× | 1.10× | 1.18× | 1.09× | 1.11× |
| Axum 0.8 | 0.86× | 0.75× | 0.75× | 0.90× | 0.82× | 0.85× |
| Actix Web 4.20 | 1.08× | 1.03× | 0.92× | 1.10× | 0.96× | 1.06× |
| **Steelwake** | 0.84× | 0.82× | 0.81× | 0.92× | 0.70× | 0.79× |
| **Steelwake, thread-per-core** | 0.97× | 0.97× | 0.98× | 1.05× | 0.82× | 0.92× |

Steelwake went from 0.69–0.87× to 0.80–0.97× of raw Hyper in the default runtime (standard setup) and, in the server-bound setup, passes
Axum on four routes in the default runtime and on five in thread-per-core mode. **The goal of at most 5 % overhead against raw Hyper, and of
beating Hyper and Actix, is not met**: in the server-bound setup Steelwake is at 0.70–0.92× of Hyper by default and 0.82–1.05× in
thread-per-core mode, while a bare thread-per-core Hyper reaches 1.09–1.18× and Actix 0.92–1.10×. The gap to bare thread-per-core Hyper is
about 1.3 µs of user CPU per request (about 3.6–4.1 µs against about 2.1 µs; Actix about 2.7 µs), spread over many small items. The
`422` route is the weakest in the default runtime (0.80× and 0.70×) and has not been isolated further. Kernel time (about 9–12 µs per
request) is the same for every server and dominates, so the differences above are a few percent of the total.
Data and environment: [`benchmarks/results/2026-11-26-linux-epyc-2/`](benchmarks/results/2026-11-26-linux-epyc-2/standard/results.md) (`standard/`, `server-bound/`).

#### After the second round (ADR 0028)

Same VM, same protocol, after [ADR 0028](docs/adr/0028-error-path-and-connection-state.md): one-pass error rendering, connection state built on first access and a smaller handler
future. Median of 5 runs of 8 s, quotient to raw Hyper on the default multi-threaded runtime; thread-per-core rows use one single-threaded runtime
per worker.

![Requests per second by route and framework on Linux, after ADR 0028](benchmarks/results/2026-11-27-linux-epyc-3/standard/throughput.svg)

*Standard setup* (4 server workers on 4 pinned vCPUs, 64 connections). The load generator is the limit (about 190k req/s), so differences of a
few percent are noise:

| Server | `GET /` | `GET /json` | `GET /users/42?verbose=true` | `POST /items` (valid) | `POST /items` (422) | `GET /nope` (404) |
|---|---:|---:|---:|---:|---:|---:|
| Hyper (hand-routed) | 1.00× | 1.00× | 1.00× | 1.00× | 1.00× | 1.00× |
| Hyper, thread-per-core | 0.97× | 0.95× | 1.00× | 0.99× | 0.96× | 0.98× |
| Axum 0.8 | 0.97× | 0.95× | 0.94× | 0.96× | 0.95× | 0.98× |
| Actix Web 4.20 | 0.99× | 0.98× | 0.99× | 1.01× | 1.01× | 0.99× |
| **Steelwake** | 0.99× | 0.94× | 0.97× | 0.97× | 0.91× | 0.96× |
| **Steelwake, thread-per-core** | 0.98× | 0.99× | 0.97× | 1.01× | 0.98× | 0.93× |

*Server-bound setup* (2 server workers on 2 pinned vCPUs, load generator with 6 threads on 6 others, 96 connections):

| Server | `GET /` | `GET /json` | `GET /users/42?verbose=true` | `POST /items` (valid) | `POST /items` (422) | `GET /nope` (404) |
|---|---:|---:|---:|---:|---:|---:|
| Hyper (hand-routed) | 1.00× | 1.00× | 1.00× | 1.00× | 1.00× | 1.00× |
| Hyper, thread-per-core | 1.09× | 1.13× | 1.16× | 1.16× | 1.11× | 1.17× |
| Axum 0.8 | 0.84× | 0.82× | 0.81× | 0.90× | 0.84× | 0.97× |
| Actix Web 4.20 | 1.05× | 1.01× | 0.97× | 1.09× | 1.04× | 1.12× |
| **Steelwake** | 0.94× | 0.86× | 0.83× | 0.93× | 0.79× | 0.95× |
| **Steelwake, thread-per-core** | 1.01× | 0.98× | 1.02× | 1.11× | 0.92× | 1.07× |

Compared with ADR 0027, in the server-bound setup Steelwake went from 0.70–0.92× to **0.79–0.95×** of raw Hyper by default and from
0.82–1.05× to **0.92–1.11×** in thread-per-core mode. In thread-per-core mode it is ahead of Axum on every route (1.09–1.26×), level with or ahead of
the multi-threaded raw Hyper on four of six routes, and within 0.88–1.05× of Actix. **The goal of at most 5 % overhead against raw Hyper, and of
beating Hyper and Actix, is still not met**: a bare thread-per-core Hyper is at 1.09–1.17× of the multi-threaded one and Steelwake in the same
layout is at 0.83–0.96× of it; the default runtime is at 0.79–0.95× of Hyper. The `422` route is the weakest (0.79× and 0.92×); part of that is
behaviour, not inefficiency: Steelwake returns an RFC 9457 problem document with the request ID, the other applications an empty body. Kernel
time (about 9–10 µs per request) is identical for every server; the remaining difference is about 4 000 user-space instructions per request
(ADR 0028). Data and environment: `benchmarks/results/2026-11-27-linux-epyc-3/` (`standard/`, `server-bound/`).

#### After the HTTP/1 connection loop (ADR 0029)

Same VM, same protocol, after [ADR 0029](docs/adr/0029-http1-connection-loop.md): a small HTTP/1.1 connection loop on `httparse` serves the plain request itself and
hands everything else to Hyper. Median of 5 runs of 8 s, quotient to raw Hyper on the default multi-threaded runtime.

![Requests per second by route and framework on Linux, after ADR 0029](benchmarks/results/2026-11-27-linux-epyc-4/standard/throughput.svg)

*Standard setup* (4 server workers on 4 pinned vCPUs, 64 connections). The load generator is the limit (about 190k req/s), so every difference here is
within noise:

| Server | `GET /` | `GET /json` | `GET /users/42?verbose=true` | `POST /items` (valid) | `POST /items` (422) | `GET /nope` (404) |
|---|---:|---:|---:|---:|---:|---:|
| Hyper (hand-routed) | 1.00× | 1.00× | 1.00× | 1.00× | 1.00× | 1.00× |
| Hyper, thread-per-core | 0.94× | 0.95× | 0.96× | 0.99× | 1.03× | 0.96× |
| Axum 0.8 | 0.96× | 0.96× | 0.95× | 0.97× | 0.97× | 0.98× |
| Actix Web 4.20 | 0.96× | 0.97× | 0.99× | 0.99× | 1.01× | 0.99× |
| **Steelwake** | 0.99× | 0.98× | 0.98× | 0.98× | 0.99× | 0.97× |
| **Steelwake, thread-per-core** | 0.94× | 0.96× | 0.96× | 0.97× | 0.95× | 0.94× |

*Server-bound setup* (2 server workers on 2 pinned vCPUs, load generator with 6 threads on 6 others, 96 connections):

| Server | `GET /` | `GET /json` | `GET /users/42?verbose=true` | `POST /items` (valid) | `POST /items` (422) | `GET /nope` (404) |
|---|---:|---:|---:|---:|---:|---:|
| Hyper (hand-routed) | 1.00× | 1.00× | 1.00× | 1.00× | 1.00× | 1.00× |
| Hyper, thread-per-core | 1.07× | 1.18× | 1.12× | 1.21× | 1.11× | 1.20× |
| Axum 0.8 | 0.86× | 0.87× | 0.85× | 0.91× | 0.84× | 0.95× |
| Actix Web 4.20 | 1.04× | 1.12× | 0.96× | 1.16× | 0.99× | 1.18× |
| **Steelwake** | 0.94× | 0.96× | 0.93× | 1.09× | 0.95× | 1.02× |
| **Steelwake, thread-per-core** | 1.05× | 1.14× | 1.08× | 1.28× | 1.06× | 1.16× |

In the server-bound setup Steelwake in thread-per-core mode is **ahead of the multi-threaded raw Hyper on all six routes (1.05–1.28×) and ahead of Axum on all six
(1.22–1.40×)**; against Actix it is ahead on three routes (1.07–1.13×), level on two (1.01×) and 2 % behind on the `404`. In the default runtime it is ahead of Axum
on all six routes (1.08–1.19×) and level with or ahead of raw Hyper on two (1.09× and 1.02×), 4–7 % behind it on the other four. **Not met:** against a bare
thread-per-core Hyper, Steelwake in the same layout is 2–5 % behind on five routes (0.95–0.98×) and 5 % ahead on one (`POST /items`, valid); the `422` route (0.95×) is exactly at
the 5 % limit, and part of that is behaviour: a problem document with the request ID against an empty body. So Steelwake now beats Axum everywhere and the multi-threaded Hyper
in thread-per-core mode, matches or beats Actix on five of six routes in that mode, and is still a few percent behind the best configuration measured, a bare thread-per-core Hyper. The default runtime is at 0.93–1.09× of Hyper. These are one machine's medians of five runs with the usual
caveats above; the intervals of neighbouring servers overlap on several routes (see the raw data).
Data and environment: `benchmarks/results/2026-11-27-linux-epyc-4/` (`standard/`, `server-bound/`).

## Architecture

```mermaid
flowchart LR
    A[TCP / TLS accept] --> B[Hyper HTTP/1.1 or HTTP/2]
    B --> C[One Tower service]
    C --> D[Request id and admission control]
    D --> E[Route resolution]
    E --> F[Hooks and extractors]
    F --> G[Handler under deadline and panic guard]
    G --> H[RFC 9457 error rendering]
    H --> I[Response]
```

The in-process test client calls the same service. See [Architecture](docs/architecture.md) and the
[decision records](docs/adr/).

## Verification

Run on macOS arm64 and, for the test gate, Linux aarch64 (Docker), Rust 1.99.1, loopback only:

* The quality gate (`./scripts/gate.sh`: `rustfmt`, `clippy -D warnings`, the whole test suite with 534 tests, doc tests, minimal-feature
  builds, `rustdoc`, release build), `cargo deny check` and a library check on the MSRV (1.85) all pass on both platforms.
* Adapters were tested against real disposable services, not mocks: PostgreSQL 18 (also over TLS), Redis 8, `rclone serve s3`,
  `mailpit` and, once, a real SMTP provider (message accepted); S3 conformance against RustFS, SeaweedFS and Garage; OpenID Connect against Dex.
* Libraries were also fuzzed with libFuzzer for short smoke runs (HTTP pipeline, JWT verification, storage keys).

Not done: Windows is covered only by the CI job for the crates that need no external service; Amazon S3 and a production OpenID
provider were not tested; there is no independent security review; coverage-guided fuzzing was only run briefly.
The full list is in [`docs/verification-status.md`](docs/verification-status.md) and [`docs/feature-matrix.md`](docs/feature-matrix.md).

## Documentation

The developer documentation is built with [Sphinx](https://www.sphinx-doc.org/) and the Read the Docs theme from [`docs/`](docs) and
published to GitHub Pages (a `.readthedocs.yaml` is included for hosting on Read the Docs); the Rust API reference is
`cargo doc --workspace --no-deps --open`.

* [Getting started](docs/guide/01-getting-started.md), [Modules and services](docs/guide/02-modules-and-services.md),
  [Schemas and OpenAPI](docs/guide/03-schema-and-openapi.md), [CLI and MCP](docs/guide/04-cli-and-mcp.md)
* Coming from [Axum](docs/migration/from-axum.md), [Fastify](docs/migration/from-fastify.md) or [Fiber](docs/migration/from-fiber.md)
* [Error codes](docs/errors.md), [threat model](docs/threat-model.md), [feature matrix](docs/feature-matrix.md)
* Türkçe dokümantasyon: the guide, migration guides, architecture, threat model, feature matrix and benchmarks are also available in Turkish under [`docs/tr/`](docs/tr/index.md) (the site has an EN/TR switch).

## Building and testing

```bash
./scripts/gate.sh                       # fmt, check, clippy -D warnings, tests, doc tests, minimal features, docs, release build
cargo deny check
cargo +1.85.0 check --workspace --lib --locked --exclude steelwake-cli
```

Some adapter tests start real PostgreSQL 18, Redis, `rclone` and `mailpit` processes; see [CONTRIBUTING.md](CONTRIBUTING.md)
for how to provide them (or use the Docker recipe in `scripts/linux/`).

## Contributing and security

Contributions are welcome: read [CONTRIBUTING.md](CONTRIBUTING.md) and the [code of conduct](CODE_OF_CONDUCT.md). Report
vulnerabilities privately as described in [SECURITY.md](SECURITY.md).

## Licence

[MIT](LICENSE).
