# Full-field HTTP/1.1 results

Seven implementations competed on six routes in five repetitions. Steelwake finished strictly ahead of every rival in **23/30 races**. Each participant ran in a fresh process, with a shuffled order for each race. See [environment.json](environment.json) for build versions and CPU assignments.

| Route | Steelwake req/s | Fastest rival (median req/s) | Difference | First-place finishes | Ranks across repetitions |
|---|---:|---|---:|---:|---|
| GET / | 354,698 | Hyper TPC (335,340) | +5.8% | 4/5 | 1 · 1 · 2 · 1 · 1 |
| GET /json | 347,164 | Hyper TPC (345,771) | +0.4% | 3/5 | 2 · 3 · 1 · 1 · 1 |
| GET /users/42?verbose=true | 363,124 | Hyper TPC (340,815) | +6.5% | 5/5 | 1 · 1 · 1 · 1 · 1 |
| POST /items (201) | 334,918 | Hyper TPC (303,312) | +10.4% | 4/5 | 1 · 1 · 1 · 2 · 1 |
| POST /items (422) | 323,448 | Hyper TPC (321,323) | +0.7% | 3/5 | 1 · 2 · 1 · 1 · 2 |
| GET /nope (404) | 364,637 | Hyper TPC (345,073) | +5.7% | 4/5 | 1 · 1 · 2 · 1 · 1 |

The rival column compares medians. Ranks and first-place counts use individual repetitions.

## Throughput medians (req/s)

| Route | Steelwake TPC | Hyper TPC | Hyper | Axum | Actix Web | Fiber | Fastify |
|---|---:|---:|---:|---:|---:|---:|---:|
| GET / | 354,698 | 335,340 | 297,287 | 242,956 | 321,836 | 227,577 | 81,335 |
| GET /json | 347,164 | 345,771 | 290,008 | 252,038 | 317,470 | 221,151 | 82,020 |
| GET /users/42?verbose=true | 363,124 | 340,815 | 270,464 | 237,906 | 294,619 | 201,008 | 76,649 |
| POST /items (201) | 334,918 | 303,312 | 276,214 | 240,028 | 297,722 | 175,042 | 66,574 |
| POST /items (422) | 323,448 | 321,323 | 276,925 | 248,356 | 303,746 | 202,885 | 52,634 |
| GET /nope (404) | 364,637 | 345,073 | 295,193 | 267,438 | 324,963 | 228,176 | 91,651 |

## Median p99 latency (µs)

Closed-loop latency at 96 connections. Rankings above score throughput.

| Route | Steelwake TPC | Hyper TPC | Hyper | Axum | Actix Web | Fiber | Fastify |
|---|---:|---:|---:|---:|---:|---:|---:|
| GET / | 481 | 462 | 632 | 697 | 423 | 1,148 | 1,832 |
| GET /json | 396 | 401 | 587 | 676 | 433 | 1,310 | 1,857 |
| GET /users/42?verbose=true | 398 | 410 | 634 | 727 | 462 | 1,446 | 1,907 |
| POST /items (201) | 419 | 656 | 654 | 705 | 682 | 1,737 | 2,199 |
| POST /items (422) | 420 | 617 | 621 | 698 | 675 | 1,314 | 2,874 |
| GET /nope (404) | 402 | 394 | 602 | 653 | 417 | 1,186 | 1,676 |

## Head-to-head counts

| Rival | Steelwake wins in 30 pairs | Rival's sole first-place finishes |
|---|---:|---:|
| Hyper TPC | 25/30 | 5/30 |
| Hyper | 28/30 | 2/30 |
| Axum | 30/30 | 0/30 |
| Actix Web | 29/30 | 0/30 |
| Fiber | 30/30 | 0/30 |
| Fastify | 30/30 | 0/30 |

## Worst observed gap by route

For each route this is the throughput uplift needed to tie the fastest rival in the most unfavorable repetition, holding the rival's measured rate fixed. A strictly higher rate is required for a win.

