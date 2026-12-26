# Dynamic NDJSON, array lookups and startup · 2026-12-26

We compared jsh `d0c06f3` with `9080814` in 28,608 paired runs on
a shared Linux host. After observing slower P99 for rotating fields,
we ran 5,120 additional pairs on that workload. The two series below
report the original and follow-up results separately.

- **Dynamic NDJSON** ran 4.9% faster at the median. P95 fell by
  1.24 ms. P99 changed from 31.37 to 31.02 ms, with 43 launches
  over 30 ms in each build. The P99 minus P95 gap grew from 12.75
  to 13.64 ms. Both the P99 and gap intervals include zero. The
  smaller same-build control showed a 22% P99 difference by itself.
- **Rotating fields** had a 14.7% higher P99 in the main series and
  a 5.6% lower P99 in the follow-up. The combined change was −1.6%.
  All three intervals include zero. Both rotating and dynamic inputs
  used 260 KiB less memory at the median peak.
- **Four array lookups** saved 1,334 KiB in median peak RSS. P99
  fell by 23.7% to 22.54 ms. The 95% interval for the change was
  −16.91 to −1.84 ms. With 1,000 distributed reads the full index
  still gets built. Peak RSS was unchanged at the median and the
  GNU time median rose 1.2%.
- **Full array output** used 96 KiB less memory at the median. Its
  P99 fell 9.7% on workspace files and rose 108.8% on tmpfs. Both
  intervals include zero. The tmpfs P99 and gap remain concerns.
- **Startup** took 6.0% less time at the median for three-row queries
  and 5.0% less with `-euo pipefail`. The single-command script had
  a 0.3% higher median and a 42.8% lower P99. The stateful environment
  case recorded a 4.3% higher P99. All seven startup P99 intervals
  include zero.

## Direct launches on workspace files

Arrows run from `9080814` to `d0c06f3`. Intervals give the change in milliseconds. Negative values indicate shorter times. The combined dynamic series includes the main and extra runs. Each other row uses the main runs alone.

| Workload | Method | Pairs | Median ms | Δ | P95 ms | 95% interval for ΔP95 | P99 ms | Δ | 95% interval for ΔP99 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Dynamic | Direct + extra | 4,096 | 9.83 → 9.35 | -4.9% | 18.62 → 17.38 | [-1.96, -0.36] | 31.37 → 31.02 | -1.1% | [-10.37, +5.19] |
| Rotating | Direct | 2,048 | 10.38 → 10.08 | -2.9% | 19.00 → 18.16 | [-1.99, +0.48] | 31.62 → 36.26 | +14.7% | [-3.52, +23.16] |
| Four lookups | Direct | 2,048 | 10.87 → 8.34 | -23.2% | 17.40 → 13.87 | [-4.45, -2.67] | 29.55 → 22.54 | -23.7% | [-16.91, -1.84] |
| Full output | Direct | 2,048 | 9.86 → 9.77 | -0.9% | 18.12 → 16.91 | [-2.50, +0.28] | 44.65 → 40.31 | -9.7% | [-16.12, +47.80] |

| Workload | Method | P99 − P95 ms | 95% interval for Δgap | Median CPU ms | Δ | P99 CPU ms | 95% interval for CPU ΔP99 |
|---|---:|---:|---:|---:|---:|---:|---:|
| Dynamic | Direct + extra | 12.75 → 13.64 | [-8.97, +6.24] | 9.37 → 8.88 | -5.2% | 27.71 → 27.87 | [-4.37, +4.27] |
| Rotating | Direct | 12.61 → 18.11 | [-2.54, +23.89] | 9.93 → 9.62 | -3.1% | 28.31 → 33.52 | [-1.76, +24.01] |
| Four lookups | Direct | 12.15 → 8.67 | [-13.10, +1.30] | 10.43 → 7.91 | -24.1% | 25.59 → 19.80 | [-9.51, -1.73] |
| Full output | Direct | 26.52 → 23.41 | [-14.68, +48.90] | 9.32 → 9.26 | -0.6% | 29.23 → 31.46 | [-12.58, +45.63] |

