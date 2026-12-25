#!/usr/bin/env bash
# Recreate the full comparison from the repository root. Use a new output
# directory so partial measurements cannot be mixed with a previous run.
set -euo pipefail
if [[ $# != 6 ]]; then
  echo "usage: bash $0 JSH_56c903c JSH_NEW JSH_646a72c CPU_A CPU_B OUTPUT_DIR" >&2
  exit 2
fi
old=$1
new=$2
earlier=$3
results=$6
for binary in "$old" "$new" "$earlier"; do
  test -x "$binary"
done
[[ $4 != "$5" ]] || { echo "Choose two different CPU IDs" >&2; exit 2; }
for id in "$4" "$5"; do taskset -c "$id" true; done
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
measure_startup() {
  taskset -c "$cpu" python3 scripts/bench_startup.py \
    --binary previous "$old" --binary new "$new" --method blocking "$@"
}
measure_queries() {
  local name=$1 count=$2 baseline=$3 ref=$4
  shift 4
  local args=() workload
  for workload in "$@"; do args+=(--case "$workload"); done
  mark_batch "$name"
  taskset -c "$cpu" python3 scripts/bench_value_pipelines.py \
    --baseline "$baseline" --baseline-ref "$ref" --candidate "$new" \
    --rows 300000 --warmups 2 --samples "$count" \
    --output "$results/$name-$batch.json" "${args[@]}"
}
run_batch() {
  local batch=$1 cpu=$2
  mark_batch launch
  measure_startup --case simple --case short_script --samples 1600 --output "$results/launch-$batch.json"
  if ((batch <= 2)); then
    measure_queries primary 160 "$old" 56c903c ndjson_dynamic_sum mapfile_lines
    measure_queries layouts 80 "$old" 56c903c json_changing_layout_sum ndjson_changing_layout_sum \
      json_dynamic_sum ndjson_irregular_layout_sum
  else
    measure_queries layouts 80 "$old" 56c903c ndjson_irregular_layout_sum json_dynamic_sum \
      ndjson_changing_layout_sum json_changing_layout_sum
    measure_queries primary 160 "$old" 56c903c mapfile_lines ndjson_dynamic_sum
  fi
  measure_queries controls 40 "$old" 56c903c ndjson_stream_sum ndjson_varying_tag_sum \
    ndjson_dynamic_file_sum json_cross_sum json_spaced_sum ndjson_spaced_sum mapfile_load
  measure_queries dynamic 140 "$old" 56c903c ndjson_dynamic_sum
  if ((batch <= 2)); then
    mark_batch commands
    measure_startup --case terminated_builtin --case positional_printf --case literal_script \
      --case literal_printf --case many_positionals --samples 400 --output "$results/commands-$batch.json"
  else
    measure_queries earlier 64 "$earlier" 646a72c ndjson_dynamic_sum mapfile_lines \
      json_changing_layout_sum ndjson_changing_layout_sum
    mark_batch editor
    taskset -c "$cpu" python3 scripts/bench_editor.py --baseline "$old" --candidate "$new" \
      --case history --case mixed --enter cr --samples 40 --output "$results/editor-$batch.json"
  fi
  mark_batch finished
}

run_batch 1 "$4"
run_batch 2 "$5"
run_batch 3 "$5"
run_batch 4 "$4"