| Route | Largest increase needed to tie | Rival | Round |
|---|---:|---|---:|
| GET / | 3.6% | Hyper TPC | 3 |
| GET /json | 12.5% | Hyper TPC | 1 |
| GET /users/42?verbose=true | 0.0% | Hyper TPC | 5 |
| POST /items (201) | 2.6% | Hyper | 4 |
| POST /items (422) | 6.6% | Hyper TPC | 2 |
| GET /nope (404) | 6.9% | Hyper | 3 |

## Each race

| Route | Round | Winner | Winner req/s | Steelwake rank | Steelwake req/s |
|---|---:|---|---:|---:|---:|
| GET / | 1 | Steelwake TPC | 336,021 | 1 | 336,021 |
| GET / | 2 | Steelwake TPC | 354,896 | 1 | 354,896 |
| GET / | 3 | Hyper TPC | 396,606 | 2 | 382,772 |
| GET / | 4 | Steelwake TPC | 341,852 | 1 | 341,852 |
| GET / | 5 | Steelwake TPC | 354,698 | 1 | 354,698 |
| GET /json | 1 | Hyper TPC | 390,419 | 2 | 347,164 |
| GET /json | 2 | Hyper TPC | 345,771 | 3 | 340,133 |
| GET /json | 3 | Steelwake TPC | 344,223 | 1 | 344,223 |
| GET /json | 4 | Steelwake TPC | 410,508 | 1 | 410,508 |
| GET /json | 5 | Steelwake TPC | 356,473 | 1 | 356,473 |
| GET /users/42?verbose=true | 1 | Steelwake TPC | 363,124 | 1 | 363,124 |
| GET /users/42?verbose=true | 2 | Steelwake TPC | 367,724 | 1 | 367,724 |
| GET /users/42?verbose=true | 3 | Steelwake TPC | 351,488 | 1 | 351,488 |
| GET /users/42?verbose=true | 4 | Steelwake TPC | 380,390 | 1 | 380,390 |
| GET /users/42?verbose=true | 5 | Steelwake TPC | 346,928 | 1 | 346,928 |
| POST /items (201) | 1 | Steelwake TPC | 334,918 | 1 | 334,918 |
| POST /items (201) | 2 | Steelwake TPC | 354,157 | 1 | 354,157 |
| POST /items (201) | 3 | Steelwake TPC | 344,840 | 1 | 344,840 |
| POST /items (201) | 4 | Hyper | 341,792 | 2 | 333,262 |
| POST /items (201) | 5 | Steelwake TPC | 329,056 | 1 | 329,056 |
| POST /items (422) | 1 | Steelwake TPC | 317,796 | 1 | 317,796 |
| POST /items (422) | 2 | Hyper TPC | 344,869 | 2 | 323,448 |
| POST /items (422) | 3 | Steelwake TPC | 329,412 | 1 | 329,412 |
| POST /items (422) | 4 | Steelwake TPC | 321,259 | 1 | 321,259 |
| POST /items (422) | 5 | Hyper TPC | 337,634 | 2 | 331,439 |
| GET /nope (404) | 1 | Steelwake TPC | 364,637 | 1 | 364,637 |
| GET /nope (404) | 2 | Steelwake TPC | 472,170 | 1 | 472,170 |
| GET /nope (404) | 3 | Hyper | 376,577 | 2 | 352,257 |
| GET /nope (404) | 4 | Steelwake TPC | 354,077 | 1 | 354,077 |
| GET /nope (404) | 5 | Steelwake TPC | 392,803 | 1 | 392,803 |

All 210 samples reported the expected status for every measured response, with zero load-generator errors. Each server also passed the existing benchmark's route checks before measurement. Per-sample latency distributions, server order, status counts and startup time are in [raw.jsonl](raw.jsonl). See [environment.json](environment.json) for settings and versions.

Reproduce on the Linux host from the benchmark workspace with the locked release binaries, installed Fastify dependencies and the built Fiber binary. Run `python3 race.py --out results/<new-directory>`. Build all Rust binaries with `cargo build --release --locked`, install Fastify with `npm ci` in fastify/ and build Fiber with `go build -mod=readonly -o fiber-bench .` in fiber/. The default runner settings reproduce this full-field protocol.

The Rust and Go toolchain metadata refers to the [build on the first VM](../confirmation/environment.json). The binaries were transferred to this host and checked against the same SHA-256 manifest. [Transfer checks](transfer-check.txt).
