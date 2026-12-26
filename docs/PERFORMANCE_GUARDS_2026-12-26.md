# Shell conditions, nested JSON and Tab filtering · 2026-12-26

We compared `bb54a27` with `9a941a2`, the last change to the executable
in this series. Both binaries used Rust 1.101.0 on Linux x86-64 and
`cargo build --release --all-features --locked`.

On 300,000 elements, counting nested objects took 69–72% less time
and counting mixed types took 66–69% less. With 2,048 extra variables,
a standalone integer test took 17–22% less time. Filtering a large
completion menu also improved. Both history workloads took longer to
submit, and the short arithmetic script showed a small slowdown.

The tables show median milliseconds, baseline → candidate. A negative
change means less time. The script and data harnesses launched each pair
in random order, balanced over four pairs, with blocking waits. Both
binaries ran from the same directory for these measurements. Wall time
includes Python process launch and waiting for exit. Child CPU time
includes user and system time. The host also ran regression suites, so
small differences may reflect scheduling. These measurements describe
the supplied workloads and do not establish tail latency.

## Starting a process

Each round measured 192 pairs per workload. All commands used `--norc`.
The harness checked status, stdout and stderr on every run.

| Workload | Round 1, ms | Change | Round 2, ms | Change |
|---|---:|---:|---:|---:|
| `simple` | 2.146 → 2.143 | -0.1% | 2.291 → 2.282 | -0.4% |
| `short_script` | 2.377 → 2.433 | +2.3% | 2.474 → 2.506 | +1.3% |
| `predicate` | 2.151 → 2.020 | -6.1% | 2.493 → 2.276 | -8.7% |
| `file_predicate` | 2.223 → 2.120 | -4.6% | 2.482 → 2.294 | -7.6% |
| `env_predicate` | 4.198 → 3.287 | -21.7% | 5.543 → 4.584 | -17.3% |
| `env_script` | 4.203 → 4.146 | -1.4% | 5.530 → 5.378 | -2.8% |

- `predicate` checks `[ "$1" -ge 21 ]` with 42. `file_predicate` runs
  `test -s "$1"` on an existing nonempty file. Both can skip importing
  shell variables. Tests of variables, options and references use shell state.
- `env_predicate` repeats the integer test with 2,048 extra variables.
  `env_script` actually reads the first and last variables. For full
  initialization the shell now records two bits per name in a fixed 4 KiB
  table. A possible match still requires a lookup in the process environment.
- `simple` runs `true`. `short_script` assigns 21, doubles it and checks
  the result. These two controls were slower in the [previous comparison](PERFORMANCE_EXECUTION_2026-12-26.md).

An additional 256 pairs per workload compared the builds. Another
256 pairs ran the candidate under both labels.

| Workload | Comparison, ms | Change | Same binary, ms | Change |
|---|---:|---:|---:|---:|
| `simple` | 1.878 → 1.872 | -0.3% | 1.717 → 1.734 | +1.0% |
| `short_script` | 1.917 → 1.930 | +0.7% | 1.875 → 1.859 | -0.9% |

The standalone integer and file predicates were faster in both rounds.
The short arithmetic script took 0.013–0.056 ms longer across the three
comparisons. The same-binary control moved by 0.016 ms in the opposite
direction. We found no consistent gain for general script startup.

## Repeated operations

Each row contains 48 pairs. The condition loop checks 10,000 integers.
The source loop reads a script 500 times with 1,024 parameters in scope.
The last case reads 40,960 characters from a regular file, including
newlines and multibyte characters, and checks the following line.

| Workload | Wall, ms | Change | Child CPU, ms | Change |
|---|---:|---:|---:|---:|
| `predicate_loop` | 10.407 → 10.169 | -2.3% | 10.175 → 9.966 | -2.0% |
| `source_args` | 4.650 → 4.521 | -2.8% | 4.357 → 4.207 | -3.5% |
| `read_counted` | 3.694 → 2.648 | -28.3% | 3.144 → 2.384 | -24.2% |

## Streamed data

Each round measured 32 pairs after two warmups per binary, using
300,000 rows for each data case. The harness checked the output digest
after every run. The two loop controls perform 50,000 string assignments
or arithmetic additions in a single process.

