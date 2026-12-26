# NDJSON, full array output, startup and printf

December 26, 2026 · Linux x86-64 · `7918156` → `6b0bcc4`

The largest change in steady throughput was in `mapfile` with line
endings retained. The clearest startup P99 change was in the query that
takes its path, threshold and field as arguments. Direct workspace P99
remains uncertain for all four 300,000-row workloads.

- **Rotating fields.** Elapsed P99 fell from 32.26 to 27.07 ms. The
  difference stayed negative when leaving out any one CPU, but the
  paired 95% interval ran from −10.83 to +0.83 ms. Process CPU P99
  dropped from 28.99 to 24.86 ms with an interval of −9.04 to −0.40 ms.
- **Dynamic fields.** The median fell 4.3% and P99 fell 7.8%. The
  P99 minus P95 gap narrowed from 14.39 to 12.69 ms. Nine candidate
  launches exceeded 50 ms, up from four. Neither the P99 change nor
  the narrower gap was conclusive. Median peak RSS rose by 24 KiB
  for both dynamic and rotating inputs.
- **Restore LF.** On workspace files, median peak RSS fell by 224 KiB
  and P99 fell 18.3%. On tmpfs the pooled P99 fell 16.2%. The same
  executable under both labels differed by 16.4% in that environment.
- **Keep LF.** Workspace median time fell 18.8%, P95 fell 17.4% and
  median peak RSS fell 1,360 KiB. Workspace P99 rose 8.7%, with a wide
  interval spanning zero. On tmpfs P99 fell 24.0%. The slowest 21
  workspace launches per build all had involuntary context switches.
  The CPU cost of that small subset also rose, so the data do not
  establish that scheduling alone explains the higher elapsed P99.
- **Startup.** Parameterized `-c` query P99 fell from 10.023 to
  7.606 ms. A strict header reduced median script time by 10.5%.
  The plain literal script's P99 changed little. Fixed, strict and
  large-environment queries or scripts had higher P99 point estimates
  with intervals spanning zero.
- **Compatibility.** Both Bash versions matched 1,618 of 1,618
  `printf` probes, up from 1,266 each. Source builds now require a
  target C compiler and headers.

## Workspace files

Arrows run from `7918156` to `6b0bcc4`. Intervals give the change in milliseconds. Negative values indicate shorter times. All four cases run 300,000 records per process.

| Workload | Method | Pairs | Median ms | Δ | P95 ms | 95% interval for ΔP95 | P99 ms | Δ | 95% interval for ΔP99 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Dynamic | Direct | 2,048 | 11.50 → 11.00 | -4.3% | 21.23 → 20.17 | [-2.34, +0.12] | 35.62 → 32.85 | -7.8% | [-7.19, +3.81] |
| Rotating | Direct | 2,048 | 11.80 → 11.34 | -3.9% | 20.80 → 20.04 | [-2.32, +0.32] | 32.26 → 27.07 | -16.1% | [-10.83, +0.83] |
| Restore LF | Direct | 2,048 | 12.02 → 11.81 | -1.8% | 25.66 → 24.35 | [-3.26, +0.39] | 54.40 → 44.45 | -18.3% | [-23.10, +16.98] |
| Keep LF | Direct | 2,048 | 15.26 → 12.40 | -18.8% | 31.77 → 26.24 | [-7.95, -2.95] | 67.17 → 73.03 | +8.7% | [-17.53, +30.39] |

| Workload | Method | P99 − P95 ms | 95% interval for Δgap | Median CPU ms | Δ | P99 CPU ms | 95% interval for CPU ΔP99 |
|---|---:|---:|---:|---:|---:|---:|---:|
| Dynamic | Direct | 14.39 → 12.69 | [-6.24, +4.93] | 10.90 → 10.44 | -4.2% | 32.65 → 29.12 | [-7.08, +1.11] |
| Rotating | Direct | 11.47 → 7.03 | [-9.40, +1.12] | 11.29 → 10.84 | -4.0% | 28.99 → 24.86 | [-9.04, -0.40] |
| Restore LF | Direct | 28.74 → 20.10 | [-21.34, +17.46] | 11.39 → 11.20 | -1.7% | 40.47 → 34.30 | [-10.30, +7.74] |
| Keep LF | Direct | 35.39 → 46.79 | [-11.21, +35.93] | 14.58 → 11.72 | -19.6% | 50.69 → 40.52 | [-20.83, +7.39] |

