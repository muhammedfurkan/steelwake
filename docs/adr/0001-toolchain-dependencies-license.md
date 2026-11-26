# ADR 0001 — Toolchain, dependencies, licence

Status: accepted (the name and the licence were later settled by ADR 0023, ADR 0024 and ADR 0026)

## Context
The design calls for Hyper 1, Tokio 1, Tower 0.5, `http` 1, `http-body-util`, `hyper-util`, `bytes`,
`matchit`, `serde`, `serde_json`, `tracing`, edition 2024 if the MSRV allows, and "verify actual
compatible versions from upstream". Verified on 2026-11-26 with `cargo info` against crates.io:

| Crate | Version | Declared rust-version |
|---|---|---|
| hyper | 1.13.0 | 1.63 |
| hyper-util | 0.1.21 | 1.85 |
| tokio | 1.54.1 | 1.85 |
| tokio-util | 0.7.20 | 1.85 |
| tower / tower-service | 0.5.3 / 0.3.3 | 1.64 / – |
| http / http-body / http-body-util | 1.5.0 / 1.1.0 / 0.1.5 | 1.57 / 1.61 / 1.61 |
| matchit | 0.9.2 | 1.66 |
| serde / serde_json / serde_urlencoded | 1.0.229 / 1.0.154 / 0.7.1 | 1.56 / 1.71 / – |
| tracing | 0.1.44 | 1.65 |
| futures-util | 0.3.34 | 1.71 |

## Decision
* **Toolchain:** `rust-toolchain.toml` pins stable **1.99.1** (the version used for every recorded
  result). **MSRV 1.85** (`workspace.package.rust-version`) is the highest of the dependencies'
  requirements and the minimum for edition 2024. Edition **2024**, resolver **3**
  (MSRV-aware resolution: Cargo prefers dependency versions compatible with 1.85).
* **MSRV policy:** raised only in a minor release, listed in the changelog, never in a patch release.
  The MSRV applies to library crates; dev-only tools (`trybuild`) may require newer Rust and are
  excluded from the MSRV job.
* **Rejected `uuid`** for request IDs: its current release needs Rust 1.89 > MSRV and adds a
  dependency for a correlation-only value. IDs come from std `RandomState` hashing plus a counter
  (non-cryptographic by design; documented in `request_id.rs`).
* **`serde_urlencoded`** (maintained, tiny) for query strings instead of a hand-written parser.
* **Axum is not a dependency**; it is only a future benchmark reference.
* **Lockfile:** `Cargo.lock` is committed (CLI and examples are binaries) and every gate uses `--locked`.
* **Licence:** MIT, decided in ADR 0024 (the first proposal was `MIT OR Apache-2.0`). First-party crates are `publish = false`.
* **First-party `unsafe`:** forbidden (`unsafe_code = "forbid"` in workspace lints).

## Consequences
Upgrading past 1.85 features requires a new ADR. `cargo-deny` configuration lives in `deny.toml`;
exceptions must be documented there.
