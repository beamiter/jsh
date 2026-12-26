#!/usr/bin/env bash
# Recheck the packaged build after unifying the two help renderers.
set -euo pipefail
if (( $# != 7 )); then
  echo "usage: bash $0 JSH_76317aa JSH_6fd9a7d CPU_A CPU_B CPU_C CPU_D OUTPUT" >&2
  exit 2
fi
old=$1
new=$2
out=$7
for exe in "$old" "$new"; do test -x "$exe"; done
for cpu in "$3" "$4" "$5" "$6"; do taskset -c "$cpu" true; done
export PYTHONDONTWRITEBYTECODE=1
test "$(stat -f -c %T /dev/shm)" = tmpfs
test "$(TMPDIR=/dev/shm python3 -c 'import tempfile; print(tempfile.gettempdir())')" = /dev/shm
mkdir "$out"

measure() {
  local method=$1 count=$2 seed=$3
  shift 3
  local mode=$method
  if [[ $method == tmpfs ]]; then mode=direct; fi
  taskset -c "$cpu" python3 scripts/bench_value_pipelines.py \
    --baseline "$old" --baseline-ref 76317aa --candidate "$new" \
    "--$mode-wait" --order-seed "$((seed + batch))" \
    --rows 300000 --warmups 2 --samples "$count" \
    --case "$1" --case "$2" --case "$3" --output "$out/$method-$batch.json"
}

batch=0
a=ndjson_changing_layout_sum
b=ndjson_dynamic_sum
c=mapfile_lines
for cpu in "$3" "$4" "$5" "$6"; do
  batch=$((batch+1))
  echo "$(date -u +%T) start $batch cpu=$cpu" | tee -a "$out/timing.txt"
  if ((batch % 2)); then
    measure direct 512 16100 "$a" "$b" "$c"
    measure blocking 128 16200 "$c" "$b" "$a"
    TMPDIR=/dev/shm measure tmpfs 512 16400 "$a" "$b" "$c"
  else
    TMPDIR=/dev/shm measure tmpfs 512 16400 "$c" "$b" "$a"
    measure blocking 128 16200 "$a" "$b" "$c"
    measure direct 512 16100 "$c" "$b" "$a"
  fi
  taskset -c "$cpu" python3 scripts/bench_startup.py --method blocking \
    --binary previous "$old" --binary new "$new" --order-seed "$((16300+batch))" \
    --samples 320 --case literal_script --case quoted_fields --case env_script \
    --case env_state --output "$out/startup-$batch.json"
  echo "$(date -u +%T) finish $batch cpu=$cpu" | tee -a "$out/timing.txt"
done