### Per-batch direct P99 in milliseconds

| Batch | CPU | Dynamic | Rotating | Restore LF | Keep LF |
|---|---:|---:|---:|---:|---:|
| 1 | 3 | 43.54 → 43.89 | 28.84 → 26.42 | 29.59 → 28.74 | 104.07 → 68.64 |
| 2 | 0 | 33.70 → 37.18 | 24.07 → 22.41 | 77.60 → 61.90 | 75.99 → 97.26 |
| 3 | 2 | 22.34 → 20.74 | 40.05 → 30.89 | 25.34 → 30.78 | 47.72 → 59.83 |
| 4 | 4 | 25.85 → 23.21 | 32.37 → 34.12 | 59.75 → 65.94 | 59.34 → 68.84 |

Each cell uses 512 pairs. The following table recomputes P99 after omitting each CPU in turn and separately by launch order. It also counts direct samples above 30 and 50 ms over the full set.

| Workload | Range of ΔP99 omitting one CPU | Old first ΔP99 | New first ΔP99 | >30 ms | >50 ms | Max ms |
|---|---:|---:|---:|---:|---:|---:|
| Dynamic | -11.6% to +0.3% | -14.8% | -6.3% | 32 → 27 | 4 → 9 | 247.11 → 105.13 |
| Rotating | -18.2% to -8.5% | -11.8% | -16.7% | 27 → 15 | 6 → 7 | 206.77 → 217.49 |
| Restore LF | -30.9% to -0.2% | -20.6% | -22.1% | 63 → 52 | 25 → 20 | 369.16 → 216.78 |
| Keep LF | -3.9% to +22.8% | +17.0% | +1.4% | 115 → 64 | 37 → 36 | 396.28 → 317.14 |

For the pooled tmpfs measurement of restored newlines below, with 16-pair blocks, the 95% intervals in milliseconds were [-2.08, +0.40] for ΔP95, [-22.99, +10.20] for ΔP99 and [-21.81, +10.18] for the change in the P99 minus P95 gap.

## Full output on tmpfs

The first row pools two equal sets of restore-LF runs. The third row is the main half of that pool. The second row retains LF throughout. The last row compares `6b0bcc4` with itself and is separate from all other comparisons.

| Workload | Method | Pairs | Median ms | Δ | P95 ms | 95% interval for ΔP95 | P99 ms | Δ | 95% interval for ΔP99 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Restore LF | tmpfs, pooled | 4,096 | 13.16 → 12.91 | -2.0% | 27.19 → 26.53 | [-2.07, +0.44] | 56.47 → 47.29 | -16.2% | [-22.29, +7.92] |
| Keep LF | tmpfs, main | 2,048 | 14.24 → 11.47 | -19.4% | 27.62 → 21.57 | [-7.46, -3.91] | 59.48 → 45.20 | -24.0% | [-36.60, -0.22] |
| Restore LF | tmpfs, main | 2,048 | 12.97 → 12.71 | -2.0% | 27.51 → 26.12 | [-3.13, +0.79] | 65.80 → 47.29 | -28.1% | [-30.47, +7.91] |
| Restore LF | New vs new | 1,024 | 13.09 → 12.91 | -1.3% | 28.42 → 25.44 | [-7.57, +0.64] | 71.68 → 59.94 | -16.4% | [-33.18, +15.94] |

