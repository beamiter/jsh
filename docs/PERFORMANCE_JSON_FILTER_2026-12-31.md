# Filtering a JSON array before taking rows · 2026-12-31

A query such as `open events.json | where n -ge 50000 | take 5` used to
construct every record before selecting the first five matches. Jsh now
checks the requested field and keeps the byte ranges of qualifying rows.
Once a prefix fills, the document reader skips further comparisons and
validates the remaining input. A tail keeps the last matching ranges in
input order. Both paths still buffer the document, up to 64 MiB.

## End-to-end results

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
uses 160 pairs per CPU against the previous release and 96 against the
earlier build. Each block of four pairs randomly balances which build
runs first. The [analysis](performance/json-head-2026-12-30/paired.py)
takes the median of the pooled baseline-to-candidate ratios across CPUs.
It estimates 95% intervals from 10,000 bootstrap draws of four-pair blocks
resampled within each CPU run. The intervals describe this experiment.

| Revision | Linux x86-64 executable SHA-256 |
|---|---|
| `1124c2f` | `60bff173992fb7f0e66bf10d0e8a61795d32850f47a1dd7a3628f2d225d1c281` |
| `200d615` | `1123af052f0f02182635d128b85e437cfe728d4e7a1190712090bff3c2880e81` |
