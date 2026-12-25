# Startup P99, spaced JSON and changing records

The spaced JSON filter recovered the [previous median regression](PERFORMANCE_2026-12-25.md).
At 300,000 rows, the median fell from 44.11 to 38.40 ms against `646a72c`
and from 44.88 to 38.89 ms in a separate comparison with `40e563d`.
The main comparison also showed a 9.6% drop in P95 for spaced JSON
and a 22.0% drop for spaced NDJSON. Both P95 intervals exclude zero.
The spaced NDJSON P99 still rose from 85.70 to 95.10 ms.

With changing values and stable keys, pooling all 384 pairs for each
format gave a 21.6% reduction in JSON P95, from 46.63 to 36.56 ms.
NDJSON P95 dropped 15.1% but its interval includes zero. Its P99 rose
from 115.22 to 164.53 ms, so this workload still has long outliers.

Rotating field order remains a regression. Across 208 pairs per format,
median time increased 9.4% for JSON and 9.0% for NDJSON. JSON P95 rose
15.0%, with a 95% interval of +0.66 to +10.45 ms. The extra checks for
common delimiters did not recover the difference in the release builds.
For the compact filters with a stable field order, median times fell
4.4% for JSON and 9.0% for NDJSON. Both P95 intervals include zero.

Across 5,600 blocking launches of each build, simple startup fell from
1.395 to 1.326 ms at the median and from 6.487 to 6.295 ms at P99.
Short arithmetic scripts were nearly unchanged at the median and went
from 5.802 to 5.516 ms at P99. Each had one batch with a higher P99
and three with a lower one. The 95% intervals for both changes include
zero. Simple startup CPU P99 rose from 4.343 to 4.645 ms. The results
do not establish a reliable P99 improvement.

The 64-pair controls show where timing remains sensitive. Loading an
array with `mapfile` changed by −2.0% at the median. Loading and printing
it changed by +2.0%, with P95 up 20.9% and an interval spanning both
directions. The fixed-tag NDJSON sum took 5.1% longer at the median.
Changing the tag on each row lowered median time by 14.4%.

## Setup and interpretation

The [raw observations](performance/tail_2026-12-25/) include individual
measurements and binary SHA-256 digests. Arrows compare `646a72c` with
the release built from `fbf474c` unless stated otherwise. Both binaries
and the older `40e563d` control were built with Rust 1.100.1, locked
dependencies and all features. The two control digests match those in
the [previous study](performance/shell_2026-12-25/launch-3.json).

Each observation launched a fresh process with warm file caches and
checked its output. The harness alternated build order every round on
one logical CPU at a time. This shared Linux x86-64 host used an AMD
EPYC 9V74, Python 3.12.14 and a quota of four CPUs. The first pass ran
on CPUs 3 and 4 in that order. The second pass reversed CPU order.
The [batch log](performance/tail_2026-12-25/timing.txt) includes UTC
start times and cgroup throttling counters. Compare builds within a
batch. Load can differ across machines and dates.

Medians pool individual observations. P95 and P99 use nearest ranks.
Wall time includes process creation and waiting. Child CPU time sums
user and system time. Each 95% interval estimates a change in wall time
in milliseconds, candidate minus baseline. The paired bootstrap resamples
contiguous nonoverlapping blocks within each file independently, keeping
both builds in the same round together. It uses 2,000 draws, seed 811934,
40 rounds per block for startup and four for queries. Intervals that
include zero leave the direction uncertain. These are per-workload
estimates on this host, without correction for multiple comparisons.

### Changes after the first measurements

An [intermediate build](performance/tail_2026-12-25/first/) at `abc1514`
reduced the median for the spaced JSON filter by 11.8% across 240 pairs.
But the initial tests showed a loss on four rotating key layouts. With
the follow-up included, those medians rose by 9.8% for JSON and 10.4%
for NDJSON across 208 pairs each. The scanner now checks for a quote,
a single space and quote, or an immediate colon before scanning arbitrary
horizontal whitespace. Startup lookahead also accepts a single terminal
newline or semicolon. The tables below use fresh measurements against
the same baseline. The intermediate results stay separate.

## Startup

`simple` runs `jsh --norc -c true`. The strict lexer can confirm a
single ordinary builtin and end of input without allocating a full
syntax tree. `terminated_builtin` adds a final newline to the same
command. `short_script` runs assignment, arithmetic and a test
through the ordinary shell. A one-command script can now avoid copying
PATH when the file already exists. The last quoted `"$@"` in a supported
command can move the positional strings into its argument list. The
4,096-argument case checks 28,926 bytes of NUL-delimited output.

