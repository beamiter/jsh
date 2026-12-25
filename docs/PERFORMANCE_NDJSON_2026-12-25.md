# NDJSON, mapfile output and script startup · 2026-12-25

**Full array output and script startup showed the clearest improvements.**
Median peak memory for printing 300,000 lines fell from 21.8 to 13.7 MiB.
In the main series 22 array runs exceeded 400 ms on the reference and one
did on the new build. For the single-command file, both P99 intervals
were below zero. The identical-binary startup control varied by +3.6%
at P99 with an interval that includes zero.

The two series contain 61,472 timed pairs in total. For each priority
pipeline, each series measured 1,024 pairs across four logical CPUs.
Each script startup comparison below used 6,400 pairs. Negative changes
mean less elapsed time.

| Workload | Main P99 ms | Main change | Repeat P99 ms | Repeat change |
|---|---:|---:|---:|---:|
| Spaced NDJSON filter and sum | 146.40 → 117.31 | −19.9% | 83.14 → 58.48 | −29.7% |
| Load and print every line | 553.16 → 127.32 | −77.0% | 352.44 → 163.54 | −53.6% |
| Dynamic NDJSON | 27.73 → 26.42 | −4.7% | 32.63 → 29.16 | −10.7% |
| Rotating NDJSON fields | 65.02 → 68.18 | +4.9% | 65.62 → 39.97 | −39.1% |
| Single-command script | 6.154 → 4.508 | −26.7% | 5.158 → 4.627 | −10.3% |

**The NDJSON tails still vary.** Neither run establishes a clear P99
change for spaced or dynamic records. The rotating case saw a higher
P99 in the main series and a lower one in the repeat. Its main change
ranges from −21.8% to +40.6% when a batch is omitted. For full array
output the main P99 interval lies below zero and the repeat interval
includes zero. The wider block check gives the same conclusions.

The P95 results are more consistent. Spaced NDJSON,
rotating NDJSON and full array output all had lower P95 with 95%
intervals below zero in both runs. Dynamic NDJSON showed a smaller
median gain of 1.8% and 1.5%. Its P95 intervals include zero.
Median peak memory for these NDJSON queries increased from 6.5 to
7.4 MiB. The measurements describe two builds on one shared host.

## What changed

- Filtered JSON and NDJSON reductions can check the value ranges of two
  integer fields within one 96-byte window. The reader still checks the
  rest of the row, including fields rejected by the filter. The last
  occurrence of each field determines its value and type. Short input
  tails return to normal framing without consuming a learning attempt.
- Numeric reductions try the last successful width first. Each recurring
  position in a sequence of key layouts can learn an integer window and
  relearn it up to eight times. Integer decoding groups four validated
  digits at a time. If no prediction applies, the ordinary reader handles
  the record.
- Dense `mapfile` loads store one contiguous string and one 32-bit end
  offset per row. Direct printing and indexing can borrow slices.
  Editing the array converts its rows to individual strings. Library
  callers requiring `&String` iterators can also incur this allocation.
  An out-of-range `unset` leaves the compact storage intact.
- Single-command dispatch now recognizes double-quoted `printf` formats
  whose backslashes are literal under shell quoting. Mixed expansions
  and escaped quotes go through the full parser.
- The executable samples the inherited `SIGPIPE` disposition before Rust
  startup. The noninteractive CLI restores the expected action. The
  process replacement code resolves `PATH` before clearing the
  environment and distinguishes lookup failure from a rejected
  executable. Text scripts without an interpreter can run through Jsh
  with the name passed to `exec -a`.

### A full-output regression caught during measurement

The first [diagnostic batch](performance/ndjson_2026-12-25/diagnostic/)
used `c14116d` as the candidate. Loading 300,000 rows was faster but
printing all of them raised median elapsed time from 32.31 to 38.62 ms
and median peak memory from 21.8 to 29.4 MiB. To update `$_` after
`printf`, the executor requested the last element through an iterator
whose public contract requires owned strings. That request allocated
an entire second representation of the array. The executor now copies
only the last slice. A regression test checks that `$_` changes and
the cache of owned strings stays empty.

Measurement stopped during the second batch. All eight completed report
files from this attempt are archived separately. The results below
restart from the first CPU with the corrected build. No diagnostic
observations enter any estimate for the final release.

