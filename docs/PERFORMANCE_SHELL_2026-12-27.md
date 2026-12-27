# File queries, parameter expansion and directory completion · 2026-12-27

> **Follow-up.** This report measures the intermediate build through
> `1292c39`. The direct NDJSON slowdown below prompted a change in
> `2070bec` to batch matching integer records and keep the single-field
> decoder for other values. To compare a later build, rerun
> `ndjson_filtered_sum` and the `ndjson_filter_file`, `ndjson_filter_nested`,
> `ndjson_filter_escape`, `ndjson_filter_exponent` and `ndjson_filter_string`
> cases with the same row count and seed.

On 200,000 records, `open events.json | where n -gt 66666 | get n | math sum`
took **15.5–16.6 ms** across two runs, down from **169–187 ms** on `1045f7f`.
Median peak resident memory fell from 124 MiB to about 12 MiB. The result
is specific to this file shape and query. The existing explicit readers
were already much faster than the original `open`.

The candidate contains the code through `1292c39`. Both builds used the
locked dependencies and all features. The [raw results](performance/shell_2026-12-27/)
record the binary hashes, command lines, verified output hashes and samples.
The candidate SHA-256 is
`76ff2f9dd950b0494f01f8e5b49bd12c02aa7fd2d6e4253e201aceca1162a977`.

## Paired results

Each cell shows the baseline and candidate medians. Times include process
startup, the shell workload and GNU time. Peak RSS is in KiB.

| Operation | CPU 4, ms | CPU 3, ms | CPU 4, peak KiB | CPU 3, peak KiB |
|---|---:|---:|---:|---:|
| `open` JSON, filter and sum | 187.254 → 16.557 | 169.031 → 15.537 | 126952 → 12514 | 126952 → 12396 |
| `open` NDJSON, filter and sum | 115.372 → 24.765 | 94.993 → 17.877 | 6600 → 6256 | 6600 → 6372 |
| `open` JSON, take five and print JSON | 184.551 → 12.470 | 160.272 → 11.213 | 126982 → 12614 | 126984 → 12614 |
| Load paths and print their basenames | 378.130 → 76.356 | 372.064 → 82.383 | 64346 → 64666 | 64348 → 64640 |
| Read UTF-8 and slice from the end 20 times | 16.532 → 4.445 | 16.805 → 3.931 | 11040 → 7934 | 11004 → 8108 |
| `compgen -d`, 25 scans | 40.877 → 25.228 | 37.957 → 24.087 | 6630 → 6252 | 6636 → 6252 |
| Function with a local, 50,000 calls | 104.300 → 95.588 | 84.595 → 81.862 | 5750 → 5736 | 5794 → 5762 |
| `from-json`, filter and sum | 16.274 → 16.907 | 15.930 → 15.868 | 12776 → 12386 | 12776 → 12396 |
| `from-ndjson`, filter and sum | 20.263 → 19.941 | 18.239 → 18.357 | 6504 → 6382 | 6546 → 6380 |

- `open` now uses the query planner on eligible JSON and strict NDJSON
  files. For a JSON array, `take 5` still validates the whole document.
  The reader retains the input bytes and avoids building the entire array
  of shell values. Its memory use still grows with the document size.
- The path test reads 200,000 lines with `mapfile`, trims directory prefixes
  with `##*/` on the array and prints every name. The same pattern serves
  all elements. Peak memory increased by 292–320 KiB. The slice test reads
  200,000 copies of `a雪` and extracts two characters starting three from the end.
- The directory scan has 4,000 ordinary files and one directory, all
  matching the prefix. This keeps the result identical under both builds.
  Separate tests exercise directories beyond the 4,096-candidate limit.

## Controls and variability

The two explicit readers also ran for 96 pairs per CPU without GNU time.
For `from-json` the median changed by +0.1% on CPU 4 and −1.1% on CPU 3.
**Direct `from-ndjson` was slightly slower** in both repeats, by 0.257 ms
(+1.5%) and 0.333 ms (+1.9%). This comparison uses the same filtered sum
as the `open` measurements.

