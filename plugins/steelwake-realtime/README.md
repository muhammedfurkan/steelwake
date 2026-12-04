# steelwake-realtime

Bounded WebSocket and Server-Sent Events for Steelwake: connection caps, per-peer limits and origin policy.

> **Status: 0.1 developer preview.** Experimental and not production-ready; the API can change between 0.x releases.
> No human or third-party security audit has taken place ([SECURITY.md](https://github.com/muhammedfurkan/steelwake/blob/main/SECURITY.md)).

## What it provides

* `Realtime` owns the limits: a global connection cap (`503` with `Retry-After`) and `max_per_peer` (`429`).
* `Realtime::upgrade` validates an RFC 6455 upgrade, enforces an origin policy and negotiates a sub-protocol.
* `Realtime::sse` for Server-Sent Events. Put authentication in a `steelwake-auth` hook so anonymous clients never reach the handler.

## Usage

```toml
[dependencies]
steelwake-realtime = "0.1"
```

This crate is a part of [Steelwake](https://crates.io/crates/steelwake); start with the facade crate and the
[getting started guide](https://muhammedfurkan.github.io/steelwake/guide/01-getting-started.html).

## Documentation

* API reference: <https://docs.rs/steelwake-realtime>
* Guide: <https://muhammedfurkan.github.io/steelwake/>
* Error codes: <https://muhammedfurkan.github.io/steelwake/errors.html>
* Source: <https://github.com/muhammedfurkan/steelwake>

## License

MIT.
