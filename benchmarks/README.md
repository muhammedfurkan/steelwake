# Steelwake benchmarks

Everything here is **measurement**, not a claim. The numbers live only in `results/<stamp>/` (raw data, environment, generated table and
chart). Nothing in the framework's documentation quotes them as a promise. The design goal is an overhead of at most 5 % against an
equivalent minimal Hyper/Axum baseline; whether a run met it is stated per run in `results/<stamp>/results.md`, with the noise caveats below.

## What is compared
| Name | What it is | Version source |
|---|---|---|
| `hyper` | Hand-routed hyper 1.x service (the floor) | `Cargo.lock` |
| `axum` | Axum 0.8 | `Cargo.lock` |
| `actix` | Actix Web 4 | `Cargo.lock` |
| `steelwake` | This repository (`crates/steelwake`, path dependency) | working tree |
| `hyper-tpc` | The same hand-routed hyper service on a thread-per-core layout (one single-threaded runtime per worker, `SO_REUSEPORT`-free round-robin acceptor), to separate the runtime layout from Steelwake's own cost | `Cargo.lock` |
| `steelwake-tpc` | `steelwake` started with `THREAD_PER_CORE=<workers>` (`App::listen_thread_per_core`) | working tree |
| `fastify` | Fastify 5.12.8 on Node (single process) | `fastify/package.json` |
| `fiber` | Fiber v2.52.16 on Go (`GOMAXPROCS=4`) | `fiber/go.mod` |

Routes (identical semantics, verified before every measurement by `run.py`): `GET /` plaintext, `GET /json`, `GET /users/42?verbose=true` (typed path + query), `POST /items` valid (JSON body validation, 201), `POST /items` invalid (422), `GET /nope` (404). **Not measured:** scoped hooks, database read/write, streaming, allocation counts, CPU time, cold build from scratch, HTTP/2, TLS.

## Method
* Release builds (thin LTO, `codegen-units = 1`); 4 server workers for every runtime that has the setting (Node has one event-loop thread).
* Separate load-generator process (`loadgen`, a small closed-loop hyper client; 4 threads; 64 keep-alive connections; no pipelining). Per measurement: 2 s warm-up (discarded) + 8 s measured; 5 repetitions; the server order is shuffled per repetition; each server is started fresh per repetition and verified first.
* Reported per route and server: requests/s (median and min–max over repetitions), p50/p95/p99 latency, errors, peak RSS (sampled every 250 ms over the process tree), startup time (spawn → first `200`).
* `summarize.py` computes medians and plain quotients from `raw.jsonl`; it invents nothing.

## Limits you must read before quoting anything
1. **One machine.** Server and load generator share it (Apple M2 Pro, 12 logical CPUs, macOS); CPUs cannot be pinned; other applications were running (load average was about 5 before the run). Run-to-run noise is therefore shown as the min–max range.
2. **Ceiling.** Raw hyper, Axum and several others land within a few percent of each other at roughly the same requests/s, and that figure did *not* rise when the load generator got more threads (4 → 6). The limit may be the loopback/syscall path rather than the frameworks, so **differences inside that band are not resolvable by this setup**.
3. **Closed loop** (coordinated omission): percentiles are service time under 64 concurrent connections, not latency at a fixed arrival rate.
4. Responses are not byte-identical: Steelwake adds `x-request-id` and `date`, errors are RFC 9457 `problem+json` in Steelwake and empty elsewhere; headers per server are in `raw.jsonl`.
5. Loopback only; no network effects; no TLS.

## Reproduce
```bash
cd benchmarks
cargo build --release                       # Rust servers + loadgen (own lockfile, own target dir)
(cd fastify && npm ci)                      # Fastify (versions pinned in package.json)
(cd fiber && go build -o fiber-bench .)     # Fiber
python3 run.py --runs 5 --duration 8 --warmup 2 --connections 64 --loadgen-threads 4 --out results/<name>
python3 summarize.py results/<name>
python3 chart.py results/<name>          # throughput.svg, standard library only
```

## Runs
* `results/2026-11-26-run1`: first measurement. Steelwake at 0.77–0.87× of Hyper/Axum.
* `results/2026-11-26-linux-epyc`: Linux VM (AMD EPYC-Rome, KVM, 16 vCPUs shared with other services), server on 4 pinned vCPUs and the
  load generator on 4 others (`--server-cpus 8-11 --loadgen-cpus 12-15`), same protocol. Steelwake at 0.69–0.87× of raw Hyper; the
  load generator is not the limit for Steelwake here. `background-load.log` samples what else ran on the pinned vCPUs every 10 s.
  Reproduce: `python3 run.py --runs 5 --duration 8 --warmup 2 --connections 64 --loadgen-threads 4 --server-cpus 8-11 --loadgen-cpus 12-15 --out results/<name>`.
* `results/2026-11-26-run2`: after the fix described in `docs/adr/0022-hot-path-contention.md` (same machine, same command,
  same protocol). Steelwake at 0.95–1.00×. Both runs are capped by the load generator for the fastest servers (Hyper and Axum
  stay at about 184 k req/s with a stronger load generator), so a remaining gap may be larger than the table shows.
  Reproduce: `python3 run.py --runs 5 --duration 8 --warmup 2 --connections 64 --loadgen-threads 4 --out results/<name>` then
  `python3 summarize.py results/<name>`. Machine load differs between runs (other applications were running during both).
