# Dynamic NDJSON, rotating fields and array output across four CPUs

For 300,000 records, the median dynamic NDJSON sum fell 8.6%, from
19.83 to 18.13 ms. The observed P99 fell 5.4%, from 83.51 to 78.96 ms.
The 95% interval for the P99 change spans −50.62 to +54.21 ms across
1,600 pairs. CPU P99 rose from 66.61 to 68.75 ms. These measurements
leave the remaining tail risk unresolved.

With repeating field layouts, median time fell 19.8% for JSON and 27.1%
for NDJSON compared with the previous build. P95 fell 23.1% and 19.7%
respectively. Both P95 intervals exclude zero. The improved rotation
medians also hold in a direct comparison with the version preceding
the regression, with reductions of 8.7% and 20.8% respectively.

Loading and printing the entire array with `mapfile` and `printf` took
34.4% less time at the median. P95 dropped from 128.46 to 59.68 ms
and median peak memory fell from 38.4 to 22.4 MiB. P99 fell from
684.49 to 425.35 ms, so long delays still occur. Only the P95 interval
excludes zero among the two tail estimates.

Simple launch P99 changed by −5.6%, from 4.732 to 4.469 ms, and short
script P99 by +1.4%, from 3.838 to 3.890 ms. Both changes are uncertain.
Medians were slightly higher for both workloads.

## What changed since the first comparison

The [first release candidate](PERFORMANCE_LAYOUTS_2026-12-25.md)
reduced the median for rotating records and the cost of printing arrays.
Dynamic NDJSON P99 still rose in both the main run and an independent
repeat. In the combined 2,400 pairs, 43 of 53 samples over 100 ms had
another such sample immediately before or after them in the same file.
The separate same-binary test also showed a large difference between
labels. These observations motivated two changes.

- The final scanner compares the full previously validated prefix of a
  short field in two overlapping or adjacent spans. Lengths of four to
  eight bytes use two four-byte comparisons. Lengths of nine to sixteen
  use two eight-byte comparisons. Other lengths retain ordinary slice
  equality. An unselected plain string still goes through the same string
  validator, but the scanner only needs its end position. Missing keys,
  last duplicate wins, malformed values and complete row framing retain
  their existing semantics.
- The new `--order-seed` option shuffles which build runs first in
  pipeline comparisons. Each build runs first twice per four pairs.
  Each case records the actual order in `first_build`. Batches use seeds
  3301 through 3304, combined with the workload name. Warmups and startup
  comparisons still alternate order. The historical default is unchanged.

## Measurement

Arrows compare `56c903c` with the release built from `b105b21` unless
otherwise indicated. All binaries used Rust 1.100.1 with all features,
locked dependencies and release optimization. The
[raw observations](performance/prefixes_2026-12-25/) retain the binary
SHA-256 digests. A [batch log](performance/prefixes_2026-12-25/timing.txt)
tracks UTC start times and cgroup throttling counters. The Linux x86-64
VM reported AMD EPYC 9V74, a four-CPU quota and Python 3.12.14.
Batches ran on logical CPUs 3, 4, 0 and 2 in order.

Each observation starts a fresh process on warm file caches, and every
run checks output. All timed observations are retained. Times include
launch and exit. Pipeline times include GNU time, which also records peak
resident memory. CPU time sums child user and system time. Medians pool
the individual observations. P95 and P99 use nearest ranks.

Each interval estimates the change in wall time in milliseconds, final
minus reference. The paired bootstrap resamples consecutive nonoverlapping
blocks separately within each file, with both builds kept together. It
uses 2,000 draws, seed 811934, blocks of four rounds for pipelines and 40
for startup. An interval spanning zero leaves the direction uncertain.
These estimates apply to individual comparisons on a shared host,
without correction for testing multiple workloads. Results from the
previous study are excluded from the new estimates.

## Main workloads

