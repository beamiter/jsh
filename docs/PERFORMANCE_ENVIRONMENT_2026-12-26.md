# Startup with large environments, NDJSON memory and full array output

26 December 2026 · `9e3139e` → `97c333d` · x86-64 Linux

This run compares two release binaries under the same drivers. Values
are baseline → candidate unless a row is marked as a control.
Negative differences are reductions. See the
[raw samples and reproduction scripts](performance/environment_2026-12-26/)
and the [previous comparison](PERFORMANCE_FORMATS_2026-12-26.md).

## Findings

- **Large environments.** With an inherited environment, P99 fell
  18.7% for the command and 21.0% for the script file. Both 95%
  intervals exclude zero. With the previous Python launcher, P99 fell
  3.6% and 10.7% respectively, with both intervals crossing zero.
  P95 wall time and P99 child CPU time improved in all four comparisons
  with intervals below zero. The separate repeat of the previous two
  builds did not reproduce the earlier 7.2% P99 increase.
- **Other launches.** The literal script and the parameterized query
  posted P99 increases of 11.0% and 13.1%. The P99 intervals for all
  seven secondary startup cases include zero. Even the same-executable
  blocking control differed by 31.8% at P99.
- **NDJSON.** The main comparison showed 104 KiB lower median peak RSS
  for dynamic input, 144 KiB lower for rotating fields and 154 KiB higher
  for the spaced filter. Two copies of the same build differed by
  236 and 220 KiB on the first two inputs. In 48 fresh sets of files,
  both candidate copies reproduced all three directions. The spaced
  filter remains a regression.
  Direct P99 moved by −2.1% and +3.2% for dynamic and rotating input,
  with both intervals crossing zero.
- **Full array output.** Removing and restoring LF and keeping LF each
  improved the median by 3.1%. Their P99 values rose by 14.3% and
  1.7%, and their median peaks increased by 72 and 80 KiB. Same-program
  controls varied by −32.9% and +40.4% at P99. All five primary
  pipeline P99 intervals and all five intervals for the change in the
  P99 minus P95 gap include zero. On tmpfs, P99 rose 7.7% for
  restored LF and moved by 0.02 ms for retained LF. Both intervals
  include zero. Tail stability remains an open issue.
- **Missing last LF.** Keeping an unterminated final line reduced
  median wall time by 26.1%, P95 by 19.5% and median peak RSS by
  1,132 KiB. The 8.5% P99 reduction is inconclusive.

## What changed

- During single-threaded CLI startup, eligible double-quoted expansions
  inspect up to eight names in the inherited environment and copy only
  selected values. This includes `"${HOST}:${PORT}"`. For duplicate names
  the last valid UTF-8 value wins. Ambiguous shell and locale settings,
  unsupported expansions and unset names can use the full shell. Library
  calls retain the snapshot approach.
- A numeric NDJSON scan can relearn integer layouts across digit-width
  changes. Only one retry may follow a short run. Further retries need
  at least 4 KiB of progress. Remaining fragments below 192 bytes go to
  the plain scanner. Other mismatches can activate the separate layout
  cache. The read window stays at 64 KiB.
- On complete ASCII blocks, `mapfile` counts delimiters while checking
  for high bits and unexpected NULs. The general reader still handles
  invalid UTF-8, NUL truncation and blocks that cross a limit. A retained
  final line without a delimiter can now keep the sparse index.
- By default, a background `exec` and nested commands in an asynchronous
  list retain temporary INT and QUIT ignores as in Bash 5.3. Starting
  Jsh with `JSH_EXEC_COMPAT=5.2` selects the older behavior. Ignores
  inherited at entry and explicit `trap ''` settings still take priority.

## Large environments

In both large environment cases Jsh expands two quoted values from 2,048
additional variables. `env_script` is the historical `-c` command
`echo "$ITEM_0:$ITEM_2047"`. `env_file` runs a shebang script through Jsh,
using `echo "${ITEM_0}:${ITEM_2047}"`. It exercises a real file and
braced names together. Both must print `value-0:value-2047` and one LF.

- **Blocking** passes an explicit environment to Python's subprocess API
  on each launch, as in the previous report.
- **Inherited** prepares the same environment once per case outside the
  clock. Both series include launching the process, running the command,
  collecting its output and waiting for it to exit. Compare versions
  within each series.
- **New vs new** uses one executable under both labels in blocking mode.
  The last row is a separate repeat of the previous comparison. It used
  the two earlier releases while development checks were in progress.
- `env_state` performs an assignment before printing the two values.
  `env_predicate` tests one positional parameter under the same large
  environment. Neither relies on the new scalar lookup shortcut.