### Per-batch direct P99 in milliseconds

| Batch | CPU | Dynamic | Rotating | Four lookups | Full output |
|---|---:|---:|---:|---:|---:|
| 1 | 3 | 57.52 → 47.30 | 50.55 → 66.37 | 19.93 → 24.56 | 30.54 → 40.91 |
| 2 | 0 | 29.74 → 25.34 | 28.65 → 24.48 | 28.87 → 16.30 | 46.26 → 45.44 |
| 3 | 2 | 47.77 → 32.34 | 34.45 → 37.73 | 26.11 → 19.68 | 39.47 → 48.94 |
| 4 | 4 | 26.22 → 26.74 | 22.94 → 18.11 | 32.18 → 29.00 | 33.43 → 26.96 |

Dynamic uses 1,024 pairs per CPU across the two direct runs. Other workloads have 512 pairs per CPU. The following table recomputes P99 after omitting each CPU in turn and separately by launch order. It also counts direct samples above 30 and 50 ms over the full set.

| Workload | Range of ΔP99 omitting one CPU | Old first ΔP99 | New first ΔP99 | >30 ms | >50 ms | Max ms |
|---|---:|---:|---:|---:|---:|---:|
| Dynamic | -8.3% to +2.7% | +14.1% | -6.9% | 43 → 43 | 24 → 20 | 582.06 → 342.94 |
| Rotating | +11.0% to +21.4% | +21.2% | +11.7% | 22 → 28 | 7 → 15 | 112.10 → 349.09 |
| Four lookups | -33.0% to -16.9% | -47.9% | -10.5% | 19 → 11 | 3 → 4 | 470.53 → 345.67 |
| Full output | -20.3% to +7.3% | +25.6% | -20.3% | 32 → 31 | 16 → 16 | 327.53 → 353.07 |

For dynamic NDJSON with 16-pair blocks the 95% intervals in milliseconds were [-1.92, -0.41] for ΔP95, [-8.48, +5.56] for ΔP99 and [-7.48, +6.73] for the change in the P99 minus P95 gap.

### Independent controls and the main dynamic subset

The first row isolates the main half of the dynamic data above. The next two rows use tmpfs. The final two compare the same new executable under both labels and illustrate timing variation. They do not adjust any other measurement.

| Workload | Method | Pairs | Median ms | Δ | P95 ms | 95% interval for ΔP95 | P99 ms | Δ | 95% interval for ΔP99 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Dynamic | Direct | 2,048 | 9.82 → 9.40 | -4.3% | 18.98 → 17.73 | [-2.63, +0.00] | 35.16 → 33.02 | -6.1% | [-29.91, +8.57] |
| Dynamic | tmpfs | 1,024 | 9.33 → 8.83 | -5.3% | 15.68 → 14.80 | [-2.28, +0.53] | 44.57 → 30.10 | -32.5% | [-23.39, +6.09] |
| Full output | tmpfs | 1,024 | 9.99 → 9.95 | -0.5% | 16.18 → 17.25 | [-0.04, +2.33] | 27.04 → 56.47 | +108.8% | [-10.06, +112.05] |
| Dynamic | New vs new | 512 | 9.39 → 9.46 | +0.7% | 14.78 → 15.70 | [-0.88, +2.36] | 27.80 → 21.67 | -22.0% | [-236.82, +50.98] |
| Four lookups | New vs new | 512 | 9.00 → 9.09 | +1.1% | 19.23 → 19.05 | [-4.53, +3.65] | 35.58 → 39.92 | +12.2% | [-26.41, +23.02] |

