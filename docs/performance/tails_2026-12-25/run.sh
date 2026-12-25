#!/usr/bin/env bash
# Run from the repository root with Linux, Python 3.12 and GNU time.
set -euo pipefail
if [[ $# != 7 ]]; then
  echo "usage: bash $0 JSH_6643df1 JSH_b45b218 CPU_A CPU_B CPU_C CPU_D OUTPUT_DIR" >&2
  exit 2
fi
old=$1
new=$2
out=$7
for binary in "$old" "$new"; do test -x "$binary"; done
for cpu in "$3" "$4" "$5" "$6"; do taskset -c "$cpu" true; done
mkdir "$out"
export PYTHONDONTWRITEBYTECODE=1

mark() {
  {
    printf '%s %s %d cpu=%s' "$(date -u +%T)" "$1" "$batch" "$cpu"
    if [[ -r /sys/fs/cgroup/cpu.stat ]]; then
      awk '$1=="nr_throttled" || $1=="throttled_usec" {printf " %s=%s",$1,$2}' /sys/fs/cgroup/cpu.stat
    fi
    printf '\n'
  } | tee -a "$out/timing.txt"
}
queries() {
  local label=$1 method=$2 count=$3 seed=$4 previous=$5 ref=$6
  shift 6
  local cases=() name
  for name in "$@"; do cases+=(--case "$name"); done
  mark "$label"
  taskset -c "$cpu" python3 scripts/bench_value_pipelines.py \
    --baseline "$previous" --baseline-ref "$ref" --candidate "$new" \
    "--$method-wait" --order-seed "$((seed + batch))" --rows 300000 \
    --warmups 2 --samples "$count" --output "$out/$label-$batch.json" "${cases[@]}"
}
batch=0
# Each CPU sees each order once. Alternate the order of the two main
# workloads between methods, then exchange their positions in pass two.
for cpu in "$3" "$4" "$5" "$6" "$5" "$6" "$3" "$4"; do
  batch=$((batch + 1))
  left=ndjson_dynamic_sum
  right=mapfile_lines
  if ((batch == 2 || batch == 4 || batch == 5 || batch == 7)); then
    left=mapfile_lines
    right=ndjson_dynamic_sum
  fi
  if ((batch <= 4)); then
    queries wrapped blocking 512 12000 "$old" 6643df1 "$left" "$right"
    queries same direct 128 12200 "$new" b45b218 "$left" "$right"
    queries direct direct 512 12100 "$old" 6643df1 "$right" "$left"
  else
    queries direct direct 512 12100 "$old" 6643df1 "$right" "$left"
    queries same direct 128 12200 "$new" b45b218 "$left" "$right"
    queries wrapped blocking 512 12000 "$old" 6643df1 "$left" "$right"
  fi
  mark startup
  taskset -c "$cpu" python3 scripts/bench_startup.py --method blocking \
    --binary previous "$old" --binary new "$new" --order-seed "$((12300 + batch))" \
    --samples 480 --case simple --case literal_script --case strict_script \
    --case quoted_script --case short_script --case commented_script \
    --case stream_query --case strict_query --output "$out/startup-$batch.json"
  queries additional blocking 128 12400 "$old" 6643df1 \
    ndjson_changing_layout_sum ndjson_spaced_sum mapfile_load
  queries controls blocking 32 12500 "$old" 6643df1 \
    ndjson_irregular_layout_sum json_changing_layout_sum ndjson_dynamic_file_sum \
    ndjson_mixed_sum ndjson_varying_tag_sum json_spaced_sum
  mark finished
done
