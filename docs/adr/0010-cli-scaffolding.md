# ADR 0010 — `steelwake` CLI, scaffolding and licence allowance

Status: accepted

## Decision
* **Two halves.** The app-side contract lives in `steelwake_core::cli` (`run`, `run_with_args`):
  `serve [--port]`, `describe`, `routes [--format]`, `openapi`, `check`. Exit codes: 0 success,
  1 runtime failure, 2 invalid arguments, 3 declaration/validation failure. The `steelwake` binary
  (crate `steelwake-cli`) never links the user's app; it runs the project's own binary with
  `cargo run --quiet --manifest-path … -- <sub>` (argv only, no shell) and parses the JSON.
* **Commands offered:** `new`, `make module`, `routes`, `modules`, `check`, `doctor`,
  `generate openapi|typescript`, `dev`, `build`, `test`. Commands for features that do not exist yet
  (`start`, `db`, `agent`, `mcp`, `fixtures`, extra templates) are **not** advertised; a test asserts it.
* **Output contract.** `--format json` prints one envelope `{"ok","command","data"|"error"}` on stdout;
  diagnostics and human prose go to stderr. Error codes `SWKC-0xx/1xx` are stable.
  Output is deterministic (sorted, no timestamps) and identical across runs (tested).
* **Safe writes.** Project and module names are validated (ASCII identifier, reserved words rejected).
  Every target is built from `Normal` path components only; absolute paths and `..` are refused.
  Symlinks are never followed along the parent chain. Files are written to a temp file and renamed.
  Existing non-empty directories are refused unless `--force`; generated files without the
  `@generated` marker are never overwritten. `--dry-run` writes nothing.
* **`make module`** edits only the text between `// steelwake:modules:begin/end` and
  `// steelwake:register:begin/end`. If a marker is missing or the block was hand-edited, it refuses
  (exit 3) and changes nothing.
* **`dev`** watches the project with `notify`, debounces 300 ms, builds with
  `--message-format=json-render-diagnostics`, and runs the produced binary directly (`kill_on_drop`).
  A failed rebuild keeps the last good process running and reports `stale`. Ctrl-C reaps the child.
* **Template pinning.** Generated projects depend on the published crates with this tool's own `major.minor` as the
  version requirement (0.x minor releases are the compatibility boundary). `--steelwake-path` points them at a checkout
  instead, for working on Steelwake itself. Until 0.1.0 the flag was required because nothing was published.
* **MSRV.** `steelwake-cli` declares `rust-version = "1.88"` (`notify` 8). Library crates stay at 1.85; the
  MSRV job excludes the CLI. Clippy reads one workspace `clippy.toml`, so it prints a harmless
  "MSRV differs" warning for the CLI.
* **Licences.** `notify`/`inotify` pull in `CC0-1.0` and `ISC` dependencies. Both are permissive and
  were added to the `deny.toml` allow-list with a comment; `cargo deny check` stays green.

## Consequences
Scaffolds build only inside a checkout of this repository until publication. The watcher is tested on
macOS only. Adding a CLI command is a contract change: update the help test and this ADR.