## Measurement

Arrows compare `b73edfb` with the release built from `c819e4a` unless
otherwise indicated. All binaries used Rust 1.100.1 with all features,
locked dependencies and release optimization. The
[raw observations](performance/ndjson_2026-12-25/) retain the binary
SHA-256 digests. A [batch log](performance/ndjson_2026-12-25/timing.txt)
tracks UTC start times and cgroup throttling counters. The Linux x86-64
VM reported AMD EPYC 9V74, a four-CPU quota and Python 3.12.14.
Batches ran on logical CPUs 3, 4, 0 and 2 in order.

The case name and batch seed determine the order of launches
(10501 through 10504). The first build is randomized with two starts per
build in each nonoverlapping block of four pairs. The two main-series
comparisons of the literal script share the same order for the first 800 pairs of each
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
`quoted_script` reads a file containing `printf "<%s>\n" "$@"` with two
arguments, including one empty string. This is the new dispatch case.
Both builds already recognize the single-quoted literal file and the
other positional cases.

The earlier reference and identical-binary comparisons below use 3,200
observations per label (800 pairs per CPU). Their P99 is the 33rd slowest.

All six P95 intervals lie below zero in the main series. For P99 the
intervals lie below zero for the literal file, the double-quoted file
and the short arithmetic command. The other three span zero.

| Workload | Pairs | Median ms | P95 ms | 95% interval for ΔP95 ms | P99 ms | P99 change | 95% interval for ΔP99 ms | CPU median ms | CPU P99 ms | 95% interval for CPU ΔP99 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `literal_script` | 6400 | 1.337 → 1.277 | 3.046 → 2.664 | [-0.549, -0.177] | 6.154 → 4.508 | -26.7% | [-2.152, -0.865] | 1.144 → 1.079 | 4.411 → 3.429 | [-1.341, -0.466] |
| `quoted_script` | 6400 | 1.339 → 1.213 | 2.400 → 2.092 | [-0.495, -0.175] | 3.975 → 3.494 | -12.1% | [-1.148, -0.166] | 1.153 → 1.031 | 3.291 → 3.043 | [-0.434, -0.126] |
| `simple` | 6400 | 1.328 → 1.266 | 2.653 → 2.421 | [-0.383, -0.086] | 4.809 → 4.335 | -9.9% | [-1.172, +0.244] | 1.131 → 1.073 | 3.831 → 3.485 | [-0.745, +0.069] |
| `short_script` | 6400 | 1.503 → 1.404 | 3.208 → 2.885 | [-0.499, -0.191] | 5.071 → 4.478 | -11.7% | [-1.180, -0.187] | 1.313 → 1.217 | 4.404 → 3.804 | [-0.821, -0.163] |
| `positional_printf` | 6400 | 1.444 → 1.351 | 3.442 → 3.152 | [-0.447, -0.165] | 5.294 → 5.026 | -5.1% | [-0.785, +0.295] | 1.227 → 1.138 | 4.580 → 4.245 | [-0.678, +0.028] |
| `many_positionals` | 6400 | 2.650 → 2.534 | 4.878 → 4.606 | [-0.421, -0.143] | 7.146 → 6.672 | -6.6% | [-0.962, +0.247] | 2.176 → 2.057 | 5.669 → 5.326 | [-0.945, +0.101] |

### Earlier script baseline

Here the reference is `662be65`. The new executable is unchanged.
The 800 pairs per CPU use a separate measurement window and are
excluded from the comparison against `b73edfb`.

| Workload | Pairs | Median ms | P95 ms | 95% interval for ΔP95 ms | P99 ms | P99 change | 95% interval for ΔP99 ms | CPU median ms | CPU P99 ms | 95% interval for CPU ΔP99 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `literal_script` | 3200 | 1.358 → 1.290 | 2.909 → 2.617 | [-0.867, -0.093] | 5.929 → 4.731 | -20.2% | [-4.665, -0.103] | 1.159 → 1.097 | 4.437 → 3.472 | [-2.317, -0.250] |

## Numeric inputs and array output

