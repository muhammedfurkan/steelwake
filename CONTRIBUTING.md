# Contributing

Thanks for your interest in Steelwake. The project is pre-release; the rules below keep it reviewable.

## Setting up
* Rust **1.99.1** (pinned in `rust-toolchain.toml`); libraries keep an **MSRV of 1.85**.
* Some adapter tests start real, disposable services and **fail, not skip,** when a binary is missing:
  PostgreSQL 18 (`STEELWAKE_PG_BIN_DIR`), Redis (`STEELWAKE_REDIS_BIN`), `rclone` and `mailpit` (on `PATH`).
  Without them, run the rest with `cargo test --workspace --exclude steelwake-postgres --exclude steelwake-redis --exclude steelwake-queue --exclude steelwake-storage --exclude steelwake-email --exclude steelwake-telemetry`,
  or use the Docker recipe in `scripts/linux/` (`JOBS=2 scripts/linux/run-gate.sh`).

## Before you open a pull request
```bash
./scripts/gate.sh          # fmt, check, clippy -D warnings, tests, doc tests, minimal-feature builds, docs, release build
cargo deny check
cargo +1.85.0 check --workspace --lib --locked --exclude steelwake-cli
python3 scripts/gen-error-reference.py   # only if error codes changed; CI runs it with --check
```

## Rules
* **Tests tell the truth.** Add a regression test before fixing a bug. Tests are deterministic (barriers and paused clocks, not sleeps).
  Skipped or blocked is not passed.
* **Public contracts** (error codes, manifest and OpenAPI shapes, CLI JSON envelope, configuration keys) change only with an ADR in
  `docs/adr/`, updated fixtures and docs, and a reason. Error codes are never reused or renumbered.
* Safe Rust only in first-party crates (`unsafe_code = "forbid"`), no hidden global state (the one documented exception is the
  once-per-process rustls provider install), stable Rust.
* Dependencies: justify each new one (maintenance, MSRV, licence, `ring` rather than `aws-lc`). Never add a `cargo deny` advisory
  ignore without an ADR and maintainer approval.
* Commit messages follow Conventional Commits (`feat:`, `fix:`, `docs:`, `test:`, `refactor:`).
* No secrets, credentials or machine-local files in commits (`.env*`, `*.pem` keys other than the throwaway test fixtures).

## Licence
MIT (`LICENSE`). By submitting a contribution you state that you have the right to submit it under that licence.
A DCO or CLA may be added later.