Each pipeline reads 300,000 rows after two warmups per build. Dynamic
NDJSON reads a regular file on standard input. It sums every `ms` as
service, status and region change. Its P99 is the 17th slowest run per
build. The other three P99 values are the fourth slowest. Array output
checks every byte of 300,000 lines with spaces, tabs and backslashes.
The rotating records repeat four combinations of field order, spacing
and optional keys. Two include an earlier `ms` that must be ignored.

| Workload | Pairs | Median ms | Change | P95 ms | 95% interval for ΔP95 ms | P99 ms | 95% interval for ΔP99 ms | Median CPU ms | CPU P99 ms | Median peak MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `ndjson_dynamic_sum` | 1600 | 19.83 → 18.13 | -8.6% | 28.38 → 26.30 | [-3.47, +0.20] | 83.51 → 78.96 | [-50.62, +54.21] | 18.50 → 16.81 | 66.61 → 68.75 | 7.4 → 7.1 |
| `mapfile_lines` | 320 | 54.02 → 35.46 | -34.4% | 128.46 → 59.68 | [-136.89, -17.45] | 684.49 → 425.35 | [-624.54, +152.16] | 52.52 → 34.00 | 616.06 → 374.51 | 38.4 → 22.4 |
| `json_changing_layout_sum` | 320 | 36.49 → 29.26 | -19.8% | 54.84 → 42.18 | [-33.91, -2.92] | 130.07 → 115.57 | [-119.51, +109.22] | 35.09 → 27.93 | 125.16 → 80.83 | 24.1 → 24.2 |
| `ndjson_changing_layout_sum` | 320 | 29.05 → 21.16 | -27.1% | 38.35 → 30.80 | [-12.18, -5.61] | 104.78 → 63.23 | [-107.85, +64.95] | 27.76 → 19.84 | 55.83 → 39.26 | 7.4 → 7.1 |

## Distribution by batch

Dynamic NDJSON and array output both had lower P99 in three of the
four batches. The slowest dynamic run increased from 375.03 to
563.77 ms. The slowest full array output increased from 830.67 to
919.51 ms, even as the number above 100 ms fell from 18 to eight.
Cgroup throttling counters stayed constant throughout the measurement.

Times are in milliseconds. The second table counts slow samples, with a
separate count of pairs where both builds took over 100 ms. No threshold
is used to filter results.

| Workload | Rank | Batch 1 · CPU 3 | Batch 2 · CPU 4 | Batch 3 · CPU 0 | Batch 4 · CPU 2 |
|---|---:|---:|---:|---:|---:|
| `ndjson_dynamic_sum` | P50 | 20.01 → 18.43 | 19.14 → 17.55 | 21.14 → 19.34 | 19.46 → 17.52 |
| `ndjson_dynamic_sum` | P95 | 30.86 → 26.59 | 25.11 → 23.87 | 31.29 → 30.02 | 25.85 → 24.03 |
| `ndjson_dynamic_sum` | P99 | 219.45 → 167.14 | 59.84 → 116.65 | 58.15 → 43.34 | 60.17 → 41.15 |
| `mapfile_lines` | P50 | 52.77 → 35.73 | 53.00 → 35.07 | 56.51 → 36.13 | 55.83 → 34.51 |
| `mapfile_lines` | P95 | 80.12 → 58.19 | 78.50 → 48.40 | 202.46 → 71.81 | 138.09 → 66.44 |
| `mapfile_lines` | P99 | 684.49 → 299.09 | 830.67 → 83.58 | 725.49 → 445.83 | 520.17 → 919.51 |
| `json_changing_layout_sum` | P50 | 36.68 → 29.10 | 35.46 → 28.32 | 36.60 → 31.33 | 37.51 → 29.24 |
| `json_changing_layout_sum` | P95 | 84.64 → 43.49 | 42.30 → 33.35 | 54.84 → 60.64 | 47.70 → 36.11 |
| `ndjson_changing_layout_sum` | P50 | 31.38 → 22.23 | 27.49 → 20.39 | 28.75 → 20.81 | 29.38 → 22.10 |
| `ndjson_changing_layout_sum` | P95 | 45.81 → 31.23 | 34.53 → 27.12 | 34.55 → 28.03 | 37.71 → 31.36 |
| `ndjson_irregular_layout_sum` | P50 | 30.16 → 30.18 | 31.89 → 30.59 | 37.72 → 33.23 | 30.96 → 32.41 |
| `ndjson_irregular_layout_sum` | P95 | 37.27 → 33.94 | 53.91 → 37.41 | 47.84 → 56.69 | 55.41 → 68.83 |
| `simple` | P99 | 5.179 → 4.148 | 7.521 → 6.101 | 3.704 → 4.223 | 3.740 → 3.940 |
| `short_script` | P99 | 4.527 → 4.340 | 3.197 → 3.372 | 3.897 → 3.962 | 3.913 → 3.730 |

