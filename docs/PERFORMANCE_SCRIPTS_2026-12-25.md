# Single-command startup and changing numeric records · 2026-12-25

The primary comparison and follow-up contain 80,880 measured pairs.
Dynamic NDJSON P99 fell 31.1%, with a lower P99 on each of four CPUs.
Startup results varied more. Across 20,000 pairs, the median time for
a one-command file fell 5.6% and its P99 fell 2.9%. The latter change
remains uncertain. The same executable under two labels produced a
12.6% difference at P99 in a separate 4,800-pair control.

The median for shuffled fields rose 9.2%. Full array output also
remained variable. Across 800 pairs its median rose 0.3%, P95 rose
11.9% and P99 rose 21.6%. The data below include every observation,
the order of launches and estimates for each run separately.

## What changed

The [previous test](PERFORMANCE_PREFIXES_2026-12-25.md) observed higher
P99 for a one-command file. A leading shebang or quoted argument still
required constructing the full syntax tree. A new check recognizes an
entire literal invocation of `printf`, `echo`, `true`, `false` or `:`.
Stateful formats, mixed word parts, expansions, redirects and extra
commands retain the parser and its error handling.

When several fields vary but key order repeats, short flat JSON and
NDJSON records can now use two learned sets of byte ranges. Keys and
delimiters match exactly. Other ranges admit digits and safe runs of
ASCII text, preserving signs, leading-zero rules, UTF-8 and the last
duplicate. A selected integer has at most 18 digits. Each prediction
requires 96 available bytes. The caller checks the record terminator
before committing the value. A miss restarts field validation. A budget
limits learning to four attempts initially and one more per 32 hits,
with a fixed cap. Changing layouts can still use the previous sequence
predictor.

## Measurement

Arrows compare `850b38d` with the release built from `61c0b39` unless
otherwise indicated. All binaries used Rust 1.100.1 with all features,
locked dependencies and release optimization. The
[raw observations](performance/scripts_2026-12-25/) retain the binary
SHA-256 digests. A [batch log](performance/scripts_2026-12-25/timing.txt)
tracks UTC start times and cgroup throttling counters. The Linux x86-64
VM reported AMD EPYC 9V74, a four-CPU quota and Python 3.12.14.
Batches ran on logical CPUs 3, 4, 0 and 2 in order.

The case name and batch seed determine the order of launches
(4401 through 4404). The first build is randomized with two starts per
build in each nonoverlapping block of four pairs. The two script-file
comparisons share the same order for the first 1,200 pairs of each
batch and have separate observations. Warmups alternate and are
excluded. The files record the actual first build in `first_build`.

Each observation starts a fresh process on warm file caches, and every
run checks output. All timed observations are retained. Times include
launch and exit. Pipeline times include GNU time, which also records peak
resident memory. CPU time sums child user and system time. Medians pool
the individual observations. P95 and P99 use nearest ranks.

Intervals estimate changes in milliseconds, new minus reference.
They cover wall time unless explicitly marked CPU. The paired bootstrap resamples consecutive nonoverlapping
blocks separately within each file, with both builds kept together. It
uses 2,000 draws, seed 811934, blocks of four rounds for pipelines and 40
for startup. An interval spanning zero leaves the direction uncertain.
These estimates apply to individual comparisons on a shared host,
without correction for testing multiple workloads. Results from the
previous study are excluded from the new estimates.

## Fresh process startup

The `literal_script` file contains a shebang and one `printf` with
a space-containing word and an empty argument. `simple` runs `-c true`.
The `short_script` command assigns a variable, doubles it and checks it.
Each receives 2,000 measured pairs per CPU. The other launch cases each
receive 400 per CPU. `many_positionals` verifies 4,096 arguments,
including empty values, newlines and multibyte text, with NUL framing.

Python starts each process directly after six warmups per build per case
and waits for it to exit without polling. The timer includes the launch
and wait. A batch deadline still guards hangs. The P99 estimates for the
first three workloads use the 81st slowest sample.

