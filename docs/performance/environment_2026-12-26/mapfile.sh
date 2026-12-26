#!/usr/bin/env bash
# Follow-up. Keep the executables on the workspace and move only the
# benchmark working directory (including input and output) to tmpfs.
set -euo pipefail
if (( $# != 7 )); then
  echo "usage: bash $0 JSH_9e3139e JSH_97c333d CPU_A CPU_B CPU_C CPU_D OUT" >&2
  exit 2
fi
out=$7
mkdir "$out"
tmp=$(mktemp -d)
trap 'rm -f "$tmp/old" "$tmp/new"; rmdir "$tmp"' EXIT
cp "$1" "$tmp/old"
cp "$2" "$tmp/new"
export PYTHONDONTWRITEBYTECODE=1 TMPDIR=/dev/shm
test "$(stat -f -c %T "$TMPDIR")" = tmpfs
test "$(python3 -c 'import tempfile; print(tempfile.gettempdir())')" = "$TMPDIR"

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
  local label=$1 baseline=old ref=9e3139e seed=34900 samples=512
  if [[ $label == control ]]; then
    baseline=new
    ref=97c333d
    seed=35000
    samples=256
  fi
  mark "$label"
  taskset -c "$cpu" python3 scripts/bench_value_pipelines.py \
    --baseline "$tmp/$baseline" --baseline-ref "$ref" --candidate "$tmp/new" \
    --direct-wait --order-seed "$((seed + batch))" \
    --rows 300000 --warmups 2 --samples "$samples" --case "$2" --case "$3" \
    --output "$out/$label-$batch.json"
}

a=mapfile_lines
v=mapfile_verbatim
batch=0
for cpu in "$3" "$4" "$5" "$6"; do
  batch=$((batch+1))
  if ((batch % 2)); then
    measure tmpfs "$a" "$v"
    measure control "$v" "$a"
  else
    measure control "$a" "$v"
    measure tmpfs "$v" "$a"
  fi
  mark finished
done