Each process reads 300,000 rows. Two warmups per build precede each
workload. The rotating inputs repeat four layouts with varying field
order, optional fields and spacing. Two contain duplicate `ms` fields.
The shuffled input permutes each group of four with seed 83022. The same
records must yield the same sum. On dynamic NDJSON, service, status and
region vary with the requested number. Each input is a regular file
passed as standard input. The array test reads and reprints every line,
including spaces, tabs and backslashes.

The spaced input contains UTF-8 service names and a space after each
comma and colon. The filter selects one record in five by status, then
sums its duration. Both builds must produce the exact same total.

The four main NDJSON and array workloads and rotating JSON each have
1,024 pairs. P99 is the 11th slowest observation per build. For the
480 shuffled pairs it is the fifth slowest. Large outliers are included
in all calculations.

| Workload | Pairs | Median ms | Change | P95 ms | 95% interval for ΔP95 ms | P99 ms | 95% interval for ΔP99 ms | Median CPU ms | CPU P99 ms | Median peak MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `ndjson_irregular_layout_sum` | 480 | 22.32 → 19.78 | -11.4% | 31.56 → 27.57 | [-7.33, -1.95] | 90.12 → 59.69 | [-69.29, +52.14] | 21.02 → 18.49 | 41.00 → 52.44 | 6.5 → 7.4 |
| `ndjson_dynamic_sum` | 1024 | 13.65 → 13.41 | -1.8% | 19.81 → 19.04 | [-1.61, +0.42] | 27.73 → 26.42 | [-16.48, +9.40] | 12.35 → 12.10 | 22.18 → 22.18 | 6.5 → 7.4 |
| `mapfile_lines` | 1024 | 30.08 → 19.69 | -34.5% | 75.81 → 39.68 | [-92.93, -18.73] | 553.16 → 127.32 | [-487.75, -277.45] | 28.68 → 18.28 | 447.65 → 101.23 | 21.8 → 13.7 |
| `json_changing_layout_sum` | 1024 | 26.66 → 23.85 | -10.5% | 37.28 → 32.27 | [-6.78, -2.75] | 75.54 → 72.79 | [-35.68, +20.41] | 25.31 → 22.48 | 42.89 → 35.86 | 23.5 → 24.4 |
| `ndjson_changing_layout_sum` | 1024 | 18.13 → 15.59 | -14.0% | 26.41 → 23.82 | [-4.63, -0.77] | 65.02 → 68.18 | [-142.92, +36.82] | 16.78 → 14.21 | 44.36 → 41.52 | 6.5 → 7.4 |
| `ndjson_spaced_sum` | 1024 | 33.54 → 26.21 | -21.9% | 50.74 → 39.91 | [-15.55, -7.87] | 146.40 → 117.31 | [-160.44, +36.45] | 32.30 → 24.86 | 113.39 → 108.57 | 6.5 → 7.4 |

## Independent checks of script startup and pipeline tails

The same release binaries ran in reverse CPU order (2, 0, 4, 3) after
all four main batches. These samples are kept separate. This follow-up
uses seeds 10601 through 10604. The control uses seeds 10701 through 10704
and the same new executable under both labels. Which comparison comes
first alternates across batches. Each batch repeats dynamic NDJSON using the
original 300,000 rows. After seeing the first CPU's variability, we
extended the follow-up to spaced and rotating NDJSON and complete
array output. This adds 3,072 pairs. Each of these three workloads runs
in the same additional invocation, with their order reversed on
alternate CPUs. The control uses 800 pairs per batch.
A difference between labels for identical binaries describes the
variation in that window. No results are adjusted using this control.

### Second comparison of script startup

| Workload | Pairs | Median ms | P95 ms | 95% interval for ΔP95 ms | P99 ms | P99 change | 95% interval for ΔP99 ms | CPU median ms | CPU P99 ms | 95% interval for CPU ΔP99 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `literal_script` | 6400 | 1.375 → 1.294 | 2.903 → 2.803 | [-0.253, +0.034] | 5.158 → 4.627 | -10.3% | [-1.113, -0.031] | 1.169 → 1.100 | 4.103 → 3.823 | [-0.677, -0.043] |

### Same binary as both old and new

