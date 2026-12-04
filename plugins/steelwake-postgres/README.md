# steelwake-postgres

PostgreSQL for Steelwake: a validated SQLx pool with bounded timeouts, transactions, error mapping and checksummed migrations.

> **Status: 0.1 developer preview.** Experimental and not production-ready; the API can change between 0.x releases.
> No human or third-party security audit has taken place ([SECURITY.md](https://github.com/muhammedfurkan/steelwake/blob/main/SECURITY.md)).

## What it provides

* `PostgresConfig` with a redacted `Secret` URL; TLS via rustls (`verify-full` is required in production).
* `Postgres`: bounded connect, acquire and statement timeouts; transactions commit on `Ok` and roll back on `Err` or drop.
* `DbResultExt::db` maps SQLx errors to stable HTTP errors without leaking SQL text.
* `Migrations`: checksummed, advisory-locked migrations run by an explicit command, never at startup.

## Usage

```toml
[dependencies]
steelwake-postgres = "0.1"
```

This crate is a part of [Steelwake](https://crates.io/crates/steelwake); start with the facade crate and the
[getting started guide](https://muhammedfurkan.github.io/steelwake/guide/01-getting-started.html).

## Documentation

* API reference: <https://docs.rs/steelwake-postgres>
* Guide: <https://muhammedfurkan.github.io/steelwake/>
* Error codes: <https://muhammedfurkan.github.io/steelwake/errors.html>
* Source: <https://github.com/muhammedfurkan/steelwake>

## License

MIT.
