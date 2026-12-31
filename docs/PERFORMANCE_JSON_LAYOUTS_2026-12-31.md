# JSON validation and Git completion · 2026-12-31

The [previous measurements](PERFORMANCE_JSON_TAIL_2026-12-30.md) found
little change in the time to read a prefix when UTF-8 strings varied in
width. An escape or exponent near the beginning of the array could
also send most of the document to the general decoder.

## JSON results

Each command opens a 100,000-row array. A prefix uses `take 5`, a tail
uses `last 5`, and both end in `to-json`. The count reads the same
compact array as the prefix control. Arrows show median wall times in
milliseconds from `70b49f7` to `938851d`. Wall time includes startup,
file I/O, full validation and output. The last two columns show paired
speedups with 95% block bootstrap intervals. Values above one favor the
new build.

| Workload | CPU 2, ms | CPU 3, ms | Wall time | Child CPU time |
|---|---:|---:|---:|---:|
| First five, compact | 5.656 → 6.032 | 5.674 → 5.994 | 0.97× [0.93, 1.01] | 0.98× [0.91, 1.01] |
| First five, 17 repeating UTF-8 widths | 16.662 → 10.575 | 15.159 → 10.246 | 1.50× [1.44, 1.55] | 1.53× [1.46, 1.59] |
| First five, changing Chinese characters and widths | 22.840 → 12.570 | 21.546 → 12.283 | 1.78× [1.71, 1.83] | 1.82× [1.74, 1.88] |
| First five, mixed scripts and widths | 22.651 → 14.749 | 18.747 → 12.701 | 1.51× [1.42, 1.58] | 1.53× [1.42, 1.58] |
| First five, escape in row four | 20.563 → 7.117 | 21.788 → 6.977 | 2.91× [2.74, 3.12] | 3.13× [2.97, 3.34] |
| First five, escape in every row | 21.532 → 16.402 | 21.205 → 17.388 | 1.25× [1.18, 1.32] | 1.25× [1.20, 1.34] |
| First five, exponent halfway through | 12.397 → 7.105 | 13.050 → 6.858 | 1.85× [1.79, 1.92] | 1.89× [1.80, 2.02] |
| Last five, exponent halfway through | 18.840 → 8.553 | 19.024 → 7.930 | 2.44× [2.28, 2.62] | 2.54× [2.36, 2.73] |
| Last five, escape in row four | 35.926 → 9.178 | 32.981 → 8.166 | 4.03× [3.94, 4.36] | 4.30× [4.07, 4.57] |
| Last five, escape in every row | 39.160 → 19.741 | 38.965 → 20.428 | 1.89× [1.79, 2.04] | 1.92× [1.84, 2.06] |
| Last five, compact | 8.734 → 8.518 | 7.085 → 6.142 | 1.03× [1.00, 1.06] | 1.04× [1.00, 1.09] |
| Count, compact | 5.808 → 5.573 | 6.618 → 6.554 | 1.04× [1.00, 1.08] | 1.02× [0.99, 1.07] |

Changing Chinese labels gave a paired wall speedup of 1.78×. The mixed
case improved by 1.51× after the cache revision described below. The
largest gain came from a single early escape in a tail query. An escape
in every row leaves fewer opportunities to reuse layouts.

### Rechecking the compact prefix

The initial compact prefix medians rose on both CPUs. Its paired wall
ratio was 0.972× [0.932, 1.007]. We repeated the comparison with fresh
executable copies, a different seed and the CPU order reversed. We
also measured against the [earlier regression](PERFORMANCE_JSON_HEAD_2026-12-30.md)
directly, so the comparison spans all three rounds of changes.

| Baseline | Pairs | CPU 2, ms | CPU 3, ms | Paired wall speedup |
|---|---:|---:|---:|---:|
| Previous release build `70b49f7` | 320 | 7.628 → 7.334 | 6.835 → 6.987 | 1.020× [0.987, 1.062] |
| Earlier build `64ab396` | 192 | 11.994 → 7.572 | 8.550 → 5.652 | 1.565× [1.513, 1.666] |

The two comparisons with `70b49f7` do not establish a change on this
compact input. Compared directly with `64ab396`, the new build was
faster on both CPUs. The [repeat data](performance/json-layouts-2026-12-31/repeat/)
include a startup control with a wall ratio of 0.999× [0.942, 1.033].
The [repeat driver](performance/json-layouts-2026-12-31/repeat.sh)
takes an extra fourth argument pointing to the `64ab396` executable.
It uses seed 64127, with 160 pairs per CPU against `70b49f7` and 96
per CPU against `64ab396`.

### What the reader checks

- A document can hand a single number or string to the existing JSON
  decoder, including an escaped key. The reader resumes at that value's
  byte offset and checks the surrounding delimiters. The scanner still
  delegates deep nesting to the general array decoder. Partial streaming
  buffers keep their previous fallback behavior.
- Short object layouts may reuse compatible UTF-8 byte ranges in text
  values. The scanner keeps field names exact. It checks continuation
  bytes and preserves the restricted first two bytes for lead bytes
  E0, ED, F0 and F4.
