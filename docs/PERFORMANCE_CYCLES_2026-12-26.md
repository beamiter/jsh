# Rotating NDJSON, dynamic queries and array memory · 2026-12-26

The baseline was `76317aa`, the current upstream build when work began.
We measured the performance changes in `1850e2d` over eight batches.
We then made the examples visible in `help from-ndjson | lines` and
checked this final build (`6fd9a7d`) in four fresh batches. Each main
workload processes 300,000 rows.

- In the packaged build, **rotating NDJSON P99 fell 23.9%** on workspace
  files. Median CPU time fell from 12.69 to 9.53 ms. The same comparison
  showed a 154 KiB increase in median peak RSS.
- For **dynamic NDJSON**, P99 fell from 34.79 to 26.62 ms on workspace
  files and 29.98 to 29.26 ms on tmpfs. The 95% intervals for changes
  in both P99 and the P99 minus P95 gap span zero. The median peak
  rose by 136 KiB. Tail variability remains unresolved.
- **Full array output** used 896 KiB less peak memory at the median
  (−6.3%). All four batches used less. P99 fell 29.8% on workspace
  files. The tmpfs and joined positional argument regressions observed
  in the first build did not recur. GNU time recorded a higher full
  output P99 in this smaller repeat. Its wide interval spans zero.
- **Startup** with two quoted environment values took 9.2% less time
  at the median and 10.8% less at P95. None of the four startup P99
  comparisons established a direction. For **printf**, all 867 cases
  matched Bash 5.3.15. Set `JSH_PRINTF_COMPAT=5.2` for the older rules.

## Packaged binary verification

Commit `6fd9a7d` unified the help renderer for direct calls and value pipelines. This change preserves the examples in `help from-ndjson | lines`. To account for possible code layout effects we compared the packaged executable with `76317aa` separately. Its SHA-256 is `9abf42dd8dc177cd72bcca39a08366951e3400081832647a45810448bb8d70b6`. These 18,944 pairs bring the total to 86,784. We did not pool the two binaries.

Four new batches ran on CPUs 0, 2, 4 and 3 in that order. The 300,000-row workloads have 2,048 direct pairs each on the workspace, plus 2,048 more on tmpfs. We added this tmpfs repeat after the higher full output P99 on tmpfs in the main comparison. The peak memory column and the GNU time table use the same 512 separate pairs. Each startup case has 1,280 pairs. All other settings match the main comparisons. The [additional data](performance/cycles_2026-12-26/delivery/) include both raw timings and individual high-water marks.

| Workload | Median ms | Δ | P95 ms | 95% interval for ΔP95 | P99 ms | Δ | 95% interval for ΔP99 | Median peak KiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Rotating | 13.11 → 9.96 | -24.0% | 20.36 → 15.69 | [-5.23, -4.13] | 29.47 → 22.43 | -23.9% | [-10.43, -1.83] | 5,600 → 5,754 |
| Dynamic | 9.54 → 9.12 | -4.4% | 16.07 → 14.99 | [-1.91, +0.03] | 34.79 → 26.62 | -23.5% | [-15.32, +4.76] | 5,612 → 5,748 |
| Full output | 10.83 → 8.77 | -19.0% | 22.49 → 18.04 | [-6.04, -2.63] | 45.03 → 31.61 | -29.8% | [-28.91, -3.16] | 14,152 → 13,256 |

| Workload | P99 − P95 ms | 95% interval for Δgap | Median CPU ms | CPU P99 ms | 95% interval for CPU ΔP99 |
|---|---:|---:|---:|---:|---:|
| Rotating | 9.11 → 6.74 | [-5.62, +2.64] | 12.69 → 9.53 | 28.23 → 19.83 | [-10.52, -3.99] |
| Dynamic | 18.71 → 11.63 | [-14.07, +5.87] | 9.15 → 8.71 | 31.46 → 25.27 | [-13.18, +2.48] |
| Full output | 22.54 → 13.57 | [-24.11, +0.73] | 10.33 → 8.27 | 37.93 → 29.87 | [-19.66, -1.55] |

| tmpfs | Median ms | Δ | P95 ms | 95% interval for ΔP95 | P99 ms | Δ | 95% interval for ΔP99 | 95% interval for Δgap |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Rotating | 14.10 → 10.73 | -23.9% | 21.46 → 17.49 | [-5.08, -2.96] | 29.32 → 25.11 | -14.3% | [-9.66, +1.93] | [-5.31, +5.86] |
| Dynamic | 9.96 → 9.47 | -4.9% | 15.83 → 14.76 | [-2.27, -0.14] | 29.98 → 29.26 | -2.4% | [-8.03, +9.42] | [-6.77, +10.13] |
| Full output | 11.53 → 9.41 | -18.4% | 17.92 → 15.15 | [-3.91, -2.25] | 26.77 → 22.78 | -14.9% | [-7.89, -0.27] | [-4.79, +2.52] |

