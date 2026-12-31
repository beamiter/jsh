#!/usr/bin/env bash
# Run from the repository root on Linux, with jq, nu, taskset and cc on PATH.
set -euo pipefail
if [[ $# != 3 ]]; then
    echo "usage: $0 OUT PREVIOUS_RELEASE NEW_RELEASE" >&2
    exit 2
fi
out=$1
mkdir "$out"
here=$(dirname "$0")
stage=$(mktemp -d)
trap 'rm -f "$stage/old" "$stage/new"; rmdir "$stage"' EXIT
cp --reflink=never -- "$2" "$stage/old"
cp --reflink=never -- "$3" "$stage/new"
cmp "$2" "$stage/old"
cmp "$3" "$stage/new"
baseline=(--baseline "$stage/old" --baseline-ref 1124c2f)
common=(--direct-wait --rows 100000 --candidate "$stage/new")
filtered=(--case open_json_filtered_head --case open_json_filtered_tail)
for cpu in 2 3; do
    run=(taskset -c "$cpu" python3 scripts/bench_value_pipelines.py)
    "${run[@]}" "${common[@]}" "${baseline[@]}" "${filtered[@]}" \
        --case open_json_filtered_early --case open_json_filtered_empty \
        --samples 20 --warmups 2 --order-seed "$((41700 + cpu))" --output "$out/filter$cpu.json"
    "${run[@]}" "${common[@]}" "${baseline[@]}" \
        --case open_json_head --case open_json_tail --case open_json_count --case open_json_filtered_sum \
        --samples 48 --warmups 4 --order-seed "$((41700 + cpu))" --output "$out/control$cpu.json"
done
for metric in ms cpu_ms; do
    python3 "$here/../json-head-2026-12-30/paired.py" --metric "$metric" \
        "$out"/{filter,control}{2,3}.json > "$out/$metric.tsv"
done
# Keep cross-tool samples separate from the randomized two-build comparisons.
run=(taskset -c 2 python3 scripts/bench_value_pipelines.py "${common[@]}" "${filtered[@]}"
     --case open_json_head --samples 12 --warmups 2)
"${run[@]}" "${baseline[@]}" --references --output "$out/jq.json"
"${run[@]}" --nushell --output "$out/nu.json"
taskset -c 2 python3 "$here/peak_rss.py" --old "$stage/old" --new "$stage/new" --out "$out/rss.json"
