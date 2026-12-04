# steelwake-telemetry

Observability for Steelwake: request spans, bounded-cardinality metrics, liveness and readiness endpoints.

> **Status: 0.1 developer preview.** Experimental and not production-ready; the API can change between 0.x releases.
> No human or third-party security audit has taken place ([SECURITY.md](https://github.com/muhammedfurkan/steelwake/blob/main/SECURITY.md)).

## What it provides

* One `http.request` span per request carrying the route template, status and `x-request-id`.
* Prometheus-style metrics with bounded cardinality: `route` is the route template, never the raw path.
* `GET /livez` and `GET /readyz` for liveness and readiness.

## Usage

```toml
[dependencies]
steelwake-telemetry = "0.1"
```

This crate is a part of [Steelwake](https://crates.io/crates/steelwake); start with the facade crate and the
[getting started guide](https://muhammedfurkan.github.io/steelwake/guide/01-getting-started.html).

## Documentation

* API reference: <https://docs.rs/steelwake-telemetry>
* Guide: <https://muhammedfurkan.github.io/steelwake/>
* Error codes: <https://muhammedfurkan.github.io/steelwake/errors.html>
* Source: <https://github.com/muhammedfurkan/steelwake>

## License

MIT.
