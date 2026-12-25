# Rotating JSON fields, startup and Bash compatibility · 2026-12-25

The clearest gains were on **regularly rotating layouts**. Across
640 paired launches per format, P95 fell from 44.66 to 38.23 ms
for JSON (−14.4%) and from 30.47 to 26.52 ms for NDJSON (−12.9%).
Both paired 95% intervals for those P95 changes are below zero.

The main series and follow-up comprise 50,336 timed pairs. Median
elapsed time fell in every main workload. The single-command file's
P99 fell 6.9% and 4.9% in separate comparisons, while the same
executable under both labels gave a 1.4% difference. Positional
printf went from 4.68 to 4.29 ms at P99. With 4,096 arguments the
median fell 5.2% and the P99 was almost unchanged.

**P99 remains unsettled.** Every individual wall-time P99 interval
includes zero. Dynamic NDJSON median time fell 3.1% and 3.6%, but its
P99 rose 11.7% in the main series and fell 12.0% on repeat. Full
`mapfile` output had a 17.4% lower median and a 20.2% higher P99.
The tables below retain all slow runs and show the effects of CPU
batch and launch order.

## What changed

- The numeric scanner can remember up to eight layouts per JSON
  document or NDJSON buffer. Each layout can now keep the bytes before
  and after the selected field. It compares both regions and validates
  the new cell. A match on keys with different surrounding values disables
  this shortcut for the layout. Other layouts remain eligible. The last
  duplicate key still wins. Unsupported input takes the general path.
- For a fresh dense array, `mapfile` can validate UTF-8 and check for NUL
  bytes once per block of complete buffered records. It leaves a partial
  record with the reader. Count limits, callbacks, nonzero offsets and
  targets with existing elements keep their individual record handling.
- A single builtin can skip the parser when its quoted parameters are
  complete words. This includes a final `"$@"`. Option processing, count
  assignments, redirections and other expressions retain normal dispatch.
- `printf` reads formats as bytes and copies literal spans. Quoted numeric
  operands use the first byte under `C` or `POSIX` and the first complete
  character under UTF-8, falling back to the unsigned byte on a decoding
  error. Invalid sequences can survive a conversion, a time format,
  a variable assignment and later direct scalar expansion.
- Background `exec` clears a temporary `SIGQUIT` ignore. Subshells stop
  even with `execfail` enabled. Fatal failures on explicit paths discard
  `EXIT` traps. The signal tests target Bash 5.2 semantics.

### Why there was a second build

The intermediate build `7f07b73` was measured before the last three
runtime changes. In a 96-pair control, the median for filtered NDJSON
with spaces rose from 32.04 to 35.84 ms (+11.8%). All four batches got
slower. P99 also rose for the literal file and dynamic NDJSON by 3.7%
and 3.4% respectively, with intervals including zero.

The filter uses a different scanner from the unfiltered sum. The final
build compares short cached keys in two spans and consumes consecutive
rejected NDJSON rows in one pass. Each record must validate up to LF or
CRLF. A match returns immediately. Unsupported, partial or malformed
records return to normal line framing. For direct numeric sums on short
objects, the last 32 unconstrained bytes of the 96-byte validation
window no longer need comparisons. Short `printf` literals use a
local scan, and a plain `%s` writes through the byte counter directly.

All final measurements restart against `662be65`. They do not pool
observations from the intermediate build. The larger spaced NDJSON
sample in this report has 640 pairs. A single end-to-end comparison
cannot isolate the contribution of each change.

## Measurement

Arrows compare `662be65` with the release built from `7299887` unless
otherwise indicated. All binaries used Rust 1.100.1 with all features,
locked dependencies and release optimization. The
[raw observations](performance/rotation_2026-12-25/) retain the binary
SHA-256 digests. A [batch log](performance/rotation_2026-12-25/timing.txt)
tracks UTC start times and cgroup throttling counters. The Linux x86-64
VM reported AMD EPYC 9V74, a four-CPU quota and Python 3.12.14.
Batches ran on logical CPUs 3, 4, 0 and 2 in order.