| Workload | Method | P99 − P95 ms | 95% interval for Δgap | Median CPU ms | Δ | P99 CPU ms | 95% interval for CPU ΔP99 |
|---|---:|---:|---:|---:|---:|---:|---:|
| Dynamic | Direct | 16.18 → 15.29 | [-27.96, +10.28] | 9.39 → 8.94 | -4.9% | 31.10 → 30.59 | [-20.08, +7.34] |
| Dynamic | tmpfs | 28.89 → 15.30 | [-22.34, +6.84] | 8.90 → 8.44 | -5.2% | 32.39 → 29.01 | [-20.90, +7.03] |
| Full output | tmpfs | 10.87 → 39.22 | [-11.56, +111.20] | 9.54 → 9.49 | -0.4% | 25.57 → 53.19 | [-10.93, +69.52] |
| Dynamic | New vs new | 13.01 → 5.96 | [-237.10, +50.31] | 8.96 → 9.00 | +0.4% | 21.52 → 20.83 | [-144.33, +42.72] |
| Four lookups | New vs new | 16.35 → 20.86 | [-25.58, +22.87] | 8.59 → 8.68 | +1.0% | 31.69 → 24.09 | [-28.73, +8.81] |

## Follow-up on field rotation

In the main series the rotating-field median fell 2.9% and P99 rose
14.7%. Launching the old build first or the new build first produced
the same direction for P99. Seven old and 15 new launches exceeded
50 ms. The 95% interval for the P99 change included zero.

We then repeated this workload alone with new seeds and the four
logical CPUs in reverse order. Each batch includes 1,024 new pairs
of old and new launches and 256 pairs comparing the new binary with
itself. The [follow-up data](performance/probes_2026-12-26/rotation/)
use the same inputs and measurement method. Follow-up P99 fell in
three batches and rose in one. The count over 50 ms fell from eight
to six. Across both series the new build still had 21 launches over
50 ms against 15 on the old build. The data do not establish a
consistent P99 improvement or slowdown.

The last row combines 2,048 main pairs and 4,096 follow-up pairs.
The control is excluded. Because we chose the workload after seeing
its P99, the combined estimate is exploratory.

| Workload | Method | Pairs | Median ms | Δ | P95 ms | 95% interval for ΔP95 | P99 ms | Δ | 95% interval for ΔP99 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Rotating | Follow-up | 4,096 | 11.07 → 10.79 | -2.6% | 18.45 → 17.68 | [-1.30, +0.01] | 28.54 → 26.95 | -5.6% | [-5.41, +1.50] |
| Rotating | New vs new | 1,024 | 10.33 → 10.24 | -0.9% | 17.09 → 17.71 | [-0.76, +2.06] | 34.50 → 37.60 | +9.0% | [-7.36, +35.91] |
| Rotating | Main + follow-up | 6,144 | 10.86 → 10.56 | -2.7% | 18.59 → 17.85 | [-1.28, -0.16] | 29.28 → 28.82 | -1.6% | [-3.22, +3.10] |

| Workload | Method | P99 − P95 ms | 95% interval for Δgap | Median CPU ms | Δ | P99 CPU ms | 95% interval for CPU ΔP99 |
|---|---:|---:|---:|---:|---:|---:|---:|
| Rotating | Follow-up | 10.09 → 9.27 | [-4.59, +1.90] | 10.60 → 10.27 | -3.1% | 25.53 → 23.66 | [-4.35, +1.03] |
| Rotating | New vs new | 17.41 → 19.89 | [-7.80, +34.92] | 9.84 → 9.82 | -0.1% | 31.82 → 34.90 | [-10.54, +39.07] |
| Rotating | Main + follow-up | 10.69 → 10.96 | [-2.37, +3.79] | 10.39 → 10.07 | -3.0% | 26.27 → 26.34 | [-2.79, +2.44] |

## Peak resident memory

Each workload has 512 GNU time pairs. The median and P99 are taken across 512 per-process peaks per executable. The last column counts batches with a lower median. Both lookup cases load the same 300,000 lines before accessing either four or 1,000 positions.