| Workload | Method | P99 − P95 ms | 95% interval for Δgap | Median CPU ms | Δ | P99 CPU ms | 95% interval for CPU ΔP99 |
|---|---:|---:|---:|---:|---:|---:|---:|
| Restore LF | tmpfs, pooled | 29.28 → 20.76 | [-21.05, +8.27] | 12.51 → 12.27 | -1.9% | 39.72 → 38.02 | [-7.41, +3.02] |
| Keep LF | tmpfs, main | 31.86 → 23.63 | [-30.25, +5.01] | 13.64 → 10.97 | -19.6% | 43.60 → 38.20 | [-16.11, +3.42] |
| Restore LF | tmpfs, main | 38.29 → 21.17 | [-28.86, +8.69] | 12.31 → 12.06 | -2.0% | 44.32 → 38.62 | [-15.84, +3.02] |
| Restore LF | New vs new | 43.26 → 34.50 | [-30.02, +18.33] | 12.40 → 12.27 | -1.0% | 51.93 → 45.25 | [-33.93, +5.94] |

### Slowest one percent of launches by elapsed time

Within each workload and executable we select the slowest 1% by elapsed time, rounding the count up. The paired comparison above still uses all samples. These are descriptive statistics for the selected launches, with no pairing across builds. Elapsed minus CPU includes parent overhead and time outside the child process. It cannot identify a cause of a slowdown. Switch counts come from child resource usage.

| Workload | Launches per build | Median elapsed ms | Median CPU ms | Median elapsed − CPU ms | With involuntary switches | Major faults |
|---|---:|---:|---:|---:|---:|---:|
| Dynamic (Direct) | 21 | 42.01 → 43.89 | 36.68 → 33.98 | 3.03 → 3.07 | 21 → 21 | 0 → 0 |
| Rotating (Direct) | 21 | 38.15 → 34.54 | 35.41 → 30.47 | 1.44 → 1.46 | 21 → 21 | 0 → 0 |
| Restore LF (Direct) | 21 | 75.49 → 77.57 | 42.03 → 67.35 | 37.98 → 32.90 | 21 → 21 | 0 → 0 |
| Keep LF (Direct) | 21 | 90.52 → 113.03 | 59.37 → 72.36 | 55.55 → 55.48 | 21 → 21 | 0 → 0 |
| Restore LF (tmpfs, pooled) | 41 | 76.92 → 72.49 | 46.94 → 46.98 | 51.66 → 19.91 | 41 → 41 | 0 → 0 |
| Keep LF (tmpfs, main) | 21 | 82.66 → 61.67 | 55.21 → 46.81 | 50.70 → 9.47 | 21 → 21 | 0 → 0 |
| Restore LF (New vs new) | 11 | 84.52 → 75.61 | 79.23 → 53.84 | 38.71 → 45.88 | 11 → 11 | 0 → 0 |

### Independent repeat of the preceding comparison

Before timing the new build, we repeated the [previous tmpfs test](PERFORMANCE_PROBES_2026-12-26.md) on `9080814` and `7918156`. The previously observed 108.8% higher P99 did not recur. These earlier binaries and their control are kept separate. The last batch overlapped a small build on another CPU.

| Workload | Method | Pairs | Median ms | Δ | P95 ms | 95% interval for ΔP95 | P99 ms | Δ | 95% interval for ΔP99 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Restore LF | 9080814 to 7918156 | 2,048 | 8.96 → 8.72 | -2.8% | 14.80 → 15.18 | [-1.03, +1.05] | 23.15 → 23.37 | +1.0% | [-4.77, +3.91] |
| Restore LF | 7918156 vs itself | 512 | 9.15 → 9.01 | -1.6% | 13.30 → 12.55 | [-2.09, +0.58] | 17.96 → 17.41 | -3.1% | [-4.15, +8.04] |

## Peak resident memory

Each workload has 512 GNU time pairs. The median and P99 are taken across 512 per-process peaks per executable. The last column counts batches with a lower median. Both lookup cases load the same 300,000 lines before accessing either four or 1,000 positions.