The case name and batch seed determine the order of launches
(9201 through 9204). The first build is randomized with two starts per
build in each nonoverlapping block of four pairs. The two script-file
comparisons share the same order for the first 800 pairs of each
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


CPU identity and time window change together. The batch sensitivity
and launch order checks help identify estimates driven by a few runs.
Peak memory reflects the entire process. The pipeline harness uses a
timeout and a file for output, so its elapsed time can also reflect
wait scheduling. Startup uses a blocking wait and captures stdout.

## Fresh process startup

The `literal_script` file starts with a shebang and contains a single
`printf` with a space-containing argument and an empty argument. The
`simple` case executes `-c true`. The `short_script` case assigns a
variable, doubles its value and checks it. Each launches 1,600 paired
processes per CPU after six warmups per build. Python uses blocking waits
with a separate batch deadline. Elapsed time includes launch and wait.
P99 is the 65th slowest observation per build.

`positional_printf` prints `"$0"`, `"$#"` and a final `"$@"`.
`many_positionals` prints 4,096 fields with NUL separators. The
latter also measures the harness cost of passing thousands of arguments.
Only these two workloads exercise the newly recognized parameters.
The older build already recognized the literal file.

The earlier reference and identical-binary comparisons below use 3,200
observations per label (800 pairs per CPU). Their P99 is the 33rd slowest.

| Workload | Pairs | Median ms | P95 ms | 95% interval for ΔP95 ms | P99 ms | P99 change | 95% interval for ΔP99 ms | CPU median ms | CPU P99 ms | 95% interval for CPU ΔP99 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `literal_script` | 6400 | 1.379 → 1.357 | 3.145 → 3.124 | [-0.211, +0.169] | 6.260 → 5.829 | -6.9% | [-1.604, +0.395] | 1.172 → 1.147 | 4.467 → 4.114 | [-0.631, +0.124] |
| `simple` | 6400 | 1.325 → 1.310 | 2.704 → 2.591 | [-0.258, +0.103] | 5.261 → 5.155 | -2.0% | [-0.699, +0.531] | 1.124 → 1.109 | 3.988 → 3.920 | [-0.578, +0.381] |
| `short_script` | 6400 | 1.544 → 1.498 | 2.850 → 2.785 | [-0.238, +0.115] | 5.218 → 5.142 | -1.5% | [-1.762, +0.368] | 1.337 → 1.288 | 4.158 → 4.039 | [-0.750, +0.374] |
| `positional_printf` | 6400 | 1.397 → 1.306 | 2.527 → 2.406 | [-0.281, +0.014] | 4.676 → 4.285 | -8.4% | [-0.800, +0.061] | 1.196 → 1.105 | 3.868 → 3.430 | [-0.673, -0.013] |
| `many_positionals` | 6400 | 2.696 → 2.554 | 4.226 → 4.055 | [-0.318, +0.007] | 6.535 → 6.536 | +0.0% | [-0.737, +0.756] | 2.226 → 2.083 | 4.961 → 4.831 | [-0.583, +0.256] |

### Earlier script baseline

Here the reference is `850b38d`. The new executable is unchanged.
The 800 pairs per CPU use a separate measurement window and are
excluded from the comparison against `662be65`.

| Workload | Pairs | Median ms | P95 ms | 95% interval for ΔP95 ms | P99 ms | P99 change | 95% interval for ΔP99 ms | CPU median ms | CPU P99 ms | 95% interval for CPU ΔP99 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `literal_script` | 3200 | 1.320 → 1.245 | 2.541 → 2.380 | [-0.454, +0.110] | 4.705 → 4.294 | -8.7% | [-0.751, +0.207] | 1.127 → 1.056 | 3.481 → 3.432 | [-0.452, +0.375] |

