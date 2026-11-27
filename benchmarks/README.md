# Steelwake benchmarks

The latest full-field run compares throughput on six HTTP/1.1 routes. Each route has five repetitions, and a first-place finish requires a higher request rate than every competitor in that repetition.

## Latest Linux results

Steelwake won **28/30 races on EPYC-Rome** and **23/30 on EPYC 9355P**. First place requires beating Hyper in both configurations, Axum, Actix Web, Fiber and Fastify in the same repetition. Each server used two vCPUs, with six separate client vCPUs and 96 persistent loopback connections. Both guests ran the same binaries, Node executable and Fastify packages. The 9355P guest started the benchmark with a one-minute load average of 0.12 and used a different kernel.

| Route | EPYC-Rome req/s | Firsts | EPYC 9355P req/s | Firsts |
|---|---:|---:|---:|---:|
| GET / | 184,588 | 5/5 | 354,698 | 4/5 |
| GET /json | 178,238 | 5/5 | 347,164 | 3/5 |
| GET /users/42?verbose=true | 172,960 | 4/5 | 363,124 | 5/5 |
| POST /items (201) | 167,455 | 5/5 | 334,918 | 4/5 |
| POST /items (422) | 167,028 | 4/5 | 323,448 | 3/5 |
| GET /nope (404) | 180,794 | 5/5 | 364,637 | 4/5 |

Rates are five-run medians. The win counts use individual repetitions. Steelwake had the highest median throughput on each route on both hosts. Hyper TPC took the other two races on EPYC-Rome. On EPYC 9355P, Hyper TPC took five and default Hyper took two. The preceding EPYC-Rome run recorded 25/30. The current runs returned 106,697,976 and 219,564,208 expected responses with zero measured transport errors.

[EPYC-Rome results, heatmap and samples](results/2026-11-27-linux-epyc-11/confirmation/results.md) · [EPYC 9355P results and samples](results/2026-11-27-linux-epyc-11/epyc-9355p/results.md) · [Code changes and comparisons with the preceding release](results/2026-11-27-linux-epyc-11/results.md).

<details>
<summary>Throughput difference from the fastest rival in each race</summary>

**EPYC-Rome**

![EPYC-Rome races](results/2026-11-27-linux-epyc-11/confirmation/races.svg)

**EPYC 9355P**

![EPYC 9355P races](results/2026-11-27-linux-epyc-11/epyc-9355p/races.svg)

</details>

## Participants and routes

| Name | What it is | Version source |
|---|---|---|
| `hyper` | Hand-routed hyper 1.x service (the floor) | `Cargo.lock` |
| `axum` | Axum 0.8 | `Cargo.lock` |
| `actix` | Actix Web 4 | `Cargo.lock` |
| `steelwake` | This repository (`crates/steelwake`, path dependency) | working tree |
| `hyper-tpc` | The same hand-routed hyper service on a thread-per-core layout (one single-threaded runtime per worker, `SO_REUSEPORT`-free round-robin acceptor), to separate the runtime layout from Steelwake's own cost | `Cargo.lock` |
| `steelwake-tpc` | `steelwake` started with `THREAD_PER_CORE=1` and `WORKERS=<count>` (`App::listen_thread_per_core`) | working tree |
| `fastify` | Fastify 5.12.8 on Node (single process) | `fastify/package.json` |
| `fiber` | Fiber v2.52.16 on Go (GOMAXPROCS follows the worker setting) | `fiber/go.mod` |

The six inputs are plaintext, JSON, typed path and query, a valid JSON POST, a validation error (422), and a missing route (404). Before each measurement the runner checks response status and the successful payloads. Steelwake includes request IDs and sends problem documents on errors.

## Reproduce

From the repository root on the Linux host:

```bash
cd benchmarks
cargo build --release --locked
(cd fastify && npm ci)
(cd fiber && go build -mod=readonly -o fiber-bench .)
python3 race.py --out results/my-run
python3 race_report.py results/my-run
```

The default race uses two server workers on vCPUs 8–9, six client threads on vCPUs 10–15, 96 keep-alive connections, one second of warm-up and four measured seconds. Fastify uses one Node process. On the eight-vCPU guest the arguments were `--server-cpus 0-1 --loadgen-cpus 2-7`. Use a fresh output directory for each run. The report includes per-repetition rankings, p99 latency, and the largest throughput gap observed on each route.

