# Full-field HTTP/1.1 results

Seven implementations competed on six routes in five repetitions. Steelwake finished strictly ahead of every rival in **28/30 races**. Each participant ran in a fresh process, with a shuffled order for each race. See [environment.json](environment.json) for build versions and CPU assignments.

| Route | Steelwake req/s | Fastest rival (median req/s) | Difference | First-place finishes | Ranks across repetitions |
|---|---:|---|---:|---:|---|
| GET / | 184,588 | Hyper TPC (174,692) | +5.7% | 5/5 | 1 · 1 · 1 · 1 · 1 |
| GET /json | 178,238 | Hyper TPC (165,516) | +7.7% | 5/5 | 1 · 1 · 1 · 1 · 1 |
| GET /users/42?verbose=true | 172,960 | Hyper TPC (164,172) | +5.4% | 4/5 | 1 · 1 · 2 · 1 · 1 |
| POST /items (201) | 167,455 | Hyper TPC (147,004) | +13.9% | 5/5 | 1 · 1 · 1 · 1 · 1 |
| POST /items (422) | 167,028 | Hyper TPC (160,714) | +3.9% | 4/5 | 1 · 1 · 1 · 1 · 2 |
| GET /nope (404) | 180,794 | Hyper TPC (170,922) | +5.8% | 5/5 | 1 · 1 · 1 · 1 · 1 |

The rival column compares medians. Ranks and first-place counts use individual repetitions.

## Throughput medians (req/s)

| Route | Steelwake TPC | Hyper TPC | Hyper | Axum | Actix Web | Fiber | Fastify |
|---|---:|---:|---:|---:|---:|---:|---:|
| GET / | 184,588 | 174,692 | 155,074 | 130,169 | 163,083 | 129,820 | 22,813 |
| GET /json | 178,238 | 165,516 | 155,686 | 113,859 | 156,592 | 110,669 | 21,587 |
| GET /users/42?verbose=true | 172,960 | 164,172 | 146,605 | 114,348 | 142,255 | 100,074 | 19,779 |
| POST /items (201) | 167,455 | 147,004 | 123,897 | 108,294 | 135,119 | 82,364 | 14,838 |
| POST /items (422) | 167,028 | 160,714 | 138,280 | 119,038 | 142,042 | 100,944 | 12,749 |
| GET /nope (404) | 180,794 | 170,922 | 148,052 | 133,838 | 164,329 | 110,348 | 27,926 |

## Median p99 latency (µs)

Closed-loop latency at 96 connections. Rankings above score throughput.

| Route | Steelwake TPC | Hyper TPC | Hyper | Axum | Actix Web | Fiber | Fastify |
|---|---:|---:|---:|---:|---:|---:|---:|
| GET / | 835 | 872 | 1,204 | 1,400 | 941 | 2,040 | 6,745 |
| GET /json | 841 | 919 | 1,176 | 1,511 | 940 | 2,588 | 6,984 |
| GET /users/42?verbose=true | 859 | 897 | 1,149 | 1,537 | 1,038 | 2,862 | 7,604 |
| POST /items (201) | 886 | 1,405 | 1,448 | 1,651 | 1,533 | 3,511 | 10,606 |
| POST /items (422) | 891 | 1,277 | 1,271 | 1,540 | 1,464 | 2,767 | 11,388 |
| GET /nope (404) | 846 | 889 | 1,211 | 1,314 | 901 | 2,448 | 5,489 |

## Head-to-head counts

| Rival | Steelwake wins in 30 pairs | Rival's sole first-place finishes |
|---|---:|---:|
| Hyper TPC | 28/30 | 2/30 |
| Hyper | 30/30 | 0/30 |
| Axum | 30/30 | 0/30 |
| Actix Web | 30/30 | 0/30 |
| Fiber | 30/30 | 0/30 |
| Fastify | 30/30 | 0/30 |

## Worst observed gap by route

For each route this is the throughput uplift needed to tie the fastest rival in the most unfavorable repetition, holding the rival's measured rate fixed. A strictly higher rate is required for a win.

