# Full-field HTTP/1.1 results

Seven implementations competed on six routes in five repetitions. Steelwake finished strictly ahead of every rival in **29/30 races**. Each participant ran in a fresh process, with a shuffled order for each race. See [environment.json](environment.json) for build versions and CPU assignments.

| Route | Steelwake req/s | Fastest rival (median req/s) | Difference | First-place finishes | Ranks across repetitions |
|---|---:|---|---:|---:|---|
| GET / | 189,316 | Hyper TPC (173,497) | +9.1% | 5/5 | 1 · 1 · 1 · 1 · 1 |
| GET /json | 177,840 | Hyper TPC (166,592) | +6.8% | 5/5 | 1 · 1 · 1 · 1 · 1 |
| GET /users/42?verbose=true | 174,477 | Hyper TPC (164,726) | +5.9% | 4/5 | 2 · 1 · 1 · 1 · 1 |
| POST /items (201) | 181,042 | Hyper TPC (150,583) | +20.2% | 5/5 | 1 · 1 · 1 · 1 · 1 |
| POST /items (422) | 174,251 | Hyper TPC (162,357) | +7.3% | 5/5 | 1 · 1 · 1 · 1 · 1 |
| GET /nope (404) | 187,399 | Hyper TPC (169,381) | +10.6% | 5/5 | 1 · 1 · 1 · 1 · 1 |

The rival column compares medians. Ranks and first-place counts use individual repetitions.

## Throughput medians (req/s)

| Route | Steelwake TPC | Hyper TPC | Hyper | Axum | Actix Web | Fiber | Fastify |
|---|---:|---:|---:|---:|---:|---:|---:|
| GET / | 189,316 | 173,497 | 165,111 | 130,380 | 162,656 | 127,600 | 22,177 |
| GET /json | 177,840 | 166,592 | 166,006 | 127,685 | 150,242 | 125,386 | 22,026 |
| GET /users/42?verbose=true | 174,477 | 164,726 | 147,543 | 138,638 | 137,865 | 101,476 | 18,729 |
| POST /items (201) | 181,042 | 150,583 | 126,261 | 114,624 | 138,773 | 86,358 | 14,892 |
| POST /items (422) | 174,251 | 162,357 | 141,793 | 127,147 | 143,420 | 117,102 | 12,078 |
| GET /nope (404) | 187,399 | 169,381 | 147,690 | 131,277 | 164,470 | 112,810 | 26,712 |

## Median p99 latency (µs)

Closed-loop latency at 96 connections. Rankings above score throughput.

| Route | Steelwake TPC | Hyper TPC | Hyper | Axum | Actix Web | Fiber | Fastify |
|---|---:|---:|---:|---:|---:|---:|---:|
| GET / | 1,081 | 830 | 1,097 | 1,428 | 926 | 2,077 | 6,771 |
| GET /json | 1,161 | 896 | 1,064 | 1,413 | 999 | 2,312 | 7,007 |
| GET /users/42?verbose=true | 1,194 | 896 | 1,188 | 1,304 | 1,063 | 2,844 | 7,911 |
| POST /items (201) | 1,135 | 1,359 | 1,431 | 1,549 | 1,536 | 3,723 | 10,481 |
| POST /items (422) | 1,184 | 1,265 | 1,249 | 1,441 | 1,432 | 2,398 | 13,849 |
| GET /nope (404) | 1,095 | 860 | 1,161 | 1,298 | 882 | 2,389 | 5,648 |

## Head-to-head counts

| Rival | Steelwake wins in 30 pairs | Rival's sole first-place finishes |
|---|---:|---:|
| Hyper TPC | 29/30 | 1/30 |
| Hyper | 30/30 | 0/30 |
| Axum | 30/30 | 0/30 |
| Actix Web | 30/30 | 0/30 |
| Fiber | 30/30 | 0/30 |
| Fastify | 30/30 | 0/30 |

## Worst observed gap by route

For each route this is the throughput uplift needed to tie the fastest rival in the most unfavorable repetition, holding the rival's measured rate fixed. A strictly higher rate is required for a win.