| Case | Series | Pairs | Median ms | Δ | P95 ms | 95% interval for ΔP95 | P99 ms | Δ | 95% interval for ΔP99 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `env_script` | Blocking | 4,000 | 4.418 → 4.059 | -8.1% | 10.271 → 9.527 | [-1.354, -0.185] | 19.730 → 19.010 | -3.6% | [-4.944, +1.859] |
| `env_file` | Blocking | 4,000 | 5.054 → 4.489 | -11.2% | 11.567 → 10.021 | [-2.219, -0.890] | 22.741 → 20.309 | -10.7% | [-5.493, +0.583] |
| `env_script` | Inherited | 4,000 | 2.622 → 2.258 | -13.9% | 6.222 → 5.544 | [-0.939, -0.407] | 11.529 → 9.376 | -18.7% | [-9.206, -0.320] |
| `env_file` | Inherited | 4,000 | 2.685 → 2.200 | -18.1% | 6.116 → 5.270 | [-1.097, -0.608] | 10.168 → 8.031 | -21.0% | [-3.830, -1.119] |
| `env_script` | New vs new | 1,600 | 4.137 → 4.190 | +1.3% | 8.704 → 9.142 | [-0.368, +0.935] | 18.729 → 24.682 | +31.8% | [-2.090, +16.385] |
| `env_script` | 7918156 → 9e3139e | 2,080 | 4.767 → 4.738 | -0.6% | 14.284 → 13.973 | [-1.275, +0.798] | 20.944 → 20.468 | -2.3% | [-2.979, +2.300] |

### Other startup cases

| Case | Series | Pairs | Median ms | Δ | P95 ms | 95% interval for ΔP95 | P99 ms | Δ | 95% interval for ΔP99 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `simple` | Blocking | 1,600 | 1.540 → 1.526 | -1.0% | 3.482 → 3.547 | [-0.317, +0.295] | 7.325 → 6.050 | -17.4% | [-4.478, +0.439] |
| `literal_script` | Blocking | 1,600 | 1.769 → 1.790 | +1.2% | 3.819 → 3.910 | [-0.196, +0.694] | 7.850 → 8.710 | +11.0% | [-1.168, +2.446] |
| `strict_header` | Blocking | 1,600 | 1.846 → 1.836 | -0.5% | 4.685 → 4.446 | [-0.602, +0.180] | 7.675 → 6.919 | -9.8% | [-1.816, +2.262] |
| `parameter_query` | Blocking | 1,600 | 1.921 → 1.954 | +1.7% | 4.287 → 4.392 | [-0.119, +0.322] | 7.289 → 8.245 | +13.1% | [-0.997, +2.642] |
| `stream_query` | Blocking | 1,600 | 1.810 → 1.816 | +0.3% | 4.396 → 4.417 | [-0.411, +0.328] | 11.139 → 9.306 | -16.5% | [-12.316, +1.556] |
| `env_state` | Blocking | 1,600 | 4.880 → 4.937 | +1.2% | 9.840 → 9.078 | [-1.294, +0.100] | 17.538 → 15.422 | -12.1% | [-5.495, +0.982] |
| `env_predicate` | Blocking | 1,600 | 3.472 → 3.472 | +0.0% | 6.936 → 7.343 | [-0.150, +1.083] | 13.540 → 13.039 | -3.7% | [-6.824, +4.957] |

### Child CPU time at startup

| Case | Series | Median CPU ms | Δ | P95 CPU ms | P99 CPU ms | Δ | 95% interval for CPU ΔP99 |
|---|---:|---:|---:|---:|---:|---:|---:|
| `env_script` | Blocking | 2.512 → 2.134 | -15.0% | 6.245 → 5.453 | 10.866 → 9.244 | -14.9% | [-2.586, -0.658] |
| `env_file` | Blocking | 2.924 → 2.386 | -18.4% | 6.925 → 5.899 | 11.504 → 9.332 | -18.9% | [-3.624, -0.903] |
| `env_script` | Inherited | 2.328 → 1.959 | -15.8% | 5.365 → 4.761 | 8.450 → 7.305 | -13.6% | [-2.801, -0.489] |
| `env_file` | Inherited | 2.396 → 1.920 | -19.8% | 5.258 → 4.480 | 8.653 → 6.904 | -20.2% | [-2.483, -1.024] |
| `simple` | Blocking | 1.292 → 1.282 | -0.8% | 3.022 → 2.946 | 5.028 → 4.880 | -2.9% | [-0.974, +0.258] |
| `literal_script` | Blocking | 1.488 → 1.505 | +1.2% | 3.127 → 3.227 | 5.432 → 5.355 | -1.4% | [-1.254, +1.479] |
| `strict_header` | Blocking | 1.532 → 1.529 | -0.2% | 3.658 → 3.663 | 5.976 → 4.951 | -17.2% | [-1.868, +0.140] |
| `parameter_query` | Blocking | 1.633 → 1.631 | -0.1% | 3.561 → 3.728 | 6.189 → 6.085 | -1.7% | [-1.138, +1.427] |
| `stream_query` | Blocking | 1.536 → 1.514 | -1.4% | 3.655 → 3.593 | 7.147 → 7.143 | -0.1% | [-5.136, +1.994] |
| `env_state` | Blocking | 3.064 → 3.064 | +0.0% | 6.109 → 5.937 | 10.278 → 8.620 | -16.1% | [-4.226, -0.454] |
| `env_predicate` | Blocking | 1.804 → 1.823 | +1.1% | 4.037 → 4.136 | 6.414 → 6.522 | +1.7% | [-1.070, +1.445] |

