# Dynamic NDJSON, rotating keys, array output and startup

> This report measures the first candidate. The [follow-up](PERFORMANCE_PREFIXES_2026-12-25.md) covers the final scanner and randomized pipeline order.

Dynamic NDJSON still has a tail regression in the observed results. All
four main batches had a lower median and a higher P99. The [independent
repeat](#independent-repeat-and-same-binary-control) also showed a
higher P99. Pooling all 2,400 pairs reduced the median from 20.12 to
19.73 ms and P95 from 30.14 to 29.38 ms. P99 rose from 79.90 to
119.49 ms. Its change interval spans −17.98 to +84.71 ms. The magnitude
is uncertain and the original P99 goal remains open. The child CPU
P99 rose too, from 69.96 to 93.62 ms.

Across all four primary batches, loading and printing an array of
300,000 lines improved at the median, P95 and P99. Pooled P99 fell
75.2% from 767.14 to 190.10 ms. The 95% interval for the change is
−644.47 to −296.74 ms. Median peak memory fell from 38.5 to 22.4 MiB.
The loading control changed little. It still showed occasional slow
runs, with P99 up from 89.65 to 98.08 ms.

The [previous regression](PERFORMANCE_TAIL_2026-12-25.md) in median
time with rotating fields reversed in both formats. Median time fell
18.0% for JSON and 22.8% for NDJSON. A direct comparison with the older
`646a72c` also showed lower medians, by 10.8% and 16.4%. With shuffled layouts the
NDJSON median fell 0.5% compared with `56c903c`.
The NDJSON rotation P95 fell from 50.22 to 35.27 ms, with its interval
entirely below zero. JSON rotation P99 rose from 110.94 to 198.70 ms.
Three new runs and no old runs exceeded 200 ms. The JSON P95 and P99
intervals both include zero.

The median improved in six of seven secondary controls. Filtering
spaced NDJSON took 3.7% longer at the median. None of the seven P95
or P99 intervals excludes zero.

Simple startup P99 fell 10.5% to 6.289 ms over 9,600 pairs. P99 for
the short arithmetic script rose 5.1% to 5.437 ms. The script file
with a single literal command was 4.7% slower at P99 across 4,000
pairs. None of these combined P99 intervals rules out zero change.

## What changed

- The NDJSON reader appends only bytes returned by the operating system.
  It reuses spare capacity, including after short reads. A named NDJSON
  file now uses a larger buffer and can process its first full row in
  place. A numeric batch resolves its accumulator once per buffer, still
  checking for interruption between records. The standard input benchmark
  reads a regular file. It does not measure a producer sending short reads.
- After a key mismatch, the JSON scanner can learn up to eight positions
  in a cycle, each with up to eight keys. It tries a single prediction
  per row. A match requires valid keys, separators, values and a closing
  brace. A miss goes through field parsing, and repeated misses exhaust
  the fixed budget. Repeated prefixes may prevent the scanner from
  learning a cycle. This affects speed only.
- The array output path reads existing indexed elements in order and
  batches writes for ordinary `%s` formats. It avoids allocating a new
  list of strings. Stateful formatting, extra expansion and explicit
  shell redirection retain the general path. Large writes can change
  when a pipe reader first sees bytes or how many bytes precede a write
  error. The benchmark uses a regular file opened by the parent.
- For a fresh CLI process, a single plain builtin such as `true` with
  an optional trailing newline or semicolon can skip parsing a syntax
  tree. The entire input must qualify before dispatch. More complex
  commands still use the parser.

## Method

Arrows compare `56c903c` with `a000b2d`, the first release candidate in
this evaluation. Both were built with Rust 1.100.1 and locked dependencies,
all features and the release profile. The earlier release control is
`646a72c`. The two reference digests match the
[previous measurements](performance/tail_2026-12-25/launch-3.json).
The [raw samples](performance/layouts_2026-12-25/) include the binary
digests. [Batch times](performance/layouts_2026-12-25/timing.txt) are
in UTC with cumulative cgroup throttling counters.

This Linux x86-64 VM reported AMD EPYC 9V74, Python 3.12.14 and a quota
of four CPUs. Four consecutive batches ran on logical CPUs 3, 4, 4 and
3. In the last two batches the primary and layout groups switched order
and the cases within each of those groups ran in reverse order. Each
round alternated the build that ran first. Each timed run started a new
process with warm file caches and verified output. No samples were
discarded. Wall time includes launching and waiting for the process.
Pipeline times also include GNU time. CPU time sums child user and system
time. Peak memory is the median of GNU time's maximum resident set sizes.

P50 is the pooled median. P95 and P99 use nearest ranks. Each interval
estimates the change in milliseconds, new minus old. The paired block
bootstrap resamples consecutive nonoverlapping blocks within each file,
keeping both builds together. It uses 2,000 draws, seed 811934 and blocks
of four rounds for pipelines or 40 for startup. Intervals spanning zero
leave the direction uncertain. Each interval covers one comparison on
a shared host, without adjustment for multiple comparisons.

## Dynamic fields, array output and changing layouts

Every query reads 300,000 rows after two warmups per build. The dynamic
sum reads every `ms` value. Service and region change on each row, and
status changes twice per five rows. The rotating workload varies key
order, spaces around punctuation and optional fields. Two of the four
records contain an earlier `ms` value that must be ignored. The shuffled
case permutes each four-row group with seed 83022. It preserves the same
mix and expected sum. The array test loads and prints all 300,000 lines,
including leading and trailing spaces, tabs and backslashes.

Dynamic NDJSON combines 160 primary and 140 additional pairs per batch.
Its pooled P99 is the 13th slowest sample per build. Array output has
160 pairs per batch, so its P99 is the seventh slowest. Layout P99 is
the fourth slowest observation, making P95 more informative there.

| Workload | Pairs | Median ms | Change | P95 ms | 95% interval for ΔP95 ms | P99 ms | 95% interval for ΔP99 ms | Median CPU ms | CPU P99 ms | Median peak MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `ndjson_dynamic_sum` | 1200 | 20.44 → 19.90 | -2.6% | 32.38 → 32.10 | [-3.12, +5.97] | 122.47 → 162.79 | [-20.42, +119.81] | 19.09 → 18.57 | 95.90 → 115.80 | 7.4 → 7.1 |
| `mapfile_lines` | 640 | 54.49 → 36.12 | -33.7% | 113.66 → 59.87 | [-131.00, -34.16] | 767.14 → 190.10 | [-644.47, -296.74] | 52.98 → 34.70 | 660.31 → 182.13 | 38.5 → 22.4 |
| `json_changing_layout_sum` | 320 | 39.37 → 32.27 | -18.0% | 59.60 → 47.63 | [-29.73, +0.69] | 110.94 → 198.70 | [-54.75, +427.94] | 38.17 → 30.90 | 89.83 → 116.10 | 24.1 → 24.1 |
| `ndjson_changing_layout_sum` | 320 | 29.70 → 22.93 | -22.8% | 50.22 → 35.27 | [-27.10, -7.26] | 81.04 → 54.55 | [-80.89, +0.86] | 28.24 → 21.57 | 68.77 → 53.11 | 7.4 → 7.1 |
| `json_dynamic_sum` | 320 | 27.50 → 27.35 | -0.5% | 36.74 → 35.03 | [-3.80, +1.24] | 47.09 → 48.56 | [-9.95, +25.16] | 26.12 → 26.27 | 43.57 → 37.38 | 22.3 → 22.4 |
| `ndjson_irregular_layout_sum` | 320 | 32.72 → 32.56 | -0.5% | 45.28 → 45.05 | [-8.91, +6.71] | 92.15 → 61.15 | [-98.34, +37.96] | 31.43 → 31.30 | 90.79 → 54.39 | 7.4 → 7.1 |

## Controls

These tests use 40 pairs per batch. The named NDJSON file supplies the
same input to the same sum through a filename operand. The array loading
control prints just the length and first and last elements. P99 here
is the second slowest observation.

| Workload | Pairs | Median ms | Change | P95 ms | 95% interval for ΔP95 ms | P99 ms | 95% interval for ΔP99 ms | Median CPU ms | CPU P99 ms | Median peak MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `ndjson_stream_sum` | 160 | 13.42 → 12.85 | -4.2% | 19.40 → 18.34 | [-3.99, +1.40] | 35.16 → 57.94 | [-27.97, +93.10] | 12.16 → 11.49 | 22.04 → 19.24 | 7.4 → 7.2 |
| `ndjson_varying_tag_sum` | 160 | 16.06 → 15.24 | -5.1% | 18.50 → 19.61 | [-0.25, +1.97] | 21.79 → 25.38 | [-3.48, +6.83] | 14.66 → 13.86 | 20.08 → 24.02 | 7.4 → 7.1 |
| `ndjson_dynamic_file_sum` | 160 | 20.97 → 19.85 | -5.3% | 27.81 → 25.53 | [-4.81, +5.56] | 33.36 → 37.00 | [-7.35, +21.22] | 19.85 → 18.47 | 31.99 → 34.06 | 7.3 → 7.1 |
| `json_cross_sum` | 160 | 33.77 → 33.49 | -0.8% | 42.29 → 43.79 | [-5.58, +4.88] | 67.03 → 65.19 | [-28.56, +20.00] | 32.39 → 32.17 | 47.05 → 53.64 | 22.7 → 22.7 |
| `json_spaced_sum` | 160 | 38.13 → 37.79 | -0.9% | 48.37 → 50.25 | [-11.20, +7.61] | 78.97 → 79.81 | [-97.73, +36.67] | 36.75 → 36.40 | 60.38 → 55.72 | 26.5 → 26.5 |
| `ndjson_spaced_sum` | 160 | 34.32 → 35.57 | +3.7% | 49.21 → 47.48 | [-12.12, +3.89] | 86.62 → 80.83 | [-32.64, +29.93] | 32.98 → 34.22 | 84.99 → 69.17 | 7.3 → 7.2 |
| `mapfile_load` | 160 | 29.94 → 29.48 | -1.5% | 39.97 → 39.54 | [-10.16, +25.80] | 89.65 → 98.08 | [-145.28, +58.20] | 28.62 → 28.06 | 57.44 → 62.25 | 22.7 → 22.4 |

## Comparison with the earlier release

These 128 pairs per workload use `646a72c` as the baseline to check
whether the median has recovered relative to the build preceding the
regression. Each of the last two batches contributed 64 pairs. P99
is the second slowest observation. The small sample limits conclusions
about rare delays.

| Workload | Pairs | Median ms | Change | P95 ms | 95% interval for ΔP95 ms | P99 ms | 95% interval for ΔP99 ms | Median CPU ms | CPU P99 ms | Median peak MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `ndjson_dynamic_sum` | 128 | 27.68 → 22.07 | -20.2% | 46.23 → 37.69 | [-14.98, +2.41] | 59.53 → 143.34 | [-19.24, +169.48] | 26.33 → 20.65 | 58.05 → 66.54 | 7.4 → 7.1 |
| `mapfile_lines` | 128 | 55.40 → 35.28 | -36.3% | 158.11 → 63.12 | [-593.13, +146.31] | 727.46 → 381.86 | [-662.96, +171.79] | 54.23 → 33.75 | 666.78 → 332.58 | 38.3 → 22.4 |
| `json_changing_layout_sum` | 128 | 33.42 → 29.81 | -10.8% | 48.54 → 43.67 | [-11.00, +131.21] | 129.72 → 214.93 | [-107.82, +165.11] | 32.14 → 28.47 | 109.39 → 181.03 | 24.2 → 24.1 |
| `ndjson_changing_layout_sum` | 128 | 27.20 → 22.73 | -16.4% | 41.16 → 42.91 | [-6.47, +58.30] | 45.39 → 172.34 | [-0.30, +144.46] | 25.76 → 21.47 | 44.34 → 116.02 | 7.4 → 7.1 |

## Startup

Each batch starts with six warmups per case and build. Python blocks
until exit, with a deadline for the batch. The main workloads run
`true` and a script that assigns, doubles and checks an integer. The
remaining cases ran in the first two batches. The last one verifies
4,096 arguments with NUL framing, including empty strings and newlines.

| Workload | Pairs | Median ms | P95 ms | P99 ms | P99 change | 95% interval for ΔP99 ms | CPU median ms | CPU P99 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `simple` | 6400 | 1.283 → 1.284 | 3.045 → 2.959 | 7.028 → 5.936 | -15.5% | [-1.881, +0.291] | 1.085 → 1.087 | 4.723 → 4.233 |
| `short_script` | 6400 | 1.418 → 1.434 | 3.022 → 3.318 | 5.622 → 6.016 | +7.0% | [-0.100, +1.158] | 1.217 → 1.234 | 4.185 → 4.874 |
| `terminated_builtin` | 800 | 1.211 → 1.211 | 2.262 → 2.243 | 3.769 → 3.367 | -10.6% | [-1.039, -0.063] | 1.029 → 1.025 | 3.418 → 3.052 |
| `literal_script` | 800 | 1.262 → 1.270 | 2.053 → 2.300 | 2.980 → 3.889 | +30.5% | [+0.337, +1.437] | 1.071 → 1.087 | 2.705 → 3.372 |
| `literal_printf` | 800 | 1.302 → 1.343 | 3.231 → 3.048 | 7.866 → 6.295 | -20.0% | [-3.409, +3.464] | 1.103 → 1.133 | 4.066 → 4.231 |
| `positional_printf` | 800 | 1.366 → 1.373 | 3.375 → 3.448 | 4.895 → 4.684 | -4.3% | [-1.148, +0.892] | 1.162 → 1.158 | 3.367 → 3.610 |
| `many_positionals` | 800 | 2.637 → 2.650 | 5.157 → 5.189 | 7.730 → 8.755 | +13.3% | [-1.103, +1.857] | 2.136 → 2.180 | 6.371 → 6.768 |

## Batch variation

All times are in milliseconds. The second table counts observations
above fixed thresholds. The final column counts pairs where both builds
exceeded 100 ms. These counts describe the slow observations and do not
identify their cause.

In the main dynamic test, 18 old and 25 new samples took more than
100 ms. Both builds crossed this threshold in the same pair 11 times.
The cgroup throttling counters were constant during all four batches.
This does not rule out contention elsewhere on the host.

| Workload | Rank | Batch 1 · CPU 3 | Batch 2 · CPU 4 | Batch 3 · CPU 4 | Batch 4 · CPU 3 |
|---|---:|---:|---:|---:|---:|
| `ndjson_dynamic_sum` | P50 | 20.73 → 19.93 | 20.52 → 19.83 | 19.70 → 19.51 | 20.80 → 20.23 |
| `ndjson_dynamic_sum` | P95 | 32.38 → 32.65 | 32.58 → 30.47 | 29.36 → 31.97 | 33.49 → 33.48 |
| `ndjson_dynamic_sum` | P99 | 140.28 → 185.16 | 102.22 → 119.49 | 52.90 → 159.70 | 115.00 → 199.70 |
| `mapfile_lines` | P50 | 58.24 → 38.59 | 53.82 → 35.83 | 50.51 → 33.12 | 53.37 → 35.59 |
| `mapfile_lines` | P95 | 578.88 → 61.56 | 131.60 → 58.71 | 87.93 → 65.20 | 99.05 → 55.86 |
| `mapfile_lines` | P99 | 804.98 → 136.88 | 778.97 → 190.10 | 464.06 → 302.95 | 654.98 → 343.05 |
| `json_changing_layout_sum` | P50 | 39.95 → 33.34 | 38.53 → 30.98 | 39.34 → 32.24 | 39.37 → 31.55 |
| `json_changing_layout_sum` | P95 | 57.27 → 43.21 | 53.34 → 47.89 | 68.73 → 46.07 | 74.12 → 54.72 |
| `ndjson_changing_layout_sum` | P50 | 31.83 → 24.11 | 30.96 → 24.26 | 28.34 → 22.03 | 28.76 → 22.42 |
| `ndjson_changing_layout_sum` | P95 | 58.06 → 41.70 | 62.08 → 40.05 | 33.50 → 25.76 | 43.33 → 32.72 |
| `ndjson_irregular_layout_sum` | P50 | 33.51 → 33.64 | 34.28 → 33.71 | 31.26 → 31.11 | 32.12 → 31.94 |
| `ndjson_irregular_layout_sum` | P95 | 44.85 → 46.01 | 65.70 → 47.67 | 40.60 → 39.26 | 41.05 → 44.79 |
| `simple` | P99 | 8.351 → 9.260 | 4.581 → 3.922 | 7.547 → 7.005 | 6.872 → 5.681 |
| `short_script` | P99 | 7.196 → 7.705 | 4.692 → 5.283 | 4.638 → 5.381 | 4.671 → 5.302 |

| Workload | Pairs | >100 ms | >200 ms | >400 ms | Worst ms | Both >100 ms in same round |
|---|---:|---:|---:|---:|---:|---:|
| `ndjson_dynamic_sum` | 1200 | 18 → 25 | 3 → 10 | 0 → 2 | 358.55 → 541.84 | 11 |
| `mapfile_lines` | 640 | 38 → 14 | 23 → 6 | 18 → 1 | 937.38 → 501.06 | 8 |
| `json_changing_layout_sum` | 320 | 4 → 4 | 0 → 3 | 0 → 2 | 144.88 → 697.78 | 1 |
| `ndjson_changing_layout_sum` | 320 | 3 → 0 | 1 → 0 | 0 → 0 | 239.06 → 81.18 | 0 |

## Independent repeat and same-binary control

The first two batches showed large changes in dynamic NDJSON P99 as
more pairs arrived. A separate [follow-up](performance/layouts_2026-12-25/recheck/)
on CPUs 0 and 2 adds 600 old/new pairs per CPU, with the same command,
input size and warmup policy. It also runs 300 pairs on each CPU with
the **new binary in both slots**. This timing control runs before the
repeat on CPU 0 and after it on CPU 2. Its rows are excluded from all
version comparisons. The combined comparison includes all 2,400 distinct
old/new pairs. The same-binary difference is a measure of sampling variability
for one run. It cannot be subtracted as a correction.

### Two additional CPUs

| Workload | Pairs | Median ms | Change | P95 ms | 95% interval for ΔP95 ms | P99 ms | 95% interval for ΔP99 ms | Median CPU ms | CPU P99 ms | Median peak MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `ndjson_dynamic_sum` | 1200 | 19.86 → 19.56 | -1.5% | 27.37 → 27.93 | [-0.91, +1.65] | 42.07 → 58.66 | [-8.49, +37.22] | 18.54 → 18.23 | 38.24 → 45.20 | 7.4 → 7.1 |

### All four CPUs

| Workload | Pairs | Median ms | Change | P95 ms | 95% interval for ΔP95 ms | P99 ms | 95% interval for ΔP99 ms | Median CPU ms | CPU P99 ms | Median peak MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `ndjson_dynamic_sum` | 2400 | 20.12 → 19.73 | -1.9% | 30.14 → 29.38 | [-2.41, +1.14] | 79.90 → 119.49 | [-17.98, +84.71] | 18.80 → 18.43 | 69.96 → 93.62 | 7.4 → 7.1 |

### Same binary in both slots

| Workload | Pairs | Median ms | Change | P95 ms | 95% interval for ΔP95 ms | P99 ms | 95% interval for ΔP99 ms | Median CPU ms | CPU P99 ms | Median peak MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `ndjson_dynamic_sum` | 600 | 20.63 → 20.67 | +0.2% | 30.90 → 31.10 | [-2.19, +3.05] | 49.82 → 74.08 | [-9.29, +183.08] | 19.27 → 19.36 | 43.91 → 58.90 | 7.1 → 7.1 |

### Startup repeat and pooled results

Two of the 800-pair startup controls had P99 intervals excluding zero,
in opposite directions. The repeat includes these two workloads as well
as the two primary launch cases. All four repeats have 3,200 pairs per
case. Because these two extra controls were selected after looking at
the first results, read the independent repeat separately.

| Workload | Pairs | Median ms | P95 ms | P99 ms | P99 change | 95% interval for ΔP99 ms | CPU median ms | CPU P99 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `simple` repeat | 3200 | 1.285 → 1.286 | 3.075 → 3.169 | 6.998 → 6.811 | -2.7% | [-2.707, +0.939] | 1.088 → 1.085 | 4.460 → 4.083 |
| `simple` total | 9600 | 1.283 → 1.285 | 3.048 → 3.009 | 7.028 → 6.289 | -10.5% | [-1.673, +0.137] | 1.087 → 1.086 | 4.644 → 4.192 |
| `short_script` repeat | 3200 | 1.535 → 1.544 | 2.968 → 2.769 | 4.263 → 4.035 | -5.4% | [-0.979, +0.230] | 1.318 → 1.331 | 3.611 → 3.607 |
| `short_script` total | 9600 | 1.457 → 1.474 | 3.007 → 3.079 | 5.176 → 5.437 | +5.1% | [-0.219, +0.800] | 1.252 → 1.267 | 3.870 → 4.326 |
| `literal_script` repeat | 3200 | 1.432 → 1.435 | 2.741 → 2.810 | 4.535 → 5.110 | +12.7% | [-0.261, +1.138] | 1.204 → 1.218 | 3.681 → 4.089 |
| `literal_script` total | 4000 | 1.392 → 1.405 | 2.519 → 2.726 | 4.388 → 4.595 | +4.7% | [-0.193, +1.006] | 1.177 → 1.191 | 3.520 → 3.875 |
| `terminated_builtin` repeat | 3200 | 1.325 → 1.335 | 3.059 → 3.079 | 5.253 → 5.346 | +1.8% | [-0.955, +1.680] | 1.113 → 1.122 | 4.152 → 3.942 |
| `terminated_builtin` total | 4000 | 1.298 → 1.303 | 2.962 → 2.895 | 4.824 → 4.896 | +1.5% | [-0.575, +0.980] | 1.094 → 1.100 | 4.028 → 3.647 |

## Interactive editing

The last two batches ran 40 pairs each in fresh 80×32 PTYs. Timing
runs from the first input to the next prompt, including submission
with carriage return and execution of `printf`. The history case
searches 10,000 entries. The mixed case edits a pasted line with cursor
keys. P99 equals the maximum for these 80 observations per build.

| Editor | Median ms | P95 ms | P99 ms |
|---|---:|---:|---:|
| `history` | 7.29 → 7.02 | 11.94 → 14.41 | 29.46 → 20.83 |
| `mixed` | 7.76 → 7.29 | 13.40 → 12.09 | 20.79 → 13.28 |

## Correctness and compatibility

- Rust tests passed with all features (2,469 passed, eight ignored) and
  without default features (2,358 passed, four ignored). Both Clippy runs
  denied warnings. Rustfmt, rustdoc with warnings denied and seven Python
  statistics tests passed.
- Bash 5.2.37 matched all 47 stable fixtures in the release and core
  checks. Separate release comparisons matched 1,288 startup invocations,
  10,716 `mapfile` cases, 34,752 list expansions and 52,200 `read` cases
  each for regular files and pipes. Another 1,458 comparisons using
  command arguments, scripts and standard input matched `56c903c`.
- The extended corpus matched 1,267 of 1,269 probes in the foreground
  and again when inheriting ignored INT and QUIT. The remaining two
  probes exercise typed `let` and JSON object syntax. The `SECONDS`
  probe matched this time. It is sensitive to crossing a clock boundary.
  The [signal tests](../tests/inherited_signal_tests.rs) explicitly set
  the child's entry dispositions.
- The previous eight unexpected differences with ignored INT and QUIT
  disappeared. Two separate limitations remain. Ignoring XFSZ as well
  adds six unexpected differences in trap listings. When Jsh itself
  launches a background command without job control, six of ten extra
  checks differed from Bash. With Bash as the launching shell all ten
  matched. For example, compare `bash --norc -c 'bash --norc -c "trap -p INT QUIT" & wait'`
  with `jsh --norc -c 'bash --norc -c "trap -p INT QUIT" & wait'`.
- The optional [printf comparison](../scripts/check_printf.py) still
  matches 197 of 206 cases. Five involve binary width or precision
  operands, two involve local assignments hiding `%n` targets, one
  truncates a UTF-8 character in `printf -v` and one exercises `%c`,
  which writes a whole character in Jsh.
- The [pipeline check](../scripts/check_value_pipelines.py) verified
  5,950 CLI runs, 16,500 group means, 350 mixed averages and medians
  and 2,048 exact mixed sums and means. It processed 1.1 million rows
  per format under 96 MiB and a 1,048,577-row rank window under 64 MiB.
  A further 376 comparisons with the preceding build covered numeric
  scans, partial records, malformed input, interruption, overflow and
  the 64 MiB standard input boundary.
- Fourteen PTY checks exercised `Alt+\`, undo, redo and multiline
  text in Emacs and Vi insert modes. This command deletes adjacent
  spaces and tabs without joining lines.

## Reproduction

Use this checkout for the scripts. Supply release executables built
with `cargo build --release --locked --all-features` from the three
revisions in separate worktrees. The argument order for the main test
is previous, new, earlier. Linux requires Python 3.12, `taskset` and
GNU time. Set `GNU_TIME` to its path if it differs from `/usr/bin/time`.
Choose allowed CPU IDs and fresh output directories.

```bash
d=docs/performance/layouts_2026-12-25
bash "$d/run.sh" /path/to/56c903c /path/to/a000b2d /path/to/646a72c 3 4 results
bash "$d/recheck.sh" /path/to/56c903c /path/to/a000b2d 0 2 results/recheck
```

Recompute from the checked-in samples in Bash. Set `d=results` to use a
local run. Entries in `same-*.json` deliberately use two identical
executables. Keep them separate from version comparisons.

```bash
d=docs/performance/layouts_2026-12-25
p=("$d"/{primary-1,dynamic-1,primary-2,dynamic-2,primary-3,dynamic-3,primary-4,dynamic-4}.json)
python3 scripts/summarize_pipelines.py --case ndjson_dynamic_sum "${p[@]}"
python3 scripts/summarize_pipelines.py --case ndjson_dynamic_sum "${p[@]}" "$d"/recheck/repeat-*.json
python3 scripts/summarize_pipelines.py --case mapfile_lines "$d"/primary-*.json
for group in layouts controls earlier recheck/repeat recheck/same; do
  python3 scripts/summarize_pipelines.py "$d"/"$group"-*.json
done
for name in simple short_script; do
  python3 scripts/summarize_startup.py --case "$name" "$d"/launch-*.json
  python3 scripts/summarize_startup.py --case "$name" "$d"/recheck/launch-*.json
  python3 scripts/summarize_startup.py --case "$name" "$d"/launch-*.json "$d"/recheck/launch-*.json
done
for name in literal_script terminated_builtin; do
  python3 scripts/summarize_startup.py --case "$name" "$d"/recheck/launch-*.json
  python3 scripts/summarize_startup.py --case "$name" "$d"/commands-*.json "$d"/recheck/launch-*.json
done
for name in terminated_builtin literal_script literal_printf positional_printf many_positionals; do
  python3 scripts/summarize_startup.py --case "$name" "$d"/commands-*.json
done
```
