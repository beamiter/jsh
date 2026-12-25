#!/usr/bin/env bash
# Blocking wait for pipeline measurements. Repeat startup with the same executable under both labels as a control.
# The third argument is the first CPU for run.sh, used last here.
set -euo pipefail
if [[ $# != 7 ]]; then
  echo "usage: bash $0 JSH_bab53ed JSH_578501b CPU_A CPU_B CPU_C CPU_D OUTPUT_DIR" >&2
  exit 2
fi
old=$1
new=$2
results=$7
for binary in "$old" "$new"; do test -x "$binary"; done
for cpu in "$3" "$4" "$5" "$6"; do taskset -c "$cpu" true; done
mkdir "$results"
export PYTHONDONTWRITEBYTECODE=1
launch() {
  local mode=$1 previous=$2 samples=$3 offset=$4
  printf '%s %s cpu=%s\n' "$(date -u +%T)" "$mode" "$cpu" | tee -a "$results/timing.txt"
  taskset -c "$cpu" python3 scripts/bench_startup.py \
    --binary previous "$previous" --binary new "$new" --method blocking \
    --order-seed "$((offset + batch))" --case literal_script --samples "$samples" \
    --output "$results/$mode-$batch.json"
}
run_batch() {
  local batch=$1 cpu=$2
  if ((batch % 2)); then
    launch identical "$new" 800 11700
    launch launch "$old" 1600 11600
  else
    launch launch "$old" 1600 11600
    launch identical "$new" 800 11700
  fi
  printf '%s dynamic cpu=%s\n' "$(date -u +%T)" "$cpu" | tee -a "$results/timing.txt"
  taskset -c "$cpu" python3 scripts/bench_value_pipelines.py --blocking-wait \
    --baseline "$old" --baseline-ref bab53ed --candidate "$new" \
    --order-seed "$((11600 + batch))" --rows 300000 --warmups 2 --samples 256 \
    --case ndjson_dynamic_sum --output "$results/dynamic-$batch.json"
  printf '%s tail cpu=%s\n' "$(date -u +%T)" "$cpu" | tee -a "$results/timing.txt"
  local workloads=(ndjson_spaced_sum ndjson_changing_layout_sum mapfile_lines)
  if ((batch % 2 == 0)); then
    workloads=(mapfile_lines ndjson_changing_layout_sum ndjson_spaced_sum)
  fi
  taskset -c "$cpu" python3 scripts/bench_value_pipelines.py --blocking-wait \
    --baseline "$old" --baseline-ref bab53ed --candidate "$new" \
    --order-seed "$((11600 + batch))" --rows 300000 --warmups 2 --samples 256 \
    --case "${workloads[0]}" --case "${workloads[1]}" --case "${workloads[2]}" \
    --output "$results/tail-$batch.json"
}
run_batch 4 "$6"
run_batch 3 "$5"
run_batch 2 "$4"
run_batch 1 "$3"
