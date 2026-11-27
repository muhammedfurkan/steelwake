# Benchmarks

A closed-loop HTTP benchmark of the same six routes on Steelwake, raw Hyper, Axum, Actix Web, Fiber (Go) and Fastify (Node), release
builds, 4 server workers, 64 keep-alive connections, median of 5 runs of 8 s, loopback, one machine (Apple M2 Pro).

![Requests per second by route and framework](assets/benchmarks-throughput.svg)

| Framework | `GET /` | `GET /json` | `GET /users/42?verbose=true` | `POST /items` (valid) | `POST /items` (422) | `GET /nope` (404) | Peak RSS | Start-up |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Hyper (hand-routed) | 184.1k | 183.8k | 183.5k | 183.8k | 183.7k | 183.9k | 4 MiB | 17 ms |
| Axum 0.8 | 184.6k | 184.6k | 184.6k | 183.9k | 183.1k | 183.8k | 6 MiB | 25 ms |
| **Steelwake** | **182.9k** | **181.8k** | **182.8k** | **181.6k** | **173.8k** | **180.1k** | 5–6 MiB | 24 ms |
| Fiber 2.52 (Go) | 179.5k | 179.2k | 179.7k | 179.3k | 180.3k | 180.2k | 13–18 MiB | 52 ms |
| Actix Web 4.20 | 170.0k | 172.2k | 172.2k | 173.4k | 173.0k | 170.6k | 5 MiB | 24 ms |
| Fastify 5.12 (Node) | 90.1k | 89.2k | 86.5k | 74.3k | 63.8k | 92.6k | 76–96 MiB | 382 ms |

Requests per second, higher is better. Steelwake lands at 0.95 to 1.00 times raw Hyper and Axum on these routes, with p99 latency between
0.56 and 0.67 ms against 0.49 to 0.51 ms for Hyper. Full tables with ranges, p50/p95/p99 and memory are in
`benchmarks/results/2026-11-26-run2/results.md` in the repository.

**Read before quoting these numbers.** One machine with other applications running; server and load generator share it. The fastest
servers are capped by the load generator (Hyper and Axum reach about 184k req/s with this one and do not rise with more
threads), so a remaining gap may be larger than shown. The handlers are trivial, the load is closed-loop (coordinated omission),
there is no TLS and no network. Nothing here is a promise or a claim about your workload. Method, limits and the reproduction
commands are in `benchmarks/README.md`; raw data is kept next to each result, and
[ADR 0022](adr/0022-hot-path-contention.md) explains the one performance change made after the first run (0.77–0.87× before it).

## Linux (CPU-pinned)

The same harness on a Linux virtual machine: AMD EPYC-Rome, KVM, 16 vCPUs shared with other services (load average about 5), Ubuntu 24.04,
Rust 1.99.1, Go 1.22, Node 24. The server runs on 4 pinned vCPUs (8–11) and the load generator on 4 others (12–15); everything else is
as above (64 connections, median of 5 runs of 8 s).

![Requests per second by route and framework on Linux](assets/benchmarks-throughput-linux.svg)

| Framework | `GET /` | `GET /json` | `GET /users/42?verbose=true` | `POST /items` (valid) | `POST /items` (422) | `GET /nope` (404) | Peak RSS | Start-up |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Hyper (hand-routed) | 187.9k | 194.1k | 191.8k | 176.8k | 187.6k | 188.2k | 4–5 MiB | 8 ms |
| Axum 0.8 | 180.6k | 180.9k | 175.6k | 173.1k | 178.0k | 188.9k | 5–7 MiB | 8 ms |
| **Steelwake** | **163.2k** | **155.8k** | **160.2k** | **148.7k** | **130.1k** | **142.5k** | 5–6 MiB | 8 ms |
| Fiber 2.52 (Go) | 183.2k | 177.3k | 168.9k | 154.6k | 169.8k | 181.3k | 8–15 MiB | 8 ms |
| Actix Web 4.20 | 178.3k | 185.3k | 183.1k | 173.7k | 186.3k | 187.1k | 5 MiB | 8 ms |
| Fastify 5.12 (Node) | 23.5k | 22.4k | 19.9k | 15.4k | 12.8k | 27.5k | 94–109 MiB | 254 ms |

Here Steelwake is at 0.69 to 0.87 times raw Hyper and 0.73 to 0.91 times Axum, with p99 latency between 0.74 and 1.02 ms against about
0.63 ms for Hyper. **The design goal of at most 5 % overhead is not met on this machine.** The macOS run above was capped by the load
generator and hid the gap; on Linux the load generator is not the limit for Steelwake (Hyper and Axum reach about 190k req/s, Steelwake
130k to 163k). The error paths are the slowest (422: 0.69×, 404: 0.76×). This was the starting point for [ADR 0027](adr/0027-request-path-performance.md); the results after it follow below.

