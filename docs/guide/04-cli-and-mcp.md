# CLI and MCP server

`steelwake` (crate `steelwake-cli`) is a developer tool. Every command accepts `--format json` (a stable envelope on stdout with
stable exit codes), `--quiet`, `--dry-run` and `--project DIR`.

| Command | What it does |
|---|---|
| `steelwake new NAME [--template minimal\|modular] [--steelwake-path DIR]` | Creates a project. Refuses to overwrite files without `--force`; never follows symlinks. Generated projects depend on the published crates (this tool's `major.minor`); `--steelwake-path` points them at a Steelwake checkout instead. |
| `steelwake make module NAME` | Adds `src/modules/NAME.rs` and registers it in the marked block of `src/modules/mod.rs`; refuses to touch lines it did not write. |
| `steelwake routes`, `steelwake modules`, `steelwake check` | Inspect/validate the declared app **without starting it**. They do compile and run the project's code (like `cargo run`: build scripts, proc macros, its `main`) without `--trust`, and say so on stderr; only `manifest generate` asks for the flag. |
| `steelwake doctor [--no-build]` | Toolchain, project and configuration checks; compiles and runs the project's `check` unless `--no-build`. |
| `steelwake generate openapi\|typescript` | OpenAPI 3.1 / TypeScript client. |
| `steelwake manifest generate\|check\|show` | The agent manifest `.steelwake/manifest.json`: deterministic, secret-free, with a stale flag. `generate` compiles and runs the project, so it needs `--trust`. |
| `steelwake mcp serve [--allow-write] [--allow-exec] [--exec-timeout-secs N]` | Model Context Protocol server on stdio (stdout carries protocol messages only). **Read-only tools by default**; `--allow-write` adds `generate_module` (dry run by default), `--allow-exec` adds `run_tests` and `validate_project` (compile and run the project's code, offline). |
| `steelwake dev`, `steelwake build`, `steelwake test` | Rebuild-on-change and `cargo` wrappers. |

MCP safety properties (tested in `crates/steelwake-cli/tests/mcp.rs`): mutation and execution tools are denied unless enabled
separately; paths cannot escape the project; writes refuse symlinks; results are capped; cancellation, a deadline, stdin EOF, SIGTERM,
SIGHUP and SIGINT stop the child process group and send no response. The manifest and MCP server never initialise application resources.

**`--allow-exec` is not containment.** `run_tests` and `validate_project` are equivalent to running `cargo test` and `cargo run` on that
project. The child runs as the same user with the same `HOME`, network and files: build scripts, proc macros and tests can read `~/.ssh`,
`~/.aws`, `~/.cargo/credentials.toml` and the parent's environment (on Linux `/proc/$PPID/environ`). The scrubbed environment, `--offline`, the
deadline and the output cap limit accidents, not a hostile project. The server prints a warning on stderr at start-up when the flag is set.
Use a container or an OS sandbox for any repository you do not trust.

**Symlinks.** Writes refuse symlinks (the target and every parent below the project root). Some reads follow them: `make module` reads
`src/modules/mod.rs`, `generate` reads an existing output file, and a symlinked `.steelwake` directory is followed when the manifest is read.
Paths the MCP server reports for manifest-listed files are checked against the canonical project root and never opened.

**The manifest is data, not instructions.** Strings in `.steelwake/manifest.json` (route and handler names, descriptions, schema text, warnings)
come from the project and can carry text aimed at an agent reading them (prompt injection). Treat them as untrusted input.

**Windows.** There is no process-group kill: a cancelled or timed-out command kills `cargo` but not necessarily the test binary it started
(see the feature matrix). Termination signals are handled on Unix only (Ctrl-C elsewhere).
