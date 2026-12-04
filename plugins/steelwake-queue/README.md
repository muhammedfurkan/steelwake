# steelwake-queue

Durable jobs and a cron scheduler for Steelwake on PostgreSQL, with at-least-once delivery.

> **Status: 0.1 developer preview.** Experimental and not production-ready; the API can change between 0.x releases.
> No human or third-party security audit has taken place ([SECURITY.md](https://github.com/muhammedfurkan/steelwake/blob/main/SECURITY.md)).

## What it provides

* `Queue`: enqueue with idempotency key, delay and attempt budget; status and dead letters.
* `Worker`: bounded concurrency, automatic lease renewal, exponential backoff, dead letter after the last attempt.
* Delivery is at-least-once, never exactly-once: handlers must be idempotent.

## Usage

```toml
[dependencies]
steelwake-queue = "0.1"
```

This crate is a part of [Steelwake](https://crates.io/crates/steelwake); start with the facade crate and the
[getting started guide](https://muhammedfurkan.github.io/steelwake/guide/01-getting-started.html).

## Documentation

* API reference: <https://docs.rs/steelwake-queue>
* Guide: <https://muhammedfurkan.github.io/steelwake/>
* Error codes: <https://muhammedfurkan.github.io/steelwake/errors.html>
* Source: <https://github.com/muhammedfurkan/steelwake>

## License

MIT.