| Workload | Harness case | Median KiB | Δ KiB | Δ | P99 KiB | Lower median |
|---|---:|---:|---:|---:|---:|---:|
| Dynamic | `ndjson_dynamic_sum` | 5,440 → 5,464 | +24 | +0.4% | 5,576 → 5,600 | 0/4 |
| Rotating | `ndjson_changing_layout_sum` | 5,432 → 5,456 | +24 | +0.4% | 5,576 → 5,600 | 0/4 |
| Restore LF | `mapfile_lines` | 12,956 → 12,732 | -224 | -1.7% | 13,196 → 12,952 | 4/4 |
| Keep LF | `mapfile_verbatim` | 14,092 → 12,732 | -1,360 | -9.7% | 14,396 → 12,956 | 4/4 |
| Spaced | `ndjson_spaced_sum` | 5,928 → 5,796 | -132 | -2.2% | 6,116 → 6,040 | 4/4 |
| Irregular | `ndjson_irregular_layout_sum` | 5,512 → 5,448 | -64 | -1.2% | 5,688 → 5,624 | 4/4 |
| Four lookups | `mapfile_index` | 12,964 → 12,842 | -122 | -0.9% | 13,208 → 13,012 | 4/4 |
| Distributed | `mapfile_distributed` | 14,976 → 14,748 | -228 | -1.5% | 15,220 → 14,940 | 4/4 |
| Replace LF with NUL | `mapfile_nul_output` | 12,960 → 12,732 | -228 | -1.8% | 13,196 → 12,956 | 4/4 |

The GNU time P99 below uses the sixth slowest observation per build. Treat it as a secondary measurement. It includes the extra process and is more sensitive to individual slow launches than the larger direct comparisons.

| Workload | Method | Pairs | Median ms | Δ | P95 ms | 95% interval for ΔP95 | P99 ms | Δ | 95% interval for ΔP99 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Dynamic | GNU time | 512 | 14.01 → 13.42 | -4.2% | 24.51 → 24.18 | [-2.99, +3.81] | 33.77 → 41.27 | +22.2% | [-3.55, +32.61] |
| Rotating | GNU time | 512 | 14.13 → 13.31 | -5.8% | 26.04 → 27.30 | [-2.30, +4.36] | 38.31 → 36.11 | -5.7% | [-33.25, +11.54] |
| Restore LF | GNU time | 512 | 14.04 → 14.39 | +2.5% | 33.48 → 28.90 | [-10.57, +0.08] | 109.68 → 44.73 | -59.2% | [-103.48, -3.94] |
| Keep LF | GNU time | 512 | 17.34 → 14.47 | -16.6% | 35.01 → 24.74 | [-17.13, -4.71] | 73.71 → 41.66 | -43.5% | [-58.88, -8.11] |
| Spaced | GNU time | 512 | 19.32 → 19.11 | -1.1% | 35.53 → 37.48 | [-2.29, +5.06] | 46.25 → 64.35 | +39.1% | [-3.56, +38.45] |
| Irregular | GNU time | 512 | 23.54 → 22.52 | -4.4% | 43.42 → 39.88 | [-8.31, +1.25] | 62.80 → 53.31 | -15.1% | [-26.79, +2.60] |
| Four lookups | GNU time | 512 | 13.60 → 13.24 | -2.6% | 32.28 → 27.94 | [-8.48, +1.01] | 66.56 → 49.14 | -26.2% | [-31.74, +11.02] |
| Distributed | GNU time | 512 | 18.43 → 18.21 | -1.2% | 36.14 → 37.21 | [-4.12, +4.57] | 54.79 → 61.89 | +13.0% | [-38.13, +32.84] |
| Replace LF with NUL | GNU time | 512 | 13.59 → 12.94 | -4.8% | 25.30 → 25.55 | [-4.27, +3.04] | 52.12 → 50.35 | -3.4% | [-33.26, +102.51] |

## Launch times

Each workload uses 1,600 pairs of independent processes with warm file caches. Numbers include the complete command. All times below are in milliseconds.