| Route | Largest increase needed to tie | Rival | Round |
|---|---:|---|---:|
| GET / | 0.0% | Hyper TPC | 2 |
| GET /json | 0.0% | Hyper TPC | 3 |
| GET /users/42?verbose=true | 1.2% | Hyper TPC | 3 |
| POST /items (201) | 0.0% | Hyper TPC | 4 |
| POST /items (422) | 0.1% | Hyper TPC | 5 |
| GET /nope (404) | 0.0% | Hyper TPC | 2 |

## Each race

| Route | Round | Winner | Winner req/s | Steelwake rank | Steelwake req/s |
|---|---:|---|---:|---:|---:|
| GET / | 1 | Steelwake TPC | 184,588 | 1 | 184,588 |
| GET / | 2 | Steelwake TPC | 178,130 | 1 | 178,130 |
| GET / | 3 | Steelwake TPC | 190,740 | 1 | 190,740 |
| GET / | 4 | Steelwake TPC | 189,939 | 1 | 189,939 |
| GET / | 5 | Steelwake TPC | 179,241 | 1 | 179,241 |
| GET /json | 1 | Steelwake TPC | 178,238 | 1 | 178,238 |
| GET /json | 2 | Steelwake TPC | 175,942 | 1 | 175,942 |
| GET /json | 3 | Steelwake TPC | 177,148 | 1 | 177,148 |
| GET /json | 4 | Steelwake TPC | 183,208 | 1 | 183,208 |
| GET /json | 5 | Steelwake TPC | 190,574 | 1 | 190,574 |
| GET /users/42?verbose=true | 1 | Steelwake TPC | 185,512 | 1 | 185,512 |
| GET /users/42?verbose=true | 2 | Steelwake TPC | 172,960 | 1 | 172,960 |
| GET /users/42?verbose=true | 3 | Hyper TPC | 170,652 | 2 | 168,626 |
| GET /users/42?verbose=true | 4 | Steelwake TPC | 184,726 | 1 | 184,726 |
| GET /users/42?verbose=true | 5 | Steelwake TPC | 171,420 | 1 | 171,420 |
| POST /items (201) | 1 | Steelwake TPC | 167,455 | 1 | 167,455 |
| POST /items (201) | 2 | Steelwake TPC | 172,363 | 1 | 172,363 |
| POST /items (201) | 3 | Steelwake TPC | 170,597 | 1 | 170,597 |
| POST /items (201) | 4 | Steelwake TPC | 154,216 | 1 | 154,216 |
| POST /items (201) | 5 | Steelwake TPC | 165,279 | 1 | 165,279 |
| POST /items (422) | 1 | Steelwake TPC | 167,028 | 1 | 167,028 |
| POST /items (422) | 2 | Steelwake TPC | 168,994 | 1 | 168,994 |
| POST /items (422) | 3 | Steelwake TPC | 166,604 | 1 | 166,604 |
| POST /items (422) | 4 | Steelwake TPC | 167,234 | 1 | 167,234 |
| POST /items (422) | 5 | Hyper TPC | 166,747 | 2 | 166,614 |
| GET /nope (404) | 1 | Steelwake TPC | 188,711 | 1 | 188,711 |
| GET /nope (404) | 2 | Steelwake TPC | 175,707 | 1 | 175,707 |
| GET /nope (404) | 3 | Steelwake TPC | 180,794 | 1 | 180,794 |
| GET /nope (404) | 4 | Steelwake TPC | 180,362 | 1 | 180,362 |
| GET /nope (404) | 5 | Steelwake TPC | 186,606 | 1 | 186,606 |

All 210 samples reported the expected status for every measured response, with zero load-generator errors. Each server also passed the existing benchmark's route checks before measurement. Per-sample latency distributions, server order, status counts and startup time are in [raw.jsonl](raw.jsonl). See [environment.json](environment.json) for settings and versions.

Reproduce on the Linux host from the benchmark workspace with the locked release binaries, installed Fastify dependencies and the built Fiber binary. Run `python3 race.py --out results/<new-directory>`. Build all Rust binaries with `cargo build --release --locked`, install Fastify with `npm ci` in fastify/ and build Fiber with `go build -mod=readonly -o fiber-bench .` in fiber/. The default runner settings reproduce this full-field protocol.
