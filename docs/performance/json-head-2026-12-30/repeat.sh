#!/usr/bin/env bash
# Repeat the small-file and changing-width cases with more launch pairs.
set -euo pipefail
if [[ $# != 3 ]]; then
    echo "usage: $0 OUT PREVIOUS_RELEASE NEW_RELEASE" >&2
    exit 2
fi
out=$1
mkdir "$out"
for cpu in 2 3; do
    driver=(taskset -c "$cpu" python3 scripts/bench_value_pipelines.py --direct-wait
            --baseline "$2" --candidate "$3" --baseline-ref 64ab396
            --samples 96 --warmups 4 --order-seed 45319)
    "${driver[@]}" --rows 1000 --case open_json_head --case startup --output "$out/small$cpu.json"
    "${driver[@]}" --rows 100000 --case open_json_head_variable --output "$out/variable$cpu.json"
done
python3 "$(dirname "$0")/paired.py" "$out"/{small,variable}{2,3}.json > "$out/paired.tsv"