| Case | Median | Δ | P95 | 95% interval for ΔP95 | P99 | Δ | 95% interval for ΔP99 | Median CPU |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `simple` | 2.090 → 2.066 | -1.2% | 6.240 → 6.338 | [-0.532, +0.785] | 18.891 → 18.063 | -4.4% | [-12.354, +5.149] | 1.738 → 1.736 |
| `literal_script` | 2.314 → 2.250 | -2.8% | 7.108 → 7.060 | [-0.879, +0.567] | 14.373 → 14.307 | -0.5% | [-4.559, +4.738] | 1.889 → 1.863 |
| `strict_header` | 2.548 → 2.279 | -10.5% | 6.184 → 5.719 | [-0.825, -0.068] | 10.968 → 9.292 | -15.3% | [-8.265, +0.671] | 2.139 → 1.897 |
| `parameter_query` | 2.494 → 2.368 | -5.1% | 5.873 → 5.708 | [-0.633, +0.180] | 10.023 → 7.606 | -24.1% | [-2.998, -0.895] | 2.132 → 2.020 |
| `parameter_script` | 2.598 → 2.487 | -4.3% | 6.877 → 6.033 | [-1.103, -0.264] | 11.645 → 9.587 | -17.7% | [-3.841, +1.130] | 2.216 → 2.108 |
| `stream_query` | 2.493 → 2.480 | -0.5% | 5.822 → 6.049 | [-0.305, +0.773] | 8.169 → 8.527 | +4.4% | [-0.384, +1.549] | 2.067 → 2.088 |
| `strict_query` | 2.060 → 2.064 | +0.2% | 5.717 → 5.435 | [-0.488, +0.136] | 8.088 → 8.214 | +1.6% | [-1.325, +1.121] | 1.744 → 1.742 |
| `env_script` | 4.543 → 4.469 | -1.6% | 10.505 → 10.577 | [-0.658, +1.639] | 19.889 → 21.329 | +7.2% | [-2.096, +26.153] | 2.615 → 2.574 |

## Correctness and compatibility

### Floating-point conversions

The [printf audit](../scripts/check_printf.py) compares stdout bytes, exit
status and whether stderr is empty. The 412 added cases cover hexadecimal
output, rounding, range, flags, precision, repeated formats, assignments
and byte counts. The earlier 1,206 checks still pass.

| Bash | jsh mode | 7918156 | 6b0bcc4 |
|---|---|---:|---:|
| 5.3.15 | default | 1,266 / 1,618 | 1,618 / 1,618 |
| 5.2.37 | `JSH_PRINTF_COMPAT=5.2` | 1,266 / 1,618 | 1,618 / 1,618 |

```bash
python3 scripts/check_printf.py --jsh target/release/jsh --bash /path/to/bash-5.3 \
  --byte-cases --version-cases --format-cases --float-cases
python3 scripts/check_printf.py --jsh target/release/jsh --bash /path/to/bash-5.2 \
  --byte-cases --version-cases --format-cases --float-cases --printf-compat 5.2
```

Using `strtold` and `snprintf` keeps the target's native `long double`
precision across parsing and printing. Rust checks flags, width,
precision and conversion before calling a small C helper. All source
builds now require a target C compiler and headers, including builds
without default features. Results are specific to the target C library,
architecture and locale. These probes do not establish identical behavior
for all locales, invalid byte strings or diagnostics.

### Array boundaries and allocation

For sequential loads, retained ASCII delimiters can mark element boundaries.
The reader stores sparse checkpoints until repeated lookups require the
complete table. For dense seekable regular files it can reserve from
the remaining size after validating a block, with an 8 MiB cap on the
hint. Callbacks and count-limited reads skip this reservation. The hint
does not determine EOF.

A retained value can lose its delimiter when a NUL truncates the value
or the file ends mid-line. The reader then records explicit offsets.
An intermediate build (`c10ac57`) doubled a 5,242,881-entry table when
one more record followed a truncated value. Under a 60 MiB address-space
limit that failed on this host. Both the baseline and `6b0bcc4` wrote
the correct bytes, returned the expected indices and consumed all input.
The new regression test covers both a fresh and an already materialized
offset table. The limit below is specific to this Linux build. It limits
virtual memory, distinct from the resident memory measured above.

