# ADR 0031 — Two experiments that did not pay: an inline request ID and `io_uring`

Status: accepted (no behaviour change; records what was tried and rejected)

## Context
After ADR 0030 the user-space CPU per request in thread-per-core mode was still 0.5–0.8 µs above a bare thread-per-core Hyper (plaintext 2.5 µs against
2.0 µs), and the profile was flat. Two ideas were left from ADR 0029 and 0030: (a) remove the remaining allocations and map operations on the
response side (the request-ID string, the `content-type` header insertion, the boxed handler future), and (b) replace the epoll reactor by `io_uring`.
Both were tried before any design work was committed, so that a negative result costs a day and not a rewrite.

## (a) Inline request ID and the response header map
**Tried:** a `RequestId` type that keeps ids of up to 32 bytes inline (generated ids are 26 bytes) and falls back to `Arc<str>` up to 128 bytes, so that
generating or taking over an id allocates nothing and clones touch no atomic counter. It was wired through `RequestHead`, the fast path, `complete()` and the
connection loop and passed all 204 tests of `steelwake-core`. A second build removed the `content-type` insertion into the response header map altogether (a
measurement-only ablation: not a valid server, it only shows the upper bound of a lazy `content-type`).

**Measured** (Linux x86_64 VM, 2 pinned server cores, thread-per-core, interleaved runs of uniquely named binaries, median of 6, user CPU per request;
system CPU stayed at 9.2–9.5 µs for every variant):

| Route | base | inline id | no `content-type` | bare Hyper, thread-per-core |
|---|---:|---:|---:|---:|
| `GET /` | 2.55 µs | 2.63 µs | 2.46 µs | 2.04 µs |
| `GET /json` | 2.62 µs | 2.78 µs | 2.78 µs | 2.10 µs |
| `POST /items` (valid) | 3.28 µs | 3.36 µs | 3.29 µs | 3.90 µs |
| `GET /nope` (404) | 2.61 µs | 2.74 µs | 2.91 µs | 2.06 µs |

The inline id is not faster (0.08–0.16 µs *slower* on three routes, level on the fourth; the larger `RequestHead` costs about what the allocation saved), and
removing the `content-type` insertion changes nothing outside the noise (±0.1 µs; the runs differ by that much from each other). The glibc allocator serves
these small, short-lived blocks from a per-thread cache, which is why they are not the cost they look like in a count of allocations.

**Decision:** both changes were reverted; the code stays as in ADR 0030. A lazy `content-type` was not built, because the ablation shows it cannot gain anything.
The boxed handler future was not changed: avoiding the box would need either `unsafe` code (forbidden in this workspace) or a different handler
representation, and by the same allocator argument the gain would be inside the noise (this last point is reasoning, not a measurement).

## (b) `io_uring`
**Tried:** the smallest HTTP/1.1 server that answers every request head with a fixed response (no parsing, no routing), written twice with the same structure,
one worker per pinned core with its own `SO_REUSEPORT` listener: once on Tokio's epoll reactor (`current_thread` runtime) and once on `tokio-uring` 0.5
(completion-based reads and writes with owned buffers). Source: `benchmarks/experiments/io-uring/`. Kernel 6.8, `io_uring` enabled, same load generator and
pinning as the other measurements, 96 connections, `GET /`, median of 5 interleaved runs:

| Server | requests/s | user CPU per request | system CPU per request |
|---|---:|---:|---:|
| minimal, epoll | 214 500 | 0.49 µs | 8.78 µs |
| minimal, `io_uring` | 201 100 | 0.54 µs | 9.45 µs |
| Steelwake, thread-per-core | 165 500 | 2.65 µs | 9.34 µs |
| bare Hyper, thread-per-core | 172 800 | 2.14 µs | 9.42 µs |

**Result:** `io_uring` is not faster here; it is 6 % lower in throughput and costs 0.7 µs more system CPU per request than epoll. With 96 busy connections every
wake-up of the epoll worker serves many sockets, so the syscall count per request is already small, and what remains in the kernel (TCP receive and transmit
path, about 8.8 µs) is the same for both mechanisms. Two further facts follow from the table: the kernel's share is about 80 % of the CPU of every server, and
the user-space floor of an HTTP server on this setup is about 0.5 µs, so all of the 1.5–2.1 µs difference between the minimal server and Steelwake or Hyper is
HTTP framing, header handling and framework code, not I/O mechanics.

**Decision:** no `io_uring` backend. It would also have been expensive: Steelwake's loop, the Hyper fallback and TLS all use `AsyncRead`/`AsyncWrite`, while
`tokio-uring` offers owned-buffer APIs, and it is Linux-only. The experiment only covered a load where connections are busy; fewer, idle-heavy or
very large-body connections, registered buffers, multishot receive or `SQPOLL` were not tried and may behave differently. This is a measurement of the
straightforward `tokio-uring` mapping, not a proof that `io_uring` cannot help a server.

## Consequences
* The performance goal stays as reported in ADR 0029/0030: ahead of Axum on every route, ahead of the multi-threaded Hyper in thread-per-core mode, level with
  or ahead of Actix on most routes, and **not** ahead of a bare thread-per-core Hyper on five of six routes (0.90–1.01×, the error routes weakest).
* The remaining ideas are small and speculative (a leaner `Context`, parsing the request target once, a cheaper problem-document renderer for the error routes). None
  is expected to close a 0.5 µs gap alone; the honest position is that Steelwake is at the level of Hyper with its routing, validation and request-ID services included.
* No public API, behaviour or dependency changed. The experiment directory is outside the benchmark workspace and is not built by any gate.