| Workload | Round 1, ms | Change | Round 2, ms | Change |
|---|---:|---:|---:|---:|
| `json_stream_nested_count` | 46.630 → 14.255 | -69.4% | 54.139 → 14.928 | -72.4% |
| `json_stream_mixed_count` | 36.891 → 11.483 | -68.9% | 29.398 → 10.016 | -65.9% |
| `json_stream_count` | 5.659 → 5.791 | +2.3% | 4.102 → 4.032 | -1.7% |
| `json_stream_escaped_count` | 61.025 → 60.630 | -0.6% | 54.770 → 54.983 | +0.4% |
| `json_stream_alternating_sum` | 11.803 → 12.171 | +3.1% | 8.505 → 8.363 | -1.7% |
| `json_stream_stdin` | 7.144 → 7.173 | +0.4% | 11.738 → 10.460 | -10.9% |
| `ndjson_dynamic_sum` | 9.154 → 8.874 | -3.1% | 13.668 → 11.794 | -13.7% |
| `assignment_loop` | 37.905 → 36.846 | -2.8% | 44.995 → 52.522 | +16.7% |
| `arithmetic_loop` | 42.069 → 38.105 | -9.4% | 44.504 → 43.816 | -1.5% |

The nested case alternates records containing arrays and objects. The
mixed case alternates an array of six different values with a number.
Counting checks all members and their separators without building
intermediate rows. The scanner handles up to eight nested containers per
member. Escapes, deeper nesting, split values and the last member use
the regular parser. The escaped case deliberately exercises that path.

The assignment loop's wall time changed direction between rounds.
In the second round it rose 16.7% while median child CPU time fell 6.8%.
We repeated the two loops and four stream controls with 64 more pairs.

| Workload | Wall, ms | Change | Child CPU, ms | Change |
|---|---:|---:|---:|---:|
| `assignment_loop` | 24.428 → 22.639 | -7.3% | 24.229 → 22.230 | -8.3% |
| `arithmetic_loop` | 28.261 → 26.621 | -5.8% | 27.941 → 26.404 | -5.5% |
| `json_stream_count` | 4.059 → 4.096 | +0.9% | 3.897 → 3.931 | +0.9% |
| `json_stream_stdin` | 5.321 → 5.482 | +3.0% | 5.124 → 5.303 | +3.5% |
| `json_stream_alternating_sum` | 8.322 → 8.392 | +0.8% | 8.147 → 8.088 | -0.7% |
| `ndjson_dynamic_sum` | 7.108 → 7.064 | -0.6% | 6.941 → 6.852 | -1.3% |

Both loops were faster in this follow-up. The ordinary count and
alternating sum moved by less than 1%. Summing the JSON stream from
stdin took 3.0% longer, with 3.5% more child CPU time. The large
reductions in count time apply to nested and mixed inputs.

## Terminal editing

For each case we alternated 32 pairs of fresh 80×32 pseudo-terminals.
The first interval ends when the editor submits the command. The second
starts at the same key and includes execution and the next prompt.
The harness checks the printed line and command status. The filter case
also checks every displayed match count across 40 cycles of narrowing
and restoring the 4,096-file list.

| Workload | To submit, ms | Change | To next prompt, ms | Change |
|---|---:|---:|---:|---:|
| `completion-filter` | 14.596 → 10.273 | -29.6% | 24.804 → 21.270 | -14.2% |
| `history-arguments` | 0.601 → 0.802 | +33.4% | 6.018 → 5.611 | -6.8% |
| `history` | 1.776 → 1.836 | +3.4% | 7.603 → 7.847 | +3.2% |
| `completion` | 7.076 → 6.830 | -3.5% | 12.662 → 12.378 | -2.2% |

The history argument test took 0.201 ms longer to submit in this batch.
We repeated both history cases with 96 additional pairs each.

| Workload | To submit, ms | Change | To next prompt, ms | Change |
|---|---:|---:|---:|---:|
| `history-arguments` | 0.831 → 0.869 | +4.6% | 6.466 → 7.075 | +9.4% |
| `history` | 2.485 → 2.583 | +3.9% | 8.053 → 8.303 | +3.1% |

The history argument gap narrowed to 0.038 ms at submission, and
Ctrl-R took an extra 0.098 ms. Time to the next prompt was higher
for both in this follow-up. Only the large filtering workload showed
a substantial improvement at both milestones in the main batch.

## Correctness checks

