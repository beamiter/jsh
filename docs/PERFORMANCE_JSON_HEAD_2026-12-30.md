# Taking five rows from a JSON document · 2026-12-30

`open events.json | take 5 | to-json` reads a complete 100,000-row
JSON array and prints five records. The input is 3,388,892 bytes and
the expected output is 273 bytes. The [earlier report](PERFORMANCE_FIRST_ROW_2026-12-30.md#slower-control)
recorded a 9.2% and a 13.3% increase in median wall time on two CPUs.

## Results

With the default release profile, selecting five rows took less time
on both CPUs. With LTO disabled, the new build was also faster than
both previous builds. All three comparisons produced the same output digest.
The original revision is `caf93f6`, the previous revision is `64ab396`
and the new revision is `26eed02`.

Median elapsed time in milliseconds, including process startup, file I/O
and serialization. Each cell with an arrow is a separate comparison on
one CPU. The last column combines both CPU runs by taking the median
of the 96 individual baseline-to-candidate time ratios. Ratios above 1
favor the candidate. Brackets give a 95% block bootstrap interval.

| Comparison | LTO | CPU 2, ms | CPU 3, ms | Paired speedup |
|---|---|---:|---:|---:|
| Original → previous | Off | 15.021 → 15.204 | 12.695 → 12.874 | 0.96× [0.91, 1.03] |
| Original → new | Off | 14.759 → 9.540 | 16.643 → 11.458 | 1.41× [1.32, 1.54] |
| Previous → new | Off | 13.223 → 10.230 | 14.072 → 9.812 | 1.43× [1.37, 1.50] |
| Previous → new | On | 10.390 → 7.784 | 10.669 → 7.845 | 1.41× [1.32, 1.54] |

The first comparison uses copies of the two executables from the earlier report.
`64ab396` changed documentation only, so its measurements with LTO off use
the existing `91a7950` binary. Run-to-run differences leave the precise
cause of the earlier slowdown uncertain. The last row uses the project's
standard release profile with LTO enabled for both binaries.

## Other inputs and operations

These [release measurements](performance/json-head-2026-12-30/layouts.json)
used 24 pairs per case on CPU 3. Each input contains 100,000 rows.
The variable-width case cycles through 17 UTF-8 string lengths, more
than the two cached layouts. The late changes affect the penultimate row.

| Workload | Previous, ms | New, ms | Paired speedup |
|---|---:|---:|---:|
| Three changing fields | 10.782 | 8.318 | 1.37× [1.00, 1.72] |
| Variable-width UTF-8 strings | 17.416 | 17.135 | 1.01× [0.88, 1.26] |
| Changing integer in second position | 10.847 | 6.784 | 1.57× [1.33, 1.65] |
| Late nested object | 22.398 | 7.705 | 2.73× [2.56, 3.27] |
| Late Unicode escape | 22.227 | 6.692 | 3.32× [2.98, 3.54] |
| `open` and `count` | 12.960 | 8.835 | 1.49× [1.40, 1.62] |
| `open` and `last 5` | 14.342 | 9.893 | 1.43× [1.27, 1.58] |
| `from-json` and `columns` | 10.740 | 7.675 | 1.43× [1.29, 1.63] |
| Standard input and `take 5` | 11.165 | 7.947 | 1.37× [1.14, 1.58] |
| `from-json` and `count` | 11.719 | 7.230 | 1.56× [1.35, 1.74] |
| Startup with `true` | 1.911 | 2.442 | 0.84× [0.64, 1.08] |

The same release pair was measured at two other sizes with 24 pairs on CPU 3.

| Rows | Previous, ms | New, ms | Paired speedup |
|---:|---:|---:|---:|
| [1,000](performance/json-head-2026-12-30/scale-1000.json) | 2.798 | 3.060 | 0.86× [0.71, 1.04] |
| [1,000,000](performance/json-head-2026-12-30/scale-1000000.json) | 89.046 | 50.728 | 1.69× [1.43, 1.82] |

## Executable placement and small files

An initial run used saved copies for the old binaries and the build
outputs for the new binaries. The 1,000-row case was slower with the
new executable. A [repeat](performance/json-head-2026-12-30/original/repeat/)
confirmed the difference. We then copied **all five binaries** into
one directory using `cp --reflink=never` and checked byte equality.
The main tables above use these matching copies. The
[original measurements](performance/json-head-2026-12-30/original/)
retain the initial results, including the two preliminary runs named
`initial2.json` and `initial3.json`.

Each [repeat with copies](performance/json-head-2026-12-30/repeat/)
used 96 pairs on each CPU, with seed 45319. Both arrangements use
the same SHA-256 hashes. Each interval below is based on 192 pairs.

| Release comparison | CPU 2, ms | CPU 3, ms | Paired speedup |
|---|---:|---:|---:|
| Initial paths, 1,000 rows | 3.144 → 3.879 | 2.230 → 2.722 | 0.86× [0.76, 0.91] |
| Initial paths, 100,000 variable-width rows | 15.534 → 15.537 | 17.057 → 17.569 | 0.99× [0.97, 1.02] |
| Initial paths, startup | 1.699 → 1.708 | 1.973 → 2.064 | 0.99× [0.93, 1.05] |
| Matched copies, 1,000 rows | 3.075 → 3.021 | 2.871 → 3.398 | 1.00× [0.93, 1.05] |
| Matched copies, 100,000 variable-width rows | 18.578 → 18.527 | 19.040 → 19.845 | 1.00× [0.96, 1.05] |
| Matched copies, startup | 2.269 → 2.171 | 2.142 → 1.812 | 1.06× [1.03, 1.11] |

For 1,000 rows the median number of minor page faults per invocation
went from 436 to 458 on the initial paths and from 409 to 408 with
matched copies. The exact kernel mechanism is unknown. On the matched
copies the pooled ratios for small files and variable-width strings
were close to one, with intervals spanning one. CPU 3 still showed a
higher separate median in both cases. These data support a speedup on
the recurring 100,000-row layout and do not establish a win for all files.

## Local comparisons

Each comparison used 12 measured rounds after two warmups on CPU 3.
The commands read a complete JSON document and produce identical bytes.
These figures apply to this input and these commands only.

| Reference | Reference command | Reference, ms | Jsh release, ms |
|---|---|---:|---:|
| [jq 1.7](performance/json-head-2026-12-30/jq.json) | `jq '.[:5]' events.json` | 175.301 | 7.198 |
| [Nu 0.118.0](performance/json-head-2026-12-30/nu.json) | `open --raw events.json \| from json --strict \| first 5 \| to json --indent 2` | 132.067 | 8.776 |

## What changed

- A document slice or count reuses the numeric reader's validated byte
  ranges without extracting numbers. For recurring short records, the
  reader checks fixed punctuation, digit ranges and permitted string
  bytes in parallel. It verifies the array delimiter before accepting
  each row. Cache misses and short final windows use the normal scanners.
- The shallow scanner can handle mixed scalars, objects and arrays up
  to eight levels. On an escape, exponent or deeper nesting, a prefix
  query resumes the standard decoder at the first uncommitted row.
  It restores the preceding comma before a diagnostic or JSON Lines
  retry. A tail can still require a full count and decode on fallback.
- Large regular files fill most of the reserved buffer directly.
  A bounded final read still detects growth beyond the limit. On this
  Linux host, tracing reads on the input descriptor with LTO off showed
  **415 → 4** calls including EOF. Both binaries read 3,388,892 bytes.

## Checks

Rust tests compare row counts, prefix and suffix values, acceptance
and input restoration against a full serde decode. They mutate each byte
in a repeated record while the validator still has a complete 128-byte
window, and exercise errors beyond the requested prefix. File tests cover
stale size hints, interruptions, short reads and overflow at the byte limit.

The all-features suite passed 2,812 tests with eight ignored. Without
default features, the library and open-query suites passed 964 tests
with three ignored. The differential check compared 11,650 CLI results
per build profile with the previous version, including diagnostics,
pipeline status, deep nesting, long keys and limits around 4,096.
Both comparisons had zero differences. Under a 96 MiB address-space
limit, `take 5`, `last 5` and `count` all accepted 2,033,600 rows padded
to exactly 64 MiB. Adding one more byte failed all three queries.

## Reproduce

Linux x86-64, AMD EPYC 9V74, Rust 1.101.0. Build each revision with
the locked dependencies. Save a separate executable after each build.
For the history comparisons set `CARGO_PROFILE_RELEASE_LTO=off` and run
`cargo build --release --locked` at `caf93f6`, `64ab396` and `26eed02`.
For the standard release pair unset that override and run
`cargo build --release --all-features --locked` at the last two revisions.
Default features already include the only optional feature.

Run the [driver](performance/json-head-2026-12-30/run.sh) and the
[repeat](performance/json-head-2026-12-30/repeat.sh) from the repository
root. Use fresh paths for `staged` and `results`. Set the five binary
paths below to the corresponding executables. Adjust the CPU numbers in
both scripts if necessary. Having jq and Nu on PATH enables the optional
local comparisons.

```bash
set -eu
mkdir staged
stage_binary() {
    cp --reflink=never -- "$1" "staged/$2"
    cmp "$1" "staged/$2"
}
stage_binary "$BASE_OFF" old-off
stage_binary "$PREVIOUS_OFF" mid-off
stage_binary "$NEW_OFF" new-off
stage_binary "$PREVIOUS_RELEASE" mid-lto
stage_binary "$NEW_RELEASE" new-lto
report=docs/performance/json-head-2026-12-30
bash "$report/run.sh" results staged/{old-off,mid-off,new-off,mid-lto,new-lto}
bash "$report/repeat.sh" results/repeat staged/{mid-lto,new-lto}
```

For Jsh pairs, the main driver pins one CPU per run, warms each binary
four times and randomizes launch order in balanced blocks of four pairs
with seed 92173.
It uses a direct blocking wait and verifies the output SHA-256 on every
invocation. The [raw reports](performance/json-head-2026-12-30/) include
binary digests, child CPU times and individual samples. The
[analysis](performance/json-head-2026-12-30/paired.py) resamples
non-overlapping four-pair blocks within each report with replacement
10,000 times, using seed 20261230. The [intervals](performance/json-head-2026-12-30/paired.tsv)
describe variation on this machine. Different systems and input
distributions can produce different results. The intervals are descriptive
and have no adjustment for multiple comparisons.
