# Startup, NDJSON reductions and shell arrays

The unfiltered NDJSON sum recovered the loss seen in the previous
report. Across 300,000 rows, the median dropped from 26.69 to 13.03 ms
against the previous build. Medians also improved with a changing tag
(27.7%) and with changing fields on both sides of the selected value
(20.1%). All three cases beat the older build preceding the regression
on both CPUs. For the changing request fields, P95 rose from 41.07 to
45.76 ms and the median peak RSS increased by about 0.5 MiB.

The first array test showed substantial variation. Pooling that run with
the repeat, loading took 29.0% less time and loading plus printing took
27.0% less time at the median. P95 improved by 40.3% and 11.4%
respectively. The longest single load-and-print observation still rose
from 382 to 402 ms. The compact JSON filter was nearly flat, down 1.7% across
the same 168 samples per build. The equivalent test with spaced JSON
took 3.3% longer. Unfiltered compact JSON was nearly flat.

Quoted positional output and a single-builtin script started 10.0% and
7.1% faster at the median. Simple startup P99 improved against the
original baseline. The interval for the change since the previous build
includes zero. In the short arithmetic script, P99 rose from 7.34 to
9.19 ms despite a lower median. The change was concentrated on CPU 4,
where P99 increased from 13.58 to 27.73 ms. The measured batches recorded
no new cgroup throttle events. The paired 95% interval for the change in
short-script P99 spans −1.30 to +15.48 ms. The cause of the outliers
remains open.

## Setup

The [raw measurements](performance/shell_2026-12-25/) record SHA-256 hashes for
the measured executables. The previous build is `40e563d`. The new release
binary uses the source at `6899145`. The scripts are from `05bf26e`.
The two older controls are `380fcc7` (original) and `343816c` (before the
[unfiltered sum regression](PERFORMANCE_SHELL_2026-12-23.md)).
All builds used locked dependencies, all features and Rust 1.100.1.

Measurements used Linux x86-64 on a shared AMD EPYC 9V74 host. Each batch
ran on one logical CPU with warm file caches. The benchmark rotated build
order, checked results and launched a new process for every observation.
The [batch log](performance/shell_2026-12-25/timing.txt) includes cgroup
throttling counters. Wall time includes process creation and waiting.
Child CPU time sums user and system time. Medians pool the raw observations
across both CPUs. P95 and P99 use nearest rank. Time comparisons should
stay within this run because the host load varies between sessions.

## Startup

Each CPU ran six warmups and 400 measured launches per binary and wait
method for each case. A second pass in reverse CPU order added 1,000
simple launches on each CPU for 2,800 total per build and method. The
other cases each have 800 per build and method. The default comparison
uses a blocking wait with a batch deadline. The timed control uses a
ten-second timeout per child, so Python can introduce polling delays.
Arrows show previous → new unless the baseline is named separately.

| Case | Original median ms | Median ms | Change | P95 ms | P99 ms | Child CPU median ms |
|---|---:|---:|---:|---:|---:|---:|
| simple (blocking) | 1.713 | 1.498 → 1.471 | -1.8% | 3.512 → 3.566 | 5.594 → 5.660 | 1.267 → 1.254 |
| simple (timed) | 2.061 | 1.798 → 1.810 | +0.7% | 4.412 → 4.520 | 7.867 → 8.186 | 1.337 → 1.320 |
| literal_printf | 1.687 | 1.480 → 1.488 | +0.5% | 3.532 → 3.752 | 8.170 → 7.424 | 1.253 → 1.257 |
| positional_printf | 1.611 | 1.516 → 1.365 | -10.0% | 3.418 → 3.186 | 5.457 → 4.265 | 1.283 → 1.155 |
| literal_script | 1.589 | 1.486 → 1.379 | -7.1% | 3.363 → 2.856 | 4.858 → 4.211 | 1.290 → 1.171 |
| short_script | 1.778 | 1.643 → 1.618 | -1.6% | 3.917 → 3.828 | 7.336 → 9.189 | 1.416 → 1.382 |

