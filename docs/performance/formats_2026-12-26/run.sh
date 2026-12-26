#!/usr/bin/env bash
# Linux benchmark. Use the scripts from this checkout for both builds.
set -euo pipefail
if (( $# != 7 )); then
  echo "usage: bash $0 JSH_7918156 JSH_6b0bcc4 CPU_A CPU_B CPU_C CPU_D OUT" >&2
  exit 2
fi
old=$1
new=$2
out=$7
for exe in "$old" "$new"; do test -x "$exe"; done
for cpu in "$3" "$4" "$5" "$6"; do taskset -c "$cpu" true; done
export PYTHONDONTWRITEBYTECODE=1
disk=$(python3 -c 'import tempfile; print(tempfile.gettempdir())')
test "$(stat -f -c %T "$disk")" != tmpfs || { echo "Choose a non-tmpfs TMPDIR" >&2; exit 2; }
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
  local dir=$disk method=direct baseline=$old ref=7918156
  local flags=() name
  case "$label" in
    rss) method=blocking ;;
    tmpfs|extra) dir=/dev/shm ;;
    same) dir=/dev/shm; baseline=$new; ref=6b0bcc4 ;;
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
a=mapfile_lines
v=mapfile_verbatim
batch=0
for cpu in "$3" "$4" "$5" "$6"; do
  batch=$((batch+1))
  case "$batch" in
    1) order=("$d" "$r" "$a" "$v") ;;
    2) order=("$a" "$v" "$d" "$r") ;;
    3) order=("$r" "$d" "$v" "$a") ;;
    4) order=("$v" "$a" "$r" "$d") ;;
  esac
  if ((batch % 2)); then
    measure tmpfs 512 31100 "$a" "$v"
    measure direct 512 31200 "${order[@]}"
  else
    measure extra 512 31300 "$a"
    measure same 256 31400 "$a"
  fi
  measure rss 128 31500 "${order[@]}" ndjson_spaced_sum ndjson_irregular_layout_sum \
    mapfile_index mapfile_distributed mapfile_nul_output
  if ((batch % 2)); then
    measure same 256 31400 "$a"
    measure extra 512 31300 "$a"
  else
    measure direct 512 31200 "${order[@]}"
    measure tmpfs 512 31100 "$v" "$a"
  fi
  mark startup
  taskset -c "$cpu" python3 scripts/bench_startup.py --method blocking \
    --binary previous "$old" --binary new "$new" --order-seed "$((31600+batch))" \
    --samples 400 --case simple --case literal_script --case strict_header \
    --case parameter_query --case parameter_script --case stream_query \
    --case strict_query --case env_script --output "$out/startup-$batch.json"
  mark finished
done