## Numeric inputs and array output

Each process reads 300,000 rows. Two warmups per build precede each
workload. The rotating inputs repeat four layouts with varying field
order, optional fields and spacing. Two contain duplicate `ms` fields.
The shuffled input permutes each group of four with seed 83022. The same
records must yield the same sum. On dynamic NDJSON, service, status and
region vary with the requested number. Each input is a regular file
passed as standard input. The array test reads and reprints every line,
including spaces, tabs and backslashes.

P99 is the fifth slowest observation for shuffled NDJSON, the tenth
slowest for dynamic NDJSON and the seventh slowest for the other four
workloads. A few slow samples can move the tail substantially. The spaced NDJSON
control filters on status before summing and includes UTF-8 service names.

For regularly rotating fields, median elapsed time fell 12.6% on JSON
and 18.8% on NDJSON. Median time for shuffled NDJSON fell 14.5%. For
filtered NDJSON with spaces the median fell 8.3%, reversing the
intermediate result. Its P95 was nearly unchanged and the number of
samples over 100 ms rose from seven to 13. The P99 estimates for
spaced and rotating NDJSON increased by 31.5% and 12.8% respectively.

For full array output, the median fell from 38.54 to 31.85 ms. P95 fell
23.6% but P99 rose 20.2%. Both binaries exceeded 400 ms ten times out
of 640 runs. The highest elapsed time rose from 692.70 to 763.18 ms.
This measurement includes array construction, formatting, file writes
and process shutdown. It does not isolate the source of these delays.

| Workload | Pairs | Median ms | Change | P95 ms | 95% interval for ΔP95 ms | P99 ms | 95% interval for ΔP99 ms | Median CPU ms | CPU P99 ms | Median peak MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `ndjson_irregular_layout_sum` | 480 | 26.91 → 23.02 | -14.5% | 38.60 → 33.74 | [-8.07, +2.17] | 167.30 → 112.93 | [-160.72, +363.85] | 25.63 → 21.61 | 155.68 → 104.45 | 7.1 → 7.3 |
| `ndjson_dynamic_sum` | 960 | 14.14 → 13.71 | -3.1% | 19.81 → 19.36 | [-1.76, +0.36] | 34.06 → 38.04 | [-26.48, +17.80] | 12.80 → 12.34 | 22.97 → 24.35 | 7.1 → 7.3 |
| `mapfile_lines` | 640 | 38.54 → 31.85 | -17.4% | 77.82 → 59.47 | [-43.66, +18.74] | 420.20 → 505.04 | [-172.60, +320.46] | 37.08 → 30.41 | 409.97 → 418.32 | 22.2 → 22.4 |
| `json_changing_layout_sum` | 640 | 30.61 → 26.77 | -12.6% | 44.66 → 38.23 | [-15.13, -3.08] | 79.89 → 64.08 | [-230.24, +5.20] | 29.30 → 25.40 | 62.81 → 49.31 | 23.9 → 24.4 |
| `ndjson_changing_layout_sum` | 640 | 22.19 → 18.01 | -18.8% | 30.47 → 26.52 | [-6.38, -0.11] | 63.69 → 71.86 | [-115.97, +78.85] | 20.90 → 16.74 | 51.26 → 70.45 | 7.1 → 7.3 |
| `ndjson_spaced_sum` | 640 | 34.72 → 31.84 | -8.3% | 45.20 → 45.17 | [-5.22, +4.76] | 110.89 → 145.81 | [-36.09, +213.43] | 33.33 → 30.55 | 94.22 → 110.76 | 6.8 → 7.3 |

## Independent checks of script startup and dynamic NDJSON