| Workload | Harness case | Median KiB | Δ KiB | Δ | P99 KiB | Lower median |
|---|---:|---:|---:|---:|---:|---:|
| Dynamic | `ndjson_dynamic_sum` | 5,708 → 5,448 | -260 | -4.6% | 5,876 → 5,612 | 4/4 |
| Rotating | `ndjson_changing_layout_sum` | 5,700 → 5,440 | -260 | -4.6% | 5,884 → 5,640 | 4/4 |
| Four lookups | `mapfile_index` | 14,358 → 13,024 | -1,334 | -9.3% | 14,564 → 13,304 | 4/4 |
| Full output | `mapfile_lines` | 13,168 → 13,072 | -96 | -0.7% | 13,376 → 13,304 | 4/4 |
| Spaced | `ndjson_spaced_sum` | 6,206 → 5,936 | -270 | -4.4% | 6,388 → 6,148 | 4/4 |
| Irregular | `ndjson_irregular_layout_sum` | 5,698 → 5,520 | -178 | -3.1% | 5,948 → 5,724 | 4/4 |
| Load | `mapfile_load` | 13,204 → 13,028 | -176 | -1.3% | 13,396 → 13,300 | 4/4 |
| Distributed | `mapfile_distributed` | 15,052 → 15,052 | +0 | +0.0% | 15,296 → 15,352 | 2/4 |

The GNU time P99 below uses the sixth slowest observation per build. Treat it as a secondary measurement. It includes the extra process and is more sensitive to individual slow launches than the larger direct comparisons.

| Workload | Method | Pairs | Median ms | Δ | P95 ms | 95% interval for ΔP95 | P99 ms | Δ | 95% interval for ΔP99 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Dynamic | GNU time | 512 | 10.47 → 10.13 | -3.3% | 17.06 → 18.95 | [-1.60, +4.10] | 24.73 → 27.31 | +10.4% | [-3.93, +18.60] |
| Rotating | GNU time | 512 | 11.49 → 11.32 | -1.5% | 19.26 → 18.62 | [-1.71, +1.20] | 26.26 → 28.49 | +8.5% | [-16.39, +7.81] |
| Four lookups | GNU time | 512 | 11.23 → 8.76 | -22.0% | 17.29 → 15.38 | [-4.76, +0.51] | 29.37 → 29.40 | +0.1% | [-24.90, +15.29] |
| Full output | GNU time | 512 | 10.37 → 10.54 | +1.6% | 18.81 → 18.83 | [-1.77, +4.58] | 28.18 → 37.09 | +31.7% | [-16.73, +22.42] |
| Spaced | GNU time | 512 | 15.13 → 15.00 | -0.9% | 22.27 → 23.14 | [-1.13, +2.27] | 31.12 → 33.85 | +8.8% | [-10.58, +13.62] |
| Irregular | GNU time | 512 | 19.48 → 19.36 | -0.6% | 30.05 → 31.73 | [-1.76, +3.79] | 74.66 → 40.34 | -46.0% | [-232.67, +1.70] |
| Load | GNU time | 512 | 9.92 → 9.92 | -0.0% | 15.26 → 14.36 | [-2.25, +0.33] | 20.62 → 19.09 | -7.4% | [-24.13, +4.38] |
| Distributed | GNU time | 512 | 14.25 → 14.42 | +1.2% | 21.47 → 22.69 | [-0.58, +3.87] | 35.68 → 33.25 | -6.8% | [-10.84, +22.98] |

## Launch times

Each workload uses 1,600 pairs of independent processes with warm file caches. Numbers include the complete command. All times below are in milliseconds.