Each launch batch starts with six warmups per build. The main figures
use a blocking wait with a batch deadline. The first pass had 800 pairs
per CPU per case and wait method, plus 160 blocking pairs per CPU for
the large argument list. The second pass added 2,000 blocking pairs
per CPU for the first two cases.

| Workload | Runs per build | Median ms | P95 ms | P99 ms | P99 change | 95% interval for ΔP99 ms | CPU median ms | CPU P99 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `simple` | 5600 | 1.395 → 1.326 | 3.268 → 3.208 | 6.487 → 6.295 | -3.0% | [-1.695, +0.997] | 1.188 → 1.123 | 4.343 → 4.645 |
| `short_script` | 5600 | 1.484 → 1.483 | 3.021 → 3.201 | 5.802 → 5.516 | -4.9% | [-0.934, +2.035] | 1.280 → 1.274 | 4.327 → 4.270 |
| `terminated_builtin` | 1600 | 1.309 → 1.243 | 2.333 → 2.198 | 4.371 → 3.652 | -16.4% | [-1.519, +0.186] | 1.111 → 1.058 | 3.492 → 3.133 |
| `literal_script` | 1600 | 1.398 → 1.409 | 2.810 → 2.833 | 5.194 → 4.367 | -15.9% | [-1.643, +0.241] | 1.188 → 1.180 | 4.686 → 4.051 |
| `literal_printf` | 1600 | 1.407 → 1.412 | 2.225 → 2.153 | 3.519 → 3.961 | +12.6% | [-0.079, +1.021] | 1.197 → 1.200 | 3.167 → 3.426 |
| `positional_printf` | 1600 | 1.341 → 1.333 | 2.356 → 2.459 | 3.921 → 4.032 | +2.8% | [-1.946, +0.607] | 1.136 → 1.134 | 3.280 → 3.288 |
| `many_positionals` | 320 | 2.641 → 2.493 | 4.563 → 4.333 | 20.571 → 12.061 | -41.4% | [-28.338, +12.310] | 2.212 → 2.029 | 5.836 → 11.277 |

Individual batches can behave differently, particularly for P99.

| Start | CPU 3 first P99 ms | CPU 4 first P99 ms | CPU 4 repeat P99 ms | CPU 3 repeat P99 ms |
|---|---:|---:|---:|---:|
| `simple` | 6.294 → 5.903 | 6.260 → 5.176 | 6.466 → 5.749 | 6.487 → 6.908 |
| `short_script` | 8.864 → 14.520 | 5.392 → 4.829 | 5.128 → 5.086 | 4.323 → 4.078 |

The timed control uses a ten-second timeout per process. Python can add polling delays after the output pipes close.

| Workload | Runs per build | Median ms | P95 ms | P99 ms | P99 change | 95% interval for ΔP99 ms | CPU median ms | CPU P99 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `simple` | 1600 | 1.585 → 1.543 | 4.090 → 4.097 | 8.436 → 7.636 | -9.5% | [-4.407, +1.967] | 1.242 → 1.181 | 4.907 → 4.490 |
| `short_script` | 1600 | 1.657 → 1.648 | 3.527 → 3.516 | 6.902 → 6.165 | -10.7% | [-9.560, +4.080] | 1.335 → 1.323 | 4.022 → 4.417 |
| `terminated_builtin` | 1600 | 1.527 → 1.489 | 3.298 → 3.108 | 5.127 → 4.639 | -9.5% | [-1.145, +0.549] | 1.205 → 1.150 | 3.919 → 3.430 |
| `literal_script` | 1600 | 2.323 → 2.253 | 3.389 → 3.389 | 4.989 → 5.060 | +1.4% | [-0.557, +0.906] | 1.226 → 1.216 | 3.269 → 3.324 |
| `literal_printf` | 1600 | 2.362 → 2.301 | 3.680 → 3.644 | 4.820 → 5.156 | +7.0% | [-0.506, +1.988] | 1.315 → 1.317 | 3.372 → 3.729 |
| `positional_printf` | 1600 | 2.246 → 2.156 | 4.230 → 4.154 | 7.197 → 6.510 | -9.5% | [-4.603, +0.790] | 1.238 → 1.243 | 4.589 → 4.573 |

## JSON and NDJSON

