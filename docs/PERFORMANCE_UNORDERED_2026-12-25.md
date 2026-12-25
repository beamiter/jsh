# Shuffled numeric records, launch time and Bash checks · 2026-12-25

Across 25,280 pairs, the largest repeatable improvements were in
numeric queries. For shuffled field order, median elapsed time fell
17.4% and P95 fell 28.3%. The earlier build had taken 9.2% longer at
the median on this workload. For dynamic NDJSON, the median fell 27.1%
and P95 fell 24.0%. The P99 estimates for shuffled and dynamic rows
changed by +1.2% and −17.3% respectively. Both intervals include zero.

For a one-command script file, P99 fell 4.7% against `850b38d` and
8.0% against `56c903c`. Neither interval rules out an increase. Simple
launch P99 rose 0.2% and short script P99 fell 0.9%. The measurements do
not establish a consistent launch tail improvement.

Regularly rotating JSON arrays regressed at P95 (+8.3%, 95% interval for
the change +0.62 to +12.08 ms). The median changed by only −0.2%.
Both rotation tests had higher P99 estimates, sensitive to a handful
of slow samples. Full array output remained variable.

## Why retest

The [first build](PERFORMANCE_SCRIPTS_2026-12-25.md) reduced P99 for
dynamic NDJSON but took 9.2% longer at the median on shuffled records.
Each batch showed the same direction. Once the eight layout slots filled,
the scanner previously stopped predicting and parsed subsequent objects
one field at a time. The original comparison could not isolate the cause
of that higher cost.

The additional change reuses those eight validated layouts when at least
two distinct layouts have appeared more than once. It stores eight byte
indices and two counters. The longest matching first-key prefix selects
at most one candidate. The scanner then verifies every key and value in
sequence. A mismatch triggers ordinary field parsing, including when
two layouts have the same first key. Four consecutive misses disable the
index. NDJSON starts with fresh predictions after a buffer refill.

This report compares the new binary directly with the starting version.
No samples from the intermediate version enter the new estimates.

## Measurement

Arrows compare `850b38d` with the release built from `20b1dd7` unless
otherwise indicated. All binaries used Rust 1.100.1 with all features,
locked dependencies and release optimization. The
[raw observations](performance/unordered_2026-12-25/) retain the binary
SHA-256 digests. A [batch log](performance/unordered_2026-12-25/timing.txt)
tracks UTC start times and cgroup throttling counters. The Linux x86-64
VM reported AMD EPYC 9V74, a four-CPU quota and Python 3.12.14.
Batches ran on logical CPUs 3, 4, 0 and 2 in order.

The case name and batch seed determine the order of launches
(7601 through 7604). The first build is randomized with two starts per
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

## Fresh process startup

The `literal_script` file starts with a shebang and contains a single
`printf` with a space-containing argument and an empty argument. The
`simple` case executes `-c true`. The `short_script` case assigns a
variable, doubles its value and checks it. Each launches 1,600 paired
processes per CPU after six warmups per build. Python uses blocking waits
with a separate batch deadline. Elapsed time includes launch and wait.
P99 is the 65th slowest observation per build.

| Workload | Pairs | Median ms | P95 ms | 95% interval for ΔP95 ms | P99 ms | P99 change | 95% interval for ΔP99 ms | CPU median ms | CPU P99 ms | 95% interval for CPU ΔP99 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `literal_script` | 6400 | 1.421 → 1.353 | 3.308 → 3.126 | [-0.333, +0.015] | 5.965 → 5.687 | -4.7% | [-0.847, +0.298] | 1.203 → 1.139 | 4.444 → 4.238 | [-0.537, +0.210] |
| `simple` | 6400 | 1.307 → 1.292 | 2.809 → 2.896 | [-0.048, +0.335] | 5.175 → 5.188 | +0.2% | [-0.514, +0.615] | 1.102 → 1.092 | 3.878 → 3.901 | [-0.356, +0.476] |
| `short_script` | 6400 | 1.640 → 1.632 | 4.093 → 4.044 | [-0.244, +0.122] | 7.693 → 7.621 | -0.9% | [-0.805, +1.673] | 1.390 → 1.385 | 6.004 → 5.953 | [-0.727, +0.568] |

### Comparison with the earlier script baseline

