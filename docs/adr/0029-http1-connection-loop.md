# ADR 0029 — A small HTTP/1.1 connection loop for the plain request, with Hyper as the fallback

Status: accepted

## Context
After ADR 0028 the remaining difference between Steelwake and a bare Hyper was about 4 000 user-space instructions per request, and it was
spread over Hyper's own connection driver (its dispatcher, body channel, service future and response encoder), the per-request `http`
types Steelwake builds around them, and Steelwake's own work (request ID, routing, handler, error rendering). The kernel's share
(about 9–10 µs per request) is identical for every server, so only the user-space part could be moved, and small changes to Steelwake's own code
had reached their limit (ADR 0028). Two structural options were listed there: an own HTTP/1 fast path on `httparse`, or `io_uring`.
This ADR takes the first.

## Decision
`crates/steelwake-core/src/h1.rs` is a connection loop for HTTP/1.1 (plain TCP and TLS-terminated HTTP/1.1; HTTP/2 stays Hyper's). It reads and
parses the request head with `httparse` (the parser Hyper uses), builds the same `http::request::Parts`, runs the short path of ADR 0027
(`ConnService::try_fast`) and writes the response itself: the status line, the headers in the order of the header map, a `content-length` when
the handler did not set one, a cached `date` line, and the body in one write when it is small.

**It takes only what it understands completely, and gives everything else to Hyper before anything has happened.** The loop stops and hands the
connection to Hyper, together with every byte read so far (Hyper reads them again through a replaying IO), for:

* a version other than HTTP/1.1, a target that is not an absolute path, `CONNECT`, more than 64 headers, a head over the configured size, and any
  parse or header-value error (so Hyper still produces every `400`, `431`, `505`, ...);
* `Transfer-Encoding`, `Expect`, `Upgrade`, a `Connection` other than `keep-alive`, a missing or repeated or malformed `Content-Length`, and a body
  over 32 KiB (Hyper streams it, enforces the limit and answers `413`);
* a request that needs the general pipeline (outer layers, Tower layers on the route, request/send/response hooks, no free in-flight slot).

So the set of requests the loop accepts is a strict subset of the ones Hyper accepts, and no ambiguous request is ever acted on by the new code.
A body that has not completely arrived is waited for under the same time limit as the head (`header_read_timeout`, started when the loop first has
to wait for the request and not restarted by trickling bytes; it creates no timer while requests keep arriving back to back).

**A response the loop cannot write is written by Hyper, after the handler has already run.** A streamed body, a handler-set `Connection`,
`Transfer-Encoding` or `Upgrade` header, an informational status, a `Content-Length` that is not the length of the body, a `204`/`304` with a body, and a `HEAD`
response without a length cannot be handed back before the handler runs. For those Hyper takes the connection over with the same request replayed, and its
service answers that first request with the response that was already produced (`Resume`) and everything after it as before. The handler therefore runs
exactly once on every path (a test counts the calls).

**Connection semantics are the ones Hyper had:**

* graceful shutdown closes an idle connection at once and lets the request in flight finish with `connection: close`; a forced stop drops it;
* while a handler is waiting, the loop watches the socket: a peer that closes or resets cancels the handler (otherwise closed connections could pin
  handlers and in-flight slots), and bytes that arrive meanwhile are kept for the next request;
* responses are flushed (a TLS stream holds encrypted bytes until it is flushed), a connection the server ends gets a TLS `close_notify`, and
  the write-stall guard wraps the same IO as before;
* the response buffer of an idle connection is not kept above 16 KiB.

`unsafe_code` stays `forbid`. `HttpBody` keeps an in-memory body as `Bytes` instead of `http_body_util::Full` so that a buffered body can be taken out
without the asynchronous body interface. New direct dependencies: `httparse` and `httpdate` (both already in the tree through Hyper; no new crate).

## Verification
* `tests/h1_fast.rs` (10 tests over raw sockets): keep-alive, pipelining, a request arriving a few bytes at a time, large responses, every kind of request the loop
  must not take (chunked, `Expect`, HTTP/1.0, `Connection: close`, absolute-form, a body over the limit) on the same connection as fast ones, a streamed response
  with the handler running once and the connection continuing, broken requests answered by Hyper, head and body limits, idle and stalled connections
  closed by the header timeout while busy ones stay open, graceful shutdown with an idle connection, a client that disconnects while a handler runs, requests pipelined while a
  handler waits, 16 concurrent connections.
* 13 unit tests in `h1.rs` (head parsing and the list of what is left to Hyper, `Content-Length`, response framing for `HEAD`, `204`, `304`, `1xx`, a handler-set
  length, the replaying IO, the header deadline under paused time) and `tests/transport_parity.rs` (the server's answers equal the in-process pipeline's in
  status, headers and body, except `date`) over the new loop.
* An independent adversarial review (a separate agent with the code only) compared the loop with Hyper on about 3 000 mutated heads with a pipelined request behind each
  (no difference in status, headers, body or the sequence of responses) and found four behavioural regressions and one hardening item, all fixed here and covered by
  tests: a missing flush over TLS, a missing TLS `close_notify` on an idle close, no cancellation of a handler when the client disconnects, `CONNECT` with an
  origin-form target, and a handler-set `Content-Length` that did not match its body.
* `scripts/gate.sh` passes on macOS (fmt, clippy with all workspace lints, all tests, doc tests, minimal builds, docs, release build); the Linux x86_64 benchmark VM
  ran the tests of `steelwake-core`, `-realtime`, `-auth` and `steelwake` with all features (319 passed, 0 failed, 1 ignored).

## Results
User CPU per request (median of 6 interleaved runs of the final code, 2 pinned server cores, thread-per-core mode; "before" is the commit this ADR builds on; system CPU is unchanged at about 9.1–9.7 µs for every server):

| Route | Steelwake before | Steelwake now | bare Hyper, thread-per-core |
|---|---:|---:|---:|
| `GET /` | 3.01 µs | 2.66 µs | 1.92 µs |
| `GET /json` | 3.31 µs | 2.80 µs | 1.98 µs |
| `GET /users/42?verbose=true` | 3.52 µs | 3.00 µs | 2.29 µs |
| `POST /items` (valid) | 4.54 µs | 3.61 µs | 3.74 µs |
| `POST /items` (422) | 4.92 µs | 4.04 µs | 2.74 µs |
| `GET /nope` (404) | 3.08 µs | 2.87 µs | 1.94 µs |

Throughput (median of 5 runs, server-bound setup, 2 server workers, quotient to the multi-threaded raw Hyper; the full tables are in `docs/benchmarks.md`):
Steelwake in thread-per-core mode 1.05–1.28× (ahead on all six routes), 1.22–1.40× of Axum, 1.07–1.13× of Actix on three routes, level on two and 0.98× on one;
the default runtime 0.93–1.09× of Hyper and 1.08–1.19× of Axum; against a bare thread-per-core Hyper 0.95–0.98× on five routes and 1.05× on one. The load-generator-bound
standard setup shows every server within a few percent of each other. Raw data: `benchmarks/results/2026-11-27-linux-epyc-4/`.

## Consequences
* **Not met:** the goal "faster than raw Hyper, Axum and Actix" is met against Axum (every route, both runtimes) and against the multi-threaded Hyper in
  thread-per-core mode (every route); against Actix it is a tie or better on five of six routes in that mode; it is **not** met against a bare thread-per-core Hyper
  (2–5 % behind on five routes), which is the best configuration measured, nor in the default runtime on four routes (4–7 % behind the multi-threaded Hyper). The
  remaining difference is about 0.7–1.3 µs of user CPU per request (except `POST /items` (valid), where Steelwake is 0.13 µs below) in the code Steelwake adds around the handler (request ID, routing, `Context`, the boxed handler
  future, response building), which a profile shows spread over many items rather than in one place.
* There are now two HTTP/1 paths. A change to request or response semantics needs the same change on both (the parity tests are the guard), and a dependency
  update of Hyper's HTTP/1 behaviour is checked by `wire_attacks.rs` and `h1_fast.rs`. The threat model (`docs/threat-model.md`) names the new framing code.
* A client that sends the head of a request with a body in a separate segment is still served by the loop (the body is waited for up to 32 KiB). A request
  with a larger body, or any request using an unusual feature, moves its connection to Hyper for the rest of its life: correct, but not faster than before.
* No public API changed. There is deliberately no configuration switch: the fallback is part of the design, not an option.
* The next round, [ADR 0030](0030-lazy-request-headers.md), builds the request header map on demand and lets the loop write the request-ID header.