All pipeline cases process 300,000 rows per invocation with two
warmups per build per batch. GNU time records peak RSS and contributes
to the measured CPU and wall time. Each main case has 240 pairs from
four batches of 60. The second pass also reverses the workload order.
P99 is the third-highest observation of 240, so the paired intervals
focus on P95.

- `spaced_sum` uses UTF-8 service names and spaces after commas and
  colons. It filters `status >= 500` and sums `ms`. A key match can
  reuse the exact separator bytes, even with horizontal whitespace.
- `dynamic_sum` sums every `ms` in compact records with changing service,
  status and region fields. When whole prefixes and suffixes stop matching,
  the scanner can check up to eight ordered keys and parse each changing
  cell. Key or layout mismatches resume ordinary projection.
- `cross_sum` filters the same compact records before summing. It
  controls for effects on the existing compact query path.

| Workload | Median ms | Change | P95 ms | P95 change | 95% interval for ΔP95 ms | P99 ms | Median CPU ms | Median peak MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `json_spaced_sum` | 44.11 → 38.40 | -13.0% | 61.21 → 55.33 | -9.6% | [-12.90, -1.40] | 87.49 → 87.39 | 42.86 → 37.21 | 26.9 → 26.5 |
| `ndjson_spaced_sum` | 41.37 → 34.64 | -16.3% | 60.99 → 47.58 | -22.0% | [-19.72, -4.66] | 85.70 → 95.10 | 40.03 → 33.23 | 7.3 → 7.3 |
| `json_dynamic_sum` | 31.27 → 26.97 | -13.7% | 46.09 → 35.79 | -22.3% | [-14.84, -5.73] | 126.68 → 58.53 | 29.91 → 25.55 | 22.5 → 22.3 |
| `ndjson_dynamic_sum` | 26.01 → 20.30 | -21.9% | 39.55 → 31.11 | -21.4% | [-21.82, +52.05] | 82.34 → 189.40 | 24.66 → 18.95 | 7.4 → 7.4 |
| `json_cross_sum` | 35.51 → 33.78 | -4.9% | 50.35 → 45.75 | -9.1% | [-16.69, +7.10] | 110.51 → 103.66 | 34.17 → 32.40 | 23.1 → 22.7 |
| `ndjson_cross_sum` | 35.43 → 32.85 | -7.3% | 48.65 → 49.13 | +1.0% | [-6.15, +21.38] | 88.17 → 78.68 | 34.29 → 31.44 | 7.3 → 7.3 |

Each CPU contributed 120 observations per build and workload. The first two columns show the relative change in median wall time.

| Workload | CPU 3 median | CPU 4 median | CPU 3 P95 ms | CPU 4 P95 ms | Pooled CPU time P95 ms |
|---|---:|---:|---:|---:|---:|
| `json_spaced_sum` | -12.6% | -12.8% | 66.08 → 56.81 | 57.36 → 48.20 | 58.37 → 53.23 |
| `ndjson_spaced_sum` | -18.1% | -15.5% | 64.36 → 52.22 | 48.80 → 42.87 | 56.36 → 45.93 |
| `json_dynamic_sum` | -13.5% | -14.1% | 46.63 → 36.75 | 42.37 → 33.92 | 42.72 → 33.41 |
| `ndjson_dynamic_sum` | -23.2% | -21.4% | 36.92 → 26.94 | 43.55 → 41.21 | 36.75 → 27.84 |
| `json_cross_sum` | -8.4% | -3.5% | 54.63 → 53.54 | 40.60 → 40.16 | 47.02 → 44.25 |
| `ndjson_cross_sum` | -9.3% | -6.9% | 48.65 → 50.98 | 48.01 → 45.48 | 46.01 → 44.68 |

### Follow-up on layout changes and outliers

The intermediate build showed slower medians on rotating layouts and large compact-query outliers. We repeated the follow-up on the final build with 72 additional pairs on CPU 4 and 72 on CPU 3. The table below is this follow-up alone. All original samples remain in the primary and control tables.