The positional case prints a command name, argument count and quoted
arguments including spaces, an empty string, an option and a literal
wildcard. The literal script reads a file and prints two strings. The
arithmetic script exercises ordinary shell initialization.

### Uncertainty in simple launch latency

The paired bootstrap samples consecutive 40-round blocks with replacement
within each file. It keeps build observations paired and each run's sample
count fixed. The table uses 2,000 draws with seed 811934 and reports the
2.5th and 97.5th percentiles of the P99 change for blocking waits.

| Baseline | Wall P99 ms | Change ms | 95% interval ms | Child CPU P99 ms |
|---|---:|---:|---:|---:|
| previous | 5.594 → 5.660 | +0.066 | [-1.108, +0.601] | 4.298 → 4.105 |
| original | 6.633 → 5.660 | -0.973 | [-2.741, -0.281] | 5.211 → 4.105 |

## Pipelines and arrays

Each case uses 300,000 rows with two warmups and 24 measured samples on
each CPU, for 48 observations per binary. The timer includes GNU time.
Input generation and output hashing are outside the timer. Peak RSS is
the median of each process's maximum resident set size.

| Workload | Median ms | Change | P95 ms | Median child CPU ms | Peak RSS MiB | Median change on CPU 3, CPU 4 |
|---|---:|---:|---:|---:|---:|---:|
| `ndjson_stream_sum` | 26.69 → 13.03 | -51.2% | 36.61 → 18.34 | 25.27 → 11.64 | 6.9 → 7.4 | -48.3%, -51.7% |
| `ndjson_varying_tag_sum` | 26.38 → 19.07 | -27.7% | 32.07 → 31.72 | 24.89 → 17.45 | 6.9 → 7.3 | -21.7%, -25.9% |
| `ndjson_dynamic_sum` | 36.25 → 28.96 | -20.1% | 41.07 → 45.76 | 34.77 → 27.36 | 6.9 → 7.4 | -25.6%, -21.4% |
| `json_dynamic_sum` | 36.87 → 37.07 | +0.5% | 50.06 → 49.01 | 35.39 → 35.75 | 22.2 → 22.5 | -4.8%, +0.5% |
| `json_cross_sum` | 37.23 → 35.41 | -4.9% | 47.07 → 54.26 | 35.87 → 34.01 | 22.5 → 23.1 | -3.4%, -2.6% |
| `ndjson_cross_sum` | 34.65 → 33.86 | -2.3% | 40.89 → 47.55 | 33.29 → 32.63 | 7.0 → 7.4 | -2.3%, -0.9% |
| `ndjson_filtered_groups` | 40.97 → 40.36 | -1.5% | 50.83 → 61.65 | 39.56 → 38.90 | 7.1 → 7.3 | +1.6%, -4.0% |
| `json_spaced_sum` | 45.72 → 43.65 | -4.5% | 59.17 → 69.82 | 44.25 → 42.24 | 26.2 → 26.9 | +3.9%, -2.6% |
| `ndjson_spaced_sum` | 46.92 → 48.70 | +3.8% | 228.96 → 129.08 | 45.73 → 47.31 | 7.0 → 7.4 | -3.4%, +1.4% |
| `mapfile_load` | 45.82 → 34.15 | -25.5% | 108.85 → 48.35 | 44.16 → 32.52 | 34.7 → 22.4 | -29.6%, -28.3% |
| `mapfile_lines` | 92.03 → 66.49 | -27.8% | 143.57 → 210.16 | 89.75 → 65.21 | 42.0 → 38.3 | -27.0%, -28.3% |

The repeated NDJSON fixture changes only `n`. The varying-tag control
also changes a four-byte field after `n` with the same total byte count.
The dynamic request fixture varies fields on both sides of `ms`. The
cross-field sums select rows with `status >= 500` and add `ms`.
The mapfile load case checks the count and both endpoints. The print case
hashes every output byte after quoted expansion of the entire array.

### Comparison to the build preceding the regression