The next row uses `56c903c`, the version preceding the earlier P99
regression, as its baseline. It compares that build with `20b1dd7`
using 800 additional pairs per CPU. The results are independent of the
comparison with `850b38d` above.

| Workload | Pairs | Median ms | P95 ms | 95% interval for ΔP95 ms | P99 ms | P99 change | 95% interval for ΔP99 ms | CPU median ms | CPU P99 ms | 95% interval for CPU ΔP99 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `literal_script` | 3200 | 1.357 → 1.280 | 2.869 → 2.851 | [-0.311, +0.200] | 5.271 → 4.846 | -8.0% | [-1.465, +0.299] | 1.150 → 1.081 | 4.025 → 3.600 | [-0.775, +0.148] |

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
slowest for dynamic NDJSON and the third slowest for the other three
workloads. A few slow samples can move the tail substantially.

The new build took more than 100 ms three times for rotating JSON and
once for rotating NDJSON. Neither workload exceeded 100 ms on the old
build. Their P99 estimates rose 106.8% and 61.7% respectively, with
wide intervals spanning zero. Rotating NDJSON P95 rose 5.5%, also
with an interval spanning zero. These observations warrant investigation
even though median throughput held up.

For array output, median elapsed time increased 1.3%, P95 fell 13.5%
and P99 fell 17.3%. Seven launches exceeded 100 ms on the new build,
compared with four on the previous build. Neither tail interval excludes
zero. Slower outliers therefore remain a risk.

| Workload | Pairs | Median ms | Change | P95 ms | 95% interval for ΔP95 ms | P99 ms | 95% interval for ΔP99 ms | Median CPU ms | CPU P99 ms | Median peak MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `ndjson_irregular_layout_sum` | 480 | 31.80 → 26.27 | -17.4% | 52.42 → 37.56 | [-21.73, -2.65] | 102.57 → 103.80 | [-58.31, +120.09] | 30.44 → 25.02 | 92.83 → 93.10 | 7.1 → 7.4 |
| `ndjson_dynamic_sum` | 960 | 18.64 → 13.60 | -27.1% | 26.59 → 20.22 | [-7.46, -5.17] | 35.17 → 29.09 | [-10.18, +49.31] | 17.33 → 12.25 | 33.28 → 27.30 | 7.1 → 7.3 |
| `mapfile_lines` | 256 | 36.75 → 37.23 | +1.3% | 71.98 → 62.24 | [-22.73, +24.31] | 403.60 → 333.81 | [-310.73, +341.33] | 35.36 → 35.85 | 331.32 → 296.06 | 22.4 → 22.3 |
| `json_changing_layout_sum` | 256 | 31.53 → 31.47 | -0.2% | 43.32 → 46.91 | [+0.62, +12.08] | 60.59 → 125.29 | [-5.91, +138.69] | 30.36 → 30.16 | 47.65 → 122.92 | 24.1 → 24.2 |
| `ndjson_changing_layout_sum` | 256 | 22.47 → 21.98 | -2.2% | 33.04 → 34.84 | [-5.13, +4.45] | 47.58 → 76.94 | [-30.91, +188.31] | 21.17 → 20.49 | 42.85 → 57.98 | 7.1 → 7.4 |

## Distribution by batch

Times are in milliseconds. The second table counts slow samples, with a
separate count of pairs where both builds took over 100 ms. No threshold
is used to filter results.

