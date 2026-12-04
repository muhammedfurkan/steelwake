# steelwake-oidc

OpenID Connect relying party for Steelwake: authorization-code flow with state, PKCE, nonce and strict ID-token validation.

> **Status: 0.1 developer preview.** Experimental and not production-ready; the API can change between 0.x releases.
> No human or third-party security audit has taken place ([SECURITY.md](https://github.com/muhammedfurkan/steelwake/blob/main/SECURITY.md)).

## What it provides

* Enforced `state`, PKCE (S256), `nonce` and a cookie binding that stops login CSRF and session fixation.
* ID tokens validated against the issuer's JWKS: algorithm allow-list, exact issuer and audience, bounded clock skew.
* Provider traffic is bounded and same-origin.

## Usage

```toml
[dependencies]
steelwake-oidc = "0.1"
```

This crate is a part of [Steelwake](https://crates.io/crates/steelwake); start with the facade crate and the
[getting started guide](https://muhammedfurkan.github.io/steelwake/guide/01-getting-started.html).

## Documentation

* API reference: <https://docs.rs/steelwake-oidc>
* Guide: <https://muhammedfurkan.github.io/steelwake/>
* Error codes: <https://muhammedfurkan.github.io/steelwake/errors.html>
* Source: <https://github.com/muhammedfurkan/steelwake>

## License

MIT.
