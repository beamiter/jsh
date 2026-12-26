#!/usr/bin/env bash
set -euo pipefail
if (( $# < 2 || $# > 5 )); then
  echo "Usage: bash $0 BASE CANDIDATE [output-name] [cpu] [rows]" >&2
  exit 1
fi
script=$(realpath "$0")
dir=$(dirname "$script")
out=${3:-smaps-results}
cpu=${4:-1}
rows=${5:-7000}
[[ $out =~ ^[A-Za-z0-9_-][A-Za-z0-9_.-]*$ ]]
mkdir "$dir/$out"
cp --reflink=never -- "$1" "$dir/$out/old"
cp --reflink=never -- "$2" "$dir/$out/new"
cp --reflink=never -- "$2" "$dir/$out/twin"
cp -- "$script" "$dir/smaps.py" "$dir/$out/"
cd "$dir/$out"
for f in old new twin; do [[ -x $f ]]; done
[[ $(stat -c %d old new twin | sort -u | wc -l) == 1 ]]
[[ $(stat -c %i old new twin | sort -u | wc -l) == 3 ]]
cmp new twin
if cmp --silent old new; then echo 'identical baseline and candidate' >&2; exit 1; fi
{
  stat -c '%n dev=%d inode=%i bytes=%s' old new twin
  sha256sum old new twin smaps.py run-smaps.sh
  taskset -c "$cpu" python3 -B smaps.py old new twin --rows "$rows" --rounds 30 --json raw.json
} | tee summary.txt
