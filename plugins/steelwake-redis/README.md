# steelwake-redis

Redis for Steelwake: a namespaced cache with mandatory TTLs, bounded reconnects and an explicit failure policy.

> **Status: 0.1 developer preview.** Experimental and not production-ready; the API can change between 0.x releases.
> No human or third-party security audit has taken place ([SECURITY.md](https://github.com/muhammedfurkan/steelwake/blob/main/SECURITY.md)).

## What it provides

* `RedisConfig` with a redacted `Secret` URL and a required `FailurePolicy` (`fail_open` or `fail_closed`).
* `Redis`: typed `get` / `set` / `delete` / `ttl` / `get_or_set`; every write has a TTL, every call is time-bounded.
* TLS (`rediss://`, rustls with `ring`) is supported; the shared connection exposes no raw commands.

## Usage

```toml
[dependencies]
steelwake-redis = "0.1"
```

This crate is a part of [Steelwake](https://crates.io/crates/steelwake); start with the facade crate and the
[getting started guide](https://muhammedfurkan.github.io/steelwake/guide/01-getting-started.html).

## Documentation

* API reference: <https://docs.rs/steelwake-redis>
* Guide: <https://muhammedfurkan.github.io/steelwake/>
* Error codes: <https://muhammedfurkan.github.io/steelwake/errors.html>
* Source: <https://github.com/muhammedfurkan/steelwake>

## License

MIT.