| Workload | Rank | Batch 1 · CPU 3 | Batch 2 · CPU 4 | Batch 3 · CPU 0 | Batch 4 · CPU 2 |
|---|---:|---:|---:|---:|---:|
| `ndjson_dynamic_sum` | P50 | 17.52 → 12.81 | 18.62 → 13.30 | 17.79 → 13.07 | 21.74 → 15.79 |
| `ndjson_dynamic_sum` | P95 | 21.57 → 16.49 | 25.69 → 20.20 | 25.23 → 17.22 | 31.51 → 25.79 |
| `ndjson_dynamic_sum` | P99 | 25.33 → 21.00 | 34.83 → 25.33 | 35.98 → 26.48 | 63.60 → 97.00 |
| `mapfile_lines` | P50 | 35.40 → 35.18 | 35.15 → 35.18 | 35.84 → 36.22 | 42.81 → 41.66 |
| `mapfile_lines` | P95 | 65.56 → 54.95 | 52.73 → 59.43 | 74.18 → 58.33 | 61.67 → 97.81 |
| `mapfile_lines` | P99 | 337.38 → 418.43 | 411.94 → 537.22 | 470.49 → 312.43 | 84.20 → 333.81 |
| `json_changing_layout_sum` | P50 | 31.66 → 31.45 | 30.22 → 29.68 | 30.66 → 30.92 | 36.18 → 36.08 |
| `json_changing_layout_sum` | P95 | 40.49 → 42.13 | 35.76 → 40.80 | 43.30 → 46.48 | 47.29 → 52.62 |
| `ndjson_changing_layout_sum` | P50 | 21.74 → 21.16 | 21.91 → 22.30 | 21.51 → 20.66 | 25.19 → 26.18 |
| `ndjson_changing_layout_sum` | P95 | 28.10 → 27.62 | 31.62 → 34.88 | 27.61 → 31.17 | 36.73 → 34.96 |
| `ndjson_irregular_layout_sum` | P50 | 30.44 → 24.07 | 30.62 → 25.05 | 31.12 → 25.37 | 36.72 → 29.70 |
| `ndjson_irregular_layout_sum` | P95 | 42.54 → 35.93 | 40.86 → 35.81 | 53.16 → 42.31 | 55.24 → 42.99 |
| `ndjson_irregular_layout_sum` | P99 | 102.57 → 73.48 | 73.77 → 56.70 | 94.33 → 85.36 | 132.87 → 103.80 |
| `literal_script` | P99 | 7.325 → 7.601 | 5.441 → 4.900 | 3.872 → 4.244 | 5.723 → 5.782 |
| `simple` | P99 | 4.388 → 4.280 | 4.176 → 3.873 | 5.034 → 4.566 | 7.290 → 7.497 |
| `short_script` | P99 | 5.829 → 5.252 | 5.129 → 5.045 | 5.070 → 5.565 | 11.776 → 12.847 |

| Workload | Pairs | >100 ms | >200 ms | >400 ms | Worst ms | Both >100 ms in same round |
|---|---:|---:|---:|---:|---:|---:|
| `ndjson_dynamic_sum` | 960 | 1 → 3 | 0 → 3 | 0 → 0 | 100.14 → 299.35 | 1 |
| `mapfile_lines` | 256 | 4 → 7 | 4 → 5 | 3 → 2 | 470.49 → 537.22 | 0 |
| `json_changing_layout_sum` | 256 | 0 → 3 | 0 → 0 | 0 → 0 | 67.36 → 186.34 | 0 |
| `ndjson_changing_layout_sum` | 256 | 0 → 1 | 0 → 1 | 0 → 0 | 77.14 → 232.54 | 0 |

### Sensitivity to launch order

The two rows for each workload split the same observations by which build started first. All times are in milliseconds.

| Workload | First | Pairs | Median ms | P95 ms | P99 ms |
|---|---:|---:|---:|---:|---:|
| `literal_script` | previous | 3200 | 1.408 → 1.367 | 3.323 → 3.126 | 5.621 → 5.813 |
| `literal_script` | new | 3200 | 1.431 → 1.338 | 3.272 → 3.125 | 6.438 → 5.657 |
| `simple` | previous | 3200 | 1.293 → 1.299 | 2.846 → 2.909 | 5.302 → 5.105 |
| `simple` | new | 3200 | 1.319 → 1.287 | 2.742 → 2.893 | 4.926 → 5.188 |
| `short_script` | previous | 3200 | 1.606 → 1.654 | 4.082 → 4.065 | 7.839 → 8.115 |
| `short_script` | new | 3200 | 1.675 → 1.609 | 4.102 → 3.991 | 7.495 → 6.976 |
| `ndjson_dynamic_sum` | previous | 480 | 18.55 → 13.58 | 26.57 → 20.22 | 35.43 → 40.65 |
| `ndjson_dynamic_sum` | new | 480 | 18.77 → 13.61 | 26.59 → 20.21 | 34.87 → 29.09 |
| `mapfile_lines` | previous | 128 | 36.88 → 36.67 | 61.67 → 60.96 | 337.38 → 101.21 |
| `mapfile_lines` | new | 128 | 36.72 → 37.57 | 77.00 → 62.24 | 403.60 → 418.43 |
| `ndjson_irregular_layout_sum` | previous | 240 | 31.57 → 26.54 | 53.14 → 42.98 | 101.76 → 97.62 |
| `ndjson_irregular_layout_sum` | new | 240 | 32.00 → 25.77 | 48.82 → 35.88 | 102.57 → 215.95 |

