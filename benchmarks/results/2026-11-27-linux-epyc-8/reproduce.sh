#!/usr/bin/env bash
# Arguments: release steelwake-app, hyper-raw-tpc, loadgen and the server's ab4.sh harness.
set -eu
steelwake=$(realpath "${1:?supply the steelwake-app binary}")
hyper=$(realpath "${2:?supply the hyper-raw-tpc binary}")
export LOADGEN
LOADGEN=$(realpath "${3:?supply the loadgen binary}")
harness=${4:-/opt/gunwale-bench/ab4.sh}
export PORT=28081 CONNS=96 WORKERS=2 SERVER_CPUS=8-9 LOADGEN_CPUS=10-15 LG_THREADS=6
export DURATION=4 WARMUP=1 SAMPLE_START=1.5 SAMPLE_LEN=2.5
unset THREAD_PER_CORE
for round in 0 1 2 3 4; do
    index=$round
    for route in plaintext json path_query post_valid post_invalid not_found; do
        pair=("tpc:selected=$steelwake" "hyper=$hyper")
        if (( index % 2 )); then
            pair=("${pair[1]}" "${pair[0]}")
        fi
        bash "$harness" "$route" 1 "${pair[@]}"
        index=$((index + 1))
    done
done
