# Script execution, JSON arrays and history search · 2026-12-26

We compared `ec72892` and `1767b27` on Linux x86-64 with Rust 1.101.0
and `cargo build --release --locked --all-features`. The tables show
baseline → candidate median wall time in milliseconds. The two main script and
data rounds used 32 pairs per case with launch order balanced in blocks of four.
The harnesses check the result of every invocation. Jobs shared a cloud
host with the regression suites. Treat small changes and differences
between rounds with caution. The sample sizes support comparisons of
medians only.

Repeated option scans and file sourcing took 86–88% less time in
these workloads. Summing integers from a streamed array on stdin took
70–74% less time. The follow-ups also found slower startup for small
scripts and slower counts on arrays of nested objects.

## Shell scripts

| Workload | Round 1, ms | Change | Round 2, ms | Change |
|---|---:|---:|---:|---:|
| `getopts` | 41.237 → 4.963 | -88.0% | 39.349 → 4.796 | -87.8% |
| `read_counted` | 24.680 → 3.548 | -85.6% | 20.923 → 3.416 | -83.7% |
| `source_args` | 48.251 → 6.942 | -85.6% | 36.292 → 4.690 | -87.1% |
| `eval_dispatch` | 34.820 → 23.264 | -33.2% | 20.377 → 12.739 | -37.5% |
| `simple` | 2.203 → 2.251 | +2.2% | 1.830 → 1.936 | +5.8% |
| `short_script` | 2.650 → 2.775 | +4.7% | 1.921 → 1.977 | +2.9% |

- `getopts` consumes 1,024 options one at a time. Each call borrows the
  active argument list. The check verifies both the count and final OPTIND.
- `read_counted` reads 40,960 characters including newlines and UTF-8
  characters from a regular file, then checks the next line. Pipes,
  shared offsets and timed reads retain the unbuffered path.
- `source_args` loads a two-line file 500 times with 1,024 positional
  parameters. Each invocation reads the file again. With no explicit
  arguments, the file sees the caller's list directly.
- `eval_dispatch` executes a case statement 9,000 times. The parser can
  share immutable syntax trees for inputs up to 4,096 bytes. Variables,
  arithmetic and redirects still resolve at execution time.
- `simple` and `short_script` check one-command startup and an arithmetic
  script without repeated evaluation.

The startup follow-up used 256 pairs per case. The first set compares
the two builds. The control set runs the candidate under both labels.

| Workload | Comparison, ms | Change | Same binary, ms | Change |
|---|---:|---:|---:|---:|
| `simple` | 1.778 → 1.846 | +3.8% | 2.381 → 2.361 | -0.8% |
| `short_script` | 2.403 → 2.581 | +7.4% | 3.002 → 2.889 | -3.8% |

The comparison added 0.068 ms for `simple` and 0.178 ms for
`short_script` at the median. Both were slower in the two main rounds
as well. The same-binary control moved in the opposite direction.

## Streamed arrays

| Workload | Round 1, ms | Change | Round 2, ms | Change |
|---|---:|---:|---:|---:|
| `json_stream_stdin` | 29.651 → 7.689 | -74.1% | 17.838 → 5.259 | -70.5% |
| `json_stream_count` | 24.308 → 5.678 | -76.6% | 14.096 → 4.245 | -69.9% |
| `json_stream_cross_sum` | 28.095 → 13.761 | -51.0% | 18.793 → 9.829 | -47.7% |
| `json_stream_spaced_sum` | 28.127 → 14.655 | -47.9% | 18.999 → 9.680 | -49.0% |
| `json_stream_filtered_sum` | 35.620 → 34.264 | -3.8% | 23.246 → 21.502 | -7.5% |
| `json_stream_text_count` | 21.404 → 21.834 | +2.0% | 14.458 → 14.493 | +0.2% |
| `json_stream_nested_count` | 70.799 → 71.566 | +1.1% | 37.377 → 41.295 | +10.5% |
| `json_stream_alternating_sum` | 27.456 → 11.334 | -58.7% | 20.880 → 8.271 | -60.4% |
| `json_stream_quoted_sum` | 33.463 → 32.532 | -2.8% | 20.963 → 20.237 | -3.5% |
| `ndjson_dynamic_sum` | 8.648 → 9.101 | +5.2% | 6.640 → 6.811 | +2.6% |
| `ndjson_cross_sum` | 14.988 → 14.159 | -5.5% | 10.294 → 10.095 | -1.9% |

Each JSON array contains 300,000 members except `json_stream_text_count`.
That case projects 80,000 strings with 384 leading zeroes and counts
the cells. Parsing those strings as numbers would add work without
changing the answer.

The scanner folds runs of short objects directly from a buffer when
the requested fields, ignored values and separators validate. The
last member, split records and mismatched layouts use ordinary array
framing. The cross-field cases filter on `status` and sum `ms`.
The nested and quoted-number cases exercise the ordinary reader.
The alternating-key case tests two different key orders. Looking ahead
for a repeat of the first shape after one intervening valid object
allows the two scanner slots to handle alternating records without
advancing the input cursor. The two NDJSON controls use the same
underlying scanner with line delimiters.

Two further runs used 48 pairs each to check alternating layouts,
nested input, quoted values and the two filter and dynamic-field controls.