| Workload | Pairs | >100 ms | >200 ms | >400 ms | Worst ms | Both >100 ms in same round |
|---|---:|---:|---:|---:|---:|---:|
| `ndjson_dynamic_sum` | 1600 | 14 → 13 | 7 → 7 | 0 → 2 | 375.03 → 563.77 | 4 |
| `mapfile_lines` | 320 | 18 → 8 | 11 → 6 | 8 → 4 | 830.67 → 919.51 | 5 |
| `json_changing_layout_sum` | 320 | 5 → 4 | 1 → 2 | 0 → 0 | 306.29 → 209.74 | 1 |
| `ndjson_changing_layout_sum` | 320 | 4 → 2 | 1 → 1 | 0 → 0 | 308.03 → 337.07 | 1 |

### Sensitivity to launch order

Each row below covers only pairs with the specified build running
first. These are descriptive subsets of the results above, with no
additional samples. The last column counts elapsed times over 100 ms
for the previous and final builds in that order.

| Workload | First | Pairs | Median ms | P95 ms | P99 ms | >100 ms |
|---|---:|---:|---:|---:|---:|---:|
| `ndjson_dynamic_sum` | previous | 800 | 19.74 → 18.16 | 28.50 → 27.82 | 95.25 → 89.08 | 8 → 8 |
| `ndjson_dynamic_sum` | final | 800 | 19.85 → 18.11 | 28.19 → 25.79 | 74.44 → 64.39 | 6 → 5 |
| `mapfile_lines` | previous | 160 | 52.80 → 34.97 | 77.03 → 59.68 | 138.09 → 299.09 | 3 → 3 |
| `mapfile_lines` | final | 160 | 54.90 → 35.90 | 293.67 → 58.19 | 782.56 → 445.83 | 15 → 5 |

## Controls

The shuffled input permutes the four layouts within each group using
seed 83022. The named NDJSON file uses the same input as the dynamic
test through a filename operand. The array loading control prints the
length and first and last entries. Each control has 96 pairs, so its
P99 is the single slowest observation. Use P50 and P95 for comparison.

The median for a named NDJSON file fell 11.0%. Its maximum rose from
27.31 to 49.57 ms. The compact JSON filter showed lower P95 and a lower
maximum. Medians rose 0.1% and 0.7% for the spaced JSON and NDJSON
filters and 0.8% for array loading alone.