| Workload | Pairs | Median ms | P95 ms | 95% interval for ΔP95 ms | P99 ms | P99 change | 95% interval for ΔP99 ms | CPU median ms | CPU P99 ms | 95% interval for CPU ΔP99 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `literal_script` | 8000 | 1.327 → 1.253 | 2.440 → 2.362 | [-0.201, +0.034] | 4.260 → 4.307 | +1.1% | [-0.294, +0.417] | 1.130 → 1.058 | 3.358 → 3.358 | [-0.336, +0.249] |
| `simple` | 8000 | 1.216 → 1.205 | 2.380 → 2.397 | [-0.135, +0.120] | 4.122 → 4.146 | +0.6% | [-0.277, +0.417] | 1.030 → 1.019 | 3.230 → 3.331 | [-0.181, +0.348] |
| `short_script` | 8000 | 1.397 → 1.377 | 2.407 → 2.470 | [-0.030, +0.158] | 4.005 → 3.920 | -2.1% | [-0.709, +0.244] | 1.204 → 1.186 | 3.409 → 3.341 | [-0.397, +0.065] |
| `terminated_builtin` | 1600 | 1.262 → 1.255 | 2.262 → 2.289 | [-0.172, +0.184] | 3.525 → 4.016 | +13.9% | [-0.203, +0.920] | 1.079 → 1.064 | 2.909 → 2.983 | [-0.166, +0.449] |
| `literal_printf` | 1600 | 1.529 → 1.458 | 3.537 → 3.212 | [-0.590, +0.006] | 4.999 → 5.121 | +2.4% | [-0.756, +5.973] | 1.291 → 1.213 | 4.233 → 3.988 | [-0.739, +0.338] |
| `positional_printf` | 1600 | 1.454 → 1.456 | 3.274 → 3.127 | [-0.352, +0.041] | 5.694 → 4.823 | -15.3% | [-10.942, +0.027] | 1.232 → 1.226 | 4.513 → 4.089 | [-2.685, +0.194] |
| `many_positionals` | 1600 | 2.675 → 2.665 | 4.652 → 4.594 | [-0.406, +0.197] | 7.929 → 7.298 | -8.0% | [-2.649, +0.599] | 2.184 → 2.176 | 5.336 → 5.375 | [-0.706, +0.679] |

### Earlier baseline

This comparison uses `56c903c` (before the previous startup regression)
and `61c0b39` in the same batches. It has its own 4,800 pairs and is
excluded from the comparison with `850b38d`.

Compared with that earlier build, the file took 5.8% less time at the
median and 6.8% less at P99. The P99 interval includes zero. This is
insufficient evidence to conclude that the change has eliminated the
earlier tail regression across hosts.

| Workload | Pairs | Median ms | P95 ms | 95% interval for ΔP95 ms | P99 ms | P99 change | 95% interval for ΔP99 ms | CPU median ms | CPU P99 ms | 95% interval for CPU ΔP99 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `literal_script` | 4800 | 1.380 → 1.300 | 3.155 → 2.849 | [-0.484, -0.032] | 5.349 → 4.985 | -6.8% | [-0.944, +0.187] | 1.175 → 1.099 | 4.363 → 4.084 | [-0.628, +0.237] |

## Dynamic rows, rotating layouts and array output

Each pipeline reads 300,000 rows after two warmups per build. Dynamic
NDJSON reads a regular file on standard input. It sums every `ms` as
service, status and region change. Its P99 is the 21st slowest run per
build. The other three P99 values are the fourth slowest. Array output
checks every byte of 300,000 lines with spaces, tabs and backslashes.
The rotating records repeat four combinations of field order, spacing
and optional keys. Two include an earlier `ms` that must be ignored.

Dynamic NDJSON median, P95 and P99 fell in all four batches. The
pooled P99 change was −12.33 ms (95% interval −20.69 to −2.80 ms).
The median for rotating JSON fell 1.3%, while P95 rose in each batch
and P99 rose 20.8% overall. The intervals for both tails include zero.
For rotating NDJSON the corresponding P95 and P99 changes were −0.7%
and +1.7%.