## Peak resident memory

Each row has 512 GNU time pairs. The interval estimates the difference between the medians of the two sets of per-process peaks. The last column counts batches with a lower median for the candidate. The two copy controls compare a second copy of the candidate with the candidate. Both copies have the same bytes but different inodes.

| Case | Harness | Median KiB | Δ KiB | 95% interval for Δ | P99 KiB | Lower median |
|---|---:|---:|---:|---:|---:|---:|
| Dynamic | `ndjson_dynamic_sum` | 5,564 → 5,460 | -104 | [-160, -82] | 5,776 → 5,812 | 4/4 |
| Rotating | `ndjson_changing_layout_sum` | 5,576 → 5,432 | -144 | [-176, -112] | 5,828 → 5,852 | 4/4 |
| Restore LF | `mapfile_lines` | 12,906 → 12,978 | +72 | [+48, +76] | 13,120 → 13,204 | 0/4 |
| Keep LF | `mapfile_verbatim` | 12,904 → 12,984 | +80 | [+74, +80] | 13,148 → 13,216 | 0/4 |
| No final LF | `mapfile_verbatim_unterminated` | 14,112 → 12,980 | -1,132 | [-1,148, -1,106] | 14,372 → 13,216 | 4/4 |
| Spaced | `ndjson_spaced_sum` | 6,016 → 6,170 | +154 | [+128, +196] | 6,284 → 6,564 | 0/4 |
| Irregular | `ndjson_irregular_layout_sum` | 5,560 → 5,512 | -48 | [-64, -28] | 5,772 → 5,916 | 4/4 |
| Four lookups | `mapfile_index` | 13,000 → 13,048 | +48 | [+36, +56] | 13,220 → 13,332 | 0/4 |
| Distributed | `mapfile_distributed` | 14,916 → 14,968 | +52 | [+44, +76] | 15,144 → 15,228 | 0/4 |
| Replace LF with NUL | `mapfile_nul_output` | 12,904 → 12,980 | +76 | [+64, +80] | 13,096 → 13,232 | 0/4 |
| Dynamic · copy control | `ndjson_dynamic_sum` | 5,180 → 5,416 | +236 | [+206, +288] | 5,552 → 5,812 | 0/4 |
| Rotating · copy control | `ndjson_changing_layout_sum` | 5,180 → 5,400 | +220 | [+192, +256] | 5,592 → 5,788 | 0/4 |

### Repeating peak measurements across executable copies

The first same-version control moved by more than the main comparison.
To check whether the sign depends on which files were used, a separate
experiment made 12 fresh sets of executables on each of four CPUs.
Each set contained one copy of the baseline and two of the candidate,
with equal-length paths. The test held the 36 files on each CPU until
all its launches finished. Each case had one warmup per executable,
then six rounds covering every launch order. Each invocation repeated
the same 300,000-row workload with GNU time.

Pooled medians use 288 runs per label. For each of the 48 sets we also
subtracted the two six-run medians. Each of the last three columns
shows the median of these 48 differences and a 95% interval in KiB.
These estimates use 2,000 paired resamples of whole sets within CPU
with seed 811934. The difference of pooled medians can differ from
the median of differences across sets.

| Workload | Old / New / Copy, KiB | New − old | Copy − old | New − copy |
|---|---:|---:|---:|---:|
| Dynamic | 5,576 / 5,448 / 5,400 | -136 [-160, -102] | -163 [-206, -124] | +39 [-52, +84] |
| Rotating | 5,572 / 5,396 / 5,404 | -158 [-180, -120] | -135 [-172, -94] | +7 [-26, +44] |
| Spaced | 6,016 / 6,168 / 6,176 | +168 [+126, +220] | +168 [+111, +220] | -4 [-46, +40] |

