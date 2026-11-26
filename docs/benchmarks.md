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
130k to 163k). The error paths are the slowest (422: 0.69×, 404: 0.76×). No optimisation has been made for this result yet; the next
step is a profile on Linux.

The machine is shared: a few of the sampled seconds in `background-load.log` show other processes briefly on the pinned vCPUs, and the
frequency governor is not under our control. Raw data: `benchmarks/results/2026-11-26-linux-epyc/` in the repository.
