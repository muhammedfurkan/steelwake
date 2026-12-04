# steelwake-storage

S3-compatible object storage for Steelwake: validated keys, bounded retries and capped presigned URLs.

> **Status: 0.1 developer preview.** Experimental and not production-ready; the API can change between 0.x releases.
> No human or third-party security audit has taken place ([SECURITY.md](https://github.com/muhammedfurkan/steelwake/blob/main/SECURITY.md)).

## What it provides

* `StorageConfig` with a redacted `Secret`; `http://` only to loopback.
* `validate_key`: keys are validated before any network call and stored exactly as given.
* `Storage`: `put`, `put_stream`, `get`, `get_range`, `head`, `delete` and `PresignedUrl`s with capped validity.
* Built on the `object_store` crate.

## Usage

```toml
[dependencies]
steelwake-storage = "0.1"
```

This crate is a part of [Steelwake](https://crates.io/crates/steelwake); start with the facade crate and the
[getting started guide](https://muhammedfurkan.github.io/steelwake/guide/01-getting-started.html).

## Documentation

* API reference: <https://docs.rs/steelwake-storage>
* Guide: <https://muhammedfurkan.github.io/steelwake/>
* Error codes: <https://muhammedfurkan.github.io/steelwake/errors.html>
* Source: <https://github.com/muhammedfurkan/steelwake>

## License

MIT.
