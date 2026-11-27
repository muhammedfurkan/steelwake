# Paired HTTP/1.1 throughput on EPYC-Rome

The target is to exceed hand-routed thread-per-core Hyper in each of five repetitions on every route. Each pair runs fresh server processes on the same shared 16-vCPU VM. Both servers use two workers on CPUs 8–9. The client uses six threads on CPUs 10–15 and 96 persistent connections, without pipelining. Each process is warmed for one second and measured for four. Server order alternates by round and route. The CPU estimates use a 2.5-second window.

Binaries were built in the benchmark workspace from the same lockfile with the release profile. The baseline for the supplemental changing-target run is the preceding working tree from round 8. The standard load generator and application handlers were unchanged. Hyper returns pre-encoded JSON on the JSON GET route and empty error bodies. Steelwake runs its serializer and returns problem documents with request IDs.

## Routing and response construction

Bounded memoization of validated targets, router captures and misses. Reuse cleared content-type header maps and share the immutable missing-route error. [Individual measurements](routes.txt)

| Route | Steelwake req/s | Hyper req/s | Median difference | Paired wins | Worst paired difference | User µs/req (Steelwake / Hyper) |
|---|---:|---:|---:|---:|---:|---:|
| GET / | 185,084 | 166,279 | +11.3% | 4/5 | -3.0% | 1.76 / 2.10 |
| GET /json | 176,034 | 166,267 | +5.9% | 4/5 | -1.7% | 2.06 / 2.18 |
| GET /users/42?verbose=true | 173,211 | 164,807 | +5.1% | 5/5 | +1.0% | 2.33 / 2.43 |
| POST /items (201) | 162,127 | 145,237 | +11.6% | 5/5 | +7.8% | 2.81 / 3.85 |
| POST /items (422) | 165,935 | 155,696 | +6.6% | 4/5 | -0.4% | 2.71 / 3.03 |
| GET /nope (404) | 175,639 | 167,329 | +5.0% | 5/5 | +3.4% | 1.87 / 2.15 |

27/30 paired wins, 40,188,875 measured responses.

## Read buffer reuse

A repeated allowlisted header block for a bodyless request can be replayed from a byte-identical bounded copy. This preserves the socket read allocation. Bodies and generated request IDs belong to the current request. [Individual measurements](reuse.txt)

| Route | Steelwake req/s | Hyper req/s | Median difference | Paired wins | Worst paired difference | User µs/req (Steelwake / Hyper) |
|---|---:|---:|---:|---:|---:|---:|
| GET / | 180,386 | 163,278 | +10.5% | 5/5 | +4.4% | 1.84 / 2.25 |
| GET /json | 175,926 | 167,664 | +4.9% | 3/5 | -2.0% | 2.10 / 2.27 |
| GET /users/42?verbose=true | 169,582 | 164,727 | +2.9% | 3/5 | -2.3% | 2.43 / 2.60 |
| POST /items (201) | 170,297 | 135,638 | +25.6% | 5/5 | +20.4% | 2.56 / 4.19 |
| POST /items (422) | 162,361 | 161,528 | +0.5% | 3/5 | -3.8% | 2.81 / 2.94 |
| GET /nope (404) | 185,352 | 171,000 | +8.4% | 5/5 | +7.1% | 1.77 / 2.11 |

24/30 paired wins, 40,012,704 measured responses.


## Worker permits experiment

The third candidate adds preferred worker permits with a shared overflow pool. The hard in-flight limit still applies, and any worker can borrow idle permits. [Individual measurements](lanes.txt)

| Route | Steelwake req/s | Hyper req/s | Median difference | Paired wins | Worst paired difference | User µs/req (Steelwake / Hyper) |
|---|---:|---:|---:|---:|---:|---:|
| GET / | 183,550 | 171,514 | +7.0% | 5/5 | +1.4% | 1.87 / 2.16 |
| GET /json | 181,207 | 171,535 | +5.6% | 4/5 | -4.3% | 1.94 / 2.19 |
| GET /users/42?verbose=true | 173,269 | 163,647 | +5.9% | 4/5 | -4.8% | 2.24 / 2.46 |
| POST /items (201) | 164,530 | 149,259 | +10.2% | 5/5 | +3.7% | 2.60 / 3.94 |
| POST /items (422) | 161,690 | 167,573 | -3.5% | 3/5 | -7.3% | 2.78 / 2.83 |
| GET /nope (404) | 178,839 | 183,758 | -2.7% | 3/5 | -4.4% | 1.81 / 2.06 |

24/30 paired wins, 40,896,804 measured responses.

## In-place response prefix and transport ID

The connection keeps its encoded prefix in its output buffer and refreshes the date when the second changes. Generated request IDs are stored inline in the transport future and converted to shared strings only for handlers that need a full request head. This candidate uses the original admission counter. [Individual measurements](wire.txt)

