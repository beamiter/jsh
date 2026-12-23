# Field histograms, UTF-8 logs and terminal input

Eight histogram queries completed in 61–88% less time on the generated
logs. For the full JSON array, median peak RSS fell from 335 to 22 MiB.
With 10,000 history entries, the median time from the first search key
to the next prompt fell from 21.25 to 11.85 ms. The direct startup
median increased on both CPUs. These comparisons apply to the fixtures
and hardware below.

## Method

The baseline is [380fcc7](https://github.com/beamiter/jsh/commit/380fcc77def5c6908d0b9012a8c508e3cb8ca839).
The candidate was built from `3ae4d93` on this branch. Both binaries used
Rust 1.100.1, locked dependencies, all features and the release profile
on Linux x86-64 with an AMD EPYC 9V74 virtual CPU. The [query
samples](performance/queries_2026-12-23.json) and [terminal
samples](performance/queries-editor_2026-12-23.json) include the hashes
of both executables and the individual measurements.

The main comparison used one warmup per binary and alternated fresh processes,
pinned to CPU 4. The query harness ran eight measured iterations per
binary. Times include GNU time and process startup. Memory is the median
of peak RSS observations. The harness checked the full stdout digest,
empty stderr and successful exit after each run. Fixtures and digests
were prepared outside the timed interval. No caches were flushed.
These measurements used a shared host. Some of the main comparison
overlapped integration tests pinned to CPUs 0–2. See the repeat runs
below for workloads that were sensitive to scheduling.

## Queries and shell input

Each query uses 300,000 records. The histogram counts 16 services,
emitting every value, count, frequency and bar. The filtered version
keeps HTTP statuses of at least 500 (one row in five). The spaced logs
include unescaped Chinese text, a space after each colon and a space
after each comma. The cross sums use compact ASCII records. Both sum
latency for the same selected rows.

The wide read loops over 1,024 lines of about 1 KiB. The prefix read
uses a temporary IFS assignment on each of 20,000 short lines.
The mapfile test loads 300,000 lines and prints every array element.
The reference column reports elapsed time for the same output where
the harness also ran jq 1.7 or Bash 5.2.37. Each reference uses its
own command and implementation.

| Workload | Base ms | New ms | Change | Base MiB | New MiB | Reference ms |
|---|---:|---:|---:|---:|---:|---:|
| `json_histogram` | 1556.19 | 180.61 | -88.4% | 334.9 | 21.6 |  |
| `json_stream_histogram` | 606.97 | 98.90 | -83.7% | 6.4 | 6.5 |  |
| `ndjson_histogram` | 530.08 | 149.65 | -71.8% | 6.5 | 6.2 |  |
| `csv_histogram` | 324.90 | 127.07 | -60.9% | 6.3 | 6.2 |  |
| `json_filtered_histogram` | 1325.02 | 154.96 | -88.3% | 334.8 | 21.7 |  |
| `json_stream_filtered_histogram` | 404.79 | 61.19 | -84.9% | 6.4 | 6.7 |  |
| `ndjson_filtered_histogram` | 631.11 | 113.92 | -82.0% | 6.5 | 6.2 |  |
| `csv_filtered_histogram` | 356.34 | 86.17 | -75.8% | 6.3 | 6.3 |  |
| `json_spaced_sum` | 157.40 | 84.83 | -46.1% | 25.6 | 25.5 | jq 1504.89 |
| `json_stream_spaced_sum` | 214.31 | 68.57 | -68.0% | 6.5 | 6.5 |  |
| `ndjson_spaced_sum` | 229.07 | 133.93 | -41.5% | 6.3 | 6.1 | jq 1419.38 |
| `json_cross_sum` | 89.54 | 80.39 | -10.2% | 21.5 | 21.7 |  |
| `ndjson_cross_sum` | 64.54 | 64.74 | +0.3% | 6.0 | 6.1 |  |
| `ndjson_stream_sum` | 36.40 | 36.05 | -0.9% | 6.1 | 6.2 |  |
| `ndjson_filtered_groups` | 112.69 | 103.43 | -8.2% | 6.5 | 6.4 |  |
| `read_wide` | 40.00 | 25.15 | -37.1% | 5.6 | 5.3 | bash 85.09 |
| `prefix_read` | 95.79 | 81.25 | -15.2% | 5.6 | 5.2 | bash 159.96 |
| `mapfile_lines` | 560.13 | 720.69 | +28.7% | 111.2 | 111.0 | bash 1042.24 |
| `startup` | 5.82 | 6.18 | +6.1% | 5.0 | 4.7 | bash 5.61 |

## Terminal

The history case starts each shell with 10,000 commands, opens Ctrl-R,
types `clippy8412`, accepts the selection and runs it. The mixed editing
control moves through a pasted line of ASCII and Chinese characters.
Each case used 16 measured runs in an 80×32 PTY with carriage-return
submission. The first timer ends at the submission marker. The second
includes command execution and the next prompt. The harness checks
the resulting line and status each time.

| Workload | Build | Submit ms | Next prompt ms | PTY bytes |
|---|---|---:|---:|---:|
| history | baseline | 13.64 | 21.25 | 8,538 |
| history | candidate | 5.60 | 11.85 | 7,054 |
| mixed | baseline | 8.07 | 16.20 | 20,909 |
| mixed | candidate | 7.29 | 15.60 | 20,909 |

## Repeat runs

The [query controls](performance/query-controls_2026-12-23.json) and
[input controls](performance/input-controls_2026-12-23.json) used CPU 3
after both full test suites finished, with two warmups and 24 samples per
binary. Part of the input run overlapped a separate compatibility check
on CPUs 0–2. All runs used the same two binaries and output checks.

| Workload | Base ms | New ms | Change on CPU 3 | Original change on CPU 4 |
|---|---:|---:|---:|---:|
| `json_cross_sum` | 58.80 | 66.37 | +12.9% | -10.2% |
| `ndjson_cross_sum` | 64.77 | 61.75 | -4.7% | +0.3% |
| `ndjson_stream_sum` | 35.69 | 33.06 | -7.4% | -0.9% |
| `ndjson_filtered_groups` | 88.49 | 75.65 | -14.5% | -8.2% |
| `json_spaced_sum` | 117.34 | 64.99 | -44.6% | -46.1% |
| `ndjson_spaced_sum` | 145.00 | 75.75 | -47.8% | -41.5% |
| `mapfile_lines` | 499.73 | 344.74 | -31.0% | +28.7% |
| `prefix_read` | 89.94 | 97.75 | +8.7% | -15.2% |
| `read_wide` | 31.77 | 19.62 | -38.2% | -37.1% |
| `startup` | 4.88 | 5.47 | +12.2% | +6.1% |

The UTF-8 sums and wide reads improved in both runs. For compact JSON
sums, short reads with temporary IFS assignments and `mapfile`, the
direction changed between runs. These data do not establish a consistent
speedup for those operations.

### Direct process startup

To separate startup from GNU time overhead, the harness alternated
`jsh --norc -c true` directly, with six warmups per binary. The timer
includes Python's launch and wait. The CPU 3 data are in the input
controls. The [longer CPU 4 run](performance/startup-control_2026-12-23.json)
followed all validation jobs and also includes 48 GNU time samples.

| CPU | Samples per build | Build | Median ms | P95 ms | P99 ms |
|---|---:|---|---:|---:|---:|
| 3 | 160 | baseline | 4.04 | 10.96 | 33.67 |
| 3 | 160 | candidate | 4.41 | 21.66 | 59.43 |
| 4 | 600 | baseline | 4.51 | 10.08 | 15.98 |
| 4 | 600 | candidate | 4.65 | 9.96 | 13.70 |

The direct startup median rose by 0.37 ms on CPU 3 and 0.13 ms on CPU 4.
The higher tail latency on CPU 3 did not repeat in the longer run. Track
the median increase and recheck the tails on dedicated hardware.

## Reproduce

Run from the candidate tree with both release binaries available.
Select available CPUs on your machine. Install GNU time, Bash and jq.
Set `GNU_TIME` if GNU time is installed outside `/usr/bin/time`.

```sh
base=../baseline/target/release/jsh
new=target/release/jsh
taskset -c 4 python3 scripts/bench_value_pipelines.py --baseline "$base" --candidate "$new" --baseline-ref 380fcc77def5c6908d0b9012a8c508e3cb8ca839 --rows 300000 --samples 8 --warmups 1 --references --output queries.json \
  --case json_histogram --case json_stream_histogram --case ndjson_histogram --case csv_histogram \
  --case json_filtered_histogram --case json_stream_filtered_histogram --case ndjson_filtered_histogram --case csv_filtered_histogram \
  --case json_spaced_sum --case json_stream_spaced_sum --case ndjson_spaced_sum \
  --case json_cross_sum --case ndjson_cross_sum --case ndjson_stream_sum --case ndjson_filtered_groups \
  --case read_wide --case prefix_read --case mapfile_lines --case startup
taskset -c 4 python3 scripts/bench_editor.py --baseline "$base" --candidate "$new" --enter cr --case history --case mixed --samples 16 --output queries-editor.json
taskset -c 3 python3 scripts/bench_value_pipelines.py --baseline "$base" --candidate "$new" --baseline-ref 380fcc7 --rows 300000 --samples 24 --warmups 2 --output query-controls.json \
  --case json_cross_sum --case ndjson_cross_sum --case ndjson_stream_sum --case ndjson_filtered_groups --case json_spaced_sum --case ndjson_spaced_sum
taskset -c 3 python3 scripts/bench_value_pipelines.py --baseline "$base" --candidate "$new" --baseline-ref 380fcc7 --rows 300000 --samples 24 --warmups 2 --startup-samples 160 --output input-controls.json \
  --case mapfile_lines --case prefix_read --case read_wide --case startup
taskset -c 4 python3 scripts/bench_value_pipelines.py --baseline "$base" --candidate "$new" --baseline-ref 380fcc7 --rows 300000 --samples 48 --warmups 2 --startup-samples 600 --output startup-control.json --case startup
```
