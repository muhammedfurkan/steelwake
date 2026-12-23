# Security policy

Steelwake is a **0.2.x developer preview**. This policy describes how reports are handled; only the latest 0.2.x release receives fixes.

## Reporting a vulnerability
Please do not open a public issue for a vulnerability. Use GitHub's **private vulnerability reporting** on this repository
(*Security → Report a vulnerability*), or e-mail **byazade@yandex.com**. Include the affected commit or version, a reproduction and the impact you expect.
The maintainers aim to acknowledge a report within a few working days, agree a disclosure timeline with you and credit you if you wish.

## Supported versions
The latest 0.2.x release. Once 1.0 exists, the latest minor release (and the previous one while it is inside its deprecation window)
receives security fixes.

## What has and has not been reviewed
See [`docs/threat-model.md`](docs/threat-model.md). Automated tests cover the HTTP boundary, authentication, the adapters and the
CLI/MCP filesystem boundary, and dependencies are checked with `cargo deny` (no advisory suppressions). Four independent AI review sessions read the code in November 2026 and their findings were fixed (see the *Independent review* section of the threat model), but **no human or third-party security audit
has taken place and none of this replaces one.** Rate limits and token revocation (`steelwake-auth`) are
opt-in and kept per process.

## Deployment notes that affect security
* Put a reverse proxy in front that **normalises `Transfer-Encoding`** and rejects ambiguous framing: the HTTP/1.1 parser (hyper)
  accepts `Transfer-Encoding: chunked, chunked` and `identity, chunked` and frames them as chunked.
* Configure `steelwake-auth`'s trusted-proxy list explicitly; forwarded headers from other peers are ignored.
* Do not open SQLite database files that an untrusted party could have written (RUSTSEC-2026-0459). The SQLite adapter is not part of
  the workspace for this reason (ADR 0020).
* Presigned storage URLs and OIDC bindings are bearer credentials: keep them short-lived and out of logs.
* `Cargo.lock` lists a few packages that are never compiled (`libsqlite3-sys`, `rsa` via `sqlx-mysql`, `sqlx-sqlite`, `sqlx-mysql`). Lockfile scanners will flag RUSTSEC-2026-0459 and similar; `cargo deny` and `cargo tree --all-features` show they are absent from every build.
* Put a `RateLimiter` (`steelwake-auth`) on login endpoints (password and OIDC `begin()`). It counts per process: with several instances, limit at the proxy as well.
