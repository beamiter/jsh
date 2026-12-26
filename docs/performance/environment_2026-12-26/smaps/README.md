# NDJSON resident memory before and after input

`raw.json` contains 180 pairs of Linux `smaps` snapshots from the
[large environment and output study](../../../PERFORMANCE_ENVIRONMENT_2026-12-26.md).
The host name is omitted and the working directory is abbreviated.
Recompute the breakdown from this directory with Python 3.12.

```sh
python3 explain-smaps.py raw.json | diff - report.txt
python3 smaps.py --summarize raw.json
```

To collect a new sample, pass two different release executables, a new
directory name, a permitted CPU number and a row count. Use Bash on Linux
with GNU coreutils, `taskset`, readable `/proc/PID/smaps` and `wchan`
for child processes, and at least 64 KiB capacity for a new pipe.

```sh
bash run-smaps.sh /path/to/base /path/to/candidate replay 1 7000
python3 explain-smaps.py replay/raw.json
```

The launcher copies the baseline once and the candidate twice, checks the
inodes and verifies the two copies. The harness cycles through all six
launch orders and alternates the fixture order. It takes the first snapshot
when the child blocks on empty stdin. It then writes one block at a time,
waiting for the pipe to drain and the child to block again. It takes the
second snapshot before closing stdin, then verifies the final sum, stderr
and exit status. Each figure in `report.txt` is a column median in KiB.
Deltas use paired measurements within the same process.

- `ELF` includes all mappings of the tested executable. `non-ELF` covers
  all other mappings, including shared libraries.
- `text` covers executable mappings of the tested program.
- `heap` and `stack` use the named Linux mappings.
- `allAnon` sums the `Anonymous` fields across all mappings. It overlaps
  other columns.

These are warm-cache readings before EOF, final output and teardown.
Use the separate GNU time runs for peaks on regular files.
