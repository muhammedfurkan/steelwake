# Full-field HTTP/1.1 results

Seven implementations competed on six routes in five repetitions. Steelwake finished strictly ahead of every rival in **25/30 races**. Each participant ran in a fresh process, with a shuffled order for each race. See [environment.json](environment.json) for build versions and CPU assignments.

| Route | Steelwake req/s | Fastest rival (median req/s) | Difference | First-place finishes | Ranks across repetitions |
|---|---:|---|---:|---:|---|
| GET / | 189,105 | Hyper TPC (170,520) | +10.9% | 5/5 | 1 · 1 · 1 · 1 · 1 |
| GET /json | 179,376 | Hyper TPC (168,560) | +6.4% | 3/5 | 1 · 2 · 1 · 2 · 1 |
| GET /users/42?verbose=true | 176,632 | Hyper TPC (162,952) | +8.4% | 5/5 | 1 · 1 · 1 · 1 · 1 |
| POST /items (201) | 165,486 | Hyper TPC (139,249) | +18.8% | 5/5 | 1 · 1 · 1 · 1 · 1 |
| POST /items (422) | 165,336 | Hyper TPC (155,951) | +6.0% | 3/5 | 1 · 1 · 1 · 2 · 2 |
| GET /nope (404) | 180,425 | Hyper TPC (173,284) | +4.1% | 4/5 | 1 · 1 · 1 · 1 · 3 |

The rival column compares medians. Ranks and first-place counts use individual repetitions.

## Throughput medians (req/s)

| Route | Steelwake TPC | Hyper TPC | Hyper | Axum | Actix Web | Fiber | Fastify |
|---|---:|---:|---:|---:|---:|---:|---:|
| GET / | 189,105 | 170,520 | 138,278 | 133,305 | 161,580 | 140,880 | 22,284 |
| GET /json | 179,376 | 168,560 | 150,492 | 130,202 | 152,953 | 119,018 | 21,774 |
| GET /users/42?verbose=true | 176,632 | 162,952 | 134,984 | 114,788 | 135,606 | 98,579 | 19,596 |
| POST /items (201) | 165,486 | 139,249 | 121,601 | 112,170 | 137,442 | 83,951 | 14,636 |
| POST /items (422) | 165,336 | 155,951 | 142,432 | 127,031 | 136,914 | 103,376 | 12,726 |
| GET /nope (404) | 180,425 | 173,284 | 160,122 | 138,878 | 164,459 | 113,978 | 27,132 |

## Median p99 latency (µs)

Closed-loop latency at 96 connections. Rankings above score throughput.

| Route | Steelwake TPC | Hyper TPC | Hyper | Axum | Actix Web | Fiber | Fastify |
|---|---:|---:|---:|---:|---:|---:|---:|
| GET / | 793 | 886 | 1,230 | 1,389 | 933 | 1,935 | 6,525 |
| GET /json | 826 | 892 | 1,217 | 1,432 | 978 | 2,376 | 6,841 |
| GET /users/42?verbose=true | 879 | 929 | 1,255 | 1,565 | 1,105 | 2,889 | 7,592 |
| POST /items (201) | 896 | 1,470 | 1,502 | 1,578 | 1,552 | 3,460 | 10,849 |
| POST /items (422) | 956 | 1,316 | 1,269 | 1,479 | 1,573 | 2,761 | 13,091 |
| GET /nope (404) | 854 | 856 | 1,117 | 1,246 | 887 | 2,448 | 5,586 |

## Head-to-head counts

| Rival | Steelwake wins in 30 pairs | Rival's sole first-place finishes |
|---|---:|---:|
| Hyper TPC | 25/30 | 5/30 |
| Hyper | 29/30 | 0/30 |
| Axum | 30/30 | 0/30 |
| Actix Web | 30/30 | 0/30 |
| Fiber | 30/30 | 0/30 |
| Fastify | 30/30 | 0/30 |

## Worst observed gap by route

For each route this is the throughput uplift needed to tie the fastest rival in the most unfavorable repetition, holding the rival's measured rate fixed. A strictly higher rate is required for a win.

