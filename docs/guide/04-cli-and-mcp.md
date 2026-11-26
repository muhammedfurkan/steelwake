# CLI and MCP server

`steelwake` (crate `steelwake-cli`) is a developer tool. Every command accepts `--format json` (a stable envelope on stdout with
stable exit codes), `--quiet`, `--dry-run` and `--project DIR`.

| Command | What it does |
|---|---|
| `steelwake new NAME [--template minimal\|modular] [--steelwake-path DIR]` | Creates a project. Refuses to overwrite files without `--force`; never follows symlinks. `--steelwake-path` is required until Steelwake is published. |
| `steelwake make module NAME` | Adds `src/modules/NAME.rs` and registers it in the marked block of `src/modules/mod.rs`; refuses to touch lines it did not write. |
| `steelwake routes`, `steelwake modules`, `steelwake check` | Inspect/validate the declared app **without starting it**. |
| `steelwake doctor [--no-build]` | Toolchain, project and configuration checks. |
| `steelwake generate openapi\|typescript` | OpenAPI 3.1 / TypeScript client. |
| `steelwake manifest generate\|check\|show` | The agent manifest `.steelwake/manifest.json`: deterministic, secret-free, with a stale flag. `generate` compiles and runs the project, so it needs `--trust`. |
| `steelwake mcp serve [--allow-write] [--allow-exec] [--exec-timeout-secs N]` | Model Context Protocol server on stdio (stdout carries protocol messages only). **Read-only tools by default**; `--allow-write` adds `generate_module` (dry run by default), `--allow-exec` adds `run_tests` and `validate_project` (compile and run the project's code, offline). |
| `steelwake dev`, `steelwake build`, `steelwake test` | Rebuild-on-change and `cargo` wrappers. |

MCP safety properties (tested in `crates/steelwake-cli/tests/mcp.rs`): mutation and execution tools are denied unless enabled
separately; paths cannot escape the project; symlinks are not followed; results are capped; cancellation stops the child
process and sends no response. The manifest and MCP server never initialise application resources.
