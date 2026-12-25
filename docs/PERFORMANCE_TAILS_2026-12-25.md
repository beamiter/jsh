# Dynamic NDJSON and full mapfile output · 2026-12-25

We compared `6643df1` with `b45b218` on 300,000 rows. Each of the two
primary workloads has 4,096 pairs per timer. The **direct** method
launches Jsh itself. **GNU time** supplies a separate comparison with
memory data.

- **Full array output.** Median time fell 37.0% in direct launches and
  34.4% with GNU time. Direct runs over 100 ms fell from 49 to 24. P99
  fell 49.8% and 40.4% respectively. In both series the 95% intervals
  support a lower P99 and a narrower gap between P99 and P95, even
  though some individual batches were slower. An additional tmpfs
  comparison showed a 22.0% lower P99 with little change in the gap.
  Median peak resident memory increased by 412 KiB.
- **Dynamic NDJSON.** Median time fell 9.4% and 8.8% respectively.
  P95 fell 9.0% and 7.9%. Median peak memory dropped 460 KiB.
  P99 fell 4.8% and 22.1%, and 6.4% on tmpfs. All three comparisons
  support lower P95. All three intervals for P99 and for the gap
  include zero. The direct P99 change reversed sign when we considered
  only pairs that ran the new build first. The smaller control showed
  a 29.2% P99 increase with identical binaries. Direct runs over 30 ms
  went from 24 to 27.
- **Startup.** In 3,840 pairs, a single-command script with
  `-euo pipefail` took 11.5% less time at the median and 23.3% less at
  P99. Without these options the median fell 1.6% and P99 fell 7.9%.
  P99 increased 9.5% for a script with double quotes and positional
  parameters and 3.2% for a script with comments. Only the strict
  script's P99 interval excluded zero.
- **Other inputs.** Rotating the field order gave a 10.5% higher P99
  despite a 4.1% lower P95. P99 fell 14.3% for spaced NDJSON and 33.8%
  for loading the array with minimal output. All three P99 changes
  remain uncertain.

## Main workloads

The same-executable control uses 1,024 pairs per workload, with both
labels running the new build. It gives a sense of variation without a
code change. We did not subtract it from any estimate.

| Workload | Timer | Median ms | Δ | P95 ms | Δ | P99 ms | Δ | 95% interval for ΔP99 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `ndjson_dynamic_sum` | Direct | 9.46 → 8.57 | -9.4% | 13.67 → 12.44 | -9.0% | 21.06 → 20.06 | -4.8% | [-4.35, +5.68] |
| `ndjson_dynamic_sum` | GNU time | 10.61 → 9.67 | -8.8% | 16.35 → 15.05 | -7.9% | 33.52 → 26.11 | -22.1% | [-14.74, +3.38] |
| `ndjson_dynamic_sum` | Same executable | 8.62 → 8.59 | -0.4% | 13.86 → 13.73 | -0.9% | 24.84 → 32.09 | +29.2% | [-9.15, +21.86] |
| `mapfile_lines` | Direct | 16.80 → 10.59 | -37.0% | 27.38 → 20.26 | -26.0% | 124.47 → 62.55 | -49.8% | [-88.25, -23.76] |
| `mapfile_lines` | GNU time | 17.44 → 11.45 | -34.4% | 29.54 → 22.23 | -24.8% | 126.01 → 75.10 | -40.4% | [-79.18, -8.57] |
| `mapfile_lines` | Same executable | 10.40 → 10.38 | -0.2% | 15.59 → 15.22 | -2.3% | 34.77 → 32.10 | -7.7% | [-17.82, +46.23] |

### CPU cost and upper-tail spread

The spread is P99 minus P95 in elapsed milliseconds. This measures the distance between two points in the slow tail. A negative change means the two ranks moved closer together. Each bootstrap draw uses the same observations for both ranks. No timing interval is subtracted from another.