| Workload | Median ms | Change | P95 ms | P95 change | 95% interval for ΔP95 ms | P99 ms | Median CPU ms | Median peak MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `ndjson_changing_layout_sum` | 27.90 → 30.20 | +8.2% | 45.72 → 46.64 | +2.0% | [-76.77, +65.67] | 161.69 → 144.84 | 26.62 → 28.97 | 7.4 → 7.4 |
| `json_changing_layout_sum` | 32.70 → 35.84 | +9.6% | 41.61 → 50.43 | +21.2% | [-11.91, +15.77] | 75.74 → 95.07 | 31.47 → 34.55 | 24.3 → 24.2 |
| `ndjson_cross_sum` | 32.42 → 29.45 | -9.1% | 44.12 → 40.06 | -9.2% | [-46.55, +3.35] | 132.91 → 134.91 | 31.14 → 28.22 | 7.3 → 7.3 |
| `json_cross_sum` | 32.94 → 31.63 | -4.0% | 41.41 → 42.21 | +1.9% | [-5.96, +36.36] | 141.20 → 114.05 | 31.63 → 30.29 | 23.0 → 22.7 |
| `ndjson_dynamic_sum` | 25.76 → 19.96 | -22.5% | 35.41 → 32.75 | -7.5% | [-39.04, +5.69] | 127.47 → 60.07 | 24.55 → 18.73 | 7.3 → 7.5 |
| `json_dynamic_sum` | 31.55 → 26.65 | -15.5% | 51.64 → 37.67 | -27.0% | [-52.09, -0.68] | 98.32 → 62.83 | 30.29 → 25.29 | 22.5 → 22.3 |

Pooling both experiments gives 208 pairs for the rotating layouts and 384 for each compact or dynamic query. The sample counts and workload order were set before timing the final build.

| Workload | Median ms | Change | P95 ms | P95 change | 95% interval for ΔP95 ms | P99 ms | Median CPU ms | Median peak MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `json_changing_layout_sum` | 33.49 → 36.64 | +9.4% | 43.85 → 50.42 | +15.0% | [+0.66, +10.45] | 64.81 → 68.62 | 32.03 → 35.30 | 24.2 → 24.2 |
| `ndjson_changing_layout_sum` | 27.73 → 30.22 | +9.0% | 40.22 → 43.97 | +9.3% | [-6.09, +44.24] | 151.53 → 123.95 | 26.56 → 29.02 | 7.4 → 7.4 |
| `json_dynamic_sum` | 31.36 → 26.84 | -14.4% | 46.63 → 36.56 | -21.6% | [-17.72, -6.16] | 126.68 → 62.83 | 30.07 → 25.47 | 22.5 → 22.3 |
| `ndjson_dynamic_sum` | 25.95 → 20.25 | -22.0% | 38.59 → 32.75 | -15.1% | [-24.13, +2.86] | 115.22 → 164.53 | 24.61 → 18.89 | 7.3 → 7.5 |
| `json_cross_sum` | 34.45 → 32.94 | -4.4% | 47.55 → 45.60 | -4.1% | [-9.03, +8.93] | 110.58 → 104.18 | 33.11 → 31.56 | 23.0 → 22.7 |
| `ndjson_cross_sum` | 34.50 → 31.40 | -9.0% | 48.01 → 46.05 | -4.1% | [-6.53, +4.17] | 107.14 → 134.91 | 33.12 → 30.14 | 7.3 → 7.3 |

### Direct comparison with the build before the regression

These 48 pairs on CPU 3 use `40e563d` as the baseline. This smaller experiment checks the median against the [previous report](PERFORMANCE_2026-12-25.md). At this sample size P99 is the maximum.

| Workload | Median ms | Change | P95 ms | P95 change | 95% interval for ΔP95 ms | P99 ms | Median CPU ms | Median peak MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `json_spaced_sum` | 44.88 → 38.89 | -13.3% | 60.12 → 45.95 | -23.6% | [-23.16, +23.61] | 68.48 → 80.84 | 43.61 → 37.72 | 26.4 → 26.5 |
| `ndjson_spaced_sum` | 40.93 → 34.47 | -15.8% | 46.38 → 40.96 | -11.7% | [-37.78, +1.22] | 76.12 → 46.88 | 39.56 → 33.14 | 7.1 → 7.3 |
| `json_dynamic_sum` | 31.30 → 27.69 | -11.5% | 38.51 → 33.64 | -12.7% | [-7.18, +44.61] | 40.54 → 80.92 | 30.11 → 26.41 | 22.4 → 22.3 |
| `ndjson_dynamic_sum` | 31.29 → 19.87 | -36.5% | 38.55 → 26.94 | -30.1% | [-16.51, -7.33] | 43.45 → 30.49 | 30.34 → 18.54 | 7.0 → 7.4 |

### Controls

The controls have 32 pairs per CPU, 64 in total. The rotating layouts change field order and separator spacing and include duplicate keys. The last occurrence of the numeric field must win. The two array controls load 300,000 lines with and without printing them. P99 is the maximum for this table.

