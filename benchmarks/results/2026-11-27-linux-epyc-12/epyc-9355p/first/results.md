# Full-field HTTP/1.1 results

Seven implementations competed on six routes in five repetitions. Steelwake finished strictly ahead of every rival in **20/30 races**. Each participant ran in a fresh process, with a shuffled order for each race. See [environment.json](environment.json) for build versions and CPU assignments.

| Route | Steelwake req/s | Fastest rival (median req/s) | Difference | First-place finishes | Ranks across repetitions |
|---|---:|---|---:|---:|---|
| GET / | 387,165 | Hyper TPC (363,154) | +6.6% | 2/5 | 2 · 3 · 1 · 2 · 1 |
| GET /json | 380,952 | Actix Web (343,651) | +10.9% | 3/5 | 2 · 1 · 1 · 2 · 1 |
| GET /users/42?verbose=true | 352,865 | Hyper TPC (348,634) | +1.2% | 4/5 | 3 · 1 · 1 · 1 · 1 |
| POST /items (201) | 342,286 | Actix Web (299,905) | +14.1% | 5/5 | 1 · 1 · 1 · 1 · 1 |
| POST /items (422) | 344,043 | Hyper TPC (319,592) | +7.7% | 4/5 | 1 · 1 · 2 · 1 · 1 |
| GET /nope (404) | 377,370 | Hyper TPC (356,162) | +6.0% | 2/5 | 1 · 2 · 1 · 2 · 2 |

The rival column compares medians. Ranks and first-place counts use individual repetitions.

## Throughput medians (req/s)

| Route | Steelwake TPC | Hyper TPC | Hyper | Axum | Actix Web | Fiber | Fastify |
|---|---:|---:|---:|---:|---:|---:|---:|
| GET / | 387,165 | 363,154 | 311,554 | 262,274 | 358,102 | 253,500 | 87,777 |
| GET /json | 380,952 | 333,876 | 275,911 | 241,844 | 343,651 | 221,293 | 78,235 |
| GET /users/42?verbose=true | 352,865 | 348,634 | 282,067 | 235,079 | 292,438 | 209,673 | 82,042 |
| POST /items (201) | 342,286 | 295,994 | 260,470 | 262,369 | 299,905 | 179,543 | 61,681 |
| POST /items (422) | 344,043 | 319,592 | 278,891 | 259,468 | 308,666 | 198,322 | 52,739 |
| GET /nope (404) | 377,370 | 356,162 | 292,686 | 271,532 | 330,050 | 226,564 | 97,185 |

## Median p99 latency (µs)

Closed-loop latency at 96 connections. Rankings above score throughput.

| Route | Steelwake TPC | Hyper TPC | Hyper | Axum | Actix Web | Fiber | Fastify |
|---|---:|---:|---:|---:|---:|---:|---:|
| GET / | 571 | 384 | 552 | 683 | 407 | 1,066 | 1,743 |
| GET /json | 550 | 397 | 609 | 702 | 426 | 1,343 | 1,811 |
| GET /users/42?verbose=true | 582 | 397 | 599 | 732 | 449 | 1,424 | 1,913 |
| POST /items (201) | 601 | 677 | 658 | 667 | 653 | 1,713 | 2,307 |
| POST /items (422) | 569 | 626 | 615 | 681 | 652 | 1,350 | 2,821 |
| GET /nope (404) | 519 | 389 | 591 | 648 | 400 | 1,166 | 1,547 |

## Head-to-head counts

| Rival | Steelwake wins in 30 pairs | Rival's sole first-place finishes |
|---|---:|---:|
| Hyper TPC | 22/30 | 7/30 |
| Hyper | 29/30 | 0/30 |
| Axum | 30/30 | 0/30 |
| Actix Web | 27/30 | 3/30 |
| Fiber | 30/30 | 0/30 |
| Fastify | 30/30 | 0/30 |

## Worst observed gap by route

For each route this is the throughput uplift needed to tie the fastest rival in the most unfavorable repetition, holding the rival's measured rate fixed. A strictly higher rate is required for a win.

