#!/usr/bin/env bash
# Follow-up for the three startup cases and mapfile output. Pass the same
# four CPUs as run.sh. Visit them in reverse order using new order seeds.
set -euo pipefail
if [[ $# != 7 ]]; then
  echo "usage: bash $0 JSH_850b38d JSH_61c0b39 CPU_A CPU_B CPU_C CPU_D OUTPUT_DIR" >&2
  exit 2
fi
old=$1
new=$2
results=$7
for binary in "$old" "$new"; do test -x "$binary"; done
for id in "$3" "$4" "$5" "$6"; do taskset -c "$id" true; done
mkdir "$results"
export PYTHONDONTWRITEBYTECODE=1

mark() {
  {
    printf '%s %s cpu=%s' "$(date -u +%T)" "$1" "$cpu"
    if [[ -r /sys/fs/cgroup/cpu.stat ]]; then
      awk '$1=="nr_throttled" || $1=="throttled_usec" {printf " %s=%s",$1,$2}' /sys/fs/cgroup/cpu.stat
    fi
    printf '\n'
  } | tee -a "$results/timing.txt"
}
repeat_batch() {
  local batch=$1 cpu=$2
  mark launch
  taskset -c "$cpu" python3 scripts/bench_startup.py \
    --binary previous "$old" --binary new "$new" --method blocking \
    --order-seed "$((5520 + batch))" --output "$results/launch-$batch.json" \
    --case short_script --case simple --case literal_script --samples 3000
  mark identical
  taskset -c "$cpu" python3 scripts/bench_startup.py \
    --binary previous "$new" --binary new "$new" --method blocking \
    --order-seed "$((6520 + batch))" --output "$results/identical-$batch.json" \
    --case literal_script --samples 1200
  mark mapfile
  taskset -c "$cpu" python3 scripts/bench_value_pipelines.py \
    --baseline "$old" --baseline-ref 850b38d --candidate "$new" \
    --order-seed "$((5520 + batch))" --rows 300000 --warmups 2 --samples 120 \
    --output "$results/mapfile-$batch.json" --case mapfile_lines
  mark finished
}

repeat_batch 4 "$6"
repeat_batch 3 "$5"
repeat_batch 2 "$4"
repeat_batch 1 "$3"