The same release binaries ran in reverse CPU order (2, 0, 4, 3) after
all four main batches. These samples are kept separate. This follow-up
uses seeds 9301 through 9304. The control uses seeds 9401 through 9404
and the same new executable under both labels. Which comparison comes
first alternates across batches. Each batch ends with dynamic NDJSON
using the original 300,000 rows. The control uses 800 pairs per batch.
A difference between labels for identical binaries describes the
variation in that window. No results are adjusted using this control.

### Second comparison of script startup

| Workload | Pairs | Median ms | P95 ms | 95% interval for ΔP95 ms | P99 ms | P99 change | 95% interval for ΔP99 ms | CPU median ms | CPU P99 ms | 95% interval for CPU ΔP99 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `literal_script` | 6400 | 1.257 → 1.244 | 2.641 → 2.551 | [-0.256, +0.059] | 4.787 → 4.552 | -4.9% | [-0.936, +0.270] | 1.069 → 1.051 | 3.776 → 3.397 | [-0.710, -0.019] |

### Same binary as both old and new

| Workload | Pairs | Median ms | P95 ms | 95% interval for ΔP95 ms | P99 ms | P99 change | 95% interval for ΔP99 ms | CPU median ms | CPU P99 ms | 95% interval for CPU ΔP99 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `literal_script` | 3200 | 1.198 → 1.199 | 2.179 → 2.176 | [-0.119, +0.163] | 3.846 → 3.900 | +1.4% | [-0.428, +0.647] | 1.016 → 1.015 | 3.017 → 3.036 | [-0.210, +0.250] |

### Second comparison of dynamic NDJSON

| Workload | Pairs | Median ms | Change | P95 ms | 95% interval for ΔP95 ms | P99 ms | 95% interval for ΔP99 ms | Median CPU ms | CPU P99 ms | Median peak MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `ndjson_dynamic_sum` | 960 | 13.32 → 12.84 | -3.6% | 18.62 → 17.80 | [-2.08, +0.39] | 26.18 → 23.03 | [-38.88, +3.50] | 11.97 → 11.54 | 22.94 → 21.33 | 7.1 → 7.3 |

## Distribution by batch

Times are in milliseconds. The second table counts slow samples, with a
separate count of pairs where both builds took over 100 ms. No threshold
is used to filter results.

For both the literal script and positional printf, omitting any one
batch still gave a lower P99. For each of the six primary pipeline
workloads, at least one omission changed the direction of the P99
estimate. The cgroup throttling counters were unchanged during the
main series. This does not rule out other contention on the host.