Both sets of new files show lower peaks on dynamic and rotating rows
and higher peaks on the spaced filter. All six comparisons with the
baseline exclude zero. The three intervals comparing identical copies
include zero. This supports a change in whole-process memory on this
host. The measurements do not isolate which code or data pages changed.

### Where memory is resident

A separate Linux diagnostic took two `/proc/PID/smaps` readings in each
process. The first was at the first blocked pipe read. The second was
after consuming 7,000 rows and blocking on the same pipe again. The
harness then closed stdin and checked the output. Each row below shows
medians in KiB over 30 processes. The last three columns use differences
within each process, so they need not equal differences of column medians.

| Workload | Build | Initial RSS | After input | ΔRSS | Δjsh mappings | Δheap mapping |
|---|---|---:|---:|---:|---:|---:|
| Dynamic | Old | 6,892 | 7,236 | 328 | 256 | 68 |
| Dynamic | New | 7,272 | 7,596 | 324 | 256 | 68 |
| Dynamic | New copy | 7,496 | 7,822 | 324 | 256 | 68 |
| Rotating | Old | 6,896 | 7,238 | 330 | 256 | 68 |
| Rotating | New | 7,268 | 7,600 | 328 | 256 | 68 |
| Rotating | New copy | 7,156 | 7,424 | 328 | 256 | 68 |

The candidate's absolute RSS was higher in these snapshots, including
before the first row. Resident executable mappings varied even between
copies with identical bytes. The heap mapping grew by the same amount
in all six groups. These point measurements exclude EOF and teardown.
They cannot establish a reduction in live allocations or replace the
regular-file peak measurements above. See the
[diagnostic script and raw samples](performance/environment_2026-12-26/smaps/).

## End-to-end pipeline times

All workloads here use regular files in the workspace. Each NDJSON run
sums `ms` over 300,000 records. Dynamic input changes numeric widths
and service names. Rotating input cycles through four field orders
and spacings. Two of them contain a second `ms` which must win.

Each array run loads and writes 300,000 records containing spaces, a
tab and a backslash. **Restore LF** uses `mapfile -t rows` and
`printf '%s\n' "${rows[@]}"`. **Keep LF** uses `mapfile rows` and
`printf '%s' "${rows[@]}"`. **No final LF** uses the latter pair
with the last byte removed from the input and expected output. The
two newline-terminated cases pool two sessions on each CPU. The
same-program controls compare a single candidate path with itself.

| Case | Series | Pairs | Median ms | Δ | P95 ms | 95% interval for ΔP95 | P99 ms | Δ | 95% interval for ΔP99 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Dynamic | Direct | 2,048 | 9.58 → 9.51 | -0.6% | 17.91 → 17.21 | [-1.51, +0.17] | 25.39 → 24.85 | -2.1% | [-4.75, +2.39] |
| Rotating | Direct | 2,048 | 11.19 → 11.10 | -0.8% | 20.89 → 20.54 | [-1.71, +0.67] | 33.05 → 34.11 | +3.2% | [-13.63, +12.25] |
| Restore LF | Direct + extra | 4,096 | 10.45 → 10.12 | -3.1% | 20.99 → 20.35 | [-1.99, +0.53] | 49.92 → 57.06 | +14.3% | [-6.54, +23.56] |
| Keep LF | Direct + extra | 4,096 | 10.46 → 10.13 | -3.1% | 20.90 → 19.89 | [-1.86, +0.04] | 48.71 → 49.53 | +1.7% | [-19.11, +16.94] |
| No final LF | Direct | 2,048 | 12.81 → 9.46 | -26.1% | 28.23 → 22.72 | [-7.12, -3.84] | 53.77 → 49.17 | -8.5% | [-24.68, +11.86] |
| Restore LF | New vs new | 1,024 | 10.31 → 10.58 | +2.6% | 20.33 → 19.14 | [-3.00, +0.96] | 65.47 → 43.95 | -32.9% | [-40.10, +4.75] |
| Keep LF | New vs new | 1,024 | 10.55 → 10.33 | -2.1% | 21.99 → 20.98 | [-3.53, +1.16] | 53.55 → 75.19 | +40.4% | [-22.04, +55.59] |

### Tail spread

The gap between P95 and P99 measures how far apart those two percentiles are. It can shrink even when both are slower. The last column repeats the pooled P99 interval using longer resampling blocks.

