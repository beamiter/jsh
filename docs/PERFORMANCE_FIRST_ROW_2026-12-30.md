# First-row queries, wide CSV and directory lookups · 2026-12-30

The first row can be inspected without building every record. For JSON
documents the reader still validates the entire array. For JSON Lines
the reader stops after the first row. In particular, an invalid second
row that previously failed a streaming `values` query can now be left
unread. Use `from-ndjson --strict events.ndjson | count` to check every row.

## Command timings

Median wall time in milliseconds, including startup, on CPU 3 of a
Linux x86-64 host with an AMD EPYC 9V74. After two warmups, the driver
rotated launch order for nine samples per binary and checked the output
digest on every invocation. The [raw comparison](performance/first-row-2026-12-30/final.json)
includes binary hashes, commands, child CPU times and individual samples.

| Workload | Jsh `caf93f6` | Jsh `91a7950` | Local reference |
|---|---:|---:|---:|
| JSON field names | 139.707 | 15.130 | 184.272 (jq 1.7) |
| NDJSON first row’s values | 154.885 | 5.936 | 5.772 (jq 1.7) |
| NDJSON values at maximum n | 212.704 | 33.965 | 225.616 (jq 1.7) |
| Directory stack lookup | 202.502 | 17.388 | 21.297 (Bash 5.2.37) |
| Rename one field | 436.429 | 320.867 | — |
| Reject alternating fields | 324.941 | 212.657 | — |
| Select three fields | 300.389 | 93.275 | — |
| Open JSON and take five rows, control | 15.428 | 18.833 | — |

The [separate Nu comparison](performance/first-row-2026-12-30/final-nu.json)
used the same fixtures and output digests. Compare within each run
because launch and scheduling costs varied. The sample size and workload
selection support conclusions about these specific commands only.

| Workload | Jsh `91a7950` | Nushell 0.118.0 |
|---|---:|---:|
| JSON field names | 16.199 | 125.467 |
| NDJSON first row’s values | 4.181 | 16.204 |
| NDJSON values at maximum n | 30.481 | 191.059 |

## Slower control

The [JSON prefix follow-up](PERFORMANCE_JSON_HEAD_2026-12-30.md) revisits
this result with the same binaries and measures the subsequent fix against
both versions. The measurements below describe the original run.

`open events.json | take 5 | to-json` was slower in the final build.
A 48-pair [repeat on CPU 3](performance/first-row-2026-12-30/controls.json)
went from 12.152 to 13.275 ms (+9.2%). A second 48-pair
[run on CPU 2](performance/first-row-2026-12-30/head-cpu2.json)
went from 14.997 to 16.989 ms (+13.3%). Both builds produced identical
output. The cause remains unresolved. This command still validates the
whole JSON document. The NDJSON first-row result on CPU 3 remained
close to jq in the original comparison, with jq ahead by 0.164 ms.

## Wide CSV follow-up

In an [earlier run](performance/first-row-2026-12-30/paired.json) on
`54cff12`, the `reject_wide` median rose from 322.451 to 354.302 ms.
A [second run](performance/first-row-2026-12-30/repeat.json) on CPU 2
also showed a higher median, from 309.623 to 325.836 ms. Both series
had large outliers. The [earlier Nu results](performance/first-row-2026-12-30/nu.json)
are retained separately.

That observation prompted a change to the CSV reader. Given an immediate
`select` or `reject` with predictable arguments, it now resolves field
positions once against the validated header. It parses the entire row,
including discarded fields, and constructs typed cells only for retained
columns. A [repeat on CPU 2](performance/first-row-2026-12-30/final-repeat.json)
used 16 pairs with a randomized, balanced launch order.

| Workload | Jsh `caf93f6`, ms | Jsh `91a7950`, ms |
|---|---:|---:|
| Reject alternating fields | 341.941 | 205.209 |
| Select three fields | 275.644 | 89.546 |

## Interactive search and compatibility

The [Ctrl-R panel](performance/first-row-2026-12-30/history-panel.tsv)
benchmark at `54cff12` over 10,000 commands includes ranking, caching and highlighting.
It checks all visible results after each keystroke, excluding terminal I/O.
Across 151 samples the mixed-language median went from **1,449 to 713 µs**.
The ASCII panel moved from 436 to 417 µs. The [isolated matcher](performance/first-row-2026-12-30/history-keys.tsv)
showed mixed ASCII results over 61 samples. The `gcmit` query rose from
2,021 to 2,126 µs while `deploy` fell from 2,388 to 1,975 µs. The Chinese
query fell from 21,714 to 8,917 µs.

