#!/usr/bin/env bash
# Follow-up to the rotating-field P99 increase in the main series.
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
mkdir "$out"
export PYTHONDONTWRITEBYTECODE=1
run() {
  local label=$1 samples=$2 baseline=$3 ref=$4 seed=$5
  {
    printf '%s %s %d cpu=%s' "$(date -u +%T)" "$label" "$batch" "$cpu"
    if [[ -r /sys/fs/cgroup/cpu.stat ]]; then
      awk '$1=="nr_throttled" || $1=="throttled_usec" {printf " %s=%s",$1,$2}' /sys/fs/cgroup/cpu.stat
    fi
    printf '\n'
  } | tee -a "$out/timing.txt"
  taskset -c "$cpu" python3 scripts/bench_value_pipelines.py \
    --baseline "$baseline" --baseline-ref "$ref" --candidate "$new" \
    --direct-wait --order-seed "$((seed + batch))" \
    --rows 300000 --warmups 2 --samples "$samples" \
    --output "$out/$label-$batch.json" --case ndjson_changing_layout_sum
}
batch=0
for cpu in "$3" "$4" "$5" "$6"; do
  batch=$((batch+1))
  if ((batch % 2)); then
    run same 256 "$new" d0c06f3 19100
  fi
  run direct 1024 "$old" 9080814 19000
  if ((batch % 2 == 0)); then
    run same 256 "$new" d0c06f3 19100
  fi
done
date -u +'%T finished' >>"$out/timing.txt"