| Workload | Pairs | Median ms | P95 ms | 95% interval for ΔP95 ms | P99 ms | P99 change | 95% interval for ΔP99 ms | CPU median ms | CPU P99 ms | 95% interval for CPU ΔP99 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `literal_script` | 3200 | 1.250 → 1.254 | 2.524 → 2.503 | [-0.158, +0.188] | 4.790 → 4.965 | +3.6% | [-0.629, +3.736] | 1.054 → 1.055 | 3.624 → 3.705 | [-0.442, +0.518] |

### Second comparison of NDJSON and full array output

| Workload | Pairs | Median ms | Change | P95 ms | 95% interval for ΔP95 ms | P99 ms | 95% interval for ΔP99 ms | Median CPU ms | CPU P99 ms | Median peak MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `ndjson_dynamic_sum` | 1024 | 13.71 → 13.50 | -1.5% | 22.75 → 22.16 | [-2.30, +1.05] | 32.63 → 29.16 | [-19.32, +5.78] | 12.41 → 12.19 | 30.81 → 26.79 | 6.5 → 7.4 |
| `ndjson_spaced_sum` | 1024 | 32.63 → 25.19 | -22.8% | 46.71 → 35.53 | [-12.74, -6.74] | 83.14 → 58.48 | [-64.07, +4.05] | 31.24 → 23.87 | 67.09 → 49.28 | 6.5 → 7.4 |
| `ndjson_changing_layout_sum` | 1024 | 18.15 → 15.30 | -15.7% | 28.35 → 23.88 | [-8.08, -3.20] | 65.62 → 39.97 | [-73.76, -7.97] | 16.80 → 14.04 | 62.83 → 33.91 | 6.5 → 7.4 |
| `mapfile_lines` | 1024 | 31.40 → 20.72 | -34.0% | 56.88 → 32.87 | [-38.92, -17.49] | 352.44 → 163.54 | [-309.80, +40.55] | 30.02 → 19.31 | 289.88 → 120.89 | 21.8 → 13.7 |

## Variation by CPU and time window

The columns follow the original run order. The second table counts slow
launches in the same main series. A pair in its final column exceeded
100 ms under both builds. Those counts describe the samples without
identifying the source of a delay.