## Archive

<details>
<summary>Historical charts, tables and protocols</summary>

### Previous full-field comparison

Steelwake finished first in **25 of 30 races** on the shared EPYC-Rome VM, up from 22 in the preceding run. Thread-per-core Hyper won the other five. The selected implementation had the highest median throughput on all six routes. Each cell in the final column gives Steelwake's rank in one repetition.

| Route | Steelwake req/s | Fastest rival (median req/s) | Difference | First-place finishes | Ranks across repetitions |
|---|---:|---|---:|---:|---|
| GET / | 189,105 | Hyper TPC (170,520) | +10.9% | 5/5 | 1 · 1 · 1 · 1 · 1 |
| GET /json | 179,376 | Hyper TPC (168,560) | +6.4% | 3/5 | 1 · 2 · 1 · 2 · 1 |
| GET /users/42?verbose=true | 176,632 | Hyper TPC (162,952) | +8.4% | 5/5 | 1 · 1 · 1 · 1 · 1 |
| POST /items (201) | 165,486 | Hyper TPC (139,249) | +18.8% | 5/5 | 1 · 1 · 1 · 1 · 1 |
| POST /items (422) | 165,336 | Hyper TPC (155,951) | +6.0% | 3/5 | 1 · 1 · 1 · 2 · 2 |
| GET /nope (404) | 180,425 | Hyper TPC (173,284) | +4.1% | 4/5 | 1 · 1 · 1 · 1 · 3 |

![Steelwake throughput relative to the fastest rival in each repetition](results/2026-11-27-linux-epyc-10/field/races.svg)

All 106,013,462 measured responses returned the expected status. The worst observed 404 loss would have required about 6.3% higher throughput to tie. The corresponding worst gaps were 3.0% for JSON and 5.6% for 422. [Direct before/after measurements](results/2026-11-27-linux-epyc-10/results.md) · [Full results, latency, winners and gaps](results/2026-11-27-linux-epyc-10/field/results.md) · [Raw measurements](results/2026-11-27-linux-epyc-10/field/raw.jsonl).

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

The rival column compares medians. Ranks and first-place counts use individual repetitions. [All framework rates, race winners, latencies and raw measurements](results/2026-11-27-linux-epyc-9/field/results.md).

![Throughput margin over the fastest rival in each race](results/2026-11-27-linux-epyc-9/field/races.svg)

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

![Paired throughput differences for all six routes](results/2026-11-27-linux-epyc-9/paired.svg)

Hyper serves pre-encoded JSON on the JSON GET route and empty error bodies. Steelwake serializes its JSON response and emits problem documents with request IDs.
[Raw measurements, candidate results and methodology](results/2026-11-27-linux-epyc-9/results.md).

### Earlier cross-framework measurements

A closed-loop HTTP benchmark of the same six routes on Steelwake, raw Hyper, Axum, Actix Web, Fiber (Go) and Fastify (Node), release
builds, 4 server workers, 64 keep-alive connections, median of 5 runs of 8 s, loopback. First on macOS (Apple M2 Pro, not pinned), then on Linux.

![Requests per second by route and framework](results/2026-11-26-run2/throughput.svg)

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
[`benchmarks/results/2026-11-26-run2/results.md`](results/2026-11-26-run2/results.md).

**Read before quoting these numbers.** One machine with other applications running; server and load generator share it. The fastest
servers are capped by the load generator (Hyper and Axum reach about 184k req/s with this one and do not rise with more
threads), so a remaining gap may be larger than shown. The handlers are trivial, the load is closed-loop (coordinated omission),
there is no TLS and no network. Nothing here is a promise or a claim about your workload. Method, limits and the reproduction
commands are in [`benchmarks/README.md`](#reproduce); raw data is kept next to each result, and
[ADR 0022](../docs/adr/0022-hot-path-contention.md) explains the one performance change made after the first run (0.77–0.87× before it).

### Linux

The same harness on a Linux virtual machine (AMD EPYC-Rome, KVM, 16 vCPUs shared with other services, Ubuntu 24.04): server on 4 pinned
vCPUs, load generator on 4 others, median of 5 runs of 8 s.

![Requests per second by route and framework on Linux](results/2026-11-26-linux-epyc/throughput.svg)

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
0.69×, 404: 0.76×). This was the starting point for [ADR 0027](../docs/adr/0027-request-path-performance.md); the results after it follow below. The machine is shared with other
services, so treat the numbers as indicative. Data: [`benchmarks/results/2026-11-26-linux-epyc/`](results/2026-11-26-linux-epyc/results.md).