| Workload | Rank | Batch 1 · CPU 3 | Batch 2 · CPU 4 | Batch 3 · CPU 0 | Batch 4 · CPU 2 |
|---|---:|---:|---:|---:|---:|
| `ndjson_dynamic_sum` | P50 | 14.27 → 13.71 | 14.59 → 14.11 | 14.41 → 14.07 | 13.12 → 12.73 |
| `ndjson_dynamic_sum` | P95 | 21.71 → 19.59 | 20.54 → 20.54 | 18.84 → 18.75 | 17.89 → 16.55 |
| `ndjson_dynamic_sum` | P99 | 47.35 → 25.59 | 27.31 → 40.52 | 27.14 → 44.01 | 34.06 → 33.76 |
| `ndjson_spaced_sum` | P50 | 35.37 → 32.71 | 35.99 → 33.07 | 34.63 → 30.82 | 31.94 → 28.99 |
| `ndjson_spaced_sum` | P95 | 43.06 → 42.29 | 50.45 → 46.07 | 45.20 → 47.36 | 39.68 → 39.76 |
| `ndjson_spaced_sum` | P99 | 56.20 → 132.78 | 156.19 → 368.54 | 58.06 → 148.21 | 155.11 → 139.66 |
| `mapfile_lines` | P50 | 41.91 → 33.52 | 36.46 → 29.97 | 38.55 → 32.04 | 38.36 → 31.71 |
| `mapfile_lines` | P95 | 118.16 → 58.37 | 54.67 → 60.28 | 75.61 → 52.10 | 70.12 → 60.88 |
| `mapfile_lines` | P99 | 576.57 → 505.04 | 400.45 → 245.90 | 558.99 → 611.65 | 377.33 → 549.75 |
| `json_changing_layout_sum` | P50 | 30.99 → 26.91 | 29.73 → 26.51 | 29.36 → 25.31 | 31.86 → 27.89 |
| `json_changing_layout_sum` | P95 | 41.77 → 39.04 | 64.18 → 38.70 | 37.41 → 33.07 | 45.87 → 38.68 |
| `json_changing_layout_sum` | P99 | 54.08 → 60.63 | 328.42 → 77.81 | 58.88 → 62.44 | 76.24 → 64.08 |
| `ndjson_changing_layout_sum` | P50 | 22.21 → 18.18 | 22.11 → 17.99 | 23.13 → 18.53 | 21.48 → 17.47 |
| `ndjson_changing_layout_sum` | P95 | 29.63 → 27.37 | 27.46 → 22.73 | 35.03 → 33.49 | 27.67 → 21.60 |
| `ndjson_changing_layout_sum` | P99 | 44.75 → 123.61 | 35.06 → 42.07 | 132.16 → 118.83 | 239.57 → 44.78 |
| `ndjson_irregular_layout_sum` | P50 | 28.58 → 23.97 | 26.54 → 22.37 | 27.20 → 23.12 | 26.31 → 22.42 |
| `ndjson_irregular_layout_sum` | P95 | 41.13 → 32.47 | 44.84 → 34.47 | 35.67 → 30.38 | 32.64 → 39.89 |
| `ndjson_irregular_layout_sum` | P99 | 172.33 → 110.17 | 313.16 → 162.55 | 39.05 → 43.90 | 83.77 → 112.93 |
| `literal_script` | P99 | 9.184 → 7.741 | 5.683 → 5.317 | 5.018 → 4.839 | 4.130 → 4.361 |
| `simple` | P99 | 6.235 → 6.465 | 3.554 → 3.457 | 3.840 → 3.951 | 5.261 → 5.388 |
| `short_script` | P99 | 9.725 → 6.786 | 3.643 → 3.746 | 4.095 → 4.239 | 5.032 → 5.250 |
| `positional_printf` | P99 | 6.669 → 6.073 | 3.481 → 3.288 | 4.020 → 3.412 | 4.516 → 4.329 |
| `many_positionals` | P99 | 8.487 → 9.088 | 5.476 → 4.925 | 5.535 → 5.882 | 6.201 → 5.402 |

| Workload | Pairs | >100 ms | >200 ms | >400 ms | Worst ms | Both >100 ms in same round |
|---|---:|---:|---:|---:|---:|---:|
| `ndjson_dynamic_sum` | 960 | 2 → 2 | 0 → 0 | 0 → 0 | 124.86 → 148.45 | 1 |
| `ndjson_spaced_sum` | 640 | 7 → 13 | 1 → 3 | 0 → 2 | 242.16 → 466.64 | 3 |
| `mapfile_lines` | 640 | 24 → 23 | 12 → 16 | 10 → 10 | 692.70 → 763.18 | 7 |
| `json_changing_layout_sum` | 640 | 5 → 1 | 4 → 1 | 0 → 1 | 361.40 → 714.96 | 1 |
| `ndjson_changing_layout_sum` | 640 | 5 → 6 | 3 → 1 | 1 → 0 | 665.44 → 204.34 | 2 |

### P99 sensitivity to individual batches

Each column omits one entire batch and recomputes the pooled P99 change from the other three. Negative values indicate less elapsed time. The columns overlap and are descriptive only.

