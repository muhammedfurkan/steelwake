#!/usr/bin/env bash
# Independent MCP check: the official Python SDK (installed into target/verify, needs network once)
# talks to `steelwake mcp serve` over stdio. Not part of gate.sh because it needs pip and network.
set -euo pipefail
cd "$(dirname "$0")/.."
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}"
cargo build -q -p steelwake-cli
work="$PWD/target/verify/mcp-demo"
rm -rf "$work" && mkdir -p "$work"
bin="$CARGO_TARGET_DIR/debug/steelwake"
"$bin" new demo --template modular --steelwake-path "$PWD" --dir "$work" >/dev/null
"$bin" --project "$work/demo" manifest generate --trust
[ -x target/verify/mcp-venv/bin/python ] || python3 -m venv target/verify/mcp-venv
target/verify/mcp-venv/bin/pip install -q mcp
target/verify/mcp-venv/bin/pip list 2>/dev/null | grep -E "^mcp "
target/verify/mcp-venv/bin/python scripts/mcp_sdk_check.py "$bin" "$work/demo"