| Workload | Rank | Batch 1 · CPU 3 | Batch 2 · CPU 4 | Batch 3 · CPU 0 | Batch 4 · CPU 2 |
|---|---:|---:|---:|---:|---:|
| `ndjson_dynamic_sum` | P50 | 12.79 → 12.63 | 12.73 → 12.61 | 13.68 → 13.60 | 14.93 → 14.56 |
| `ndjson_dynamic_sum` | P95 | 17.82 → 16.78 | 18.65 → 18.35 | 20.48 → 22.27 | 20.30 → 20.32 |
| `ndjson_dynamic_sum` | P99 | 35.64 → 24.35 | 22.19 → 20.79 | 27.73 → 43.07 | 42.33 → 25.88 |
| `ndjson_spaced_sum` | P50 | 30.50 → 23.72 | 32.44 → 25.55 | 36.92 → 28.52 | 35.40 → 27.33 |
| `ndjson_spaced_sum` | P95 | 40.49 → 31.24 | 43.91 → 33.99 | 60.51 → 47.53 | 53.37 → 42.17 |
| `ndjson_spaced_sum` | P99 | 156.84 → 83.15 | 80.81 → 133.46 | 196.77 → 145.76 | 203.40 → 126.40 |
| `mapfile_lines` | P50 | 31.81 → 20.38 | 29.87 → 19.51 | 27.34 → 18.18 | 31.08 → 20.70 |
| `mapfile_lines` | P95 | 75.56 → 32.11 | 77.81 → 48.24 | 79.63 → 34.41 | 102.58 → 41.59 |
| `mapfile_lines` | P99 | 595.01 → 144.59 | 486.65 → 224.57 | 549.82 → 58.25 | 461.89 → 172.28 |
| `json_changing_layout_sum` | P50 | 27.14 → 24.20 | 26.50 → 23.58 | 26.51 → 23.49 | 26.39 → 23.70 |
| `json_changing_layout_sum` | P95 | 38.00 → 32.31 | 35.69 → 34.80 | 36.73 → 31.69 | 39.13 → 31.34 |
| `json_changing_layout_sum` | P99 | 76.79 → 73.47 | 46.26 → 97.81 | 75.54 → 72.79 | 90.20 → 40.65 |
| `ndjson_changing_layout_sum` | P50 | 18.30 → 15.78 | 18.06 → 15.21 | 17.85 → 15.70 | 18.68 → 15.65 |
| `ndjson_changing_layout_sum` | P95 | 24.64 → 25.12 | 24.13 → 19.98 | 29.02 → 25.11 | 31.23 → 25.28 |
| `ndjson_changing_layout_sum` | P99 | 34.15 → 92.29 | 27.29 → 24.69 | 92.07 → 79.59 | 271.29 → 82.68 |
| `ndjson_irregular_layout_sum` | P50 | 21.18 → 18.98 | 23.02 → 19.84 | 21.22 → 18.59 | 23.92 → 21.56 |
| `ndjson_irregular_layout_sum` | P95 | 34.13 → 29.41 | 31.56 → 25.72 | 26.57 → 24.68 | 31.12 → 29.34 |
| `ndjson_irregular_layout_sum` | P99 | 61.54 → 140.92 | 88.78 → 28.25 | 90.12 → 30.58 | 35.27 → 31.61 |
| `literal_script` | P99 | 6.673 → 4.765 | 6.173 → 4.987 | 3.258 → 3.008 | 7.294 → 4.954 |
| `quoted_script` | P99 | 5.189 → 4.199 | 3.693 → 3.345 | 3.334 → 3.369 | 4.110 → 3.466 |
| `simple` | P99 | 7.687 → 5.698 | 4.435 → 3.616 | 3.167 → 3.243 | 4.545 → 5.497 |
| `short_script` | P99 | 5.023 → 4.099 | 4.221 → 3.944 | 2.717 → 2.934 | 6.684 → 5.315 |
| `positional_printf` | P99 | 5.008 → 3.865 | 4.798 → 4.510 | 3.379 → 3.102 | 6.615 → 6.839 |
| `many_positionals` | P99 | 6.436 → 6.192 | 6.827 → 6.417 | 6.598 → 7.297 | 7.974 → 7.127 |

| Workload | Pairs | >100 ms | >200 ms | >400 ms | Worst ms | Both >100 ms in same round |
|---|---:|---:|---:|---:|---:|---:|
| `ndjson_dynamic_sum` | 1024 | 1 → 0 | 0 → 0 | 0 → 0 | 128.07 → 73.56 | 0 |
| `ndjson_spaced_sum` | 1024 | 14 → 12 | 8 → 2 | 2 → 1 | 491.60 → 431.83 | 8 |
| `mapfile_lines` | 1024 | 44 → 18 | 27 → 7 | 22 → 1 | 903.29 → 597.83 | 13 |
| `json_changing_layout_sum` | 1024 | 2 → 2 | 0 → 0 | 0 → 0 | 120.80 → 106.07 | 0 |
| `ndjson_changing_layout_sum` | 1024 | 7 → 5 | 6 → 4 | 1 → 1 | 589.69 → 481.50 | 1 |

### P99 sensitivity to individual batches

Each column omits one entire batch and recomputes the pooled P99 change from the other three. Negative values indicate less elapsed time. The columns overlap and are descriptive only.

| Workload | Omit 1 | Omit 2 | Omit 3 | Omit 4 |
|---|---:|---:|---:|---:|
| `json_changing_layout_sum` | -3.6% | -30.0% | -4.3% | +29.4% |
| `ndjson_changing_layout_sum` | -21.8% | -10.2% | +38.1% | +40.6% |
| `ndjson_dynamic_sum` | +7.4% | +1.4% | -20.5% | +17.0% |
| `ndjson_spaced_sum` | -8.8% | -40.4% | -23.0% | -9.3% |
| `ndjson_irregular_layout_sum` | -64.9% | -33.8% | -32.8% | -18.8% |
| `mapfile_lines` | -73.8% | -78.0% | -69.8% | -78.0% |
| `literal_script` | -28.6% | -28.1% | -25.3% | -22.2% |
| `quoted_script` | -8.6% | -14.3% | -14.7% | -8.3% |
| `simple` | -2.3% | -6.7% | -10.2% | -13.7% |
| `short_script` | -9.4% | -13.7% | -12.7% | -16.4% |
| `positional_printf` | -2.1% | -6.1% | -4.9% | -13.6% |
| `many_positionals` | -4.3% | -3.1% | -7.9% | -4.7% |

