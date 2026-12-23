# steelwake-auth

Authentication and authorization for Steelwake: JWT, deny-by-default RBAC, Argon2id passwords, CORS, trusted proxies and CSRF.

> **Status: 0.1 developer preview.** Experimental and not production-ready; the API can change between 0.x releases.
> No human or third-party security audit has taken place ([SECURITY.md](https://github.com/muhammedfurkan/steelwake/blob/main/SECURITY.md)).

## What it provides

* `JwtVerifier` / `JwtIssuer`: separate verification and issuance, exact issuer and audience, bounded clock skew and lifetime.
* `Principal` extractor and deny-by-default `require` / `public` access rules.
* `Passwords`: Argon2id with bounded cost, concurrency and input size.
* `RateLimiter`: opt-in limits per client address, per caller or per any key; bounded, per process.
* `install_with_revocations` with `RevocationList`, or your own shared store: refuse a token before it expires.
* `CorsLayer`, `ProxyLayer` (trusted proxies) and `CsrfLayer`, plus safe-default `SetCookie`.

## Usage

```toml
[dependencies]
steelwake-auth = "0.1"
```

This crate is a part of [Steelwake](https://crates.io/crates/steelwake); start with the facade crate and the
[getting started guide](https://muhammedfurkan.github.io/steelwake/guide/01-getting-started.html).

## Documentation

* API reference: <https://docs.rs/steelwake-auth>
* Guide: <https://muhammedfurkan.github.io/steelwake/>
* Error codes: <https://muhammedfurkan.github.io/steelwake/errors.html>
* Source: <https://github.com/muhammedfurkan/steelwake>

## License

MIT.