| Route | Largest increase needed to tie | Rival | Round |
|---|---:|---|---:|
| GET / | 0.0% | Hyper TPC | 5 |
| GET /json | 0.0% | Hyper TPC | 1 |
| GET /users/42?verbose=true | 0.9% | Hyper TPC | 1 |
| POST /items (201) | 0.0% | Hyper TPC | 4 |
| POST /items (422) | 0.0% | Hyper TPC | 2 |
| GET /nope (404) | 0.0% | Hyper TPC | 5 |

## Each race

| Route | Round | Winner | Winner req/s | Steelwake rank | Steelwake req/s |
|---|---:|---|---:|---:|---:|
| GET / | 1 | Steelwake TPC | 193,439 | 1 | 193,439 |
| GET / | 2 | Steelwake TPC | 191,020 | 1 | 191,020 |
| GET / | 3 | Steelwake TPC | 187,962 | 1 | 187,962 |
| GET / | 4 | Steelwake TPC | 189,316 | 1 | 189,316 |
| GET / | 5 | Steelwake TPC | 177,514 | 1 | 177,514 |
| GET /json | 1 | Steelwake TPC | 179,689 | 1 | 179,689 |
| GET /json | 2 | Steelwake TPC | 176,890 | 1 | 176,890 |
| GET /json | 3 | Steelwake TPC | 176,422 | 1 | 176,422 |
| GET /json | 4 | Steelwake TPC | 177,840 | 1 | 177,840 |
| GET /json | 5 | Steelwake TPC | 193,156 | 1 | 193,156 |
| GET /users/42?verbose=true | 1 | Hyper TPC | 173,282 | 2 | 171,780 |
| GET /users/42?verbose=true | 2 | Steelwake TPC | 174,477 | 1 | 174,477 |
| GET /users/42?verbose=true | 3 | Steelwake TPC | 186,928 | 1 | 186,928 |
| GET /users/42?verbose=true | 4 | Steelwake TPC | 188,874 | 1 | 188,874 |
| GET /users/42?verbose=true | 5 | Steelwake TPC | 165,616 | 1 | 165,616 |
| POST /items (201) | 1 | Steelwake TPC | 177,396 | 1 | 177,396 |
| POST /items (201) | 2 | Steelwake TPC | 181,727 | 1 | 181,727 |
| POST /items (201) | 3 | Steelwake TPC | 181,042 | 1 | 181,042 |
| POST /items (201) | 4 | Steelwake TPC | 174,457 | 1 | 174,457 |
| POST /items (201) | 5 | Steelwake TPC | 186,991 | 1 | 186,991 |
| POST /items (422) | 1 | Steelwake TPC | 173,469 | 1 | 173,469 |
| POST /items (422) | 2 | Steelwake TPC | 170,363 | 1 | 170,363 |
| POST /items (422) | 3 | Steelwake TPC | 174,251 | 1 | 174,251 |
| POST /items (422) | 4 | Steelwake TPC | 174,956 | 1 | 174,956 |
| POST /items (422) | 5 | Steelwake TPC | 181,292 | 1 | 181,292 |
| GET /nope (404) | 1 | Steelwake TPC | 187,399 | 1 | 187,399 |
| GET /nope (404) | 2 | Steelwake TPC | 185,051 | 1 | 185,051 |
| GET /nope (404) | 3 | Steelwake TPC | 187,473 | 1 | 187,473 |
| GET /nope (404) | 4 | Steelwake TPC | 197,207 | 1 | 197,207 |
| GET /nope (404) | 5 | Steelwake TPC | 184,455 | 1 | 184,455 |

All 210 samples reported the expected status for every measured response, with zero load-generator errors. Each server also passed the existing benchmark's route checks before measurement. Per-sample latency distributions, server order, status counts and startup time are in [raw.jsonl](raw.jsonl). See [environment.json](environment.json) for settings and versions.

Reproduce on the Linux host from the benchmark workspace with the locked release binaries, installed Fastify dependencies and the built Fiber binary. Run `python3 race.py --out results/<new-directory>`. Build all Rust binaries with `cargo build --release --locked`, install Fastify with `npm ci` in fastify/ and build Fiber with `go build -mod=readonly -o fiber-bench .` in fiber/. The default runner settings reproduce this full-field protocol.

## Throughput margin in each repetition

![Steelwake throughput relative to the fastest rival for each route and repetition](races.svg)
