#!/usr/bin/env bash
# Runs the quality gates and prints one PASS/FAIL line per gate.
# Full logs go to target/gate-logs/. Exit status is non-zero if any gate fails.
# Usage: scripts/gate.sh [--quick]   (--quick skips the release build and compile-fail tests)
set -u
cd "$(dirname "$0")/.."
mkdir -p target/gate-logs
failed=0

run() {
  local name="$1"; shift
  local log="target/gate-logs/${name}.log"
  if "$@" >"$log" 2>&1; then
    echo "PASS  ${name}"
  else
    echo "FAIL  ${name}  (see ${log})"
    failed=1
  fi
}

export RUSTDOCFLAGS="${RUSTDOCFLAGS:--D warnings}"

run fmt          cargo fmt --all -- --check
run check        cargo check --workspace --all-features --locked
run clippy       cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
run test         cargo test --workspace --all-features --locked
run test-doc     cargo test --doc --workspace --all-features --locked
run test-min     cargo test -p steelwake --no-default-features --locked
run test-core-min cargo test -p steelwake-core --no-default-features --locked --lib
run doc          cargo doc --workspace --all-features --no-deps --locked
if [ "${1:-}" != "--quick" ]; then
  run build-release cargo build --workspace --release --locked
fi

exit "$failed"
