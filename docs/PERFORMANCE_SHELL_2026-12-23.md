# Startup, compact JSON and mapfile follow-up

## Results and remaining regression

Across 2,400 launches per build with blocking waits, simple startup fell
from 2.75 to 2.58 ms at the median and from 8.08 to 7.50 ms at P95 versus
the previous build. P99 still exceeded the original master by 1.00 ms.
The short script that initializes the full shell showed little change.

The two CPU runs agreed on the direction of the filtered JSON and array
results. Loading and printing the array took 65% less time at the pooled
median. Its median peak RSS fell from 112 to 42 MiB. Loading alone took
36% less time and used similar memory. Tail estimates are sensitive to
scheduling on this host.

The unfiltered NDJSON numeric sum regressed. It took 27% more time in
the 80-sample repeat versus the previous build, and 10% more time in the
smaller comparison against master. The separate scalar path did not
resolve this. The two read controls varied between runs.

## What was compared

All times are in milliseconds. The [raw samples](performance/shell_2026-12-23/)
include SHA-256 digests for three Linux x86-64 binaries built with the locked
release profile, Rust 1.100.1 and all features.

| Label | Revision | Changes |
|---|---|---|
| Master | [380fcc7](https://github.com/beamiter/jsh/commit/380fcc77def5c6908d0b9012a8c508e3cb8ca839) | Remote branch before this work |
| Previous | `343816c` | First round of [query and terminal changes](PERFORMANCE_2026-12-23.md) |
| New | `1c8d511` | Standalone builtins, startup options, JSON, arrays and editor updates |

The benchmark scripts come from `ce604c0`. They ran on a shared AMD EPYC
9V74 host using one logical CPU at a time. Each round rotates process order.
All invocations have their output and exit status checked. File generation
and output hashing occur outside the timers. CPU time is the difference in
child user plus system time before and after a command. Wall time also
includes waiting for CPU and I/O. Each process is fresh, with warm file caches.

## Launches

The [CPU 3](performance/shell_2026-12-23/launch-3.json) and
[CPU 4](performance/shell_2026-12-23/launch-4.json) runs each used six
warmups and 400 measured launches per binary, workload and wait mode.
The normal timer uses a blocking wait with a batch deadline. The timed
control uses a ten-second per-child timeout, which can introduce polling
delays. Each table row pools the individual samples from both CPUs.
P95 and P99 use nearest rank.

| Workload | Wait | Master P50 | Previous P50 | New P50 | vs previous | Previous → new P95 | Previous → new P99 | Previous → new CPU median |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| `simple` | blocking | 2.626 | 2.574 | 2.452 | -4.7% | 10.13 → 9.53 | 26.03 → 33.63 | 2.10 → 1.89 |
| `simple` | timed | 3.493 | 3.512 | 3.315 | -5.6% | 12.74 → 12.06 | 33.21 → 29.97 | 2.46 → 2.27 |
| `literal_printf` | blocking | 2.877 | 2.861 | 2.738 | -4.3% | 6.72 → 6.63 | 11.58 → 10.61 | 2.26 → 2.16 |
| `literal_printf` | timed | 4.382 | 4.350 | 4.099 | -5.8% | 8.80 → 8.67 | 14.88 → 13.40 | 2.70 → 2.62 |
| `short_script` | blocking | 2.697 | 2.699 | 2.718 | +0.7% | 6.41 → 6.50 | 14.69 → 9.48 | 2.19 → 2.23 |
| `short_script` | timed | 3.365 | 3.436 | 3.389 | -1.4% | 8.26 → 8.85 | 21.21 → 14.93 | 2.41 → 2.47 |

### Simple launch repeat

A second run in reverse CPU order added 800 launches per build, method
and CPU ([CPU 4](performance/shell_2026-12-23/launch-extra-4.json),
[CPU 3](performance/shell_2026-12-23/launch-extra-3.json)). The combined
rows include all 2,400 observations per build and method. This follow-up
checks how sensitive tail estimates are to the specific run and CPU.

| Wait | Samples per build | Build | P50 | P95 | P99 | CPU median |
|---|---:|---|---:|---:|---:|---:|
| blocking | 1,600 | master | 2.786 | 7.141 | 12.293 | 2.231 |
| blocking | 1,600 | previous | 2.828 | 7.273 | 15.171 | 2.263 |
| blocking | 1,600 | new | 2.659 | 6.678 | 11.071 | 2.105 |
| blocking | 2,400 | master | 2.729 | 7.771 | 17.810 | 2.196 |
| blocking | 2,400 | previous | 2.748 | 8.077 | 19.695 | 2.200 |
| blocking | 2,400 | new | 2.580 | 7.498 | 18.808 | 2.053 |
| timed | 1,600 | master | 3.491 | 9.516 | 19.258 | 2.433 |
| timed | 1,600 | previous | 3.501 | 9.635 | 23.458 | 2.366 |
| timed | 1,600 | new | 3.435 | 9.300 | 17.493 | 2.260 |
| timed | 2,400 | master | 3.491 | 9.852 | 19.980 | 2.431 |
| timed | 2,400 | previous | 3.504 | 10.653 | 28.671 | 2.401 |
| timed | 2,400 | new | 3.393 | 9.963 | 23.881 | 2.263 |

The simple case launches `--norc -c true`. The literal printf case checks
two output lines with quoted fields and zero-padded numbers. Both use the
normal parser, then skip state construction when the entire command is
constant. The short script assigns a variable, doubles it and tests it.
This control takes the full initialization and expansion path.

## Queries and input

[CPU 3 samples](performance/shell_2026-12-23/queries-3.json) and
[CPU 4 samples](performance/shell_2026-12-23/queries-4.json) each have two
warmups and 16 alternating measurements per build. The table compares the
previous build with the new build. Percentages in the two CPU columns use
the wall-time medians on that CPU. The remaining columns pool 32 samples
per build. GNU time measures peak RSS and its cost is included in the
wall and CPU times.

| Workload | Previous → new P50 | CPU 3 | CPU 4 | Previous → new P95 | Previous → new CPU median | Peak RSS MiB, median |
|---|---:|---:|---:|---:|---:|---:|
| `json_cross_sum` | 54.63 → 52.83 | -8.7% | -3.8% | 80.63 → 72.82 | 53.71 → 50.92 | 22.91 → 22.62 |
| `ndjson_cross_sum` | 65.74 → 53.66 | -16.5% | -15.7% | 127.04 → 97.47 | 62.73 → 51.28 | 7.20 → 7.11 |
| `ndjson_stream_sum` | 29.21 → 35.15 | +13.2% | +37.3% | 50.72 → 83.04 | 27.12 → 33.69 | 7.32 → 7.04 |
| `ndjson_filtered_groups` | 66.32 → 53.47 | -20.4% | -25.6% | 105.31 → 87.77 | 64.76 → 52.27 | 7.37 → 7.20 |
| `json_spaced_sum` | 83.41 → 73.58 | -8.7% | -17.1% | 168.19 → 157.37 | 79.58 → 70.02 | 26.67 → 26.33 |
| `ndjson_spaced_sum` | 81.80 → 72.82 | -13.9% | -5.0% | 156.91 → 221.02 | 79.57 → 70.16 | 7.17 → 7.11 |
| `mapfile_lines` | 313.75 → 109.67 | -64.5% | -64.8% | 1163.62 → 205.53 | 298.23 → 107.55 | 112.05 → 42.15 |
| `mapfile_load` | 101.95 → 64.88 | -41.1% | -36.9% | 690.12 → 108.84 | 99.86 → 63.11 | 34.52 → 34.75 |
| `prefix_read` | 85.93 → 89.41 | -1.7% | +3.6% | 241.06 → 310.10 | 82.95 → 87.54 | 6.40 → 6.89 |
| `read_wide` | 14.29 → 14.30 | -6.1% | -1.4% | 33.55 → 31.74 | 12.68 → 12.85 | 6.35 → 6.95 |

The compact cross-column query reads 300,000 records and adds latency for
the fifth of records with status at least 500. The spaced fixtures use
Chinese service names. For mapfile, both workloads load 300,000 lines with
spaces, tabs and backslashes. The load case prints the length, first and
last records. The lines case expands the entire quoted array and prints all
records for byte-level verification. The `read` controls exercise a long
line loop and temporary IFS assignments.

### Unfiltered sum and read controls

To check the unfiltered sum and shell reads again after the initial two
rounds, we repeated each workload 40 times per binary with two warmups on
[CPU 4](performance/shell_2026-12-23/repeat-4.json) and
[CPU 3](performance/shell_2026-12-23/repeat-3.json). These rows use only
the repeat measurements. Each median pools 80 samples per build.

| Workload | Previous → new P50 | CPU 4 | CPU 3 | Previous → new P95 | Previous → new CPU median |
|---|---:|---:|---:|---:|---:|
| `ndjson_stream_sum` | 30.14 → 38.21 | +22.1% | +30.7% | 57.19 → 64.09 | 28.42 → 36.33 |
| `prefix_read` | 77.75 → 75.82 | -4.7% | +1.6% | 155.78 → 120.06 | 76.62 → 73.90 |
| `read_wide` | 14.26 → 14.56 | -4.8% | +7.1% | 23.97 → 22.54 | 12.68 → 13.00 |

### Intermediate build and regression check

Before the final change we compared the previous build with `8aa8758`.
The unfiltered `from-ndjson --strict | math sum n` median rose from 38.56
to 47.59 ms over 32 launches ([CPU 3](performance/shell_2026-12-23/intermediate-queries-3.json),
[CPU 4](performance/shell_2026-12-23/intermediate-queries-4.json)). It rose
from 36.04 to 41.01 ms in the repeat ([CPU 4](performance/shell_2026-12-23/intermediate-repeat-4.json),
[CPU 3](performance/shell_2026-12-23/intermediate-repeat-3.json)).
The unfiltered reducer now returns its numeric cell directly. The filtered
path can still consume a rejected row without emitting a cell. A
[direct diagnostic](performance/shell_2026-12-23/direct-fix.json) against
`8aa8758` used 40 trials on CPU 4 during validation. Its median went from
49.72 to 48.81 ms, while the median paired ratio was 1.001. This small
difference does not establish a speedup from separating the two paths.

Two additional CPU 4 runs on the intermediate build overlapped integration
suites and pipeline validation. In the [six-sample run](performance/shell_2026-12-23/intermediate-smokebench.json),
the compact array sum went from 148.81 to 192.29 ms. Its slowest baseline
CPU observation exceeded 650 ms. In the [40-sample repeat](performance/shell_2026-12-23/intermediate-compact-early.json),
the median fell from 84.09 to 64.82 ms. The intermediate build consumed less CPU in
28 of the 40 paired array sums and 32 of the 40 NDJSON sums. Both runs
show why a small batch on this host can give an unstable estimate.

## End-to-end change from master

The [master comparison](performance/shell_2026-12-23/master.json) used
CPU 4, one warmup and eight measurements per build on the same fixtures.

| Workload | Master P50 | New P50 | Change | Master → new peak RSS MiB, median |
|---|---:|---:|---:|---:|
| `json_histogram` | 837.24 | 68.43 | -91.8% | 335.96 → 22.48 |
| `ndjson_stream_sum` | 23.82 | 26.20 | +10.0% | 7.25 → 7.04 |
| `json_cross_sum` | 50.91 | 41.21 | -19.1% | 22.42 → 22.51 |
| `ndjson_cross_sum` | 51.04 | 47.47 | -7.0% | 7.18 → 7.09 |
| `mapfile_load` | 225.97 | 68.19 | -69.8% | 34.97 → 34.73 |
| `mapfile_lines` | 428.38 | 103.58 | -75.8% | 112.20 → 42.18 |
| `json_spaced_sum` | 133.25 | 77.62 | -41.7% | 26.58 → 26.26 |

The [PTY comparison](performance/shell_2026-12-23/editor.json) starts at
an interactive prompt and checks both the command executed and the next
prompt. It used an 80×32 PTY, one warmup and 24 trials per build. History
search uses 10,000 entries. Mixed editing uses pasted ASCII and Chinese text.

| Workload | Master → new submit P50 | Master → new next prompt P50 |
|---|---:|---:|
| `history` | 10.86 → 4.56 | 20.98 → 12.84 |
| `mixed` | 7.90 → 11.16 | 18.17 → 23.59 |

The first mixed result prompted a repeat on [CPU 3](performance/shell_2026-12-23/editor-3.json)
and [CPU 4](performance/shell_2026-12-23/editor-4.json). These medians pool
64 trials on each CPU per build. History search was faster in both repeats.

| Workload | Master → new submit P50 | Master → new next prompt P50 |
|---|---:|---:|
| `history` | 9.87 → 4.77 | 18.84 → 13.27 |
| `mixed` | 7.66 → 7.33 | 16.74 → 16.99 |

## Reproduce

Build each revision with `cargo build --release --locked --all-features`
and place the binaries as shown below. The diagnostic runs also use
`8aa8758` as `./builds/intermediate`. Run the benchmark scripts
from the new tree with GNU time installed. Select available CPU numbers.

```sh
base=./builds/base
prev=./builds/prev
new=./builds/new
dir=./builds/results
mkdir -p "$dir"
for cpu in 3 4; do
  taskset -c "$cpu" python3 scripts/bench_startup.py --binary master "$base" --binary previous "$prev" --binary new "$new" --case simple --case literal_printf --case short_script --samples 400 --output "$dir/launch-$cpu.json"
  taskset -c "$cpu" python3 scripts/bench_value_pipelines.py --baseline "$prev" --baseline-ref 343816c --candidate "$new" --rows 300000 --samples 16 --warmups 2 --case json_cross_sum --case ndjson_cross_sum --case ndjson_stream_sum --case ndjson_filtered_groups --case json_spaced_sum --case ndjson_spaced_sum --case mapfile_lines --case mapfile_load --case prefix_read --case read_wide --output "$dir/queries-$cpu.json"
done
taskset -c 4 python3 scripts/bench_value_pipelines.py --baseline "$base" --baseline-ref 380fcc7 --candidate "$new" --rows 300000 --samples 8 --warmups 1 --case json_histogram --case ndjson_stream_sum --case json_cross_sum --case ndjson_cross_sum --case mapfile_load --case mapfile_lines --case json_spaced_sum --output "$dir/master.json"
taskset -c 4 python3 scripts/bench_editor.py --baseline "$base" --candidate "$new" --case history --case mixed --enter cr --samples 24 --output "$dir/editor.json"
for cpu in 4 3; do
  taskset -c "$cpu" python3 scripts/bench_value_pipelines.py --baseline "$prev" --baseline-ref 343816c --candidate "$new" --rows 300000 --samples 40 --warmups 2 --case ndjson_stream_sum --case prefix_read --case read_wide --output "$dir/repeat-$cpu.json"
done
for cpu in 4 3; do
  taskset -c "$cpu" python3 scripts/bench_startup.py --binary master "$base" --binary previous "$prev" --binary new "$new" --case simple --samples 800 --output "$dir/launch-extra-$cpu.json"
done
for cpu in 3 4; do
  taskset -c "$cpu" python3 scripts/bench_editor.py --baseline "$base" --candidate "$new" --case mixed --case history --enter cr --samples 64 --output "$dir/editor-$cpu.json"
done
# For the diagnostic comparisons use the intermediate binary.
taskset -c 4 python3 scripts/bench_value_pipelines.py --baseline ./builds/intermediate --baseline-ref 8aa8758 --candidate "$new" --rows 300000 --samples 40 --warmups 2 --case ndjson_stream_sum --output "$dir/direct-fix.json"
new=./builds/intermediate
taskset -c 4 python3 scripts/bench_value_pipelines.py --baseline "$prev" --baseline-ref 343816c --candidate "$new" --rows 300000 --samples 6 --warmups 1 --case json_cross_sum --case ndjson_cross_sum --case mapfile_load --case mapfile_lines --output "$dir/smokebench.json"
taskset -c 4 python3 scripts/bench_value_pipelines.py --baseline "$prev" --baseline-ref 343816c --candidate "$new" --rows 300000 --samples 40 --warmups 2 --case json_cross_sum --case ndjson_cross_sum --output "$dir/compact-early.json"
```
