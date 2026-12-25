#!/usr/bin/env bash
# Run from the repository root. Each report contains every observation.
set -euo pipefail
if [[ $# != 9 ]]; then
  echo "usage: bash $0 JSH_56c903c JSH_b105b21 JSH_a000b2d JSH_646a72c CPU_A CPU_B CPU_C CPU_D OUTPUT_DIR" >&2
  exit 2
fi
old=$1
new=$2
interim=$3
earlier=$4
results=$9
for binary in "$old" "$new" "$interim" "$earlier"; do test -x "$binary"; done
for id in "$5" "$6" "$7" "$8"; do taskset -c "$id" true; done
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
    --order-seed "$((3300 + batch))" --rows 300000 --warmups 2 --samples "$count" \
    --output "$results/$name-$batch.json" "${args[@]}"
}
launch() {
  local name=$1
  shift
  mark_batch "$name"
  taskset -c "$cpu" python3 scripts/bench_startup.py \
    --binary previous "$old" --binary new "$new" --method blocking \
    --output "$results/$name-$batch.json" "$@"
}
run_batch() {
  local batch=$1 cpu=$2
  launch launch --case simple --case short_script --samples 1600
  if ((batch % 2)); then
    query dynamic 400 "$old" 56c903c ndjson_dynamic_sum
    query main 80 "$old" 56c903c mapfile_lines json_changing_layout_sum ndjson_changing_layout_sum
  else
    query main 80 "$old" 56c903c ndjson_changing_layout_sum json_changing_layout_sum mapfile_lines
    query dynamic 400 "$old" 56c903c ndjson_dynamic_sum
  fi
  query controls 24 "$old" 56c903c ndjson_irregular_layout_sum json_dynamic_sum \
    ndjson_stream_sum ndjson_varying_tag_sum ndjson_dynamic_file_sum \
    json_cross_sum json_spaced_sum ndjson_spaced_sum mapfile_load
  query interim 120 "$interim" a000b2d ndjson_dynamic_sum
  launch commands --case literal_script --case terminated_builtin --samples 400
  if ((batch >= 3)); then
    query earlier 64 "$earlier" 646a72c json_changing_layout_sum ndjson_changing_layout_sum
  fi
  mark_batch finished
}

run_batch 1 "$5"
run_batch 2 "$6"
run_batch 3 "$7"
run_batch 4 "$8"
