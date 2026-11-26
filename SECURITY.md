# Security policy

Steelwake is **not released** yet. This policy describes how reports are handled; there are no supported versions until a first release.

## Reporting a vulnerability
Please do not open a public issue for a vulnerability. Use GitHub's **private vulnerability reporting** on this repository
(*Security → Report a vulnerability*). Include the affected commit or version, a reproduction and the impact you expect.
The maintainers aim to acknowledge a report within a few working days, agree a disclosure timeline with you and credit you if you wish.

## Supported versions
None yet. Once a version is released, the latest minor release (and the previous one while it is inside its deprecation window)
receives security fixes.

## What has and has not been reviewed
See [`docs/threat-model.md`](docs/threat-model.md). Automated tests cover the HTTP boundary, authentication, the adapters and the
CLI/MCP filesystem boundary, and dependencies are checked with `cargo deny` (no advisory suppressions). **No independent security review
has taken place and none of this replaces one.** Rate limiting and token revocation do not exist yet, and coverage-guided fuzzing has
only been run as short smoke tests (`fuzz/`).

## Deployment notes that affect security
* Put a reverse proxy in front that **normalises `Transfer-Encoding`** and rejects ambiguous framing: the HTTP/1.1 parser (hyper)
  accepts `Transfer-Encoding: chunked, chunked` and `identity, chunked` and frames them as chunked.
* Configure `steelwake-auth`'s trusted-proxy list explicitly; forwarded headers from other peers are ignored.
* Do not open SQLite database files that an untrusted party could have written (RUSTSEC-2026-0459). The SQLite adapter is not part of
  the workspace for this reason (ADR 0020).
* Presigned storage URLs and OIDC bindings are bearer credentials: keep them short-lived and out of logs.
