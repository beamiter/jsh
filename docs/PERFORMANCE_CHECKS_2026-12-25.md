# Script checks, bounded reads and Tab completion · 2026-12-25

Two rounds compared `4daac10` with `10c772d` on Linux x86-64, using
Rust 1.101.0 and `cargo build --release --locked --all-features` in
separate worktrees. Each arrow shows the old and new medians. Changes
use the medians stored by each harness before table formatting. This was a
shared cloud machine with other tests running. Compare the builds
within each round. These samples do not establish changes in P99.

## Syntax checks and execution

The checker still reads the entire input and follows the execution
grammar. It releases completed commands even inside a function, while
execution keeps its syntax tree. Both modes track lexer errors through
the end of input. The first and third cases use the same 10,000
arithmetic updates. The second checks 10,000 pipelines with `&&` and
`||` inside one function.

| Workload | First round, ms | Change | Second round, ms | Change |
|---|---:|---:|---:|---:|
| `check_file` | 5.774 → 3.624 | -37.2% | 5.108 → 3.252 | -36.3% |
| `check_function` | 43.816 → 20.115 | -54.1% | 35.168 → 14.884 | -57.7% |
| `run_file` | 10.722 → 10.752 | +0.3% | 8.238 → 8.694 | +5.5% |
| `simple` | 2.452 → 2.455 | +0.1% | 2.204 → 2.181 | -1.0% |
| `short_script` | 2.701 → 2.716 | +0.6% | 2.507 → 2.505 | -0.1% |

Peak resident memory was measured separately with GNU time 1.9,
using 24 pairs per case in each round after a warmup pair.

| Workload | First round, KiB | Change | Second round, KiB | Change |
|---|---:|---:|---:|---:|
| `check_file` | 5,872 → 3,400 | -42.1% | 5,872 → 3,400 | -42.1% |
| `check_function` | 35,312 → 3,696 | -89.5% | 35,312 → 3,664 | -89.6% |
| `run_file` | 7,752 → 7,920 | +2.2% | 7,628 → 7,984 | +4.7% |

Execution of the arithmetic script used 168–356 KiB more peak memory
at the median. Its 5.5% slowdown in the second round did not repeat
at that size. An additional 256 pairs on CPU 4 gave 6.4965 → 6.5160 ms
(+0.3%). With the candidate on both sides, 256 control pairs gave
6.4478 → 6.4084 ms (−0.6%). These runs used order seed 9136.

## NDJSON and mapfile

All inputs have 300,000 rows. The filtered sums test `status` and add
`ms`. A matching integer layout can validate the record and its line
ending together. Changes in layout, unsupported types and malformed
records still go through normal framing and diagnostics.

The counted read skips one row and loads 299,998. The skip case skips
299,998 rows and loads one. Both commands then use `read` to verify
the last row is still available. The final two cases read the entire
file, with minimal output and full output respectively.

| Workload | First round, ms | Change | Second round, ms | Change |
|---|---:|---:|---:|---:|
| `ndjson_file_count` | 17.109 → 5.326 | -68.9% | 14.068 → 5.003 | -64.4% |
| `ndjson_cross_sum` | 20.694 → 14.406 | -30.4% | 18.676 → 12.408 | -33.6% |
| `ndjson_spaced_sum` | 21.985 → 15.314 | -30.3% | 19.204 → 13.085 | -31.9% |
| `ndjson_dynamic_sum` | 8.719 → 8.630 | -1.0% | 7.948 → 7.854 | -1.2% |
| `mapfile_counted` | 17.711 → 9.242 | -47.8% | 14.669 → 8.389 | -42.8% |
| `mapfile_skip` | 7.630 → 3.769 | -50.6% | 6.383 → 3.165 | -50.4% |
| `mapfile_load` | 9.446 → 9.349 | -1.0% | 9.070 → 9.073 | +0.0% |
| `mapfile_lines` | 10.686 → 10.509 | -1.7% | 9.610 → 9.343 | -2.8% |

## Tab completion

Each round used 32 pairs of fresh terminals. The first three rows
measure time from input through submission. The last includes command
execution and the next prompt. Completing a quoted argument against
10,000 entries took less time to submit in all 64 pairs. The editor
uses its active history and stops once it has enough candidates.
The Ctrl-R and 1,000-file menu controls showed no consistent speedup.

| Workload | First round, ms | Change | Second round, ms | Change |
|---|---:|---:|---:|---:|
| `history-arguments` | 28.676 → 1.641 | -94.3% | 15.869 → 1.089 | -93.1% |
| `history` | 6.956 → 7.601 | +9.3% | 4.198 → 4.199 | +0.0% |
| `completion` | 37.298 → 32.593 | -12.6% | 28.767 → 29.281 | +1.8% |
| History arguments to prompt | 46.079 → 20.559 | -55.4% | 27.034 → 11.562 | -57.2% |

## Reproduction

Set `old` and `new` to absolute binary paths. Run these commands from
the new checkout. Each timed startup and data case used 64 pairs,
balancing which build ran first in groups of four. The terminal test
alternates the first build. The harnesses check output and status.

```sh
for seed in 12525 12526; do
  taskset -c 2 python3 scripts/bench_startup.py \
    --binary baseline "$old" --binary candidate "$new" \
    --method blocking --samples 64 --order-seed "$seed" \
    --case check_file --case check_function --case run_file \
    --case simple --case short_script --output "startup-$seed.json"
  taskset -c 2 python3 scripts/bench_value_pipelines.py \
    --baseline "$old" --candidate "$new" --baseline-ref 4daac10 \
    --direct-wait --order-seed "$seed" --rows 300000 --samples 64 --warmups 2 \
    --case ndjson_file_count --case ndjson_cross_sum --case ndjson_spaced_sum \
    --case ndjson_dynamic_sum --case mapfile_counted --case mapfile_skip \
    --case mapfile_load --case mapfile_lines --output "data-$seed.json"
  taskset -c 3 python3 scripts/bench_editor.py \
    --baseline "$old" --candidate "$new" --samples 32 --enter cr \
    --case history-arguments --case history --case completion \
    --output "editor-$seed.json"
done
```

For peak memory, generate each script with `bench_startup.invocation`
and run `/usr/bin/time -f %M -o peak "$binary" --norc "$@"` in the
fixture directory using the returned arguments, null stdin and
`bench_value_pipelines.environment`. Both memory rounds use CPU 2 and
`paired_first(12525, case, 24)`. Check status, stdout and stderr before
reading `peak`.

| Raw samples and binary hashes | First | Second |
|---|---|---|
| Startup | [Round 1](performance/checks_startup_1_2026-12-25.json) | [Round 2](performance/checks_startup_2_2026-12-25.json) |
| Peak memory | [Round 1](performance/checks_memory_1_2026-12-25.json) | [Round 2](performance/checks_memory_2_2026-12-25.json) |
| Data | [Round 1](performance/checks_data_1_2026-12-25.json) | [Round 2](performance/checks_data_2_2026-12-25.json) |
| Terminal | [Round 1](performance/checks_editor_1_2026-12-25.json) | [Round 2](performance/checks_editor_2_2026-12-25.json) |
| Additional arithmetic runs | [Comparison](performance/checks_run_comparison_2026-12-25.json) | [Same binary](performance/checks_run_control_2026-12-25.json) |