```bash
work=$(mktemp -d)
python3 - "$work" <<'PY'
from pathlib import Path
import sys
root = Path(sys.argv[1])
prefix = b"\n" * 5242880
(root / "in").write_bytes(prefix + b"x\x00\n\n")
(root / "expected").write_bytes(prefix + b"x\n<\n><5242882><\n><x><\n>")
PY
(
  ulimit -c 0
  ulimit -v 61440
  exec target/release/jsh --norc -c '
    mapfile rows || exit 70
    printf "%s" "${rows[@]}" || exit 71
    printf "<%s><%s><%s><%s><%s>" "$_" "${#rows[@]}" "${rows[0]}" "${rows[-2]}" "${rows[-1]}"'
) < "$work/in" > "$work/out" && cmp "$work/expected" "$work/out"
```

### Other checks

- The locked Rust suites passed 2,625 tests with all features and 2,513
  with no default features. They skipped eight and four respectively. Both Clippy configurations, formatting and Rust documentation
  checks passed. Two runs of the additional Bash corpus, one with
  inherited ignored signals, each matched 1,267 of 1,269 probes.
  The two [documented differences](../tests/data/bash_probes/known_differences.txt)
  are typed `let` and JSON object literals.
- One concurrent core test saw four of five expected HTTP calls with a
  400 ms deadline including client startup. The test server now holds the
  connection open until cleanup. The test gives the client two seconds,
  checks one call per subcase and verifies the deadline and failure stage.
  The production timeout is unchanged. Timeout and interruption tests
  passed four further concurrent rounds on both builds.
- The release build matched `7918156` in 5,049 startup checks.
  All 800 stream cases and 45 I/O checks matched both normal execution
  and the baseline. The comparison included error order, unset
  parameters, strict flags, redirections and untouched input on fallback.
- The [mapfile checks](../scripts/check_mapfile.py) matched 10,716 cases.
  Additional differential checks covered 1,904 indexed reads and 209,472
  record storage and output comparisons across delimiters.
- The scanner checks covered 1,985,322 values and stop positions,
  including per-byte mutations, periods 2–10, duplicate fields,
  interrupts and truncated windows. The regular and shuffled numeric
  suites each passed 1,296 checks. Pipeline tests verified 5,950 CLI
  runs and 1.1 million records per format under a 96 MiB limit.
- The failed `exec` and background signal checks passed 250 and 59 cases
  respectively on both Bash versions. The signal suite uses Bash 5.2's
  expectations for six asynchronous `exec` cases on a Bash 5.3 host.

## Workloads

- **Dynamic** changes service, region, status and duration in successive
  NDJSON records. **Rotating** cycles through four layouts with different
  field orders, spacing and optional fields. Two layouts repeat the selected
  key. Both run `from-ndjson --strict | math sum ms` on stdin. The scanner
  checks recurring layouts in order and can reuse properties of the layout
  across records. It still verifies each record, uses the last duplicate
  value and returns to the regular scanner at the first mismatch.
- **Restore LF** reads with `mapfile -t rows` and prints every element
  with `printf '%s\n' "${rows[@]}"`. **Keep LF** uses `mapfile rows` and
  `printf '%s' "${rows[@]}"`. Each input line ends in LF and contains
  spaces, a tab and a backslash. Both cases check every output byte
  against the input file digest. They behave differently on a last line
  without a newline. **Replace LF with NUL** changes the output separator.
  The four-lookup and distributed cases use the same input, with 4 and
  1,000 indexed reads respectively.
- **Startup** includes execution. `simple` runs `true`, `literal_script`
  is a short script, and `strict_header` prints two arguments after
  `set -euo pipefail`. The query cases filter and sum a three-row file.
  `parameter_query` passes the path, threshold and field to `-c`.
  `parameter_script` runs the same query in a file with a strict header.
  `stream_query` and `strict_query` use a fixed query without and with
  strict CLI options. `env_script` reads two values among 2,048 added
  variables. All cases use warm caches.

## Method

We compared `7918156` with `6b0bcc4`, the last executable change, on a
shared AMD EPYC 9V74 host running Linux x86-64 and glibc 2.41. Both
executables were built with Rust 1.100.1, locked dependencies and all
features. Each [raw result](performance/formats_2026-12-26/) includes
executable SHA-256 digests, samples and launch order.

