# Jsh query and terminal measurements, 20 December 2026

On 300,000 JSON records, filtering HTTP errors, reading their latency
column and summing it took 23.53 ms on CPU 4, down from 254.92 ms.
Median peak RSS fell from 336.1 to 22.7 MiB. On CPU 6 the same query
took 23.96 ms, down from 259.32 ms. A separate NDJSON sort that emitted
every key used 10.4 MiB on CPU 4, down from 152.8 MiB.

In the terminal test, submitting an edited 6,400-grapheme line with
the default Enter setting took 26.84 ms, down from 336.31 ms.
The PTY received 88,439 bytes, down from 9,134,432. These are
local, workload-specific measurements. The controls below include
cases that took longer.

## Builds and method

The baseline was [724082b](https://github.com/beamiter/jsh/commit/724082b9914e4569d8c592ddbc0c7ade98cd25b3).
The candidate was the working tree for this change. Each raw report
identifies the exact executables by SHA-256. Both builds used Rust 1.96.0,
locked dependencies, all features and the repository's release profile.
The host ran Linux 6.17.0 on an Intel Core Ultra 7 270K Plus with
Python 3.12.3. We pinned one CPU per run and ran the benchmark batches
in sequence after the builds and tests. The host was shared and CPU
frequency could vary.

The [query harness](../scripts/bench_value_pipelines.py) alternated
fresh processes, used `--norc` and isolated homes, and checked success,
empty stderr and the complete output digest on **every** run. The timer
includes process launch and GNU time. Fixture generation and output
verification run outside the timed interval. No cache flush was attempted.
Each build had two warmups and 12 measured runs per workload in the main
comparisons. The paired commands and input sources match. All arrows
go from the baseline to the candidate. Times are medians, memory is
the median of peak RSS readings, and changes use the stored millisecond
medians before table rounding.

## Query results

The [CPU 4](performance/queries_gnu_4_2026-12-20.json) and [CPU 6](performance/queries_gnu_6_2026-12-20.json) samples
cover 60 paired workloads plus two new percentile queries. The raw files
include the actual commands, expected digests and all elapsed times and
peak memory readings. A `json_stream` workload uses `from-json --stream`.
The plain `json` workloads read a complete array.

For 57 of the 60 paired workloads the candidate's median time was lower
on both CPUs. For 47 of them it was at least 10% lower on both. Arithmetic
loops and the full-sort control took 0.2–0.9% longer. The function loop
was slightly slower on CPU 4 and slightly faster on CPU 6. These
workloads cover the changed operations and selected controls. The
counts describe this suite and give each workload the same weight.

### Filtering and retrieving columns

Each request has a service, status, latency and region. One in five
statuses is 503. `cross_sum` feeds the latency field directly to
`math sum ms`. `get_sum` adds a strict `get ms` first. The `late_get_sum`
case selects just the last record. `filtered_groups` calculates count,
sum and maximum by service for the matching rows.

```sh
from-json | where status -ge 500 | get ms | math sum
from-ndjson --strict | where status -ge 500 | summarize --by service count sum ms max ms | to-json
```

Eligible readers keep only the fields required downstream. A strict
lookup still needs to distinguish an absent key on a single record
from a missing cell in a table. It retains enough information to make
that decision and offer the original field suggestion.

| Workload | CPU 4 ms | Change | CPU 4 MiB | CPU 6 ms | Change |
|---|---:|---:|---:|---:|---:|
| `json_cross_sum` | 251.56 → 22.91 | -90.9% | 335.9 → 22.7 | 255.90 → 23.13 | -91.0% |
| `json_stream_cross_sum` | 98.28 → 16.38 | -83.3% | 7.2 → 7.2 | 99.63 → 16.58 | -83.4% |
| `ndjson_cross_sum` | 93.99 → 20.35 | -78.3% | 7.4 → 7.2 | 95.36 → 20.49 | -78.5% |
| `csv_cross_sum` | 64.85 → 18.95 | -70.8% | 7.2 → 7.1 | 65.58 → 19.34 | -70.5% |
| `json_get_sum` | 254.92 → 23.53 | -90.8% | 336.1 → 22.7 | 259.32 → 23.96 | -90.8% |
| `json_stream_get_sum` | 99.57 → 17.96 | -82.0% | 7.3 → 7.2 | 100.61 → 18.15 | -82.0% |
| `ndjson_get_sum` | 95.42 → 21.45 | -77.5% | 7.6 → 7.4 | 96.82 → 21.70 | -77.6% |
| `csv_get_sum` | 65.67 → 19.84 | -69.8% | 7.2 → 7.1 | 66.20 → 20.11 | -69.6% |
| `ndjson_optional_get_sum` | 95.38 → 20.59 | -78.4% | 7.6 → 7.2 | 96.95 → 20.83 | -78.5% |
| `json_late_get_sum` | 227.18 → 22.61 | -90.0% | 336.1 → 22.7 | 229.91 → 23.01 | -90.0% |
| `json_stream_late_get_sum` | 96.42 → 14.11 | -85.4% | 7.4 → 7.1 | 97.68 → 14.21 | -85.4% |
| `ndjson_late_get_sum` | 93.42 → 18.00 | -80.7% | 7.6 → 7.5 | 93.63 → 18.11 | -80.7% |
| `csv_late_get_sum` | 62.93 → 17.95 | -71.5% | 7.2 → 7.2 | 63.77 → 17.99 | -71.8% |
| `json_filtered_groups` | 269.46 → 25.70 | -90.5% | 335.9 → 22.7 | 272.32 → 26.18 | -90.4% |
| `json_stream_filtered_groups` | 102.99 → 19.34 | -81.2% | 7.4 → 7.2 | 103.90 → 19.49 | -81.2% |
| `ndjson_filtered_groups` | 92.73 → 23.16 | -75.0% | 7.6 → 7.3 | 93.81 → 23.38 | -75.1% |
| `csv_filtered_groups` | 67.37 → 25.08 | -62.8% | 7.2 → 7.2 | 67.59 → 25.30 | -62.6% |

### Sorting and numeric windows

The shuffled input is a permutation of the integers 0 through 299,999
with seed 83022. The sort check hashes all 300,000 lines of output.
A projected integer sort can retain just the keys. A bounded sort keeps
input positions for stable ties and can defer decoding candidate rows.
It budgets 16 MiB for retained encoded rows. Larger rows may still need
decoded storage. A sort reads the whole source even for an empty result.

The tail sum keeps 299,999 rows. The window sum keeps 100,000 rows,
so it excludes nonzero values too. A large tail of a buffered JSON
document can trade an extra pass for less working memory. Streaming
readers keep a window of numeric or absent cells. Missing and nonnumeric
cells occupy a row before the numeric reduction ignores them.

| Workload | CPU 4 ms | Change | CPU 4 MiB | CPU 6 ms | Change |
|---|---:|---:|---:|---:|---:|
| `json_sort_shuffled_records` | 193.69 → 22.60 | -88.3% | 152.8 → 13.8 | 197.24 → 22.65 | -88.5% |
| `json_stream_sort_shuffled_records` | 185.26 → 22.93 | -87.6% | 152.8 → 10.3 | 189.22 → 22.98 | -87.9% |
| `sort_shuffled_records` | 183.94 → 23.06 | -87.5% | 152.8 → 10.4 | 185.21 → 23.21 | -87.5% |
| `csv_sort_shuffled_records` | 167.97 → 22.31 | -86.7% | 93.3 → 10.2 | 171.50 → 22.52 | -86.9% |
| `json_top_five` | 129.12 → 17.95 | -86.1% | 183.3 → 16.1 | 131.05 → 18.04 | -86.2% |
| `json_stream_top_five` | 62.26 → 16.07 | -74.2% | 7.2 → 7.3 | 63.15 → 16.34 | -74.1% |
| `ndjson_top_five` | 60.80 → 16.98 | -72.1% | 7.4 → 7.5 | 61.74 → 17.28 | -72.0% |
| `csv_top_five` | 52.20 → 12.61 | -75.8% | 7.3 → 7.2 | 52.36 → 12.78 | -75.6% |
| `json_tail_sum` | 123.93 → 13.19 | -89.4% | 183.5 → 16.3 | 125.75 → 13.35 | -89.4% |
| `json_window_sum` | 77.98 → 12.94 | -83.4% | 74.1 → 16.2 | 79.09 → 13.16 | -83.4% |
| `json_stream_window_sum` | 87.44 → 13.46 | -84.6% | 71.3 → 8.7 | 88.53 → 13.55 | -84.7% |
| `ndjson_window_sum` | 85.69 → 11.81 | -86.2% | 71.3 → 8.9 | 86.89 → 12.02 | -86.2% |
| `csv_window_sum` | 81.09 → 12.99 | -84.0% | 74.4 → 8.7 | 81.88 → 13.06 | -84.1% |
| `stable_top_five` | 24.43 → 9.39 | -61.6% | 7.6 → 7.4 | 24.66 → 9.49 | -61.5% |
| `full_sort` | 11.19 → 11.27 | +0.8% | 27.0 → 27.1 | 11.29 → 11.31 | +0.2% |

### Exact percentiles and numeric precision

The old version supports the median. The other two rows use new operators
and have no baseline. All three read the same shuffled JSON file and
serialize a single summary record. The four ranks are P50, P90, P95 and
P99. The third row requests every integer rank from P0 through P100.

| Query | CPU 4 ms | CPU 6 ms | CPU 4 MiB |
|---|---:|---:|---:|
| Median | 10.60 → 8.62 | 10.69 → 8.57 | 16.0 → 16.1 |
| Median and four ranks | 9.83 | 10.03 | 16.2 |
| Median and 101 ranks | 12.82 | 12.95 | 16.1 |

Percentiles use nearest ranks. With 20 and 40, P50 is 20 and the median
is 30. Each field in a group keeps one shared sample vector. Exact ranks
therefore need memory proportional to the sample count.

For finite integers and decoded binary64 values, `sum` and `avg` now
accumulate exactly and round once at the end. On
`[1e50,1,1e100,-1e50,-1e100]` the sum changes from 0 to 1.
Decimal input can already have rounded during decoding. The timing tests
use binary fractions with identical expected results in both builds.
The precision checks below also cover cancellation and subnormals.

| Workload | CPU 4 ms | Change | CPU 4 MiB | CPU 6 ms | Change |
|---|---:|---:|---:|---:|---:|
| `ndjson_float_sum` | 16.31 → 9.81 | -39.8% | 7.2 → 7.2 | 16.47 → 9.90 | -39.9% |
| `ndjson_mixed_sum` | 13.74 → 8.79 | -36.1% | 7.2 → 7.2 | 13.85 → 8.80 | -36.4% |
| `csv_float_mean` | 13.85 → 13.33 | -3.7% | 7.0 → 7.0 | 13.94 → 13.37 | -4.1% |
| `json_document_median` | 11.84 → 11.20 | -5.5% | 20.7 → 20.9 | 11.89 → 11.33 | -4.8% |

### Other readers and shell controls

These include same-field filters, direct sums and counts, escaped or CRLF
input, a fallback on the final JSON key, and grouping over 32 services.
The loop tests run 50,000 iterations for arithmetic, function calls and
assignment, and 20,000 for dispatch, temporary assignments and `IFS=, read`.
`read_wide` checks all output bytes for 1,024 lines of 1,024 bytes each,
including whitespace, backslashes and a unique line number. Sequential
reads of regular files start with 256 bytes and can refill in 4 KiB
blocks. The reader rewinds unused bytes before assignment. Timed reads,
character counts, pipes and potentially concurrent jobs avoid prefetching.

`array_presence` sets 1,024 even indices in a sparse array and tests all
2,048 positions with `[[ -v a[i] ]]`. It checks every index printed.
The new lookup tests the selected element directly.
Small changes on a shared host deserve a repeat before drawing conclusions.

| Workload | CPU 4 ms | Change | CPU 4 MiB | CPU 6 ms | Change |
|---|---:|---:|---:|---:|---:|
| `ndjson_stream_sum` | 10.47 → 8.74 | -16.5% | 7.0 → 7.2 | 10.71 → 8.85 | -17.4% |
| `json_stream_stdin` | 13.54 → 9.34 | -31.0% | 7.0 → 6.9 | 13.35 → 9.24 | -30.8% |
| `json_document_sum` | 10.25 → 9.73 | -5.1% | 16.0 → 16.1 | 10.40 → 9.75 | -6.3% |
| `csv_sum` | 10.70 → 10.19 | -4.8% | 7.1 → 6.9 | 10.90 → 10.33 | -5.2% |
| `ndjson_file_count` | 10.09 → 7.31 | -27.6% | 7.0 → 7.0 | 10.02 → 7.34 | -26.7% |
| `json_stream_count` | 12.72 → 7.67 | -39.7% | 7.0 → 6.9 | 12.89 → 7.78 | -39.6% |
| `ndjson_crlf_sum` | 10.50 → 8.69 | -17.3% | 6.8 → 7.2 | 10.58 → 8.83 | -16.6% |
| `ndjson_escaped_sum` | 28.82 → 27.82 | -3.5% | 7.2 → 7.2 | 29.11 → 27.96 | -3.9% |
| `json_late_fallback` | 10.26 → 9.71 | -5.3% | 16.2 → 16.4 | 10.47 → 9.77 | -6.7% |
| `ndjson_filtered_sum` | 15.25 → 12.62 | -17.2% | 7.2 → 7.2 | 15.51 → 12.68 | -18.3% |
| `json_stream_filtered_sum` | 17.03 → 12.95 | -23.9% | 7.2 → 7.1 | 17.21 → 13.07 | -24.1% |
| `json_filtered_sum` | 12.84 → 12.45 | -3.0% | 16.2 → 16.3 | 13.02 → 12.60 | -3.3% |
| `csv_filtered_sum` | 12.48 → 10.64 | -14.7% | 7.2 → 7.1 | 12.55 → 10.77 | -14.2% |
| `json_grouped_summary` | 20.69 → 17.97 | -13.2% | 14.8 → 15.1 | 20.78 → 18.22 | -12.3% |
| `grouped_summary` | 59.78 → 28.67 | -52.0% | 7.5 → 7.1 | 60.49 → 28.84 | -52.3% |
| `arithmetic_loop` | 14.44 → 14.57 | +0.9% | 6.6 → 6.6 | 14.68 → 14.73 | +0.4% |
| `function_loop` | 34.81 → 34.99 | +0.5% | 6.8 → 6.8 | 35.18 → 35.15 | -0.1% |
| `function_dispatch` | 16.83 → 16.59 | -1.4% | 6.8 → 6.7 | 16.92 → 16.70 | -1.3% |
| `assignment_loop` | 12.31 → 11.54 | -6.3% | 6.6 → 6.6 | 12.53 → 11.61 | -7.3% |
| `prefix_loop` | 13.71 → 13.18 | -3.9% | 6.8 → 6.6 | 13.75 → 13.31 | -3.2% |
| `prefix_read` | 50.40 → 24.92 | -50.6% | 6.7 → 6.7 | 51.02 → 25.09 | -50.8% |
| `read_wide` | 135.04 → 6.26 | -95.4% | 6.8 → 6.6 | 136.49 → 6.17 | -95.5% |
| `array_presence` | 54.82 → 3.45 | -93.7% | 7.0 → 6.7 | 55.00 → 3.47 | -93.7% |

### Static musl build

The [musl retest on CPU 6](performance/queries_musl_6_2026-12-20.json) covers 29 matched
commands. The sample below includes the main query paths and shell
controls. Each build uses the same static x86-64 musl target.

| Workload | Median ms | Change | Peak MiB |
|---|---:|---:|---:|
| `json_get_sum` | 313.55 → 23.24 | -92.6% | 336.5 → 20.8 |
| `ndjson_get_sum` | 186.75 → 20.65 | -88.9% | 5.6 → 5.4 |
| `ndjson_filtered_groups` | 189.39 → 27.50 | -85.5% | 5.6 → 5.4 |
| `json_tail_sum` | 167.87 → 13.46 | -92.0% | 173.9 → 14.4 |
| `json_window_sum` | 126.71 → 13.13 | -89.6% | 70.1 → 14.4 |
| `json_sort_shuffled_records` | 202.00 → 31.30 | -84.5% | 154.9 → 12.0 |
| `sort_shuffled_records` | 209.33 → 31.75 | -84.8% | 155.0 → 8.3 |
| `csv_sort_shuffled_records` | 147.75 → 30.93 | -79.1% | 89.8 → 8.3 |
| `ndjson_top_five` | 110.83 → 23.61 | -78.7% | 5.6 → 5.4 |
| `json_top_five` | 166.70 → 25.35 | -84.8% | 173.6 → 14.3 |
| `ndjson_stream_sum` | 10.56 → 8.64 | -18.2% | 5.0 → 5.3 |
| `json_stream_stdin` | 13.45 → 9.36 | -30.4% | 5.0 → 5.3 |
| `csv_sum` | 10.90 → 10.13 | -7.0% | 5.2 → 5.3 |
| `ndjson_float_sum` | 16.31 → 9.89 | -39.3% | 5.2 → 5.4 |
| `json_median` | 10.64 → 8.66 | -18.6% | 14.2 → 14.3 |
| `arithmetic_loop` | 25.16 → 25.29 | +0.5% | 4.6 → 4.9 |
| `function_dispatch` | 34.00 → 32.60 | -4.1% | 4.8 → 5.1 |
| `prefix_loop` | 26.91 → 24.72 | -8.1% | 4.8 → 5.1 |
| `prefix_read` | 64.16 → 38.35 | -40.2% | 4.8 → 5.1 |
| `read_wide` | 138.39 → 12.39 | -91.0% | 4.8 → 4.9 |
| `array_presence` | 191.38 → 4.66 | -97.6% | 4.8 → 4.9 |

## Large data checks

The [GNU log](performance/limits_gnu_2026-12-20.txt) and
[musl log](performance/limits_musl_2026-12-20.txt) contain single-run
peak RSS values for 65 checks per build. Each format has 1.1 million rows.
The large named input files exceed 64 MiB. For stdin the checks require
a clean rejection at the existing byte limit. The complete JSON document
uses a smaller two-field fixture. Each command runs with a 96 MiB virtual
address space cap, except the last row below, which runs under 64 MiB.
Address space and peak resident memory measure different things.

| Operation | GNU MiB | musl MiB |
|---|---:|---:|
| Sorted NDJSON column | 15.4 | 13.5 |
| Sorted streaming JSON column | 15.5 | 13.3 |
| Sorted CSV column | 15.0 | 13.3 |
| Sorted compact JSON column | 35.2 | 33.0 |
| Grouped median and four ranks | 43.6 | 41.8 |
| P0, median and P95 on last 1,048,577 NDJSON rows | 24.0 | 21.8 |

## Terminal editing

The [editor harness](../scripts/bench_editor.py) runs on CPU 20 with
fresh 80×32 PTYs, one warmup and 16 measurements per build and case.
For each edit it pastes the command, moves left 600 graphemes and right
100, inserts `X` and presses Enter. The first three inputs have 1,200
graphemes each. The scrolled input has 6,400. The completion case opens
a 1,000-file menu, advances 200 times and accepts `demo_200`. Each run
checks the literal `printf` output and command status.

Submission ends at the bracketed-paste disable marker. Prompt time
continues until the next enable marker, including command execution
and journal writes. Bytes cover the full exchange. PTY transmission and
process scheduling count toward these times. Terminal rendering runs
outside the test. The [default mode](performance/edits_default_2026-12-20.json) sends CR and
allows 20 ms for a possible LF.

| Input | Submit ms | Prompt ms | PTY bytes |
|---|---:|---:|---:|
| ascii | 31.78 → 22.50 | 37.60 → 28.60 | 11,257 → 11,257 |
| mixed | 59.89 → 22.83 | 67.08 → 27.20 | 20,879 → 20,879 |
| graphemes | 89.92 → 23.61 | 97.99 → 28.89 | 39,598 → 39,598 |
| scrolled | 336.31 → 26.84 | 347.08 → 33.19 | 9,134,432 → 88,439 |
| completion | 37.58 → 30.39 | 46.11 → 38.88 | 313,053 → 172,782 |

The [CR-only run](performance/edits_cr_2026-12-20.json) declares `JSH_TERMINAL_ENTER=cr`.
The [CRLF run](performance/edits_crlf_2026-12-20.json) declares `crlf` and sends both bytes.
The completion test includes two Enter presses. Time to the next prompt
can fluctuate with filesystem activity, especially on short inputs.

| Input | CR submit ms | CRLF submit ms |
|---|---:|---:|
| ascii | 11.21 → 2.87 | 10.28 → 2.44 |
| mixed | 39.80 → 3.08 | 39.79 → 2.86 |
| graphemes | 69.26 → 4.03 | 69.70 → 3.78 |
| scrolled | 321.24 → 6.48 | 334.87 → 6.68 |
| completion | 17.44 → 10.77 | 16.75 → 11.08 |

## Launch and script controls

The [startup harness](../scripts/bench_startup.py) times Python's process
launch and wait directly. A timed wait can add polling delays. The blocking
control has a deadline around the whole batch. P95 uses nearest rank.
Each method has six warmups per binary, followed by 1,000 measurements for
`true` and the short arithmetic script on [GNU CPU 6](performance/launch_gnu_2026-12-20.json)
and [musl CPU 4](performance/launch_musl_2026-12-20.json). The [file and argument runs](performance/launch_scripts_2026-12-20.json)
have 100 samples on CPU 6. Both file tests use 10,000 increments. The
argument test passes 8,192 arguments of 24 bytes each.

| Workload | Blocking median ms | Blocking P95 ms | Timed P95 ms |
|---|---:|---:|---:|
| GNU `simple` | 0.5258 → 0.4913 | 0.6005 → 0.5462 | 0.6040 → 0.5589 |
| GNU `short_script` | 0.5486 → 0.5092 | 0.6177 → 0.5649 | 0.6286 → 0.5757 |
| musl `simple` | 0.2731 → 0.2753 | 0.2917 → 0.2885 | 0.3669 → 0.3661 |
| musl `short_script` | 0.2975 → 0.2989 | 0.3261 → 0.3255 | 0.3864 → 0.3993 |
| GNU `check_file` | 1.9123 → 1.8339 | 1.9465 → 1.8722 | 2.0195 → 1.9132 |
| GNU `run_file` | 3.3171 → 3.2543 | 3.4059 → 3.3873 | 3.3873 → 3.3139 |
| GNU `arguments` | 1.5760 → 1.5388 | 1.6264 → 1.5879 | 2.8889 → 2.8429 |

## External reference commands

The [exact Bash and jq invocations](performance/queries_references_2026-12-20.json) ran on CPU 6
with one warmup and six timed samples. Bash 5.2.21 ran the same shell
loops. jq 1.7 ran queries producing the same bytes. The algorithms
differ. In particular, the jq top-five command slurps the input and
sorts the whole array. Only these commands, data and tool versions
were compared. Nushell was unavailable on this host.

| Workload | Tool | Tool ms | Candidate ms |
|---|---|---:|---:|
| `arithmetic_loop` | bash | 41.15 | 14.70 |
| `function_loop` | bash | 91.18 | 35.34 |
| `function_dispatch` | bash | 51.03 | 16.70 |
| `json_document_sum` | jq | 201.24 | 10.29 |
| `json_filtered_sum` | jq | 232.54 | 13.07 |
| `ndjson_filtered_sum` | jq | 189.85 | 13.13 |
| `ndjson_top_five` | jq | 409.26 | 17.40 |
| `grouped_summary` | jq | 1798.04 | 29.12 |
| `assignment_loop` | bash | 48.21 | 11.62 |
| `prefix_loop` | bash | 36.88 | 13.31 |
| `prefix_read` | bash | 41.92 | 25.39 |
| `read_wide` | bash | 17.07 | 6.14 |
| `array_presence` | bash | 5.57 | 3.53 |

## Correctness checks

- The all-feature Linux test suite passed 2,379 tests on GNU and on musl
  with eight ignored in each. The GNU build without default features
  passed 2,268 with four ignored. These suites overlap. The standalone
  Python research suite passed 238 tests.
- The separate Bash 5.2 corpus matched 1,266 of 1,269 scripts in this run.
  All 1,266 required cases matched. Two jsh syntax extensions differ by
  design, and the `SECONDS` check can vary with clock boundaries. Both
  release binaries passed the 26 strict checks and all 34,752 list-splitting
  comparisons. These are targeted checks of the supported shell subset.
- The systemd completion check passed separately. There were no visible
  running containers for the live Docker check. The remaining ignored
  unit tests serve as subprocess entry points for their parent tests.
- The [data checks](../scripts/check_value_pipelines.py) used seed 92173.
  GNU passed 23,000 randomized CLI invocations and musl passed 5,750.
  Each build also passed 16,500 group means, 350 mixed averages and
  medians, and 2,048 mixed sum and mean cases checked with rational
  arithmetic under ordinary and adjacent grouping.
- Formatting and Clippy passed on Rust 1.96.0 and 1.100.0. The minimal
  library was type-checked for Apple Silicon. All executable tests and
  performance measurements here were on Linux x86-64.

## Reproducing the measurements

Run from the project root on Linux with GNU time, Python 3.12 and
the Rust toolchain. The following commands use an isolated checkout
of the baseline. Use available CPU IDs on the local host.

```sh
base=724082b9914e4569d8c592ddbc0c7ade98cd25b3
scratch=$(mktemp -d)
mkdir "$scratch/base"
git archive "$base" | tar -x -C "$scratch/base"
(cd "$scratch/base" && cargo build --locked --release --all-features)
cargo build --locked --release --all-features
old="$scratch/base/target/release/jsh"
new="$PWD/target/release/jsh"
python3 scripts/check_value_pipelines.py --jsh "$new" --trials 200 --precision --large
cargo test --locked --all-features --no-fail-fast
cargo test --locked --no-default-features --no-fail-fast
cargo test --locked --all-features --test bash_differential_tests -- --include-ignored --nocapture
python3 scripts/bash_compat_gate.py --jsh "$new"
python3 scripts/check_list_splitting.py --jsh "$new"
```

To rerun the recorded list in its original order, use Bash and jq.
For the reference run select `queries_references_2026-12-20.json`,
add `--references`, and use one warmup and six samples.

```bash
sample=docs/performance/queries_gnu_4_2026-12-20.json
mapfile -t cases < <(jq -r '.cases | keys_unsorted[]' "$sample")
args=()
for name in "${cases[@]}"; do args+=(--case "$name"); done
for cpu in 4 6; do
  taskset -c "$cpu" python3 scripts/bench_value_pipelines.py \
    --baseline "$old" --baseline-ref "$base" --candidate "$new" \
    --rows 300000 --warmups 2 --samples 12 "${args[@]}" \
    --output "$scratch/queries-$cpu.json"
done
for mode in legacy cr crlf; do
  taskset -c 20 python3 scripts/bench_editor.py --baseline "$old" --candidate "$new" \
    --case ascii --case mixed --case graphemes --case scrolled --case completion \
    --enter "$mode" --samples 16 --output "$scratch/edits-$mode.json"
done
taskset -c 6 python3 scripts/bench_startup.py --binary baseline "$old" \
  --binary candidate "$new" --samples 1000 --case simple --case short_script \
  --output "$scratch/launch.json"
taskset -c 6 python3 scripts/bench_startup.py --binary baseline "$old" \
  --binary candidate "$new" --samples 100 --case check_file --case run_file \
  --case arguments --output "$scratch/scripts.json"
```

For the static comparison add `--target x86_64-unknown-linux-musl`
to both builds and the all-feature tests. Use the binaries under
`target/x86_64-unknown-linux-musl/release/`, the case list from
`queries_musl_6_2026-12-20.json`, CPU 6 for queries and CPU 4 for
launch. Use `--trials 50 --precision --large` for the musl data checks.
