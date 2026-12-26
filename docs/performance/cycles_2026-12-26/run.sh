#!/usr/bin/env bash
# Linux, GNU time and Python 3.12. Run from the current repository root.
set -euo pipefail
if (( $# != 9 )); then
  echo "usage: bash $0 JSH_76317aa JSH_1850e2d JSH_4daac10 JSH_6643df1 CPU_A CPU_B CPU_C CPU_D OUTPUT" >&2
  exit 2
fi
old=$1
new=$2
prior=$3
before=$4
out=$9
for exe in "$old" "$new" "$prior" "$before"; do test -x "$exe"; done
for cpu in "$5" "$6" "$7" "$8"; do taskset -c "$cpu" true; done
test "$(stat -f -c %T /dev/shm)" = tmpfs
test "$(TMPDIR=/dev/shm python3 -c 'import tempfile; print(tempfile.gettempdir())')" = /dev/shm
export PYTHONDONTWRITEBYTECODE=1
disk=$(python3 -c 'import tempfile; print(tempfile.gettempdir())')
mkdir "$out"

mark() {
  {
    printf '%s %s %d cpu=%s' "$(date -u +%T)" "$1" "$batch" "$cpu"
    if [[ -r /sys/fs/cgroup/cpu.stat ]]; then
      awk '$1=="nr_throttled" || $1=="throttled_usec" {printf " %s=%s",$1,$2}' /sys/fs/cgroup/cpu.stat
    fi
    printf '\n'
  } | tee -a "$out/timing.txt"
}

measure() {
  local group=$1 method=$2 count=$3 tag=$4 binary=$5 ref=$6 rows=$7
  shift 7
  local tmp=$disk name flags=()
  if [[ $group == tmpfs ]]; then tmp=/dev/shm; fi
  for name in "$@"; do flags+=(--case "$name"); done
  mark "$group"
  TMPDIR=$tmp taskset -c "$cpu" python3 scripts/bench_value_pipelines.py \
    --baseline "$binary" --baseline-ref "$ref" --candidate "$new" \
    "--$method-wait" --order-seed "$((15000 + 100*tag + batch))" \
    --rows "$rows" --warmups 2 --samples "$count" \
    --output "$out/$group-$batch.json" "${flags[@]}"
}

batch=0
for cpu in "$5" "$6" "$7" "$8" "$7" "$8" "$5" "$6"; do
  batch=$((batch+1))
  # The second visit to a CPU reverses the method and input orders.
  a=ndjson_changing_layout_sum
  b=ndjson_dynamic_sum
  c=mapfile_lines
  case "$batch" in
    1|7) primary=("$a" "$b" "$c") ;;
    2|8) primary=("$b" "$c" "$a") ;;
    3|5) primary=("$c" "$b" "$a") ;;
    4|6) primary=("$a" "$c" "$b") ;;
  esac
  reverse=("${primary[2]}" "${primary[1]}" "${primary[0]}")
  if ((batch <= 4)); then
    measure direct direct 512 0 "$old" 76317aa 300000 "${primary[@]}"
    measure same direct 128 3 "$new" 1850e2d 300000 "${reverse[@]}"
    measure wrapped blocking 512 1 "$old" 76317aa 300000 "${reverse[@]}"
    measure tmpfs direct 256 2 "$old" 76317aa 300000 "${primary[@]}"
  else
    measure tmpfs direct 256 2 "$old" 76317aa 300000 "${reverse[@]}"
    measure wrapped blocking 512 1 "$old" 76317aa 300000 "${primary[@]}"
    measure same direct 128 3 "$new" 1850e2d 300000 "${primary[@]}"
    measure direct direct 512 0 "$old" 76317aa 300000 "${reverse[@]}"
  fi
  measure prior blocking 128 4 "$prior" 4daac10 300000 "${primary[@]}"
  measure pretrim blocking 128 5 "$before" 6643df1 300000 mapfile_lines
  measure large blocking 32 6 "$old" 76317aa 1000000 mapfile_lines
  measure controls blocking 64 7 "$old" 76317aa 300000 \
    ndjson_irregular_layout_sum ndjson_spaced_sum ndjson_mixed_sum ndjson_filtered_sum \
    json_changing_layout_sum mapfile_load mapfile_index mapfile_nul_output
  mark startup
  taskset -c "$cpu" python3 scripts/bench_startup.py --method blocking \
    --binary previous "$old" --binary new "$new" --order-seed "$((15800+batch))" \
    --samples 320 --case simple --case literal_script --case strict_script \
    --case quoted_script --case short_script --case quoted_fields --case env_script \
    --case env_state --case predicate --case strict_query --output "$out/startup-$batch.json"
  mark finished
done
