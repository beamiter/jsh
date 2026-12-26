#!/usr/bin/env bash
# From the repo root on Linux, using the same drivers for both versions.
set -euo pipefail
if (( $# != 7 )); then
  echo "usage: bash $0 JSH_9e3139e JSH_97c333d CPU_A CPU_B CPU_C CPU_D OUT" >&2
  exit 2
fi
out=$7
mkdir "$out"
tmp=$(mktemp -d)
trap 'rm -f "$tmp/old" "$tmp/new" "$tmp/ctl"; rmdir "$tmp"' EXIT
old=$tmp/old
new=$tmp/new
ctl=$tmp/ctl
cp "$1" "$old"
cp "$2" "$new"
cp "$2" "$ctl"
for exe in "$old" "$new" "$ctl"; do test -x "$exe"; done
for cpu in "$3" "$4" "$5" "$6"; do taskset -c "$cpu" true; done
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

measure() {
  local label=$1 samples=$2 seed=$3
  shift 3
  local method=direct baseline=$old ref=9e3139e
  local flags=() name
  case "$label" in
    rss) method=blocking ;;
    twin) method=blocking; baseline=$ctl; ref=97c333d ;;
    same) baseline=$new; ref=97c333d ;;
  esac
  for name in "$@"; do flags+=(--case "$name"); done
  mark "$label"
  taskset -c "$cpu" python3 scripts/bench_value_pipelines.py \
    --baseline "$baseline" --baseline-ref "$ref" --candidate "$new" \
    "--$method-wait" --order-seed "$((seed + batch))" \
    --rows 300000 --warmups 2 --samples "$samples" \
    --output "$out/$label-$batch.json" "${flags[@]}"
}

launch() {
  local label=$1 samples=$2 seed=$3
  shift 3
  local method=blocking baseline=$old
  local flags=() name
  case "$label" in
    inherited) method=inherited ;;
    self) baseline=$new ;;
  esac
  for name in "$@"; do flags+=(--case "$name"); done
  mark "$label"
  taskset -c "$cpu" python3 scripts/bench_startup.py --method "$method" \
    --binary previous "$baseline" --binary new "$new" --order-seed "$((seed + batch))" \
    --samples "$samples" --output "$out/$label-$batch.json" "${flags[@]}"
}

d=ndjson_dynamic_sum
r=ndjson_changing_layout_sum
a=mapfile_lines
v=mapfile_verbatim
u=mapfile_verbatim_unterminated
batch=0
for cpu in "$3" "$4" "$5" "$6"; do
  batch=$((batch+1))
  case "$batch" in
    1) order=("$d" "$r" "$a" "$v" "$u") ;;
    2) order=("$a" "$u" "$v" "$d" "$r") ;;
    3) order=("$r" "$d" "$u" "$v" "$a") ;;
    4) order=("$v" "$a" "$r" "$u" "$d") ;;
  esac
  if ((batch % 2)); then
    launch env 1000 34000 env_script env_file
    measure direct 512 34100 "${order[@]}"
    measure same 256 34200 "$v" "$a"
  else
    launch inherited 1000 34300 env_file env_script
    measure extra 512 34400 "$v" "$a"
    measure twin 128 34500 "$r" "$d"
  fi
  launch startup 400 34600 simple literal_script strict_header parameter_query stream_query env_state env_predicate
  measure rss 128 34700 "${order[@]}" ndjson_spaced_sum ndjson_irregular_layout_sum \
    mapfile_index mapfile_distributed mapfile_nul_output
  launch self 400 34800 env_script
  if ((batch % 2)); then
    measure twin 128 34500 "$d" "$r"
    measure extra 512 34400 "$a" "$v"
    launch inherited 1000 34300 env_script env_file
  else
    measure same 256 34200 "$a" "$v"
    measure direct 512 34100 "${order[@]}"
    launch env 1000 34000 env_file env_script
  fi
  mark finished
done
