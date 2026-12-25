#!/usr/bin/env bash
# Optional follow-up. Only benchmark input and output use tmpfs.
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
export TMPDIR=/dev/shm PYTHONDONTWRITEBYTECODE=1
test "$(stat -f -c %T "$TMPDIR")" = tmpfs
test "$(python3 -c 'import tempfile; print(tempfile.gettempdir())')" = "$TMPDIR"
mkdir -p "$out"
(set -C; : > "$out/tmpfs.txt")
batch=0
for cpu in "$3" "$4" "$5" "$6" "$5" "$6" "$3" "$4"; do
  batch=$((batch + 1))
  left=ndjson_dynamic_sum
  right=mapfile_lines
  if ((batch == 1 || batch == 3 || batch == 6 || batch == 8)); then
    left=mapfile_lines
    right=ndjson_dynamic_sum
  fi
  printf '%s tmpfs %d cpu=%s\n' "$(date -u +%T)" "$batch" "$cpu" | tee -a "$out/tmpfs.txt"
  taskset -c "$cpu" python3 scripts/bench_value_pipelines.py \
    --baseline "$old" --baseline-ref 6643df1 --candidate "$new" \
    --direct-wait --order-seed "$((12600 + batch))" --rows 300000 \
    --warmups 2 --samples 512 --output "$out/tmpfs-$batch.json" \
    --case "$left" --case "$right"
done
printf '%s finished\n' "$(date -u +%T)" | tee -a "$out/tmpfs.txt"
