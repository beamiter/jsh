# JSON prefix validation and tail selection · 2026-12-30

On a 100,000-row array, `open events.json | take 5 | to-json` ran
1.50× faster than the [build with the reported regression](PERFORMANCE_JSON_HEAD_2026-12-30.md)
and 1.09× faster than the first fix. Both comparisons used the default
release profile and validated the entire document.

## How it works

`open events.json | last 5 | to-json` needs the last five records in
source order. Previously, a Unicode escape in the penultimate row
caused two full passes through the general decoder after scanning
almost the entire array. The reader now remembers the last five
validated byte ranges and counts only the unprocessed suffix. If two
records remain, it retains three earlier ranges and reads those final
two records. A malformed suffix still fails the entire command.

For `take 5`, the reader stops delivering rows after the fifth record.
It then uses the streaming JSON validator to check runs of compact
objects including separators. The array decoder verifies the final
comma and resumes row-by-row validation when layouts stop matching.
This keeps the full-document error behavior.

## Results

Median elapsed times in milliseconds for 100,000 records. Arrows go
from `395ba6e` to `9568a10`. Times include process startup, file I/O and
serialization. The final column gives the median of the 96 paired time
ratios across both CPUs, with a 95% block bootstrap interval. A ratio
above one favors the new build.

| Workload | CPU 2, ms | CPU 3, ms | Paired speedup |
|---|---:|---:|---:|
| Last five, escape in the penultimate record | 48.480 → 11.396 | 29.527 → 7.188 | 4.08× [3.91, 4.32] |
| Last five, exponent halfway through | 36.861 → 24.123 | 30.997 → 18.974 | 1.56× [1.49, 1.60] |
| Last five, compact records | 8.454 → 9.122 | 9.599 → 9.765 | 1.02× [0.93, 1.12] |
| First five, compact records | 7.897 → 7.362 | 7.006 → 6.704 | 1.09× [1.03, 1.16] |
| First five, late escape | 7.907 → 7.270 | 8.019 → 7.135 | 1.06× [1.00, 1.13] |
| First five, variable-width UTF-8 strings | 18.806 → 18.477 | 14.868 → 14.785 | 1.01× [0.98, 1.03] |
| Count, compact records | 6.800 → 6.992 | 6.729 → 6.478 | 1.04× [0.99, 1.11] |

The largest gain came when only two rows needed the general decoder.
Compact prefixes were faster on both CPUs. The intervals for variable
widths, late escapes in prefixes, compact tails and counts include one.
For compact tails, both individual CPU medians increased slightly.
The paired estimate compares adjacent runs and can move in a different
direction from the ratio of two separately calculated medians.

### Direct comparison with the earlier regression

We also compared `64ab396` directly with `9568a10` on the same compact
prefix query. Median elapsed time fell from 11.131 to 7.227 ms on CPU 2
and from 11.540 to 7.304 ms on CPU 3. The [96 pairs](performance/json-tail-2026-12-30/pre-fix/)
gave a speedup of 1.50× [1.39, 1.61]. To repeat this comparison, use
the driver below with the earlier executable, change `--baseline-ref`
to `64ab396` and keep only `--case open_json_head`.

## Why check prefixes again?

An [intermediate build](performance/json-tail-2026-12-30/before-batching/)
at `494b978` already included the tail change. A
[repeat](performance/json-tail-2026-12-30/before-batching/repeat/paired.tsv)
over 192 compact prefix pairs gave a median speedup of 0.969× with a
95% interval of [0.946, 1.001]. That did not establish a slowdown.
It motivated removing the remaining work per discarded record.
The repeat used 96 pairs per CPU and seed 64127 with just the compact
prefix, variable-width prefix and compact tail cases.

## Validation and limits

The reader retains up to 4,096 ranges for small document slices.
The optimization targets arrays that start with many records the
compact scanner can validate. When the first record needs the general
decoder, the suffix can cover the entire document. Large selections
still use the general path.

Comparisons with `395ba6e` cover 14,575 CLI executions in three suites.
They include long, alternating layouts, non-ASCII text, malformed rows,
slices around 4,096 entries and JSON Lines fallback. All output, error
messages and statuses matched. Under a 96 MiB address-space limit, the
reader accepted exactly 64 MiB and rejected a one-byte overflow.

Tests compare the selected rows and acceptance against a full decode,
including duplicate keys, escaped strings, exponents, long integers,
zero-length requests and malformed endings. They verify byte-for-byte
input restoration after both success and failure. Each benchmark checks
the expected output digest on every run.

## Reproduce

Build revisions `395ba6e` and `9568a10` separately with
`cargo build --release --all-features --locked`, preserving each executable.
The runs used Rust 1.101.0 and the default release LTO setting on Linux
x86-64 with an AMD EPYC 9V74. The [driver](performance/json-tail-2026-12-30/run.sh)
stages both binaries with `cp --reflink=never`, checks byte equality and
pins each comparison to a single CPU. Run from the repository root with a
fresh output directory. Adjust the CPU numbers for the host if needed.

```bash
bash docs/performance/json-tail-2026-12-30/run.sh results "$PREVIOUS" "$NEW"
```

Each workload uses four warmups and 48 measured pairs per CPU. Launch
order is balanced within each four-pair block with seed 45319. The
[CPU 2](performance/json-tail-2026-12-30/cpu2.json) and
[CPU 3](performance/json-tail-2026-12-30/cpu3.json) reports contain
the samples, commands and binary hashes. The
[analysis](performance/json-head-2026-12-30/paired.py) resamples blocks
within each CPU 10,000 times. The
[intervals](performance/json-tail-2026-12-30/paired.tsv) describe
variation on this host without adjustment for multiple comparisons.
