# Typed path and query dispatch on EPYC-Rome

All standard measurements use the existing unmodified routes, release benchmark lockfile, two thread-per-core workers pinned to vCPUs 8–9, six load-generator threads pinned to vCPUs 10–15 and 96 persistent loopback HTTP/1.1 connections. Hyper is the hand-routed thread-per-core binary. The baseline is the selected working tree from the preceding round. Each sample starts a fresh server process. Percentages compare throughput medians within a wave. The shared VM also runs other services.

## Typed extractor experiment

Path and Query extract directly from the URI and validated router captures for eligible buffered requests. Their deserializers still run inside the guarded handler future. Median throughput across three five-second measurements was 157,712 req/s before and 170,626 req/s after, compared with 166,394 req/s for Hyper. Median user CPU was 3.03, 2.52 and 2.50 µs/request respectively. [Samples](typed.txt)

## Typed extractors and reusable header fields

The next request can reuse framing metadata only after an exact match of the full header section. The new request line is parsed. A maximum of 1,024 input bytes qualify and only allowlisted headers are retained per connection. Four measured seconds after one second of warm-up. Three repetitions with rotating server order. [Samples](combined.txt)

| Route | Before req/s | After req/s | Hyper req/s | After vs before | After vs Hyper | Before / after / Hyper user µs per request |
|---|---:|---:|---:|---:|---:|---:|
| plaintext | 173,558 | 173,741 | 171,915 | +0.1% | +1.1% | 2.30 / 2.01 / 2.29 |
| json | 174,725 | 178,359 | 164,042 | +2.1% | +8.7% | 2.41 / 2.06 / 2.35 |
| path_query | 163,830 | 169,304 | 165,955 | +3.3% | +2.0% | 2.71 / 2.41 / 2.44 |
| post_valid | 153,393 | 161,712 | 141,485 | +5.4% | +14.3% | 3.19 / 2.78 / 3.89 |
| post_invalid | 153,268 | 161,748 | 151,524 | +5.5% | +6.7% | 3.01 / 2.78 / 3.08 |
| not_found | 171,661 | 170,159 | 171,856 | -0.9% | -1.0% | 2.25 / 1.99 / 2.32 |

## Selected build

Adds one borrowed literal route from the immutable router, a validated URI and a bounded standard request line per connection. A URI containing a different query or target is parsed independently. Admission and hooks are evaluated on every request. The existing admission counter is cache-line aligned. Four measured seconds after one second of warm-up. Three repetitions with rotating server order. [Samples](literal.txt)

| Route | Before req/s | After req/s | Hyper req/s | After vs before | After vs Hyper | Before / after / Hyper user µs per request |
|---|---:|---:|---:|---:|---:|---:|
| plaintext | 170,060 | 178,656 | 165,201 | +5.1% | +8.1% | 2.44 / 1.77 / 2.12 |
| json | 168,243 | 183,501 | 173,455 | +9.1% | +5.8% | 2.57 / 2.03 / 2.21 |
| path_query | 163,642 | 165,246 | 162,270 | +1.0% | +1.8% | 2.89 / 2.49 / 2.57 |
| post_valid | 161,351 | 171,925 | 142,638 | +6.6% | +20.5% | 3.22 / 2.46 / 4.03 |
| post_invalid | 158,197 | 171,291 | 153,626 | +8.3% | +11.5% | 3.38 / 2.28 / 3.25 |
| not_found | 173,467 | 175,419 | 169,145 | +1.1% | +3.7% | 2.13 / 1.93 / 2.22 |

The literal-route build was selected before running the independent five-repetition confirmation. A separate admission-sharding prototype was discarded before benchmarking it. The selected build uses the existing global in-flight counter.

## Independent confirmation on the selected binaries

Five repetitions per route with alternating server order, four seconds measured after one second of warm-up. Same worker, affinity, connection and client settings. CPU sampled for 2.5 seconds. All 40,098,266 responses had the expected status. The load generator reported zero errors in 60 samples. [Samples](confirm.txt)

| Route | Steelwake median (min–max) | Hyper median (min–max) | Difference | Paired repetitions ahead | User µs/request (Steelwake / Hyper) |
|---|---:|---:|---:|---:|---:|
| GET / | 182,652 (176,374–185,598) | 169,386 (165,789–176,349) | +7.8% | 5/5 | 1.66 / 2.18 |
| GET /json | 172,563 (162,081–177,683) | 168,470 (165,061–179,035) | +2.4% | 3/5 | 2.04 / 2.15 |
| GET /users/42?verbose=true | 164,008 (159,769–172,635) | 161,420 (154,546–172,748) | +1.6% | 2/5 | 2.69 / 2.53 |
| POST /items (201) | 164,343 (162,758–174,293) | 147,119 (142,847–150,780) | +11.7% | 5/5 | 2.60 / 3.78 |
| POST /items (422) | 170,005 (161,178–172,787) | 157,492 (140,456–163,952) | +7.9% | 5/5 | 2.55 / 2.94 |
| GET /nope (404) | 173,303 (168,102–179,131) | 172,839 (164,366–177,086) | +0.3% | 4/5 | 1.98 / 2.01 |

## Changing URI and headers on each connection

The supplemental client cycles through 128 user IDs, alternates verbose=true/false, and sends a client request ID on every other request. It uses the same number of workers and connections and three four-second measurements per binary. This diagnostic is separate from the six standard routes. There were 5,613,534 successful responses. [Client patch](mixed-loadgen.patch) · [Samples](mixed.txt)

| Server | Median req/s (min–max) | User µs/request |
|---|---:|---:|
| tpc:before | 156,170 (140,443–167,236) | 3.28 |
| tpc:literal | 159,305 (146,691–160,033) | 2.96 |
| hyper | 154,720 (154,158–164,625) | 2.66 |

## Reproduction

From the benchmark workspace, build with `cargo build --release --locked -p steelwake-app -p hyper-raw-tpc -p loadgen`. Run [the confirmation script](reproduce.sh) on the same Linux host with the paths to those three binaries, in that order. The script uses the existing ab4.sh CPU-sampling harness. [Binary hashes](binaries.sha256) and [core source hashes](sources.sha256) identify the measured artifacts.

Validation of the selected source covered 592 passing tests across separate invocations and four ignored tests. The full workspace invocation encountered an intermittent Redis TLS connection initialization failure. All eight tests in the exact same TLS test binary passed in a serial retry. The remaining packages and doc tests passed separately. Core Clippy, formatting and Rust 1.85 library checks passed.
