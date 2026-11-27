# Compact request head and shared JSON scratch

The selected compact build includes the transport and buffered-body changes from the first wave, plus compact request headers and shared JSON serialization scratch. The original build uses commit `4bf1012`. All binaries were built from the benchmark workspace release profile with one Cargo lockfile.

The same pinned, two-worker EPYC-Rome setup and 96 keep-alive connections were used for two repetitions per route and server. Each route interleaves fresh server processes. The Hyper wave measured three seconds after one second of warm-up. The before/Axum wave measured 2.5 seconds after 0.75 seconds of warm-up.

User and system CPU estimates are process CPU deltas in a steady-state interval divided by the estimated requests completed during that interval. The sample windows were 1.8 and 1.6 seconds. Throughput is measured over the full interval, with ranges next to medians. Short runs on a shared VM leave several differences unresolved.

The load generator reported zero errors and exclusively expected statuses across all 72 samples. The error responses have different body sizes. Steelwake also writes request IDs.

## Thread-per-core Hyper

| Route | Server | Median req/s | Min–max req/s | Median user µs/req | Median sys µs/req |
|---|---|---:|---:|---:|---:|
| `GET /` | tpc:transport | 170,418 | 169,015–171,821 | 2.62 | 9.11 |
| `GET /` | tpc:compact | 169,519 | 168,646–170,392 | 2.42 | 9.41 |
| `GET /` | hyper-tpc | 174,982 | 170,523–179,440 | 2.16 | 9.31 |
| `GET /json` | tpc:transport | 164,819 | 163,388–166,250 | 2.79 | 9.39 |
| `GET /json` | tpc:compact | 168,136 | 166,733–169,538 | 2.75 | 9.16 |
| `GET /json` | hyper-tpc | 172,839 | 168,669–177,009 | 2.24 | 9.34 |
| `GET /users/42?verbose=true` | tpc:transport | 165,972 | 160,300–171,645 | 2.88 | 9.21 |
| `GET /users/42?verbose=true` | tpc:compact | 168,712 | 162,083–175,340 | 2.88 | 8.99 |
| `GET /users/42?verbose=true` | hyper-tpc | 168,500 | 165,916–171,084 | 2.38 | 9.21 |
| `POST /items · 201` | tpc:transport | 165,832 | 164,258–167,406 | 2.84 | 9.20 |
| `POST /items · 201` | tpc:compact | 163,210 | 161,520–164,901 | 2.96 | 9.28 |
| `POST /items · 201` | hyper-tpc | 147,774 | 145,677–149,872 | 3.76 | 9.83 |
| `POST /items · 422` | tpc:transport | 160,514 | 160,176–160,853 | 3.33 | 9.12 |
| `POST /items · 422` | tpc:compact | 153,970 | 152,232–155,707 | 3.32 | 9.65 |
| `POST /items · 422` | hyper-tpc | 163,108 | 159,615–166,601 | 3.05 | 9.24 |
| `GET /nope · 404` | tpc:transport | 169,284 | 168,170–170,398 | 2.91 | 8.91 |
| `GET /nope · 404` | tpc:compact | 161,090 | 154,697–167,482 | 2.87 | 9.59 |
| `GET /nope · 404` | hyper-tpc | 169,630 | 165,422–173,838 | 2.05 | 9.69 |

## Original Steelwake and Axum

| Route | Server | Median req/s | Min–max req/s | Median user µs/req | Median sys µs/req |
|---|---|---:|---:|---:|---:|
| `GET /` | tpc:before | 170,938 | 169,810–172,067 | 2.50 | 9.21 |
| `GET /` | tpc:compact | 165,202 | 160,079–170,326 | 2.58 | 9.54 |
| `GET /` | axum | 128,676 | 126,961–130,390 | 4.65 | 10.65 |
| `GET /json` | tpc:before | 169,848 | 168,171–171,525 | 2.50 | 9.29 |
| `GET /json` | tpc:compact | 169,800 | 168,822–170,777 | 2.71 | 9.09 |
| `GET /json` | axum | 113,166 | 112,445–113,886 | 6.24 | 11.13 |
| `GET /users/42?verbose=true` | tpc:before | 163,985 | 163,400–164,570 | 2.98 | 9.24 |
| `GET /users/42?verbose=true` | tpc:compact | 165,329 | 162,449–168,209 | 2.69 | 9.41 |
| `GET /users/42?verbose=true` | axum | 110,392 | 110,280–110,504 | 6.48 | 11.35 |
| `POST /items · 201` | tpc:before | 161,854 | 159,137–164,572 | 3.12 | 9.25 |
| `POST /items · 201` | tpc:compact | 163,132 | 162,173–164,092 | 2.74 | 9.56 |
| `POST /items · 201` | axum | 122,572 | 112,791–132,354 | 5.79 | 10.61 |
| `POST /items · 422` | tpc:before | 151,410 | 144,663–158,158 | 3.56 | 9.72 |
| `POST /items · 422` | tpc:compact | 154,906 | 149,523–160,289 | 3.28 | 9.68 |
| `POST /items · 422` | axum | 131,436 | 122,476–140,396 | 5.25 | 10.07 |
| `GET /nope · 404` | tpc:before | 161,652 | 160,497–162,806 | 2.78 | 9.57 |
| `GET /nope · 404` | tpc:compact | 165,776 | 161,012–170,540 | 2.49 | 9.57 |
| `GET /nope · 404` | axum | 138,063 | 132,757–143,369 | 4.02 | 10.27 |