| Workload | Pairs | Median ms | Change | P95 ms | 95% interval for ΔP95 ms | P99 ms | 95% interval for ΔP99 ms | Median CPU ms | CPU P99 ms | Median peak MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `ndjson_irregular_layout_sum` | 96 | 31.73 → 31.09 | -2.0% | 53.91 → 51.80 | [-100.41, +20.99] | 279.51 → 104.85 | [-174.66, +17.61] | 30.28 → 29.64 | 240.42 → 100.81 | 7.3 → 7.1 |
| `json_dynamic_sum` | 96 | 26.95 → 26.07 | -3.3% | 40.51 → 38.47 | [-7.99, +56.95] | 173.78 → 161.41 | [-12.37, +56.95] | 25.65 → 24.68 | 167.72 → 90.43 | 22.2 → 22.4 |
| `ndjson_stream_sum` | 96 | 12.72 → 12.33 | -3.0% | 16.50 → 15.96 | [-3.07, +4.30] | 22.16 → 24.37 | [-0.58, +5.56] | 11.54 → 10.98 | 20.73 → 22.97 | 7.4 → 7.1 |
| `ndjson_varying_tag_sum` | 96 | 15.81 → 14.67 | -7.2% | 24.30 → 24.88 | [-64.51, +28.63] | 148.97 → 52.22 | [-117.45, +24.63] | 14.43 → 13.32 | 90.14 → 35.27 | 7.3 → 7.1 |
| `ndjson_dynamic_file_sum` | 96 | 20.17 → 17.95 | -11.0% | 24.91 → 25.29 | [-3.67, +12.64] | 27.31 → 49.57 | [+0.92, +24.65] | 18.77 → 16.60 | 26.30 → 36.80 | 7.2 → 7.1 |
| `json_cross_sum` | 96 | 33.95 → 33.19 | -2.2% | 74.55 → 48.86 | [-105.07, -3.87] | 428.92 → 56.46 | [-375.45, -35.55] | 32.35 → 31.99 | 375.59 → 54.98 | 22.6 → 22.8 |
| `json_spaced_sum` | 96 | 38.43 → 38.47 | +0.1% | 60.54 → 50.59 | [-18.69, +11.74] | 214.94 → 132.12 | [-82.82, +11.74] | 37.07 → 37.08 | 212.03 → 90.86 | 26.4 → 26.6 |
| `ndjson_spaced_sum` | 96 | 35.27 → 35.50 | +0.7% | 52.10 → 54.48 | [-6.15, +12.42] | 106.59 → 75.93 | [-46.35, +12.05] | 34.00 → 33.89 | 62.40 → 59.93 | 7.2 → 7.2 |
| `mapfile_load` | 96 | 29.12 → 29.36 | +0.8% | 37.81 → 41.70 | [-6.05, +10.75] | 49.90 → 75.22 | [-6.05, +25.32] | 28.08 → 28.06 | 48.53 → 73.85 | 22.6 → 22.5 |

## Isolating the prefix comparison

This separate experiment compares `a000b2d` directly with `b105b21`
using the same seeded ordering. Only the short prefix and unselected
string changes affect the runtime between these two builds. These
480 pairs are separate from the main comparison.

The median fell 6.6% from 19.13 to 17.88 ms. P99 rose from 145.24 to
149.89 ms. Its change interval includes both large gains and large
losses, so this experiment does not establish a tail improvement.

| Workload | Pairs | Median ms | Change | P95 ms | 95% interval for ΔP95 ms | P99 ms | 95% interval for ΔP99 ms | Median CPU ms | CPU P99 ms | Median peak MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `ndjson_dynamic_sum` | 480 | 19.13 → 17.88 | -6.6% | 26.95 → 25.80 | [-8.87, +13.54] | 145.24 → 149.89 | [-118.53, +87.35] | 17.78 → 16.58 | 112.57 → 124.23 | 7.0 → 7.1 |

## Before the rotation regression

Here the baseline is `646a72c`. These 128 pairs on CPUs 0 and 2 check
median recovery against the version preceding the reported regression.
P99 is the second slowest observation.

| Workload | Pairs | Median ms | Change | P95 ms | 95% interval for ΔP95 ms | P99 ms | 95% interval for ΔP99 ms | Median CPU ms | CPU P99 ms | Median peak MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `json_changing_layout_sum` | 128 | 31.96 → 29.18 | -8.7% | 42.89 → 40.26 | [-6.23, +8.20] | 48.05 → 73.41 | [-216.77, +105.75] | 30.60 → 27.76 | 46.71 → 70.78 | 24.2 → 24.1 |
| `ndjson_changing_layout_sum` | 128 | 26.23 → 20.78 | -20.8% | 45.43 → 27.92 | [-51.70, -3.42] | 101.07 → 48.51 | [-156.02, -8.77] | 24.83 → 19.60 | 97.42 → 42.99 | 7.3 → 7.1 |

## Startup

Each workload uses six warmups per build per batch. Python blocks until
the child exits, with a deadline for the batch. The main cases run
`true` and a short script that assigns, doubles and tests an integer.
Two additional cases include a final newline or read a literal command
from a script file. They run on the same four CPUs.