### Sensitivity to launch order

The two rows for each workload split the same observations by which build started first. All times are in milliseconds.

| Workload | First | Pairs | Median ms | P95 ms | P99 ms |
|---|---:|---:|---:|---:|---:|
| `literal_script` | previous | 3200 | 1.318 → 1.290 | 2.904 → 2.785 | 5.495 → 4.602 |
| `literal_script` | new | 3200 | 1.358 → 1.266 | 3.172 → 2.533 | 6.742 → 4.344 |
| `quoted_script` | previous | 3200 | 1.319 → 1.224 | 2.367 → 2.103 | 3.899 → 3.671 |
| `quoted_script` | new | 3200 | 1.356 → 1.199 | 2.432 → 2.083 | 4.006 → 3.389 |
| `simple` | previous | 3200 | 1.311 → 1.280 | 2.664 → 2.498 | 4.783 → 4.315 |
| `simple` | new | 3200 | 1.343 → 1.252 | 2.636 → 2.327 | 4.809 → 4.390 |
| `short_script` | previous | 3200 | 1.475 → 1.418 | 3.154 → 2.931 | 4.950 → 4.618 |
| `short_script` | new | 3200 | 1.531 → 1.388 | 3.228 → 2.837 | 5.247 → 4.449 |
| `positional_printf` | previous | 3200 | 1.416 → 1.362 | 3.369 → 3.156 | 5.351 → 5.140 |
| `positional_printf` | new | 3200 | 1.474 → 1.338 | 3.531 → 3.151 | 5.243 → 4.973 |
| `many_positionals` | previous | 3200 | 2.621 → 2.546 | 5.000 → 4.585 | 7.173 → 6.460 |
| `many_positionals` | new | 3200 | 2.678 → 2.525 | 4.779 → 4.619 | 7.115 → 6.942 |
| `ndjson_dynamic_sum` | previous | 512 | 13.68 → 13.52 | 20.20 → 19.49 | 26.67 → 26.42 |
| `ndjson_dynamic_sum` | new | 512 | 13.58 → 13.35 | 19.58 → 18.47 | 29.56 → 25.88 |
| `ndjson_spaced_sum` | previous | 512 | 33.57 → 26.42 | 50.18 → 41.16 | 156.84 → 161.85 |
| `ndjson_spaced_sum` | new | 512 | 33.52 → 26.05 | 53.08 → 38.15 | 84.66 → 72.75 |
| `mapfile_lines` | previous | 512 | 30.06 → 19.59 | 56.16 → 33.52 | 178.41 → 102.28 |
| `mapfile_lines` | new | 512 | 30.09 → 19.86 | 166.28 → 48.24 | 582.23 → 144.59 |
| `ndjson_irregular_layout_sum` | previous | 240 | 22.51 → 19.92 | 32.47 → 27.57 | 90.12 → 59.69 |
| `ndjson_irregular_layout_sum` | new | 240 | 22.19 → 19.76 | 29.95 → 27.11 | 67.31 → 34.51 |
| `json_changing_layout_sum` | previous | 512 | 26.74 → 23.94 | 38.00 → 32.67 | 79.67 → 73.47 |
| `json_changing_layout_sum` | new | 512 | 26.46 → 23.73 | 36.28 → 31.08 | 61.70 → 65.14 |
| `ndjson_changing_layout_sum` | previous | 512 | 18.31 → 15.70 | 26.41 → 25.11 | 63.87 → 82.68 |
| `ndjson_changing_layout_sum` | new | 512 | 18.05 → 15.41 | 26.48 → 22.99 | 65.02 → 30.89 |

### Wider resampling blocks

The primary intervals above group four consecutive pairs. These checks group 16 pairs to keep longer stretches of slow or fast launches together. Both use 2,000 draws and the same samples. Changes are in milliseconds.

