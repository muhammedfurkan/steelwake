# ADR 0028 — Second request-path round: one-pass error rendering, lazy connection state, a smaller handler future, and what did not help

Status: accepted

## Context
After ADR 0027 Steelwake was at 0.80–0.97× of raw Hyper (standard setup) and 0.70–0.92× (server-bound setup) in the default
runtime. A second round looked for the remaining user-space cost with a fixed method:

* Seven read-only analyses (request ID and headers, extensions and context, future layout, the `422` error path, extractors and
  body, connection layer, existing profile data) proposed 33 changes. Six were picked and implemented in isolated git worktrees,
  each reviewed by a second agent that re-ran the tests and tried to refute it.
* Every candidate was then measured on the benchmark VM, strictly one at a time, as interleaved A/B runs of uniquely named binary
  copies, with CPU time per request (user and system, from `/proc/<pid>/stat`) as the metric, in thread-per-core mode and in the
  default runtime. The workflow's own acceptance rule (mean gain of at least 1 %, no case worse than −2 %, at least two cases
  beyond the noise) was too strict for the default runtime, which on this shared VM is **bimodal**: the same binary lands either
  near 4 µs or near 6 µs of user CPU per request from run to run, depending on where the scheduler places the worker threads. The
  decisions below therefore rest on the thread-per-core numbers, whose spread is 0.3–1 µs, and use the default-runtime numbers only
  as a direction.

## Decision
Three changes are kept.

1. **Errors are rendered in one pass** (`service::render`, `AppError::render_body`, `AppError::take_headers`). The error's own header
   map is moved into the response instead of being cloned, copied over and freed; the problem document is serialised into a reused
   per-thread buffer and copied out once at its exact length (one allocation instead of a growing `Vec`, a reallocation and a shared
   `Bytes` header); `Response` holds the error without an extra `Box`. Headers, their order, multi-valued headers (`WWW-Authenticate`),
   the forced `application/problem+json` and the body bytes are unchanged; tests compare the new body producer with a reference
   implementation over escaping edge cases and a property test, and a service test pins the header behaviour. This is the lever for
   every `4xx`/`5xx` response (`404`, `405`, `422`, `413`, …).
2. **Connection state is materialised on first access** (`RequestHead::extensions`, `ConnInfo`). The peer address and the shutdown
   signals used to be inserted into every request's `http::Extensions` before routing (a heap-allocated map, two boxed values, two
   hash inserts and the same on drop); now a request on the short path carries an `Arc` of the connection's info and builds the map
   only when a handler, extractor or hook reads or mutates the extensions. `ctx.extensions().get::<PeerAddr>()` and `get::<Shutdown>()`
   behave as before; requests that already carry Hyper's own extensions (upgrades) and the general pipeline insert eagerly.
3. **The boxed handler future is smaller** (`handler.rs`): the per-stage hook code moved out of line (`run_stage_cold`), so a handler
   without hooks no longer carries the hook state in its future. Measured sizes: 648, 712, 896 and 960 bytes before; 336, 400, 584 and
   648 after.

### Results (user CPU µs per request, median of 8 runs, interleaved, 2 server cores)
Thread-per-core mode, each step against the one before it:

| | base (ADR 0027) | + 1 and 3 | + 2 |
|---|---:|---:|---:|
| `GET /` | 3.58 | 3.24 | 3.17 |
| `GET /json` | 3.86 | 3.60 | 3.33 |
| `GET /users/42?verbose=true` | 3.92 | 3.78 | 3.67 |
| `POST /items` (valid) | 5.10 | 4.97 | 4.60 |
| `POST /items` (422) | 6.25 | 5.44 | 4.93 |
| `GET /nope` (404) | 4.24 | 3.49 | 3.19 |

System CPU per request did not change (about 9.2–9.8 µs). Default runtime, same method, 10 runs (noisy, direction only): `422` 8.59 →
6.97 µs, `404` 5.81 → 4.14 µs, and, for step 2, `GET /json` 4.69 → 3.76 µs.