The main experiment used **32,768 pairs** across four batches pinned
to logical CPUs 3, 0, 2 and 4, in that order. Each build runs first twice
in every randomized group of four pairs. Each direct workspace case
occupies every position once. Pipeline runs use two warmups per build
per case and batch, startup runs six. All measured samples are included.
For pipeline measurements the harness opens the input and output before
starting the timer. The child writes all output and exits inside the
timed interval. Output verification is outside it. We require the expected
bytes or digest, empty stderr and a successful exit. The benchmark excludes
terminal rendering and durable file synchronization.

The direct workspace series uses overlayfs. For the tmpfs series the
working directory, including temporary files, input and output, moves
to `/dev/shm`. The executable paths stay fixed. Each batch measures
restore-LF twice on tmpfs at opposite ends of the pipeline runs. Only
that case is pooled across the two groups. GNU time adds a process and
collects resident memory in a separate series. The earlier **2,560
pairs** in [repro](performance/formats_2026-12-26/repro/) are a fresh
measurement using the two older executables.

The [timing log](performance/formats_2026-12-26/timing.txt) records UTC
stage boundaries and CPU quota counters. Both counters stayed constant across all 28 readings.

Medians pool individual launches. P95 and P99 use nearest ranks.
The 95% intervals use 2,000 paired bootstrap draws with seed 811934.
Samples are resampled in contiguous, nonoverlapping blocks within each
file, four pairs for pipelines and 40 for startup. The sensitivity check
on pooled tmpfs data uses 16-pair blocks. For P99 minus P95, both ranks
come from the same draw. Intervals are per comparison, without adjustment
for multiple testing. An interval containing zero leaves the direction
uncertain. A narrower gap alone does not guarantee a faster P99.

## Reproduce

Build each revision in a separate worktree using
`cargo build --locked --release --all-features`. Use the scripts from
this checkout for both binaries. The [runner](performance/formats_2026-12-26/run.sh)
requires Linux, Python 3.12, GNU time, `taskset`, a writable `/dev/shm`
and a new output directory. Set `TMPDIR` to a writable non-tmpfs directory.
Use `GNU_TIME` for a nonstandard path to GNU time. Substitute four available
logical CPUs.

```bash
d=docs/performance/formats_2026-12-26
bash "$d/run.sh" /path/to/7918156 /path/to/6b0bcc4 3 0 2 4 results
```

Summarize the archived samples, or set `d=results` for a fresh run.

```bash
d=docs/performance/formats_2026-12-26
for group in direct rss tmpfs same; do
  python3 scripts/summarize_pipelines.py "$d/$group"-*.json
done
for block in 4 16; do
  python3 scripts/summarize_pipelines.py --case mapfile_lines \
    --block-size "$block" "$d"/tmpfs-*.json "$d"/extra-*.json
done
for name in simple literal_script strict_header parameter_query parameter_script stream_query strict_query env_script; do
  python3 scripts/summarize_startup.py --block-size 40 --case "$name" "$d"/startup-*.json
done
```

The separate repeat of the earlier comparison uses the CPU ID in the
filename. Preserve the listed file order for bootstrap reproducibility.

```bash
d=docs/performance/formats_2026-12-26/repro
for group in direct same; do
  python3 scripts/summarize_pipelines.py "$d/$group"-{3,0,2,4}.json
done
```

To collect fresh samples for that comparison, set `older` to the path
of `9080814` and `prior` to that of `7918156`.

```bash
mkdir repeat
for cpu in 3 0 2 4; do
  for group in direct same; do
    exe=$older ref=9080814 samples=512 seed=30000
    if [[ $group == same ]]; then
      exe=$prior ref=7918156 samples=128 seed=30200
    fi
    TMPDIR=/dev/shm taskset -c "$cpu" python3 scripts/bench_value_pipelines.py \
      --baseline "$exe" --baseline-ref "$ref" --candidate "$prior" \
      --case mapfile_lines --rows 300000 --warmups 2 --direct-wait \
      --order-seed "$((seed+cpu))" --samples "$samples" \
      --output "repeat/$group-$cpu.json"
  done
done
```
