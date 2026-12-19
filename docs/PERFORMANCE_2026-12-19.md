# Jsh performance measurements, 19 December 2026

Counting the last 299,999 rows of a 300,000-row JSON array used about
15.5 MiB instead of 184 MiB. Across two runs on different CPUs, elapsed
time fell by 85–90% for that query, 57–58% for grouped JSON summaries
and about 71% for summing a CSV column on stdin.

Jsh finished sooner in all 15 Nushell comparisons and all four jq
comparisons on these inputs. Bash was faster in the function loop and
the direct startup test. These workloads cannot establish a general
ranking across shells. Several Jsh workloads also took longer than in
the previous build, including direct JSON sums.

## Conditions

The baseline was [b70c898](https://github.com/beamiter/jsh/commit/b70c89851c6ee1856239c5d08428ef28f243325c)
and the updated code was [0c5168b](https://github.com/beamiter/jsh/commit/0c5168b3fe5636c430f6e864ba6bb337241c07c7).
Both used Rust 1.100.1 with all features, locked dependencies and the GNU
release profile on Linux x86-64. The host reported AMD EPYC 9V74 with
a four-CPU quota. The Jsh comparisons used `--norc` with isolated homes.
The timing runs began after both Rust suites and large-file tests finished.

The pipeline harness starts fresh processes and rotates their order. Times
include launching GNU time. Each workload had one warmup per binary.
Every measured run had to exit successfully with empty stderr and match
the independently generated output digest. Tables show median elapsed
time and the median of peak RSS measurements, in MiB. Lower elapsed times
are faster. Results depend on the machine, input and query.

## Previous build versus current build

The [20 local workloads](performance/pipelines_2026-12-19.json) use
300,000 rows, ten samples per build and CPU 3. Changes are relative to
the old time. The legacy `csv_file_sum` case compares
the old build reading stdin with the new build reading a file. It appears only in the raw data.
The table below uses identical commands and inputs for both versions.

| Workload | Old ms | New ms | Change | Old MiB | New MiB |
|---|---:|---:|---:|---:|---:|
| `json_document_large_tail` | 372.44 | 36.98 | -90.1% | 184.01 | 15.38 |
| `json_grouped_summary` | 155.63 | 67.37 | -56.7% | 15.42 | 14.12 |
| `csv_sum` | 111.37 | 32.65 | -70.7% | 6.84 | 6.28 |
| `csv_count` | 110.13 | 27.36 | -75.2% | 6.82 | 6.12 |
| `csv_tail_count` | 337.81 | 30.02 | -91.1% | 203.60 | 6.14 |
| `ndjson_tail_count` | 285.23 | 45.80 | -83.9% | 194.88 | 6.28 |
| `sort_numeric_records` | 232.11 | 238.51 | +2.8% | 155.94 | 152.44 |
| `stable_top_five` | 57.15 | 59.22 | +3.6% | 7.36 | 6.75 |
| `ndjson_top_five` | 196.34 | 146.61 | -25.3% | 7.59 | 6.56 |
| `ndjson_roundtrip` | 154.28 | 151.87 | -1.6% | 8.27 | 7.24 |
| `ndjson_save_json` | 189.06 | 162.67 | -14.0% | 8.30 | 7.34 |
| `ndjson_to_csv` | 161.41 | 169.85 | +5.2% | 9.14 | 8.10 |
| `json_tail_sum` | 253.36 | 263.05 | +3.8% | 184.04 | 182.75 |
| `json_document_tail` | 59.11 | 61.14 | +3.4% | 16.83 | 15.50 |
| `grouped_summary` | 171.83 | 157.22 | -8.5% | 7.53 | 6.55 |
| `json_stream_stdin` | 49.09 | 49.33 | +0.5% | 7.02 | 6.31 |
| `ndjson_stream_sum` | 42.45 | 44.40 | +4.6% | 6.99 | 6.27 |
| `json_document_sum` | 33.17 | 35.45 | +6.9% | 16.84 | 15.56 |
| `ndjson_filtered_sum` | 150.79 | 159.26 | +5.6% | 7.17 | 6.54 |

### Repeat on a second CPU

The [repeat](performance/repeat_2026-12-19.json) uses CPU 4, ten samples
and the same row count. Both versions now read a named file in
`csv_named_sum`. The second sort uses a seeded shuffle of integer scores
in NDJSON, while the arithmetic generator produces long sorted runs.

| Workload | Old ms | New ms | Change | Old MiB | New MiB |
|---|---:|---:|---:|---:|---:|
| `json_document_large_tail` | 235.39 | 34.61 | -85.3% | 184.00 | 15.47 |
| `json_grouped_summary` | 140.02 | 58.41 | -58.3% | 15.41 | 14.30 |
| `csv_sum` | 106.43 | 31.07 | -70.8% | 6.90 | 6.22 |
| `csv_count` | 108.29 | 28.78 | -73.4% | 6.66 | 6.12 |
| `csv_tail_count` | 237.95 | 25.36 | -89.3% | 203.54 | 6.19 |
| `ndjson_tail_count` | 243.63 | 42.93 | -82.4% | 194.87 | 6.27 |
| `sort_numeric_records` | 210.03 | 194.38 | -7.5% | 155.91 | 152.53 |
| `stable_top_five` | 55.53 | 58.47 | +5.3% | 7.32 | 6.65 |
| `ndjson_top_five` | 202.16 | 147.22 | -27.2% | 7.59 | 6.59 |
| `ndjson_roundtrip` | 159.12 | 154.81 | -2.7% | 8.27 | 7.18 |
| `ndjson_save_json` | 175.58 | 166.99 | -4.9% | 8.37 | 7.43 |
| `ndjson_to_csv` | 162.36 | 167.40 | +3.1% | 9.13 | 8.13 |
| `json_tail_sum` | 258.44 | 244.47 | -5.4% | 183.95 | 182.78 |
| `json_document_tail` | 58.13 | 60.52 | +4.1% | 16.88 | 15.54 |
| `grouped_summary` | 148.25 | 148.03 | -0.1% | 7.45 | 6.56 |
| `json_stream_stdin` | 47.11 | 51.29 | +8.9% | 7.05 | 6.40 |
| `ndjson_stream_sum` | 44.32 | 45.33 | +2.3% | 6.90 | 6.27 |
| `json_document_sum` | 36.01 | 38.65 | +7.3% | 16.78 | 15.34 |
| `ndjson_filtered_sum` | 149.80 | 152.33 | +1.7% | 7.20 | 6.55 |
| `csv_named_sum` | 113.00 | 29.29 | -74.1% | 6.71 | 6.19 |
| `sort_shuffled_records` | 668.64 | 383.54 | -42.6% | 157.08 | 152.34 |

The largest gains came from avoiding work that did not affect the result.
CSV reductions scan every row but can skip allocating a map for every
record. Grouped JSON summaries decode only the needed fields. Counting
the tail means the reader can validate all records and retain only their
count. The memory benefit does not extend to queries returning the actual
tail records.

Several effects were smaller or inconsistent. Sorting the shuffled file
took 42.6% less time. Sorting the generated runs took 2.8% more time and
then 7.5% less. Selecting the highest five generated scores took 3.6–5.3%
longer even though selecting the top five from NDJSON took 25–27% less
time. Direct JSON document sums took 6.9–7.3% longer, streamed JSON sums
0.5–8.9% longer and NDJSON-to-CSV conversion 3.1–5.2% longer. These queries
remain candidates for profiling.

The three tail counts ask for the last 299,999 of 300,000 rows.
`json_tail_sum` reads the selected values. The five-row tail checks
the opposite end of the range. The full numeric sort emits every score
in order. Top-five queries use the bounded sorter.

## Interactive editing

The [PTY test](performance/editor_2026-12-19.json) uses a fresh 80-column,
32-row terminal. It pastes 1,200 characters into a printf command, sends
600 Ctrl-B and 100 Right events, inserts X and submits the command.
The mixed case alternates ASCII and Chinese characters. Each of the ten
samples per build includes all redraws until the next prompt. The harness
checks the actual output and status. This measures a batch of edits,
including terminal I/O and command execution.

| Input | Old ms | New ms | Change | Old PTY bytes | New PTY bytes |
|---|---:|---:|---:|---:|---:|
| `ascii` | 73.67 | 38.93 | -47.2% | 950,491 | 11,255 |
| `mixed` | 165.83 | 98.79 | -40.4% | 1,800,724 | 20,877 |

The editor can reuse visible input when text and hints stay the same.
It repaints when a suggestion becomes visible, the terminal width changes
or a cursor move needs another screen row. This test exercises wrapped
lines. It does not measure a graphical terminal emulator's rendering time.

## Nushell comparison

The [15 paired queries](performance/nushell_2026-12-19.json) used Nushell
0.117.0 with `--no-config-file`, six samples per tool and CPUs 0–3.
The row parameter was 100,000. The two numeric mapping workloads each
used 500,000 values and the regex query used 20,000. A ratio above 1
means Jsh finished sooner. The JSON contains both commands for each pair.

| Workload | Tool | Tool ms | Jsh ms | Tool / Jsh | Tool MiB | Jsh MiB |
|---|---|---:|---:|---:|---:|---:|
| `each_sum` | nu | 493.50 | 29.16 | 16.92× | 73.70 | 6.50 |
| `parallel_sum` | nu | 1116.25 | 32.91 | 33.92× | 74.37 | 6.53 |
| `parallel_prefix` | nu | 46.64 | 2.89 | 16.15× | 35.41 | 6.46 |
| `unique_prefix` | nu | 102.11 | 2.94 | 34.68× | 32.32 | 6.34 |
| `stable_top_five` | nu | 173.65 | 22.21 | 7.82× | 49.34 | 6.68 |
| `full_sort` | nu | 22.94 | 9.71 | 2.36× | 32.15 | 12.62 |
| `regex_replace` | nu | 31.86 | 12.86 | 2.48× | 32.89 | 7.28 |
| `ndjson_filtered_sum` | nu | 221.99 | 53.61 | 4.14× | 34.48 | 6.44 |
| `ndjson_top_five` | nu | 180.23 | 53.72 | 3.36× | 78.10 | 6.62 |
| `ndjson_to_csv` | nu | 195.21 | 72.53 | 2.69× | 27.96 | 8.07 |
| `json_document_sum` | nu | 222.38 | 14.91 | 14.92× | 112.07 | 8.81 |
| `json_array_prefix` | nu | 152.81 | 3.08 | 49.58× | 107.80 | 6.56 |
| `csv_sum` | nu | 74.76 | 13.51 | 5.53× | 37.28 | 6.15 |
| `csv_file_sum` | nu | 57.87 | 13.48 | 4.29× | 37.75 | 6.15 |
| `grouped_summary` | nu | 152.96 | 52.43 | 2.92× | 81.00 | 6.56 |

These are equivalent results on the test inputs. Execution strategies
differ. For example, Jsh can stop a streamed JSON array after five rows
while the Nu command parses the complete document. Tests of an early
prefix make no claim about validating the unread suffix.

## Bash and jq comparison

The [reference runs](performance/references_2026-12-19.json) used
GNU bash, version 5.2.37(1)-release (x86_64-pc-linux-gnu) and jq-1.7.
Each workload ran six times per tool on CPU 3, with a 100,000-row
parameter. For grouping and top-five selection, see the exact jq
expressions before applying the results to a different query.

| Workload | Tool | Tool ms | Jsh ms | Tool / Jsh | Tool MiB | Jsh MiB |
|---|---|---:|---:|---:|---:|---:|
| `startup` | bash | 3.12 | 3.57 | 0.87× | 1.62 | 5.52 |
| `function_loop` | bash | 184.77 | 210.79 | 0.88× | 1.75 | 5.90 |
| `function_dispatch` | bash | 106.16 | 98.81 | 1.07× | 1.75 | 5.88 |
| `ndjson_filtered_sum` | jq | 153.92 | 54.37 | 2.83× | 2.00 | 6.50 |
| `ndjson_top_five` | jq | 359.46 | 52.37 | 6.86× | 70.27 | 6.56 |
| `json_document_sum` | jq | 136.41 | 15.11 | 9.03× | 59.26 | 8.84 |
| `grouped_summary` | jq | 1514.57 | 56.89 | 26.62× | 2.12 | 6.72 |

The startup comparison below omits GNU time. It uses six warmups and
100 runs of `true` per shell, measured from launch in Python through
process exit. The 95th percentile uses nearest rank.

| Shell | Median ms | p95 ms |
|---|---:|---:|
| Jsh b70c898 | 1.348 | 2.723 |
| Jsh 0c5168b | 1.640 | 3.057 |
| Bash | 1.470 | 2.567 |

### Shell repeat

In the [shell repeat](performance/shell_2026-12-19.json), both Jsh
executables had the same filename under equal-length paths. We used CPU 4,
300 direct starts per binary and ten samples for the timed commands.

| Shell | Median ms | p95 ms |
|---|---:|---:|
| Jsh b70c898 | 1.568 | 3.000 |
| Jsh 0c5168b | 1.606 | 3.255 |
| Bash | 1.554 | 3.104 |

| Workload | Tool | Tool ms | Jsh ms | Tool / Jsh | Tool MiB | Jsh MiB |
|---|---|---:|---:|---:|---:|---:|
| `startup` | bash | 3.60 | 3.39 | 1.06× | 1.62 | 6.67 |
| `function_loop` | bash | 189.47 | 214.58 | 0.88× | 1.75 | 7.04 |
| `function_dispatch` | bash | 107.55 | 90.96 | 1.18× | 1.75 | 7.02 |

The median ratio of Nu time to Jsh time across the 15 queries was 5.53.
For jq it ranged from 2.83 to 26.62 across four queries. The jq filter
and grouping expressions used less peak memory than Jsh. Bash was faster
at 50,000 calls with a local variable. Jsh finished the 20,000-call
case-dispatch test sooner. For the 300 direct starts, Jsh took a median
1.6063 ms versus 1.5681 ms for the older Jsh and 1.5545 ms for Bash.

## Correctness and memory

- The Rust suites passed 2,173 tests with all features and 2,062 with no
  default features. Eight and four tests were ignored, respectively.
  This container uses a child subreaper during testing. Formatting, Clippy
  with warnings denied in both configurations and rustdoc checks passed.
- The GNU and static musl builds each passed 3,100 randomized CLI checks,
  16,500 group means, 350 mixed averages and medians, all 34,752 Bash list
  expansion checks and all 26 stable Bash contract cases. A separate
  differential run matched 1,194 of 1,197 Bash probes. The differences
  involve typed `let`, JSON literals and the timing of `SECONDS`.
- Each build processed 1,100,000 rows per format under a 96 MiB address-space
  limit. The following peak RSS readings came from individual runs counting
  the final 1,099,999 records. The complete document fits the 64 MiB input
  limit. The other tests use file operands for larger inputs.

| Source | GNU KiB | musl KiB |
|---|---:|---:|
| Strict NDJSON | 6,528 | 5,772 |
| Streaming JSON array | 6,840 | 5,860 |
| CSV | 6,400 | 5,656 |
| Complete JSON array | 26,368 | 25,684 |

## Reproduce

Use separate checkouts of each revision. Build both with
`cargo build --locked --release --all-features`. Run these commands from
the updated checkout with GNU time, taskset, Bash, jq and nu installed.
Use the benchmark script at `d48c3af` or later for the two extra repeat
workloads. That commit only changes the measurement script.
Adjust the CPU numbers to match the host. Set `GNU_TIME` if GNU time
is installed outside `/usr/bin/time`.

```sh
old=/path/to/b70c898/target/release/jsh
taskset -c 3 python3 scripts/bench_value_pipelines.py --baseline "$old" --candidate target/release/jsh \
  --baseline-ref b70c89851c6ee1856239c5d08428ef28f243325c \
  --rows 300000 --warmups 1 --samples 10 \
  --case json_document_large_tail --case json_grouped_summary --case csv_sum \
  --case csv_count --case csv_tail_count --case ndjson_tail_count \
  --case sort_numeric_records --case stable_top_five --case ndjson_top_five \
  --case ndjson_roundtrip --case ndjson_save_json --case ndjson_to_csv \
  --case json_tail_sum --case json_document_tail --case grouped_summary \
  --case json_stream_stdin --case ndjson_stream_sum --case json_document_sum \
  --case ndjson_filtered_sum --case csv_file_sum \
  --output results.json

taskset -c 4 python3 scripts/bench_value_pipelines.py --baseline "$old" --candidate target/release/jsh \
  --baseline-ref b70c89851c6ee1856239c5d08428ef28f243325c \
  --rows 300000 --warmups 1 --samples 10 \
  --case json_document_large_tail --case json_grouped_summary --case csv_sum \
  --case csv_count --case csv_tail_count --case ndjson_tail_count \
  --case sort_numeric_records --case stable_top_five --case ndjson_top_five \
  --case ndjson_roundtrip --case ndjson_save_json --case ndjson_to_csv \
  --case json_tail_sum --case json_document_tail --case grouped_summary \
  --case json_stream_stdin --case ndjson_stream_sum --case json_document_sum \
  --case ndjson_filtered_sum --case csv_named_sum --case sort_shuffled_records \
  --output results-repeat.json

taskset -c 0-3 python3 scripts/bench_editor.py --baseline "$old" --candidate target/release/jsh --samples 10 \
  --output results-editor.json

taskset -c 0-3 python3 scripts/bench_value_pipelines.py --candidate target/release/jsh --nushell \
  --rows 100000 --warmups 1 --samples 6 \
  --output results-nu.json

taskset -c 3 python3 scripts/bench_value_pipelines.py --baseline "$old" --candidate target/release/jsh \
  --baseline-ref b70c89851c6ee1856239c5d08428ef28f243325c --references \
  --rows 100000 --warmups 1 --samples 6 --startup-samples 100 \
  --case startup --case function_loop --case function_dispatch \
  --case ndjson_filtered_sum --case ndjson_top_five --case json_document_sum \
  --case grouped_summary \
  --output results-ref.json

# Copy the binaries into sibling directories for the equal-length paths.
pair=$(mktemp -d)
mkdir "$pair/old" "$pair/new"
cp "$old" "$pair/old/jsh"
cp target/release/jsh "$pair/new/jsh"
taskset -c 4 python3 scripts/bench_value_pipelines.py --baseline "$pair/old/jsh" --candidate "$pair/new/jsh" \
  --baseline-ref b70c89851c6ee1856239c5d08428ef28f243325c --references \
  --rows 100000 --warmups 1 --samples 10 --startup-samples 300 \
  --case startup --case function_loop --case function_dispatch --output results-shell.json

python3 scripts/check_value_pipelines.py --jsh target/release/jsh --precision --large
python3 scripts/check_list_splitting.py --jsh target/release/jsh
```
