# ADR 0022 — Hot-path contention: per-connection shutdown signals and a counter for admission

Status: accepted

## Context
The first benchmark run (`benchmarks/results/2026-11-26-run1`) measured Steelwake at 0.77–0.87× of raw Hyper/Axum, against the
design goal of at most 5 % overhead. Profiling showed little user-space time in Steelwake's own code; most samples were syscalls and
mutex waits (`__psynch_mutexwait`, `__psynch_cvsignal`). Experiments on the raw Hyper app, adding Steelwake's pieces one at a
time (extensions, `x-request-id`, the write-stall wrapper, `header_read_timeout`, all together), changed nothing
(about 183 k req/s each). Cutting allocations per request from about 20 to about 12.7 also changed nothing measurable.
The cause was **cross-connection contention**, not CPU in the pipeline:

1. `drive()` selected on two `CancellationToken`s that **every connection shared**. Polling `cancelled()` registers a waker in
   the token's waiter list under a lock, and a connection task is polled on every request.
2. Every request cloned `Shutdown` into the request extensions: three more reference-count increments (two tokens and the task
   tracker) on memory shared by every connection.
3. In-flight admission used `tokio::sync::Semaphore`; releasing a permit takes the semaphore's waiter-list lock, one lock for
   every request of the process.

## Decision
* `Shutdown` is now `Arc<Signals>`; the server creates one per connection with **child tokens**
  (`Shutdown::for_connection`). Cloning it for a request is one increment on connection-local memory and waiting on its tokens
  never touches a lock shared with another connection. Child tokens are cancelled synchronously by their parents, so the
  semantics (graceful, then forced) are unchanged. The public `Shutdown` API is unchanged.
* In-flight admission is an `AtomicUsize` with a compare-and-swap admission and an RAII guard (`InFlight`), same limit and the
  same `503` shedding.
* Two allocation clean-ups that were measured to be neutral for throughput but are kept because they are simpler:
  the request ID is an `Arc<str>` (formatted on the stack), and `HttpBody` stores empty and in-memory bodies inline
  (`HttpBody::new_limited` boxes a stream once, and not at all for a body that is already at its end). `HttpBody`'s fields were
  private; no public item changed.

## Result (same machine, same protocol, `results/2026-11-26-run2`)
Steelwake at 0.98–1.00× of Hyper/Axum on five routes and 0.95× on the `422` path (median of 5 runs; ranges in `results.md`);
previously 0.77–0.87×. The run is capped by the load generator (Hyper and Axum sit at about 184 k req/s whatever the load
generator's strength), so the true remaining gap may be larger than measured.

## Consequences
* New unit tests: `InFlight` limit and no-leak under 8 contending threads (mutation-checked: `>` instead of `>=` fails both),
  `Shutdown::for_connection` (child follows root, siblings independent, tracked `spawn`), `HttpBody` inline variants and
  `new_limited`.
* A connection creates two child tokens (two small allocations and a brief lock on the parent at connect and at close).
* The lesson for later work: measure contention (shared locks, shared atomics) before micro-optimising allocations.