| Workload | Timer | CPU median ms | CPU P99 ms | 95% interval for CPU ΔP99 ms | 95% interval for elapsed ΔP95 ms | P99 − P95 ms | 95% interval for Δspread ms |
|---|---:|---:|---:|---:|---:|---:|---:|
| `ndjson_dynamic_sum` | Direct | 9.14 → 8.25 | 18.41 → 18.56 | [-2.14, +2.91] | [-1.56, -0.89] | 7.39 → 7.61 | [-3.04, +6.88] |
| `ndjson_dynamic_sum` | GNU time | 10.25 → 9.31 | 25.55 → 22.10 | [-9.17, -0.42] | [-1.87, -0.66] | 17.17 → 11.06 | [-13.32, +4.46] |
| `ndjson_dynamic_sum` | Same executable | 8.32 → 8.26 | 19.88 → 20.89 | [-4.47, +14.81] | [-1.61, +0.98] | 10.98 → 18.36 | [-8.69, +21.91] |
| `mapfile_lines` | Direct | 16.39 → 10.17 | 86.15 → 58.22 | [-54.34, -3.41] | [-8.54, -5.97] | 97.10 → 42.29 | [-81.16, -16.77] |
| `mapfile_lines` | GNU time | 17.03 → 11.04 | 97.92 → 68.51 | [-48.33, -7.04] | [-10.01, -5.51] | 96.47 → 52.87 | [-71.37, -1.41] |
| `mapfile_lines` | Same executable | 9.95 → 9.96 | 21.38 → 23.30 | [-17.05, +25.26] | [-1.35, +0.71] | 19.18 → 16.88 | [-17.07, +46.41] |

### Peak resident memory

Only the GNU time series records peak RSS. Values below are medians of per-process peaks. The complete array retains one separator byte per input line when trimming ASCII delimiters.

| Workload | Pairs | Peak KiB | Change KiB | Change |
|---|---:|---:|---:|---:|
| `ndjson_dynamic_sum` | 4096 | 6,360.0 → 5,900.0 | -460.0 | -7.2% |
| `mapfile_lines` | 4096 | 13,796.0 → 14,208.0 | +412.0 | +3.0% |
| `ndjson_changing_layout_sum` | 1024 | 6,364.0 → 5,884.0 | -480.0 | -7.5% |
| `ndjson_spaced_sum` | 1024 | 6,436.0 → 6,258.0 | -178.0 | -2.8% |
| `mapfile_load` | 1024 | 13,794.0 → 14,256.0 | +462.0 | +3.3% |

## Changes to execution

- Dynamic NDJSON reductions check the selected integer and the LF or
  CRLF terminator in the same bounded window. A second matching line
  is required before using a prediction. Each record is validated and
  every accepted row still checks for cancellation. At a mismatch, the
  existing scanner resumes on the first unconsumed byte. Changing
  types, duplicate keys and broken lines retain the original semantics.
- Dense `mapfile` loads copy contiguous validated bytes and store end
  offsets. A trimmed ASCII separator can stay in storage outside the
  logical value, costing at most one byte per record. With a matching
  `printf` suffix, the output path writes up to 64 KiB at a time and
  checks for cancellation between writes. It still handles short writes.
  The ordinary formatter handles other delimiters and edited arrays.
- Short programs can borrow the initial 512-byte read buffer. Jsh waits
  for EOF and validates the whole program before running it. An eligible
  single builtin or numeric pipeline can skip environment setup even under
  `-euo pipefail`. It checks signatures without building the full lookup
  table. Trace mode, missing parameters and commands that require state
  still use normal dispatch.
- The shell writes each `-x` trace as a line. Concurrent stages can still
  finish in either order. A trace write error no longer panics. Bash 5.2
  `printf` length modifiers work with widths, precision and `%n`.

## How to read these results

Arrows compare `6643df1` with `b45b218` except in the same-executable
control, where both labels refer to `b45b218`. Both are Linux x86-64
release builds with all features, locked dependencies and Rust 1.100.1.
The old executable is the exact file measured as `578501b` in the
[previous report](PERFORMANCE_STREAMING_2026-12-25.md). Between that
build and `6643df1` only test code changed under `src/`. A later test-only
change in this series also leaves the new executable unaffected.
The [archived observations](performance/tails_2026-12-25/) include
SHA-256 digests for the two files and the expected pipeline outputs.

The main comparison has **53,760 pairs** on an overlay filesystem.
A separate tmpfs follow-up adds **8,192 pairs**. Each pair runs one
process per label.
The main [run log](performance/tails_2026-12-25/timing.txt) records times,
CPU assignments and the CPU quota counters. These counters stayed constant
through the main comparison. Eight batches ran sequentially
on logical CPUs 3, 4, 0, 2, 0, 2, 3 and 4 of a shared AMD EPYC 9V74 VM.
Each batch ran the two measurement methods in a different time window.
In the second pass, we reversed the order of the methods and the two
main workloads on each CPU. Each group of four consecutive measured
pairs starts each build first twice in randomized order. No measured
launch was discarded. CPU and time effects cannot be separated here.

