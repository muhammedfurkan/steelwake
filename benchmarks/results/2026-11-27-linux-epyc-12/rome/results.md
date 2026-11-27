# Full-field HTTP/1.1 results

Seven implementations competed on six routes in five repetitions. Steelwake finished strictly ahead of every rival in **30/30 races**. Each participant ran in a fresh process, with a shuffled order for each race. See [environment.json](environment.json) for build versions and CPU assignments.

| Route | Steelwake req/s | Fastest rival (median req/s) | Difference | First-place finishes | Ranks across repetitions |
|---|---:|---|---:|---:|---|
| GET / | 186,072 | Hyper TPC (173,742) | +7.1% | 5/5 | 1 · 1 · 1 · 1 · 1 |
| GET /json | 187,235 | Hyper TPC (171,916) | +8.9% | 5/5 | 1 · 1 · 1 · 1 · 1 |
| GET /users/42?verbose=true | 180,110 | Hyper TPC (167,326) | +7.6% | 5/5 | 1 · 1 · 1 · 1 · 1 |
| POST /items (201) | 181,194 | Hyper TPC (146,768) | +23.5% | 5/5 | 1 · 1 · 1 · 1 · 1 |
| POST /items (422) | 177,162 | Hyper TPC (158,800) | +11.6% | 5/5 | 1 · 1 · 1 · 1 · 1 |
| GET /nope (404) | 188,594 | Hyper TPC (171,984) | +9.7% | 5/5 | 1 · 1 · 1 · 1 · 1 |

The rival column compares medians. Ranks and first-place counts use individual repetitions.

## Throughput medians (req/s)

| Route | Steelwake TPC | Hyper TPC | Hyper | Axum | Actix Web | Fiber | Fastify |
|---|---:|---:|---:|---:|---:|---:|---:|
| GET / | 186,072 | 173,742 | 151,480 | 126,535 | 161,891 | 127,152 | 22,453 |
| GET /json | 187,235 | 171,916 | 139,176 | 123,786 | 156,974 | 109,607 | 21,664 |
| GET /users/42?verbose=true | 180,110 | 167,326 | 137,937 | 117,172 | 138,890 | 101,404 | 20,307 |
| POST /items (201) | 181,194 | 146,768 | 124,123 | 116,203 | 142,052 | 83,225 | 15,395 |
| POST /items (422) | 177,162 | 158,800 | 145,611 | 122,284 | 143,878 | 99,577 | 11,955 |
| GET /nope (404) | 188,594 | 171,984 | 145,866 | 133,427 | 164,389 | 113,079 | 28,233 |

## Median p99 latency (µs)

Closed-loop latency at 96 connections. Rankings above score throughput.

| Route | Steelwake TPC | Hyper TPC | Hyper | Axum | Actix Web | Fiber | Fastify |
|---|---:|---:|---:|---:|---:|---:|---:|
| GET / | 1,099 | 842 | 1,162 | 1,351 | 923 | 2,097 | 6,665 |
| GET /json | 1,087 | 849 | 1,210 | 1,398 | 926 | 2,562 | 7,049 |
| GET /users/42?verbose=true | 1,141 | 872 | 1,249 | 1,500 | 1,030 | 2,735 | 7,580 |
| POST /items (201) | 1,131 | 1,444 | 1,428 | 1,544 | 1,475 | 3,540 | 10,949 |
| POST /items (422) | 1,167 | 1,294 | 1,234 | 1,464 | 1,424 | 2,819 | 12,477 |
| GET /nope (404) | 1,087 | 879 | 1,187 | 1,328 | 900 | 2,381 | 5,470 |

## Head-to-head counts

| Rival | Steelwake wins in 30 pairs | Rival's sole first-place finishes |
|---|---:|---:|
| Hyper TPC | 30/30 | 0/30 |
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
| GET /json | 0.0% | Hyper TPC | 4 |
| GET /users/42?verbose=true | 0.0% | Hyper TPC | 3 |
| POST /items (201) | 0.0% | Hyper TPC | 3 |
| POST /items (422) | 0.0% | Hyper TPC | 5 |
| GET /nope (404) | 0.0% | Hyper TPC | 1 |