* `results/2026-11-26-linux-epyc-2`: the same Linux VM after the request-path work in `docs/adr/0027-request-path-performance.md`; all six
  servers above (`hyper`, `hyper-tpc`, `axum`, `actix`, `steelwake`, `steelwake-tpc`), 5 runs of 8 s, 2 s warm-up.
  * `standard/`: the usual setup, `python3 run.py --servers hyper,hyper-tpc,axum,actix,steelwake,steelwake-tpc --runs 5 --duration 8 --warmup 2 --connections 64 --loadgen-threads 4 --server-cpus 8-11 --loadgen-cpus 12-15 --out results/<name>`.
    Capped by the load generator at about 180–190 k req/s, so differences of a few percent are not resolvable.
  * `server-bound/`: 2 server workers on 2 pinned vCPUs and a load generator with 6 threads on 6 others (`--workers 2 --server-cpus 8-9 --loadgen-threads 6 --loadgen-cpus 10-15 --connections 96`), where the server, not the load generator, is the limit.
  Steelwake is at 0.80–0.97× of raw Hyper in the standard run and 0.70–0.92× in the server-bound run (0.82–1.05× in thread-per-core mode),
  behind raw Hyper and Actix and level with or ahead of Axum on most routes; **the goal was not met**. Other applications and the host's
  other tenants were running; `background-load.log` samples them.
* `results/2026-11-27-linux-epyc-3`: the same Linux VM after the second request-path round (`docs/adr/0028-error-path-and-connection-state.md`),
  same six servers, same commands and protocol as `linux-epyc-2` (`standard/` and `server-bound/`, 5 runs of 8 s, 2 s warm-up).
  Steelwake is at 0.91–0.99× of raw Hyper (standard run, default runtime) and 0.79–0.95× (server-bound run); in thread-per-core mode 0.93–1.01× and
  0.92–1.11×, ahead of Axum on every route of the server-bound run; still behind a thread-per-core Hyper and Actix, so **the goal was not met**. Other tenants were running;
  `background-load.log` samples them. Every benchmark application also has an optional `mimalloc` Cargo feature
  (`cargo build --release --features mimalloc`) used to check that a different allocator does not help (ADR 0028).
* `results/2026-11-27-linux-epyc-4`: the same Linux VM after the HTTP/1 connection loop (`docs/adr/0029-http1-connection-loop.md`), same six servers, commands
  and protocol as `linux-epyc-2`/`-3` (`standard/` and `server-bound/`, 5 runs of 8 s, 2 s warm-up; no `background-load.log` was sampled this time). Server-bound run, quotient to the
  multi-threaded raw Hyper: Steelwake 0.93–1.09× (default runtime) and 1.05–1.28× (thread-per-core), ahead of Axum on every route in both; against Actix level or ahead on five of six
  routes in thread-per-core mode; **2–5 % behind a bare thread-per-core Hyper on five routes** (a follow-up run after ADR 0030, `results/2026-11-27-linux-epyc-5`, `server-bound/` only: Steelwake 0.90–1.09× default and 1.01–1.18× thread-per-core, 0.92–1.01× of a bare thread-per-core Hyper on five routes), so the goal of beating every configuration is not met. In the standard run, capped by the load generator, all servers are within a few percent.

* `results/2026-11-27-linux-epyc-6` includes a [seven-configuration transport comparison](results/2026-11-27-linux-epyc-6/server-bound/results.md)
  and [two follow-up waves for the compact request head and shared JSON scratch](results/2026-11-27-linux-epyc-6/compact/results.md).
  On the pinned two-worker setup, the final thread-per-core build led Axum in all six routes by 18–50%. It led thread-per-core Hyper by 10.4% on the valid POST,
  tied on the typed path/query route within measurement noise, and trailed it by 2.7–5.6% on the other four routes. The final comparisons used two short repetitions per route.

* The [EPYC-Rome follow-up](results/2026-11-27-linux-epyc-7/results.md) tested handler dispatch, problem rendering, response encoding, deferred request construction and path parameter storage. In the final three-repeat comparison, Steelwake led thread-per-core Hyper by 11.6% on valid POST and 1.6% on 404. Its medians were 2.3–3.8% below Hyper on the other four routes.

* In the [typed extraction and HTTP/1.1 follow-up](results/2026-11-27-linux-epyc-8/results.md), the selected build exceeded thread-per-core Hyper on all six throughput medians, both at selection and in an independent five-repeat confirmation. Confirmation differences ranged from +0.3% (404) to +11.7% (valid POST). The typed path/query median was +1.6%, with two of five paired repetitions ahead. These are loopback measurements on a shared VM.

* The [per-repetition HTTP/1.1 comparison](results/2026-11-27-linux-epyc-9/results.md) reports 21/30 paired wins for the frozen build in an independent five-repeat run, plus the results of the experiments, a previous-build comparison and a changing-target diagnostic.

* The [seven-participant Linux run](results/2026-11-27-linux-epyc-9/field/results.md) ranks all participants within each of 30 races. Steelwake won 22, Hyper TPC won seven and Actix Web won one. The runner and the default parameters are in [race.py](race.py).