| Case | Series | P99 − P95 ms | Δgap ms | 95% interval for Δgap | ΔP99 interval with 16-pair blocks |
|---|---:|---:|---:|---:|---:|
| Dynamic | Direct | 7.48 → 7.65 | +0.17 | [-3.96, +3.31] | — |
| Rotating | Direct | 12.16 → 13.57 | +1.42 | [-13.30, +12.47] | — |
| Restore LF | Direct + extra | 28.93 → 36.71 | +7.78 | [-5.50, +24.32] | [-7.40, +23.98] |
| Keep LF | Direct + extra | 27.81 → 29.64 | +1.83 | [-18.05, +17.81] | [-16.94, +17.17] |
| No final LF | Direct | 25.54 → 26.45 | +0.91 | [-18.65, +17.10] | — |
| Restore LF | New vs new | 45.14 → 24.81 | -20.33 | [-38.48, +5.58] | — |
| Keep LF | New vs new | 31.56 → 54.21 | +22.65 | [-22.23, +56.08] | — |

### Child CPU time

| Case | Series | Median CPU ms | Δ | P95 CPU ms | P99 CPU ms | Δ | 95% interval for CPU ΔP99 |
|---|---:|---:|---:|---:|---:|---:|---:|
| Dynamic | Direct | 9.14 → 9.06 | -0.9% | 16.82 → 16.09 | 22.77 → 22.38 | -1.7% | [-3.04, +1.89] |
| Rotating | Direct | 10.74 → 10.64 | -1.0% | 20.03 → 19.59 | 31.42 → 29.92 | -4.8% | [-6.45, +3.39] |
| Restore LF | Direct + extra | 9.88 → 9.60 | -2.8% | 19.14 → 19.06 | 36.96 → 38.48 | +4.1% | [-5.44, +11.88] |
| Keep LF | Direct + extra | 9.93 → 9.57 | -3.7% | 19.31 → 18.51 | 34.17 → 32.49 | -4.9% | [-15.94, +3.86] |
| No final LF | Direct | 12.13 → 8.87 | -26.9% | 26.54 → 20.74 | 41.62 → 35.32 | -15.1% | [-14.71, +9.53] |
| Restore LF | New vs new | 9.75 → 10.00 | +2.5% | 18.19 → 17.48 | 42.15 → 30.88 | -26.7% | [-25.90, +14.19] |
| Keep LF | New vs new | 9.98 → 9.77 | -2.2% | 19.79 → 19.28 | 43.07 → 39.67 | -7.9% | [-31.74, +31.74] |

### Slow launches and operating system counters

Each pair of numbers gives totals over all runs on each side, except for maximum time. Context switches and page faults are process counters. They do not establish why a particular sample was slow.

| Case | >30 ms | >50 ms | Max ms | Involuntary switches | Minor faults | Major faults |
|---|---:|---:|---:|---:|---:|---:|
| Dynamic | 13 → 11 | 2 → 3 | 63.33 → 93.57 | 4,287 → 4,283 | 820,772 → 817,509 | 0 → 0 |
| Rotating | 27 → 28 | 14 → 12 | 102.99 → 767.70 | 4,419 → 4,671 | 821,936 → 818,795 | 0 → 0 |
| Restore LF | 98 → 92 | 39 → 47 | 230.86 → 383.15 | 9,177 → 9,304 | 8,249,642 → 8,249,959 | 0 → 0 |
| Keep LF | 78 → 70 | 39 → 40 | 452.04 → 590.83 | 9,129 → 9,034 | 8,249,149 → 8,250,124 | 0 → 0 |
| No final LF | 78 → 51 | 23 → 20 | 223.77 → 413.01 | 4,572 → 4,475 | 4,724,685 → 4,125,216 | 0 → 0 |

All observations are included. The longest rotating-input run took
767.70 ms on the candidate, with 483.97 ms of child CPU time and 115
involuntary context switches. The count above 50 ms went from 14 to
12. The increased maximum and the P99 estimate measure different
parts of the tail.

## Follow-up on tmpfs

After observing large same-program fluctuations in the first regular-file batch, we repeated both newline-terminated cases on tmpfs. Only the working directory, including input and output, moved to /dev/shm. These 6,144 additional pairs are separate from the main series. A different time window and CPU scheduling can also affect these results.

| Case | Series | Pairs | Median ms | Δ | P95 ms | 95% interval for ΔP95 | P99 ms | Δ | 95% interval for ΔP99 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Restore LF | tmpfs | 2,048 | 13.54 → 13.23 | -2.3% | 24.84 → 25.98 | [-0.84, +2.62] | 48.07 → 51.76 | +7.7% | [-11.62, +17.27] |
| Keep LF | tmpfs | 2,048 | 13.44 → 13.01 | -3.2% | 25.27 → 24.21 | [-2.24, +0.29] | 43.31 → 43.33 | +0.0% | [-12.03, +8.20] |
| Restore LF | tmpfs control | 1,024 | 12.03 → 12.00 | -0.2% | 21.65 → 21.97 | [-1.89, +2.33] | 37.43 → 45.62 | +21.9% | [-7.38, +26.32] |
| Keep LF | tmpfs control | 1,024 | 11.08 → 11.20 | +1.1% | 22.70 → 22.75 | [-2.73, +2.63] | 44.74 → 41.86 | -6.4% | [-33.82, +15.77] |