The machine is shared: a few of the sampled seconds in `background-load.log` show other processes briefly on the pinned vCPUs, and the
frequency governor is not under our control. Raw data: `benchmarks/results/2026-11-26-linux-epyc/` in the repository.

### After the request-path work (ADR 0027)

Same VM, same protocol, after the changes in [ADR 0027](adr/0027-request-path-performance.md): a short path for the common request, a lazy header timer and an opt-in
thread-per-core runtime (`App::listen_thread_per_core`). Two setups, each the median of 5 runs of 8 s, quotient to raw Hyper on the
default multi-threaded runtime. Rows marked thread-per-core run on the same layout (one single-threaded runtime per worker).

![Requests per second by route and framework on Linux, after ADR 0027](assets/benchmarks-throughput-linux2.svg)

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
Data and environment: `benchmarks/results/2026-11-26-linux-epyc-2/` (`standard/`, `server-bound/`).

### After the second round (ADR 0028)

Same VM, same protocol, after [ADR 0028](adr/0028-error-path-and-connection-state.md): one-pass error rendering, connection state built on first access and a smaller handler
future. Median of 5 runs of 8 s, quotient to raw Hyper on the default multi-threaded runtime; thread-per-core rows use one single-threaded runtime
per worker.

![Requests per second by route and framework on Linux, after ADR 0028](assets/benchmarks-throughput-linux3.svg)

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


### After the HTTP/1 connection loop (ADR 0029)

Same VM, same protocol, after [ADR 0029](adr/0029-http1-connection-loop.md): a small HTTP/1.1 connection loop on `httparse` serves the plain request itself and
hands everything else to Hyper. Median of 5 runs of 8 s, quotient to raw Hyper on the default multi-threaded runtime.

![Requests per second by route and framework on Linux, after ADR 0029](assets/benchmarks-throughput-linux4.svg)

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


### After building request headers on demand (ADR 0030)

Same VM and protocol, server-bound setup only (2 server workers on 2 pinned vCPUs, 6 load-generator threads, 96 connections; median of 5 runs of 8 s; quotient to the
multi-threaded raw Hyper), after [ADR 0030](adr/0030-lazy-request-headers.md): the request header map is built when a handler asks for it, and the transport writes the request-ID header.

![Requests per second by route and framework on Linux, after ADR 0030](assets/benchmarks-throughput-linux5.svg)

| Server | `GET /` | `GET /json` | `GET /users/42?verbose=true` | `POST /items` (valid) | `POST /items` (422) | `GET /nope` (404) |
|---|---:|---:|---:|---:|---:|---:|
| Hyper (hand-routed) | 1.00× | 1.00× | 1.00× | 1.00× | 1.00× | 1.00× |
| Hyper, thread-per-core | 1.14× | 1.17× | 1.18× | 1.09× | 1.15× | 1.09× |
| Axum 0.8 | 0.91× | 0.81× | 0.81× | 0.86× | 0.89× | 0.87× |
| Actix Web 4.20 | 1.12× | 1.07× | 1.01× | 1.03× | 0.99× | 1.05× |
| **Steelwake** | 1.06× | 1.03× | 1.02× | 1.09× | 0.90× | 0.91× |
| **Steelwake, thread-per-core** | 1.15× | 1.10× | 1.15× | 1.18× | 1.05× | 1.01× |

User CPU per request fell by 0.08–0.52 µs on every route in thread-per-core mode (ADR 0030 has the table). The throughput medians of separate runs on this shared machine
differ by a few percent, so compare the CPU figures first. Steelwake is ahead of Axum on every route in both runtimes and, in thread-per-core mode, ahead of the multi-threaded raw Hyper on all six; against a bare
thread-per-core Hyper it is at 0.92–1.01× on five routes and 1.08× on one, so **the goal of beating every configuration is still not met**; the error routes (`422`, `404`) trail most. Data and environment:
`benchmarks/results/2026-11-27-linux-epyc-5/server-bound/`.

### Two experiments that did not pay (ADR 0031)

An inline request-ID type and a header-map ablation (user CPU per request within ±0.15 µs of the ADR 0030 code, sometimes slower) and a minimal HTTP server on
`io_uring` against the same server on epoll (6 % lower throughput and 0.7 µs more system CPU per request with 96 busy connections) gave no gain, so none of it was
kept. About 80 % of the CPU per request of every server on this setup is the kernel's TCP path (8.8–9.4 µs); the user-space floor of the smallest HTTP server is
about 0.5 µs, against 2.1 µs for a bare Hyper and 2.5–2.7 µs for Steelwake. The standing result is unchanged: ahead of Axum everywhere, ahead of the multi-threaded
Hyper in thread-per-core mode, **not** ahead of a bare thread-per-core Hyper on five routes. Details: [ADR 0031](adr/0031-allocation-and-io-uring-experiments.md).
