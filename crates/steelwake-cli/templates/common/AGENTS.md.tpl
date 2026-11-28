# {{name}} — instructions for coding agents

* Language: Rust (edition 2024, MSRV 1.85). Framework: Steelwake (0.x developer preview; the API can still change between minor versions).
* Define the app in `src/lib.rs` (`app()`); `src/main.rs` only calls `steelwake::cli::run`.
* Inspect before editing: `cargo run -- routes`, `cargo run -- describe`, `cargo run -- openapi` (they compile and run the project's code, so only on code you trust, but none start the server).
* Project map: `steelwake manifest show` reads `.steelwake/manifest.json` (no code runs; `--section routes --limit 20` pages it). Regenerate after changing declarations: `steelwake manifest generate --trust`. CI drift check: `steelwake manifest check --trust`.
* Verify: `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`.
* Add features as modules: `steelwake make module NAME` (edits only the marked registry block in `src/modules/mod.rs`).
* Errors are `AppError` (RFC 9457 problem+json). Never put secrets, SQL or raw input in error details.
* Do not commit `.env`, keys or credentials. Do not add dependencies without a reason in the commit message.