| Workload | Omit 1 | Omit 2 | Omit 3 | Omit 4 |
|---|---:|---:|---:|---:|
| `json_changing_layout_sum` | -43.1% | +6.1% | -20.4% | -44.5% |
| `ndjson_changing_layout_sum` | -45.0% | +63.2% | +11.8% | +108.1% |
| `ndjson_dynamic_sum` | +48.4% | -0.9% | -3.9% | +14.8% |
| `ndjson_spaced_sum` | +3.6% | +67.7% | -6.0% | +63.9% |
| `ndjson_irregular_layout_sum` | +12.7% | -23.0% | -5.7% | -36.1% |
| `mapfile_lines` | +25.9% | +6.3% | +12.8% | -2.4% |
| `literal_script` | -4.1% | -4.1% | -8.6% | -3.2% |
| `simple` | +6.5% | -0.7% | -4.4% | -6.4% |
| `short_script` | +0.8% | -10.4% | -11.2% | -2.4% |
| `positional_printf` | -6.9% | -8.1% | -5.2% | -13.4% |
| `many_positionals` | -6.4% | +2.3% | +0.3% | +5.6% |

### Sensitivity to launch order

The two rows for each workload split the same observations by which build started first. All times are in milliseconds.

| Workload | First | Pairs | Median ms | P95 ms | P99 ms |
|---|---:|---:|---:|---:|---:|
| `literal_script` | previous | 3200 | 1.363 → 1.369 | 3.174 → 3.223 | 6.060 → 5.904 |
| `literal_script` | new | 3200 | 1.393 → 1.344 | 3.118 → 3.060 | 6.396 → 5.747 |
| `simple` | previous | 3200 | 1.316 → 1.318 | 2.674 → 2.636 | 5.261 → 5.260 |
| `simple` | new | 3200 | 1.340 → 1.302 | 2.736 → 2.553 | 5.223 → 5.130 |
| `short_script` | previous | 3200 | 1.516 → 1.526 | 2.883 → 2.974 | 5.232 → 5.250 |
| `short_script` | new | 3200 | 1.566 → 1.469 | 2.837 → 2.669 | 5.073 → 4.716 |
| `positional_printf` | previous | 3200 | 1.382 → 1.321 | 2.500 → 2.441 | 4.588 → 4.279 |
| `positional_printf` | new | 3200 | 1.412 → 1.292 | 2.553 → 2.389 | 4.824 → 4.329 |
| `many_positionals` | previous | 3200 | 2.674 → 2.567 | 4.192 → 3.986 | 6.253 → 6.506 |
| `many_positionals` | new | 3200 | 2.719 → 2.541 | 4.240 → 4.083 | 6.940 → 6.536 |
| `ndjson_dynamic_sum` | previous | 480 | 14.14 → 13.67 | 19.27 → 19.65 | 33.13 → 33.76 |
| `ndjson_dynamic_sum` | new | 480 | 14.14 → 13.76 | 20.45 → 18.89 | 47.35 → 44.03 |
| `ndjson_spaced_sum` | previous | 320 | 34.75 → 31.87 | 45.13 → 42.20 | 110.89 → 199.66 |
| `ndjson_spaced_sum` | new | 320 | 34.72 → 31.81 | 45.55 → 47.31 | 83.29 → 139.66 |
| `mapfile_lines` | previous | 320 | 38.85 → 31.54 | 77.82 → 69.23 | 377.33 → 408.03 |
| `mapfile_lines` | new | 320 | 38.11 → 32.27 | 72.92 → 56.88 | 500.03 → 516.04 |
| `ndjson_irregular_layout_sum` | previous | 240 | 26.99 → 23.05 | 37.74 → 32.93 | 95.97 → 66.32 |
| `ndjson_irregular_layout_sum` | new | 240 | 26.72 → 22.98 | 39.05 → 36.41 | 270.89 → 162.55 |
| `json_changing_layout_sum` | previous | 320 | 30.66 → 26.87 | 43.47 → 39.11 | 79.89 → 68.12 |
| `json_changing_layout_sum` | new | 320 | 30.59 → 26.64 | 45.87 → 36.27 | 76.24 → 52.18 |
| `ndjson_changing_layout_sum` | previous | 320 | 22.17 → 17.99 | 30.57 → 24.99 | 36.48 → 58.80 |
| `ndjson_changing_layout_sum` | new | 320 | 22.24 → 18.06 | 30.29 → 31.02 | 130.61 → 123.61 |