All pipeline processes read 300,000 rows after two warmups per build and
workload. Input generation is outside the timer. Each command writes to a
regular file and must exit successfully, produce no diagnostics and pass a
full output digest check after the timer stops. A faster writer can change
the time spent waiting for the filesystem. The results do not measure
durable storage or display to a terminal. The two primary workloads are

- `from-ndjson --strict | math sum ms` on compact records with changing
  service names, regions, statuses and durations.
- `mapfile -t rows || exit 1; printf '%s\n' "${rows[@]}"` on lines
  containing spaces, tabs and backslashes. Every byte of every line is
  part of the expected result.

Both pipeline timers use a blocking wait in a new session with a
120-second alarm. The direct method launches Jsh itself and records the
difference in cumulative child resource counters before and after the run.
The GNU time method includes the timer process and records peak resident
memory in KiB. The direct method omits peak memory because a cumulative
high-water mark cannot give a per-run peak by subtraction. Elapsed time
includes process launch and exit. CPU time sums user and system time.
The two methods are analyzed separately.

Medians pool individual samples. P95 and P99 use nearest ranks. The
intervals show the 2.5th and 97.5th percentiles of 2,000 paired block
bootstrap draws, seed 811934. Each draw resamples nonoverlapping blocks
of consecutive pairs within each file. Blocks contain four pairs for
pipelines and 40 for startup. The reported effect is new minus previous in
milliseconds. An interval including zero leaves the direction uncertain.
These are per-comparison intervals on this host with no multiple-testing
adjustment. In 4,096 observations P99 is the 41st slowest per build.

## Slow launches and context switches

All 4,096 pairs per workload and method contribute to the threshold counts. The last column counts pairs where **both** runs exceeded 30 ms. No fixed threshold is a success criterion.

| Workload | Timer | >20 ms | >30 ms | >50 ms | >100 ms | Maximum ms | Both >30 ms |
|---|---:|---:|---:|---:|---:|---:|---:|
| `ndjson_dynamic_sum` | Direct | 45 → 42 | 24 → 27 | 11 → 10 | 5 → 2 | 250.35 → 121.59 | 9 |
| `ndjson_dynamic_sum` | GNU time | 99 → 79 | 47 → 34 | 23 → 15 | 10 → 5 | 212.01 → 289.78 | 14 |
| `mapfile_lines` | Direct | 770 → 213 | 164 → 108 | 86 → 54 | 49 → 24 | 790.41 → 334.70 | 75 |
| `mapfile_lines` | GNU time | 888 → 249 | 200 → 141 | 98 → 80 | 52 → 31 | 435.00 → 310.88 | 98 |

The next table uses only direct launches. It selects the 41 slowest elapsed observations **separately for each executable** and looks up the CPU time and Linux counters of those same processes. Context switches and page faults can accompany delays. These observations do not establish their cause.

| Workload | Build | Tail median ms | Tail median CPU ms | Tail median involuntary switches | Overall median involuntary switches | Median minor faults, all | Major faults, total |
|---|---:|---:|---:|---:|---:|---:|---:|
| `ndjson_dynamic_sum` | baseline | 34.6 | 24.02 | 4 | 2.0 | 412.0 | 0 |
| `ndjson_dynamic_sum` | candidate | 36.28 | 27.29 | 10 | 2.0 | 402.0 | 0 |
| `mapfile_lines` | baseline | 188.44 | 137.84 | 51 | 2.0 | 2273.0 | 0 |
| `mapfile_lines` | candidate | 134.97 | 109.05 | 13 | 2.0 | 2352.0 | 0 |

## Sensitivity to batch and launch order

Elapsed P99 in each of the eight batches. Each cell represents 512 pairs. A single batch uses the sixth slowest observation per build.