The directory differential checks compared status, output, directory
state and the presence of diagnostics with Bash 5.2.37. The baseline
matched 667 of 1,233 cases and the candidate matched all 1,233. The
fixtures deliberately focus on directory operations and include many
variations of the same edge cases. They cannot establish an overall
Bash compatibility rate. The separate path lookup suite matched 1,120
cases. The value pipeline checker passed 4,008 randomized CLI checks
with seed 92173 plus its precision checks.

## What the commands measure

- `json_columns` reads an array of 100,000 objects and lists the first
  object's keys in insertion order. Jsh retains the document bytes, validates
  the entire array and decodes the selected row. Memory still scales with
  the file size.
- `ndjson_values` reads only the first JSON Lines record. All three commands
  request one record. This is primarily a launch and first-result test.
  Unread records, including malformed ones, do not affect the result.
- `ndjson_sorted_values` returns the cells of the row with the largest
  `n`. All commands read to EOF. Jsh uses a bounded sort, jq uses a
  single-pass maximum, and Nu runs `sort-by -r n | first`. Different query
  plans can produce different times. The fixtures increase monotonically
  and cover one schema. Separate tests cover equal keys and changing schemas.
- `dirs_index` includes 256 `pushd -n` calls and 3,000 `dirs +125` lookups.
  Jsh now indexes the stored stack directly. The output must be exactly
  3,000 lines containing `row131`.
- The wide benchmarks read and write 10,000 CSV rows with 128 input
  columns. They rename one key, drop alternating columns, or select
  three fields in a different order. All verify every cell and the header.
  `open_json_head` is a control that selects five rows of a validated array.

## Reproduce

Use the locked dependencies and default features at `caf93f6` and `91a7950`.
Both binaries used Rust 1.101.0 with `CARGO_PROFILE_RELEASE_LTO=off cargo
build --release --locked`. The repository default for release LTO is on.
Run the benchmark script from the revision containing this report.
Set `BASE` and `NEW` to the respective executables. The comparison tools
must be on PATH.

```bash
common=(--candidate "$NEW" --direct-wait --rows 100000 --samples 9 --warmups 2)
queries=(--case json_columns --case ndjson_values --case ndjson_sorted_values)
taskset -c 3 python3 scripts/bench_value_pipelines.py "${common[@]}" \
  --baseline "$BASE" --baseline-ref caf93f6 --references "${queries[@]}" \
  --case dirs_index --case rename_wide --case reject_wide --case select_wide --case open_json_head \
  --output final.json
taskset -c 3 python3 scripts/bench_value_pipelines.py "${common[@]}" \
  --nushell "${queries[@]}" --output final-nu.json
taskset -c 2 python3 scripts/bench_value_pipelines.py --baseline "$BASE" --baseline-ref caf93f6 \
  --candidate "$NEW" --rows 100000 --samples 16 --warmups 2 --order-seed 92173 \
  --direct-wait --case reject_wide --case select_wide --output final-repeat.json
head_args=(--baseline "$BASE" --candidate "$NEW" --baseline-ref caf93f6 --rows 100000
           --samples 48 --warmups 4 --order-seed 92173 --direct-wait --case open_json_head)
taskset -c 3 python3 scripts/bench_value_pipelines.py "${head_args[@]}" --case ndjson_values --output controls.json
taskset -c 2 python3 scripts/bench_value_pipelines.py "${head_args[@]}" --output head-cpu2.json
taskset -c 3 python3 scripts/bench_history_search.py --samples 151 --panel caf93f6 54cff12
taskset -c 3 python3 scripts/bench_history_search.py --samples 61 caf93f6 54cff12
python3 scripts/check_directories.py --jsh "$NEW"
python3 scripts/check_value_pipelines.py --jsh "$NEW" --trials 24 --precision
```

The direct launcher records child CPU time and scheduling counters alongside
wall time. It does not measure peak RSS. To check that first-row inspection
can operate within a fixed address space on Linux, run these in a subshell.

```bash
(
  ulimit -v 65536 || exit 1
  "$NEW" --norc -c 'range 1..10000000 | wrap n | columns | to-json'
  "$NEW" --norc -c 'range 1..10000000 | wrap n | values | to-json'
)
```