| Startup | Median ms | Δ | P95 ms | 95% interval for ΔP95 | P99 ms | Δ | 95% interval for ΔP99 |
|---|---:|---:|---:|---:|---:|---:|---:|
| `literal_script` | 1.586 → 1.605 | +1.2% | 3.530 → 3.499 | [-0.794, +0.237] | 9.009 → 7.251 | -19.5% | [-8.532, +1.540] |
| `quoted_fields` | 1.509 → 1.455 | -3.6% | 2.973 → 3.038 | [-0.319, +0.431] | 7.057 → 5.467 | -22.5% | [-4.347, +4.975] |
| `env_script` | 4.015 → 3.646 | -9.2% | 7.206 → 6.426 | [-1.356, -0.275] | 15.843 → 14.587 | -7.9% | [-5.185, +0.867] |
| `env_state` | 4.364 → 4.398 | +0.8% | 8.777 → 8.953 | [-0.175, +1.077] | 15.687 → 16.810 | +7.2% | [-3.913, +4.244] |

The smaller GNU time comparison uses P99 from the sixth slowest observation. Its intervals are much wider than those for direct waits.

| GNU time | Median ms | Δ | P95 ms | 95% interval for ΔP95 | P99 ms | Δ | 95% interval for ΔP99 |
|---|---:|---:|---:|---:|---:|---:|---:|
| Rotating | 14.23 → 11.09 | -22.1% | 21.52 → 17.17 | [-7.09, -2.62] | 30.54 → 22.08 | -27.7% | [-98.61, +3.02] |
| Dynamic | 11.03 → 10.60 | -3.9% | 18.38 → 17.21 | [-3.20, +1.40] | 30.44 → 23.20 | -23.8% | [-69.36, +1.60] |
| Full output | 12.06 → 10.19 | -15.5% | 19.99 → 18.20 | [-3.99, +0.10] | 40.90 → 49.28 | +20.5% | [-41.55, +47.05] |

## Eight-batch results before the help fix

- **Rotating fields.** Direct P99 fell 22.2%, from 30.18 to 23.47 ms.
  Leaving out any one of eight batches still gave a 19.0–24.5% drop.
  The tmpfs repeat also showed lower P99. With GNU time, the P99 change
  interval narrowly included zero. Both NDJSON workloads used 352 KiB
  more peak RSS at the median than `76317aa`.
- **Dynamic fields.** P95 fell 4.0–5.4% across all three methods.
  Direct P99 fell 6.6%, but the change interval ran from −4.91 to
  +2.32 ms. P99 rose 9.3% on tmpfs. All three intervals for the
  change in P99 minus P95 included zero. Direct runs over 50 ms rose
  from three to nine. Long delays remain a problem.
- **Full array output.** Median peak RSS was lower in every batch,
  even against the older `6643df1` build. The reduction against
  `76317aa` was 1,304 KiB at 300,000 rows and 3,976 KiB at one million.
  Direct P99 fell 30.0% on workspace files. On tmpfs P99 rose 24.2%
  and the P99 minus P95 gap widened. Reading interior elements cost
  4.7% more at the median. Replacing LF with NUL took 34.5% less.
- **Startup.** For two values from 2,048 added variables, median time
  fell 11.0% and P95 fell 8.9%. Joined positional arguments were 4.6%
  faster at the median, but their P99 rose 28.8%. A literal script
  had 21.0% lower P99 and a 1.5% higher median. Its P99 interval
  included zero.
- **Compatibility.** The expanded `printf` audit against Bash 5.3.15
  went from 638 to 867 matches out of 867. All 867 also matched
  Bash 5.2.37 with `JSH_PRINTF_COMPAT=5.2`.

## Main comparisons at 300,000 rows per process

The direct and GNU time rows use 4,096 pairs each. The tmpfs rows use 2,048 pairs each. Arrows run from `76317aa` to `1850e2d` unless indicated. All intervals estimate new minus old, in milliseconds. Negative values favor the new build. An interval containing zero leaves the direction uncertain.

