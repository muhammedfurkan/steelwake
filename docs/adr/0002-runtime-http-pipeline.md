# ADR 0002 — Runtime, HTTP adapter and request pipeline

Status: accepted

## Context
The design requires an independent framework on Hyper/Tokio/Tower where the in-process test
client and the real server share one pipeline, with bounded concurrency, explicit limits and
graceful shutdown.

## Decision
* `App` is a mutable builder; `App::build()` validates config, compiles the router, checks provider
  requirements and returns `RunningApp` (cheap `Clone`: frozen `AppService` + shutdown token).
* The pipeline is **one Tower `Service`** (`AppService`) over `http::Request<B>` for any compatible
  body `B`. Hyper reaches it through `hyper_util::service::TowerToHyperService`; `steelwake-testing`
  calls it with `oneshot`. The **request body limit is applied inside the service**, so every caller
  gets identical 413 behaviour (parity by construction, not by duplication).
* `poll_ready` is always ready. Overload is shed *per request* with `503` + `Retry-After: 1` using a
  non-waiting semaphore (`max_in_flight`, default 1024); connections are separately capped by
  `max_connections` with a *waiting* semaphore in the accept loop (TCP backpressure).
* Order: request ID → admission → route resolution (404/405/OPTIONS/HEAD) → declared
  `Content-Length` check → extraction + handler under `handler_deadline` and a panic guard →
  problem+json rendering → `x-request-id` → HEAD body suppression (length preserved).
* Errors become `Response`s carrying a *pending* `AppError`; rendering happens once at the boundary
  where the request ID is known. 5xx are logged with their cause chain; the body is sanitised.
* Server: HTTP/1.1 via `hyper::server::conn::http1` with `header_read_timeout`, **`max_header_size`**
  (found necessary: `max_buf_size` alone did not reject a 100 KiB head) and
  `max_buf_size`. Per-connection tasks run on a `TaskTracker`. Shutdown: stop accepting and drop the
  listener first (port released immediately), `graceful_shutdown` on each connection, wait up to
  `shutdown_deadline`, then cancel remaining connections.
* Panics are caught at the service boundary (`catch_panics`, default on) and mapped to a sanitised 500.
  Process aborts are not caught.
* Request IDs: accepted from `x-request-id` only if ≤128 chars of `[A-Za-z0-9._-]`, else generated.

## Consequences
HTTP/2 and TLS (ADR 0016) replace `http1::Builder` with `hyper_util::server::conn::auto` behind
the same service. Hooks (ADR 0006) slot between resolution and handler without changing this shape.
`AppError` is boxed internally (clippy `result_large_err`: it was >200 bytes) so `Result<T>` stays small.