| Batch | CPU | Dynamic direct ms | Dynamic GNU time ms | Full output direct ms | Full output GNU time ms |
|---|---:|---:|---:|---:|---:|
| 1 | 3 | 20.98 → 16.86 | 33.67 → 27.02 | 125.73 → 55.09 | 104.67 → 115.83 |
| 2 | 4 | 17.34 → 16.36 | 27.54 → 23.95 | 111.40 → 165.36 | 112.00 → 143.83 |
| 3 | 0 | 17.57 → 13.35 | 80.81 → 61.30 | 122.86 → 60.72 | 90.54 → 80.30 |
| 4 | 2 | 15.65 → 14.64 | 33.65 → 19.14 | 139.47 → 60.00 | 126.01 → 72.91 |
| 5 | 0 | 28.47 → 29.87 | 30.14 → 21.57 | 150.45 → 50.81 | 101.15 → 62.65 |
| 6 | 2 | 30.07 → 27.90 | 20.07 → 24.23 | 58.39 → 51.95 | 165.97 → 65.71 |
| 7 | 3 | 24.07 → 39.48 | 33.59 → 22.08 | 68.64 → 52.97 | 90.78 → 51.75 |
| 8 | 4 | 22.11 → 20.03 | 19.28 → 17.30 | 124.47 → 53.69 | 91.62 → 53.47 |

The omission range recomputes the pooled P99 change eight times, dropping one entire batch at a time. The launch-order columns use disjoint halves of the original series. The last two columns retain every pair and use wider 16-pair resampling blocks. These checks are descriptive.

| Workload | Timer | Omit one batch, range | Previous first ΔP99 | New first ΔP99 | ΔP95 interval ms, block 16 | ΔP99 interval ms, block 16 |
|---|---:|---:|---:|---:|---:|---:|
| `ndjson_dynamic_sum` | Direct | -7.8% to -4.0% | -9.5% | +4.5% | [-1.57, -0.90] | [-4.05, +5.39] |
| `ndjson_dynamic_sum` | GNU time | -23.8% to -10.4% | -11.3% | -26.8% | [-1.85, -0.68] | [-15.18, +2.84] |
| `mapfile_lines` | Direct | -51.8% to -48.1% | -56.2% | -44.0% | [-8.51, -5.99] | [-86.92, -25.30] |
| `mapfile_lines` | GNU time | -45.9% to -28.1% | -14.1% | -47.3% | [-9.68, -5.68] | [-79.43, -10.48] |

## Follow-up on memory-backed files

After observing long waits on the overlay filesystem, we ran a separate direct series with all benchmark inputs and outputs on `/dev/shm` (tmpfs). This [follow-up](performance/tails_2026-12-25/tmpfs.txt) uses another 4,096 pairs per workload. CPU assignments, workload order, input generation and full output checks match the direct series. The executable stayed on the original filesystem. Because the time window also changed, these data cannot identify the filesystem as the cause of a delay. We do not pool them with the primary measurements.

| Workload | Median ms | P95 ms | 95% interval for ΔP95 ms | P99 ms | ΔP99 | 95% interval for ΔP99 ms | CPU P99 ms | P99 − P95 ms | 95% interval for Δspread ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `ndjson_dynamic_sum` | 9.06 → 8.21 | 14.10 → 12.97 | [-1.64, -0.68] | 19.77 → 18.51 | -6.4% | [-3.26, +1.55] | 17.93 → 17.07 | 5.68 → 5.54 | [-2.00, +2.43] |
| `mapfile_lines` | 16.65 → 10.92 | 24.54 → 16.40 | [-8.79, -7.25] | 37.91 → 29.55 | -22.0% | [-18.92, -4.04] | 35.27 → 23.83 | 13.36 → 13.15 | [-10.74, +3.69] |

## Process startup

Each case has 3,840 pairs, six warmups per build per batch and a blocking wait with a batch deadline. Startup runs omit GNU time, use warm file caches and validate the output. The strict cases add `-euo pipefail` to the identical single-command script or three-row filtered query. The short script covers assignment, arithmetic and a condition. The simple command is `-c true`.

