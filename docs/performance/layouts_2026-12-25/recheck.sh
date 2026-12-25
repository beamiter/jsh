#!/usr/bin/env bash
# Separate repeat on two more CPUs plus a same-binary timing control.
set -euo pipefail
if [[ $# != 5 ]]; then
  echo "usage: bash $0 JSH_56c903c JSH_NEW CPU_C CPU_D OUTPUT_DIR" >&2
  exit 2
fi
old=$1
new=$2
results=$5
test -x "$old" && test -x "$new" || exit 2
[[ $3 != "$4" ]] || { echo "Choose two different CPU IDs" >&2; exit 2; }
for id in "$3" "$4"; do taskset -c "$id" true; done
mkdir "$results"
export PYTHONDONTWRITEBYTECODE=1
compare() {
  local cpu=$1 batch=$2 kind=$3 runs=$4 ref=$5 baseline=$6
  printf '%s cpu=%s %s-%s\n' "$(date -u +%T)" "$cpu" "$kind" "$batch" | tee -a "$results/timing.txt"
  taskset -c "$cpu" python3 scripts/bench_value_pipelines.py \
    --baseline "$baseline" --baseline-ref "$ref" --candidate "$new" \
    --case ndjson_dynamic_sum --rows 300000 --warmups 2 --samples "$runs" \
    --output "$results/$kind-$batch.json"
  if [[ $kind == repeat ]]; then
    taskset -c "$cpu" python3 scripts/bench_startup.py \
      --binary previous "$old" --binary new "$new" --method blocking \
      --case simple --case short_script --case literal_script --case terminated_builtin \
      --samples 1600 --output "$results/launch-$batch.json"
  fi
}
compare "$3" 1 same 300 a000b2d "$new"
compare "$3" 1 repeat 600 56c903c "$old"
compare "$4" 2 repeat 600 56c903c "$old"
compare "$4" 2 same 300 a000b2d "$new"
date -u +%T | tee -a "$results/timing.txt"