#### After the request-path work (ADR 0027)

Same VM, same protocol, after the changes in [ADR 0027](../docs/adr/0027-request-path-performance.md): a short path for the common request, a lazy header timer and an opt-in
thread-per-core runtime (`App::listen_thread_per_core`). Two setups, each the median of 5 runs of 8 s, quotient to raw Hyper on the
default multi-threaded runtime. Rows marked thread-per-core run on the same layout (one single-threaded runtime per worker).

![Requests per second by route and framework on Linux, after ADR 0027](results/2026-11-26-linux-epyc-2/standard/throughput.svg)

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
Data and environment: [`benchmarks/results/2026-11-26-linux-epyc-2/`](results/2026-11-26-linux-epyc-2/standard/results.md) (`standard/`, `server-bound/`).

#### After the second round (ADR 0028)

Same VM, same protocol, after [ADR 0028](../docs/adr/0028-error-path-and-connection-state.md): one-pass error rendering, connection state built on first access and a smaller handler
future. Median of 5 runs of 8 s, quotient to raw Hyper on the default multi-threaded runtime; thread-per-core rows use one single-threaded runtime
per worker.

![Requests per second by route and framework on Linux, after ADR 0028](results/2026-11-27-linux-epyc-3/standard/throughput.svg)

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

Same VM, same protocol, after [ADR 0029](../docs/adr/0029-http1-connection-loop.md): a small HTTP/1.1 connection loop on `httparse` serves the plain request itself and
hands everything else to Hyper. Median of 5 runs of 8 s, quotient to raw Hyper on the default multi-threaded runtime.

![Requests per second by route and framework on Linux, after ADR 0029](results/2026-11-27-linux-epyc-4/standard/throughput.svg)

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

### Earlier four-worker protocol
* Release builds (thin LTO, `codegen-units = 1`); 4 server workers for every runtime that has the setting (Node has one event-loop thread).
* Separate load-generator process (`loadgen`, a small closed-loop hyper client; 4 threads; 64 keep-alive connections; no pipelining). Per measurement: 2 s warm-up (discarded) + 8 s measured; 5 repetitions; the server order is shuffled per repetition; each server is started fresh per repetition and verified first.
* Reported per route and server: requests/s (median and min–max over repetitions), p50/p95/p99 latency, errors, peak RSS (sampled every 250 ms over the process tree), startup time (spawn → first `200`).
* `summarize.py` computes medians and plain quotients from `raw.jsonl`; it invents nothing.

### Limits of those runs
1. **One machine.** Server and load generator share it (Apple M2 Pro, 12 logical CPUs, macOS); CPUs cannot be pinned; other applications were running (load average was about 5 before the run). Run-to-run noise is therefore shown as the min–max range.
2. **Ceiling.** Raw hyper, Axum and several others land within a few percent of each other at roughly the same requests/s, and that figure did *not* rise when the load generator got more threads (4 → 6). The limit may be the loopback/syscall path rather than the frameworks, so **differences inside that band are not resolvable by this setup**.
3. **Closed loop** (coordinated omission): percentiles are service time under 64 concurrent connections, not latency at a fixed arrival rate.
4. Responses are not byte-identical: Steelwake adds `x-request-id` and `date`, errors are RFC 9457 `problem+json` in Steelwake and empty elsewhere; headers per server are in `raw.jsonl`.
5. Loopback only; no network effects; no TLS.

### Reproduce the earlier protocol
```bash
cd benchmarks
cargo build --release                       # Rust servers + loadgen (own lockfile, own target dir)
(cd fastify && npm ci)                      # Fastify (versions pinned in package.json)
(cd fiber && go build -o fiber-bench .)     # Fiber
python3 run.py --runs 5 --duration 8 --warmup 2 --connections 64 --loadgen-threads 4 --out results/<name>
python3 summarize.py results/<name>
python3 chart.py results/<name>          # throughput.svg, standard library only
```

</details>

<details>
<summary>Run index and experiment notes</summary>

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

</details>
