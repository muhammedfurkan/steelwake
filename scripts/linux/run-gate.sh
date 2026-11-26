#!/usr/bin/env bash
# Runs scripts/gate.sh (plus the 1.85 library check) inside the Linux gate image. Optional: needs Docker.
# The source is copied into the container's own /work first (always the same path, because test binaries bake in
# CARGO_MANIFEST_DIR, which the cache volume would otherwise keep stale): compiling and linking over a macOS bind mount is slow
# enough to trip the timeouts of the tests that build generated projects (and macOS tar must not add `._*` AppleDouble files:
# trybuild reads them as sources). Gate logs are copied back to target/gate-logs-linux.
# First run builds the image and compiles everything; the `steelwake-cache` volume keeps it afterwards.
set -eu
cd "$(dirname "$0")/../.."
docker build -t steelwake-linux-gate scripts/linux
name=steelwake-gate-run
docker rm -f "$name" >/dev/null 2>&1 || true
status=0
COPYFILE_DISABLE=1 tar --no-xattrs --exclude=./target --exclude=./benchmarks/target --exclude=./fuzz/target --exclude=./.git -cf - . \
  | docker run -i --name "$name" --init -e CARGO_BUILD_JOBS="${JOBS:-4}" -e RUST_TEST_THREADS="${JOBS:-4}" \
      -v steelwake-cache:/cache steelwake-linux-gate bash -c '
        set -u
        tar -xf - -C /work && cd /work
        ./scripts/gate.sh; status=$?
        # gate.sh stops at the first failing test binary; this run reports every failure.
        cargo test --workspace --all-features --locked --no-fail-fast >target/gate-logs/test-no-fail-fast.log 2>&1 || true
        cargo +1.85.0 check --workspace --lib --locked --exclude steelwake-cli >target/gate-logs/msrv-linux.log 2>&1 \
          && echo "PASS  msrv-1.85" || { echo "FAIL  msrv-1.85 (see target/gate-logs/msrv-linux.log)"; status=1; }
        exit $status' || status=$?
rm -rf target/gate-logs-linux && mkdir -p target/gate-logs-linux
docker cp "$name":/work/target/gate-logs/. target/gate-logs-linux
docker rm -f "$name" >/dev/null 2>&1 || true
exit $status
