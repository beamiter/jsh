# Streaming query memory, launch and tail latency · 2026-12-25

For 300,000 rows of NDJSON, rotating the field order took 15.0% less
time at the median and 12.7% less at P95. The repeat measured 17.5% and
19.9% reductions. Both P95 intervals exclude zero. Single-command peak
memory fell by about 1.1–1.2 MiB across all three NDJSON workloads.
Linux `exec` now matches all 250 cases in the Bash 5.3.15 comparison.

| Workload | Main P99 ms | Change | Repeat P99 ms | Change |
|---|---:|---:|---:|---:|
| Rotating NDJSON | 38.52 → 33.93 | −11.9% | 35.66 → 31.48 | −11.7% |
| Dynamic NDJSON | 23.05 → 21.25 | −7.8% | 25.41 → 49.53 | +95.0% |
| Spaced NDJSON | 95.61 → 75.42 | −21.1% | 42.31 → 35.52 | −16.1% |
| Full `mapfile` output | 108.34 → 132.75 | +22.5% | 115.82 → 99.35 | −14.2% |
| Single-command script | 3.779 → 3.595 | −4.9% | 3.474 → 3.399 | −2.1% |

Every elapsed P99 interval for the table above includes zero. The
rotating and spaced NDJSON estimates stayed lower when omitting any
one main batch. Dynamic NDJSON and full array output changed direction
between runs. Rotating JSON and shuffled NDJSON recorded higher P99
values (+8.0% and +3.7%) despite improvements at the median.

