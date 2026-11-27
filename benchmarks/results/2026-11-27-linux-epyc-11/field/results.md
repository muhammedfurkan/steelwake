# Full-field HTTP/1.1 results

Seven implementations competed on six routes in five repetitions. Steelwake finished strictly ahead of every rival in **26/30 races**. Each participant ran in a fresh process, with a shuffled order for each race. See [environment.json](environment.json) for build versions and CPU assignments.

| Route | Steelwake req/s | Fastest rival (median req/s) | Difference | First-place finishes | Ranks across repetitions |
|---|---:|---|---:|---:|---|
| GET / | 188,973 | Hyper TPC (175,963) | +7.4% | 5/5 | 1 · 1 · 1 · 1 · 1 |
| GET /json | 184,538 | Hyper TPC (175,229) | +5.3% | 4/5 | 2 · 1 · 1 · 1 · 1 |
| GET /users/42?verbose=true | 182,684 | Hyper TPC (167,489) | +9.1% | 5/5 | 1 · 1 · 1 · 1 · 1 |
| POST /items (201) | 172,437 | Hyper TPC (149,062) | +15.7% | 5/5 | 1 · 1 · 1 · 1 · 1 |
| POST /items (422) | 165,423 | Hyper TPC (161,360) | +2.5% | 4/5 | 1 · 1 · 2 · 1 · 1 |
| GET /nope (404) | 186,919 | Hyper TPC (176,602) | +5.8% | 3/5 | 1 · 2 · 1 · 2 · 1 |

The rival column compares medians. Ranks and first-place counts use individual repetitions.

## Throughput medians (req/s)

| Route | Steelwake TPC | Hyper TPC | Hyper | Axum | Actix Web | Fiber | Fastify |
|---|---:|---:|---:|---:|---:|---:|---:|
| GET / | 188,973 | 175,963 | 150,721 | 144,416 | 167,930 | 124,469 | 23,932 |
| GET /json | 184,538 | 175,229 | 158,460 | 117,800 | 162,118 | 106,337 | 23,658 |
| GET /users/42?verbose=true | 182,684 | 167,489 | 141,914 | 118,393 | 144,162 | 99,615 | 20,507 |
| POST /items (201) | 172,437 | 149,062 | 127,841 | 113,273 | 139,090 | 84,650 | 14,572 |
| POST /items (422) | 165,423 | 161,360 | 141,166 | 119,456 | 145,651 | 100,135 | 12,981 |
| GET /nope (404) | 186,919 | 176,602 | 165,390 | 133,360 | 168,015 | 113,046 | 27,997 |

## Median p99 latency (µs)

Closed-loop latency at 96 connections. Rankings above score throughput.

| Route | Steelwake TPC | Hyper TPC | Hyper | Axum | Actix Web | Fiber | Fastify |
|---|---:|---:|---:|---:|---:|---:|---:|
| GET / | 796 | 838 | 1,173 | 1,257 | 896 | 2,200 | 6,570 |
| GET /json | 821 | 841 | 1,092 | 1,432 | 918 | 2,685 | 6,773 |
| GET /users/42?verbose=true | 809 | 878 | 1,216 | 1,469 | 994 | 2,829 | 7,653 |
| POST /items (201) | 869 | 1,380 | 1,399 | 1,594 | 1,480 | 3,471 | 10,816 |
| POST /items (422) | 880 | 1,251 | 1,274 | 1,531 | 1,449 | 2,832 | 12,640 |
| GET /nope (404) | 804 | 817 | 1,067 | 1,285 | 883 | 2,374 | 5,708 |

## Head-to-head counts

| Rival | Steelwake wins in 30 pairs | Rival's sole first-place finishes |
|---|---:|---:|
| Hyper TPC | 26/30 | 4/30 |
| Hyper | 30/30 | 0/30 |
| Axum | 30/30 | 0/30 |
| Actix Web | 30/30 | 0/30 |
| Fiber | 30/30 | 0/30 |
| Fastify | 30/30 | 0/30 |

## Worst observed gap by route

For each route this is the throughput uplift needed to tie the fastest rival in the most unfavorable repetition, holding the rival's measured rate fixed. A strictly higher rate is required for a win.