- The 60-case Bash gate passed. In the optional 1,269-probe corpus,
  1,267 matched Bash. The two differences are jsh's typed `let` and JSON
  literals. The host lacked the external command `last`, so the probe
  path included Debian's `last` from util-linux 2.38.1.
- The [source lookup comparison](../scripts/check_source_path.py)
  matched Bash 5.2.37 on all 1,120 cases, up from 624 on the baseline.
  It compares output, status and the presence of diagnostics.
- The [literal startup check](../scripts/check_literal_startup.py) found
  no differences in 4,113 cases, including 783 predicate cases. The
  [stream startup check](../scripts/check_stream_startup.py) matched
  both the baseline and the full shell on 569 cases.
- The [precision and large-input checks](../scripts/check_value_pipelines.py)
  passed with 1.1 million rows per format under a 96 MiB limit and a
  1,048,577-row rank window under 64 MiB. The [array regression tests](../tests/stream_array_regressions.rs)
  cover mixed values, split input and malformed nested members.
- Additional option and descriptor probes found two existing differences.
  `read --help` prints jsh's own help. For a directory descriptor,
  `mapfile` and `readarray` report a read error where Bash 5.2 treats
  it as EOF.

## Reproduction

Use the scripts from this revision. Set `old` and `new` to the two
absolute executable paths. Adapt the CPU numbers to the host.

```sh
for seed in 12631 12632; do
    taskset -c 2 python3 scripts/bench_startup.py --binary baseline "$old" --binary candidate "$new" \
        --method blocking --samples 192 --order-seed "$seed" --case simple --case short_script \
        --case predicate --case file_predicate --case env_predicate --case env_script \
        --output "startup-$seed.json"
    taskset -c 2 python3 scripts/bench_value_pipelines.py --baseline "$old" --candidate "$new" \
        --baseline-ref bb54a27 --order-seed "$seed" --direct-wait --rows 300000 --samples 32 --warmups 2 \
        --case json_stream_nested_count --case json_stream_mixed_count --case json_stream_count \
        --case json_stream_escaped_count --case json_stream_alternating_sum --case json_stream_stdin \
        --case ndjson_dynamic_sum --case assignment_loop --case arithmetic_loop --output "data-$seed.json"
done
taskset -c 2 python3 scripts/bench_startup.py --binary baseline "$old" --binary candidate "$new" \
    --method blocking --samples 48 --case predicate_loop --case source_args --case read_counted \
    --order-seed 12633 --output loops.json
taskset -c 2 python3 scripts/bench_startup.py --binary baseline "$old" --binary candidate "$new" \
    --method blocking --samples 256 --case simple --case short_script --order-seed 12634 --output control.json
taskset -c 2 python3 scripts/bench_startup.py --binary baseline "$new" --binary candidate "$new" \
    --method blocking --samples 256 --case simple --case short_script --order-seed 12635 --output same.json
taskset -c 2 python3 scripts/bench_value_pipelines.py --baseline "$old" --candidate "$new" \
    --baseline-ref bb54a27 --order-seed 12636 --direct-wait --rows 300000 --samples 64 --warmups 2 \
    --case assignment_loop --case arithmetic_loop --case json_stream_count --case json_stream_stdin \
    --case json_stream_alternating_sum --case ndjson_dynamic_sum --output followup.json
taskset -c 3 python3 scripts/bench_editor.py --baseline "$old" --candidate "$new" --samples 32 --enter cr \
    --case completion-filter --case history-arguments --case history --case completion --output editor.json
taskset -c 3 python3 scripts/bench_editor.py --baseline "$old" --candidate "$new" --samples 96 --enter cr \
    --case history-arguments --case history --output history.json
```

The raw files contain binary SHA-256 digests and individual measurements.

[startup-12631](performance/guards_startup_12631_2026-12-26.json) •
[startup-12632](performance/guards_startup_12632_2026-12-26.json) •
[data-12631](performance/guards_data_12631_2026-12-26.json) •
[data-12632](performance/guards_data_12632_2026-12-26.json) •
[control](performance/guards_control_2026-12-26.json) •
[same](performance/guards_same_2026-12-26.json) •
[loops](performance/guards_loops_2026-12-26.json) •
[editor](performance/guards_editor_2026-12-26.json) •
[followup](performance/guards_followup_2026-12-26.json) •
[history](performance/guards_history_2026-12-26.json)