| Case | Series | P99 − P95 ms | Δgap ms | 95% interval for Δgap | ΔP99 interval with 16-pair blocks |
|---|---:|---:|---:|---:|---:|
| Restore LF | tmpfs | 23.23 → 25.77 | +2.55 | [-12.02, +15.57] | — |
| Keep LF | tmpfs | 18.05 → 19.13 | +1.08 | [-10.53, +8.72] | — |
| Restore LF | tmpfs control | 15.78 → 23.65 | +7.86 | [-7.15, +25.16] | — |
| Keep LF | tmpfs control | 22.04 → 19.11 | -2.93 | [-33.51, +14.12] | — |

## Sensitivity to batch and launch order

P99 values in milliseconds use 1,000 pairs per batch for each environment test, 1,024 for the two pooled array outputs and 512 for the other direct cases. The remaining columns recompute the percentage change after dropping each batch in turn and after splitting by which build ran first. The batch number captures both CPU and time of day.

| Case | Batch 1 · CPU 3 | Batch 2 · CPU 0 | Batch 3 · CPU 2 | Batch 4 · CPU 4 | Range of ΔP99 omitting one batch | Old first ΔP99 | New first ΔP99 |
|---|---:|---:|---:|---:|---:|---:|---:|
| `env_script` · Blocking | 8.826 → 8.924 | 32.665 → 23.658 | 19.037 → 19.287 | 14.435 → 14.257 | -7.7% to +2.9% | +1.3% | -8.1% |
| `env_file` · Blocking | 16.815 → 17.780 | 19.749 → 21.094 | 15.771 → 12.895 | 26.361 → 25.142 | -14.7% to -6.6% | -12.0% | -8.4% |
| `env_script` · Inherited | 10.535 → 9.413 | 12.118 → 9.963 | 11.230 → 8.344 | 13.456 → 7.071 | -23.4% to -14.9% | -26.4% | -13.9% |
| `env_file` · Inherited | 9.489 → 8.034 | 12.346 → 8.896 | 5.954 → 5.499 | 8.612 → 6.913 | -29.0% to -13.9% | -19.1% | -25.0% |
| Dynamic | 25.36 → 29.24 | 26.94 → 21.66 | 31.46 → 25.76 | 15.47 → 15.18 | -14.7% to +2.0% | -1.6% | -10.3% |
| Rotating | 50.40 → 51.11 | 29.83 → 30.70 | 27.71 → 25.47 | 28.67 → 22.21 | -11.0% to +15.1% | +24.4% | -9.3% |
| Restore LF | 70.87 → 71.25 | 34.47 → 39.83 | 44.94 → 73.38 | 46.48 → 42.95 | +0.8% to +32.5% | +8.8% | +29.6% |
| Keep LF | 75.18 → 69.50 | 50.67 → 65.88 | 40.74 → 28.49 | 36.70 → 27.02 | -12.9% to +26.1% | -4.0% | +2.7% |
| No final LF | 69.28 → 66.36 | 32.17 → 38.24 | 35.21 → 58.51 | 50.02 → 27.07 | -24.8% to +3.3% | +8.9% | -19.6% |

## Secondary timings

The first two rows show the direct subset of the pooled measurements. The others include GNU time in the measurement. Its P99 uses the sixth slowest observation per build. These timings stay separate from the direct series.