| Route | Largest increase needed to tie | Rival | Round |
|---|---:|---|---:|
| GET / | 0.0% | Hyper TPC | 3 |
| GET /json | 2.7% | Hyper TPC | 1 |
| GET /users/42?verbose=true | 0.0% | Hyper | 1 |
| POST /items (201) | 0.0% | Hyper TPC | 2 |
| POST /items (422) | 1.9% | Hyper TPC | 3 |
| GET /nope (404) | 8.0% | Hyper TPC | 2 |

## Each race

| Route | Round | Winner | Winner req/s | Steelwake rank | Steelwake req/s |
|---|---:|---|---:|---:|---:|
| GET / | 1 | Steelwake TPC | 188,973 | 1 | 188,973 |
| GET / | 2 | Steelwake TPC | 183,838 | 1 | 183,838 |
| GET / | 3 | Steelwake TPC | 182,208 | 1 | 182,208 |
| GET / | 4 | Steelwake TPC | 192,426 | 1 | 192,426 |
| GET / | 5 | Steelwake TPC | 189,926 | 1 | 189,926 |
| GET /json | 1 | Hyper TPC | 177,882 | 2 | 173,234 |
| GET /json | 2 | Steelwake TPC | 192,347 | 1 | 192,347 |
| GET /json | 3 | Steelwake TPC | 184,538 | 1 | 184,538 |
| GET /json | 4 | Steelwake TPC | 179,994 | 1 | 179,994 |
| GET /json | 5 | Steelwake TPC | 186,580 | 1 | 186,580 |
| GET /users/42?verbose=true | 1 | Steelwake TPC | 174,154 | 1 | 174,154 |
| GET /users/42?verbose=true | 2 | Steelwake TPC | 178,488 | 1 | 178,488 |
| GET /users/42?verbose=true | 3 | Steelwake TPC | 188,558 | 1 | 188,558 |
| GET /users/42?verbose=true | 4 | Steelwake TPC | 188,402 | 1 | 188,402 |
| GET /users/42?verbose=true | 5 | Steelwake TPC | 182,684 | 1 | 182,684 |
| POST /items (201) | 1 | Steelwake TPC | 178,198 | 1 | 178,198 |
| POST /items (201) | 2 | Steelwake TPC | 174,262 | 1 | 174,262 |
| POST /items (201) | 3 | Steelwake TPC | 171,312 | 1 | 171,312 |
| POST /items (201) | 4 | Steelwake TPC | 169,232 | 1 | 169,232 |
| POST /items (201) | 5 | Steelwake TPC | 172,437 | 1 | 172,437 |
| POST /items (422) | 1 | Steelwake TPC | 165,423 | 1 | 165,423 |
| POST /items (422) | 2 | Steelwake TPC | 164,490 | 1 | 164,490 |
| POST /items (422) | 3 | Hyper TPC | 161,360 | 2 | 158,372 |
| POST /items (422) | 4 | Steelwake TPC | 168,284 | 1 | 168,284 |
| POST /items (422) | 5 | Steelwake TPC | 185,212 | 1 | 185,212 |
| GET /nope (404) | 1 | Steelwake TPC | 186,919 | 1 | 186,919 |
| GET /nope (404) | 2 | Hyper TPC | 195,718 | 2 | 181,142 |
| GET /nope (404) | 3 | Steelwake TPC | 189,426 | 1 | 189,426 |
| GET /nope (404) | 4 | Hyper TPC | 186,771 | 2 | 181,136 |
| GET /nope (404) | 5 | Steelwake TPC | 189,148 | 1 | 189,148 |

All 210 samples reported the expected status for every measured response, with zero load-generator errors. Each server also passed the existing benchmark's route checks before measurement. Per-sample latency distributions, server order, status counts and startup time are in [raw.jsonl](raw.jsonl). See [environment.json](environment.json) for settings and versions.

Reproduce on the Linux host from the benchmark workspace with the locked release binaries, installed Fastify dependencies and the built Fiber binary. Run `python3 race.py --out results/<new-directory>`. Build all Rust binaries with `cargo build --release --locked`, install Fastify with `npm ci` in fastify/ and build Fiber with `go build -mod=readonly -o fiber-bench .` in fiber/. The default runner settings reproduce this full-field protocol.
