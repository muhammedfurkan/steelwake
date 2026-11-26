# ADR 0027 — Request-path performance: a short path for the common request, a lazy header timer and an opt-in thread-per-core runtime

Status: accepted

## Context
The first Linux run (`benchmarks/results/2026-11-26-linux-epyc`) put Steelwake at 0.69–0.87× of raw Hyper and 0.73–0.91× of
Axum, far from the goal of at most 5 % overhead. Profiling on that machine (`perf record` with frame pointers, per-request user
and system CPU read from `/proc/<pid>/stat`, interleaved A/B runs of uniquely named binary copies, ablation builds) showed:

1. **Large futures moved by value.** The per-request future (`TowerToHyperService`, an `async` block, `AppService::handle`, the
   handler, the panic guard and the deadline) was several kilobytes and was copied every time an `async fn` wrapper stored it
   again. `memcpy` was one of the largest single entries.
2. **A timer registration per request.** Hyper arms its header-read timer on every request of a keep-alive connection; with
   Tokio's sleep each reset removes and re-inserts an entry in the runtime's timer wheel under a lock shared by the whole runtime.
3. **Shared cache lines.** Per-request `Arc` clones of state shared by every connection, and `CancellationToken::is_cancelled`
   (a mutex) on the request path.
4. **The kernel.** System time is about 9–12 µs per request and is identical for every server. It dominates, which is why the
   requests-per-second differences between servers are small compared with the differences in user CPU.

## Decision
* **A short path for the common request** (`crates/steelwake-core/src/fast.rs`). The network server's per-connection service
  decides synchronously, before any future exists, whether a request needs any of the general machinery: no outer layers, no
  Tower layers on the route, no `on_request`, `on_send` or `on_response` hooks, an in-flight slot free, a path that starts with `/`
  and a declared `content-length` within the limit. If so, the only thing left to poll is the handler under the panic guard and the
  handler deadline (`Guarded`, a `pin-project-lite` future that holds the deadline lazily). A request that matches no route
  (`404`, `405`, `OPTIONS`) is answered without ever being polled. **Everything else takes the general pipeline unchanged**, which
  is also the only path the in-process test client uses. Behaviour is identical by construction and by test
  (`tests/transport_parity.rs` sends the same requests through both and compares status, headers and bodies).
* **A lazy header timer** (`lazy_timer.rs`). A Hyper `Timer` whose `reset` only records the new target; the Tokio timer is armed for
  the first deadline and re-armed when it fires early. A connection therefore touches the timer wheel about once per timeout
  period instead of once per request, and the timeout still fires at the deadline Hyper asked for (three tests under paused time,
  including one that fails if the timer fires at the first deadline).
* **Smaller costs on the same path:** the request span is built only when a subscriber wants `INFO` spans; the start time only when
  `DEBUG` is enabled; `writev(false)` on the HTTP/1 connection (one `write` of a contiguous buffer is cheaper than a vectored
  write for small responses); the connection driver checks shutdown state once per wake-up instead of per poll of each
  cancellation token.
* **An opt-in thread-per-core runtime**: `App::listen_thread_per_core(port, workers)` (and `RunningApp::serve_thread_per_core`).
  `workers` dedicated threads each run a `current_thread` Tokio runtime; one acceptor deals connections round-robin; lifecycle
  hooks and providers stay on the caller's runtime; the shutdown semantics (graceful, then forced) are the same. The default
  remains the multi-threaded runtime, which is the better choice for handlers that block or share a lot of state across
  connections. Thread-per-core removes cross-thread wake-ups and task migration and is what Actix does by default.
* `unsafe_code` stays `forbid`; no public item changed except the new `listen_thread_per_core` and `serve_thread_per_core`.

## What did not help (measured, reverted or not done)
* Padding `RouteCore` and the in-flight counter to separate cache lines: no change.
* Fewer allocations alone (about 20 → about 12.7 per request, ADR 0022): neutral for throughput.
* More load-generator threads: the standard setup is capped at about 180–190 k req/s by the load generator, which is why
  differences inside that band are not resolvable and CPU per request is the metric used to compare variants.