| Route | Largest increase needed to tie | Rival | Round |
|---|---:|---|---:|
| GET / | 17.9% | Actix Web | 2 |
| GET /json | 26.8% | Hyper TPC | 1 |
| GET /users/42?verbose=true | 8.1% | Hyper TPC | 1 |
| POST /items (201) | 0.0% | Actix Web | 2 |
| POST /items (422) | 6.2% | Hyper TPC | 3 |
| GET /nope (404) | 7.8% | Hyper TPC | 5 |

## Each race

| Route | Round | Winner | Winner req/s | Steelwake rank | Steelwake req/s |
|---|---:|---|---:|---:|---:|
| GET / | 1 | Hyper TPC | 453,776 | 2 | 403,445 |
| GET / | 2 | Actix Web | 398,504 | 3 | 337,932 |
| GET / | 3 | Steelwake TPC | 440,210 | 1 | 440,210 |
| GET / | 4 | Actix Web | 391,582 | 2 | 354,223 |
| GET / | 5 | Steelwake TPC | 387,165 | 1 | 387,165 |
| GET /json | 1 | Hyper TPC | 483,216 | 2 | 380,952 |
| GET /json | 2 | Steelwake TPC | 431,262 | 1 | 431,262 |
| GET /json | 3 | Steelwake TPC | 459,140 | 1 | 459,140 |
| GET /json | 4 | Hyper TPC | 408,728 | 2 | 347,632 |
| GET /json | 5 | Steelwake TPC | 345,573 | 1 | 345,573 |
| GET /users/42?verbose=true | 1 | Hyper TPC | 360,671 | 3 | 333,520 |
| GET /users/42?verbose=true | 2 | Steelwake TPC | 396,500 | 1 | 396,500 |
| GET /users/42?verbose=true | 3 | Steelwake TPC | 349,752 | 1 | 349,752 |
| GET /users/42?verbose=true | 4 | Steelwake TPC | 352,865 | 1 | 352,865 |
| GET /users/42?verbose=true | 5 | Steelwake TPC | 382,297 | 1 | 382,297 |
| POST /items (201) | 1 | Steelwake TPC | 325,045 | 1 | 325,045 |
| POST /items (201) | 2 | Steelwake TPC | 328,091 | 1 | 328,091 |
| POST /items (201) | 3 | Steelwake TPC | 342,286 | 1 | 342,286 |
| POST /items (201) | 4 | Steelwake TPC | 372,709 | 1 | 372,709 |
| POST /items (201) | 5 | Steelwake TPC | 409,416 | 1 | 409,416 |
| POST /items (422) | 1 | Steelwake TPC | 340,023 | 1 | 340,023 |
| POST /items (422) | 2 | Steelwake TPC | 348,160 | 1 | 348,160 |
| POST /items (422) | 3 | Hyper TPC | 363,808 | 2 | 342,451 |
| POST /items (422) | 4 | Steelwake TPC | 344,043 | 1 | 344,043 |
| POST /items (422) | 5 | Steelwake TPC | 349,609 | 1 | 349,609 |
| GET /nope (404) | 1 | Steelwake TPC | 377,370 | 1 | 377,370 |
| GET /nope (404) | 2 | Actix Web | 384,096 | 2 | 356,469 |
| GET /nope (404) | 3 | Steelwake TPC | 411,788 | 1 | 411,788 |
| GET /nope (404) | 4 | Hyper TPC | 356,162 | 2 | 342,036 |
| GET /nope (404) | 5 | Hyper TPC | 411,214 | 2 | 381,393 |

All 210 samples reported the expected status for every measured response, with zero load-generator errors. Each server also passed the existing benchmark's route checks before measurement. Per-sample latency distributions, server order, status counts and startup time are in [raw.jsonl](raw.jsonl). See [environment.json](environment.json) for settings and versions.

Reproduce on the Linux host from the benchmark workspace with the locked release binaries, installed Fastify dependencies and the built Fiber binary. Run `python3 race.py --out results/<new-directory>`. Build all Rust binaries with `cargo build --release --locked`, install Fastify with `npm ci` in fastify/ and build Fiber with `go build -mod=readonly -o fiber-bench .` in fiber/. The default runner settings reproduce this full-field protocol.

The native programs were built on [EPYC-Rome](../../rome/first/environment.json) and transferred to this VM with Node and the installed Fastify packages. [Verified build files](versions-check.txt).

## Throughput margin in each repetition

![Steelwake throughput relative to the fastest rival for each route and repetition](races.svg)
