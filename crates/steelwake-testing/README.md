# steelwake-testing

Test utilities for Steelwake applications: an in-process test client and a real-socket test server.

> **Status: 0.1 developer preview.** Experimental and not production-ready; the API can change between 0.x releases.
> No human or third-party security audit has taken place ([SECURITY.md](https://github.com/muhammedfurkan/steelwake/blob/main/SECURITY.md)).

## What it provides

* `TestClient` drives a built app in-process through the same service the network server uses.
* `TestServer` (feature `server`) runs it on a real ephemeral loopback socket.
* Both expose the same `RequestBuilder`, so transport parity is one assertion.

Add it as a `[dev-dependencies]` entry.

## Usage

```toml
[dev-dependencies]
steelwake-testing = "0.1"
```

This crate is a part of [Steelwake](https://crates.io/crates/steelwake); start with the facade crate and the
[getting started guide](https://muhammedfurkan.github.io/steelwake/guide/01-getting-started.html).

## Documentation

* API reference: <https://docs.rs/steelwake-testing>
* Guide: <https://muhammedfurkan.github.io/steelwake/>
* Error codes: <https://muhammedfurkan.github.io/steelwake/errors.html>
* Source: <https://github.com/muhammedfurkan/steelwake>

## License

MIT.
