# Jsh performance follow-up, 19 December 2026

Filtering and summing a column in a 300,000-row JSON document took
24.67 ms on CPU 3, down from 248.04 ms. Median peak memory fell from
183.60 MiB to 16.89 MiB. On CPU 4 the same query took 23.96 ms, down
from 254.71 ms. With stream readers, filtered sums took 74–77% less
time across NDJSON, CSV and JSON arrays.

A loop making 50,000 function calls with one local variable took 89.77 ms,
down from 195.32 ms.

The first build showed a slowdown for unfiltered CSV reductions.
After the fix, the [CSV reader retest](#csv-reader-retest) measured
20–23% less time for counts and 11–14% less for sums from standard input
compared with the original baseline.
All other tables below describe the earlier builds identified in each section.

## How to read the measurements

The baseline was [ed3867b](https://github.com/beamiter/jsh/commit/ed3867bd1a21b94e6bb9668c76d3c06f5a1f6613).
The [updated build and harness](https://github.com/beamiter/jsh/commit/d15dc2e7a1e3487b22de7dfb52ed7f95b4decf95)
used the same locked GNU release profile with all features and Rust 1.100.1.
The Linux x86-64 host reported an AMD EPYC 9V74 and a four-CPU quota.
The tests and builds finished before the timed comparisons.

The harness rotates fresh processes, uses isolated home directories and checks
each exit status, stderr and output SHA-256 against an independent expectation.
Each binary gets one warmup run per workload. Elapsed times include GNU time
except in the two direct startup tests. Tables report median wall time and
the median of process peak RSS readings. Negative percentage changes indicate
less time than the baseline. The raw files include binary hashes and samples.

## Identical commands on two builds

The [main run](performance/followup_pipelines_2026-12-19.json) used CPU 3,
ten measurements per build and 300,000 rows per query. The 12-column CSV
export uses 100,000 rows. The wide JSON stream uses 30,000 rows with
1 KiB of padding each.

| Workload | Old ms | New ms | Change | Old MiB | New MiB |
|---|---:|---:|---:|---:|---:|
| `json_document_sum` | 33.46 | 18.32 | -45.2% | 16.59 | 16.75 |
| `json_stream_stdin` | 48.26 | 30.12 | -37.6% | 7.33 | 7.42 |
| `ndjson_stream_sum` | 40.73 | 26.00 | -36.2% | 7.19 | 7.24 |
| `json_filtered_sum` | 248.04 | 24.67 | -90.1% | 183.60 | 16.89 |
| `json_stream_filtered_sum` | 144.60 | 35.95 | -75.1% | 7.52 | 7.53 |
| `ndjson_filtered_sum` | 143.05 | 33.98 | -76.2% | 7.47 | 7.59 |
| `csv_filtered_sum` | 115.55 | 30.16 | -73.9% | 7.50 | 7.51 |
| `json_file_count` | 33.23 | 17.68 | -46.8% | 16.53 | 16.71 |
| `ndjson_file_count` | 42.53 | 26.11 | -38.6% | 7.39 | 7.16 |
| `json_document_tail` | 56.91 | 18.97 | -66.7% | 16.78 | 17.09 |
| `json_document_head` | 31.60 | 16.95 | -46.4% | 16.83 | 17.03 |
| `json_document_large_tail` | 31.59 | 17.05 | -46.0% | 16.67 | 16.72 |
| `ndjson_to_csv` | 152.89 | 132.27 | -13.5% | 9.29 | 8.48 |
| `ndjson_to_wide_csv` | 193.64 | 171.77 | -11.3% | 8.76 | 8.46 |
| `json_stream_wide` | 17.39 | 12.64 | -27.3% | 7.42 | 7.52 |
| `json_late_fallback` | 33.28 | 18.48 | -44.5% | 16.67 | 17.10 |
| `json_grouped_summary` | 54.18 | 54.67 | +0.9% | 15.41 | 15.66 |
| `ndjson_top_five` | 141.52 | 133.78 | -5.5% | 7.72 | 7.94 |
| `csv_sum` | 28.89 | 30.34 | +5.0% | 7.14 | 7.36 |
| `csv_count` | 25.67 | 28.47 | +10.9% | 7.35 | 7.25 |

The [repeat](performance/followup_repeat_2026-12-19.json) used CPU 4, ten
measurements per build and the same data. It also checks 50,000 arithmetic
iterations, 50,000 function calls with a local variable and 20,000 calls
through a case statement.

| Workload | Old ms | New ms | Change | Old MiB | New MiB |
|---|---:|---:|---:|---:|---:|
| `json_document_sum` | 34.59 | 19.28 | -44.3% | 16.53 | 16.70 |
| `json_stream_stdin` | 47.97 | 31.05 | -35.3% | 7.35 | 7.37 |
| `ndjson_stream_sum` | 43.04 | 27.23 | -36.7% | 7.20 | 7.24 |
| `json_filtered_sum` | 254.71 | 23.96 | -90.6% | 183.74 | 16.90 |
| `json_stream_filtered_sum` | 152.58 | 38.00 | -75.1% | 7.38 | 7.62 |
| `ndjson_filtered_sum` | 146.29 | 33.59 | -77.0% | 7.53 | 7.55 |
| `csv_filtered_sum` | 120.32 | 30.00 | -75.1% | 7.54 | 7.52 |
| `json_document_tail` | 54.06 | 16.07 | -70.3% | 16.84 | 17.07 |
| `ndjson_to_csv` | 165.18 | 139.74 | -15.4% | 9.25 | 8.54 |
| `ndjson_to_wide_csv` | 208.76 | 186.68 | -10.6% | 8.75 | 8.44 |
| `json_stream_wide` | 19.43 | 14.61 | -24.8% | 7.48 | 7.56 |
| `json_late_fallback` | 41.53 | 21.40 | -48.5% | 16.57 | 17.10 |
| `function_loop` | 195.32 | 89.77 | -54.0% | 7.04 | 7.01 |
| `function_dispatch` | 87.58 | 45.97 | -47.5% | 6.96 | 6.96 |
| `arithmetic_loop` | 72.96 | 38.22 | -47.6% | 6.82 | 6.84 |

A compact JSON record here contains an integer, a Boolean and a short
string. In `json_late_fallback` the final key uses a Unicode escape.
For a numeric reduction the general decoder can resume at that row.
Filtered queries use `where n -gt 100000 | get n | math sum` for the
300,000-row inputs. Matching nulls and absent keys remain distinct.
A short prefix of a file stream can still stop before an invalid later row.
Document mode checks the complete input before it emits results.

### Unfiltered controls

The first run showed longer times for unfiltered CSV sums, CSV counts
and the grouped JSON summary. A [separate control run](performance/followup_controls_2026-12-19.json)
on CPU 4 used 20 samples per build for those queries and NDJSON top five.
These workloads use the same input sizes as the main run.

| Workload | Old ms | New ms | Change | Old MiB | New MiB |
|---|---:|---:|---:|---:|---:|
| `csv_sum` | 28.90 | 30.34 | +5.0% | 7.18 | 7.31 |
| `csv_count` | 26.47 | 29.42 | +11.2% | 7.22 | 7.27 |
| `json_grouped_summary` | 57.42 | 56.70 | -1.2% | 15.42 | 15.62 |
| `ndjson_top_five` | 136.31 | 130.23 | -4.5% | 7.77 | 7.91 |

Both runs found a regression for unfiltered CSV. Summing took 5.0% longer
on each CPU and counting took 10.9–11.2% longer. The grouped JSON summary
changed direction between runs, with a difference of about 1% either way.

### Why the wide input was retested

A first [candidate](https://github.com/beamiter/jsh/commit/0d487cf8f7752c5082a77c6435dbac28ec085174)
tried the compact parser for up to 64 bytes per string before restarting
with the general decoder. For the wide streaming query it took 12.1% longer
than the baseline on [CPU 3](performance/followup_pre_wide_2026-12-19.json)
and 11.0% longer on [CPU 4](performance/followup_pre_wide_repeat_2026-12-19.json).
The final build scans for quotes and escapes and checks longer spans of ASCII
eight bytes at a time. Escaped strings, Unicode and invalid bytes still go
through the general decoder. The tables above compare each final run with
its own baseline.

## Local tool comparisons

These runs used six measurements per command on 100,000-row fixtures,
except where the command specifies another size. A ratio above one means
the reference tool took longer. These comparisons cover the listed queries
on one host. Startup time, tool versions, input shape and output formatting
can all affect the result.

### Bash and jq

The [Bash and jq measurements](performance/followup_bash_jq_2026-12-19.json)
used CPU 4, Bash 5.2.37 and jq 1.7. Direct starts below used Python to launch
and wait for each process, with six warmups and 300 measurements per command.
The simple command was `true`. The larger command checked the number of
positional arguments with `test`, passing 8,192 strings of 24 bytes each.

| Shell | Simple median ms | Simple p95 ms | 8,192 args median ms | 8,192 args p95 ms |
|---|---:|---:|---:|---:|
| Jsh ed3867b | 1.2324 | 3.1956 | 5.8412 | 7.1822 |
| Jsh d15dc2e | 1.2191 | 3.4842 | 4.1647 | 6.0626 |
| Bash 5.2.37 | 1.2218 | 3.3797 | 6.0738 | 7.3897 |

| Workload | Tool | Tool ms | Jsh ms | Tool / Jsh | Tool MiB | Jsh MiB |
|---|---|---:|---:|---:|---:|---:|
| `startup` | bash | 3.27 | 3.23 | 1.01× | 1.62 | 6.67 |
| `arithmetic_loop` | bash | 73.95 | 38.04 | 1.94× | 1.62 | 6.76 |
| `function_loop` | bash | 176.19 | 92.55 | 1.90× | 1.75 | 6.98 |
| `function_dispatch` | bash | 100.02 | 45.52 | 2.20× | 1.75 | 6.94 |
| `ndjson_filtered_sum` | jq | 130.23 | 13.18 | 9.88× | 2.00 | 7.50 |
| `json_filtered_sum` | jq | 149.78 | 10.79 | 13.88× | 59.26 | 10.30 |
| `ndjson_top_five` | jq | 331.89 | 48.34 | 6.87× | 70.27 | 7.97 |
| `json_document_sum` | jq | 136.15 | 8.82 | 15.44× | 59.26 | 10.12 |
| `grouped_summary` | jq | 1406.24 | 48.66 | 28.90× | 2.12 | 7.79 |

### Nushell

The [Nushell 0.117.0 measurements](performance/followup_nushell_2026-12-19.json)
used CPUs 0–3. Commands and expected stdout digests are in the raw file.
The range sums process 500,000 integers. The regular expression query uses
20,000 rows. The ordered parallel prefix returns five elements.

| Workload | Tool | Tool ms | Jsh ms | Tool / Jsh | Tool MiB | Jsh MiB |
|---|---|---:|---:|---:|---:|---:|
| `each_sum` | nu | 520.64 | 21.83 | 23.86× | 73.80 | 7.52 |
| `parallel_sum` | nu | 948.18 | 22.48 | 42.17× | 74.64 | 7.53 |
| `parallel_prefix` | nu | 80.13 | 3.27 | 24.52× | 35.12 | 7.53 |
| `unique_prefix` | nu | 108.63 | 2.54 | 42.77× | 32.55 | 7.47 |
| `stable_top_five` | nu | 174.86 | 20.62 | 8.48× | 49.36 | 7.89 |
| `full_sort` | nu | 25.00 | 8.93 | 2.80× | 32.30 | 13.97 |
| `regex_replace` | nu | 28.65 | 10.16 | 2.82× | 32.69 | 8.31 |
| `ndjson_filtered_sum` | nu | 236.35 | 12.82 | 18.44× | 34.64 | 7.63 |
| `json_filtered_sum` | nu | 332.37 | 9.83 | 33.81× | 107.52 | 10.21 |
| `csv_filtered_sum` | nu | 162.30 | 11.48 | 14.14× | 34.73 | 7.46 |
| `ndjson_top_five` | nu | 149.72 | 46.76 | 3.20× | 77.92 | 7.98 |
| `ndjson_to_csv` | nu | 179.39 | 51.80 | 3.46× | 27.86 | 8.45 |
| `json_document_sum` | nu | 204.22 | 8.98 | 22.75× | 111.97 | 10.08 |
| `json_array_prefix` | nu | 165.61 | 2.69 | 61.56× | 108.21 | 7.76 |
| `csv_sum` | nu | 61.11 | 11.95 | 5.11× | 37.36 | 7.32 |
| `csv_file_sum` | nu | 66.26 | 13.78 | 4.81× | 37.83 | 7.21 |
| `grouped_summary` | nu | 147.82 | 45.79 | 3.23× | 81.17 | 7.78 |

Bash used less peak memory in the shell tests. Simple direct startup medians
differed by less than 0.02 ms across the three binaries. The new Jsh had a
higher p95 than both peers. With 8,192 arguments its median fell by 28.7%
relative to the old build. The three loop tests took 1.90–2.20 times as long
in Bash as in the new Jsh.

Across the five jq commands, the ratio of jq time to Jsh time ranged from
6.87 to 28.90. The jq streaming filter and grouped summary used less memory.
The jq top-five command sorts all records, while Jsh can retain a bounded
selection. These are end-to-end command comparisons, and the tools can
use different algorithms.

Jsh had a lower median time in all 17 Nu comparisons on these fixtures.
The largest difference was the five-row array prefix. Jsh can stop reading
the file after five rows, whereas the Nu command opens and parses the
document first. That ratio describes a prefix query on well-formed data.
It does not measure complete JSON validation.

## Correctness and memory

- The all-feature suite passed 2,204 tests with 8 ignored.
  The build without default features passed 2,093 with 4 ignored.
  Both suites ran with a child subreaper. Rustfmt, Clippy in both configurations
  and rustdoc passed with warnings denied where applicable.
- Each GNU and static musl build passed 3,500 seeded pipeline checks,
  16,500 group means, 350 mixed averages and medians, 34,752 list expansion
  comparisons and all 26 Bash compatibility gate cases.
- The differential run on `d15dc2e` matched 1,195 of 1,197 Bash probes. Jsh keeps
  its typed `let` syntax and JSON object literals. The `SECONDS` timing
  probe also differed on an earlier run.
- A regression test delivers INT, HUP or TERM before registration of a
  foreground group. It checks that a consumed interrupt cannot cancel a
  later job and that an active job receives the signal sent to it.

With a 96 MiB address-space limit each binary processed 1,100,000 rows
per format. The following single-run peak RSS readings cover filtered sums.
Streaming file inputs exceed 64 MiB. Their filters select `n > 366666`.
The compact document fits the 64 MiB input limit and keeps all rows
with `n >= 0`. Exact medians still retain samples.

| File input | GNU KiB | musl KiB |
|---|---:|---:|
| Strict NDJSON | 6,656 | 5,636 |
| Streaming JSON | 6,948 | 5,888 |
| CSV | 6,844 | 6,132 |
| Complete JSON | 26,492 | 25,968 |

## CSV reader retest

The [updated reader](https://github.com/beamiter/jsh/commit/338961c655ee36cf81f7aa79dbabe9ffaa0bb860) scans
unquoted records once, counts every field and trims only the field a query
needs. It checks record width even for a count. A quote anywhere in a
record sends the entire record through the original parser.

We repeated five queries against the original `ed3867b` build, with 300,000
rows and 20 measured runs per binary on each CPU. On CPUs 3 and 4, counts took
20.1% and 23.2% less time, respectively. Sums from standard input took
14.2% and 11.1% less time. The file sum uses the same named input on both
builds. The tail query counts the last 299,999 rows.

### [CPU 3](performance/followup_csv_3_2026-12-19.json)

| Workload | Old ms | New ms | Change | Old MiB | New MiB |
|---|---:|---:|---:|---:|---:|
| `csv_count` | 24.91 | 19.90 | -20.1% | 7.31 | 7.12 |
| `csv_sum` | 30.52 | 26.18 | -14.2% | 7.22 | 7.27 |
| `csv_named_sum` | 27.67 | 22.01 | -20.5% | 7.22 | 7.14 |
| `csv_filtered_sum` | 130.74 | 29.40 | -77.5% | 7.44 | 7.65 |
| `csv_tail_count` | 24.71 | 18.77 | -24.0% | 7.18 | 6.95 |

### [CPU 4](performance/followup_csv_4_2026-12-19.json)

| Workload | Old ms | New ms | Change | Old MiB | New MiB |
|---|---:|---:|---:|---:|---:|
| `csv_count` | 25.10 | 19.28 | -23.2% | 7.31 | 7.16 |
| `csv_sum` | 29.32 | 26.05 | -11.1% | 7.18 | 7.26 |
| `csv_named_sum` | 26.51 | 20.58 | -22.4% | 7.27 | 7.19 |
| `csv_filtered_sum` | 123.54 | 27.33 | -77.9% | 7.41 | 7.54 |
| `csv_tail_count` | 23.84 | 18.10 | -24.1% | 7.22 | 6.96 |

### [Nushell 0.117.0 on CPUs 0–3](performance/followup_csv_nu_2026-12-19.json)

This comparison repeats the three CSV queries on 100,000 rows, with six
measured runs per binary.

| Workload | Tool | Tool ms | Jsh ms | Tool / Jsh | Tool MiB | Jsh MiB |
|---|---|---:|---:|---:|---:|---:|
| `csv_sum` | nu | 68.42 | 10.07 | 6.80× | 37.48 | 6.99 |
| `csv_file_sum` | nu | 64.95 | 8.99 | 7.23× | 37.96 | 7.07 |
| `csv_filtered_sum` | nu | 165.38 | 11.34 | 14.58× | 34.64 | 7.58 |

### Checks on `338961c`

The all-feature suite passed 2,205 tests with 8 ignored. Without default
features, 2,094 passed with 4 ignored. All 750 pairs of CSV runs on 125
inputs agreed with the earlier build, including 222 pairs with errors.
The Bash corpus matched 1,194 of 1,197 probes. The three known differences
were typed `let`, JSON object literals and the timing of `SECONDS`.

Both release builds passed the pipeline, precision, list expansion and
compatibility checks again. Under the same 96 MiB limit, the filtered sum
over 1,100,000 CSV records used 6,788 KiB peak RSS on GNU and 5,764 KiB on musl.

## Reproduce

Build `ed3867b` and `d15dc2e` in separate checkouts with
`cargo build --locked --release --all-features`. Run the commands below from
the updated checkout on Linux with GNU time, Bash, jq and Nu available.
Set `GNU_TIME` to the timer path if it differs from `/usr/bin/time`.
Adjust CPU numbers for the host. Keep the two Jsh paths distinct.

```sh
old=../old/target/release/jsh
new=target/release/jsh

taskset -c 3 python3 scripts/bench_value_pipelines.py --candidate "$new" \
  --baseline "$old" --baseline-ref ed3867bd1a21b94e6bb9668c76d3c06f5a1f6613 \
  --rows 300000 --samples 10 --warmups 1 \
  --case json_document_sum --case json_stream_stdin \
  --case ndjson_stream_sum --case json_filtered_sum \
  --case json_stream_filtered_sum --case ndjson_filtered_sum \
  --case csv_filtered_sum --case json_file_count \
  --case ndjson_file_count --case json_document_tail \
  --case json_document_head --case json_document_large_tail \
  --case ndjson_to_csv --case ndjson_to_wide_csv \
  --case json_stream_wide --case json_late_fallback \
  --case json_grouped_summary --case ndjson_top_five \
  --case csv_sum --case csv_count \
  --output "followup_pipelines_2026-12-19.json"

taskset -c 4 python3 scripts/bench_value_pipelines.py --candidate "$new" \
  --baseline "$old" --baseline-ref ed3867bd1a21b94e6bb9668c76d3c06f5a1f6613 \
  --rows 300000 --samples 10 --warmups 1 \
  --case json_document_sum --case json_stream_stdin \
  --case ndjson_stream_sum --case json_filtered_sum \
  --case json_stream_filtered_sum --case ndjson_filtered_sum \
  --case csv_filtered_sum --case json_document_tail \
  --case ndjson_to_csv --case ndjson_to_wide_csv \
  --case json_stream_wide --case json_late_fallback \
  --case function_loop --case function_dispatch \
  --case arithmetic_loop \
  --output "followup_repeat_2026-12-19.json"

taskset -c 4 python3 scripts/bench_value_pipelines.py --candidate "$new" \
  --baseline "$old" --baseline-ref ed3867bd1a21b94e6bb9668c76d3c06f5a1f6613 \
  --rows 100000 --samples 6 --warmups 1 \
  --references --startup-samples 300 --startup-args 8192 \
  --case startup --case arithmetic_loop \
  --case function_loop --case function_dispatch \
  --case ndjson_filtered_sum --case json_filtered_sum \
  --case ndjson_top_five --case json_document_sum \
  --case grouped_summary \
  --output "followup_bash_jq_2026-12-19.json"

taskset -c 0-3 python3 scripts/bench_value_pipelines.py --candidate "$new" \
  --nushell \
  --rows 100000 --samples 6 --warmups 1 \
  --output "followup_nushell_2026-12-19.json"


taskset -c 4 python3 scripts/bench_value_pipelines.py --candidate "$new" \
  --baseline "$old" --baseline-ref ed3867bd1a21b94e6bb9668c76d3c06f5a1f6613 \
  --rows 300000 --samples 20 --warmups 1 \
  --case csv_sum --case csv_count --case json_grouped_summary --case ndjson_top_five \
  --output "followup_controls_2026-12-19.json"

python3 scripts/check_value_pipelines.py --jsh "$new" --precision --large
python3 scripts/check_list_splitting.py --jsh "$new"
python3 scripts/bash_compat_gate.py --jsh "$new"
```

For the CSV retest, build `338961c` with the same flags. Keep `old` pointing
to `ed3867b` and set `new` to the rebuilt binary.

```sh
for cpu in 3 4; do
  taskset -c "$cpu" python3 scripts/bench_value_pipelines.py --candidate "$new" \
    --baseline "$old" --baseline-ref ed3867bd1a21b94e6bb9668c76d3c06f5a1f6613 \
    --rows 300000 --samples 20 --warmups 1 \
    --case csv_count --case csv_sum --case csv_named_sum \
    --case csv_filtered_sum --case csv_tail_count \
    --output "followup_csv_${cpu}_2026-12-19.json"
done

taskset -c 0-3 python3 scripts/bench_value_pipelines.py --candidate "$new" \
  --nushell --rows 100000 --samples 6 --warmups 1 \
  --case csv_sum --case csv_file_sum --case csv_filtered_sum \
  --output followup_csv_nu_2026-12-19.json
```
