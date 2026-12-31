#!/usr/bin/env bash
# Compare the validation retry in isolation, then check the entire change.
# Run from the repository root with a fresh output directory.
set -euo pipefail
if [[ $# != 5 ]]; then
    echo "usage: $0 OUT ORIGINAL_RELEASE FILTERED_RELEASE NEW_RELEASE PRE_FIX_RELEASE" >&2
    exit 2
fi
out=$1
here=$(dirname "$0")
mkdir "$out"
stage=$(mktemp -d)
trap 'rm -f "$stage/original" "$stage/filtered" "$stage/new"; rmdir "$stage"' EXIT
for pair in "original:$2" "filtered:$3" "new:$4"; do
    cp --reflink=never -- "${pair#*:}" "$stage/${pair%%:*}"
    cmp "${pair#*:}" "$stage/${pair%%:*}"
done
for cpu in 2 3; do
    run=(taskset -c "$cpu" python3 scripts/bench_value_pipelines.py
         --candidate "$stage/new" --direct-wait --rows 100000 --warmups 3
         --order-seed "$((68700 + cpu))")
    "${run[@]}" --baseline "$stage/filtered" --baseline-ref 200d615 --samples 48 \
        --case open_json_head_sixth --case open_json_head_intermittent \
        --case open_json_head_nine --case open_json_head_ninetynine \
        --case open_json_head_dense --case open_json_head_irregular \
        --case open_json_count --case open_json_tail --case open_json_head \
        --output "$out/retry$cpu.json"
    "${run[@]}" --baseline "$stage/original" --baseline-ref 1124c2f --samples 16 \
        --case open_json_filtered_head --case open_json_filtered_tail \
        --output "$out/filter$cpu.json"
done
for metric in ms cpu_ms; do
    python3 "$here/../json-head-2026-12-30/paired.py" --metric "$metric" \
        "$out"/{retry,filter}{2,3}.json > "$out/$metric.tsv"
done
BASELINE_REF=1124c2f bash "$here/../json-layouts-2026-12-31/repeat.sh" \
    "$out/prefix" "$2" "$4" "$5"
taskset -c 2 python3 "$here/peak_rss.py" --old "$stage/original" --new "$stage/new" --out "$out/rss.json"
