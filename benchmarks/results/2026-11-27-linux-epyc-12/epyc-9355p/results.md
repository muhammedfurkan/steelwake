# Full-field HTTP/1.1 results

Seven implementations competed on six routes in five repetitions. Steelwake finished strictly ahead of every rival in **22/30 races**. Each participant ran in a fresh process, with a shuffled order for each race. See [environment.json](environment.json) for build versions and CPU assignments.

| Route | Steelwake req/s | Fastest rival (median req/s) | Difference | First-place finishes | Ranks across repetitions |
|---|---:|---|---:|---:|---|
| GET / | 364,084 | Hyper TPC (343,058) | +6.1% | 4/5 | 1 · 1 · 1 · 2 · 1 |
| GET /json | 391,833 | Actix Web (361,083) | +8.5% | 3/5 | 1 · 2 · 1 · 1 · 3 |
| GET /users/42?verbose=true | 353,877 | Hyper TPC (337,473) | +4.9% | 4/5 | 1 · 1 · 1 · 2 · 1 |
| POST /items (201) | 422,278 | Hyper TPC (311,643) | +35.5% | 5/5 | 1 · 1 · 1 · 1 · 1 |
| POST /items (422) | 366,920 | Hyper TPC (385,902) | -4.9% | 3/5 | 3 · 1 · 1 · 2 · 1 |
| GET /nope (404) | 446,284 | Hyper TPC (394,001) | +13.3% | 3/5 | 1 · 2 · 1 · 1 · 4 |

The rival column compares medians. Ranks and first-place counts use individual repetitions.

## Throughput medians (req/s)

| Route | Steelwake TPC | Hyper TPC | Hyper | Axum | Actix Web | Fiber | Fastify |
|---|---:|---:|---:|---:|---:|---:|---:|
| GET / | 364,084 | 343,058 | 276,978 | 257,155 | 333,818 | 250,497 | 87,856 |
| GET /json | 391,833 | 346,027 | 283,712 | 289,559 | 361,083 | 204,794 | 81,058 |
| GET /users/42?verbose=true | 353,877 | 337,473 | 280,552 | 225,553 | 299,814 | 194,056 | 77,784 |
| POST /items (201) | 422,278 | 311,643 | 265,882 | 254,294 | 304,998 | 186,471 | 63,643 |
| POST /items (422) | 366,920 | 385,902 | 295,388 | 268,578 | 348,912 | 211,480 | 53,723 |
| GET /nope (404) | 446,284 | 394,001 | 326,730 | 295,271 | 335,762 | 251,142 | 111,612 |

## Median p99 latency (µs)

Closed-loop latency at 96 connections. Rankings above score throughput.

| Route | Steelwake TPC | Hyper TPC | Hyper | Axum | Actix Web | Fiber | Fastify |
|---|---:|---:|---:|---:|---:|---:|---:|
| GET / | 568 | 401 | 635 | 691 | 419 | 1,087 | 1,728 |
| GET /json | 555 | 394 | 587 | 640 | 427 | 1,375 | 1,807 |
| GET /users/42?verbose=true | 571 | 401 | 594 | 741 | 457 | 1,458 | 1,822 |
| POST /items (201) | 564 | 665 | 676 | 670 | 654 | 1,664 | 2,347 |
| POST /items (422) | 550 | 586 | 570 | 637 | 640 | 1,351 | 2,696 |
| GET /nope (404) | 496 | 387 | 537 | 630 | 402 | 1,125 | 1,563 |

## Head-to-head counts

| Rival | Steelwake wins in 30 pairs | Rival's sole first-place finishes |
|---|---:|---:|
| Hyper TPC | 25/30 | 4/30 |
| Hyper | 27/30 | 2/30 |
| Axum | 29/30 | 0/30 |
| Actix Web | 27/30 | 2/30 |
| Fiber | 30/30 | 0/30 |
| Fastify | 30/30 | 0/30 |

## Worst observed gap by route

For each route this is the throughput uplift needed to tie the fastest rival in the most unfavorable repetition, holding the rival's measured rate fixed. A strictly higher rate is required for a win.