| Workload | Pairs | Median ms | Change | P95 ms | 95% interval for ΔP95 ms | P99 ms | 95% interval for ΔP99 ms | Median CPU ms | CPU P99 ms | Median peak MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `ndjson_dynamic_sum` | 2000 | 17.68 → 12.87 | -27.2% | 26.18 → 18.66 | [-8.41, -6.33] | 39.65 → 27.32 | [-20.69, -2.80] | 16.38 → 11.57 | 32.31 → 24.52 | 7.0 → 7.3 |
| `mapfile_lines` | 320 | 34.75 → 34.17 | -1.7% | 52.26 → 54.08 | [-12.90, +40.32] | 137.84 → 275.15 | [-90.38, +221.44] | 33.35 → 32.83 | 134.68 → 238.15 | 22.3 → 22.3 |
| `json_changing_layout_sum` | 320 | 27.85 → 27.49 | -1.3% | 38.13 → 38.63 | [-3.30, +6.48] | 55.42 → 66.95 | [-33.05, +71.96] | 26.56 → 26.15 | 49.40 → 58.90 | 24.1 → 24.2 |
| `ndjson_changing_layout_sum` | 320 | 19.45 → 19.42 | -0.1% | 27.57 → 27.38 | [-3.77, +4.33] | 43.43 → 44.15 | [-20.24, +20.68] | 18.12 → 18.22 | 41.25 → 34.90 | 7.0 → 7.3 |

## Distribution by batch

Times are in milliseconds. The second table counts slow samples, with a
separate count of pairs where both builds took over 100 ms. No threshold
is used to filter results.

| Workload | Rank | Batch 1 · CPU 3 | Batch 2 · CPU 4 | Batch 3 · CPU 0 | Batch 4 · CPU 2 |
|---|---:|---:|---:|---:|---:|
| `ndjson_dynamic_sum` | P50 | 17.16 → 12.45 | 17.82 → 12.87 | 17.08 → 12.55 | 19.25 → 14.06 |
| `ndjson_dynamic_sum` | P95 | 24.65 → 17.66 | 25.57 → 17.27 | 21.24 → 16.30 | 28.39 → 21.65 |
| `ndjson_dynamic_sum` | P99 | 44.09 → 29.71 | 45.83 → 24.06 | 28.92 → 24.77 | 38.04 → 27.32 |
| `mapfile_lines` | P50 | 35.86 → 35.63 | 32.85 → 32.70 | 34.71 → 34.97 | 35.30 → 34.08 |
| `mapfile_lines` | P95 | 48.75 → 67.66 | 59.85 → 37.97 | 49.01 → 70.42 | 55.71 → 45.87 |
| `mapfile_lines` | P99 | 326.93 → 297.38 | 137.84 → 238.30 | 128.95 → 353.88 | 321.65 → 224.27 |
| `json_changing_layout_sum` | P50 | 26.88 → 26.45 | 26.95 → 26.62 | 29.09 → 29.11 | 29.53 → 28.77 |
| `json_changing_layout_sum` | P95 | 34.66 → 36.98 | 30.17 → 31.23 | 39.94 → 42.17 | 38.39 → 43.24 |
| `ndjson_changing_layout_sum` | P50 | 18.48 → 18.40 | 19.14 → 19.09 | 20.42 → 20.20 | 19.62 → 19.86 |
| `ndjson_changing_layout_sum` | P95 | 23.86 → 24.92 | 28.63 → 27.51 | 28.93 → 27.54 | 26.27 → 27.20 |
| `ndjson_irregular_layout_sum` | P50 | 29.81 → 32.40 | 30.36 → 33.13 | 31.50 → 34.02 | 34.37 → 39.24 |
| `ndjson_irregular_layout_sum` | P95 | 45.28 → 42.21 | 35.92 → 43.19 | 42.39 → 40.60 | 62.09 → 54.18 |
| `literal_script` | P99 | 3.717 → 3.666 | 4.877 → 5.662 | 4.239 → 3.581 | 3.553 → 3.607 |
| `simple` | P99 | 4.765 → 5.047 | 4.382 → 4.289 | 3.403 → 3.597 | 3.714 → 3.570 |
| `short_script` | P99 | 3.761 → 4.230 | 3.525 → 3.667 | 3.916 → 3.920 | 4.970 → 3.842 |