- If two nearby layouts keep missing, a document with at least 32 KiB
  left can allocate 128 more templates, about 33 KiB. It tries this
  only after learning two object layouts. The first closing brace in
  a 128-byte window selects up to four candidate templates. A brace
  inside a string can give a poor hint. The reader therefore checks every
  byte of the object before accepting a hit, even after the shared pool
  recycles a template. It starts with a budget of 128 misses. A hit
  restores one credit up to that limit, and reaching zero disables the
  extra table for this document.

### Why retain several templates per width?

In the [first build](performance/json-layouts-2026-12-31/one-layout/paired.tsv)
at `b00e8a2`, each width had one template. In the mixed case that gave
a paired wall speedup of 0.91× [0.89, 0.92], about 10% longer per query.
Twelve ASCII letters, six accented letters such as é, four Chinese
characters or three four-byte emoji can all occupy twelve bytes. In
a single slot those forms can repeatedly displace one another. The
revised reader keeps four indices per width, sharing 128 templates in
total. The two rounds use the same driver and the same baseline.

The repeating case cycles through 17 lengths of the same character.
The changing labels use 5,000 Chinese characters, one per row repeated
a seeded random number of times from 1 through 27. The mixed case
chooses among one-, two-, three- and four-byte characters and 23 lengths.
For the escape cases, an escaped letter still decodes to the same
four-character label. The exponent case replaces one label with a
number at the midpoint.

## Git completion

The local repository contains 6,000 packed tags, a local branch and a
remote-tracking branch. Both binaries produce exactly the same menu for
`git checkout tag-000001`. The timing covers a fresh Jsh process,
the Git probe, filtering and printing the result with `debug-completion`.

| Workload | CPU 2, ms | CPU 3, ms | Wall time | Child CPU time |
|---|---:|---:|---:|---:|
| Git checkout tag | 54.175 → 15.115 | 45.135 → 12.653 | 3.68× [3.51, 3.79] | 3.94× [3.77, 4.06] |

The tool also checks two previously missing results outside the timed
runs. `tag-005999` now finds the last tag and `origin/ma` completes to
`origin/main`. The new search filters before applying the 4,096-entry
menu limit. It uses a hash set to deduplicate names and allocates
descriptions only for visible hits. The Git probe retains its 8 MiB
output cap and time limit.

## Correctness

The two release binaries agreed on 16,605 JSON query comparisons across
five suites. The checks include output, errors, exit status, malformed
Unicode, duplicate keys, invalid numbers, late delimiters and JSON Lines
fallback. A dedicated set of 402 documents between 43,677 and 110,013
bytes included 306 malformed documents. Each had 1,249 rows. Of the
1,350 comparisons in this set, 144 extended the selection to include a
changed middle row. Another 680 comparisons covered identical byte
widths, braces in strings and repeated replacement of cached layouts,
including 289 distinct layouts with a width of 112 bytes each.

At a 96 MiB address-space limit, prefix, tail and count accepted a
64 MiB document containing 2,033,600 rows. All three rejected the same
document with one extra byte. The tests also compare individual byte
mutations in learned UTF-8 layouts with full JSON decoding.

## Reproduce

Build both revisions with `cargo build --release --all-features --locked`
and save each executable separately. These runs used Rust 1.101.0 with
the default release LTO setting on Linux x86-64, an AMD EPYC 9V74 and
Git 2.47.3. Run the [driver](performance/json-layouts-2026-12-31/run.sh)
from the repository root, using a fresh output directory. Adjust the
CPU numbers if needed. The driver needs Git 2.28 or newer and
an executable temporary directory.

```bash
bash docs/performance/json-layouts-2026-12-31/run.sh results "$PREVIOUS" "$NEW"
```

The driver stages both executables with `cp --reflink=never` and checks
their contents. For each workload and CPU, it warms up each build four
times and measures 48 pairs. Each block of four pairs starts twice with
each build. The order uses seed 81871 for JSON and 92173 for Git.
Every measured run checks the output. The JSON driver uses a blocking
wait with a 120-second alarm. The Git driver captures output with a
20-second subprocess timeout. The [Git fixture](performance/json-layouts-2026-12-31/git_refs.py)
uses a temporary repository with no network access required.

The [JSON samples on CPU 2](performance/json-layouts-2026-12-31/cpu2.json)
and [CPU 3](performance/json-layouts-2026-12-31/cpu3.json) and the
[Git samples on CPU 2](performance/json-layouts-2026-12-31/git2.json)
and [CPU 3](performance/json-layouts-2026-12-31/git3.json) include
the binary hashes. The [analysis](performance/json-head-2026-12-30/paired.py)
takes the median of 96 individual old-to-new time ratios. It resamples
four-pair blocks within each CPU 10,000 times. The
[wall](performance/json-layouts-2026-12-31/paired.tsv) and
[CPU](performance/json-layouts-2026-12-31/child-cpu.tsv) intervals
describe this host and these inputs without adjustment for multiple
comparisons.