| Workload | Method | Median ms | Δ | P95 ms | Δ | 95% interval for ΔP95 | P99 ms | Δ | 95% interval for ΔP99 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Rotating | Direct | 12.70 → 9.73 | -23.4% | 19.50 → 15.07 | -22.7% | [-5.11, -3.79] | 30.18 → 23.47 | -22.2% | [-10.51, -2.12] |
| Rotating | GNU time | 14.85 → 11.53 | -22.4% | 26.75 → 20.73 | -22.5% | [-6.78, -5.04] | 42.45 → 32.97 | -22.3% | [-17.08, +0.28] |
| Rotating | tmpfs | 13.65 → 10.43 | -23.6% | 22.97 → 18.09 | -21.3% | [-6.01, -4.01] | 36.77 → 24.88 | -32.3% | [-20.80, -4.80] |
| Dynamic | Direct | 9.25 → 8.69 | -6.0% | 14.41 → 13.63 | -5.4% | [-1.20, -0.29] | 21.66 → 20.22 | -6.6% | [-4.91, +2.32] |
| Dynamic | GNU time | 10.71 → 10.03 | -6.3% | 17.66 → 16.80 | -4.8% | [-1.56, -0.26] | 27.88 → 27.55 | -1.2% | [-4.59, +3.77] |
| Dynamic | tmpfs | 9.97 → 9.41 | -5.7% | 16.47 → 15.81 | -4.0% | [-1.52, -0.14] | 22.11 → 24.15 | +9.3% | [-1.60, +7.40] |
| Full output | Direct | 11.10 → 8.97 | -19.1% | 18.40 → 15.17 | -17.6% | [-3.88, -2.51] | 40.75 → 28.52 | -30.0% | [-20.21, -4.76] |
| Full output | GNU time | 12.56 → 10.46 | -16.7% | 21.99 → 18.03 | -18.0% | [-4.73, -3.30] | 49.65 → 45.57 | -8.2% | [-15.38, +4.54] |
| Full output | tmpfs | 12.72 → 10.34 | -18.7% | 21.41 → 18.63 | -13.0% | [-3.57, -1.83] | 28.24 → 35.08 | +24.2% | [+0.37, +12.32] |

### Spread and CPU time

P99 minus P95 measures how far apart the two slow quantiles are. The interval for its change uses the same observations for both ranks in every resampling draw. A lower P99 can coincide with a wider gap if P95 also falls. CPU time combines user and system time.

| Workload | Method | P99 − P95 ms | 95% interval for Δgap | Median CPU ms | Δ | CPU P99 ms | 95% interval for CPU ΔP99 |
|---|---:|---:|---:|---:|---:|---:|---:|
| Rotating | Direct | 10.68 → 8.39 | [-5.89, +2.06] | 12.31 → 9.34 | -24.1% | 27.45 → 20.15 | [-10.41, -3.84] |
| Rotating | GNU time | 15.70 → 12.23 | [-11.09, +5.96] | 14.36 → 11.08 | -22.8% | 38.47 → 27.55 | [-14.25, -6.18] |
| Rotating | tmpfs | 13.80 → 6.79 | [-15.73, -0.22] | 13.23 → 10.05 | -24.0% | 30.27 → 21.98 | [-14.19, -4.90] |
| Dynamic | Direct | 7.25 → 6.60 | [-4.17, +2.89] | 8.87 → 8.34 | -6.0% | 19.76 → 18.16 | [-4.39, +1.17] |
| Dynamic | GNU time | 10.22 → 10.75 | [-3.41, +4.47] | 10.29 → 9.62 | -6.5% | 23.56 → 24.35 | [-2.67, +3.58] |
| Dynamic | tmpfs | 5.64 → 8.34 | [-0.72, +8.39] | 9.56 → 9.02 | -5.6% | 19.80 → 19.82 | [-1.97, +1.95] |
| Full output | Direct | 22.35 → 13.35 | [-16.64, -1.74] | 10.63 → 8.55 | -19.6% | 30.77 → 21.84 | [-14.36, -4.12] |
| Full output | GNU time | 27.67 → 27.54 | [-11.15, +8.37] | 12.08 → 9.98 | -17.4% | 35.50 → 30.48 | [-10.66, +2.55] |
| Full output | tmpfs | 6.84 → 16.45 | [+3.58, +14.79] | 12.24 → 9.88 | -19.3% | 26.54 → 24.58 | [-5.12, +2.02] |

## Peak resident memory

GNU time reports the per-process high-water mark in KiB. We show the median and the 99th percentile of these peaks. The last column counts batches with a lower median in the new build. The row for `6643df1` checks the cost of full output against the build before trimmed delimiters were retained. Each row has a fresh set of runs on both sides.