| Case | Series | Pairs | Median ms | Δ | P95 ms | 95% interval for ΔP95 | P99 ms | Δ | 95% interval for ΔP99 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Restore LF | Direct | 2,048 | 10.50 → 10.21 | -2.8% | 22.01 → 21.49 | [-2.82, +1.66] | 49.92 → 61.32 | +22.8% | [-14.84, +24.86] |
| Keep LF | Direct | 2,048 | 10.34 → 9.81 | -5.1% | 21.97 → 21.21 | [-2.63, +0.49] | 50.70 → 57.29 | +13.0% | [-28.51, +29.03] |
| Dynamic | GNU time | 512 | 9.86 → 9.65 | -2.1% | 16.44 → 15.87 | [-2.59, +0.89] | 25.43 → 23.29 | -8.4% | [-47.78, +1.08] |
| Rotating | GNU time | 512 | 11.37 → 11.38 | +0.1% | 22.06 → 20.16 | [-6.60, -0.01] | 44.89 → 41.42 | -7.7% | [-33.18, +26.34] |
| Restore LF | GNU time | 512 | 11.43 → 11.22 | -1.9% | 20.28 → 19.69 | [-3.84, +3.30] | 39.41 → 45.12 | +14.5% | [-13.99, +17.59] |
| Keep LF | GNU time | 512 | 11.08 → 10.86 | -2.0% | 17.37 → 18.46 | [-0.47, +3.14] | 60.39 → 41.13 | -31.9% | [-59.46, +27.08] |
| No final LF | GNU time | 512 | 13.05 → 9.90 | -24.1% | 28.63 → 21.54 | [-12.09, -2.46] | 53.65 → 41.76 | -22.2% | [-45.33, +9.20] |
| Spaced | GNU time | 512 | 17.28 → 17.01 | -1.5% | 32.63 → 33.86 | [-2.45, +6.25] | 53.17 → 78.31 | +47.3% | [-7.23, +250.53] |
| Irregular | GNU time | 512 | 19.93 → 20.63 | +3.5% | 33.78 → 34.88 | [-2.41, +4.29] | 58.31 → 47.58 | -18.4% | [-89.00, +14.82] |
| Four lookups | GNU time | 512 | 9.91 → 9.62 | -2.9% | 20.38 → 21.02 | [-1.83, +1.97] | 26.70 → 31.61 | +18.4% | [-11.63, +11.71] |
| Distributed | GNU time | 512 | 15.46 → 15.28 | -1.2% | 29.89 → 29.49 | [-2.42, +2.21] | 40.76 → 50.17 | +23.1% | [-10.51, +28.37] |
| Replace LF with NUL | GNU time | 512 | 11.78 → 11.48 | -2.6% | 20.34 → 20.07 | [-2.12, +2.06] | 36.63 → 34.05 | -7.0% | [-13.76, +45.56] |

## Method and interpretation

The main experiment consists of 51,328 pairs in four sequential
batches on logical CPUs 3, 0, 2 and 4 of a shared AMD EPYC 9V74 host.
The separate prior comparison and tmpfs follow-up bring the total to
59,552 pairs. All tests used warm file caches, Linux 6.18.64 x86-64,
glibc 2.41, Python 3.12.14 and release builds with all features,
Rust 1.100.1 and the checked-in lockfile. The workspace used OverlayFS.
See [batch times](performance/environment_2026-12-26/timing.txt)
and [follow-up times](performance/environment_2026-12-26/follow/timing.txt)
for UTC starts and cgroup CPU throttling counters.

- Baseline `9e3139e` SHA-256
  `92c9f99d414478c744a238656f1416ef5226ad93da674dbd1effd152dff1939e`
- Candidate `97c333d` SHA-256
  `207d19ed1c4c989322d006b6d993e2792265ad81f053ae3145f50bbebb59e799`

Later test, analysis and documentation commits use the same executable.
Each invocation starts Jsh with `--norc`, an isolated home and temporary
directory, `LC_ALL=C.UTF-8` and `PATH=/usr/bin:/bin`. Only the four
large environment workloads add the 2,048 `ITEM_` variables. Startup
tests discard six warmups per build and case in each batch. Pipeline
runs discard two. The order within each measured pair is seeded and
balanced in blocks of four. Input generation, comparing stdout and
checking digests happen outside the clock. Every measured launch must
return success, write the expected bytes and leave stderr empty.

Direct pipeline times include process creation, I/O, computation and
waiting for exit. The output file is opened before starting the timer.
There is no `fsync` and these regular-file measurements do not model a
slow pipe consumer. CPU times sum child user and system time. Only
the two GNU time series collect per-process peak RSS with `%M`. RSS
includes resident executable pages and shared libraries. A same-build
difference illustrates variability during the test window and is not
subtracted from the version comparison.

For each series we pool observations before computing the median and
nearest-rank P95 and P99. Each 95% interval covers a change in milliseconds
or KiB, new minus old, using 2,000 paired block bootstrap draws with seed
811934. Blocks are nonoverlapping and resampled within each input report
independently. Startup uses blocks of 40 pairs and pipelines use four
unless stated otherwise. The two percentiles for a gap use the same
resampled rounds. The intervals account for the sampled blocks only.
They do not cover host changes or adjust for multiple comparisons.
Treat intervals that contain zero as inconclusive.

## Correctness and compatibility

- Rust tests passed with all features (2,633 passed, 8 ignored) and
  no default features (2,521 passed, 4 ignored). Both configurations
  passed Clippy with warnings denied and the 238 Python research tests.
  Formatting, rustdoc and a cross-target `cargo check` for Apple Silicon
  also passed. The cross-check ran on Linux.
