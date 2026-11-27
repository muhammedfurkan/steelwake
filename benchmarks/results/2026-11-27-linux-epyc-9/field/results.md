# Full-field HTTP/1.1 results

Seven implementations competed on all six routes in five repetitions on the same EPYC-Rome VM. Steelwake finished strictly ahead of every rival in **22/30 races**. Each race ran one fresh process per participant in a seeded shuffled order. The servers shared the same two-vCPU allocation, and the load generator used six separate vCPUs and 96 keep-alive connections. Fastify used one Node process. The Rust servers used two workers and Fiber used `GOMAXPROCS=2`.

| Route | Steelwake req/s | Fastest rival (median req/s) | Difference | First-place finishes | Ranks across repetitions |
|---|---:|---|---:|---:|---|
| GET / | 177,858 | Actix Web (162,812) | +9.2% | 4/5 | 1 · 1 · 1 · 1 · 3 |
| GET /json | 166,385 | Hyper TPC (168,288) | -1.1% | 2/5 | 2 · 1 · 2 · 1 · 2 |
| GET /users/42?verbose=true | 174,288 | Hyper TPC (166,440) | +4.7% | 5/5 | 1 · 1 · 1 · 1 · 1 |
| POST /items (201) | 165,771 | Hyper TPC (147,390) | +12.5% | 5/5 | 1 · 1 · 1 · 1 · 1 |
| POST /items (422) | 158,555 | Hyper TPC (161,036) | -1.5% | 2/5 | 2 · 2 · 2 · 1 · 1 |
| GET /nope (404) | 185,338 | Hyper TPC (170,029) | +9.0% | 4/5 | 1 · 1 · 2 · 1 · 1 |

The rival column compares medians. Ranks and first-place counts use individual repetitions.

## Throughput medians (req/s)

| Route | Steelwake TPC | Hyper TPC | Hyper | Axum | Actix Web | Fiber | Fastify |
|---|---:|---:|---:|---:|---:|---:|---:|
| GET / | 177,858 | 162,220 | 135,249 | 133,582 | 162,812 | 128,520 | 22,892 |
| GET /json | 166,385 | 168,288 | 147,334 | 120,978 | 155,801 | 112,763 | 22,150 |
| GET /users/42?verbose=true | 174,288 | 166,440 | 158,088 | 113,617 | 141,587 | 97,493 | 18,307 |
| POST /items (201) | 165,771 | 147,390 | 125,462 | 110,160 | 136,951 | 81,346 | 15,256 |
| POST /items (422) | 158,555 | 161,036 | 137,594 | 121,164 | 141,128 | 116,237 | 12,474 |
| GET /nope (404) | 185,338 | 170,029 | 142,080 | 149,335 | 166,139 | 111,303 | 27,710 |

## Median p99 latency (µs)

Closed-loop latency at 96 connections. Rankings above score throughput.

| Route | Steelwake TPC | Hyper TPC | Hyper | Axum | Actix Web | Fiber | Fastify |
|---|---:|---:|---:|---:|---:|---:|---:|
| GET / | 836 | 907 | 1,275 | 1,358 | 942 | 2,157 | 6,671 |
| GET /json | 882 | 925 | 1,257 | 1,395 | 950 | 2,499 | 7,029 |
| GET /users/42?verbose=true | 832 | 903 | 1,109 | 1,506 | 1,054 | 2,892 | 7,756 |
| POST /items (201) | 892 | 1,404 | 1,447 | 1,658 | 1,529 | 3,582 | 10,139 |
| POST /items (422) | 946 | 1,283 | 1,281 | 1,498 | 1,487 | 2,460 | 11,751 |
| GET /nope (404) | 811 | 917 | 1,183 | 1,271 | 907 | 2,471 | 5,486 |

## Head-to-head counts

| Rival | Steelwake wins in 30 pairs | Rival's sole first-place finishes |
|---|---:|---:|
| Hyper TPC | 23/30 | 7/30 |
| Hyper | 30/30 | 0/30 |
| Axum | 30/30 | 0/30 |
| Actix Web | 28/30 | 1/30 |
| Fiber | 30/30 | 0/30 |
| Fastify | 30/30 | 0/30 |

## Worst observed gap by route

For each route this is the throughput uplift needed to tie the fastest rival in the most unfavorable repetition, holding the rival's measured rate fixed. A strictly higher rate is required for a win.

| Route | Largest increase needed to tie | Rival | Round |
|---|---:|---|---:|
| GET / | 8.0% | Hyper TPC | 5 |
| GET /json | 4.7% | Hyper TPC | 1 |
| GET /users/42?verbose=true | 0.0% | Hyper TPC | 4 |
| POST /items (201) | 0.0% | Hyper TPC | 1 |
| POST /items (422) | 7.3% | Hyper TPC | 2 |
| GET /nope (404) | 0.1% | Hyper TPC | 3 |