| Workload | Baseline | Rows | Pairs | Median KiB | Δ KiB | Δ | P99 KiB | Lower median |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `mapfile_lines` | `76317aa` | 300k | 4096 | 14,160 → 12,856 | -1304 | -9.2% | 14,584 → 13,132 | 8/8 |
| `mapfile_lines` | `4daac10` | 300k | 1024 | 14,168 → 12,852 | -1316 | -9.3% | 14,548 → 13,132 | 8/8 |
| `mapfile_lines` | `6643df1` | 300k | 1024 | 13,492 → 12,844 | -648 | -4.8% | 13,932 → 13,132 | 8/8 |
| `mapfile_lines` | `76317aa` | 1M | 256 | 31,924 → 27,948 | -3976 | -12.5% | 32,256 → 28,232 | 8/8 |
| `mapfile_load` | `76317aa` | 300k | 512 | 14,248 → 12,948 | -1300 | -9.1% | 14,656 → 13,260 | 8/8 |
| `mapfile_index` | `76317aa` | 300k | 512 | 14,232 → 14,220 | -12 | -0.1% | 14,652 → 14,540 | 6/8 |
| `mapfile_nul_output` | `76317aa` | 300k | 512 | 14,160 → 12,864 | -1296 | -9.2% | 14,552 → 13,128 | 8/8 |
| `ndjson_changing_layout_sum` | `76317aa` | 300k | 4096 | 5,604 → 5,956 | +352 | +6.3% | 5,868 → 6,148 | 0/8 |
| `ndjson_dynamic_sum` | `76317aa` | 300k | 4096 | 5,604 → 5,956 | +352 | +6.3% | 5,868 → 6,140 | 0/8 |
| `ndjson_changing_layout_sum` | `4daac10` | 300k | 1024 | 5,888 → 5,956 | +68 | +1.2% | 6,192 → 6,140 | 1/8 |
| `ndjson_dynamic_sum` | `4daac10` | 300k | 1024 | 5,898 → 5,956 | +58 | +1.0% | 6,196 → 6,140 | 2/8 |

The output, count and first and last values do not need a full offset table. The index control requires an interior lookup and the NUL control writes every value with a different delimiter. Only the NUL output needs a translation buffer. First interior access scans the packed text once. Subsequent indexed reads reuse the table.

## What changed in Jsh

- For integer projections over NDJSON, validate the entire line and
  its LF or CRLF terminator. When two consecutive runs last one row
  each, try a cycle of up to eight validated positions. A ninth position,
  short tail or unsupported value goes back to the existing scanner
  at the first unconsumed byte. The decoder combines up to eight
  already checked decimal digits in groups. Larger numbers and fields
  near the window edge retain the previous decoder.
- For dense `mapfile -t` input with an ASCII delimiter, keep the data,
  count and first and last boundaries. A matching `printf` suffix
  reuses the same bytes. Replacing the separator with a different
  single byte needs at most 64 KiB of temporary space. Neither case
  builds per-record offsets. Indexed access to a middle element or
  a different format can still need the table.
- For one eligible command, join quoted positionals and look up a
  small number of inherited values in an environment snapshot. Defer
  missing variables, dynamic names, ambiguous shell settings,
  substitutions and assignments to normal evaluation.
- `printf` defaults to Bash 5.3 rules for empty numeric arguments,
  integer overflow, dynamic `%Q` precision, `%#q`, `%#Q` and UTF-8
  character fields. `JSH_PRINTF_COMPAT=5.2` selects the older rules.
  The `help` builtin reports output errors without a panic. Its text
  and JSON records include examples for array and NDJSON commands.

## How sensitive is P99 to individual runs?

Direct launches only. Each workload and CPU column uses 512 pairs per batch. P99 is the sixth slowest observation per executable in a batch and the 41st slowest in the pooled series.

| Batch | CPU | Rotating ms | Dynamic ms | Full output ms |
|---|---:|---:|---:|---:|
| 1 | 3 | 37.78 → 34.09 | 20.41 → 20.13 | 30.08 → 18.50 |
| 2 | 4 | 24.52 → 20.14 | 14.36 → 14.35 | 55.62 → 34.27 |
| 3 | 0 | 25.20 → 18.74 | 15.93 → 17.45 | 21.05 → 17.69 |
| 4 | 2 | 22.34 → 22.52 | 20.54 → 19.53 | 36.06 → 28.52 |
| 5 | 0 | 31.24 → 19.51 | 30.74 → 28.82 | 41.89 → 35.24 |
| 6 | 2 | 27.43 → 20.80 | 30.20 → 38.74 | 42.66 → 36.62 |
| 7 | 3 | 22.85 → 18.55 | 17.90 → 15.76 | 43.23 → 28.96 |
| 8 | 4 | 36.64 → 25.83 | 16.84 → 16.57 | 35.58 → 27.50 |