The following rows compare `343816c` → new, with 20 samples per CPU and
two warmups. The benchmark inputs are identical to their namesakes above.

| Workload | Median ms | Change | P95 ms | Median child CPU ms | Peak RSS MiB | Median change on CPU 3, CPU 4 |
|---|---:|---:|---:|---:|---:|---:|
| `ndjson_stream_sum` | 25.72 → 15.03 | -41.5% | 31.46 → 22.63 | 24.25 → 12.58 | 7.2 → 7.3 | -41.3%, -43.9% |
| `ndjson_varying_tag_sum` | 25.01 → 20.68 | -17.3% | 40.63 → 38.27 | 23.62 → 19.25 | 7.3 → 7.3 | -14.0%, -19.0% |
| `ndjson_dynamic_sum` | 33.98 → 31.29 | -7.9% | 46.54 → 61.81 | 32.60 → 29.75 | 7.3 → 7.4 | -8.6%, -2.6% |

### Repeat with CPU order reversed

Some of the original 48 samples showed large spikes, including a worse
P95 for printing every array element. We repeated the five workloads
below with 60 more observations on each CPU, first on CPU 4 and then
on CPU 3. This table pools all 168 samples per binary, retaining every
outlier. [CPU 4](performance/shell_2026-12-25/control-4.json) and
[CPU 3](performance/shell_2026-12-25/control-3.json) hold the additional data.

| Workload | Median ms | Change | P95 ms | CPU median ms | CPU P95 ms | Peak RSS MiB |
|---|---:|---:|---:|---:|---:|---:|
| `mapfile_load` | 47.63 → 33.80 | -29.0% | 78.11 → 46.66 | 46.00 → 32.27 | 76.78 → 45.19 | 34.6 → 22.4 |
| `mapfile_lines` | 87.77 → 64.03 | -27.0% | 140.67 → 124.69 | 86.51 → 62.41 | 136.94 → 98.74 | 42.1 → 38.3 |
| `json_cross_sum` | 37.52 → 36.87 | -1.7% | 59.69 → 54.26 | 36.21 → 35.54 | 56.89 → 52.23 | 22.5 → 23.0 |
| `json_spaced_sum` | 46.85 → 48.42 | +3.3% | 65.44 → 69.82 | 45.39 → 46.74 | 61.71 → 68.60 | 26.2 → 26.8 |
| `ndjson_filtered_groups` | 45.32 → 43.03 | -5.1% | 67.54 → 62.26 | 44.01 → 41.34 | 60.97 → 58.70 | 7.1 → 7.3 |

### Local reference commands

A [separate run](performance/shell_2026-12-25/references.json) used
Bash 5.2.37 and jq 1.7 with the same input files and expected output
digests. Each command ran on CPU 4 with one warmup and 12 samples.
These comparisons cover only these four workloads. The shells differ in
language features and the JSON tools differ in numeric and parsing rules.

| Workload | Reference | Reference median ms | New jsh median ms | Reference peak RSS MiB | New jsh peak RSS MiB |
|---|---|---:|---:|---:|---:|
| `mapfile_load` | bash | 53.83 | 30.17 | 24.6 | 22.4 |
| `mapfile_lines` | bash | 572.38 | 56.23 | 97.5 | 38.2 |
| `json_spaced_sum` | jq | 799.80 | 48.63 | 213.6 | 26.8 |
| `ndjson_spaced_sum` | jq | 540.45 | 44.86 | 2.0 | 7.2 |

### Empty record limit

In a [separate check](performance/shell_2026-12-25/mapfile-cap.json),
`mapfile -td '' a` read 8,388,609 NUL bytes from a file. Both versions
returned 1 and retained exactly 8,388,608 records. Peak RSS measured
546.6 MiB before and 198.7 MiB after. This single run on CPU 1 during
validation checks the memory limit behavior only.

## Interactive controls

The PTY controls ran on CPU 4, with 36 samples per binary on an 80-column,
32-row terminal. The timer starts after the first prompt and ends when
the next prompt is ready. The controls measure ordinary editing and
history search. Separate PTY tests cover cycling and undo of prior cuts.