| Workload | Pairs | >100 ms | >200 ms | >400 ms | Worst ms | Both >100 ms in same round |
|---|---:|---:|---:|---:|---:|---:|
| `ndjson_dynamic_sum` | 2000 | 3 → 1 | 0 → 0 | 0 → 0 | 186.43 → 141.28 | 0 |
| `mapfile_lines` | 320 | 6 → 10 | 3 → 10 | 0 → 0 | 326.93 → 353.88 | 0 |
| `json_changing_layout_sum` | 320 | 1 → 2 | 1 → 1 | 0 → 0 | 214.77 → 277.22 | 0 |
| `ndjson_changing_layout_sum` | 320 | 0 → 0 | 0 → 0 | 0 → 0 | 78.10 → 67.67 | 0 |

### Sensitivity to launch order

The two rows for each workload split the same observations by which build started first. All times are in milliseconds.

| Workload | First | Pairs | Median ms | P95 ms | P99 ms |
|---|---:|---:|---:|---:|---:|
| `literal_script` | previous | 4000 | 1.315 → 1.268 | 2.430 → 2.459 | 4.317 → 4.437 |
| `literal_script` | new | 4000 | 1.341 → 1.239 | 2.444 → 2.251 | 4.213 → 4.092 |
| `simple` | previous | 4000 | 1.208 → 1.216 | 2.402 → 2.490 | 4.254 → 4.184 |
| `simple` | new | 4000 | 1.223 → 1.196 | 2.362 → 2.333 | 3.857 → 4.055 |
| `short_script` | previous | 4000 | 1.378 → 1.397 | 2.292 → 2.528 | 3.839 → 3.878 |
| `short_script` | new | 4000 | 1.418 → 1.357 | 2.524 → 2.365 | 4.104 → 3.940 |
| `ndjson_dynamic_sum` | previous | 1000 | 17.66 → 12.90 | 26.18 → 19.05 | 43.42 → 30.93 |
| `ndjson_dynamic_sum` | new | 1000 | 17.71 → 12.84 | 26.07 → 18.16 | 37.02 → 24.28 |
| `mapfile_lines` | previous | 160 | 34.89 → 34.04 | 53.33 → 72.97 | 128.95 → 290.21 |
| `mapfile_lines` | new | 160 | 34.69 → 34.24 | 47.34 → 49.69 | 315.69 → 224.27 |

## Independent repeat

After the first two batches, the single-command file P99 had changed
direction and the 160-pair `mapfile` P99 had more than doubled. These
observations prompted an additional comparison on the same host.
The [second run](performance/scripts_2026-12-25/repeat/) visited the CPUs
in reverse order (2, 0, 4, 3), used seeds 5524 through 5521, reversed the
three startup cases and collected 3,000 pairs per CPU per case. It used
fresh observations. The tables above keep the original run intact.

| Workload | Pairs | Median ms | P95 ms | 95% interval for ΔP95 ms | P99 ms | P99 change | 95% interval for ΔP99 ms | CPU median ms | CPU P99 ms | 95% interval for CPU ΔP99 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `literal_script` | 12000 | 1.364 → 1.288 | 2.539 → 2.471 | [-0.179, +0.021] | 4.147 → 4.000 | -3.6% | [-0.398, +0.118] | 1.166 → 1.089 | 3.470 → 3.385 | [-0.358, +0.072] |
| `simple` | 12000 | 1.250 → 1.241 | 2.424 → 2.339 | [-0.160, +0.002] | 3.849 → 3.795 | -1.4% | [-0.303, +0.222] | 1.060 → 1.051 | 3.243 → 3.167 | [-0.291, +0.125] |
| `short_script` | 12000 | 1.478 → 1.452 | 2.670 → 2.635 | [-0.112, +0.053] | 4.953 → 4.571 | -7.7% | [-0.788, +0.089] | 1.275 → 1.251 | 3.894 → 3.567 | [-0.582, +0.006] |

