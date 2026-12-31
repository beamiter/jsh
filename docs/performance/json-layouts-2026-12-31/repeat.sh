#!/usr/bin/env bash
# Repeat the compact prefix control with fresh copies and a different seed.
set -euo pipefail
if [[ $# != 4 ]]; then
    echo "usage: $0 OUT PREVIOUS_RELEASE NEW_RELEASE PRE_FIX_RELEASE" >&2
    exit 2
fi
out=$1
mkdir "$out"
stage=$(mktemp -d)
trap 'rm -f "$stage/old" "$stage/new" "$stage/pre"; rmdir "$stage"' EXIT
cp --reflink=never -- "$2" "$stage/old"
cp --reflink=never -- "$3" "$stage/new"
cp --reflink=never -- "$4" "$stage/pre"
cmp "$2" "$stage/old"
cmp "$3" "$stage/new"
cmp "$4" "$stage/pre"
for cpu in 3 2; do
    driver=(taskset -c "$cpu" python3 scripts/bench_value_pipelines.py
            --candidate "$stage/new" --direct-wait --rows 100000 --warmups 4
            --order-seed 64127 --case open_json_head)
    "${driver[@]}" --baseline "$stage/old" --baseline-ref "${BASELINE_REF:-70b49f7}" \
        --case startup --samples 160 --output "$out/cpu$cpu.json"
    "${driver[@]}" --baseline "$stage/pre" --baseline-ref 64ab396 \
        --samples 96 --output "$out/pre$cpu.json"
done
for metric in ms cpu_ms; do
    python3 "$(dirname "$0")/../json-head-2026-12-30/paired.py" --metric "$metric" \
        "$out"/{cpu,pre}{2,3}.json > "$out/$metric.tsv"
done