| Workload | Median ms | Δ | P95 ms | 95% interval for ΔP95 ms | P99 ms | Δ | 95% interval for ΔP99 ms | Median CPU ms | CPU P99 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `simple` | 1.233 → 1.210 | -1.9% | 2.527 → 2.596 | [-0.191, +0.210] | 4.981 → 4.487 | -9.9% | [-1.614, +0.188] | 1.051 → 1.027 | 3.798 → 3.407 |
| `literal_script` | 1.250 → 1.230 | -1.6% | 2.365 → 2.277 | [-0.269, +0.049] | 4.079 → 3.756 | -7.9% | [-0.980, +0.386] | 1.062 → 1.046 | 3.053 → 2.924 |
| `strict_script` | 1.389 → 1.229 | -11.5% | 2.641 → 2.290 | [-0.599, -0.172] | 5.738 → 4.398 | -23.3% | [-3.404, -0.394] | 1.198 → 1.046 | 3.999 → 3.315 |
| `quoted_script` | 1.235 → 1.217 | -1.5% | 2.427 → 2.485 | [-0.099, +0.233] | 4.289 → 4.697 | +9.5% | [-0.217, +1.153] | 1.050 → 1.033 | 3.419 → 3.500 |
| `short_script` | 1.360 → 1.361 | +0.1% | 2.786 → 2.689 | [-0.323, +0.167] | 5.005 → 4.704 | -6.0% | [-0.853, +0.532] | 1.178 → 1.180 | 3.659 → 3.862 |
| `commented_script` | 1.171 → 1.150 | -1.8% | 1.923 → 1.966 | [-0.067, +0.122] | 3.344 → 3.451 | +3.2% | [-0.429, +0.638] | 0.994 → 0.981 | 2.973 → 3.082 |
| `stream_query` | 1.330 → 1.315 | -1.1% | 2.253 → 2.176 | [-0.161, +0.029] | 3.650 → 3.642 | -0.2% | [-0.596, +0.293] | 1.152 → 1.134 | 3.039 → 3.024 |
| `strict_query` | 1.410 → 1.342 | -4.9% | 2.347 → 2.156 | [-0.307, -0.063] | 4.432 → 4.197 | -5.3% | [-0.856, +0.250] | 1.223 → 1.159 | 3.546 → 3.296 |

## Other inputs and controls

These cases use GNU time. Rotating layouts cycle through four field orders with duplicate keys. The irregular workload shuffles each group of four. The spaced records contain UTF-8 service names, a status filter and spaces after punctuation. The load control prints only the array count and the first and last values. The 256-pair controls have only three samples at or above P99 in the absence of ties.

| Workload | Pairs | Median ms | Δ | P95 ms | 95% interval for ΔP95 ms | P99 ms | 95% interval for ΔP99 ms | Median CPU ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `ndjson_changing_layout_sum` | 1024 | 10.99 → 10.95 | -0.4% | 16.73 → 16.04 | [-1.63, +0.53] | 23.45 → 25.91 | [-14.19, +11.96] | 10.65 → 10.60 |
| `ndjson_spaced_sum` | 1024 | 19.55 → 19.62 | +0.4% | 28.08 → 27.80 | [-2.53, +1.38] | 44.94 → 38.49 | [-44.76, +1.37] | 19.17 → 19.27 |
| `mapfile_load` | 1024 | 12.42 → 10.19 | -18.0% | 19.13 → 16.03 | [-5.13, -1.79] | 31.76 → 21.02 | [-20.56, +4.90] | 12.07 → 9.87 |
| `ndjson_irregular_layout_sum` | 256 | 15.64 → 15.68 | +0.2% | 25.74 → 22.09 | [-6.45, -1.33] | 30.62 → 27.54 | [-17.43, -0.55] | 15.30 → 15.27 |
| `json_changing_layout_sum` | 256 | 20.91 → 21.12 | +1.0% | 28.43 → 28.04 | [-2.31, +5.02] | 42.76 → 45.88 | [-17.36, +19.83] | 20.37 → 20.75 |
| `ndjson_dynamic_file_sum` | 256 | 10.36 → 9.59 | -7.4% | 15.55 → 13.47 | [-3.52, -0.33] | 20.61 → 16.79 | [-5.42, +29.50] | 10.01 → 9.26 |
| `ndjson_mixed_sum` | 256 | 12.18 → 12.00 | -1.4% | 17.52 → 15.78 | [-3.11, +0.44] | 30.52 → 28.86 | [-12.04, +16.74] | 11.86 → 11.72 |
| `ndjson_varying_tag_sum` | 256 | 7.87 → 6.96 | -11.6% | 11.92 → 10.33 | [-2.94, -0.74] | 15.45 → 11.18 | [-7.58, -2.55] | 7.61 → 6.72 |
| `json_spaced_sum` | 256 | 27.56 → 27.92 | +1.3% | 35.97 → 35.20 | [-3.00, +1.39] | 40.84 → 47.74 | [-17.93, +36.44] | 27.20 → 27.57 |

## What was checked

- Both locked Rust suites passed. With all features, 2,538 tests passed
  and 8 were ignored. Without default features, 2,426 passed and 4 were
  ignored. Both runs used a Linux child subreaper. Formatting, Clippy
  with warnings denied for both configurations, rustdoc with warnings
  denied, ShellCheck and all 21 Python timing tests passed.
  Installer and mock remote tests passed 132 and 97 assertions respectively.