| Workload | Pairs | 95% interval for ΔP95 ms, block 16 | 95% interval for ΔP99 ms, block 16 |
|---|---:|---:|---:|
| `ndjson_spaced_sum` | 1024 | [-16.44, -7.88] | [-160.44, +36.45] |
| `mapfile_lines` | 1024 | [-65.09, -19.52] | [-483.07, -277.45] |
| `json_changing_layout_sum` | 1024 | [-6.41, -2.64] | [-35.91, +18.15] |
| `ndjson_changing_layout_sum` | 1024 | [-4.64, -0.79] | [-139.32, +43.79] |
| `ndjson_dynamic_sum` | 1024 | [-1.58, +0.44] | [-11.13, +9.57] |
| `ndjson_dynamic_sum` (repeat) | 1024 | [-2.34, +1.20] | [-19.47, +4.36] |
| `ndjson_spaced_sum` (repeat) | 1024 | [-12.84, -6.94] | [-61.47, +2.59] |
| `ndjson_changing_layout_sum` (repeat) | 1024 | [-8.02, -3.31] | [-67.31, -10.97] |
| `mapfile_lines` (repeat) | 1024 | [-37.67, -18.30] | [-309.80, +28.05] |

## Smaller controls

These 96-pair comparisons have only one sample at or above P99 per build
unless there are ties. Read the maxima alongside the medians and P95.
The named file uses the same data as dynamic NDJSON on stdin. The
`mapfile_load` control prints only the count and first and last lines.

The load-only median fell 40.0%. The dynamic JSON and changing-tag
controls had higher medians by 3.4% and 1.4% respectively. The median
for a JSON filter with spaces fell 16.3%, while the maximum rose from
626.36 to 879.79 ms. In all three cases the intervals for P95 and
the maximum include zero.

| Workload | Pairs | Median ms | Change | P95 ms | 95% interval for ΔP95 ms | P99 ms | 95% interval for ΔP99 ms | Median CPU ms | CPU P99 ms | Median peak MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `json_dynamic_sum` | 96 | 23.39 → 24.18 | +3.4% | 60.93 → 65.01 | [-32.97, +242.32] | 250.02 → 531.49 | [-185.00, +384.94] | 22.24 → 22.71 | 228.39 → 439.38 | 21.8 → 22.7 |
| `ndjson_varying_tag_sum` | 96 | 11.82 → 11.98 | +1.4% | 18.58 → 18.17 | [-6.00, +22.22] | 33.13 → 217.18 | [-10.55, +191.57] | 10.45 → 10.69 | 30.17 → 136.05 | 6.4 → 7.4 |
| `ndjson_dynamic_file_sum` | 96 | 15.13 → 14.71 | -2.8% | 25.12 → 24.63 | [-65.61, +2.81] | 296.29 → 98.56 | [-243.00, +58.16] | 13.74 → 13.27 | 242.64 → 40.27 | 6.5 → 7.4 |
| `json_cross_sum` | 96 | 34.68 → 30.87 | -11.0% | 51.54 → 44.02 | [-15.52, +57.82] | 70.45 → 214.98 | [-26.43, +146.50] | 33.02 → 29.54 | 69.09 → 192.69 | 21.9 → 23.0 |
| `json_spaced_sum` | 96 | 41.19 → 34.46 | -16.3% | 60.31 → 49.38 | [-67.37, +5.72] | 626.36 → 879.79 | [-325.31, +713.38] | 39.71 → 33.18 | 581.57 → 782.40 | 25.7 → 26.7 |
| `mapfile_load` | 96 | 24.73 → 14.83 | -40.0% | 40.88 → 26.52 | [-41.02, -1.62] | 122.29 → 48.71 | [-93.75, -1.61] | 23.24 → 13.52 | 48.90 → 45.30 | 21.8 → 13.7 |

## Correctness and compatibility

- The full Rust suites passed 2,511 tests with all features and 2,400
  without default features (eight and four ignored). The library suites
  were repeated with one additional cache regression test, giving 933
  and 856 passes. The container uses a child subreaper to collect orphan
  processes. Without it an extra standalone run observed a defunct
  background writer under PID 1 and failed its teardown check.
- Formatting, Clippy with warnings denied in both
  configurations, rustdoc with warnings denied and all 14 Python
  measurement tests passed. The installer and mock remote transport
  suites passed 132 and 97 assertions respectively.
