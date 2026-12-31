#!/usr/bin/env bash
# Resolve conflicting short-run and repeat measurements on the compact array.
set -euo pipefail
if [[ $# != 3 ]]; then
    echo "usage: $0 OUT PREVIOUS_RELEASE NEW_RELEASE" >&2
    exit 2
fi
out=$1
mkdir "$out"
stage=$(mktemp -d)
trap 'rm -f "$stage"/{old,new}{1,2}; rmdir "$stage"' EXIT
cp --reflink=never -- "$2" "$stage/old1"
cp --reflink=never -- "$3" "$stage/new1"
cp --reflink=never -- "$3" "$stage/new2"
cp --reflink=never -- "$2" "$stage/old2"
for slot in 1 2; do
    cmp "$2" "$stage/old$slot"
    cmp "$3" "$stage/new$slot"
    for cpu in 2 3; do
        run=(taskset -c "$cpu" python3 scripts/bench_value_pipelines.py
            --baseline "$stage/old$slot" --baseline-ref 1124c2f --candidate "$stage/new$slot"
            --order-seed "$((95000 + slot * 10 + cpu))" --direct-wait --warmups 4 --case open_json_head)
        "${run[@]}" --rows 100000 --samples 120 --output "$out/compact-$slot-$cpu.json"
        "${run[@]}" --rows 600000 --samples 32 --output "$out/large-$slot-$cpu.json"
    done
done
for metric in ms cpu_ms; do
    python3 "$(dirname "$0")/../json-head-2026-12-30/paired.py" --metric "$metric" \
        "$out"/{compact,large}-*.json > "$out/$metric.tsv"
done
