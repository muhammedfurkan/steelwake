# ADR 0012 — MCP stdio server (`steelwake mcp serve`)

Status: accepted

## Decision
* **Protocol, verified rather than remembered.** The MCP specification pages for revision **2026-07-28** (current; versioning,
  basic, stdio transport, discover, tools, pagination, cancellation, caching, changelog) and the **2025-11-25** lifecycle page were
  read on 2026-11-26. The current revision is *stateless*: no `initialize`; every request carries
  `_meta["io.modelcontextprotocol/protocolVersion"]` and `…/clientCapabilities`; servers MUST implement `server/discover`; results carry
  `resultType`; list results carry `ttlMs`/`cacheScope`; `ping` is gone; unsupported versions return error `-32022` with `data.supported`.
  This server implements it and, for clients that open with `initialize`, the legacy era (results then keep the old shape, `ping` works).
* **No SDK; a minimal adapter.** The surface is three methods plus cancellation. Whether any Rust SDK implements 2026-07-28 was not verified, and
  the legacy era is what deployed clients still speak. The adapter is ~600 lines with unit and process-level tests; revisit when a
  maintained SDK is verified against the current revision.
* **Transport.** Newline-delimited JSON-RPC on stdin/stdout, protocol messages only on stdout (a test parses every line), logs on stderr.
  Lines are bounded at 1 MiB (an oversized line gets `-32600` and the stream recovers). Batches, `id: null`, float ids and client-written
  responses are rejected/ignored. Requests run concurrently; a duplicate in-flight id is refused; at most 32 requests are in flight.
  `notifications/cancelled` aborts the request and sends nothing for it. stdin EOF, SIGTERM, SIGHUP and SIGINT abort everything (killing child process groups) and exit 0.
* **Tools.** Read-only by default (`get_project_context`, `list_modules`, `inspect_module`, `list_routes`, `get_schema`,
  `get_dependencies`, `get_diagnostics`, `get_documentation`), reading only `.steelwake/manifest.json` and file metadata. Opt-in, separately:
  `--allow-write` → `generate_module` (dry run unless `dry_run:false`), `--allow-exec` → `run_tests`, `validate_project`. Disabled tools are
  not listed; calling one returns a tool error `SWKM-040` naming the flag. Arguments are validated with `jsonschema` against the advertised
  `inputSchema` (every schema is `additionalProperties:false`); violations are tool errors (`SWKM-010`), malformed requests are JSON-RPC errors.
* **No caller-controlled execution.** No tool accepts a path, program or command line. `run_tests` passes only a filter matching
  `[A-Za-z0-9_][A-Za-z0-9_:]*` (re-checked server side) after `--`. Children are `cargo` run with an *empty* environment plus a short
  allow-list, `CARGO_NET_OFFLINE=true`, no stdin, their own process group, a deadline (`--exec-timeout-secs`, default 300) and a 12 KiB tail
  per stream. Cancellation, timeout or shutdown kills the whole group (so the test binary dies too); the deadline also covers draining the pipes, so a descendant that keeps them open cannot hold the call or the exec permit (the group is killed and the readers aborted after a short grace). One exec command at a time (`SWKM-060`). `cargo` and `kill` are resolved to absolute paths (`cargo` from the absolute `PATH` entries only). **`--allow-exec` is not containment:** the child runs as the same user with the same `HOME` and network, can read the parent's environment (`/proc/$PPID/environ` on Linux), `~/.ssh`, `~/.aws` and `~/.cargo/credentials.toml`, and is equivalent to running `cargo test` on that project; use a container or OS sandbox for untrusted repositories. The server warns on stderr at start-up. On Windows there is no process-group kill.
* **Paths.** The project root is canonicalised once. `generate_module` reuses the CLI's validated names and symlink-refusing atomic writes (unique temp names; mutating calls are serialised; a failed registry write removes the new module file). Writes refuse symlinks, but some reads follow them (`src/modules/mod.rs`, an existing generated output file, a symlinked `.steelwake` directory), so the claim is about writes only. The strings in `.steelwake/manifest.json` are untrusted data and a prompt-injection channel for agents.
  `inspect_module` reports manifest-listed files only after `resolve_inside` (no absolute, no `..`, canonical path must stay under the root).
* **Output.** Serialised results over 64 KiB are refused with `SWKM-006` and guidance, never cut mid-structure; pages are bounded by bytes
  (40 KiB) as well as `limit` ≤ 200. Every string in a result is passed through a redactor *before* JSON serialisation (so a secret containing quotes, backslashes or newlines is still matched, and the text and `structuredContent` always agree): values of environment variables whose name contains KEY, TOKEN, SECRET, PASS, CREDENTIAL, COOKIE, AUTH, SESSION, PRIVATE, DSN, DATABASE_URL, CONNECTION_STRING, JWT, BEARER or SIGNATURE, the project path (`<project>`) and the home directory (`~`, ignored only when `HOME` is three characters or fewer, which carries no information).
* **Cache hints.** `tools/list` and `server/discover` report `ttlMs` 3 600 000 and `cacheScope: "private"` (the set is fixed per process;
  `private` is the conservative scope).
* **Licences.** `jsonschema` is now a runtime dependency of `steelwake-cli`; it pulls `borrow-or-share` (MIT-0) and `foldhash` (Zlib). Both added
  to the `deny.toml` allow-list (permissive, OSI approved).

## Consequences
`run_tests`/`validate_project` fail offline if the project's dependencies are not already in the local cargo cache. `serverInfo` is self-reported
as `steelwake` with the framework version. No `resources`, `prompts`, `subscriptions/listen` or MRTR: unsupported methods return `-32601`.
