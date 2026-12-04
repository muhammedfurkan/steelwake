# steelwake-email

Outbound email for Steelwake over SMTP: validated messages, header-injection-proof builders and bounded retries.

> **Status: 0.1 developer preview.** Experimental and not production-ready; the API can change between 0.x releases.
> No human or third-party security audit has taken place ([SECURITY.md](https://github.com/muhammedfurkan/steelwake/blob/main/SECURITY.md)).

## What it provides

* `EmailConfig`: validated settings, no default security mode, plaintext only to loopback, `STARTTLS` required when chosen.
* `Email`: typed messages; recipients and subject are checked so header injection is impossible by construction.
* `Mailer`: bounded retries with a stable `Message-ID`, size and recipient limits.
* Credentials, addresses, subjects and bodies are never logged.

## Usage

```toml
[dependencies]
steelwake-email = "0.1"
```

This crate is a part of [Steelwake](https://crates.io/crates/steelwake); start with the facade crate and the
[getting started guide](https://muhammedfurkan.github.io/steelwake/guide/01-getting-started.html).

## Documentation

* API reference: <https://docs.rs/steelwake-email>
* Guide: <https://muhammedfurkan.github.io/steelwake/>
* Error codes: <https://muhammedfurkan.github.io/steelwake/errors.html>
* Source: <https://github.com/muhammedfurkan/steelwake>

## License

MIT.