Recompute P99 after omitting each batch in turn, then compare the two disjoint launch orders separately. The last two columns restore all pairs and use wider resampling blocks of 16 pairs. Each order column still compares both builds.

| Workload | Method | ΔP99 range omitting one batch | Old first ΔP99 | New first ΔP99 | ΔP95 interval, block 16 | ΔP99 interval, block 16 |
|---|---:|---:|---:|---:|---:|---:|
| Rotating | Direct | -24.5% to -19.0% | -29.5% | -18.6% | [-5.11, -3.73] | [-10.51, -1.96] |
| Rotating | GNU time | -25.8% to -16.5% | -22.6% | -20.4% | [-6.90, -4.93] | [-19.82, +1.16] |
| Dynamic | Direct | -13.9% to -1.5% | -3.0% | -0.6% | [-1.20, -0.29] | [-4.89, +2.60] |
| Dynamic | GNU time | -4.3% to +3.0% | +0.6% | -6.5% | [-1.50, -0.33] | [-4.04, +4.38] |
| Full output | Direct | -32.5% to -25.5% | -36.6% | -32.3% | [-3.82, -2.56] | [-21.14, -4.20] |
| Full output | GNU time | -14.1% to -4.3% | -22.7% | +1.1% | [-4.78, -3.33] | [-15.44, +4.56] |

### Slow runs and scheduling

The counts include all direct launches. The last three columns use the 41 slowest launches of each build separately, including the samples at P99. Switches are involuntary context switches of the timed child. The overall median is shown for context. The counters describe what happened alongside slow runs and cannot establish causality.

| Workload | >20 ms | >30 ms | >50 ms | >100 ms | Max ms | Overall median switches | Slow median ms | Slow median CPU ms | Slow median switches |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Rotating | 187 → 62 | 41 → 23 | 14 → 6 | 6 → 3 | 211.52 → 201.38 | 2.0 → 2.0 | 41.69 → 31.17 | 33.95 → 23.54 | 3 → 3 |
| Dynamic | 48 → 43 | 22 → 20 | 3 → 9 | 0 → 3 | 83.76 → 202.16 | 2.0 → 2.0 | 30.20 → 28.97 | 24.54 → 21.87 | 2 → 3 |
| Full output | 148 → 78 | 71 → 38 | 27 → 12 | 4 → 4 | 184.58 → 133.44 | 2.0 → 2.0 | 55.85 → 44.84 | 38.37 → 31.65 | 5 → 4 |

## Other comparisons

The first three rows measure the same new executable under both labels with direct waits. This control illustrates variation with no change in the program. It is not used to adjust the other results. The historical comparisons and the one-million-line test use GNU time. Each compares the named baseline with the same new executable.

| Baseline | Workload | Pairs | Median ms | Δ | P95 ms | 95% interval for ΔP95 | P99 ms | Δ | 95% interval for ΔP99 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| New vs new | `ndjson_changing_layout_sum` | 1024 | 9.99 → 9.82 | -1.8% | 18.67 → 18.02 | [-3.04, +1.54] | 34.64 → 40.19 | +16.0% | [-5.99, +14.18] |
| New vs new | `ndjson_dynamic_sum` | 1024 | 9.00 → 8.90 | -1.1% | 16.47 → 16.44 | [-1.40, +1.36] | 33.71 → 29.35 | -12.9% | [-24.18, +8.56] |
| New vs new | `mapfile_lines` | 1024 | 8.66 → 8.67 | +0.1% | 15.43 → 14.99 | [-1.66, +0.94] | 30.25 → 37.58 | +24.2% | [-8.86, +38.22] |
| `4daac10` | `ndjson_changing_layout_sum` | 1024 | 12.91 → 11.53 | -10.6% | 22.07 → 18.64 | [-4.91, -2.00] | 44.56 → 29.71 | -33.3% | [-24.15, +3.22] |
| `4daac10` | `ndjson_dynamic_sum` | 1024 | 11.87 → 11.27 | -5.1% | 22.30 → 21.42 | [-2.91, +0.51] | 36.38 → 30.95 | -14.9% | [-18.29, +11.16] |
| `4daac10` | `mapfile_lines` | 1024 | 12.43 → 10.36 | -16.7% | 23.53 → 19.21 | [-7.32, -1.77] | 45.48 → 33.64 | -26.0% | [-19.41, +13.29] |
| `6643df1` | `mapfile_lines` | 1024 | 20.72 → 11.33 | -45.3% | 44.60 → 26.92 | [-25.44, -13.27] | 146.34 → 73.52 | -49.8% | [-111.53, -25.89] |
| `76317aa` | `mapfile_lines` (1M) | 256 | 32.03 → 26.16 | -18.3% | 56.30 → 49.53 | [-21.14, +19.77] | 185.58 → 92.22 | -50.3% | [-134.48, +23.78] |

