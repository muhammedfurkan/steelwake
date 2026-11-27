# Compact response completion on HTTP/1.1

Steelwake finished first in **28/30 races** in a fresh seven-server confirmation after selecting the implementation. The preceding release recorded 25/30. [The race table](confirmation/results.md) gives the throughput and rank in each repetition.

The preceding release is commit `c48fa50`. Each server was built from the repository manifests and lockfiles. On EPYC-Rome all seven ran on vCPUs 8–9, with six client threads on 10–15, 96 persistent connections and unchanged handlers. A race is one route in one repetition. A first place is strict: the request rate must exceed all six rivals.

## Compact response path

26/30 wins. [All ranks, throughput, p99 latency and raw measurements](field/results.md).

## Compact transport versus the prior commit

The encoder can consume an ordinary buffered handler response directly. Custom headers, extensions, HEAD semantics and unrecognized statuses retain full HTTP handling. Each row uses three interleaved pairs on EPYC-Rome. This pilot used the first compact build. The independent confirmation used a rebuild with the encoder helper factored out. [Pilot binary hashes](candidate.sha256). [Samples](ab.txt).

| Route | Before req/s | After req/s | Difference | Paired wins |
|---|---:|---:|---:|---:|
| JSON | 180,812 | 177,084 | -2.1% | 2/3 |
| POST (422) | 174,502 | 177,979 | +2.0% | 3/3 |
| 404 | 183,202 | 198,930 | +8.6% | 3/3 |
| Plaintext | 181,692 | 192,595 | +6.0% | 3/3 |

## Follow-up pilot

The second implementation reserves space ahead of serialized JSON so headers and body can be sent in a single write without copying the payload into the header buffer. It also reuses storage for unattached static errors, and uses a canonical error template for missing routes. It qualified for a second full-field run only with at least six of nine paired wins over the first build, two priority routes up by at least 2% and none down by more than 2%. [Samples](error.txt).

| Route | Before req/s | After req/s | Difference | Paired wins |
|---|---:|---:|---:|---:|
| JSON | 183,079 | 179,874 | -1.8% | 2/3 |
| POST (422) | 172,238 | 170,725 | -0.9% | 2/3 |
| 404 | 194,481 | 190,150 | -2.2% | 1/3 |

## Request ID experiment

The third candidate generated the same keyed ID into storage that lives for the request. A handler needing an owned request head receives a shared string. This removes the shared-string allocation for generated IDs on direct handlers. The threshold for another full-field run was a minimum median ratio of 0.98 on all three routes, plus either the six-win/two-improvement threshold above or nine wins against Hyper. [Samples](id.txt).

| Route | Before req/s | After req/s | Difference | Paired wins |
|---|---:|---:|---:|---:|
| JSON | 179,341 | 178,810 | -0.3% | 1/3 |
| POST (422) | 167,750 | 169,904 | +1.3% | 2/3 |
| 404 | 197,199 | 182,571 | -7.4% | 1/3 |

## Worker affinity diagnostic

A separate diagnostic pinned each dedicated worker to a different CPU within the same two-vCPU allocation. The repository runners and framework defaults were kept for the scored races. Medians in req/s. [Samples](affinity.txt).

| Route | Steelwake shared mask | Steelwake one CPU per worker | Hyper shared mask | Hyper one CPU per worker |
|---|---:|---:|---:|---:|
| JSON | 179,126 | 182,258 | 169,321 | 178,655 |
| POST (422) | 167,694 | 180,912 | 167,418 | 172,499 |
| 404 | 195,721 | 188,224 | 174,957 | 176,950 |

## Independent confirmation

The compact implementation finished first in 26/30 selection races. The alternate frame and request-ID implementations did not pass their pilot thresholds. The chosen implementation was frozen, rebuilt, and tested against all six competitors in five fresh repetitions, producing **28/30** outright wins. There were 106,697,976 measured responses with the expected status and zero load-generator errors. [Full confirmation and raw samples](confirmation/results.md) · [Measured binary hashes](final-binaries.sha256) · [Core source hashes](final-sources.sha256).

The two static response metadata paths retain the normal HTTP semantics for custom headers, status codes, HEAD requests and handover. Standard buffered responses complete directly in the connection encoder. On this x86-64 Linux release build, `size_of::<steelwake_core::Response>()` fell from 168 to 64 bytes. This is the inline value size. Custom responses that need mutable HTTP parts can incur an additional boxed allocation.

Reproduce from the benchmark workspace using the [published procedure](../../README.md#reproduce).

## CPU time per request on EPYC-Rome

Three additional pairs used the same affinity and workload as the scored races. The harness sampled server process CPU for 2.5 seconds and divided by the estimated request count in that window. Values are medians in microseconds per request. [Samples](final-cost.txt).

| Route | Steelwake user | Steelwake system | Hyper TPC user | Hyper TPC system |
|---|---:|---:|---:|---:|
| JSON | 1.91 | 9.24 | 2.18 | 9.95 |
| 422 | 2.45 | 9.69 | 2.90 | 10.00 |
| 404 | 1.54 | 9.11 | 2.10 | 9.66 |

In a separate five-second CPU profile of the selected Steelwake process serving 422 responses, 1,163 of 1,484 samples landed in the kernel (78%). This suggests investigating socket I/O and wakeups alongside the validator. The profile measures CPU time on this guest and does not isolate the cause of a lost race. [Profile counts](profile-422.txt).

## Additional Linux VM

On an 8-vCPU AMD EPYC 9355P KVM guest the unchanged binaries won 23/30 races. Their hashes and the Fastify lockfile matched the primary host before measurement. The same Node executable was copied with the installed Fastify packages. CPUs 0–1 served requests and 2–7 generated load. The Rust and Go builds took place on the primary host. [Rankings and raw results](epyc-9355p/results.md) · [Transfer checks](epyc-9355p/transfer-check.txt).

The following medians compare the preceding commit with the selected version on the 9355P guest. [Samples](epyc-9355p/ab.txt).

| Route | Before req/s | Selected req/s | Change |
|---|---:|---:|---:|
| GET /json | 341,250 | 379,495 | +11.2% |
| POST /items (422) | 319,793 | 345,430 | +8.0% |
| GET / | 360,120 | 348,953 | -3.1% |
| GET /nope (404) | 349,834 | 358,701 | +2.5% |

## Additional diagnostics

On EPYC-Rome, changing the dedicated worker runtime to check the I/O driver every 128 tasks changed the throughput median by -6.7% for JSON (1/3 paired wins), -1.1% for 422 (1/3 paired wins), -3.8% for 404 (1/3 paired wins). The candidate missed the pilot threshold of a 2% gain and two paired wins on each route. The release uses the existing Tokio setting. [Samples](interval.txt).

On EPYC 9355P, serializing a typed Rust response struct in the JSON handler produced a median of 352,946 req/s across three repetitions. The canonical handler using a JSON value reached 339,684 and Hyper TPC reached 335,176. Because this changes the benchmark application, these samples are reported separately from the 30 races. [Samples](epyc-9355p/typed-json.txt) · [Handler diff](../2026-11-27-linux-epyc-9/typed-json-diagnostic.patch).