- Bash 5.3.15 in default mode and 5.2.37 with the corresponding Jsh
  compatibility settings matched 93 background signal checks, 250
  Linux `exec` checks and 1,618 `printf` checks each. An extra 520
  background cases per shell exercised nested commands. Changes in
  this round affect signal inheritance, not floating-point conversion.
- The opt-in Bash corpus matched 1,266 of 1,269 probes normally and
  1,267 when the parent ignored INT, QUIT and XFSZ. The existing
  [exceptions](../tests/data/bash_probes/known_differences.txt) cover
  typed `let`, JSON literals and a whole-second timing boundary.
  Bash's implicit background `trap -p INT` side effect is still a
  difference. The 60-case compatibility gate passed.
- Startup checks covered 5,229 literal cases and 1,288 option cases.
  The stream comparison matched 800 data and 45 I/O probes against
  full shell execution and the baseline. A separate 160-case `execve`
  comparison included duplicate keys and invalid UTF-8. A generated
  5,000-case comparison included quoted values, unset names and options.
- Both numeric row suites matched all 1,296 cases, including the separate
  run with shuffled fields. Stream tests included 192 comparisons of
  split records, invalid data, overflow, seek positions and interruption.
  The pipeline suite also verified 1.1 million rows per format under
  a 96 MiB address space limit.
- `mapfile` matched 10,716 checks. The reader retained the valid prefix
  when crossing the 256 MiB text limit or the 8,388,608-record limit.
  In a separate index test, 8,388,607 LFs followed by one byte used
  2 KiB of checkpoints and no full offset table. A 32-bit offset for
  every record would take 32 MiB. These figures concern only the index.
  Six tail cases passed under a 48 MiB virtual address space limit for
  the candidate. Another 96 cases covered regular files and pipes.
- The installer and remote helper passed 132 and 97 checks respectively.
  All 24 tests for the benchmark drivers and summary logic passed.

## Reproduction

Run the following in Bash at the project root. Supply release binaries
from the indicated commits and choose four allowed CPU IDs. Use Python
3.12, GNU time, `taskset` and a writable, executable workspace temporary
directory. The optional tmpfs follow-up also requires space on `/dev/shm`.
Choose fresh output directories. Use this checkout's drivers for both
builds.

```bash
d=docs/performance/environment_2026-12-26
export GNU_TIME=/usr/bin/time
export TMPDIR=/path/to/workspace-tmp
old=/path/to/9e3139e/jsh
new=/path/to/97c333d/jsh
bash "$d/run.sh" "$old" "$new" 3 0 2 4 main-run
bash "$d/mapfile.sh" "$old" "$new" 3 0 2 4 tmpfs-run
python3 "$d/copies.py" collect "$old" "$new" file-copies.json 3 0 2 4
```

To repeat the previous comparison separately, also supply the
`7918156` binary. The stored files use CPU number in the filename
for this series only.

```bash
mkdir prior-run
for cpu in 3 0 2 4; do
  taskset -c "$cpu" python3 scripts/bench_startup.py --method blocking \
    --binary older /path/to/7918156/jsh --binary previous "$old" \
    --case env_script --samples 520 --order-seed "$((33700+cpu))" \
    --output "prior-run/pair-$cpu.json"
done
```

Recompute the tables from the
[checked-in samples](performance/environment_2026-12-26/).
Keep the file order shown for deterministic bootstrap draws.

```bash
d=docs/performance/environment_2026-12-26
python3 "$d/copies.py" summarize "$d/copies.json"
for name in env_script env_file; do
  python3 scripts/summarize_startup.py --case "$name" "$d"/env-{1..4}.json
  python3 scripts/summarize_startup.py --case "$name" --method inherited \
    "$d"/inherited-{1..4}.json
done
python3 scripts/summarize_startup.py --case env_script "$d"/self-{1..4}.json
python3 scripts/summarize_startup.py --case env_script \
  --baseline older --candidate previous "$d"/prior/pair-{3,0,2,4}.json
for name in simple literal_script strict_header parameter_query stream_query env_state env_predicate; do
  python3 scripts/summarize_startup.py --case "$name" "$d"/startup-{1..4}.json
done
for name in direct same rss twin follow/tmpfs follow/control; do
  python3 scripts/summarize_pipelines.py "$d"/"$name"-{1..4}.json
done
for size in 4 16; do
  python3 scripts/summarize_pipelines.py --block-size "$size" \
    --case mapfile_lines --case mapfile_verbatim \
    "$d"/direct-{1..4}.json "$d"/extra-{1..4}.json
done
```