### Additional inputs

These controls use GNU time. P99 here is based on the sixth slowest measurement per build. See the P95 intervals alongside the P99 values.

| Baseline | Workload | Pairs | Median ms | Δ | P95 ms | 95% interval for ΔP95 | P99 ms | Δ | 95% interval for ΔP99 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `76317aa` | `ndjson_irregular_layout_sum` | 512 | 18.19 → 18.29 | +0.5% | 28.88 → 30.05 | [-0.92, +5.25] | 47.66 → 47.73 | +0.1% | [-38.17, +62.46] |
| `76317aa` | `ndjson_spaced_sum` | 512 | 16.53 → 15.09 | -8.7% | 24.96 → 24.78 | [-3.49, +3.67] | 38.26 → 46.34 | +21.1% | [-9.74, +38.86] |
| `76317aa` | `ndjson_mixed_sum` | 512 | 15.84 → 15.96 | +0.7% | 22.89 → 22.67 | [-2.90, +2.84] | 37.09 → 36.43 | -1.8% | [-22.68, +18.54] |
| `76317aa` | `ndjson_filtered_sum` | 512 | 32.34 → 33.04 | +2.1% | 51.79 → 50.83 | [-5.97, +4.37] | 66.63 → 68.27 | +2.5% | [-20.15, +21.67] |
| `76317aa` | `json_changing_layout_sum` | 512 | 23.99 → 23.23 | -3.2% | 38.67 → 36.30 | [-7.10, +2.53] | 49.00 → 51.03 | +4.1% | [-12.56, +11.67] |
| `76317aa` | `mapfile_load` | 512 | 11.33 → 9.36 | -17.3% | 17.92 → 14.17 | [-4.80, -2.19] | 25.79 → 18.34 | -28.9% | [-11.75, -2.10] |
| `76317aa` | `mapfile_index` | 512 | 11.47 → 12.01 | +4.7% | 19.32 → 20.48 | [-1.15, +5.05] | 31.60 → 41.02 | +29.8% | [-3.05, +29.47] |
| `76317aa` | `mapfile_nul_output` | 512 | 17.40 → 11.40 | -34.5% | 34.66 → 25.34 | [-14.37, -4.25] | 94.40 → 43.46 | -54.0% | [-157.30, +69.20] |

## Startup

Each case has 2,560 pairs with warm file caches, a blocking wait and six warmups per executable in every batch. `quoted_fields` joins positional values and includes an empty argument. `env_script` reads the first and last of 2,048 added variables in a quoted argument. `env_state` adds an assignment and needs normal shell state. `strict_script` and `strict_query` use `-euo pipefail`.

| Workload | Median ms | Δ | P95 ms | 95% interval for ΔP95 | P99 ms | Δ | 95% interval for ΔP99 | Median CPU ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `simple` | 1.406 → 1.417 | +0.8% | 3.220 → 3.217 | [-0.229, +0.214] | 5.793 → 5.209 | -10.1% | [-1.382, +0.634] | 1.187 → 1.185 |
| `literal_script` | 1.386 → 1.407 | +1.5% | 3.620 → 3.495 | [-0.395, +0.172] | 8.990 → 7.103 | -21.0% | [-5.513, +1.704] | 1.166 → 1.180 |
| `strict_script` | 1.414 → 1.417 | +0.2% | 3.221 → 3.159 | [-0.382, +0.188] | 5.407 → 6.725 | +24.4% | [-0.377, +2.525] | 1.192 → 1.196 |
| `quoted_script` | 1.505 → 1.499 | -0.4% | 4.028 → 3.790 | [-0.439, +0.084] | 9.191 → 8.537 | -7.1% | [-3.116, +1.179] | 1.258 → 1.245 |
| `short_script` | 1.737 → 1.773 | +2.1% | 5.045 → 4.844 | [-0.379, +0.300] | 9.098 → 9.875 | +8.5% | [-0.878, +2.636] | 1.472 → 1.502 |
| `quoted_fields` | 1.769 → 1.687 | -4.6% | 4.330 → 4.247 | [-0.408, +0.141] | 7.671 → 9.882 | +28.8% | [+0.051, +6.660] | 1.492 → 1.409 |
| `env_script` | 4.473 → 3.980 | -11.0% | 8.455 → 7.706 | [-1.278, -0.428] | 14.085 → 14.724 | +4.5% | [-3.532, +2.217] | 2.799 → 2.335 |
| `env_state` | 4.622 → 4.609 | -0.3% | 9.354 → 9.136 | [-0.837, +0.529] | 14.874 → 16.761 | +12.7% | [-2.226, +11.407] | 2.856 → 2.870 |
| `predicate` | 1.501 → 1.500 | -0.1% | 3.438 → 3.584 | [-0.154, +0.387] | 5.841 → 5.690 | -2.6% | [-0.876, +0.695] | 1.256 → 1.249 |
| `strict_query` | 1.627 → 1.641 | +0.9% | 3.898 → 3.796 | [-0.342, +0.131] | 6.736 → 6.188 | -8.1% | [-2.088, +0.415] | 1.381 → 1.399 |