| Route | Largest increase needed to tie | Rival | Round |
|---|---:|---|---:|
| GET / | 10.6% | Actix Web | 4 |
| GET /json | 7.3% | Hyper TPC | 5 |
| GET /users/42?verbose=true | 4.4% | Hyper | 4 |
| POST /items (201) | 0.0% | Axum | 5 |
| POST /items (422) | 20.5% | Hyper TPC | 1 |
| GET /nope (404) | 21.4% | Hyper | 5 |

## Each race

| Route | Round | Winner | Winner req/s | Steelwake rank | Steelwake req/s |
|---|---:|---|---:|---:|---:|
| GET / | 1 | Steelwake TPC | 364,084 | 1 | 364,084 |
| GET / | 2 | Steelwake TPC | 352,427 | 1 | 352,427 |
| GET / | 3 | Steelwake TPC | 351,169 | 1 | 351,169 |
| GET / | 4 | Actix Web | 539,631 | 2 | 487,701 |
| GET / | 5 | Steelwake TPC | 375,506 | 1 | 375,506 |
| GET /json | 1 | Steelwake TPC | 391,833 | 1 | 391,833 |
| GET /json | 2 | Actix Web | 380,876 | 2 | 368,976 |
| GET /json | 3 | Steelwake TPC | 363,062 | 1 | 363,062 |
| GET /json | 4 | Steelwake TPC | 492,274 | 1 | 492,274 |
| GET /json | 5 | Hyper TPC | 423,199 | 3 | 394,443 |
| GET /users/42?verbose=true | 1 | Steelwake TPC | 377,248 | 1 | 377,248 |
| GET /users/42?verbose=true | 2 | Steelwake TPC | 351,614 | 1 | 351,614 |
| GET /users/42?verbose=true | 3 | Steelwake TPC | 353,877 | 1 | 353,877 |
| GET /users/42?verbose=true | 4 | Hyper | 358,578 | 2 | 343,347 |
| GET /users/42?verbose=true | 5 | Steelwake TPC | 530,710 | 1 | 530,710 |
| POST /items (201) | 1 | Steelwake TPC | 422,278 | 1 | 422,278 |
| POST /items (201) | 2 | Steelwake TPC | 402,783 | 1 | 402,783 |
| POST /items (201) | 3 | Steelwake TPC | 349,824 | 1 | 349,824 |
| POST /items (201) | 4 | Steelwake TPC | 428,122 | 1 | 428,122 |
| POST /items (201) | 5 | Steelwake TPC | 435,191 | 1 | 435,191 |
| POST /items (422) | 1 | Hyper TPC | 394,139 | 3 | 327,125 |
| POST /items (422) | 2 | Steelwake TPC | 345,674 | 1 | 345,674 |
| POST /items (422) | 3 | Steelwake TPC | 404,114 | 1 | 404,114 |
| POST /items (422) | 4 | Hyper TPC | 401,624 | 2 | 366,920 |
| POST /items (422) | 5 | Steelwake TPC | 446,013 | 1 | 446,013 |
| GET /nope (404) | 1 | Steelwake TPC | 464,778 | 1 | 464,778 |
| GET /nope (404) | 2 | Hyper TPC | 394,001 | 2 | 380,660 |
| GET /nope (404) | 3 | Steelwake TPC | 446,284 | 1 | 446,284 |
| GET /nope (404) | 4 | Steelwake TPC | 493,938 | 1 | 493,938 |
| GET /nope (404) | 5 | Hyper | 502,508 | 4 | 413,992 |

All 210 samples reported the expected status for every measured response, with zero load-generator errors. Each server also passed the existing benchmark's route checks before measurement. Per-sample latency distributions, server order, status counts and startup time are in [raw.jsonl](raw.jsonl). See [environment.json](environment.json) for settings and versions.

Reproduce on the Linux host from the benchmark workspace with the locked release binaries, installed Fastify dependencies and the built Fiber binary. Run `python3 race.py --out results/<new-directory>`. Build all Rust binaries with `cargo build --release --locked`, install Fastify with `npm ci` in fastify/ and build Fiber with `go build -mod=readonly -o fiber-bench .` in fiber/. The default runner settings reproduce this full-field protocol.

The native programs were built on [EPYC-Rome](../rome/environment.json) and transferred to this VM with Node and the installed Fastify packages. [Verified build files](versions-check.txt).

## Throughput margin in each repetition

![Steelwake throughput relative to the fastest rival for each route and repetition](races.svg)
