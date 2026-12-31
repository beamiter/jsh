# Filtering a JSON array before taking rows · 2026-12-31

A query such as `open events.json | where n -ge 50000 | take 5` used to
construct every record before selecting the first five matches. Jsh now
checks the requested field and keeps the byte ranges of qualifying rows.
Once a prefix fills, the document reader skips further comparisons and
validates the remaining input. A tail keeps the last matching ranges in
input order. Both paths still buffer the document, up to 64 MiB.

The [final comparison](#final-comparison-to-the-earlier-builds) includes
a second change that resumes batch validation after an isolated escape
or digit-width change. Against the previous master, filtering before
`take 5` was 17.31× faster and filtering before `last 5` was 14.72× faster.

## End-to-end results for the initial filter optimization

With a numeric filter, the first five matches took about 7 ms and the
last five about 8 ms, down from over 110 ms in both cases. Peak RSS fell from about 68 MiB to
12.5 MiB for both queries. Without a filter, the short prefix control
slowed down in one series. Longer repeats put the difference near zero,
with a small slowdown still plausible.

The main comparison uses a 100,000-row array. Each row has an increasing
integer `n` starting at zero, a boolean `v` set to true and a string
`tag` set to `text`. The file is 3,388,892 bytes including its final
newline. Commands returning records finish with `to-json`. Timings include
startup, file I/O, validation and serialization. Arrows show median wall
times from `1124c2f` to `200d615`. Ratios above one favor the new build.
The two timing columns correspond to separate runs pinned to logical
CPUs 2 and 3.

| Command after `open events.json` | CPU 2, ms | CPU 3, ms | Wall speedup | Child CPU speedup |
|---|---:|---:|---:|---:|
| `where n -ge 50000` → `take 5` | 120.438 → 7.447 | 116.274 → 6.719 | 17.586× [16.113, 18.412] | 18.456× [17.099, 19.841] |
| `where n -lt 50000` → `last 5` | 122.401 → 7.971 | 112.224 → 6.992 | 15.555× [15.117, 16.667] | 16.710× [15.976, 17.835] |
| `where n -ge 0` → `first 5` | 123.517 → 6.682 | 121.941 → 7.148 | 17.820× [15.737, 18.676] | 18.990× [16.860, 20.222] |
| `where tag = missing` → `take 5` | 109.173 → 17.761 | 120.883 → 14.059 | 7.211× [6.566, 7.583] | 7.488× [6.836, 7.830] |

The first query skips half the array before its first match. The second
must keep checking to the end, even though the last match occurs halfway
through. The remaining two cases exercise immediate success and a text
predicate that rejects every record.

### Controls

| Command after `open events.json` | CPU 2, ms | CPU 3, ms | Wall speedup | Child CPU speedup |
|---|---:|---:|---:|---:|
| `take 5` | 6.027 → 6.114 | 5.761 → 6.610 | 0.912× [0.857, 0.966] | 0.912× [0.876, 0.964] |
| `last 5` | 6.739 → 6.601 | 6.899 → 6.788 | 0.970× [0.933, 1.020] | 0.994× [0.945, 1.029] |
| `count` | 6.317 → 7.050 | 6.069 → 6.621 | 0.976× [0.916, 1.009] | 0.963× [0.912, 1.008] |
| `where n -gt 33333` → `get n` → `math sum` | 11.910 → 12.010 | 13.369 → 12.983 | 1.015× [0.972, 1.073] | 1.021× [0.977, 1.077] |

We also repeated the original `open events.json | take 5 | to-json`
query with fresh executable copies, a different order seed and the CPU
order reversed. The second comparison uses the build from the
[original regression](PERFORMANCE_JSON_HEAD_2026-12-30.md).

| Command after `open events.json` | CPU 2, ms | CPU 3, ms | Wall speedup | Child CPU speedup |
|---|---:|---:|---:|---:|
| `take 5` vs `1124c2f` | 5.896 → 6.111 | 6.579 → 6.473 | 0.984× [0.959, 1.013] | 0.984× [0.956, 1.012] |
| `take 5` vs `64ab396` | 7.549 → 4.766 | 9.526 → 6.193 | 1.547× [1.501, 1.607] | 1.595× [1.530, 1.655] |

For the unfiltered prefix, the 96-pair control was slower on the new
build, especially on CPU 3. The 320-pair repeat was closer to parity.
Together these first two series gave 0.968× [0.952, 0.991]. No major
page faults occurred in either series. The cause of the between-run
variation is unresolved.

To check that result, we [repeated the comparison](performance/json-filter-2026-12-31/confirm/)
with two more fresh pairs of binaries, reversing copy order in the second
pair. Both pairs ran on both CPUs with independent order seeds. We also
used a larger file to reduce the share of process startup in the timings.

| Rows | Pairs | Wall speedup | Child CPU speedup |
|---|---:|---:|---:|
| 100,000 | 480 | 1.001× [0.984, 1.011] | 0.999× [0.983, 1.010] |
| 600,000 | 128 | 1.000× [0.981, 1.023] | 1.003× [0.978, 1.024] |

Pooling all 896 pairs at 100,000 rows against `1124c2f` gives a wall
ratio of **0.987× [0.976, 1.002]** and a CPU ratio of 0.988× [0.971, 1.004].
That interval describes within-run variation under this sampling scheme.
The individual runs show why extrapolation to other hosts is uncertain.
The earlier `64ab396` comparison is separate.

### Peak memory

| Workload | Previous, MiB | New, MiB |
|---|---:|---:|
| Filtered first five | 68.32 | 12.46 |
| Filtered last five | 67.63 | 12.45 |
| First five | 11.96 | 12.61 |

These are medians of three separate launches per executable. A small C
launcher isolates the measured process from Python's initial memory use.
Linux `wait4` reports the largest individual peak, including waited
descendants and any reaped orphans. These queries use in-process value
commands. The [RSS report](performance/json-filter-2026-12-31/rss.json)
includes the launcher control and two 16 MiB descendant probes.

## Comparison with jq and Nushell

Times below are median milliseconds from two separate series on CPU 2.
Each column includes 12 launches after two warmups. The jq series rotates
the two jsh builds and jq 1.7 through all six orders. The second series
alternates the new jsh build and Nushell 0.118.0. Every result has the
same expected output digest for its query.

| Workload | Jsh in jq run | jq | Jsh in Nu run | Nu |
|---|---:|---:|---:|---:|
| Filtered first five | 7.304 | 186.668 | 6.814 | 145.151 |
| Filtered last five | 8.351 | 254.733 | 7.404 | 190.666 |
| First five | 6.204 | 124.703 | 5.646 | 115.108 |

The [jq commands](performance/json-filter-2026-12-31/jq.json) use
`[limit(5; .[] | select(.n >= 50000))]` and
`map(select(.n < 50000)) | .[-5:]`. The
[Nu commands](performance/json-filter-2026-12-31/nu.json) use
`open --raw events.json | from json --strict`, then `where`, `first 5`
or `last 5`, and `to json --indent 2`. These comparisons cover those
specific commands on this data and machine. Other tools, expressions,
record shapes and input sizes can produce different results.

## Correctness and limits

- The reader uses the last occurrence of each key. A missing field cannot
  match, even with `!=`. Present nulls retain the ordinary comparison rules.
  An escape or nested field can use the general field decoder for one row.
  Deep records can send the rest of the array to the ordinary row decoder.
- Complete-document validation continues past the last retained match.
  Invalid input restores the original bytes for the usual NDJSON fallback
  and diagnostics. Explicit streaming and JSON Lines readers retain their
  existing consumption rules. Dynamic arguments and closures can prevent
  the optimization.
- [Integration tests](../tests/open_query_tests.rs) exercise the boundary
  between decoders, malformed suffixes, status propagation, duplicate
  keys and a 250,000-row query with a 128 MiB address-space limit on Linux.

## Reproduction

Build the revisions in separate clean checkouts. Each uses
`cargo build --release --all-features --locked`. Run from the current
repository root with absolute paths to the three binaries. Use Linux with
CPUs 2 and 3 available, an executable temporary directory, Python 3.10+,
GNU cp, taskset, cc, jq and nu. The original runs used rustc 1.101.0 on
an AMD EPYC 9V74 virtual machine with a four-CPU quota.

```sh
bash docs/performance/json-filter-2026-12-31/run.sh \
    results /path/1124c2f/jsh /path/200d615/jsh
BASELINE_REF=1124c2f bash docs/performance/json-layouts-2026-12-31/repeat.sh \
    repeat /path/1124c2f/jsh /path/200d615/jsh /path/64ab396/jsh
bash docs/performance/json-filter-2026-12-31/verify-prefix.sh \
    confirm /path/1124c2f/jsh /path/200d615/jsh
python3 docs/performance/json-head-2026-12-30/paired.py \
    results/control*.json repeat/cpu*.json confirm/compact*.json
```

The [main measurements](performance/json-filter-2026-12-31/) use 20
pairs per CPU for each filtered query and 48 for each control after two
and four warmups respectively. The [repeat](performance/json-filter-2026-12-31/prefix/)
uses 160 pairs per CPU against the previous build and 96 against the
earlier build. Each block of four pairs randomly balances which build
runs first. The [analysis](performance/json-head-2026-12-30/paired.py)
takes the median of the pooled baseline-to-candidate ratios across CPUs.
It estimates 95% intervals from 10,000 bootstrap draws of four-pair blocks
resampled within each CPU run. The intervals describe this experiment.

| Revision | Linux x86-64 executable SHA-256 |
|---|---|
| `1124c2f` | `60bff173992fb7f0e66bf10d0e8a61795d32850f47a1dd7a3628f2d225d1c281` |
| `200d615` | `1123af052f0f02182635d128b85e437cfe728d4e7a1190712090bff3c2880e81` |

## Follow-up on the first discarded record

The filtered build `200d615` could switch to individual validation for
the rest of a JSON document if the first row after a full prefix contained
an escape. A similar change occurred when a run started at the last
integer of its width. For example, after `take 9` the next row has
`n = 9`, while the row after it has `n = 10`.

Build `8beb2f4` retries batch validation after 8 individually checked rows.
Consecutive misses increase that interval to 64, then 512 and finally
4,096 rows. A successful run resets the interval. Every byte still
passes through a validator, including the delimiters at each transition.

### Isolating the retry

The following comparison uses `200d615` as the baseline and `8beb2f4`
as the candidate. Each query reads 100,000 rows. Prefixes default to five
records and the tail selects the last five. Each row of the table uses
96 launch pairs across the two CPUs.

| Workload | CPU 2, ms | CPU 3, ms | Wall speedup | Child CPU speedup |
|---|---:|---:|---:|---:|
| Escape in record 6 | 6.280 → 5.875 | 5.409 → 4.830 | 1.094× [1.045, 1.112] | 1.092× [1.045, 1.130] |
| Escape in record 6 of each 4,096 | 7.112 → 6.592 | 5.098 → 4.683 | 1.058× [1.011, 1.130] | 1.061× [1.023, 1.122] |
| Take 9 before a digit-width change | 7.549 → 7.289 | 5.538 → 5.032 | 1.091× [1.054, 1.163] | 1.089× [1.050, 1.152] |
| Take 99 before a digit-width change | 7.323 → 6.534 | 5.582 → 5.306 | 1.100× [1.057, 1.161] | 1.111× [1.070, 1.175] |
| Escape in every record | 16.230 → 15.899 | 14.317 → 14.749 | 0.989× [0.966, 1.021] | 0.982× [0.962, 1.009] |
| Mixed scripts and string widths | 10.895 → 11.405 | 10.793 → 10.460 | 1.002× [0.971, 1.012] | 0.987× [0.971, 1.006] |
| Compact prefix | 5.185 → 5.402 | 4.973 → 5.005 | 0.986× [0.961, 1.037] | 0.974× [0.951, 1.032] |
| Compact tail | 5.990 → 5.947 | 6.257 → 6.510 | 1.009× [0.951, 1.031] | 1.011× [0.965, 1.027] |
| Compact count | 5.816 → 5.804 | 5.981 → 6.143 | 1.001× [0.969, 1.044] | 1.008× [0.984, 1.031] |

The retry helped all four cases in which a new run could form after
an exceptional record or width change. In the dense and irregular cases,
the wall and CPU intervals include one. The integration test damages
delimiters, numbers and UTF-8 around multiple transitions. Another 1,215
old/new CLI comparisons covered 45 valid inputs and 1,170 invalid ones
with `take 5`, `take 9` and `take 99`. The builds agreed on output,
diagnostics, exit code and per-stage status in every case.

### Final comparison to the earlier builds

We reran the two filtered queries against `1124c2f` with 32 pairs each.
The compact first-five controls use 320 pairs against `1124c2f` and 192
pairs against `64ab396`.

| Workload | CPU 2, ms | CPU 3, ms | Wall speedup | Child CPU speedup |
|---|---:|---:|---:|---:|
| Filtered first five vs `1124c2f` | 103.262 → 6.261 | 99.168 → 5.622 | 17.312× [16.346, 18.197] | 18.994× [17.814, 19.561] |
| Filtered last five vs `1124c2f` | 112.812 → 7.955 | 93.632 → 6.255 | 14.725× [13.983, 15.488] | 15.583× [14.857, 16.510] |
| First five vs `1124c2f` | 4.638 → 4.636 | 4.409 → 4.637 | 1.001× [0.978, 1.016] | 1.001× [0.979, 1.014] |
| First five vs `64ab396` | 6.905 → 4.475 | 7.905 → 5.048 | 1.554× [1.519, 1.585] | 1.596× [1.565, 1.646] |

The compact prefix comparison with the previous version is close to
parity. Its interval still allows small changes in either direction.
The improvement over the original regression remains visible on both CPUs.

On the same data, [median peak RSS](performance/json-filter-2026-12-31/retry/rss.json)
changed from 67.46 to 12.48 MiB for the filtered
prefix and from 67.52 to 12.63 MiB for the filtered
tail. The plain prefix used 12.00 and 12.00 MiB respectively.
These are separate measurements from the earlier jq and Nu comparisons.

The [raw results](performance/json-filter-2026-12-31/retry/) use the
same launch, digest and interval methods as above. The executable SHA-256
for `8beb2f4` is `9f8d3b9c2a999cd9a2f374f0d431c7a229a35138df22dbf174eb67e160d66d6d`. Build it with the same Cargo command and run

```sh
bash docs/performance/json-filter-2026-12-31/retry.sh \
    retry /path/1124c2f/jsh /path/200d615/jsh /path/8beb2f4/jsh /path/64ab396/jsh
```