## Experimental design

We used the current remote base `76317aa` and performance build
`1850e2d` for the main comparisons. This base includes 23 commits after the previous delivery
`4daac10`. The archived binaries for `4daac10` and `6643df1` from the
[preceding comparison](PERFORMANCE_TAILS_2026-12-25.md) ran again on
this host. We did not reuse historical timing samples. All four files
are Linux x86-64 release builds with all features, locked dependencies
and Rust 1.100.1. Their SHA-256 digests appear in the
[raw reports](performance/cycles_2026-12-26/).

The main comparisons contain **67,840 pairs**. Each pair runs two new processes
with the same workload. Every group of four consecutive pairs starts
each build first twice in randomized order. There are eight sequential
batches pinned to logical CPUs 3, 4, 0, 2, 0, 2, 3 and 4 on a shared
AMD EPYC 9V74 host. The second visit to each CPU reverses the order
of the main methods and their three workloads. The
[timing log](performance/cycles_2026-12-26/timing.txt) lists UTC times,
CPU assignments and Linux quota counters. Both quota counters stayed constant across all 80 readings.
No measured launch was discarded.

- **Rotating** uses `from-ndjson --strict | math sum ms` with four
  field orders, optional keys and separator spacing changes. Two
  layouts include an earlier `ms` that must be ignored.
- **Dynamic** runs the same query on compact records with changing
  service names, regions, durations and status codes.
- **Full output** runs `mapfile -t rows || exit 1; printf '%s\n' "${rows[@]}"`
  on lines with tabs, spaces and backslashes. All output goes to an
  ordinary file. Each process must exit successfully, emit no
  diagnostics and match the expected output digest. Generation and
  digest verification are outside the timer. Writing is timed.
  The test does not measure terminal display or durable sync.

All pipelines have two warmups per binary and workload in each batch.
A blocking wait in a new session uses a separate 120-second alarm.
Direct and GNU time runs use the workspace's overlay filesystem.
The extra tmpfs series puts input and output under `/dev/shm` and
keeps executables on disk. GNU time adds a process and records peak
RSS. The two direct methods record differences in cumulative child
resource counters. A cumulative high-water mark cannot provide peak
RSS by subtraction. The three methods are analyzed separately.
Scheduling, CPU placement and storage costs can all influence the
tail. These observations alone cannot distinguish their effects.

Medians pool individual samples. P95 and P99 use nearest ranks. We
resample contiguous nonoverlapping blocks within each file, keeping
the old and new measurements paired. Intervals use the 2.5th and 97.5th
percentiles of 2,000 draws with seed 811934. Blocks contain four pairs
for pipelines and 40 for startup unless specified. Intervals are per
comparison on this machine, without adjustment for multiple testing.

## Correctness and compatibility

Both locked Rust suites passed with a Linux child subreaper. With all
features 2,601 tests passed and 8 were ignored. The core build passed
2,489 with 4 ignored. Formatting, Clippy with warnings denied in both
configurations, rustdoc with warnings denied, ShellCheck and 21 Python
timing tests passed. Mock installer and remote tests passed 132 and
97 assertions respectively.

