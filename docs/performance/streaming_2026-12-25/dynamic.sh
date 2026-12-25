#!/usr/bin/env bash
# Longer follow-up on dynamic NDJSON. Run from the repository root.
set -euo pipefail
if [[ $# != 7 ]]; then
  echo "usage: bash $0 JSH_bab53ed JSH_578501b CPU_A CPU_B CPU_C CPU_D OUTPUT_DIR" >&2
  exit 2
fi
old=$1
new=$2
out=$7
for binary in "$old" "$new"; do test -x "$binary"; done
for cpu in "$3" "$4" "$5" "$6"; do taskset -c "$cpu" true; done
mkdir "$out"
export PYTHONDONTWRITEBYTECODE=1

measure() {
  local group=$1 baseline=$2 ref=$3 samples=$4 seed=$5 file
  printf -v file '%s/%s-%02d.json' "$out" "$group" "$batch"
  printf '%s %s %d cpu=%s\n' "$(date -u +%T)" "$group" "$batch" "$cpu" | tee -a "$out/timing.txt"
  taskset -c "$cpu" python3 scripts/bench_value_pipelines.py --blocking-wait \
    --baseline "$baseline" --baseline-ref "$ref" --candidate "$new" \
    --order-seed "$((seed + batch))" --rows 300000 --warmups 2 --samples "$samples" \
    --case ndjson_dynamic_sum --output "$file"
}
# Each CPU occupies each position once. Alternate the control order.
batch=0
for cpu in "$3" "$4" "$5" "$6" "$4" "$5" "$6" "$3" "$5" "$6" "$3" "$4" "$6" "$3" "$4" "$5"; do
  batch=$((batch + 1))
  if ((batch % 2)); then
    measure comparison "$old" bab53ed 512 11800
    measure identical "$new" 578501b 256 11900
  else
    measure identical "$new" 578501b 256 11900
    measure comparison "$old" bab53ed 512 11800
  fi
done