| Case | Median | Δ | P95 | 95% interval for ΔP95 | P99 | Δ | 95% interval for ΔP99 | Median CPU |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `simple` | 1.595 → 1.599 | +0.2% | 3.935 → 3.865 | [-0.498, +0.324] | 6.472 → 5.997 | -7.3% | [-1.483, +0.218] | 1.325 → 1.313 |
| `literal_script` | 1.531 → 1.536 | +0.3% | 4.541 → 4.322 | [-0.616, +0.300] | 14.408 → 8.243 | -42.8% | [-31.325, +0.552] | 1.276 → 1.272 |
| `quoted_fields` | 1.579 → 1.534 | -2.8% | 4.566 → 4.154 | [-0.723, +0.068] | 8.136 → 7.857 | -3.4% | [-2.022, +1.708] | 1.319 → 1.266 |
| `env_script` | 4.154 → 3.966 | -4.5% | 9.887 → 9.575 | [-0.779, +1.274] | 23.806 → 22.510 | -5.4% | [-7.522, +7.543] | 2.417 → 2.284 |
| `env_state` | 5.107 → 5.095 | -0.2% | 10.806 → 11.449 | [-0.241, +1.546] | 19.120 → 19.940 | +4.3% | [-5.826, +4.850] | 3.148 → 3.118 |
| `stream_query` | 1.823 → 1.714 | -6.0% | 4.057 → 3.929 | [-0.433, +0.172] | 7.103 → 6.421 | -9.6% | [-2.227, +0.833] | 1.527 → 1.448 |
| `strict_query` | 1.931 → 1.834 | -5.0% | 4.748 → 4.142 | [-0.888, -0.118] | 7.554 → 6.502 | -13.9% | [-2.520, +0.277] | 1.611 → 1.525 |

## Investigating the earlier slowdown

The [diagnostic runs](performance/probes_2026-12-26/diagnostics/) compare
`9080814` with an earlier candidate, `56d4651`. In the first 512 direct
pairs the candidate took 8.8% longer at the median for dynamic NDJSON
and 19.0% longer for rotating fields. The effect persisted in CPU
time. We stopped that run after the first batch and the extra dynamic
series from batch two. All 7,664 pairs are archived separately and
excluded from the comparison above. Their launch script is in `5aeb291`.

Quoting `--strict` keeps the same query but requires parsing. We traced
the destinations of 64 KiB reads from redirected standard input using
[strace and this script](performance/probes_2026-12-26/diagnostics/offsets.py).
The [trace summary](performance/probes_2026-12-26/diagnostics/offsets.txt)
counts calls where the destination address modulo 4,096 was between
1 and 31 bytes, inclusive. We saw unusually high copy times in this
range in a separate read experiment on this host. These are observations
about this machine and allocation pattern. The traces were untimed.

| Revision | Dynamic, plain | Dynamic, quoted | Rotating, plain | Rotating, quoted |
|---|---:|---:|---:|---:|
| `9080814` | 0 / 258 | 0 / 258 | 0 / 286 | 0 / 286 |
| `56d4651` | 131 / 258 | 0 / 258 | 140 / 286 | 0 / 286 |
| `1437d5a` | 147 / 258 | 0 / 258 | 137 / 286 | 0 / 286 |
| `d0c06f3` | 0 / 258 | 0 / 258 | 0 / 286 | 0 / 286 |

The first three revisions left the destination up to the allocator
and any fragment of a split line. In `d0c06f3` every traced destination
was 64-byte aligned. The record reader uses existing space in its
buffer to align full windows on seekable input. On a refill it moves
at most 4 KiB of retained data for alignment, keeps the original read
size and excludes alignment bytes from the record and rewind counts.
Long lines, smaller reads and pipes do not require this adjustment.
To inspect your builds on Linux with `strace` installed, run

```bash
d=docs/performance/probes_2026-12-26
python3 "$d/diagnostics/offsets.py" /path/to/9080814 /path/to/d0c06f3
```

## Compatibility and stability

The [printf comparison](../scripts/check_printf.py) checks exit status,
stdout bytes and whether stderr was nonempty. It does not require
identical diagnostic text. The expanded suite adds 339 cases covering
timestamp arguments, nested formats, grouping and escape handling.

| Bash reference | jsh setting | 9080814 | d0c06f3 |
|---|---|---:|---:|
| 5.3.15 | default | 919 / 1,206 | 1,206 / 1,206 |
| 5.2.37 | `JSH_PRINTF_COMPAT=5.2` | 915 / 1,206 | 1,206 / 1,206 |