| Area | Checks |
|---|---|
| [Numerical projections](../scripts/check_numeric_rows.py) | 1,296 fixed and 1,296 shuffled inputs matched. An extra 540 pairs covered 2–9 and 17 layouts, four 64 KiB boundaries, duplicate keys, malformed input, mixed types and records exceeding the window. Independent counts, sums and strict error lines agreed. |
| [Stream startup](../scripts/check_stream_startup.py) | 524 data cases and 45 signal or output failures matched the stateful shell and previous binary. |
| [Value pipelines](../scripts/check_value_pipelines.py) | 5,950 CLI runs, 16,500 group means, 350 mixed averages and medians, and 2,048 grouped and adjacent sums and means passed. Also checked 1.1 million rows per format under 96 MiB and a 1,048,577-row rank window under 64 MiB. |
| [Array input](../scripts/check_mapfile.py) | 10,716 Bash cases matched. Another 588 combinations of input, skipping, limits and editing matched, as did 1,152 combinations of ASCII delimiters and output bytes. |
| [Startup](../scripts/check_literal_startup.py) | 4,473 cases matched `76317aa`. Another 5,000 randomized combinations covered quoting, Unicode, malformed environment values, argument lists and startup options. Eleven edge cases checked duplicate environment names and startup warnings. |
| [printf](../scripts/check_printf.py) | Against Bash 5.3.15, the baseline matched 484 of 500 existing cases and 638 of 867 expanded cases. All 500 existing and 367 additional cases now match Bash 5.3.15 by default and Bash 5.2.37 with `--printf-compat 5.2`. The audit checks output bytes, status and whether diagnostics were present. A further 16,384 randomized comparisons covered both versions and C and UTF-8 locales. |
| [exec](../scripts/check_exec_failures.py) and [signals](../scripts/check_background_signals.py) | Each Bash reference matched 250 process replacement cases and 59 signal cases. The 5.2 exec comparison selected `--exec-compat 5.2`. |
| Shell behavior | 60 Bash 5.2 contract cases, 1,288 startup option cases, 34,752 list expansions, 1,120 source lookups and 52,200 field reads per input mode passed. The 5.2 overflow fixture explicitly selects 5.2 behavior. |

The wider Bash probes matched 1,267/1,269 with normal dispositions and
1,266/1,269 with inherited ignores. The intentional differences concern
typed `let` and object literals. The inherited run also differed on
`SECONDS`, a timing-sensitive probe that varies in Bash itself.

At the 256 MiB text and 8,388,608 record limits, full output digests
matched. Each over-limit run kept the accepted prefix and failed as
expected. In a single boundary run with 8,388,608 empty records the
per-process peak fell from 47,664 to 15,124 KiB. This single run is
separate from the paired measurements.

A slow reader received 455,005 bytes with either newline or NUL output.
On a full nonblocking pipe the newline prefix was identical. With NUL
output the accepted prefix increased from 65,534 to 65,536 bytes.
Both versions returned status 1 and the same diagnostic. The block
boundaries can change how many bytes arrive before an output failure.
Tests also covered SIGINT, SIGTERM, SIGPIPE, closed descriptors and
`/dev/full`. A help write failure there now returns 1 instead of 101.

## Reproduce

Use separate worktrees at `76317aa`, `1850e2d`, `4daac10` and `6643df1`.
Build each with `cargo build --locked --release --all-features` and
copy the resulting files to separate paths. From the current repository
root run the following commands with Python 3.12, Linux, a writable
`/dev/shm` tmpfs, four permitted CPU IDs and a fresh output directory.
Set `GNU_TIME` if GNU time is outside `/usr/bin/time`. Set `TMPDIR` to a
writable disk directory for the main measurements.

```bash
d=docs/performance/cycles_2026-12-26
bash "$d/run.sh" /path/to/76317aa /path/to/1850e2d /path/to/4daac10 /path/to/6643df1 3 4 0 2 results
```

To summarize the archived data, use the following commands. For a new
run set `d=results`. The per-batch P99 and peak memory tables also use
the `ms` and `peak_rss_kib` arrays from the same files.

```bash
d=docs/performance/cycles_2026-12-26
for name in direct wrapped tmpfs same prior pretrim large controls; do
  python3 scripts/summarize_pipelines.py "$d/$name"-*.json
done
for name in direct wrapped; do
  python3 scripts/summarize_pipelines.py --block-size 16 "$d/$name"-*.json
done
for name in simple literal_script strict_script quoted_script short_script quoted_fields env_script env_state predicate strict_query; do
  python3 scripts/summarize_startup.py --case "$name" "$d"/startup-*.json
done
```

To repeat the packaged binary check, build `6fd9a7d` with the same Cargo
flags. Run the first two lines below with a fresh output directory.
To analyze those new runs replace the third line with `d=delivery`.

```bash
d=docs/performance/cycles_2026-12-26
bash "$d/delivery.sh" /path/to/76317aa /path/to/6fd9a7d 0 2 4 3 delivery
d=docs/performance/cycles_2026-12-26/delivery
for name in direct blocking tmpfs; do
  python3 scripts/summarize_pipelines.py "$d/$name"-*.json
done
for name in literal_script quoted_fields env_script env_state; do
  python3 scripts/summarize_startup.py --case "$name" "$d"/startup-*.json
done
```