| Route | Largest increase needed to tie | Rival | Round |
|---|---:|---|---:|
| GET / | 0.0% | Hyper TPC | 3 |
| GET /json | 3.0% | Hyper TPC | 2 |
| GET /users/42?verbose=true | 0.0% | Hyper TPC | 4 |
| POST /items (201) | 0.0% | Actix Web | 5 |
| POST /items (422) | 5.6% | Hyper TPC | 5 |
| GET /nope (404) | 6.3% | Hyper TPC | 5 |

## Each race

| Route | Round | Winner | Winner req/s | Steelwake rank | Steelwake req/s |
|---|---:|---|---:|---:|---:|
| GET / | 1 | Steelwake TPC | 192,994 | 1 | 192,994 |
| GET / | 2 | Steelwake TPC | 182,692 | 1 | 182,692 |
| GET / | 3 | Steelwake TPC | 178,595 | 1 | 178,595 |
| GET / | 4 | Steelwake TPC | 189,105 | 1 | 189,105 |
| GET / | 5 | Steelwake TPC | 193,604 | 1 | 193,604 |
| GET /json | 1 | Steelwake TPC | 184,935 | 1 | 184,935 |
| GET /json | 2 | Hyper TPC | 172,194 | 2 | 167,194 |
| GET /json | 3 | Steelwake TPC | 179,376 | 1 | 179,376 |
| GET /json | 4 | Hyper TPC | 168,560 | 2 | 165,576 |
| GET /json | 5 | Steelwake TPC | 185,206 | 1 | 185,206 |
| GET /users/42?verbose=true | 1 | Steelwake TPC | 194,024 | 1 | 194,024 |
| GET /users/42?verbose=true | 2 | Steelwake TPC | 165,741 | 1 | 165,741 |
| GET /users/42?verbose=true | 3 | Steelwake TPC | 180,280 | 1 | 180,280 |
| GET /users/42?verbose=true | 4 | Steelwake TPC | 167,729 | 1 | 167,729 |
| GET /users/42?verbose=true | 5 | Steelwake TPC | 176,632 | 1 | 176,632 |
| POST /items (201) | 1 | Steelwake TPC | 167,601 | 1 | 167,601 |
| POST /items (201) | 2 | Steelwake TPC | 170,482 | 1 | 170,482 |
| POST /items (201) | 3 | Steelwake TPC | 165,486 | 1 | 165,486 |
| POST /items (201) | 4 | Steelwake TPC | 164,468 | 1 | 164,468 |
| POST /items (201) | 5 | Steelwake TPC | 165,324 | 1 | 165,324 |
| POST /items (422) | 1 | Steelwake TPC | 165,650 | 1 | 165,650 |
| POST /items (422) | 2 | Steelwake TPC | 161,113 | 1 | 161,113 |
| POST /items (422) | 3 | Steelwake TPC | 178,200 | 1 | 178,200 |
| POST /items (422) | 4 | Hyper TPC | 165,399 | 2 | 165,336 |
| POST /items (422) | 5 | Hyper TPC | 156,446 | 2 | 148,125 |
| GET /nope (404) | 1 | Steelwake TPC | 184,174 | 1 | 184,174 |
| GET /nope (404) | 2 | Steelwake TPC | 180,044 | 1 | 180,044 |
| GET /nope (404) | 3 | Steelwake TPC | 180,425 | 1 | 180,425 |
| GET /nope (404) | 4 | Steelwake TPC | 192,881 | 1 | 192,881 |
| GET /nope (404) | 5 | Hyper TPC | 175,542 | 3 | 165,183 |

All 210 samples reported the expected status for every measured response, with zero load-generator errors. Each server also passed the existing benchmark's route checks before measurement. Per-sample latency distributions, server order, status counts and startup time are in [raw.jsonl](raw.jsonl). See [environment.json](environment.json) for settings and versions.

Reproduce on the Linux host from the benchmark workspace with the locked release binaries, installed Fastify dependencies and the built Fiber binary. Run `python3 race.py --out results/<new-directory>`. Build all Rust binaries with `cargo build --release --locked`, install Fastify with `npm ci` in fastify/ and build Fiber with `go build -mod=readonly -o fiber-bench .` in fiber/. The default runner settings reproduce this full-field protocol.