| Direct launch | CPU 4, ms | CPU 3, ms |
|---|---:|---:|
| `from-json` | 16.116 → 16.133 | 14.512 → 14.347 |
| `from-ndjson` | 17.071 → 17.328 | 17.309 → 17.642 |

For interactive completion, each sample issues 20 `debug-completion`
queries in a single shell. The fixture contains 4,000 files and four
directories. The [harness](performance/shell_2026-12-27/completion.py)
checks the visible candidate names and counts on every run and ignores
descriptive hints. Each CPU has 64 alternating pairs. These measurements
include amortized startup and exclude terminal rendering.

| Query | CPU 4, ms per query | CPU 3, ms per query |
|---|---:|---:|
| `cd pool/entry-` | 2.171 → 1.049 | 2.046 → 1.033 |
| `cat pool/entry-3059` | 1.028 → 1.017 | 1.066 → 1.046 |

The runs used a shared Linux x86-64 KVM host with AMD EPYC 9V74 CPUs,
Rust 1.101.0 and GNU time 1.9. Other tests ran concurrently on separate
CPUs. The first batch had substantial outliers, including a 1.47 s JSON
baseline sample. All samples are retained. The repeated batch used another
CPU and seed. The tables describe medians and support no tail latency claims.

## Reproduction

Run from the updated checkout. Use available logical CPUs in the two
`batch` calls. Set `GNU_TIME` if GNU time is outside `/usr/bin/time`.

```sh
scratch=$(mktemp -d)
git worktree add --detach "$scratch/base" 1045f7f
(cd "$scratch/base" && cargo build --release --all-features --locked)
cargo build --release --all-features --locked
baseline="$scratch/base/target/release/jsh"
candidate=target/release/jsh

batch() {
    cpu=$1
    taskset -c "$cpu" python3 scripts/bench_value_pipelines.py \
        --baseline "$baseline" --baseline-ref 1045f7f --candidate "$candidate" \
        --rows 200000 --warmups 2 --samples 16 --order-seed "$2" --blocking-wait \
        --case open_json_filtered_sum --case open_ndjson_filtered_sum \
        --case open_json_head --case array_basenames --case unicode_slice \
        --case compgen_directories --case function_loop \
        --case json_filtered_sum --case ndjson_filtered_sum \
        --output "$scratch/pairs-$cpu.json"
    taskset -c "$cpu" python3 scripts/bench_value_pipelines.py \
        --baseline "$baseline" --baseline-ref 1045f7f --candidate "$candidate" \
        --rows 200000 --warmups 4 --samples 96 --order-seed "$3" --direct-wait \
        --case json_filtered_sum --case ndjson_filtered_sum \
        --output "$scratch/control-$cpu.json"
    taskset -c "$cpu" python3 docs/performance/shell_2026-12-27/completion.py \
        "$baseline" "$candidate"
}
batch 4 92173 437
batch 3 17129 732
```

The main benchmark alternates warmups and randomizes launch order in
balanced blocks of four pairs. It checks the output digest every time.
Files with a `-repeat` suffix contain the CPU 3 samples.

## Correctness checks

Both Bash 5.2.37 and 5.3.0 matched all 1,028 scope programs and 598,752
pattern results per version. Scope programs compare status, stdout and
the presence of diagnostics. Pattern comparisons include empty values,
escaped stars, overlapping literals, Unicode, `extglob` and `nocasematch`.
The broader Bash corpus matched 1,267 of 1,269 probes. Jsh keeps its own
typed `let` syntax and single-word JSON object literals.

```sh
python3 scripts/check_local_scope.py --jsh target/release/jsh --bash /bin/bash
python3 scripts/check_parameter_patterns.py --jsh target/release/jsh --bash /bin/bash
python3 scripts/check_value_pipelines.py --jsh target/release/jsh --precision --large
```

The last check verified 7,350 CLI runs and exact numeric results. It also
processed 1,100,000 rows per format under a 96 MiB limit and a 1,048,577-row
rank window under 64 MiB. A separate Linux test in
[open_query_tests.rs](../tests/open_query_tests.rs) checks the memory
bound for `open` on a 400,000-object JSON document.
