#!/usr/bin/env bash
# Run from the repository root with a fresh output directory.
set -euo pipefail
if [[ $# != 3 ]]; then
    echo "usage: $0 OUT PREVIOUS_RELEASE NEW_RELEASE" >&2
    exit 2
fi
out=$1
mkdir "$out"
stage=$(mktemp -d)
trap 'rm -f "$stage/old" "$stage/new"; rmdir "$stage"' EXIT
cp --reflink=never -- "$2" "$stage/old"
cp --reflink=never -- "$3" "$stage/new"
cmp "$2" "$stage/old"
cmp "$3" "$stage/new"
for cpu in 2 3; do
    taskset -c "$cpu" python3 scripts/bench_value_pipelines.py \
        --baseline "$stage/old" --baseline-ref 70b49f7 --candidate "$stage/new" \
        --direct-wait --rows 100000 --samples 48 --warmups 4 --order-seed 81871 \
        --case open_json_head --case open_json_head_variable --case open_json_head_labels \
        --case open_json_head_irregular --case open_json_head_early --case open_json_head_dense \
        --case open_json_head_exponent --case open_json_tail_exponent \
        --case open_json_tail_early --case open_json_tail_dense \
        --case open_json_tail --case open_json_count --output "$out/cpu$cpu.json"
    taskset -c "$cpu" python3 "$(dirname "$0")/git_refs.py" \
        "$stage/old" "$stage/new" "$out/git$cpu.json"
done
python3 "$(dirname "$0")/../json-head-2026-12-30/paired.py" \
    "$out"/{cpu,git}{2,3}.json > "$out/paired.tsv"
python3 "$(dirname "$0")/../json-head-2026-12-30/paired.py" \
    --metric cpu_ms "$out"/{cpu,git}{2,3}.json > "$out/child-cpu.tsv"