## Smaller controls

These 96-pair comparisons have only one sample at or above P99 per build
unless there are ties. Read the maxima alongside the medians and P95.
The named file uses the same data as dynamic NDJSON on stdin. The
`mapfile_load` control prints only the count and first and last lines.

The load-only median fell 23.4%, but its maximum increased from
40.12 to 308.71 ms. JSON with spaces had a 4.9% lower median and a
12.2% higher P95. The maximum for dynamic JSON rose 16.1%. All of
these P95 and maximum intervals include zero. The named NDJSON input
showed a 2.2% lower median.

| Workload | Pairs | Median ms | Change | P95 ms | 95% interval for ΔP95 ms | P99 ms | 95% interval for ΔP99 ms | Median CPU ms | CPU P99 ms | Median peak MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `json_dynamic_sum` | 96 | 21.76 → 21.35 | -1.9% | 28.99 → 28.57 | [-22.92, +20.80] | 59.21 → 68.76 | [-23.18, +25.98] | 20.47 → 20.00 | 54.02 → 32.22 | 22.2 → 22.7 |
| `ndjson_varying_tag_sum` | 96 | 11.03 → 10.98 | -0.4% | 16.14 → 14.88 | [-3.55, +2.72] | 29.70 → 27.23 | [-12.27, +9.70] | 9.97 → 9.61 | 28.40 → 25.84 | 7.1 → 7.3 |
| `ndjson_dynamic_file_sum` | 96 | 13.16 → 12.86 | -2.2% | 17.24 → 15.98 | [-21.23, +18.17] | 62.94 → 46.60 | [-27.64, +25.44] | 11.87 → 11.52 | 31.05 → 31.67 | 7.1 → 7.3 |
| `json_cross_sum` | 96 | 33.66 → 31.73 | -5.7% | 41.67 → 42.54 | [-3.69, +3.84] | 53.76 → 45.77 | [-10.12, +4.09] | 32.31 → 30.32 | 52.14 → 44.36 | 22.5 → 22.8 |
| `json_spaced_sum` | 96 | 38.83 → 36.91 | -4.9% | 51.17 → 57.40 | [-18.35, +21.71] | 587.17 → 113.92 | [-473.24, +12.35] | 37.39 → 35.65 | 542.44 → 97.86 | 26.3 → 26.6 |
| `mapfile_load` | 96 | 29.41 → 22.54 | -23.4% | 36.17 → 30.32 | [-9.00, +5.00] | 40.12 → 308.71 | [-6.32, +271.00] | 27.98 → 21.18 | 39.70 → 259.61 | 22.2 → 22.5 |

## Correctness and compatibility

- Rust tests passed with all features (2,494 passed, eight ignored) and
  without default features (2,383 passed, four ignored).
  Formatting, Clippy in both
  configurations, rustdoc with warnings denied and all 13 Python
  measurement tests passed.
- The release matched Bash 5.2.37 in 47 gate fixtures, 1,288 startup
  cases, 10,716 `mapfile` cases, 34,752 list expansions and 52,200
  `read` cases for each of file and pipe input. The 1,269-probe corpus
  matched 1,267 times both in the foreground and with inherited
  ignores. Jsh retains typed `let` bindings and JSON object words.
- The [printf audit](../scripts/check_printf.py) with `--byte-cases`
  improved from 401/471 to 471/471. It checks output bytes, exit status
  and whether diagnostics are present. Eight additional Rust cases cover
  locale precedence and temporary assignments. Arrays and complex
  parameter expansions can still replace invalid bytes. Bash 5.3 also
  differs from 5.2 on dynamic fields.