A [longer follow-up](#longer-dynamic-ndjson-follow-up) on dynamic NDJSON
found lower elapsed P99 on each of four CPUs. Across 8,192 new pairs,
the median fell 10.9%, P95 fell 9.3% and P99 fell 9.8% (25.65 → 23.12 ms).
The 95% interval for elapsed P99 change was [−6.03, +0.64] ms. The P95
and CPU P99 intervals were entirely below zero. Using the same executable
under both labels gave a 2.0% difference at P99 over 4,096 pairs.
The dynamic query is faster in typical runs. Its elapsed P99 still varies.

The totals include 60,576 main pairs, 13,696 repeat pairs and 12,288
additional dynamic pairs, with 576 separate memory measurements.
Each series has its own table below. No estimates combine wait methods.

## What changed

- In a fresh CLI a single stream reader, optional `where` field
  comparison and numeric consumer can run without constructing a full
  shell environment. Jsh still parses the whole program. Only literal
  arguments and builtins without a system-command routing rule qualify.
  Dynamic arguments, redirects, shell options and longer programs keep
  ordinary execution. Both paths use the same signatures, readers,
  arithmetic, input limits, signal checks and output writer.
- On rotating records the scanner keeps the successful prediction in
  the loop. An unexpected record goes through a separate recheck. A
  missing or nonnumeric field can be followed by a new integer layout
  within the learning budget. A byte suffices for positions within the
  96-byte validation window. Every record still has to validate.
- A complete numeric reduction can consume matching filtered NDJSON
  rows inside the reader. A lazy consumer still stops at the first match.
  The accumulator keeps integer sums and means in 128 bits until a
  floating-point term requires the general representation. A short
  partial record at the end of a 64 KiB read can share the next read's
  storage, avoiding a jump in buffer capacity to 128 KiB.
- The script launcher borrows local paths and handles header comments
  before a single literal builtin. A final `"$@"` after a `printf`
  format can use the original positional slice without moving it.
- On Linux, `exec` checks for a readable shebang after the kernel
  reports a missing path. It prints the interpreter name with visible
  control characters and returns 126, as in Bash 5.3. The setting
  `JSH_EXEC_COMPAT=5.2` keeps 127 for that case. Both modes report 127
  for missing programs and dangling links.

## Measurement

Arrows compare `bab53ed` with the release built from `578501b` unless
otherwise indicated. The previous executable was built from `c819e4a`.
The only intervening change under `src/` through `bab53ed` added a
unit test. The changes under `src/` since `578501b` for this study
also affect only tests. All binaries used Rust 1.100.1 with all features,
locked dependencies and release optimization. The
[raw observations](performance/streaming_2026-12-25/) retain the binary
SHA-256 digests. A [batch log](performance/streaming_2026-12-25/timing.txt)
tracks UTC start times and cgroup throttling counters. The Linux x86-64
VM reported AMD EPYC 9V74, a four-CPU quota and Python 3.12.14.
Batches ran on logical CPUs 3, 4, 0 and 2 in order.

The case name and batch seed determine the order of launches
(11501 through 11504). The first build is randomized with two starts per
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
Peak memory reflects the entire process. The main pipeline series uses a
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
arguments, including one empty string. The CLI can now borrow those positional values directly.
Both builds already recognize the single-quoted literal file and the
other positional cases.

The earlier reference and identical-binary comparisons below use 3,200
observations per label (800 pairs per CPU). Their P99 is the 33rd slowest.

Two additional cases help isolate setup. `commented_script` prints the
same bytes as `literal_script` with a header comment and a comment after
the arguments. `stream_query` filters and sums a file with three NDJSON
records, including a duplicate key. The small input keeps process and
query setup visible. File generation is outside the timer.

The median improved 4.9% for the commented script and 4.1% for the
short stream query. Script P99 results varied by case. The unquoted
`true` command and the ordinary positional `printf` both had higher P99
estimates. The identical-binary script control in the repeat section
also showed variation (+2.3% at P99).

| Workload | Pairs | Median ms | P95 ms | 95% interval for ΔP95 ms | P99 ms | P99 change | 95% interval for ΔP99 ms | CPU median ms | CPU P99 ms | 95% interval for CPU ΔP99 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `literal_script` | 6400 | 1.237 → 1.237 | 2.250 → 2.208 | [-0.124, +0.058] | 3.779 → 3.595 | -4.9% | [-0.520, +0.156] | 1.046 → 1.054 | 3.110 → 3.038 | [-0.245, +0.022] |
| `quoted_script` | 6400 | 1.271 → 1.281 | 2.579 → 2.608 | [-0.099, +0.188] | 4.124 → 4.193 | +1.7% | [-0.166, +0.346] | 1.079 → 1.085 | 3.646 → 3.607 | [-0.357, +0.343] |
| `simple` | 6400 | 1.173 → 1.177 | 1.873 → 1.909 | [-0.076, +0.091] | 3.410 → 3.541 | +3.8% | [-0.362, +0.489] | 1.000 → 1.004 | 2.868 → 2.820 | [-0.346, +0.266] |
| `short_script` | 6400 | 1.368 → 1.358 | 2.363 → 2.317 | [-0.152, +0.074] | 3.767 → 3.650 | -3.1% | [-0.356, +0.080] | 1.187 → 1.175 | 3.321 → 3.239 | [-0.372, +0.119] |
| `positional_printf` | 6400 | 1.227 → 1.232 | 2.101 → 2.108 | [-0.053, +0.119] | 3.488 → 3.615 | +3.6% | [-0.143, +0.463] | 1.040 → 1.045 | 3.036 → 3.089 | [-0.205, +0.321] |
| `many_positionals` | 6400 | 2.350 → 2.326 | 4.024 → 3.972 | [-0.180, +0.097] | 5.767 → 5.453 | -5.4% | [-0.759, +0.123] | 1.928 → 1.910 | 4.691 → 4.415 | [-0.513, +0.011] |
| `commented_script` | 6400 | 1.274 → 1.212 | 1.992 → 1.950 | [-0.102, +0.021] | 3.385 → 3.135 | -7.4% | [-0.687, +0.003] | 1.088 → 1.031 | 2.990 → 2.728 | [-0.500, +0.114] |
| `stream_query` | 6400 | 1.478 → 1.417 | 2.618 → 2.536 | [-0.209, +0.041] | 4.262 → 4.012 | -5.9% | [-0.682, +0.285] | 1.279 → 1.218 | 3.667 → 3.593 | [-0.583, +0.223] |

### Earlier script baseline

Here the reference is `b73edfb`. The new executable is unchanged.
The 800 pairs per CPU use a separate measurement window and are
excluded from the comparison against `bab53ed`.

| Workload | Pairs | Median ms | P95 ms | 95% interval for ΔP95 ms | P99 ms | P99 change | 95% interval for ΔP99 ms | CPU median ms | CPU P99 ms | 95% interval for CPU ΔP99 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `literal_script` | 3200 | 1.247 → 1.223 | 2.622 → 2.673 | [-0.168, +0.229] | 5.436 → 4.562 | -16.1% | [-3.005, +0.459] | 1.054 → 1.042 | 3.672 → 3.504 | [-1.206, +0.422] |

## How much memory does the one-shot path save?

A separate [memory check](performance/streaming_2026-12-25/memory.json)
ran three releases against exactly the same inputs. Each of 32 rounds
per workload shuffled six commands. The single query is the benchmark
command. The stateful form inserts `:; ` before it, forcing normal shell
execution without consuming any rows. All 576 process outputs were
checked. These samples are excluded from the latency series.

Median peak RSS in KiB, measured by GNU time on CPU 0

| Input | `b73edfb` single | Stateful | `bab53ed` single | Stateful | `578501b` single | Stateful |
|---|---:|---:|---:|---:|---:|---:|
| Rotating | 6,798 | 6,916 | 7,604 | 7,664 | 6,384 | 7,334 |
| Dynamic | 6,800 | 6,856 | 7,560 | 7,630 | 6,334 | 7,366 |
| Spaced | 6,824 | 6,862 | 7,522 | 7,602 | 6,418 | 7,492 |

For these single commands the new medians are below both earlier
builds. Within the same new executable, the stateful form used
950–1,074 KiB more. The stateful numbers are lower than `bab53ed`
but still above `b73edfb`. Peak RSS counts resident code as well as
data. These differences cannot be attributed to heap usage alone.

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

| Workload | Pairs | Median ms | Change | P95 ms | 95% interval for ΔP95 ms | P99 ms | 95% interval for ΔP99 ms | Median CPU ms | CPU P99 ms | 95% interval for CPU ΔP99 ms | Median peak MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `ndjson_irregular_layout_sum` | 480 | 18.39 → 16.33 | -11.2% | 23.74 → 21.03 | [-3.85, -0.77] | 31.39 → 32.56 | [-74.47, +38.84] | 17.12 → 15.04 | 29.96 → 27.05 | [-33.71, +48.40] | 7.4 → 6.2 |
| `ndjson_dynamic_sum` | 1024 | 12.23 → 11.17 | -8.7% | 17.50 → 15.98 | [-2.53, -0.84] | 23.05 → 21.25 | [-3.73, +4.54] | 10.98 → 9.88 | 20.32 → 17.96 | [-3.67, -0.16] | 7.4 → 6.2 |
| `mapfile_lines` | 1024 | 19.53 → 19.54 | +0.1% | 30.65 → 31.96 | [-2.14, +8.21] | 108.34 → 132.75 | [-180.16, +103.02] | 18.16 → 18.29 | 99.88 → 110.83 | [-127.82, +68.25] | 13.6 → 13.5 |
| `json_changing_layout_sum` | 1024 | 23.68 → 22.95 | -3.1% | 37.21 → 36.85 | [-3.44, +1.86] | 64.64 → 69.79 | [-22.20, +42.18] | 22.35 → 21.68 | 51.24 → 50.15 | [-17.88, +17.95] | 24.4 → 24.2 |
| `ndjson_changing_layout_sum` | 1024 | 14.64 → 12.44 | -15.0% | 20.45 → 17.85 | [-4.00, -1.23] | 38.52 → 33.93 | [-39.01, +8.63] | 13.37 → 11.17 | 32.57 → 26.10 | [-14.08, +5.06] | 7.4 → 6.2 |
| `ndjson_spaced_sum` | 1024 | 23.47 → 20.57 | -12.3% | 34.83 → 32.26 | [-6.03, +0.47] | 95.61 → 75.42 | [-52.92, +5.17] | 22.15 → 19.34 | 77.36 → 57.99 | [-38.40, +4.24] | 7.4 → 6.3 |

## Independent checks of startup and pipeline tails

After all four main batches, the same executables ran in reverse CPU
order (2, 0, 4, 3). Seeds 11601 through 11604 determine pair order.
The startup control uses seeds 11701 through 11704 with the new
executable under both labels. The order of these two startup tests
alternates across batches. Neither series adjusts for control results.

The pipeline repeat uses a blocking wait in a new session with a
120-second alarm per launch. The main series uses Python's normal
timeout, which can poll for process exit after the stderr pipe closes.
Both methods include GNU time and check output. The wait method, CPU
order and time window changed together. The repeat tests whether the
direction holds under those conditions. It cannot isolate the effect of
one factor. Each workload retains 1,024 pairs per series and its own
intervals. The summary tool rejects a mix of wait methods.

### Second comparison of script startup

| Workload | Pairs | Median ms | P95 ms | 95% interval for ΔP95 ms | P99 ms | P99 change | 95% interval for ΔP99 ms | CPU median ms | CPU P99 ms | 95% interval for CPU ΔP99 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `literal_script` | 6400 | 1.155 → 1.163 | 1.871 → 1.933 | [-0.030, +0.148] | 3.474 → 3.399 | -2.1% | [-0.580, +0.300] | 0.985 → 0.991 | 2.469 → 2.570 | [-0.179, +0.532] |

### Same binary as both old and new

| Workload | Pairs | Median ms | P95 ms | 95% interval for ΔP95 ms | P99 ms | P99 change | 95% interval for ΔP99 ms | CPU median ms | CPU P99 ms | 95% interval for CPU ΔP99 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `literal_script` | 3200 | 1.151 → 1.160 | 1.775 → 1.821 | [-0.052, +0.137] | 3.088 → 3.158 | +2.3% | [-0.259, +0.365] | 0.981 → 0.989 | 2.363 → 2.311 | [-0.430, +0.253] |

### Second comparison of NDJSON and full array output

| Workload | Pairs | Median ms | Change | P95 ms | 95% interval for ΔP95 ms | P99 ms | 95% interval for ΔP99 ms | Median CPU ms | CPU P99 ms | 95% interval for CPU ΔP99 ms | Median peak MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `ndjson_dynamic_sum` | 1024 | 11.03 → 9.85 | -10.6% | 15.50 → 14.49 | [-2.09, +0.20] | 25.41 → 49.53 | [-5.87, +39.86] | 10.71 → 9.55 | 22.50 → 38.24 | [-6.97, +30.53] | 7.4 → 6.2 |
| `ndjson_spaced_sum` | 1024 | 22.68 → 19.60 | -13.6% | 30.81 → 26.73 | [-5.32, -2.79] | 42.31 → 35.52 | [-24.14, +0.51] | 22.32 → 19.27 | 37.70 → 33.67 | [-13.58, +0.23] | 7.4 → 6.3 |
| `ndjson_changing_layout_sum` | 1024 | 13.95 → 11.50 | -17.5% | 21.24 → 17.01 | [-5.73, -2.23] | 35.66 → 31.48 | [-18.52, +11.14] | 13.57 → 11.15 | 29.50 → 25.98 | [-9.71, +8.81] | 7.4 → 6.2 |
| `mapfile_lines` | 1024 | 17.57 → 17.54 | -0.1% | 32.14 → 32.57 | [-5.97, +4.05] | 115.82 → 99.35 | [-129.37, +109.17] | 17.16 → 17.15 | 89.71 → 81.92 | [-82.39, +87.65] | 13.7 → 13.5 |

## Longer dynamic NDJSON follow-up

The first two series gave opposite P99 results. In the repeat, 8 old
and 14 new processes exceeded 30 ms. P99 selects the 11th slowest.
CPU P99 also rose, from 22.50 to 38.24 ms. The samples alone cannot
establish what caused these delays.

After seeing that reversal, we scheduled 16 more batches with the
blocking wait and the same input. Each batch compared both builds in
512 pairs and ran the new executable under both labels for 256 pairs
in an adjacent time window. The order of the two tests alternated.
Seeds 11801–11816 drive the comparison and 11901–11916 the control.
The same four CPUs each occupied each position once in a four-cycle
rotation. The P99 ranks are now the 82nd and 41st slowest, respectively.
Both series are reported separately from the original repeat.

### Previous vs new

| Workload | Pairs | Median ms | Change | P95 ms | 95% interval for ΔP95 ms | P99 ms | 95% interval for ΔP99 ms | Median CPU ms | CPU P99 ms | 95% interval for CPU ΔP99 ms | Median peak MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `ndjson_dynamic_sum` | 8192 | 11.54 → 10.29 | -10.9% | 16.67 → 15.12 | [-2.04, -1.19] | 25.65 → 23.12 | [-6.03, +0.64] | 11.23 → 9.97 | 24.02 → 21.21 | [-5.39, -0.50] | 7.4 → 6.2 |

### New vs same new executable

| Workload | Pairs | Median ms | Change | P95 ms | 95% interval for ΔP95 ms | P99 ms | 95% interval for ΔP99 ms | Median CPU ms | CPU P99 ms | 95% interval for CPU ΔP99 ms | Median peak MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `ndjson_dynamic_sum` | 4096 | 9.85 → 9.88 | +0.3% | 14.03 → 14.03 | [-0.42, +0.55] | 26.06 → 25.54 | [-7.88, +3.79] | 9.55 → 9.58 | 22.80 → 22.80 | [-5.02, +3.47] | 6.2 → 6.2 |

### Slow dynamic NDJSON runs across all series

Counts use strict thresholds in milliseconds. The last two columns show how much CPU time each process used, including GNU time. Thresholds were chosen after the repeat. None of these samples were removed from percentile calculations.

| Series | Pairs | Wall >30 | Wall >50 | Wall >100 | CPU >30 | CPU >50 |
|---|---:|---:|---:|---:|---:|---:|
| Main | 1024 | 4 → 5 | 1 → 1 | 0 → 0 | 1 → 1 | 0 → 0 |
| Repeat | 1024 | 8 → 14 | 3 → 10 | 0 → 0 | 8 → 12 | 1 → 6 |
| Previous vs new | 8192 | 59 → 57 | 34 → 28 | 4 → 4 | 52 → 39 | 13 → 12 |
| New vs same new executable | 4096 | 33 → 25 | 22 → 18 | 2 → 4 | 26 → 23 | 9 → 8 |

### Follow-up by CPU

Each CPU ran four nonconsecutive batches with 512 comparison pairs and 256 identical-executable pairs per batch. Each cell gives elapsed time in ms across all four batches on that CPU.

| CPU | Comparison median | Comparison P95 | Comparison P99 | Identical median | Identical P95 | Identical P99 |
|---|---:|---:|---:|---:|---:|---:|
| 3 | 11.24 → 10.08 | 15.82 → 14.49 | 22.73 → 20.85 | 9.73 → 9.79 | 13.18 → 13.11 | 23.07 → 25.90 |
| 4 | 11.81 → 10.55 | 17.07 → 15.44 | 25.32 → 24.53 | 9.75 → 9.80 | 14.25 → 13.63 | 36.74 → 23.26 |
| 0 | 11.36 → 10.09 | 15.83 → 14.13 | 23.01 → 20.69 | 10.05 → 10.03 | 15.23 → 15.31 | 22.30 → 24.32 |
| 2 | 11.81 → 10.50 | 18.32 → 16.23 | 29.69 → 24.05 | 9.87 → 9.94 | 13.21 → 13.98 | 25.34 → 21.54 |

## Variation by CPU and time window

The columns follow the original run order. The second table counts slow
launches in the same main series. A pair in its final column exceeded
100 ms under both builds. Those counts describe the samples without
identifying the source of a delay.

| Workload | Rank | Batch 1 · CPU 3 | Batch 2 · CPU 4 | Batch 3 · CPU 0 | Batch 4 · CPU 2 |
|---|---:|---:|---:|---:|---:|
| `ndjson_dynamic_sum` | P50 | 12.33 → 11.37 | 13.79 → 12.86 | 12.20 → 10.94 | 11.29 → 10.27 |
| `ndjson_dynamic_sum` | P95 | 16.87 → 15.38 | 20.91 → 18.99 | 16.62 → 14.32 | 13.08 → 12.57 |
| `ndjson_dynamic_sum` | P99 | 22.48 → 37.76 | 24.79 → 21.30 | 34.52 → 21.05 | 15.31 → 16.24 |
| `ndjson_spaced_sum` | P50 | 22.32 → 19.74 | 26.01 → 22.41 | 23.59 → 20.68 | 22.75 → 19.80 |
| `ndjson_spaced_sum` | P95 | 32.41 → 27.59 | 36.39 → 34.90 | 36.90 → 32.03 | 28.28 → 28.20 |
| `ndjson_spaced_sum` | P99 | 93.77 → 64.05 | 55.73 → 79.28 | 95.61 → 89.40 | 130.85 → 79.82 |
| `mapfile_lines` | P50 | 21.78 → 22.13 | 19.05 → 18.97 | 20.25 → 20.32 | 17.62 → 17.29 |
| `mapfile_lines` | P95 | 41.13 → 53.01 | 27.05 → 30.02 | 30.94 → 28.95 | 25.83 → 25.83 |
| `mapfile_lines` | P99 | 115.43 → 207.55 | 192.58 → 132.75 | 330.30 → 79.93 | 103.31 → 52.51 |
| `json_changing_layout_sum` | P50 | 24.02 → 23.33 | 23.02 → 22.09 | 23.70 → 23.36 | 23.86 → 23.26 |
| `json_changing_layout_sum` | P95 | 42.36 → 39.27 | 33.83 → 30.60 | 41.35 → 41.07 | 35.55 → 33.51 |
| `json_changing_layout_sum` | P99 | 147.50 → 190.49 | 59.84 → 56.30 | 66.54 → 73.80 | 57.67 → 51.11 |
| `ndjson_changing_layout_sum` | P50 | 14.67 → 12.78 | 14.64 → 12.17 | 13.97 → 12.00 | 14.92 → 12.65 |
| `ndjson_changing_layout_sum` | P95 | 21.33 → 21.07 | 20.18 → 16.47 | 22.61 → 19.23 | 19.74 → 16.68 |
| `ndjson_changing_layout_sum` | P99 | 71.60 → 51.86 | 33.96 → 36.23 | 51.73 → 33.93 | 23.59 → 18.97 |
| `ndjson_irregular_layout_sum` | P50 | 18.18 → 16.05 | 19.04 → 16.84 | 18.10 → 16.29 | 17.77 → 16.41 |
| `ndjson_irregular_layout_sum` | P95 | 22.66 → 19.23 | 24.02 → 21.49 | 23.20 → 20.74 | 23.87 → 22.32 |
| `ndjson_irregular_layout_sum` | P99 | 28.21 → 25.81 | 30.97 → 28.38 | 25.92 → 31.97 | 31.39 → 46.61 |
| `literal_script` | P99 | 3.922 → 3.400 | 3.982 → 4.050 | 3.414 → 3.197 | 3.915 → 3.992 |
| `quoted_script` | P99 | 4.087 → 3.909 | 4.238 → 4.250 | 4.281 → 4.817 | 3.328 → 3.257 |
| `simple` | P99 | 2.852 → 3.034 | 3.115 → 2.608 | 4.063 → 3.932 | 4.122 → 4.398 |
| `short_script` | P99 | 2.895 → 2.918 | 3.354 → 2.796 | 3.828 → 3.618 | 4.324 → 4.206 |
| `positional_printf` | P99 | 2.943 → 3.366 | 3.195 → 3.288 | 3.734 → 3.123 | 3.751 → 4.069 |
| `many_positionals` | P99 | 6.438 → 5.974 | 4.208 → 4.010 | 5.209 → 5.009 | 5.883 → 5.826 |
| `commented_script` | P99 | 2.544 → 2.194 | 3.850 → 3.418 | 2.892 → 2.358 | 4.162 → 4.064 |
| `stream_query` | P99 | 5.027 → 4.853 | 2.398 → 2.479 | 3.811 → 3.678 | 4.445 → 4.416 |

| Workload | Pairs | >100 ms | >200 ms | >400 ms | Worst ms | Both >100 ms in same round |
|---|---:|---:|---:|---:|---:|---:|
| `ndjson_dynamic_sum` | 1024 | 0 → 0 | 0 → 0 | 0 → 0 | 57.63 → 55.20 | 0 |
| `ndjson_spaced_sum` | 1024 | 10 → 6 | 1 → 2 | 0 → 0 | 252.43 → 288.15 | 3 |
| `mapfile_lines` | 1024 | 14 → 14 | 7 → 7 | 2 → 2 | 486.34 → 547.31 | 4 |
| `json_changing_layout_sum` | 1024 | 5 → 7 | 1 → 3 | 0 → 0 | 298.46 → 366.81 | 1 |
| `ndjson_changing_layout_sum` | 1024 | 3 → 1 | 0 → 1 | 0 → 0 | 160.61 → 333.69 | 1 |

### P99 sensitivity to individual batches

Each column omits one entire batch and recomputes the pooled P99 change from the other three. Negative values indicate less elapsed time. The columns overlap and are descriptive only.

| Workload | Omit 1 | Omit 2 | Omit 3 | Omit 4 |
|---|---:|---:|---:|---:|
| `json_changing_layout_sum` | -6.4% | +29.8% | +8.5% | +15.9% |
| `ndjson_changing_layout_sum` | -15.7% | -34.4% | -4.6% | -30.0% |
| `ndjson_dynamic_sum` | -8.5% | +1.2% | -7.6% | -8.3% |
| `ndjson_spaced_sum` | -21.1% | -25.5% | -25.5% | -19.6% |
| `ndjson_irregular_layout_sum` | +3.7% | +48.5% | +3.7% | +3.2% |
| `mapfile_lines` | -23.2% | +74.6% | +74.6% | -2.7% |
| `literal_script` | -0.2% | -10.4% | -4.8% | -6.5% |
| `quoted_script` | +2.6% | +2.0% | -2.7% | +2.1% |
| `simple` | +2.2% | +4.4% | +0.9% | +1.2% |
| `short_script` | -5.3% | -4.5% | -2.6% | -7.5% |
| `positional_printf` | +3.2% | +3.3% | +12.6% | +1.9% |
| `many_positionals` | -3.6% | -6.4% | -3.7% | -5.5% |
| `commented_script` | -10.7% | -8.7% | -8.4% | -13.6% |
| `stream_query` | -7.4% | -2.4% | -1.0% | -5.5% |

### CPU time in the slowest launches

Each row selects the 11 slowest elapsed samples per build out of 1,024. The second column of measurements uses CPU time from those exact same processes. The last two columns count pairs above fixed thresholds in both builds at once, across all 1,024 pairs. This is descriptive. Elapsed minus CPU time cannot distinguish the scheduler, file I/O and waiting for process exit.

| Workload | Series | Median elapsed ms among slowest 11 | Their median CPU ms | Both >50 ms | Both >100 ms |
|---|---:|---:|---:|---:|---:|
| `ndjson_changing_layout_sum` | Main | 69.05 → 44.58 | 40.18 → 32.30 | 1 | 1 |
| `ndjson_changing_layout_sum` | Repeat | 52.07 → 52.32 | 38.02 → 39.71 | 1 | 0 |
| `ndjson_dynamic_sum` | Main | 24.79 → 27.28 | 21.50 → 17.83 | 0 | 0 |
| `ndjson_dynamic_sum` | Repeat | 40.46 → 62.78 | 33.44 → 52.56 | 1 | 0 |
| `ndjson_spaced_sum` | Main | 130.17 → 100.78 | 95.31 → 69.55 | 10 | 3 |
| `ndjson_spaced_sum` | Repeat | 59.66 → 41.96 | 48.04 → 36.23 | 0 | 0 |
| `mapfile_lines` | Main | 312.90 → 207.55 | 227.43 → 163.19 | 12 | 4 |
| `mapfile_lines` | Repeat | 232.22 → 210.70 | 179.31 → 153.80 | 9 | 2 |

### Sensitivity to launch order

The two rows for each workload split the same observations by which build started first. All times are in milliseconds.

| Workload | First | Pairs | Median ms | P95 ms | P99 ms |
|---|---:|---:|---:|---:|---:|
| `literal_script` | previous | 3200 | 1.229 → 1.245 | 2.213 → 2.293 | 3.785 → 3.531 |
| `literal_script` | new | 3200 | 1.246 → 1.228 | 2.300 → 2.131 | 3.714 → 3.894 |
| `quoted_script` | previous | 3200 | 1.263 → 1.294 | 2.584 → 2.580 | 4.124 → 4.068 |
| `quoted_script` | new | 3200 | 1.279 → 1.268 | 2.554 → 2.698 | 4.090 → 4.239 |
| `simple` | previous | 3200 | 1.166 → 1.181 | 1.845 → 1.910 | 3.399 → 3.356 |
| `simple` | new | 3200 | 1.179 → 1.172 | 1.893 → 1.899 | 3.447 → 3.587 |
| `short_script` | previous | 3200 | 1.356 → 1.374 | 2.207 → 2.385 | 3.593 → 3.717 |
| `short_script` | new | 3200 | 1.379 → 1.341 | 2.485 → 2.251 | 3.961 → 3.562 |
| `positional_printf` | previous | 3200 | 1.220 → 1.236 | 2.044 → 2.085 | 3.320 → 3.615 |
| `positional_printf` | new | 3200 | 1.234 → 1.230 | 2.151 → 2.178 | 3.553 → 3.602 |
| `many_positionals` | previous | 3200 | 2.344 → 2.355 | 4.024 → 3.984 | 5.747 → 5.513 |
| `many_positionals` | new | 3200 | 2.352 → 2.303 | 4.007 → 3.950 | 5.776 → 5.358 |
| `commented_script` | previous | 3200 | 1.263 → 1.221 | 1.998 → 1.946 | 3.405 → 3.137 |
| `commented_script` | new | 3200 | 1.284 → 1.206 | 1.967 → 1.950 | 3.307 → 3.121 |
| `stream_query` | previous | 3200 | 1.458 → 1.442 | 2.600 → 2.590 | 4.088 → 3.990 |
| `stream_query` | new | 3200 | 1.500 → 1.400 | 2.625 → 2.470 | 4.340 → 4.012 |
| `ndjson_dynamic_sum` | previous | 512 | 12.24 → 11.22 | 17.34 → 15.94 | 22.48 → 19.81 |
| `ndjson_dynamic_sum` | new | 512 | 12.19 → 11.09 | 17.91 → 16.15 | 23.23 → 22.86 |
| `ndjson_spaced_sum` | previous | 512 | 23.36 → 20.57 | 35.05 → 32.03 | 79.06 → 64.05 |
| `ndjson_spaced_sum` | new | 512 | 23.54 → 20.57 | 33.61 → 33.35 | 130.17 → 79.28 |
| `mapfile_lines` | previous | 512 | 19.66 → 19.54 | 31.44 → 34.01 | 142.78 → 189.17 |
| `mapfile_lines` | new | 512 | 19.43 → 19.55 | 30.65 → 30.71 | 102.02 → 94.66 |
| `ndjson_irregular_layout_sum` | previous | 240 | 18.43 → 16.42 | 23.74 → 21.03 | 65.54 → 32.56 |
| `ndjson_irregular_layout_sum` | new | 240 | 18.32 → 16.29 | 23.74 → 20.74 | 30.97 → 26.28 |
| `json_changing_layout_sum` | previous | 512 | 23.60 → 22.96 | 36.63 → 36.85 | 67.61 → 68.53 |
| `json_changing_layout_sum` | new | 512 | 23.79 → 22.91 | 37.26 → 37.08 | 60.16 → 73.80 |
| `ndjson_changing_layout_sum` | previous | 512 | 14.60 → 12.43 | 20.19 → 17.45 | 52.87 → 30.04 |
| `ndjson_changing_layout_sum` | new | 512 | 14.64 → 12.47 | 21.24 → 17.97 | 35.60 → 36.79 |

### Wider resampling blocks

The primary intervals above group four consecutive pairs. These checks group 16 pairs to keep longer stretches of slow or fast launches together. Both use 2,000 draws and the same samples. Changes are in milliseconds.

| Workload | Pairs | 95% interval for ΔP95 ms, block 16 | 95% interval for ΔP99 ms, block 16 |
|---|---:|---:|---:|
| `ndjson_spaced_sum` | 1024 | [-6.28, +0.62] | [-52.23, +4.64] |
| `mapfile_lines` | 1024 | [-1.99, +7.91] | [-171.37, +104.16] |
| `json_changing_layout_sum` | 1024 | [-3.22, +1.70] | [-23.44, +41.60] |
| `ndjson_changing_layout_sum` | 1024 | [-4.20, -1.02] | [-37.67, +8.58] |
| `ndjson_dynamic_sum` | 1024 | [-2.54, -0.89] | [-3.42, +4.12] |
| `ndjson_dynamic_sum` (repeat) | 1024 | [-2.13, +0.31] | [-3.65, +39.93] |
| `ndjson_spaced_sum` (repeat) | 1024 | [-5.20, -3.19] | [-24.14, +1.28] |
| `ndjson_changing_layout_sum` (repeat) | 1024 | [-5.74, -2.11] | [-18.17, +9.12] |
| `mapfile_lines` (repeat) | 1024 | [-5.15, +4.12] | [-108.06, +109.17] |

## Smaller controls

These 96-pair comparisons have only one sample at or above P99 per build
unless there are ties. Read the maxima alongside the medians and P95.
The named file uses the same data as dynamic NDJSON on stdin. The
`mapfile_load` control prints only the count and first and last lines.

| Workload | Pairs | Median ms | Change | P95 ms | 95% interval for ΔP95 ms | P99 ms | 95% interval for ΔP99 ms | Median CPU ms | CPU P99 ms | 95% interval for CPU ΔP99 ms | Median peak MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `json_dynamic_sum` | 96 | 20.49 → 20.78 | +1.4% | 44.06 → 37.42 | [-36.15, +13.37] | 270.83 → 83.67 | [-187.16, +13.37] | 19.15 → 19.42 | 215.73 → 56.66 | [-159.07, -6.67] | 22.6 → 22.4 |
| `ndjson_varying_tag_sum` | 96 | 10.03 → 8.80 | -12.3% | 13.10 → 11.40 | [-2.44, -1.01] | 16.13 → 13.03 | [-4.59, -0.37] | 8.77 → 7.64 | 14.67 → 11.67 | [-4.58, -0.98] | 7.4 → 6.2 |
| `ndjson_dynamic_file_sum` | 96 | 12.02 → 11.30 | -5.9% | 15.69 → 14.65 | [-2.50, +0.13] | 18.63 → 16.82 | [-3.29, +1.01] | 10.70 → 9.96 | 17.37 → 16.17 | [-3.11, +1.69] | 7.4 → 6.4 |
| `json_cross_sum` | 96 | 26.99 → 26.23 | -2.8% | 35.58 → 36.78 | [-19.24, +34.50] | 81.40 → 87.69 | [-41.65, +39.31] | 25.62 → 25.11 | 46.98 → 51.72 | [-10.16, +17.52] | 23.0 → 22.7 |
| `json_spaced_sum` | 96 | 29.62 → 29.96 | +1.1% | 39.32 → 43.98 | [-5.85, +30.65] | 52.56 → 74.62 | [-2.88, +32.39] | 28.30 → 28.44 | 51.22 → 55.07 | [-10.68, +7.49] | 26.7 → 26.4 |
| `mapfile_load` | 96 | 13.31 → 12.88 | -3.2% | 17.66 → 17.86 | [-1.79, +2.54] | 43.62 → 65.94 | [-25.77, +47.28] | 11.97 → 11.62 | 17.17 → 24.23 | [-0.70, +7.36] | 13.6 → 13.4 |

## Correctness and compatibility

- The Rust suites passed 2,523 tests with all features and 2,412 without
  default features. Eight and four tests respectively were ignored. Both
  runs used a child subreaper since this container uses `tail` as PID 1.
  An earlier library run without a subreaper flagged a terminated writer
  still listed as a zombie. After a test-only fix, the all-feature
  library suite passed all 941 active tests without a subreaper. The
  Linux test still checks live writers and falls back to its original
  signal probe when procfs is unavailable.
- Formatting, Clippy with warnings denied in both configurations, rustdoc
  with warnings denied and all 18 Python timing tests passed. The
  installer and mock transport suites passed 132 and 97 assertions.
- The [one-shot stream checks](../scripts/check_stream_startup.py)
  compared 524 data cases and 45 signal and output-error cases with both
  the full shell and the previous build. Status, stdout and stderr agreed
  in all three runs. A signal test waits for the child to read its first
  byte before sending the signal. It keeps stdin open until the shell
  exits. Strict readers at the 64 MiB stdin boundary produced a complete
  answer. One extra byte produced status 1 and no result, with and
  without a field predicate.
- The [pipeline verifier](../scripts/check_value_pipelines.py) passed
  5,950 CLI checks, 16,500 group means, 350 mixed averages and medians
  and 2,048 exact mixed sums and means in grouped and adjacent summaries. It also verified 1.1 million
  rows per format under 96 MiB and a 1,048,577-row rank window under
  64 MiB. The [numeric row checks](../scripts/check_numeric_rows.py)
  matched the previous build in 1,296 cases each for stable and shuffled
  layouts. Another 376 comparisons covered whitespace, malformed input,
  signals, limits and buffer boundaries.
- The [Linux exec audit](../scripts/check_exec_failures.py) checks
  exit status, stdout and whether a diagnostic was present. The default
  mode passed 250/250 against Bash 5.3.15, up from 208/250. Against
  Bash 5.2.37 the default passes 208/250 and `--exec-compat 5.2` passes
  250/250. All 42 differences concern missing shebang interpreters or
  CRLF. A further 156 cases matched in each corresponding mode, including
  unreadable scripts and executables with a missing ELF loader.
- Jsh matched Bash 5.2.37 in all 47 gate fixtures, 1,288 startup option
  cases, 10,716 `mapfile` cases, 34,752 list expansions and 52,200
  `read` cases each with file and pipe input. All 471 `printf` checks
  passed, as did 59 background and inherited signal cases against each
  Bash version. The [literal startup comparison](../scripts/check_literal_startup.py)
  matched the old build in 3,104 cases.
- The larger Bash probe suite matched 1,267/1,269 with normal signals
  and also with inherited ignores. Jsh keeps its typed `let` binding
  and JSON object literal syntax.

## Reproduction

Use separate worktrees and `cargo build --release --all-features --locked`
for each revision. Set `GNU_TIME` if GNU time is outside `/usr/bin/time`.
Use Linux, Python 3.12, `taskset` and four permitted CPU IDs. Start in the
repository root and use a fresh output directory.

```bash
d=docs/performance/streaming_2026-12-25
bash "$d/run.sh" /path/to/bab53ed /path/to/578501b /path/to/b73edfb 3 4 0 2 results
bash "$d/repeat.sh" /path/to/bab53ed /path/to/578501b 3 4 0 2 results/repeat
bash "$d/dynamic.sh" /path/to/bab53ed /path/to/578501b 3 4 0 2 results/long
taskset -c 0 python3 "$d/memory.py" /path/to/b73edfb /path/to/bab53ed /path/to/578501b memory.json
```

To recompute the archived estimates, run the commands below. Set
`d=results` instead for your own observations.

```bash
d=docs/performance/streaming_2026-12-25
for name in literal_script quoted_script simple short_script positional_printf many_positionals commented_script stream_query; do
  python3 scripts/summarize_startup.py --case "$name" "$d"/launch-*.json
done
python3 scripts/summarize_startup.py --case literal_script "$d"/earlier-*.json
for group in launch identical; do
  python3 scripts/summarize_startup.py --case literal_script "$d"/repeat/"$group"-*.json
done
python3 scripts/summarize_pipelines.py "$d"/repeat/dynamic-*.json
python3 scripts/summarize_pipelines.py "$d"/repeat/tail-*.json
python3 scripts/summarize_pipelines.py "$d"/long/comparison-*.json
python3 scripts/summarize_pipelines.py "$d"/long/identical-*.json
for group in spaced main dynamic repeat/dynamic repeat/tail; do
  python3 scripts/summarize_pipelines.py --block-size 16 "$d"/"$group"-*.json
done
for group in shuffled dynamic main controls spaced; do
  python3 scripts/summarize_pipelines.py "$d"/"$group"-*.json
done
```
