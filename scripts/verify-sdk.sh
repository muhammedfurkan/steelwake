#!/usr/bin/env bash
# Independent verification of the generated OpenAPI document and TypeScript SDK (A08).
# Needs python3, node and npm. Everything is installed under target/verify (nothing global).
# Steps: regenerate (must be idempotent) -> openapi-spec-validator -> tsc --strict -> live round trip.
set -euo pipefail
cd "$(dirname "$0")/.."
V=target/verify
mkdir -p "$V"

echo "== regenerate and check idempotence"
cargo run -q -p example-crud --bin example-crud-generate | tee "$V/generate.log"
if grep -q -E "Created|Updated" "$V/generate.log"; then
  echo "DRIFT: generated files were out of date and have been rewritten; review and commit them" >&2
  exit 1
fi

echo "== openapi-spec-validator (independent, Python)"
[ -x "$V/venv/bin/pip" ] || { rm -rf "$V/venv"; python3 -m venv "$V/venv"; }
"$V/venv/bin/pip" install -q openapi-spec-validator
"$V/venv/bin/python" - <<'PY'
import json
from openapi_spec_validator import validate
validate(json.load(open("examples/crud/openapi.json")))
print("OpenAPI 3.1 document is valid")
PY

echo "== tsc --strict"
[ -x "$V/ts/node_modules/.bin/tsc" ] || (rm -rf "$V/ts" && mkdir -p "$V/ts" && cd "$V/ts" && npm init -y >/dev/null && npm install --silent typescript@5)
rm -rf "$V/out" && mkdir -p "$V/out"
# `types: []` keeps stray @types packages (e.g. a parent node_modules) out of the check.
"$V/ts/node_modules/.bin/tsc" -p examples/crud/sdk-check/tsconfig.json
"$V/ts/node_modules/.bin/tsc" -p examples/crud/sdk-check/tsconfig.json --noEmit false --outDir "$V/out"
echo '{"type":"module"}' > "$V/out/package.json"

echo "== live round trip"
cargo build -q -p example-crud
if (exec 3<>/dev/tcp/127.0.0.1/3001) 2>/dev/null; then echo "port 3001 is busy" >&2; exit 1; fi
target/debug/example-crud &
SERVER=$!
trap 'kill $SERVER 2>/dev/null || true' EXIT
for _ in $(seq 1 50); do (exec 3<>/dev/tcp/127.0.0.1/3001) 2>/dev/null && break; sleep 0.1; done
node examples/crud/sdk-check/round_trip.mjs "$V/out/client.js" http://127.0.0.1:3001
echo "ALL SDK CHECKS PASSED"