| Workload | Follow-up 1, ms | Change | Follow-up 2, ms | Change |
|---|---:|---:|---:|---:|
| `json_stream_nested_count` | 77.707 → 85.822 | +10.4% | 36.525 → 40.340 | +10.4% |
| `json_stream_quoted_sum` | 22.184 → 27.818 | +25.4% | 20.523 → 19.396 | -5.5% |
| `json_stream_alternating_sum` | 20.131 → 7.947 | -60.5% | 20.155 → 7.999 | -60.3% |
| `ndjson_dynamic_sum` | 6.554 → 6.747 | +2.9% | 6.484 → 6.669 | +2.9% |
| `json_stream_filtered_sum` | 22.275 → 21.203 | -4.8% | 22.559 → 20.892 | -7.4% |

Alternating layouts improved by about 60% across all four runs.
Nested-object counts took 10.4% longer in both follow-ups, and the
dynamic NDJSON sum took 2.9% longer. The quoted-number result varied
widely. In follow-up 1, median child CPU time went from 22.014 to
22.909 ms while wall time rose 25.4%. Follow-up 2 showed a decrease
in both measurements.

## Interactive editing

| Workload | To submission, ms | Change | To next prompt, ms | Change |
|---|---:|---:|---:|---:|
| `history-arguments` | 1.090 → 0.939 | -13.9% | 9.064 → 7.874 | -13.1% |
| `history` | 4.268 → 2.647 | -38.0% | 11.542 → 9.900 | -14.2% |
| `completion` | 31.471 → 8.665 | -72.5% | 42.447 → 19.794 | -53.4% |

Each case ran 32 pairs in fresh 80 × 32 pseudo-terminals, alternating
which build ran first. Submission ends when the shell disables
bracketed paste. The next prompt includes execution and history writes.
Ctrl-R searches 10,000 entries for `clippy8412`. The completion case
opens a 1,000-file menu and moves the selection 200 times. The history
argument case uses two Tabs to complete a quoted argument. While the
search panel is open, each ASCII candidate retains its match score
and byte offset to resume the scan. On a 64-bit build the extra state
for 10,000 candidates takes about 156 KiB. Unicode commands use full
lowercase conversion so context-sensitive characters keep their scores.

In separate traces of the same input sequences, the bytes shown from
the start of bracketed paste through the edit matched exactly. Writes
to stdout dropped from 99 to 26 during history search and from 3,825
to 408 during menu navigation.

## Reproduction

Set `old` and `new` to the absolute paths of the two release builds.
Run these commands from the candidate checkout.

```sh
for seed in 12626 12627; do
    taskset -c 2 python3 scripts/bench_startup.py --binary baseline "$old" --binary candidate "$new" \
        --method blocking --order-seed "$seed" --samples 32 \
        --case getopts --case read_counted --case source_args --case eval_dispatch \
        --case simple --case short_script --output "startup-$seed.json"
    taskset -c 2 python3 scripts/bench_value_pipelines.py --baseline "$old" --candidate "$new" \
        --baseline-ref ec72892 --order-seed "$seed" --direct-wait --rows 300000 --samples 32 --warmups 2 \
        --case json_stream_stdin --case json_stream_count --case json_stream_cross_sum \
        --case json_stream_spaced_sum --case json_stream_filtered_sum --case json_stream_text_count \
        --case json_stream_nested_count --case json_stream_alternating_sum --case json_stream_quoted_sum \
        --case ndjson_dynamic_sum --case ndjson_cross_sum --output "data-$seed.json"
done
for kind in comparison control; do
    base="$old"
    if [ "$kind" = control ]; then base="$new"; fi
    taskset -c 2 python3 scripts/bench_startup.py --binary baseline "$base" --binary candidate "$new" \
        --method blocking --order-seed 12628 --samples 256 --case simple --case short_script \
        --output "$kind.json"
done
for seed in 12629 12630; do
    taskset -c 2 python3 scripts/bench_value_pipelines.py --baseline "$old" --candidate "$new" \
        --baseline-ref ec72892 --order-seed "$seed" --direct-wait --rows 300000 --samples 48 --warmups 2 \
        --case json_stream_nested_count --case json_stream_quoted_sum --case json_stream_alternating_sum \
        --case ndjson_dynamic_sum --case json_stream_filtered_sum --output "data-$seed.json"
done
taskset -c 3 python3 scripts/bench_editor.py \
    --baseline "$old" --candidate "$new" --samples 32 --enter cr \
    --case history-arguments --case history --case completion --output editor.json
```

The raw reports include binary SHA-256 hashes and individual timings.
See [scripts 1](performance/execution_startup_12626_2026-12-26.json),
[scripts 2](performance/execution_startup_12627_2026-12-26.json),
[arrays 1](performance/execution_data_12626_2026-12-26.json),
[arrays 2](performance/execution_data_12627_2026-12-26.json),
[terminal](performance/execution_editor_2026-12-26.json),
[startup comparison](performance/execution_comparison_2026-12-26.json),
[same-binary control](performance/execution_control_2026-12-26.json),
[array follow-up 1](performance/execution_data_12629_2026-12-26.json)
and [array follow-up 2](performance/execution_data_12630_2026-12-26.json).