The script file remains a concern. Its P99 was 18.5% higher, with a
change interval from −0.645 to +1.659 ms. A builtin terminated with
a newline measured 9.6% lower at P99, also with an inconclusive interval.

| Workload | Pairs | Median ms | P95 ms | P99 ms | P99 change | 95% interval for ΔP99 ms | CPU median ms | CPU P99 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `simple` | 6400 | 1.153 → 1.158 | 1.990 → 2.067 | 4.732 → 4.469 | -5.6% | [-1.300, +0.765] | 0.985 → 0.988 | 3.096 → 3.079 |
| `short_script` | 6400 | 1.318 → 1.334 | 2.321 → 2.397 | 3.838 → 3.890 | +1.4% | [-0.346, +0.458] | 1.144 → 1.159 | 3.189 → 3.325 |
| `terminated_builtin` | 1600 | 1.157 → 1.160 | 1.763 → 1.693 | 3.189 → 2.881 | -9.6% | [-0.999, +0.385] | 0.987 → 0.989 | 2.450 → 2.263 |
| `literal_script` | 1600 | 1.257 → 1.264 | 2.752 → 2.643 | 4.613 → 5.466 | +18.5% | [-0.645, +1.659] | 1.074 → 1.079 | 3.195 → 3.655 |

## Correctness and scope

- The full test run passed 2,470 tests with all features and 2,359
  without default features. Eight and four tests respectively were
  ignored. Rustfmt, Clippy in both configurations, rustdoc with warnings
  denied and 11 Python measurement tests passed.
- The prefix unit test changes each byte and checks every truncation
  for lengths 0 through 65. Another 1,993 comparisons with the first
  candidate checked stdout, stderr, status and expected behavior. They
  included 916 strict NDJSON, 769 JSON and 308 lenient NDJSON cases.
  Coverage included changed keys of identical length, invalid or split
  input, duplicate escaped keys, unselected strings and malformed tails.
  All matched. A separate 376 comparisons with `56c903c` included input
  limits, interruptions, numerical errors and split records.
- The release [pipeline verification](../scripts/check_value_pipelines.py)
  checked 5,950 CLI runs, 16,500 group means, 350 mixed averages and
  medians and 2,048 exact mixed sums and means. Each format processed
  1.1 million rows under 96 MiB. The rank test used 1,048,577 rows
  under 64 MiB.
- The Bash 5.2.37 gate passed all 47 fixtures. The release matched
  1,288 startup invocations, 10,716 `mapfile` cases, 34,752 list
  expansions and 52,200 `read` cases for each of file and pipe input.
  The separate corpus matched 1,267 of 1,269. The optional extended
  `printf` comparison remains at 197 of 206 matches. The [first report
  details](PERFORMANCE_LAYOUTS_2026-12-25.md#correctness-and-compatibility)
  cover the remaining differences, including ignored XFSZ in trap listings
  and signals passed to background commands launched by Jsh itself.

## Reproduction

Use this checkout for scripts. Build the four revisions in separate
worktrees with `cargo build --release --all-features --locked`. Use
Linux, Python 3.12, `taskset` and GNU time. Set `GNU_TIME` if it lives
outside `/usr/bin/time`. Supply four allowed CPU IDs and a fresh output
directory.

```bash
d=docs/performance/prefixes_2026-12-25
bash "$d/run.sh" /path/to/56c903c /path/to/b105b21 /path/to/a000b2d /path/to/646a72c 3 4 0 2 results
```

Recompute the estimates from the archived data below. Use `d=results`
for local measurements.

```bash
d=docs/performance/prefixes_2026-12-25
for group in dynamic main controls interim earlier; do
  python3 scripts/summarize_pipelines.py "$d"/"$group"-*.json
done
for name in simple short_script; do
  python3 scripts/summarize_startup.py --case "$name" "$d"/launch-*.json
done
for name in terminated_builtin literal_script; do
  python3 scripts/summarize_startup.py --case "$name" "$d"/commands-*.json
done
```