## Controls

These 96-pair comparisons have only one sample at or above P99 per build
unless there are ties. Read the maxima alongside the medians and P95.
The named file uses the same data as dynamic NDJSON on stdin. The
`mapfile_load` control prints only the count and first and last lines.

Reading the dynamic NDJSON file by name also cut median time by 27.1%.
The median for dynamic JSON fell 16.1%. Median time rose 2.7% on spaced
JSON and 3.0% on array loading without full output. The control with
changing tags had a lower median and P95 but a higher maximum.

| Workload | Pairs | Median ms | Change | P95 ms | 95% interval for ΔP95 ms | P99 ms | 95% interval for ΔP99 ms | Median CPU ms | CPU P99 ms | Median peak MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `json_dynamic_sum` | 96 | 25.57 → 21.46 | -16.1% | 37.30 → 28.55 | [-19.64, +2.30] | 73.22 → 42.31 | [-44.52, +2.21] | 24.17 → 20.10 | 46.39 → 38.17 | 22.4 → 22.5 |
| `ndjson_varying_tag_sum` | 96 | 14.57 → 11.21 | -23.1% | 19.57 → 16.61 | [-8.00, +0.29] | 24.75 → 33.74 | [-7.99, +12.73] | 13.23 → 9.93 | 23.47 → 19.96 | 7.1 → 7.3 |
| `ndjson_dynamic_file_sum` | 96 | 19.00 → 13.86 | -27.1% | 35.19 → 21.71 | [-20.64, -1.99] | 57.11 → 55.43 | [-34.01, +16.93] | 17.84 → 12.50 | 41.51 → 31.89 | 7.1 → 7.5 |
| `json_cross_sum` | 96 | 35.12 → 35.28 | +0.5% | 49.05 → 48.57 | [-2.44, +5.99] | 93.29 → 64.70 | [-41.40, +14.38] | 33.84 → 33.88 | 91.86 → 63.18 | 22.8 → 22.9 |
| `json_spaced_sum` | 96 | 39.06 → 40.13 | +2.7% | 56.25 → 54.76 | [-12.07, +5.87] | 73.12 → 62.63 | [-11.38, +3.76] | 38.19 → 38.71 | 70.12 → 61.25 | 26.6 → 26.6 |
| `ndjson_spaced_sum` | 96 | 35.89 → 35.04 | -2.4% | 47.33 → 43.50 | [-20.18, -1.31] | 97.03 → 54.35 | [-42.68, -2.50] | 34.80 → 33.70 | 95.55 → 53.96 | 7.2 → 7.1 |
| `mapfile_load` | 96 | 30.13 → 31.04 | +3.0% | 39.58 → 40.91 | [-37.23, +25.49] | 288.46 → 77.16 | [-211.31, +22.77] | 28.76 → 30.00 | 275.82 → 73.11 | 22.5 → 22.4 |

## Correctness and compatibility

- Rust tests passed with all features (2,484 passed, eight ignored) and
  without default features (2,373 passed, four ignored). Recorded trap listings now start with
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
  previous release in 1,296 comparisons each for stable and shuffled
  layouts. Each set comprised 432 strict NDJSON, 432 lenient NDJSON
  and 432 JSON comparisons. These cover record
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

Use separate worktrees and `cargo build --release --all-features --locked`
for each revision. Set `GNU_TIME` if GNU time is outside `/usr/bin/time`.
Use Linux, Python 3.12, `taskset` and four permitted CPU IDs. Start in the
repository root and use a fresh output directory.

```bash
d=docs/performance/unordered_2026-12-25
bash "$d/run.sh" /path/to/850b38d /path/to/20b1dd7 /path/to/56c903c 3 4 0 2 results
```

To recompute the archived estimates, run the commands below. Set
`d=results` instead for your own observations.

```bash
d=docs/performance/unordered_2026-12-25
for name in literal_script simple short_script; do
  python3 scripts/summarize_startup.py --case "$name" "$d"/launch-*.json
done
python3 scripts/summarize_startup.py --case literal_script "$d"/earlier-*.json
for group in shuffled dynamic main controls; do
  python3 scripts/summarize_pipelines.py "$d"/"$group"-*.json
done
```