| Case | Median ms | P95 ms | Median to submit ms | Median PTY bytes |
|---|---:|---:|---:|---:|
| history | 6.75 → 6.57 | 9.93 → 9.32 | 2.91 → 2.92 | 7054 → 7054 |
| mixed | 7.77 → 7.29 | 12.40 → 23.43 | 3.95 → 3.72 | 20909 → 20909 |

We repeated these controls after the mixed case showed a higher P95.
The next table pools 80 additional samples per binary on each CPU
(160 per binary), leaving the original measurements above separate.

| Case | Median ms | P95 ms | Median to submit ms | Median PTY bytes |
|---|---:|---:|---:|---:|
| history | 7.23 → 7.19 | 12.42 → 13.14 | 3.07 → 3.14 | 7054 → 7054 |
| mixed | 7.97 → 7.86 | 13.58 → 13.32 | 3.91 → 3.90 | 20909 → 20909 |

## Reproduction

Use the matching binaries for each label. Set `GNU_TIME` if GNU time is
outside `/usr/bin/time`. Run from the repository root in Bash.

```sh
for cpu in 3 4; do
  taskset -c "$cpu" python3 scripts/bench_startup.py \
    --binary original ./original --binary previous ./previous --binary new ./new \
    --case simple --case literal_printf --case positional_printf \
    --case literal_script --case short_script --samples 400 --output "launch-$cpu.json"
  taskset -c "$cpu" python3 scripts/bench_value_pipelines.py \
    --baseline ./previous --baseline-ref 40e563d --candidate ./new \
    --rows 300000 --samples 24 --warmups 2 \
    --case ndjson_stream_sum --case ndjson_varying_tag_sum \
    --case ndjson_dynamic_sum --case json_dynamic_sum \
    --case json_cross_sum --case ndjson_cross_sum --case ndjson_filtered_groups \
    --case json_spaced_sum --case ndjson_spaced_sum --case mapfile_load \
    --case mapfile_lines --output "queries-$cpu.json"
  taskset -c "$cpu" python3 scripts/bench_value_pipelines.py \
    --baseline ./before --baseline-ref 343816c --candidate ./new \
    --rows 300000 --samples 20 --warmups 2 --case ndjson_stream_sum \
    --case ndjson_varying_tag_sum --case ndjson_dynamic_sum \
    --output "before-regression-$cpu.json"
done
for cpu in 4 3; do
  taskset -c "$cpu" python3 scripts/bench_startup.py \
    --binary original ./original --binary previous ./previous --binary new ./new \
    --case simple --samples 1000 --output "repeat-$cpu.json"
done
taskset -c 4 python3 scripts/bench_editor.py --baseline ./previous --candidate ./new \
  --case history --case mixed --enter cr --samples 36 --output editor.json
for cpu in 4 3; do
  taskset -c "$cpu" python3 scripts/bench_value_pipelines.py \
    --baseline ./previous --baseline-ref 40e563d --candidate ./new \
    --rows 300000 --samples 60 --warmups 2 --case mapfile_load \
    --case mapfile_lines --case json_cross_sum --case json_spaced_sum \
    --case ndjson_filtered_groups --output "control-$cpu.json"
done
taskset -c 4 python3 scripts/bench_value_pipelines.py \
  --baseline ./previous --baseline-ref 40e563d --candidate ./new \
  --rows 300000 --samples 12 --warmups 1 --case mapfile_load \
  --case mapfile_lines --case json_spaced_sum --case ndjson_spaced_sum \
  --references --output references.json
for cpu in 4 3; do
  taskset -c "$cpu" python3 scripts/bench_editor.py --baseline ./previous --candidate ./new \
    --case history --case mixed --enter cr --samples 80 --output "editor-$cpu.json"
done
for label in previous original; do
  python3 scripts/summarize_startup.py --baseline "$label" \
    launch-3.json launch-4.json repeat-4.json repeat-3.json
done
```
