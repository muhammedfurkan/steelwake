# steelwake-core

Application builder, router, context, extraction, responses and errors for Steelwake.

> **Status: 0.1 developer preview.** Experimental and not production-ready; the API can change between 0.x releases.
> No human or third-party security audit has taken place ([SECURITY.md](https://github.com/muhammedfurkan/steelwake/blob/main/SECURITY.md)).

## What it provides

* `App` builder with explicit routes, modules and scoped providers, validated at `build` and frozen before the first request.
* Typed handlers and extractors (`Path`, `Query`, `Json`, `Service`, `Context`).
* RFC 9457 `application/problem+json` errors with stable `SWK-Exxx` codes.
* Optional Hyper/Tokio server (`server` feature, on by default) and rustls TLS with HTTP/2 (`tls` feature).

Most applications depend on the [`steelwake`](https://crates.io/crates/steelwake) facade crate instead, which re-exports
the stable surface of this crate.

## Usage

```toml
[dependencies]
steelwake-core = "0.1"
```

This crate is a part of [Steelwake](https://crates.io/crates/steelwake); start with the facade crate and the
[getting started guide](https://muhammedfurkan.github.io/steelwake/guide/01-getting-started.html).

## Documentation

* API reference: <https://docs.rs/steelwake-core>
* Guide: <https://muhammedfurkan.github.io/steelwake/>
* Error codes: <https://muhammedfurkan.github.io/steelwake/errors.html>
* Source: <https://github.com/muhammedfurkan/steelwake>

## License

MIT.
