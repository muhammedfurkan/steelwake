# ADR 0030 — Request headers built on demand, and the request-ID header written by the transport

Status: accepted

## Context
After ADR 0029 Steelwake was 0.5–0.9 µs of user CPU per request above a bare thread-per-core Hyper on most routes. Ablation builds of the connection loop
(one without the request header map, one without the request-ID response header, one without either; each measured against the unmodified build as
interleaved runs, thread-per-core, 6 runs) put an upper bound on what two items cost: building the request's `HeaderMap` 0.16–0.32 µs, inserting the
request-ID header into the response map 0.09–0.29 µs, both together 0.20–0.49 µs. Everything else in the gap is spread over smaller items.

## Decision
1. **The request header map is built when a handler first looks at the headers** (`RequestHead::headers`). The connection loop (`h1.rs`) already scans the raw
   headers once for what it must decide (framing, `Connection`, `Expect`, ...); it now also takes from that scan the first `Content-Length`, whether the
   first `Content-Type` is a JSON type, and the client's `X-Request-Id`, and keeps the raw head. `Context::bytes` and `Context::json` use the first two, so a JSON
   `POST` reads no header and builds no map. The map is built, by parsing the kept head again with `httparse`, only if a handler, extractor or hook calls
   `headers()`; the result is cached. A test confirms that anything `httparse` accepts as a header name or value `http` accepts too (the map is built after the
   request was accepted). Requests through Hyper and the general pipeline are unchanged.
2. **The request-ID header is written by the transport.** `service::complete` no longer inserts `x-request-id` into the response map for requests the connection loop
   serves; the encoder writes the header itself (replacing any `x-request-id` a handler set, as `insert` did). A response handed to Hyper gets the header inserted
   first. The wire output is the same.

`RequestHead` grew by 64 bytes (the raw head, two hints and the cached map); `hooks::Flow` therefore needs an explicit `large_enum_variant` allowance, with the reason.
No public API changed.

## Results
User CPU per request (median of 6 interleaved runs, 2 pinned server cores, thread-per-core; system CPU unchanged at about 9.2–9.7 µs for every server):

| Route | before (ADR 0029) | now | bare Hyper, thread-per-core |
|---|---:|---:|---:|
| `GET /` | 2.75 µs | 2.54 µs | 2.05 µs |
| `GET /json` | 2.97 µs | 2.72 µs | 2.02 µs |
| `GET /users/42?verbose=true` | 3.16 µs | 2.88 µs | 2.29 µs |
| `POST /items` (valid) | 3.65 µs | 3.13 µs | 3.75 µs |
| `POST /items` (422) | 4.06 µs | 3.65 µs | 2.76 µs |
| `GET /nope` (404) | 2.71 µs | 2.63 µs | 2.00 µs |

Throughput, server-bound setup (median of 5 runs, quotient to the multi-threaded raw Hyper; `benchmarks/results/2026-11-27-linux-epyc-5/server-bound/`):

| Server | `GET /` | `GET /json` | `GET /users/42?verbose=true` | `POST /items` (valid) | `POST /items` (422) | `GET /nope` (404) |
|---|---:|---:|---:|---:|---:|---:|
| Hyper (hand-routed) | 1.00× | 1.00× | 1.00× | 1.00× | 1.00× | 1.00× |
| Hyper, thread-per-core | 1.14× | 1.17× | 1.18× | 1.09× | 1.15× | 1.09× |
| Axum 0.8 | 0.91× | 0.81× | 0.81× | 0.86× | 0.89× | 0.87× |
| Actix Web 4.20 | 1.12× | 1.07× | 1.01× | 1.03× | 0.99× | 1.05× |
| **Steelwake** | 1.06× | 1.03× | 1.02× | 1.09× | 0.90× | 0.91× |
| **Steelwake, thread-per-core** | 1.15× | 1.10× | 1.15× | 1.18× | 1.05× | 1.01× |

The CPU saving is consistent on every route (0.08–0.52 µs, largest for `POST`, where the content type and length no longer need the map). The throughput
medians of two separate runs on this shared machine move by a few percent in either direction (for example Steelwake in thread-per-core mode against a bare
thread-per-core Hyper on the `404` route: 0.97× in the previous run and 0.92× in this one, with a CPU saving of only 0.08 µs on that route), so the CPU figures are the better evidence and
the throughput table should be read with that noise in mind.

## Consequences
* Still **not met** against every configuration: against a bare thread-per-core Hyper, Steelwake in the same layout is at 0.92–1.01× on five routes and 1.08× on one; the
  remaining gap is 0.5–0.9 µs of user CPU per request (except `POST /items` (valid), where Steelwake is 0.6 µs below Hyper) spread over the request ID, routing, `Context`, the boxed handler
  future and response building. The error routes (`422`, `404`) are the weakest (0.92×); they build a problem document with the request ID, which the other applications do not.
* Against Axum, Steelwake is ahead on every route in both runtimes (1.01–1.28× default, 1.16–1.42× thread-per-core); against Actix, thread-per-core Steelwake is ahead on five routes (1.03–1.14×) and 3 % behind
  on the `404`; against the multi-threaded raw Hyper the default runtime is ahead on four routes (1.02–1.09×) and 9–10 % behind on the two error routes, and thread-per-core Steelwake is ahead on all six (1.01–1.18×).
* A handler that reads headers pays for building the map after the request has been parsed once already (about 0.1 µs more than before for that request). Handlers that read no
  header, or only the content type and length through the body extractors, pay less.