### Both runs together

The next table pools the launch observations from the two comparisons.
The total includes 5,000 pairs per CPU per case. Each P99 is the 201st
slowest observation per build. Resampling keeps each batch separate.

| Workload | Pairs | Median ms | P95 ms | 95% interval for ΔP95 ms | P99 ms | P99 change | 95% interval for ΔP99 ms | CPU median ms | CPU P99 ms | 95% interval for CPU ΔP99 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `literal_script` | 20000 | 1.349 → 1.274 | 2.514 → 2.424 | [-0.155, -0.014] | 4.203 → 4.080 | -2.9% | [-0.289, +0.136] | 1.151 → 1.076 | 3.429 → 3.374 | [-0.259, +0.071] |
| `simple` | 20000 | 1.235 → 1.224 | 2.412 → 2.356 | [-0.128, +0.018] | 3.941 → 3.979 | +1.0% | [-0.210, +0.219] | 1.047 → 1.036 | 3.239 → 3.228 | [-0.186, +0.148] |
| `short_script` | 20000 | 1.438 → 1.415 | 2.562 → 2.569 | [-0.063, +0.061] | 4.658 → 4.344 | -6.8% | [-0.558, -0.010] | 1.241 → 1.218 | 3.679 → 3.447 | [-0.472, +0.002] |

### Same executable under both labels

Both labels launch the exact same file built from `61c0b39`. This
separate check uses 1,200 pairs per CPU and seeds 6524 through 6521.
Differences here measure run-to-run variation. They are excluded from
all version comparisons.

| Workload | Pairs | Median ms | P95 ms | 95% interval for ΔP95 ms | P99 ms | P99 change | 95% interval for ΔP99 ms | CPU median ms | CPU P99 ms | 95% interval for CPU ΔP99 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `literal_script` | 4800 | 1.248 → 1.247 | 2.584 → 2.521 | [-0.307, +0.178] | 4.338 → 4.886 | +12.6% | [-0.130, +1.504] | 1.048 → 1.051 | 3.528 → 3.860 | [-0.155, +0.836] |

### Full array output

The repeat added 120 pairs per CPU to check how much a small set of slow
runs affected `mapfile` and `printf`. The first table shows those new
observations alone. Each invocation reads and prints 300,000 lines.

| Workload | Pairs | Median ms | Change | P95 ms | 95% interval for ΔP95 ms | P99 ms | 95% interval for ΔP99 ms | Median CPU ms | CPU P99 ms | Median peak MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `mapfile_lines` | 480 | 35.40 → 35.89 | +1.4% | 51.00 → 58.36 | [+0.12, +21.92] | 227.32 → 240.52 | [-60.97, +248.39] | 33.95 → 34.55 | 191.21 → 227.10 | 22.3 → 22.3 |

After pooling the two runs, the same comparison gives the following estimates.

| Workload | Pairs | Median ms | Change | P95 ms | 95% interval for ΔP95 ms | P99 ms | 95% interval for ΔP99 ms | Median CPU ms | CPU P99 ms | Median peak MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `mapfile_lines` | 800 | 35.15 → 35.26 | +0.3% | 52.09 → 58.31 | [-0.71, +20.13] | 219.63 → 266.99 | [-42.10, +201.41] | 33.71 → 33.81 | 185.55 → 227.10 | 22.3 → 22.3 |

## Controls

The shuffled input permutes the four layouts within each group using
seed 83022. The named NDJSON file uses the same input as the dynamic
test through a filename operand. The array loading control prints the
length and first and last entries. Each control has 160 pairs, so its P99 is
the second slowest observation. Treat control P99 as descriptive.