| Route | Steelwake req/s | Hyper req/s | Median difference | Paired wins | Worst paired difference | User µs/req (Steelwake / Hyper) |
|---|---:|---:|---:|---:|---:|---:|
| GET / | 179,516 | 167,751 | +7.0% | 4/5 | -0.5% | 1.84 / 2.17 |
| GET /json | 177,305 | 167,298 | +6.0% | 4/5 | -0.3% | 2.04 / 2.13 |
| GET /users/42?verbose=true | 178,694 | 161,708 | +10.5% | 5/5 | +5.5% | 2.22 / 2.52 |
| POST /items (201) | 161,665 | 142,899 | +13.1% | 5/5 | +3.8% | 2.70 / 3.86 |
| POST /items (422) | 160,384 | 159,493 | +0.6% | 3/5 | -8.3% | 2.74 / 3.01 |
| GET /nope (404) | 182,406 | 173,465 | +5.2% | 4/5 | -1.9% | 1.80 / 2.10 |

25/30 paired wins, 40,341,362 measured responses.

## Shared allocations for small JSON and problem bodies

The serializer can hand out disjoint immutable slices of a bounded worker-local scratch allocation. The pilot compared this change with a task yield after a response when no further request bytes were buffered. Yielding was not selected. [Busy pilot](schedule.txt) · [Single-connection pilot](sparse.txt). [Individual measurements](slab.txt)

| Route | Steelwake req/s | Hyper req/s | Median difference | Paired wins | Worst paired difference | User µs/req (Steelwake / Hyper) |
|---|---:|---:|---:|---:|---:|---:|
| GET / | 183,134 | 173,579 | +5.5% | 3/5 | -4.9% | 1.76 / 2.08 |
| GET /json | 177,717 | 169,180 | +5.0% | 3/5 | -4.1% | 2.16 / 2.25 |
| GET /users/42?verbose=true | 169,486 | 160,767 | +5.4% | 3/5 | -17.0% | 2.28 / 2.59 |
| POST /items (201) | 166,159 | 140,552 | +18.2% | 5/5 | +13.9% | 2.60 / 3.95 |
| POST /items (422) | 158,240 | 161,268 | -1.9% | 2/5 | -6.9% | 2.73 / 2.85 |
| GET /nope (404) | 176,080 | 169,108 | +4.1% | 4/5 | -4.8% | 1.83 / 2.23 |

20/30 paired wins, 40,103,939 measured responses.

## Independent result for the selected build

The implementation was fixed before this run. Selection used total paired wins, followed by paired wins on path/query, JSON and missing routes, then the worst paired difference. The selected exploration was routes. Five further repetitions used the same client, worker and timing parameters. Every measured response had its expected HTTP status, with zero load-generator errors. [Raw confirmation](holdout.txt)

| Route | Steelwake req/s | Hyper req/s | Median difference | Paired wins | Worst paired difference | User µs/req (Steelwake / Hyper) |
|---|---:|---:|---:|---:|---:|---:|
| GET / | 173,269 | 163,367 | +6.1% | 4/5 | -3.6% | 1.92 / 2.28 |
| GET /json | 165,086 | 169,814 | -2.8% | 1/5 | -6.1% | 2.22 / 2.17 |
| GET /users/42?verbose=true | 165,403 | 162,635 | +1.7% | 3/5 | -6.3% | 2.31 / 2.63 |
| POST /items (201) | 159,822 | 137,462 | +16.3% | 5/5 | +11.1% | 2.77 / 4.02 |
| POST /items (422) | 162,112 | 159,634 | +1.6% | 3/5 | -5.2% | 2.71 / 2.96 |
| GET /nope (404) | 184,111 | 169,423 | +8.7% | 5/5 | +3.8% | 1.84 / 2.12 |

21/30 paired wins, 39,447,238 measured responses.

## Priority routes versus the preceding build

There were 8,261,539 expected responses. [Samples](baseline.txt)

| Route | Server | Median req/s | Range | Repetitions |
|---|---|---:|---:|---:|
| GET /users/42?verbose=true | tpc:before | 171,783 | 159,439–184,127 | 2 |
| GET /users/42?verbose=true | tpc:selected | 166,383 | 160,777–171,989 | 2 |
| GET /json | tpc:before | 180,010 | 176,225–183,794 | 2 |
| GET /json | tpc:selected | 169,790 | 166,457–173,124 | 2 |
| GET /nope · 404 | tpc:before | 173,542 | 170,789–176,295 | 2 |
| GET /nope · 404 | tpc:selected | 171,182 | 169,130–173,234 | 2 |

## Changing targets and headers

Each connection cycles through 128 user IDs and alternates query values. Every other request supplies a client request ID. The supplemental client patch is stored in the [preceding run](../2026-11-27-linux-epyc-8/mixed-loadgen.patch). There were 5,828,848 expected responses. [Samples](mixed-final.txt)

| Route | Server | Median req/s | Range | Repetitions |
|---|---|---:|---:|---:|
| GET /users/42?verbose=true | tpc:before | 157,705 | 153,036–180,253 | 3 |
| GET /users/42?verbose=true | tpc:selected | 161,679 | 153,643–164,880 | 3 |
| GET /users/42?verbose=true | hyper | 161,742 | 161,263–163,008 | 3 |

## Local worker scheduling pilot

Running connection tasks on a Tokio LocalSet improved the medians on JSON and path/query, but lost all three pairings to the selected build on the missing route. The original worker scheduler was retained for the cross-framework comparison. [Pilot measurements](local-tasks.txt).

## Full framework field

In the separate seven-participant run the selected implementation won 22/30 races. Hyper TPC won seven and Actix Web won one. The workspace was rebuilt together for this run. [All rates, peer counts, ranks, p99 latencies and raw data](field/results.md).
