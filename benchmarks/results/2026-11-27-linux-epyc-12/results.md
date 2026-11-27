# HTTP/1.1 keep-alive scheduling, JSON extraction and 404 responses

Steelwake won **22/30** races on EPYC 9355P and **30/30** on EPYC-Rome. The preceding commit won 23/30 and 28/30, respectively.

The HTTP/1.1 connection gives other ready tasks a turn after a response when its read buffer is empty. The parser reuses a route match after checking the full request line. Eligible single-argument JSON handlers extract directly from the bounded request bytes. For a missing route without response hooks, the encoder now writes the canonical problem document straight into the output buffer. Each response uses its own request ID.

## Full-field comparison

| Route | EPYC 9355P req/s | Wins | EPYC-Rome req/s | Wins |
|---|---:|---:|---:|---:|
| Plaintext | 364,084 | 4/5 | 186,072 | 5/5 |
| JSON | 391,833 | 3/5 | 187,235 | 5/5 |
| Typed path/query | 353,877 | 4/5 | 180,110 | 5/5 |
| POST (201) | 422,278 | 5/5 | 181,194 | 5/5 |
| POST (422) | 366,920 | 3/5 | 177,162 | 5/5 |
| 404 | 446,284 | 3/5 | 188,594 | 5/5 |

Each of the 30 races compares seven fresh server processes on one route in one repetition. A win requires strictly higher throughput than all six rivals. Rates are five-run throughput medians. Dependency versions, CPU masks, shuffle seed, concurrency, warm-up and duration followed the previous full-field protocol. The same release executables, Fastify packages and Node binary ran on both machines. The benchmark application handlers were unchanged. On GET /json, both Hyper implementations return an existing JSON byte string, while Steelwake constructs and serializes a JSON value per request. On 422 and 404, Steelwake constructs a problem document with the current request ID. The actual response sizes and header names are recorded for every participant. The native toolchains were installed on the build host, EPYC-Rome. [Binary hashes](final.sha256) · [Source hashes](source.sha256) · [Reproduction](../../README.md#reproduce).

Across the two validation runs, 345,361,485 requests returned their expected status. The load generator recorded zero errors. [9355P ranks and raw data](epyc-9355p/results.md) · [Rome ranks and raw data](rome/results.md).

## Candidate selection

Pilots on JSON, invalid POST and 404 used three repetitions per implementation in rotating order. The prior commit is labeled `before`. The first candidate (`yield`) gave other ready connections a turn after a write. The body-only candidate (`body`) passed bounded JSON bytes to the handler under the existing guard. The combined candidate (`both`) used both changes. The last candidate (`exact`) also reused the validated full request-line match and deferred ownership of the buffered body until needed. All candidates used identical benchmark handlers.

The last pilot put the prior commit and the two finalists on the same schedule. Selection prioritized paired wins against the prior commit on the 9355P, then the worst route’s median ratio on that host and paired wins on Rome. The first selection produced the buffered extraction and route-reuse build. It won 20/30 on EPYC 9355P and 29/30 on EPYC-Rome in independent full-field runs. The subsequent direct 404 encoder qualified in its own pilot, then both machines ran a fresh full matrix. The rebuilt final executable matched the accepted pilot binary byte for byte. The headline score reports that final implementation. [First 9355P run](epyc-9355p/first/results.md) · [First Rome run](rome/first/results.md) · [First binary hashes](first/final.sha256). Percentages below are medians of three paired throughput changes against the prior version.

| Host | Finalist | JSON | 422 | 404 | Paired wins |
|---|---|---:|---:|---:|---:|
| EPYC 9355P | `yield` | +0.9% | +1.7% | -2.5% | 5/9 |
| EPYC 9355P | `exact` | +10.2% | +6.9% | -6.4% | 7/9 |
| EPYC-Rome | `yield` | +3.5% | +3.6% | +3.4% | 8/9 |
| EPYC-Rome | `exact` | +7.1% | +8.5% | +2.8% | 8/9 |

EPYC 9355P pilot samples. [body](epyc-9355p/body.jsonl) · [decision](epyc-9355p/decision.jsonl) · [exact](epyc-9355p/exact.jsonl) · [yield](epyc-9355p/yield.jsonl).

EPYC-Rome pilot samples. [body](rome/body.jsonl) · [decision](rome/decision.jsonl) · [exact](rome/exact.jsonl).

## Remaining gaps

Largest observed throughput increase needed to tie the fastest rival, assuming its rate stays fixed.

| Route | EPYC 9355P | EPYC-Rome |
|---|---:|---:|
| Plaintext | 10.6% | 0.0% |
| JSON | 7.3% | 0.0% |
| Typed path/query | 4.4% | 0.0% |
| POST (201) | 0.0% | 0.0% |
| POST (422) | 20.5% | 0.0% |
| 404 | 21.4% | 0.0% |

## Priority routes across successive full-field runs

These are five-run medians from separate seven-participant runs on the same guests. The paired pilot above compares the two code versions more directly. The previous scorecards are available for [EPYC 9355P](../2026-11-27-linux-epyc-11/epyc-9355p/results.md) and [EPYC-Rome](../2026-11-27-linux-epyc-11/confirmation/results.md).

| Guest | Route | Previous req/s | Current req/s | Change | Previous wins | Current wins |
|---|---|---:|---:|---:|---:|---:|
| EPYC 9355P | JSON | 347,164 | 391,833 | +12.9% | 3/5 | 3/5 |
| EPYC 9355P | 422 | 323,448 | 366,920 | +13.4% | 3/5 | 3/5 |
| EPYC 9355P | 404 | 364,637 | 446,284 | +22.4% | 4/5 | 3/5 |
| EPYC-Rome | JSON | 178,238 | 187,235 | +5.0% | 5/5 | 5/5 |
| EPYC-Rome | 422 | 167,028 | 177,162 | +6.1% | 4/5 | 5/5 |
| EPYC-Rome | 404 | 180,794 | 188,594 | +4.3% | 5/5 | 5/5 |

## Repeatability of unchanged rivals

Both full-field comparisons used the same hashes for Hyper and Actix Web, the same participant order, and the same route, connection and CPU settings. For each rival, the 30 values below are the absolute percentage changes in its request rate between corresponding repetitions in the two full-field comparisons. They describe the observed spread across runs.

| Guest | Unchanged rival | Median absolute change | 90th percentile | Largest absolute change |
|---|---|---:|---:|---:|
| EPYC 9355P | Hyper TPC | 6.0% | 24.7% | 34.4% |
| EPYC 9355P | Actix Web | 6.9% | 17.7% | 37.8% |
| EPYC-Rome | Hyper TPC | 2.0% | 4.8% | 9.9% |
| EPYC-Rome | Actix Web | 2.6% | 9.2% | 17.1% |

## Scheduling diagnostics

One connection and one client thread isolate the latency cost of yielding when there is little competing work. A separate 96-connection JSON run counted read, recvfrom and recvmsg returns of EAGAIN on the two dedicated worker threads with perf tracepoints. The syscall runs used no warm-up and counted total read attempts as a positive control. Instrumented rates do not enter the ranking. Each cell is a median across three measurements.

| Guest | Version | One connection req/s | One connection p99 µs | EAGAIN per 96-connection request |
|---|---|---:|---:|---:|
| EPYC 9355P | before | 70,080 | 22 | 0.000 |
| EPYC 9355P | selected | 61,780 | 31 | 0.000 |
| EPYC-Rome | before | 10,962 | 201 | 0.000 |
| EPYC-Rome | selected | 11,344 | 192 | 0.000 |

The kernel counters observed read attempts on both worker threads and no EAGAIN returns in the selected read syscalls for either binary. These samples do not establish fewer failed reads as the reason for the throughput changes.

[9355P single-connection samples](epyc-9355p/single.jsonl) · [9355P tracepoint counts](epyc-9355p/reads.jsonl) · [Rome single-connection samples](rome/single.jsonl) · [Rome tracepoint counts](rome/reads.jsonl).

## Direct 404 encoding experiment

The candidate appended the canonical problem document, including both occurrences of the current request ID, directly to the HTTP/1 write buffer. It reused the normal error path for HEAD, hooks and other response types. To advance, 404 needed at least two paired wins and a 2% median gain on both machines. The maximum allowed median throughput loss on JSON and 422 was 2% on EPYC 9355P and 3% on EPYC-Rome.

## Dedicated worker scheduling experiment

The candidate reduced the number of tasks Tokio ran between I/O checks to 16 on dedicated workers. To advance, each host needed at least six of nine paired wins, a median throughput gain of at least 2% on every priority route and at most a 5% increase in median paired p99 latency. The shorter interval reduced JSON throughput on the 9355P by 14.3% and missed the throughput threshold. The release keeps the standard interval.

For direct 404 encoding the reference is the first full-field build (20/30 on 9355P and 29/30 on Rome). Each percentage is the median of three paired changes. The direct encoder cleared its thresholds on both machines and is included in the final comparison. Its new encoding path handles missing routes. The JSON and 422 samples check for regressions in the rest of the application.

| Experiment | Guest | Route | Throughput change | Paired wins | p99 change |
|---|---|---|---:|---:|---:|
| Direct 404 encoding | EPYC 9355P | JSON | +10.6% | 3/3 | +5.8% |
| Direct 404 encoding | EPYC 9355P | 422 | +9.6% | 3/3 | -5.2% |
| Direct 404 encoding | EPYC 9355P | 404 | +12.6% | 3/3 | +3.2% |
| Direct 404 encoding | EPYC-Rome | JSON | +0.8% | 2/3 | +0.4% |
| Direct 404 encoding | EPYC-Rome | 422 | +0.2% | 2/3 | +1.3% |
| Direct 404 encoding | EPYC-Rome | 404 | +5.3% | 3/3 | -3.7% |
| 16-task I/O interval | EPYC 9355P | JSON | -14.3% | 0/3 | -13.5% |
| 16-task I/O interval | EPYC 9355P | 422 | -7.6% | 1/3 | -18.7% |
| 16-task I/O interval | EPYC 9355P | 404 | +0.3% | 2/3 | -18.4% |
| 16-task I/O interval | EPYC-Rome | JSON | +3.4% | 3/3 | -26.4% |
| 16-task I/O interval | EPYC-Rome | 422 | +2.5% | 2/3 | -16.9% |
| 16-task I/O interval | EPYC-Rome | 404 | -1.7% | 1/3 | -16.3% |

Direct 404 samples. [EPYC 9355P](epyc-9355p/append.jsonl) · [EPYC-Rome](rome/append.jsonl).

Worker scheduling samples. [EPYC 9355P](epyc-9355p/scheduler.jsonl) · [EPYC-Rome](rome/scheduler.jsonl).