The shuffled input took longer at the median on all four CPUs, from
31.05 to 33.91 ms overall (+9.2%). The
regular rotation changed by −0.1% for NDJSON. The shuffled
sequence rapidly exhausts the layout predictor. These timings cannot
identify the cause of the higher fallback cost. JSON with spaces also
showed a higher P95 (+11.5%) and P99 (+80.2%) with a similar median.
The intervals for both of those percentiles include zero.

The same dynamic records read by filename gained 25.9% at the median
and 31.4% at P95. The varying-tag case gained 24.7% and 25.3%. The
median for dynamic JSON fell 16.7%.

| Workload | Pairs | Median ms | Change | P95 ms | 95% interval for ΔP95 ms | P99 ms | 95% interval for ΔP99 ms | Median CPU ms | CPU P99 ms | Median peak MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `ndjson_irregular_layout_sum` | 160 | 31.05 → 33.91 | +9.2% | 49.12 → 48.18 | [-13.76, +5.43] | 85.01 → 59.21 | [-64.37, -0.46] | 29.64 → 32.31 | 83.47 → 56.54 | 7.0 → 7.3 |
| `json_dynamic_sum` | 160 | 25.62 → 21.35 | -16.7% | 36.18 → 32.68 | [-8.91, +2.04] | 99.84 → 54.05 | [-118.50, +3.46] | 24.24 → 19.93 | 68.19 → 52.41 | 22.4 → 22.4 |
| `ndjson_stream_sum` | 160 | 12.33 → 12.14 | -1.5% | 19.16 → 19.90 | [-3.08, +2.78] | 28.40 → 26.21 | [-7.83, +22.20] | 11.11 → 10.86 | 24.89 → 23.51 | 7.0 → 7.3 |
| `ndjson_varying_tag_sum` | 160 | 13.97 → 10.52 | -24.7% | 18.88 → 14.11 | [-6.87, -3.86] | 25.49 → 23.28 | [-11.82, +6.52] | 12.76 → 9.35 | 20.86 → 21.84 | 7.0 → 7.3 |
| `ndjson_dynamic_file_sum` | 160 | 17.36 → 12.87 | -25.9% | 26.39 → 18.10 | [-15.19, -3.35] | 50.26 → 24.14 | [-28.61, +42.89] | 16.09 → 11.50 | 34.78 → 23.61 | 7.0 → 7.4 |
| `json_cross_sum` | 160 | 31.65 → 31.24 | -1.3% | 43.80 → 38.22 | [-10.55, -0.01] | 52.30 → 51.26 | [-85.25, +1.46] | 30.21 → 29.89 | 50.84 → 49.77 | 22.8 → 22.8 |
| `json_spaced_sum` | 160 | 36.22 → 36.12 | -0.3% | 43.66 → 48.69 | [-0.42, +14.63] | 50.20 → 90.43 | [-0.36, +46.50] | 34.87 → 34.70 | 49.23 → 88.82 | 26.6 → 26.5 |
| `ndjson_spaced_sum` | 160 | 32.72 → 32.53 | -0.6% | 46.06 → 46.48 | [-8.71, +7.00] | 63.36 → 64.76 | [-17.73, +13.01] | 31.40 → 31.29 | 61.14 → 62.64 | 7.2 → 7.3 |
| `mapfile_load` | 160 | 29.89 → 29.58 | -1.0% | 44.33 → 37.78 | [-19.75, +1.99] | 79.73 → 56.91 | [-55.31, +11.43] | 28.83 → 28.27 | 55.58 → 54.85 | 22.4 → 22.4 |

## Correctness and compatibility

- Rust tests passed with all features (2,482 passed, eight ignored) and
  without default features (2,371 passed, four ignored). Both builds
  also passed the 94 execution tests and six signal tests when launched
  with INT, QUIT and XFSZ ignored. Recorded trap listings now start with
  explicit foreground dispositions. Other tests set ignored dispositions
  before exec and compare against Bash. Formatting, Clippy in both
  configurations, rustdoc with warnings denied and all 13 Python
  measurement tests passed.