## Each race

| Route | Round | Winner | Winner req/s | Steelwake rank | Steelwake req/s |
|---|---:|---|---:|---:|---:|
| GET / | 1 | Steelwake TPC | 185,632 | 1 | 185,632 |
| GET / | 2 | Steelwake TPC | 186,072 | 1 | 186,072 |
| GET / | 3 | Steelwake TPC | 181,775 | 1 | 181,775 |
| GET / | 4 | Steelwake TPC | 200,546 | 1 | 200,546 |
| GET / | 5 | Steelwake TPC | 186,406 | 1 | 186,406 |
| GET /json | 1 | Steelwake TPC | 195,202 | 1 | 195,202 |
| GET /json | 2 | Steelwake TPC | 192,103 | 1 | 192,103 |
| GET /json | 3 | Steelwake TPC | 187,235 | 1 | 187,235 |
| GET /json | 4 | Steelwake TPC | 178,033 | 1 | 178,033 |
| GET /json | 5 | Steelwake TPC | 185,200 | 1 | 185,200 |
| GET /users/42?verbose=true | 1 | Steelwake TPC | 190,276 | 1 | 190,276 |
| GET /users/42?verbose=true | 2 | Steelwake TPC | 183,196 | 1 | 183,196 |
| GET /users/42?verbose=true | 3 | Steelwake TPC | 170,251 | 1 | 170,251 |
| GET /users/42?verbose=true | 4 | Steelwake TPC | 180,110 | 1 | 180,110 |
| GET /users/42?verbose=true | 5 | Steelwake TPC | 173,392 | 1 | 173,392 |
| POST /items (201) | 1 | Steelwake TPC | 184,636 | 1 | 184,636 |
| POST /items (201) | 2 | Steelwake TPC | 180,001 | 1 | 180,001 |
| POST /items (201) | 3 | Steelwake TPC | 181,194 | 1 | 181,194 |
| POST /items (201) | 4 | Steelwake TPC | 171,175 | 1 | 171,175 |
| POST /items (201) | 5 | Steelwake TPC | 182,424 | 1 | 182,424 |
| POST /items (422) | 1 | Steelwake TPC | 181,908 | 1 | 181,908 |
| POST /items (422) | 2 | Steelwake TPC | 177,162 | 1 | 177,162 |
| POST /items (422) | 3 | Steelwake TPC | 176,516 | 1 | 176,516 |
| POST /items (422) | 4 | Steelwake TPC | 187,444 | 1 | 187,444 |
| POST /items (422) | 5 | Steelwake TPC | 169,049 | 1 | 169,049 |
| GET /nope (404) | 1 | Steelwake TPC | 178,641 | 1 | 178,641 |
| GET /nope (404) | 2 | Steelwake TPC | 188,594 | 1 | 188,594 |
| GET /nope (404) | 3 | Steelwake TPC | 190,211 | 1 | 190,211 |
| GET /nope (404) | 4 | Steelwake TPC | 186,512 | 1 | 186,512 |
| GET /nope (404) | 5 | Steelwake TPC | 203,121 | 1 | 203,121 |

All 210 samples reported the expected status for every measured response, with zero load-generator errors. Each server also passed the existing benchmark's route checks before measurement. Per-sample latency distributions, server order, status counts and startup time are in [raw.jsonl](raw.jsonl). See [environment.json](environment.json) for settings and versions.

Reproduce on the Linux host from the benchmark workspace with the locked release binaries, installed Fastify dependencies and the built Fiber binary. Run `python3 race.py --out results/<new-directory>`. Build all Rust binaries with `cargo build --release --locked`, install Fastify with `npm ci` in fastify/ and build Fiber with `go build -mod=readonly -o fiber-bench .` in fiber/. The default runner settings reproduce this full-field protocol.

## Throughput margin in each repetition

![Steelwake throughput relative to the fastest rival for each route and repetition](races.svg)
