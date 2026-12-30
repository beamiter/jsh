#!/usr/bin/env bash
# Run from the project root. Use a fresh output directory so reruns
# do not replace the evidence for the original comparison.
set -euo pipefail
if [[ $# != 6 ]]; then
    echo "usage: $0 OUT BASE_OFF PREVIOUS_OFF NEW_OFF PREVIOUS_RELEASE NEW_RELEASE" >&2
    exit 2
fi
out=$1
mkdir "$out"
driver=(python3 scripts/bench_value_pipelines.py --direct-wait --rows 100000)
head=(--case open_json_head --samples 48 --warmups 4 --order-seed 92173)
release=(--baseline "$5" --candidate "$6" --baseline-ref 64ab396)

for core in 2 3; do
    run=(taskset -c "$core" "${driver[@]}" "${head[@]}")
    "${run[@]}" --baseline "$2" --baseline-ref caf93f6 --candidate "$3" \
        --case json_file_count --output "$out/reproduce$core.json"
    "${run[@]}" --baseline "$2" --baseline-ref caf93f6 --candidate "$4" \
        --output "$out/base$core.json"
    "${run[@]}" --baseline "$3" --baseline-ref 64ab396 --candidate "$4" \
        --output "$out/prior$core.json"
    "${run[@]}" "${release[@]}" --output "$out/release$core.json"
done

taskset -c 3 "${driver[@]}" "${release[@]}" --samples 24 --warmups 4 --order-seed 92173 \
    --case open_json_head_mixed --case open_json_head_variable --case open_json_head_nonfirst \
    --case open_json_head_nested --case open_json_head_escaped --case open_json_count \
    --case open_json_tail --case json_columns --case json_document_head --case json_file_count \
    --case startup --output "$out/layouts.json"

for rows in 1000 1000000; do
    taskset -c 3 python3 scripts/bench_value_pipelines.py --direct-wait --rows "$rows" \
        "${release[@]}" --case open_json_head --samples 24 --warmups 4 --order-seed 92173 \
        --output "$out/scale-$rows.json"
done

python3 "$(dirname "$0")/paired.py" "$out"/{base,prior,release,reproduce}{2,3}.json \
    "$out/layouts.json" "$out"/scale-*.json > "$out/paired.tsv"

if command -v jq >/dev/null; then
    taskset -c 3 "${driver[@]}" "${release[@]}" --samples 12 --warmups 2 \
        --case open_json_head --references --output "$out/jq.json"
fi
if command -v nu >/dev/null; then
    taskset -c 3 "${driver[@]}" --candidate "$6" --samples 12 --warmups 2 \
        --case open_json_head --nushell --output "$out/nu.json"
fi
