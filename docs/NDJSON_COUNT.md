# Checking NDJSON file counts

Run these commands from the repository root on Linux. Build both revisions
with `cargo build --release --locked --all-features`. Set `BASELINE` to the
path of the earlier `jsh` binary from revision `e71ccb9` and `CPU` to an
available logical CPU. The examples use `target/release/jsh` for the new build.

## Check mixed input and error recovery

```sh
python3 scripts/check_ndjson_filters.py --jsh target/release/jsh \
  --baseline "$BASELINE" --large-count
```

The [correctness checks](../scripts/check_ndjson_filters.py) compare exit
status, stdout and stderr with the baseline. Omit `--baseline "$BASELINE"`
to check the expected results with one binary. The optional `--large-count`
adds five checks on a named file with one million physical lines, including
blank lines, scalars, arrays, escaped keys and a final record without LF.

| Input | `count` | `where p -ge 500 \| count` |
|---|---:|---:|
| Valid records and 2,000 blank lines | 998,000 | 492,000 |
| Two damaged records, permissive mode | 997,998 | 491,998 |

Strict counting must report the first malformed record on physical line
749,787 and produce no partial count. A [Rust regression test](../tests/json_reduction_tests.rs)
also splits a CRLF pair across a 64 KiB buffer boundary.

## Time a million valid records

The [benchmark](../scripts/bench_value_pipelines.py) generates a separate
file of compact objects like `{"n":0,"v":true,"tag":"text"}`, with `n`
running from 0 through 999,999. It runs
`from-ndjson --strict events.ndjson | count` and verifies the output
`1000000` followed by LF on every invocation.

```sh
report=$(mktemp)
taskset -c "$CPU" python3 scripts/bench_value_pipelines.py \
  --baseline "$BASELINE" --baseline-ref e71ccb9 --candidate target/release/jsh \
  --case ndjson_file_count --rows 1000000 --warmups 4 --samples 144 \
  --direct-wait --order-seed 84421 --output "$report"
python3 - "$report" <<'PY'
import json, sys
with open(sys.argv[1]) as source:
    case = json.load(source)["cases"]["ndjson_file_count"]
for build in ("baseline", "candidate"):
    print(build, case[build]["median_ms"], "ms wall,", case[build]["median_cpu_ms"], "ms CPU")
PY
```

Each build gets four warmups and 144 measured launches. The seed balances
which build runs first in each group of four pairs. Both medians include
shell startup. CPU time includes user and system time. The JSON report
retains individual samples, launch order and binary hashes.