- The [background signal audit](../scripts/check_background_signals.py)
  improved from 34/40 to 40/40. For a process killed by QUIT the audit
  checks status 131 and suppresses the PID-dependent `wait` diagnostic.
  Rust sets SIGPIPE to ignored before main, masking the original disposition.
  In a compound background job Bash can also treat INT as inherited after
  `trap -p`. Jsh does not reproduce that implicit change to descendants.
- The separate [Linux exec audit](../scripts/check_exec_failures.py)
  compares child status, stdout and the presence of diagnostics in a
  private `PATH`. Matches increased from 91/238 to 205/238, with no
  previously passing case lost. Of the 33 differences, 30 involve
  `EXIT` traps after finding a non-executable file or a script whose
  interpreter fails via `PATH`. Three involve continuing after `exec`
  of an empty executable with `execfail`. The script exits 1 on differences.
- [Script dispatch](../scripts/check_literal_startup.py) matched `662be65`
  in 2,924 comparisons across command strings, scripts and stdin. Cases
  include separators, quoted parameters, options, redirects and malformed input.
- [Numeric projection](../scripts/check_numeric_rows.py) matched the
  previous release in 1,296 comparisons each for stable and shuffled
  layouts. Each set comprised 432 strict NDJSON, 432 lenient NDJSON
  and 432 JSON comparisons. These cover record
  widths around 96 bytes, duplicate keys, escapes, UTF-8, invalid
  unselected values and 18- and 19-digit integers. Another 376
  comparisons exercised whitespace, resource limits, malformed input,
  interrupt handling and buffer boundaries. The unit tests change each
  byte of four 96-byte inputs to all 256 possible values and compare
  accepted predictions to the ordinary parser.
- The [pipeline verifier](../scripts/check_value_pipelines.py) passed
  5,950 CLI checks, 16,500 group means, 350 mixed averages and medians
  and 2,048 exact mixed sums and means. It also verified 1.1 million
  rows per format under 96 MiB and a 1,048,577-row rank window under
  64 MiB.
- Supplemental release checks matched the intermediate build on 1,780
  `printf` invocations, including literals around the short-scan cutoff,
  repeated `%s`, `%n` and malformed formats. A separate 279-case NDJSON
  comparison against `662be65` covered CRLF at buffer boundaries, physical
  line numbers, open pipes, cancellation and lazy consumers. Three cases
  reproduce an existing limitation. A strict stream ending in
  `get -i ms | take 1 | true` can still report malformed input after
  the first match.

## Reproduction

Use separate worktrees and `cargo build --release --all-features --locked`
for each revision. Set `GNU_TIME` if GNU time is outside `/usr/bin/time`.
Use Linux, Python 3.12, `taskset` and four permitted CPU IDs. Start in the
repository root and use a fresh output directory.

```bash
d=docs/performance/rotation_2026-12-25
bash "$d/run.sh" /path/to/662be65 /path/to/7299887 /path/to/850b38d 3 4 0 2 results
bash "$d/repeat.sh" /path/to/662be65 /path/to/7299887 3 4 0 2 results/repeat
```

To recompute the archived estimates, run the commands below. Set
`d=results` instead for your own observations.

```bash
d=docs/performance/rotation_2026-12-25
for name in literal_script simple short_script positional_printf many_positionals; do
  python3 scripts/summarize_startup.py --case "$name" "$d"/launch-*.json
done
python3 scripts/summarize_startup.py --case literal_script "$d"/earlier-*.json
for group in launch identical; do
  python3 scripts/summarize_startup.py --case literal_script "$d"/repeat/"$group"-*.json
done
python3 scripts/summarize_pipelines.py "$d"/repeat/dynamic-*.json
for group in shuffled dynamic main controls spaced; do
  python3 scripts/summarize_pipelines.py "$d"/"$group"-*.json
done
```