| Workload | Median ms | Change | P95 ms | P95 change | 95% interval for ΔP95 ms | P99 ms | Median CPU ms | Median peak MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `ndjson_varying_tag_sum` | 18.44 → 15.80 | -14.4% | 22.73 → 20.29 | -10.7% | [-5.16, +4.05] | 92.61 → 62.00 | 17.08 → 14.47 | 7.4 → 7.4 |
| `ndjson_stream_sum` | 12.08 → 12.70 | +5.1% | 18.15 → 17.19 | -5.3% | [-3.27, +2.23] | 21.39 → 18.76 | 10.93 → 11.35 | 7.4 → 7.5 |
| `json_changing_layout_sum` | 36.02 → 38.38 | +6.6% | 44.17 → 49.85 | +12.9% | [+2.31, +8.06] | 48.39 → 52.48 | 34.52 → 37.03 | 24.2 → 24.2 |
| `ndjson_changing_layout_sum` | 27.49 → 30.43 | +10.7% | 34.16 → 36.17 | +5.9% | [-0.15, +7.86] | 37.92 → 86.51 | 26.02 → 29.08 | 7.4 → 7.4 |
| `ndjson_filtered_groups` | 41.40 → 41.34 | -0.1% | 55.12 → 47.48 | -13.8% | [-14.10, -2.29] | 63.31 → 52.75 | 40.03 → 39.59 | 7.4 → 7.4 |
| `mapfile_load` | 32.28 → 31.63 | -2.0% | 39.33 → 39.68 | +0.9% | [-1.79, +3.65] | 40.83 → 43.58 | 30.87 → 30.06 | 22.3 → 22.7 |
| `mapfile_lines` | 58.74 → 59.92 | +2.0% | 70.81 → 85.62 | +20.9% | [-11.67, +32.24] | 1065.66 → 179.97 | 56.56 → 58.39 | 38.3 → 38.5 |

Each editor workload has 128 fresh terminal sessions per build, split equally between CPUs. Timing starts at the first key or paste and ends at the next prompt after submission with CR. History searches 10,000 entries. Mixed text alternates ASCII and CJK characters.

| Editor | Median ms | P95 ms | P99 ms |
|---|---:|---:|---:|
| `history` | 7.04 → 7.32 | 13.65 → 16.30 | 19.53 → 20.88 |
| `mixed` | 7.35 → 7.66 | 12.90 → 12.13 | 18.93 → 38.73 |

## Correctness and compatibility

- Rust tests completed with 2,457 passing and eight ignored with all
  features, 2,346 passing and four ignored without default features.
  Rustfmt, Clippy with warnings denied under both configurations, rustdoc
  with warnings denied and six Python statistics tests passed.
- The Bash 5.2.37 gate passed all 47 fixtures. Separate comparisons
  matched 1,288 startup invocations, 10,716 `mapfile` cases, 34,752 list
  expansions and 52,200 `read` cases for each of file and pipe input.
  The foreground run of the separate corpus matched 1,266 of 1,269
  probes. Two differences are Jsh syntax for typed `let` and JSON object
  literals. The third is a whole-second `SECONDS` timing probe.
- A first corpus run launched as a background job matched 1,259 probes
  and reported eight unexpected signal differences. With SIGINT and
  SIGQUIT inherited as ignored, Bash retains the ignored dispositions
  while Jsh can install a trap. A focused comparison reproduced this on
  both `646a72c` and `fbf474c`. Rerunning the corpus in the foreground
  removed the eight extra differences. Background signal parity remains
  open.
- An [extended printf comparison](../scripts/check_printf.py) matched
  197 of 206 cases by exit status, stdout bytes and diagnostic presence.
  It reported five differences for binary-prefixed dynamic width and
  precision, two for command-local assignments shadowing `%n` targets,
  one for a `-v` assignment that cuts a UTF-8 character and one for `%c`,
  which deliberately emits a whole character in Jsh. Run
  `python3 scripts/check_printf.py --jsh target/release/jsh` to see the
  remaining differences on the host Bash. This optional comparison
  returns a nonzero exit status when it finds differences.
- `python3 scripts/check_value_pipelines.py --jsh target/release/jsh --precision --large`
  verified 5,950 CLI runs, 16,500 group means, 350 mixed averages and
  medians, 2,048 exact mixed sums and means, 1.1 million rows per format
  under 96 MiB and a 1,048,577-row rank window under 64 MiB.
