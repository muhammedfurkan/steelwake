# ADR 0024 — Licence: MIT

Status: accepted (maintainer decision, 2026-11-26)

## Decision
First-party code is licensed under **MIT** (`LICENSE`, copyright line "Steelwake contributors", which may be replaced by a person or company name). Workspace `license = "MIT"`.

## Alternatives considered
* **MIT OR Apache-2.0**: the most common choice in the Rust ecosystem; adds an express patent grant.
* **MPL-2.0**: file-level copyleft; changes to the framework's own files must be published, applications that merely use it stay under any licence.
* **Apache-2.0 only**, **LGPL/GPL/AGPL**: rejected (patent grant without the MIT dual option; strong copyleft is a poor fit for a framework that is linked into services).

## Consequences
* Simple and permissive, the same choice as Axum and Tokio. **No express patent grant** and no protection against closed forks.
* The dependency policy (`deny.toml`, permissive licences only) is unchanged; `cargo deny check` still passes.
* Nothing is published; `publish = false` stays. Contributor terms (DCO or CLA) are undecided.
* Not legal advice.