### What did not help (measured)
* **`mimalloc` instead of the system allocator**, in every server built the same way: *slower* by 0.2–0.5 µs of user CPU per request
  for Steelwake and for bare Hyper alike (glibc's per-thread cache serves this allocation pattern well). Not adopted. The benchmark
  applications keep an optional `mimalloc` Cargo feature so that the claim can be repeated.
* **Fat LTO** (instead of thin) for all servers: within the noise (−0.15 to +0.25 µs). Not adopted. `panic = "abort"` is not an
  option for Steelwake at all: the panic guard (`catch_panics`) needs unwinding.
* A single allocation for the request ID and its header value: neutral in thread-per-core mode, so not adopted.
* A cheaper body-read path for `POST`: at most 0.1 µs, not distinguishable from the noise, so not adopted.
* A per-connection handler-deadline timer: dropped before it was written. The premise was false: Hyper hands an already-buffered body
  to the handler in the same poll that parses the head, so a handler reading a small body never returns `Pending` and the deadline
  timer is not created for it. It is created only for handlers that genuinely wait (a sleep, a database call, a late body).

## What the remaining gap is made of
Profiles of the same route (`GET /`, thread-per-core, 2 pinned cores, 6 s windows of `perf stat` and `perf record`) show:

* **Kernel work is identical.** About 22 000 instructions and about 31 000 cycles per request in the kernel for Steelwake and for bare
  Hyper alike. It is about three quarters of all cycles, which is why throughput differs by single-digit percent while user CPU
  differs by tens of percent.
* **User space:** about 11 800 instructions per request for Steelwake after this ADR (12 900 before) against about 7 900 for bare
  Hyper. The largest single entry is `ConnService::call` (about 2.2 % of all samples, against about 1.2 % for Hyper's whole handler),
  then Hyper's connection driver and the Tokio task wrappers, the extensions that remain, route resolution, the request ID, timer
  wrappers and about 1 % of `memmove` for the per-request structures (`Context` is 336 bytes and is moved into the handler future).
* **Not all of the difference is inefficiency; some of it is behaviour.** Steelwake answers `404` and `422` with an RFC 9457
  `application/problem+json` document that carries the request ID, while the Axum, Actix and raw Hyper benchmark applications answer
  with an empty body; Steelwake adds `x-request-id` to every response, applies the body limit, the handler deadline and the panic guard,
  and records a span when someone listens. The `422` route is therefore the one that cannot reach parity without dropping a feature.

## Consequences
* The goal of at most 5 % overhead against raw Hyper, and of beating Hyper and Actix, is **still not met** in the default runtime and in
  thread-per-core mode against a thread-per-core Hyper or Actix; the measured position is in `docs/benchmarks.md`. Steelwake in
  thread-per-core mode is level with or ahead of Axum on every route and level with or ahead of the multi-threaded raw Hyper on four
  of six routes in the server-bound setup.
* Closing the rest needs changes of kind rather than degree: an own HTTP/1 fast path on `httparse` that does not build an
  `http::Request` (and therefore needs a lazy header API), or batching system calls with `io_uring` (a large, Linux-only platform
  surface that many container sandboxes block). Both change the architecture and are not started; they need a maintainer decision. (The first was taken up in [ADR 0029](0029-http1-connection-loop.md).)
* Code quality, in the same change set: the workspace lints now include `missing_errors_doc`, `missing_panics_doc`, `doc_markdown`,
  `too_many_lines`, `cognitive_complexity` and the rustdoc lints, enforced by `scripts/gate.sh` and CI with `-D warnings`; long functions
  were split into named helpers; `.githooks/` and `scripts/install-hooks.sh` run formatting, clippy and the documentation checks before
  a commit and the quick gate before a push.
* Raw data: `benchmarks/results/2026-11-27-linux-epyc-3/` (`standard/`, `server-bound/`), produced with the commands in
  `benchmarks/README.md`.