- The [mapfile comparison](../scripts/check_mapfile.py) matched Bash
  5.2.37 on all 10,716 cases. Additional checks covered IFS, callbacks,
  sparse indices, NUL and non-ASCII delimiters, invalid UTF-8, empty
  arrays and unterminated input. Full-size checks accepted exactly
  256 MiB of string data and, separately, 8,388,608 empty records.
  Exceeding either limit failed and retained the accepted prefix.
  A slow pipe reader received all 455,005 bytes. Under a nonblocking full
  pipe, both builds returned 1 with the same diagnostic. The accepted
  prefix length differed by two bytes because the write boundaries
  changed. A failed write does not guarantee a particular prefix length.
- The [numeric row comparison](../scripts/check_numeric_rows.py)
  matched in 1,296 fixed-order and 1,296 shuffled cases.
  The [stream startup checks](../scripts/check_stream_startup.py) had
  identical results across the new CLI, full shell and previous binary
  for 524 data cases and 45 signal or output failure cases. Another
  894 checks covered changing field types, strict line numbers, malformed
  rows, 64 and 96 byte boundaries, buffer refills and pending signals.
  The [pipeline verifier](../scripts/check_value_pipelines.py) passed
  5,950 CLI checks, 16,500 group means, 350 mixed averages and medians
  and 2,048 exact grouped and adjacent sums and means. It also processed
  1.1 million rows per format under 96 MiB and a 1,048,577-row rank window
  under 64 MiB.
- The [startup comparison](../scripts/check_literal_startup.py)
  matched the previous executable in 3,330 cases. Separate comparisons
  covered 270 strict invocations and 40 delayed inputs including signal
  interruption. Six writers produced 1,980 intact trace lines to one
  pipe. A pipeline test added 96 intact lines. The atomicity guarantee
  applies up to `PIPE_BUF` including the newline. Write errors on
  `/dev/full` and an ignored broken pipe previously caused status 101 in
  all 11 cases per sink. The new binary matched Bash on all 11 for each
  of those sinks and for default SIGPIPE.
- The expanded [printf comparison](../scripts/check_printf.py) with
  `--byte-cases` improved from 475/500 to 500/500 against Bash 5.2.37.
  Bash 5.3.15 matched 484/500. The 16 remaining cases involve dynamic
  fields. The 5.2 byte semantics for `%lc` and `%ls` also differ from
  5.3's wide characters. For `exec` the default matched all 250 Bash 5.3
  cases and explicit `--exec-compat 5.2` matched all 250 older cases.
  Both versions matched all 59 background and inherited signal checks.
- All 47 Bash gate fixtures, 1,288 option comparisons, 34,752 list
  expansions and 52,200 `read` comparisons per input mode passed.
  The wider probe suite matched 1,266/1,269 with ordinary signals and
  1,267/1,269 with inherited ignores. The differing cases were the two
  intentional Jsh syntax extensions (typed `let` and object literals)
  and, in the first run, the timing-sensitive `SECONDS` probe.

## Reproduce the comparison

From the current repository root, use separate worktrees for `6643df1`
and `b45b218`. Build each with `cargo build --locked --release --all-features`.
Set `GNU_TIME` to an absolute path if GNU time is outside `/usr/bin/time`.
Use a fresh output directory, Python 3.12 and four permitted Linux CPU IDs.

```bash
d=docs/performance/tails_2026-12-25
bash "$d/run.sh" /path/to/previous/jsh /path/to/new/jsh 3 4 0 2 results
# Optional follow-up with a writable tmpfs at /dev/shm
bash "$d/run-tmpfs.sh" /path/to/previous/jsh /path/to/new/jsh 3 4 0 2 results
```

To recalculate the tables from the archived observations, run these
commands. For your own run change `d` to `results`. Keep the two executables
under the labels `previous` and `new` in the startup reports. Omit `tmpfs`
from the loop if you skipped the follow-up.

```bash
d=docs/performance/tails_2026-12-25
for name in direct wrapped same additional controls tmpfs; do
  python3 scripts/summarize_pipelines.py "$d/$name"-*.json
done
for name in direct wrapped; do
  python3 scripts/summarize_pipelines.py --block-size 16 "$d/$name"-*.json
done
for name in simple literal_script strict_script quoted_script short_script commented_script stream_query strict_query; do
  python3 scripts/summarize_startup.py --case "$name" "$d"/startup-*.json
done
```
