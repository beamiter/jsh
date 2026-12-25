#!/usr/bin/env bash
# Run from the repository root. Each report contains every observation.
set -euo pipefail
if [[ $# != 8 ]]; then
  echo "usage: bash $0 JSH_850b38d JSH_61c0b39 JSH_56c903c CPU_A CPU_B CPU_C CPU_D OUTPUT_DIR" >&2
  exit 2
fi
old=$1
new=$2
earlier=$3
results=$8
for binary in "$old" "$new" "$earlier"; do test -x "$binary"; done
for id in "$4" "$5" "$6" "$7"; do taskset -c "$id" true; done
mkdir "$results"
export PYTHONDONTWRITEBYTECODE=1

mark_batch() {
  {
    printf '%s %s cpu=%s' "$(date -u +%T)" "$1" "$cpu"
    if [[ -r /sys/fs/cgroup/cpu.stat ]]; then
      awk '$1=="nr_throttled" || $1=="throttled_usec" {printf " %s=%s",$1,$2}' /sys/fs/cgroup/cpu.stat
    fi
    printf '\n'
  } | tee -a "$results/timing.txt"
}
query() {
  local name=$1 count=$2 baseline=$3 ref=$4
  shift 4
  local args=() workload
  for workload in "$@"; do args+=(--case "$workload"); done
  mark_batch "$name"
  taskset -c "$cpu" python3 scripts/bench_value_pipelines.py \
    --baseline "$baseline" --baseline-ref "$ref" --candidate "$new" \
    --order-seed "$((4400 + batch))" --rows 300000 --warmups 2 --samples "$count" \
    --output "$results/$name-$batch.json" "${args[@]}"
}
launch() {
  local name=$1 baseline=$2
  shift 2
  mark_batch "$name"
  taskset -c "$cpu" python3 scripts/bench_startup.py \
    --binary previous "$baseline" --binary new "$new" --method blocking \
    --order-seed "$((4400 + batch))" --output "$results/$name-$batch.json" "$@"
}
run_batch() {
  local batch=$1 cpu=$2
  launch launch "$old" --case literal_script --case simple --case short_script --samples 2000
  if ((batch % 2)); then
    query dynamic 500 "$old" 850b38d ndjson_dynamic_sum
    query main 80 "$old" 850b38d mapfile_lines json_changing_layout_sum ndjson_changing_layout_sum
  else
    query main 80 "$old" 850b38d ndjson_changing_layout_sum json_changing_layout_sum mapfile_lines
    query dynamic 500 "$old" 850b38d ndjson_dynamic_sum
  fi
  query controls 40 "$old" 850b38d ndjson_irregular_layout_sum json_dynamic_sum \
    ndjson_stream_sum ndjson_varying_tag_sum ndjson_dynamic_file_sum \
    json_cross_sum json_spaced_sum ndjson_spaced_sum mapfile_load
  launch commands "$old" --case terminated_builtin --case literal_printf \
    --case positional_printf --case many_positionals --samples 400
  launch earlier "$earlier" --case literal_script --samples 1200
  mark_batch finished
}

run_batch 1 "$4"
run_batch 2 "$5"
run_batch 3 "$6"
run_batch 4 "$7"