## Each race

| Route | Round | Winner | Winner req/s | Steelwake rank | Steelwake req/s |
|---|---:|---|---:|---:|---:|
| GET / | 1 | Steelwake TPC | 188,361 | 1 | 188,361 |
| GET / | 2 | Steelwake TPC | 175,365 | 1 | 175,365 |
| GET / | 3 | Steelwake TPC | 182,964 | 1 | 182,964 |
| GET / | 4 | Steelwake TPC | 177,858 | 1 | 177,858 |
| GET / | 5 | Hyper TPC | 171,775 | 3 | 159,118 |
| GET /json | 1 | Hyper TPC | 173,432 | 2 | 165,677 |
| GET /json | 2 | Steelwake TPC | 181,071 | 1 | 181,071 |
| GET /json | 3 | Hyper TPC | 173,580 | 2 | 166,385 |
| GET /json | 4 | Steelwake TPC | 180,592 | 1 | 180,592 |
| GET /json | 5 | Actix Web | 160,950 | 2 | 160,247 |
| GET /users/42?verbose=true | 1 | Steelwake TPC | 174,288 | 1 | 174,288 |
| GET /users/42?verbose=true | 2 | Steelwake TPC | 179,220 | 1 | 179,220 |
| GET /users/42?verbose=true | 3 | Steelwake TPC | 175,682 | 1 | 175,682 |
| GET /users/42?verbose=true | 4 | Steelwake TPC | 168,582 | 1 | 168,582 |
| GET /users/42?verbose=true | 5 | Steelwake TPC | 166,953 | 1 | 166,953 |
| POST /items (201) | 1 | Steelwake TPC | 157,324 | 1 | 157,324 |
| POST /items (201) | 2 | Steelwake TPC | 163,352 | 1 | 163,352 |
| POST /items (201) | 3 | Steelwake TPC | 170,592 | 1 | 170,592 |
| POST /items (201) | 4 | Steelwake TPC | 168,149 | 1 | 168,149 |
| POST /items (201) | 5 | Steelwake TPC | 165,771 | 1 | 165,771 |
| POST /items (422) | 1 | Hyper TPC | 155,941 | 2 | 151,730 |
| POST /items (422) | 2 | Hyper TPC | 170,186 | 2 | 158,555 |
| POST /items (422) | 3 | Hyper TPC | 161,036 | 2 | 157,790 |
| POST /items (422) | 4 | Steelwake TPC | 177,722 | 1 | 177,722 |
| POST /items (422) | 5 | Steelwake TPC | 165,106 | 1 | 165,106 |
| GET /nope (404) | 1 | Steelwake TPC | 185,338 | 1 | 185,338 |
| GET /nope (404) | 2 | Steelwake TPC | 188,635 | 1 | 188,635 |
| GET /nope (404) | 3 | Hyper TPC | 178,131 | 2 | 178,014 |
| GET /nope (404) | 4 | Steelwake TPC | 188,488 | 1 | 188,488 |
| GET /nope (404) | 5 | Steelwake TPC | 184,862 | 1 | 184,862 |

All 210 samples reported the expected status for every measured response, with zero load-generator errors. Each server also passed the existing benchmark's route checks before measurement. Per-sample latency distributions, server order, status counts and startup time are in [raw.jsonl](raw.jsonl). See [environment.json](environment.json) for settings and versions.

Reproduce on the Linux host from the benchmark workspace with the locked release binaries, installed Fastify dependencies and the built Fiber binary. Run `python3 race.py --out results/<new-directory>`. Build all Rust binaries with `cargo build --release --locked`, install Fastify with `npm ci` in fastify/ and build Fiber with `go build -mod=readonly -o fiber-bench .` in fiber/. The default runner settings reproduce this full-field protocol.

## What the remaining gap costs

The largest observed losses would have required more than 8.0% extra throughput on plaintext, 7.3% on the validation error and 4.7% on JSON to overtake the winner at its recorded speed (percentages rounded). The missing-route loss was about 0.1%. Typed path/query and valid POST placed first five times each.

The validation error had the lowest median relative to the fastest rival. A separate three-second user-mode profile collected 513 Steelwake samples and 547 Hyper samples. The Steelwake HTTP/1.1 connection-loop coroutine accounted for 16.18% of its samples, including inlined work. The profile does not isolate one function that explains the throughput gap. [Demangled profile](profile.txt).

In a separate JSON diagnostic, the Steelwake handler serialized a typed response struct instead of constructing a generic JSON value. It serialized the current response on every call. Median throughput increased from 172,765 to 179,035 req/s (+3.6%). Hyper reached 170,839 req/s in that diagnostic. The typed handler won all three pairings against both binaries. The official 210 samples above use the original handler. [Diagnostic samples](../typed-json.txt) · [Exact diagnostic source change](../typed-json-diagnostic.patch).
