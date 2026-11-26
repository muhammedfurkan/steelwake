# ADR 0005 — Feature policy

Status: accepted

## Decision
* Features are **additive** and integrations opt-in; no database, AI or TLS code in the default build.
* `steelwake-core` feature `server` (default) = Hyper server, `listen`/`serve`, signal handling. Without it
  the app still builds into the in-process Tower service, which is exactly what `steelwake-testing`'s
  `TestClient` uses. `steelwake` and `steelwake-testing` forward the feature.
* Features a crate needs for its *own* compilation (for example `tokio/macros` for `select!`) are
  declared by that crate, never inherited from dev-dependencies. (A first draft relied on
  workspace-wide feature unification and `cargo check -p steelwake-core` failed; fixed and covered by the
  per-crate feature matrix in `scripts/gate.sh`/CI.)
* Plugins (later phases) will each have a feature on the facade and a crate under `plugins/`.
* The CI matrix runs minimal (`--no-default-features`) and all-features for every crate; `cargo-hack`
  powerset is added when more than one optional feature exists.