To repeat with two locally installed versions, set `JSH`, `BASH53`
and `BASH52` to absolute paths.

```bash
python3 scripts/check_printf.py --jsh "$JSH" --bash "$BASH53" \
  --byte-cases --version-cases --format-cases
python3 scripts/check_printf.py --jsh "$JSH" --bash "$BASH52" \
  --byte-cases --version-cases --format-cases --printf-compat 5.2
```

Another 1,536 generated printf cases matched their references.
The grouping check uses locales without digit separators. Locale-specific
grouping, malformed Unicode and hexadecimal floats (`%a` and `%A`) remain
outside this result. Unpadded `%b` with no precision now decodes directly
into the output buffer. The tests cover NUL bytes and early stops with `\c`.

- The locked Rust suites passed 2,614 tests with all features and
  2,502 without default features. They skipped eight and four tests
  respectively. Both Clippy configurations, formatting and documentation
  passed. Two separate runs of the ignored Bash comparison, including
  one with inherited ignored signals, matched 1,267 of 1,269 probes.
  The exceptions are the [documented jsh syntax choices](../tests/data/bash_probes/known_differences.txt)
  for typed `let` and literal JSON objects.
- The release binary matched `9080814` in 4,617 literal startup
  checks. All 584 stream cases and 45 I/O checks matched both the
  baseline and execution with full shell state. Another 5,000 generated
  examples tested quoted joins. The background signal and failed `exec`
  comparisons passed 59 and 250 checks respectively on each Bash version.
  The signal checks keep the Bash 5.2 expectations for six asynchronous
  `exec` cases on the Bash 5.3 host.
- All 10,716 `mapfile` checks passed. Separate checks included 1,904
  indexed reads, the 256 MiB and 8,388,608-record limits, incomplete
  output to nonblocking pipes, closed pipes and `/dev/full`.
- Both sets of 1,296 numeric row checks matched the baseline. An isolated
  scanner comparison also checked 1,046,016 byte mutations for identical
  values and consumed lengths across LF, CRLF and comma terminators.
  The pipeline checks covered 5,950 CLI runs and 1.1 million rows per
  format under a 96 MiB limit.

## Changes and workloads

- **Dynamic NDJSON** changes service names, regions, durations and status
  codes. **Rotating NDJSON** cycles through four field orders, some
  with duplicate keys. Both use `from-ndjson --strict | math sum ms`.
  Each learned layout keeps its byte ranges in a form that allows
  signed comparisons. The run loop reuses these ranges and checks
  all bytes, including the terminator. The final duplicate key wins.
  For integer field sums and averages, jsh updates the total and count
  once per validated prefix, checking for interrupts on each row.
  A float switches the fold to mixed arithmetic.
- **Four lookups** loads `mapfile -t rows`, then prints the middle,
  second, penultimate and middle records. **Distributed** uses 1,000
  fixed indices spread across the array. For trimmed ASCII data the
  reader saves a pair of 32-bit indices per block of complete records.
  It normally uses blocks of up to 64 KiB. An oversized record can
  occupy its own block. The first few interior reads search one block
  each, with a shared budget of one lookup per eight blocks rounded
  up. Frequent lookups build the full table once. The first and last
  values are still available directly.
- **Full output** prints the entire array to a regular file with LF
  separators. Each record has spaces, a tab and a backslash. **Load**
  prints only the count and the first and last records. The distributed
  workload is new in [the pipeline harness](../scripts/bench_value_pipelines.py).
- **Startup** covers a single `true` command, a literal script, a
  quoted join of positional values and a join of two environment
  values among 2,048 additions. The stateful control assigns a
  variable before the same join. The last two cases filter and sum
  three NDJSON rows, with and without `-euo pipefail`.
  Simple joins and one-line numeric stream queries can avoid building
  a syntax tree. Both query paths check signatures and use the same
  planner. The shell still handles expansion, redirects and overrides.

## Method

