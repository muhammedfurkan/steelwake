# HTTP/1.1 thread-per-core comparison on EPYC-Rome

Two server workers on vCPUs 8–9, six client threads on vCPUs 10–15, 96 persistent loopback connections, no pipelining. The server processes used the same benchmark lockfile, release profile and CPU allocation. Hyper is the hand-routed thread-per-core application. Each route ran three times with a fresh server for each sample. The server order rotated across repetitions.

The baseline is the previous working-tree build from the compact request-head round. The original benchmark handlers and client requests were used throughout. Hyper serves pre-encoded JSON on the JSON GET route and empty bodies for errors. Steelwake serializes its JSON and emits problem documents and a request ID.

Throughput values below are medians. The raw logs include each individual measurement, status count and transport error count. The CPU columns are estimates from a 1.8-second process CPU sampling interval. Small throughput differences on this shared VM can change sign between repetitions.

## Dispatch and static error rendering

Compared with the previous compact build. Three seconds measured after one second of warm-up. [Individual samples](dispatch.txt)

| Route | Before req/s | After req/s | Hyper req/s | After vs before | After vs Hyper | Before / after / Hyper user µs per request |
|---|---:|---:|---:|---:|---:|---:|
| plaintext | 171,496 | 176,655 | 176,083 | +3.0% | +0.3% | 2.24 / 2.20 / 2.02 |
| json | 170,349 | 177,464 | 180,822 | +4.2% | -1.9% | 2.58 / 2.39 / 2.09 |
| path_query | 162,813 | 159,263 | 167,570 | -2.2% | -5.0% | 2.83 / 2.89 / 2.49 |
| post_valid | 164,328 | 161,429 | 152,122 | -1.8% | +6.1% | 2.96 / 2.82 / 3.80 |
| post_invalid | 151,022 | 157,369 | 162,979 | +4.2% | -3.4% | 3.43 / 3.00 / 2.86 |
| not_found | 166,897 | 172,243 | 171,888 | +3.2% | +0.2% | 2.56 / 2.25 / 2.05 |

## Response header encoding

Compared with the dispatch build. Includes repeated-miss admission for static error templates. Three seconds measured after one second of warm-up. [Individual samples](wire.txt)

| Route | Before req/s | After req/s | Hyper req/s | After vs before | After vs Hyper | Before / after / Hyper user µs per request |
|---|---:|---:|---:|---:|---:|---:|
| plaintext | 176,111 | 169,861 | 165,903 | -3.5% | +2.4% | 2.25 / 2.26 / 2.14 |
| json | 169,137 | 160,753 | 163,447 | -5.0% | -1.6% | 2.67 / 2.66 / 2.18 |
| path_query | 158,442 | 164,909 | 164,946 | +4.1% | -0.0% | 2.97 / 2.94 / 2.35 |
| post_valid | 159,341 | 160,125 | 148,165 | +0.5% | +8.1% | 2.93 / 2.88 / 3.69 |
| post_invalid | 157,389 | 162,137 | 170,592 | +3.0% | -5.0% | 2.96 / 2.78 / 2.72 |
| not_found | 167,016 | 171,163 | 174,035 | +2.5% | -1.7% | 2.39 / 2.25 / 2.17 |

## Deferred request construction

Compared directly with the previous compact build. Four seconds measured after one second of warm-up. The request ID moves out of the completed call. The buffered head is materialized when needed. [Individual samples](final.txt)

| Route | Before req/s | After req/s | Hyper req/s | After vs before | After vs Hyper | Before / after / Hyper user µs per request |
|---|---:|---:|---:|---:|---:|---:|
| plaintext | 168,623 | 174,232 | 176,166 | +3.3% | -1.1% | 2.54 / 2.07 / 2.13 |
| json | 166,664 | 178,194 | 167,881 | +6.9% | +6.1% | 2.70 / 2.23 / 2.21 |
| path_query | 165,386 | 166,407 | 171,652 | +0.6% | -3.1% | 2.82 / 2.91 / 2.43 |
| post_valid | 161,730 | 164,584 | 151,616 | +1.8% | +8.6% | 2.98 / 2.77 / 3.59 |
| post_invalid | 157,350 | 170,711 | 162,085 | +8.5% | +5.3% | 3.31 / 2.80 / 2.88 |
| not_found | 166,384 | 178,078 | 178,664 | +7.0% | -0.3% | 2.81 / 2.03 / 2.03 |


## Path parameter storage

On the typed path/query route, the three-sample median increased from 157,905 to 163,951 req/s. Median process user CPU fell from 3.18 to 2.79 µs/request. Hyper reached 164,503 req/s in this wave. The before range was 148,767–169,568 req/s. The new range was 163,440–164,320. Each sample measured five seconds after one second of warm-up. [Individual samples](params.txt)

The worker can retain one vector with up to eight parameter slots. Each retained name has at most 128 bytes of capacity and each value at most 256. Each request owns its vector until it is dropped. The next request refills the strings after validating its own path captures.

## Selected build versus Hyper

Includes all four framework changes. Two workers per server on vCPUs 8–9, 96 persistent connections, one second of warm-up followed by four seconds of measurement. Three repetitions, with the order reversed in the second repetition. The CPU sampling window was 2.5 seconds. All 23,934,589 measured responses had the expected status and no load-generator errors. A separate keep-alive probe verified changing request IDs, response lengths, success payloads and problem documents across 18 requests. [Individual samples](accepted.txt)

| Route | Steelwake req/s (min–max) | Hyper req/s (min–max) | Steelwake vs Hyper | Steelwake / Hyper user µs per request |
|---|---:|---:|---:|---:|
| GET / | 172,280 (171,997–174,730) | 176,334 (171,507–181,558) | -2.3% | 2.19 / 2.19 |
| GET /json | 166,162 (163,295–167,052) | 171,351 (162,025–171,524) | -3.0% | 2.35 / 2.15 |
| GET /users/42?verbose=true | 163,835 (163,400–167,531) | 170,331 (168,175–172,368) | -3.8% | 2.77 / 2.37 |
| POST /items (201) | 161,503 (157,103–162,574) | 144,666 (144,452–144,753) | +11.6% | 2.95 / 3.79 |
| POST /items (422) | 161,365 (157,171–161,630) | 165,409 (158,918–165,811) | -2.4% | 2.93 / 2.94 |
| GET /nope (404) | 176,583 (170,807–180,587) | 173,722 (166,732–174,393) | +1.6% | 2.04 / 2.02 |