## Results
Raw data and generated tables are kept next to this change in `benchmarks/results/2026-11-26-linux-epyc-2/`:
`standard/` (4 server workers on 4 pinned vCPUs, load generator on 4 others, 64 connections) and `server-bound/` (2 server workers
on 2 pinned vCPUs, 6 load-generator threads on 6 others, 96 connections, so that the server, not the load generator, is the limit).
Median of 5 runs, quotient to raw Hyper (multi-threaded runtime):

| | before (`linux-epyc`) | standard, default runtime | standard, thread-per-core | server-bound, default | server-bound, thread-per-core |
|---|---|---|---|---|---|
| `GET /` | 0.87 | 0.97 | 0.97 | 0.84 | 0.97 |
| `GET /json` | 0.80 | 0.93 | 0.98 | 0.82 | 0.97 |
| `GET /users/42?verbose=true` | 0.84 | 0.92 | 0.92 | 0.81 | 0.98 |
| `POST /items` (valid) | 0.84 | 0.94 | 0.99 | 0.92 | 1.05 |
| `POST /items` (422) | 0.69 | 0.80 | 0.94 | 0.70 | 0.82 |
| `GET /nope` (404) | 0.76 | 0.90 | 0.96 | 0.79 | 0.92 |

("Before" quotients are from the earlier run's own Hyper; they are the order of magnitude of the improvement, not a paired
comparison.) User CPU per request on `/json` fell from about 10.2 µs to about 6.4–7.3 µs with the default runtime (Axum is at
about the same), and about 3.6–4.1 µs with thread-per-core. Against Axum in the server-bound run, where the load generator is
not the limit, the default runtime is at 0.98–1.09× on four routes and behind on the `404` (0.93×) and the `422` (0.85×);
thread-per-core is at 1.08–1.30× on five routes and 0.99× on the `422`. In the standard run, capped by the load generator, Steelwake
thread-per-core is within about 4 % of Axum on every route.

**The goal was not met.** Steelwake is still behind raw Hyper in the default runtime (0.80–0.97× in the standard run, 0.70–0.92× in the
server-bound run) and behind raw Hyper in thread-per-core form and behind Actix in the server-bound run
(Hyper thread-per-core is at 1.09–1.18× of Hyper, Actix at 0.92–1.10×, Steelwake thread-per-core at 0.82–1.05×). The remaining
gap to a bare thread-per-core Hyper is about 1.3 µs of user CPU per request (Steelwake 3.6–4.1 µs, bare Hyper about 2.1 µs,
Actix about 2.7 µs), spread over many small items: the request ID, the extensions map, the boxed handler future, the span guard, the
rendering of responses. The `422` route is consistently the weakest in the default runtime (0.80× and 0.70×); the error body is
already serialised in one pass (`AppError::render`), so the cost is not the serialiser, and it has not been isolated further.

## Consequences
* New tests: `tests/transport_parity.rs` (fast path against general path, including `HEAD`, unrouted requests, panics, deadlines and
  request ID propagation), `tests/thread_per_core.rs` (serving, graceful shutdown, a failed worker start answers `SWK-E008`),
  `lazy_timer` unit tests.
* The benchmark harness gained `hyper-tpc` (bare Hyper on the same thread-per-core layout) and `steelwake-tpc`
  (`THREAD_PER_CORE=<workers>`), so that the runtime layout and Steelwake's own cost can be told apart.
* The two request paths must keep the same behaviour. A change to the general pipeline needs the same change (or a reason it does
  not apply) in `fast.rs`; the parity tests are the guard.
* Further ideas listed here were taken up in [ADR 0028](0028-error-path-and-connection-state.md): the extensions map and the handler
  future were improved, a single allocation for the request ID did not help; `io_uring` (large, and a new platform surface) is still open.