The benchmark compares `9080814` with `d0c06f3`, the last change to
the executable. Both are Linux x86-64 release builds on the same
shared AMD EPYC 9V74 host using Rust 1.100.1, locked dependencies
and all features. The earlier binary is the exact one from the
[previous release check](PERFORMANCE_CYCLES_2026-12-26.md#packaged-binary-verification).
The [raw data](performance/probes_2026-12-26/) include binary SHA-256
digests, individual samples and first-launch labels. No timing
measurements were carried over.

We collected **28,608 pairs** in four batches on logical CPUs 3, 0,
2 and 4. Every set of four pairs starts each build first twice in
randomized order. Each of the four main workloads runs in each
position once. Pipeline processes read 300,000 rows each with two
warmups per build in each batch. Startup has six warmups. Input
generation and output verification are outside the timer. Writing
the output is included. Every process must succeed with no diagnostic
and the expected bytes or SHA-256. We did not time terminal rendering
or durable file synchronization. All timed observations are included.

The main direct series has 2,048 pairs per workload. For dynamic
NDJSON we added a second 2,048 pairs at the opposite end of each
batch. The combined estimate uses both sets exactly once. The
additional tmpfs measurements move only input and output to
`/dev/shm`. Main measurements use the workspace filesystem.
A same-binary comparison runs `d0c06f3` with both labels.
GNU time uses a separate group of processes to measure peak resident
memory. It also introduces startup cost. We show its timings separately.

[Timing log](performance/probes_2026-12-26/timing.txt) records UTC
stage boundaries and Linux CPU quota counters. Both counters stayed constant across all 28 readings.

Medians pool individual launches. P95 and P99 use nearest ranks.
The intervals estimate new minus old using 2,000 paired bootstrap
draws with seed 811934. Blocks are contiguous and nonoverlapping
within each input file, with four pairs for pipelines and 40 for
startup. An additional dynamic check uses 16-pair blocks. Intervals
are per comparison without a multiple-testing correction. An interval
containing zero leaves the direction uncertain. P99 minus P95 measures
the distance between two slow quantiles. The two ranks use the same
bootstrap draw. A faster P99 can coexist with a wider gap.

## Reproduce

Build each revision in a separate worktree with
`cargo build --locked --release --all-features`. Keep the executables
at separate paths. Run the following from the repository root on
Linux with Python 3.12, GNU time and a writable `/dev/shm` tmpfs.
Choose four available CPU IDs and a new output directory. To set a
nonstandard GNU time path use `GNU_TIME`. Set `TMPDIR` to a writable
directory on the filesystem being measured.

```bash
d=docs/performance/probes_2026-12-26
bash "$d/run.sh" /path/to/9080814 /path/to/d0c06f3 3 0 2 4 results
```

The following commands summarize the archived runs. For a fresh
comparison change the first line to `d=results`.

```bash
d=docs/performance/probes_2026-12-26
for group in direct rss tmpfs same; do
  python3 scripts/summarize_pipelines.py "$d/$group"-*.json
done
for block in 4 16; do
  python3 scripts/summarize_pipelines.py --case ndjson_dynamic_sum \
    --block-size "$block" "$d"/direct-*.json "$d"/extra-*.json
done
for name in simple literal_script quoted_fields env_script env_state stream_query strict_query; do
  python3 scripts/summarize_startup.py --case "$name" "$d"/startup-*.json
done
```

To repeat the rotation follow-up in a fresh directory, run

```bash
d=docs/performance/probes_2026-12-26
bash "$d/rotation.sh" /path/to/9080814 /path/to/d0c06f3 4 2 0 3 rotation
```

To recalculate the follow-up, control and combined rows from the archive,
run

```bash
d=docs/performance/probes_2026-12-26
for series in direct same; do
  python3 scripts/summarize_pipelines.py --case ndjson_changing_layout_sum \
    "$d/rotation/$series"-*.json
done
python3 scripts/summarize_pipelines.py --case ndjson_changing_layout_sum \
  "$d"/direct-*.json "$d"/rotation/direct-*.json
```
