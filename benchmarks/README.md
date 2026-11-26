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