- The release matched Bash 5.2.37 in 47 gate fixtures, 1,288 startup
  cases, 10,716 `mapfile` cases, 34,752 list expansions and 52,200
  `read` cases for each of file and pipe input. All 471
  [printf checks](../scripts/check_printf.py) with `--byte-cases` passed.
  Another 163 old/new `mapfile` comparisons included the complete
  300,000-row output, callbacks, invalid bytes, sparse writes and
  reads across buffer boundaries.
- The [Linux exec audit](../scripts/check_exec_failures.py) matched Bash
  5.2 in 250/250 cases, up from 205/250 on the reference. It checks
  status, stdout and the presence of diagnostics. There are 12 new
  cases for scripts, invalid ELF headers and execute-only files.
  An independent 436-case path search comparison and 190 boundary cases
  also matched. The same 250-case audit against Bash 5.3.15 matched
  208 times. The 42 differences involve a missing interpreter or a
  carriage return in a shebang. Jsh targets the Bash 5.2 status.
- [Background and inherited signals](../scripts/check_background_signals.py)
  improved from 40/59 to 59/59 against Bash 5.2. The tests cover both
  default and ignored `PIPE`, traps, pipelines, child shells and process
  replacement. Temporary background ignores follow Bash 5.2.
- The [script comparison](../scripts/check_literal_startup.py) matched
  `b73edfb` on all 3,023 cases. The Bash probe suite matched 1,267/1,269
  with normal signals and 1,266/1,269 with inherited ignores. Typed `let`
  and JSON object syntax differ. The timing-dependent `SECONDS` check
  differed only in the latter run. An earlier run under load exposed a
  race in Bash 5.2's process-substitution wait probe. In 100 direct
  repetitions with inherited ignores, Bash returned 7 twice in 99 runs
  and −1 twice in one run. Both Jsh builds returned 7 twice in all 100.
- [Numeric projections](../scripts/check_numeric_rows.py) passed 1,296
  comparisons for each of the stable and shuffled layouts. Another 376
  checks covered whitespace, resource limits, malformed input, signal
  interruption and buffer boundaries. Unit tests compare predicted values
  to the ordinary parser after single-byte changes, including both
  repeated fields in a two-column projection.
- The [pipeline verifier](../scripts/check_value_pipelines.py) passed
  5,950 CLI checks, 16,500 group means, 350 mixed averages and medians
  and 2,048 exact mixed sums and means. It also verified 1.1 million
  rows per format under 96 MiB and a 1,048,577-row rank window under
  64 MiB.

## Reproduction

Use separate worktrees and `cargo build --release --all-features --locked`
for each revision. Set `GNU_TIME` if GNU time is outside `/usr/bin/time`.
Use Linux, Python 3.12, `taskset` and four permitted CPU IDs. Start in the
repository root and use a fresh output directory.

```bash
d=docs/performance/ndjson_2026-12-25
bash "$d/run.sh" /path/to/b73edfb /path/to/c819e4a /path/to/662be65 3 4 0 2 results
bash "$d/repeat.sh" /path/to/b73edfb /path/to/c819e4a 3 4 0 2 results/repeat
```

To recompute the archived estimates, run the commands below. Set
`d=results` instead for your own observations.

```bash
d=docs/performance/ndjson_2026-12-25
for name in literal_script quoted_script simple short_script positional_printf many_positionals; do
  python3 scripts/summarize_startup.py --case "$name" "$d"/launch-*.json
done
python3 scripts/summarize_startup.py --case literal_script "$d"/earlier-*.json
for group in launch identical; do
  python3 scripts/summarize_startup.py --case literal_script "$d"/repeat/"$group"-*.json
done
python3 scripts/summarize_pipelines.py "$d"/repeat/dynamic-*.json
python3 scripts/summarize_pipelines.py "$d"/repeat/tail-*.json
for group in spaced main dynamic repeat/dynamic repeat/tail; do
  python3 scripts/summarize_pipelines.py --block-size 16 "$d"/"$group"-*.json
done
for group in shuffled dynamic main controls spaced; do
  python3 scripts/summarize_pipelines.py "$d"/"$group"-*.json
done
```
