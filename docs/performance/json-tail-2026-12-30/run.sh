#!/usr/bin/env bash
# Run from the repository root with two standard release builds.
set -euo pipefail
if [[ $# != 3 ]]; then
    echo "usage: $0 OUT PREVIOUS_RELEASE NEW_RELEASE" >&2
    exit 2
fi
out=$1
mkdir "$out"
# Stage both executables identically. Keep them outside the reports.
stage=$(mktemp -d)
trap 'rm -f "$stage/old" "$stage/new"; rmdir "$stage"' EXIT
cp --reflink=never -- "$2" "$stage/old"
cp --reflink=never -- "$3" "$stage/new"
cmp "$2" "$stage/old"
cmp "$3" "$stage/new"
for cpu in 2 3; do
    taskset -c "$cpu" python3 scripts/bench_value_pipelines.py \
        --baseline "$stage/old" --baseline-ref 395ba6e --candidate "$stage/new" \
        --direct-wait --rows 100000 --samples 48 --warmups 4 --order-seed 45319 \
        --case open_json_tail_escaped --case open_json_tail_exponent --case open_json_tail \
        --case open_json_head --case open_json_head_escaped --case open_json_head_variable \
        --case open_json_count --output "$out/cpu$cpu.json"
done
python3 "$(dirname "$0")/../json-head-2026-12-30/paired.py" \
    "$out"/cpu{2,3}.json > "$out/paired.tsv"