- Additional local comparisons with `646a72c` matched all 180 mixed
  whitespace and encoding checks and 196 numeric, buffering, signal
  and size-limit checks. The checked-in tests include malformed bytes
  in rejected records, duplicate keys, layout changes and interrupted
  commands. Another 1,458 command, file and stdin comparisons against
  `abc1514` found no change in status or output for command terminators.

## Reproduction

From the repository root, recompute the two primary startup distributions
and six query distributions from the checked-in reports.

```bash
d=docs/performance/tail_2026-12-25
for case in simple short_script; do
  python3 scripts/summarize_startup.py --case "$case" \
    "$d"/{launch-3,launch-4,repeat-4,repeat-3}.json
done
python3 scripts/summarize_pipelines.py \
  "$d"/{queries-3,queries-4,more-4,more-3}.json
python3 scripts/summarize_pipelines.py "$d"/control-{3,4}.json
python3 scripts/summarize_pipelines.py "$d"/before-regression.json
python3 scripts/summarize_pipelines.py "$d"/followup-{4,3}.json
python3 scripts/summarize_pipelines.py --case json_changing_layout_sum \
  --case ndjson_changing_layout_sum "$d"/{control-3,control-4,followup-4,followup-3}.json
python3 scripts/summarize_pipelines.py --case json_dynamic_sum --case ndjson_dynamic_sum \
  --case json_cross_sum --case ndjson_cross_sum \
  "$d"/{queries-3,queries-4,more-4,more-3,followup-4,followup-3}.json
```

Substitute `d=docs/performance/tail_2026-12-25/first` to reproduce the
intermediate results. That run omitted `terminated_builtin`.

To collect new samples on Linux, build each revision using
`cargo build --release --locked --all-features`. Set `old`, `new` and
`earlier` to the respective executable paths for `646a72c`, `fbf474c`
and `40e563d`. Run the current scripts under Bash with GNU time installed.
Choose available CPU IDs on the test machine.

```bash
set -eu
out=$(mktemp -d)
launch() {
  taskset -c "$cpu" python3 scripts/bench_startup.py \
    --binary previous "$old" --binary new "$new" "$@"
}
measure() {
  taskset -c "$cpu" python3 scripts/bench_value_pipelines.py \
    --baseline "$old" --baseline-ref 646a72c --candidate "$new" \
    --rows 300000 --warmups 2 "$@"
}
for cpu in 3 4; do
  launch --case simple --case short_script --case terminated_builtin --case positional_printf \
    --case literal_script --case literal_printf --samples 800 \
    --output "$out/launch-$cpu.json"
  launch --method blocking --case many_positionals --samples 160 \
    --output "$out/many-$cpu.json"
  measure --samples 60 --case json_spaced_sum --case ndjson_spaced_sum \
    --case ndjson_dynamic_sum --case json_dynamic_sum \
    --case json_cross_sum --case ndjson_cross_sum \
    --output "$out/queries-$cpu.json"
  measure --samples 32 --case ndjson_varying_tag_sum --case ndjson_stream_sum \
    --case json_changing_layout_sum --case ndjson_changing_layout_sum \
    --case ndjson_filtered_groups --case mapfile_load --case mapfile_lines \
    --output "$out/control-$cpu.json"
done
for cpu in 4 3; do
  launch --method blocking --case simple --case short_script \
    --samples 2000 --output "$out/repeat-$cpu.json"
  measure --samples 60 --case ndjson_cross_sum --case json_cross_sum \
    --case json_dynamic_sum --case ndjson_dynamic_sum \
    --case ndjson_spaced_sum --case json_spaced_sum --output "$out/more-$cpu.json"
  taskset -c "$cpu" python3 scripts/bench_editor.py --baseline "$old" \
    --candidate "$new" --case history --case mixed --enter cr \
    --samples 64 --output "$out/editor-$cpu.json"
done
taskset -c 3 python3 scripts/bench_value_pipelines.py --baseline "$earlier" \
  --baseline-ref 40e563d --candidate "$new" --rows 300000 --warmups 2 \
  --samples 48 --case json_spaced_sum --case ndjson_spaced_sum \
  --case ndjson_dynamic_sum --case json_dynamic_sum \
  --output "$out/before-regression.json"
for cpu in 4 3; do
  measure --samples 72 --case ndjson_changing_layout_sum \
    --case json_changing_layout_sum --case ndjson_cross_sum \
    --case json_cross_sum --case ndjson_dynamic_sum --case json_dynamic_sum \
    --output "$out/followup-$cpu.json"
done
```
