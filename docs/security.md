# Security

Report vulnerabilities privately through GitHub's private vulnerability reporting on the repository (*Security → Report a vulnerability*); do not
open a public issue. The full policy is `SECURITY.md` in the repository root.

Steelwake is a **0.x developer preview** and has had **no human or third-party security audit**. What the project's own tests cover, and what they do not, is in the
[threat model](threat-model.md). Dependencies are checked with `cargo deny` (no advisory suppressions).

## Deployment notes that affect security
* Put a reverse proxy in front that **normalises `Transfer-Encoding`** and rejects ambiguous framing: the HTTP/1.1 parser (hyper)
  accepts `Transfer-Encoding: chunked, chunked` and `identity, chunked` and frames them as chunked.
* Configure `steelwake-auth`'s trusted-proxy list explicitly; forwarded headers from other peers are ignored.
* Do not open SQLite database files that an untrusted party could have written (RUSTSEC-2026-0459); the SQLite adapter is not part of the
  workspace for this reason ([ADR 0020](adr/0020-optional-adapters.md)).
* Put a `RateLimiter` (`steelwake-auth`) on login, registration and OpenID Connect start routes. It counts per process: with several
  instances, limit at the proxy as well.
* Presigned storage URLs and OpenID Connect bindings are bearer credentials: keep them short-lived and out of logs.
