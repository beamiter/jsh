#!/usr/bin/env bash
# Linux. Use the benchmark scripts from the revision containing this file.
set -euo pipefail
if (( $# != 7 )); then
  echo "usage: bash $0 JSH_9080814 JSH_d0c06f3 CPU_A CPU_B CPU_C CPU_D OUT" >&2
  exit 2
fi
old=$1
new=$2
out=$7
for exe in "$old" "$new"; do test -x "$exe"; done
for cpu in "$3" "$4" "$5" "$6"; do taskset -c "$cpu" true; done
export PYTHONDONTWRITEBYTECODE=1
disk=$(python3 -c 'import tempfile; print(tempfile.gettempdir())')
test "$(stat -f -c %T /dev/shm)" = tmpfs
test "$(TMPDIR=/dev/shm python3 -c 'import tempfile; print(tempfile.gettempdir())')" = /dev/shm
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
  local label=$1 samples=$2 seed=$3
  shift 3
  local dir=$disk method=direct baseline=$old ref=9080814
  local flags=() name
  case "$label" in
    rss) method=blocking ;;
    tmpfs) dir=/dev/shm ;;
    same) baseline=$new; ref=d0c06f3 ;;
  esac
  for name in "$@"; do flags+=(--case "$name"); done
  mark "$label"
  TMPDIR=$dir taskset -c "$cpu" python3 scripts/bench_value_pipelines.py \
    --baseline "$baseline" --baseline-ref "$ref" --candidate "$new" \
    "--$method-wait" --order-seed "$((seed + batch))" \
    --rows 300000 --warmups 2 --samples "$samples" \
    --output "$out/$label-$batch.json" "${flags[@]}"
}

d=ndjson_dynamic_sum
r=ndjson_changing_layout_sum
i=mapfile_index
a=mapfile_lines
batch=0
for cpu in "$3" "$4" "$5" "$6"; do
  batch=$((batch+1))
  # Each main workload occupies each launch position once.
  case "$batch" in
    1) order=("$d" "$r" "$i" "$a") ;;
    2) order=("$i" "$a" "$d" "$r") ;;
    3) order=("$r" "$d" "$a" "$i") ;;
    4) order=("$a" "$i" "$r" "$d") ;;
  esac
  if ((batch % 2)); then
    measure direct 512 18200 "${order[@]}"
    measure tmpfs 256 18300 "$d" "$a"
  else
    measure extra 512 18400 "$d"
    measure same 128 18500 "$i" "$d"
  fi
  measure rss 128 18600 "${order[@]}" ndjson_spaced_sum ndjson_irregular_layout_sum \
    mapfile_load mapfile_distributed
  if ((batch % 2)); then
    measure same 128 18500 "$d" "$i"
    measure extra 512 18400 "$d"
  else
    measure tmpfs 256 18300 "$a" "$d"
    measure direct 512 18200 "${order[@]}"
  fi
  mark startup
  taskset -c "$cpu" python3 scripts/bench_startup.py --method blocking \
    --binary previous "$old" --binary new "$new" --order-seed "$((18700+batch))" \
    --samples 400 --case simple --case literal_script --case quoted_fields \
    --case env_script --case env_state --case stream_query --case strict_query \
    --output "$out/startup-$batch.json"
  mark finished
done
