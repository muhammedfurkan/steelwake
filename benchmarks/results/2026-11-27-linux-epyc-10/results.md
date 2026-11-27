# Response buffering and deferred content types

The first candidate won 25 of 30 full-field races. All 210 samples had zero load-generator errors and the expected HTTP status. The first 186 samples were preserved when execution moved to a server-side service. The remaining samples followed the original seeded order. [Full-field table and raw data](field/results.md)

## Direct comparison with the previous build

Three interleaved measurements per route on the same host, using two workers and 96 keep-alive connections. The table reports medians in requests per second.

| Route | Previous build | Selected build | Difference |
|---|---:|---:|---:|
| JSON | 173,110 | 176,299 | +1.8% |
| Invalid POST (422) | 169,059 | 166,596 | −1.5% |
| Plaintext | 189,906 | 180,514 | −4.9% |
| Missing route (404) | 189,128 | 185,069 | −2.1% |

The cross-framework rank improved in this run. The direct comparison recorded lower throughput for the selected build on three of these four routes. [Individual samples](ab.txt)

## Alternate candidate

The second build experimented with compact response state and reusing simple error objects. Against the selected build, its median throughput differences were −1.5% on JSON, −7.6% on 422 and −3.7% on 404. It failed the pilot threshold. The source and full-field results shipped here correspond to the first build. [Pilot samples](error.txt) · [Binary hashes](measured-binaries.sha256)