- The release matched Bash 5.2.37 in 47 gate fixtures, 1,288 startup
  cases, 10,716 `mapfile` cases, 34,752 list expansions and 52,200
  `read` cases for each of file and pipe input. Both foreground and
  inherited-ignore runs of the separate corpus matched 1,267 of 1,269
  probes. Jsh retains typed `let` bindings and JSON object words.
- The [printf audit](../scripts/check_printf.py) improved from 197/206
  to 206/206. It compares output bytes, exit status and the presence
  of diagnostics. With `--byte-cases` the same builds matched 197/391 and
  391/391. The extra 185 checks covered scalar copies, quoting,
  exports, external arguments, `exec` and assignment
  replacement. Arrays, parameter operators, non-UTF-8 format strings
  containing conversions and other text operations can still substitute
  replacement characters.
- The [background signal audit](../scripts/check_background_signals.py)
  improved from 21/33 to 33/33. Rust masks the
  original SIGPIPE disposition before main. Also, in a compound
  background job, Bash can treat INT as inherited after `trap -p`.
  Jsh does not reproduce that implicit change to descendants.
- [Script dispatch](../scripts/check_literal_startup.py) matched `850b38d` in 1,458 separator cases and
  1,376 cases covering literal words, expansions, shebangs, options,
  redirects and incomplete input across commands, files and stdin.
- [Numeric projection](../scripts/check_numeric_rows.py) matched the
  previous release in 432 strict NDJSON,
  432 lenient NDJSON and 432 JSON comparisons. These cover record
  widths around 96 bytes, duplicate keys, escapes, UTF-8, invalid
  unselected values and 18- and 19-digit integers. Another 376
  comparisons exercised whitespace, resource limits, malformed input,
  interrupt handling and buffer boundaries. The unit tests change each
  byte of three 96-byte inputs to all 256 possible values and compare
  accepted predictions to the ordinary parser.
- The [pipeline verifier](../scripts/check_value_pipelines.py) passed
  5,950 CLI checks, 16,500 group means, 350 mixed averages and medians
  and 2,048 exact mixed sums and means. It also verified 1.1 million
  rows per format under 96 MiB and a 1,048,577-row rank window under
  64 MiB.

## Reproduction

Use this checkout for scripts. Build the three revisions in separate
worktrees with `cargo build --release --all-features --locked`. Use
Linux, Python 3.12, `taskset` and GNU time. Set `GNU_TIME` if it lives
outside `/usr/bin/time`. Supply four allowed CPU IDs and a fresh output
directory.

```bash
d=docs/performance/scripts_2026-12-25
bash "$d/run.sh" /path/to/850b38d /path/to/61c0b39 /path/to/56c903c 3 4 0 2 results
bash "$d/repeat.sh" /path/to/850b38d /path/to/61c0b39 3 4 0 2 results/repeat
```

Recompute the estimates from the archived data below. Use `d=results`
for local measurements.

```bash
d=docs/performance/scripts_2026-12-25
for group in dynamic main controls; do
  python3 scripts/summarize_pipelines.py "$d"/"$group"-*.json
done
for name in literal_script simple short_script; do
  python3 scripts/summarize_startup.py --case "$name" "$d"/launch-*.json
done
python3 scripts/summarize_startup.py --case literal_script "$d"/earlier-*.json
for name in literal_script simple short_script; do
  python3 scripts/summarize_startup.py --case "$name" "$d"/repeat/launch-*.json
  python3 scripts/summarize_startup.py --case "$name" "$d"/launch-*.json "$d"/repeat/launch-*.json
done
python3 scripts/summarize_startup.py --case literal_script "$d"/repeat/identical-*.json
python3 scripts/summarize_pipelines.py "$d"/repeat/mapfile-*.json
python3 scripts/summarize_pipelines.py --case mapfile_lines "$d"/main-*.json "$d"/repeat/mapfile-*.json
for name in terminated_builtin literal_printf positional_printf many_positionals; do
  python3 scripts/summarize_startup.py --case "$name" "$d"/commands-*.json
done
```
