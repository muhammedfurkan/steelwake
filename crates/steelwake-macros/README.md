# steelwake-macros

Derive macros for Steelwake: `#[derive(Schema)]` and `#[derive(Validate)]`.

> **Status: 0.1 developer preview.** Experimental and not production-ready; the API can change between 0.x releases.
> No human or third-party security audit has taken place ([SECURITY.md](https://github.com/muhammedfurkan/steelwake/blob/main/SECURITY.md)).

## What it provides

* One set of `#[validate(...)]` and `#[schema(...)]` attributes drives both request validation and the OpenAPI 3.1 schema.
* Anything the schema cannot represent faithfully is a compile error, not a silent approximation.
* Reads the common `serde` attributes (`rename`, `rename_all`, `default`, `skip`, `deny_unknown_fields`, ...).

Do not depend on this crate directly: enable it through the [`steelwake`](https://crates.io/crates/steelwake) facade crate,
which the generated code refers to (`::steelwake`).

## Usage

```toml
[dependencies]
steelwake-macros = "0.1"
```

This crate is a part of [Steelwake](https://crates.io/crates/steelwake); start with the facade crate and the
[getting started guide](https://muhammedfurkan.github.io/steelwake/guide/01-getting-started.html).

## Documentation

* API reference: <https://docs.rs/steelwake-macros>
* Guide: <https://muhammedfurkan.github.io/steelwake/>
* Error codes: <https://muhammedfurkan.github.io/steelwake/errors.html>
* Source: <https://github.com/muhammedfurkan/steelwake>

## License

MIT.
