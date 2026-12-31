# jsh

[中文快速上手](docs/QUICKSTART.zh-CN.md)

`jsh` is an experimental interactive shell that combines familiar Bash syntax
with typed, structured-data pipelines. It is built in Rust and includes a
multiline editor, job control, context-aware completion, session restoration,
local workflows, and optional AI-assisted command generation.

> `jsh` implements a broad and useful subset of Bash, but it is not yet a
> drop-in replacement for every Bash script. Keep `/bin/bash` as the interpreter
> for scripts that require exact Bash behavior.

## Highlights

- Bash-style commands, expansion, functions, arrays, redirections, traps, and
  foreground/background jobs.
- Structured JSON, YAML, TOML, XML, CSV, and NDJSON pipelines.
- Typed values, `let` bindings, closures, typed `def` functions, and reusable
  modules through `use`.
- Streaming text, CSV, NDJSON and JSON arrays, indexed file joins, grouped
  summaries with exact percentiles, stable top-k queries and ordered parallel
  mapping with `par-each`.
- Interactive Emacs/Vi editing, fuzzy history search, Git-aware prompts,
  completions for common developer tools, bookmarks, directory frecency, and
  parameterized workflows.
- A continuous terminal with semantic command boundaries, allowing compatible
  terminals to present a Commands timeline without turning output into blocks.
- Optional OpenAI, Anthropic, or local Ollama integration. AI is disabled until
  explicitly enabled.

## Install

Install or update the released binary:

```sh
curl -fsSL https://github.com/beamiter/jsh/releases/latest/download/install-jsh.sh | sh -s -- --channel release
```

The installer downloads the build for the current platform, verifies a detached
minisign signature over the release `manifest.json` against a pubkey pinned in
the script, checks the archive SHA-256 from that signed manifest (and the
same-origin `.sha256` sidecar), and replaces the binary with `rename(2)`, so
shells that are already running keep the version they started with. It installs
next to an existing `jsh` when it finds one on `PATH`, and falls back to
`~/.local/bin` otherwise. Re-running it is how you update. Useful options:

```sh
./scripts/install-jsh.sh --check          # compare installed against latest
./scripts/install-jsh.sh --channel source # build from source; run from a checkout
                                          # it builds that tree, uncommitted work included
./scripts/install-jsh.sh --git            # build the published repository instead
./scripts/install-jsh.sh --source-dir DIR # build a checkout somewhere else
./scripts/install-jsh.sh --stage-dir DIR --target TRIPLE   # verify only, install nothing
./scripts/install-jsh.sh --help           # bin directory, pinned version, dry run
```

The installer defaults to the `source` channel. A release install can also
fall back to source when there is no prebuilt target or the latest release
cannot be resolved. On Linux x86-64 and AArch64, the installer's default
source build targets musl and requires `rustup` and a musl C compiler
(`musl-tools` on Debian or Ubuntu).

The previous binary is kept under `~/.local/state/jsh/rollback/` so a bad
release can be undone without a network connection.

> The installer identifies binaries by their `jsh --version` banner, never by
> name alone, and tells you when `PATH` resolves `jsh` to some other binary
> instead of this shell.

Source builds require stable Rust, a C compiler and headers for the target,
including with `--no-default-features`. A small C helper passes the target's
native `long double` values to `printf`. Prebuilt binaries need no compiler.

Build the current checkout:

```sh
cargo build --release
./target/release/jsh --version
```

Or install it into Cargo's binary directory:

```sh
cargo install --path .
```

The default build includes HTTP and AI-provider support. To build the shell core
without its HTTP client dependency:

```sh
cargo build --release --no-default-features
```

## Five-minute tour

Run an interactive shell:

```sh
jsh
```

At the interactive prompt, type a file or folder path and press Enter to open
it with the system's default application (a folder opens in the file manager).
This works in anvil, forge, ember, frost, and other terminals running jsh:

```sh
report.pdf
./documents/
~/Pictures/photo.png
"project notes.txt"
```

Tab also completes local files and folders at the start of the input. Existing
commands, aliases, functions, and executable paths take priority; use
`./report.pdf` if the filename collides with a command. Paths containing spaces
can be quoted or escaped; a literally typed full filename with spaces is also
accepted when its first word is not a command. Shell operators, command
arguments, scripts, and `-c` execution keep their usual shell behavior.
Opening launches asynchronously so the prompt remains usable; `$?` reports
whether the launcher started. Linux uses `xdg-open`, macOS uses `open`.

Execute a command or a script:

```sh
jsh -c 'printf "hello %s\n" world'
jsh ./script.jsh one two
printf 'echo from-stdin\n' | jsh
```

Use structured data without a chain of text parsers:

```sh
jsh -c 'echo '\''[{"name":"Ada","age":36},{"name":"Lin","age":28}]'\'' \
  | from-json | where age -gt 30 | select name | to-table'
```

Adjacent structured builtins preserve their value types even in pipelines
that also contain external commands. External stages still receive the
ordinary stdout bytes. Byte-oriented operations such as `save file.bin` keep
byte input as received, including text that happens to look like JSON.

`open` decodes files by extension. `save` can convert to another format.

```sh
jsh -c 'open users.json | where {|row| [ $row.active = true ]} | save active.yaml'
```

Try ranking services by total request latency from the repository root.
The [example](examples/pipelines/request-summary.jsh) also accepts stdin.

```sh
jsh examples/pipelines/request-summary.jsh examples/pipelines/requests.jsonl
```

```text
service  count  sum_ms  avg_ms  max_ms  stddev_ms
-------  -----  ------  ------  ------  ---------
api      2      60      30      40      10
search   2      50      25      35      10
web      2      16      8       8       0
```

The same query runs directly at the jsh prompt.

```sh
from-ndjson --strict examples/pipelines/requests.jsonl \
  | summarize --by service count sum ms avg ms max ms stddev ms \
  | sort-by -r sum_ms | take 5 | to-table
```

Typed functions and lazy pipelines extend the shell language:

```sh
jsh -c 'def add a:int b:int {|a,b| $a + $b}; add 3 4'
jsh -c 'range 1..1000000 | take 5 | each {|n| $n * $n} | to-json'
```

Discover the available commands from inside jsh:

```sh
help
help where
help --record where
```

## Structured pipelines

### Reading and writing files

The `from-*` readers and `lines` accept a single optional file. Omit it or use
`-` to read the pipeline input. Use `--` before filenames starting with a dash,
including `-- -` for a literal file named `-`. A named file leaves stdin
available to the next command. Use a regular file for a file operand.

```sh
from-csv sales.csv | summarize --by region count sum amount | save totals.csv
from-json --stream orders.json | where total -gt 100 | take 10 | to-ndjson
from-ndjson --strict events.jsonl | sort-by -r duration | take 5 | to-table
open examples/pipelines/requests.jsonl | where status -ge 500 | math sum ms
lines server.log | take 5 | to-json
from-yaml settings.yaml | to-json
open --raw events.jsonl | save copy.bin
```

| Reader | Input and validation |
|---|---|
| `lines` | One string per LF-delimited line. Keep blank lines and any CR before LF. Replace invalid UTF-8 with U+FFFD. A final LF adds no extra row. |
| `from-ndjson [--strict]` | One JSON value per nonblank line. Skip malformed lines by default. `--strict` stops at the first one with its line and column. |
| `from-json --stream` | A single top-level array. Read one member at a time, keeping nested arrays and objects intact. |
| `from-csv` | A header and logical records, including quoted commas, quotes and newlines. Duplicate headers and extra cells fail. Missing cells become empty strings. |
| `from-json` | Decode a complete JSON document or fall back to newline-delimited JSON. A top-level array supplies its members as rows. |
| `from-yaml`, `from-toml`, `from-xml` | Decode a complete document. |

`lines FILE`, `from-csv FILE`, `from-ndjson FILE` and `from-json --stream FILE` can
process files larger than 64 MiB. Individual records or array members are
limited to 64 MiB. Complete documents and input read from stdin have a
64 MiB total budget. With a streaming reader, `take` can finish before EOF
and leaves the tail unvalidated. Drain the stream with `count`, `summarize`
or `save` to check every record. Use `--strict` when validating NDJSON.
`open` reads `.csv` and `.json` as complete documents and streams `.jsonl`
and `.ndjson` in strict mode. Use `open --raw` to keep the original bytes.
The `open` example above returns `40`. It reads just the two requested
fields while validating the rest of each record.

For complete JSON arrays, `from-json` and `open file.json` can retain the
document bytes and decode one member at a time. This applies when the next
in-process command has predictable arguments and is one of the following.

- `take`, `first` and `last` retain at most the requested number of rows.
  Even `take 0` validates the entire input in document mode. Small tails
  can use a counting pass over the buffered input to avoid constructing
  earlier records. Large tails use a single pass with a rolling buffer.
- A simple field comparison can precede `take`, `first`, `last`, `columns`
  or `values`. For example, `open orders.json | where total -gt 100 | take 5`
  keeps the first five qualifying records and validates the rest of the
  document. A missing field never matches, even with `!=`.
- `get FIELD` can extract a single column and feed a numeric reduction
  directly. A strict `get` on a single record still reports a missing key
  and suggests a similar name when one is available.
- `sort-by FIELD` can retain just the sort column for `get FIELD`, or a
  window of candidate records for a bounded result such as `take 5`.
- `histogram FIELD` can read a single typed column, optionally after a
  simple `where` filter. Equal counts keep the first-seen order.
- `summarize` without `--runs` decodes just the columns needed for keys
  and measures. Multiple operations on the same field share a single
  lookup. Keys, `first` and `last` keep the original values.
- `count`, `length` and direct `math` reductions can skip constructing
  records. For example, `from-json events.json | math sum n` reads the
  numeric value of `n` and validates every other field. The last occurrence
  of a duplicate key wins. Median and percentiles retain numeric samples.

A failed parse still tries the ordinary NDJSON fallback. Use
`from-json --stream` to read a larger file or stop at an early prefix.

With an immediately following `count`, `length` or numeric `math` reduction,
`from-json --stream`, `from-ndjson`, `open file.jsonl`, `open file.ndjson`
and `from-csv` can extract just the requested number as each record arrives.
Grouped summaries, histograms and field predicates can use different columns
in the same pass. CSV readers find the columns once in the header.
Unselected fields are still validated.

When the filter and `get` name the same field, a numeric reduction can
process repeated integer layouts in batches on NDJSON and streamed JSON
arrays. For example, the following query sums requests that took at least
20 ms and returns `95`. A prefix such as `take 1` still reads lazily.

```sh
from-ndjson --strict examples/pipelines/requests.jsonl | where ms -ge 20 | get ms | math sum
```
For complete reductions over NDJSON and streamed JSON arrays, Jsh can
reuse the validated bytes around changing integer fields within one input
buffer. It checks each line ending or array separator before advancing.
For streamed arrays, the scanner can recognize two alternating object
layouts in the same buffer. The final member and closing bracket use
the regular array reader.

When several values change, numeric reductions over NDJSON and
in-memory JSON arrays can also check the sequence of up to eight keys
and separators, including spaces and tabs around punctuation. For
interleaved records the scanner can learn up to eight positions in a
repeating sequence of layouts. It
checks one prediction per row and validates every changing value. A
miss goes through normal field parsing. If the sequence fills and at
least two distinct layouts have recurred, the scanner uses the first key
to pick a candidate and checks the entire layout. After four consecutive
misses it returns to ordinary projection. NDJSON discards these predictions
on each buffer refill.

For short flat objects with stable field order and widths, a numeric
reduction can check several changing fields together. This applies to
JSON arrays and NDJSON, for example `from-ndjson --strict | math sum ms`.
With `where status -ge 500 | math sum ms`, one check can validate
both the predicate and the projected integer. The scanner checks objects
up to 128 bytes, including spaces and UTF-8 text. Each requested integer
can have up to 18 digits. Every row must match the expected punctuation,
key bytes and allowed value ranges. A mismatch returns to field parsing.
The last occurrence of each duplicate key still wins. A filtered query
keeps at most two sets of byte ranges without borrowing input across
buffer refills. For runs of matching NDJSON layouts, the same check
covers the LF or CRLF ending. A plain `count` validates each record
without decoding a selected integer. A filtered count decodes only
the predicate. Even a rejected row must pass strict validation.
When an integer range filter and a sum or average use the same field,
the reader accumulates matching integers in batches. It still counts
every input record when reporting the position of a malformed row.

An escaped key or a nested value can require the general JSON decoder.
After a batch miss, the reader checks lines individually. The next
complete compact object lets it resume batching on the following line.
Strict errors still report the physical line and column.

For a strict `get`, the first matching record can supply a spelling
suggestion. If it lacks the requested field, `get` looks for another
match to distinguish a singleton error from a null in a table. Use
`get --optional FIELD` to return null without that extra read.
For example, both of these queries consume the entire file.

```sh
from-ndjson --strict examples/pipelines/requests.jsonl | math sum ms
from-ndjson --strict examples/pipelines/requests.jsonl | count
```

The results are 126 and 6. Omitting `--strict` skips malformed NDJSON
lines. A streamed JSON query fails if it reaches a malformed array element.

For a direct `take`, `first`, `last`, `skip` or `drop` followed by a bare
`count` or `length`, Jsh can compute the result without storing the selected
rows. For example, `from-csv sales.csv | last 1000000 | count` validates
the entire file and returns at most 1000000. A streaming `take` or `first`
still stops at its limit.

With a numeric reduction after a slice, missing and nonnumeric cells still
occupy positions in the window. A streaming `last N` or `drop N` can retain
up to N projected cells in place of full records. On a buffered JSON array,
large tail requests can count and revisit the bytes to locate that window.
Returning the tail records themselves still requires space for those rows.

`to-ndjson` writes one compact JSON value per line. A final in-process
stage can publish rows to a pipe or terminal as they arrive. A later error
still fails the command. Regular file output, `to-json` and `to-csv` stage
the result before publication. `save` checks the upstream result before
opening its destination, so an input error leaves the destination intact.
Shell redirection (`>`) can truncate a file before the pipeline runs.
Destination write errors can still leave partial data.
Large staged results can spill to temporary files. With a finite file size
limit, Jsh splits temporary data into parts that fit the limit. A very small
limit, scarce file descriptors or more than 16 parts per staging buffer
can require extra memory. The limit on the destination still applies.

Use `save --append events.jsonl` or `save -a rows.csv` to append typed rows.
CSV appends to a nonempty regular file require the same ordered header and
write it only once. Both formats supply a missing line separator. Preformatted
byte input to these two formats passes through unchanged.

### Joining a stream to a lookup file

Use `join-by FIELD FILE` to match an input column against a CSV, JSON or
NDJSON lookup table. For example, group the sample requests by owning team
from the repository root in jsh.

```sh
from-ndjson --strict examples/pipelines/requests.jsonl \
  | join-by service examples/pipelines/owners.csv \
  | summarize --by team count sum ms | sort-by -r sum_ms | to-table
```

The platform team owns the API and web services, with four requests totaling
76 ms. Discovery owns search, with two requests totaling 50 ms.

| Options after the file | Result |
|---|---|
| none | Emit a row for each match, in input order and then lookup order. |
| `--left` | Also keep unmatched input rows unchanged. |
| `--semi` | Keep each matching input row once, with its original columns. |
| `--anti` | Keep only unmatched input rows, with their original columns. |
| `--right-key NAME` | Use a different key name in the lookup file. |
| `--prefix TEXT` | Prefix the added columns in an inner or left join. |

Use one join mode at a time. Keys use typed identity, so the string `"1"`
does not match the integer `1`. Null keys and missing input keys never match.
Both sides must contain records and each lookup row must have the key.
The added columns exclude the lookup key. A duplicate column is an error.
For example, use `join-by user_id users.csv --right-key id --prefix user_`
to add `user_name` alongside an existing `name` field.

Put the smaller table on the right. The shell reads the complete lookup
file before pulling matches from the left. It keeps matching data in memory,
or just the distinct keys with `--semi` and `--anti`. CSV and strict NDJSON
(`.jsonl` or `.ndjson`) are indexed incrementally. A `.json` lookup uses the
whole-document reader. Downstream `take` can stop between duplicate matches.

### Transforming and summarizing rows

`summarize` accepts repeated `--by FIELD` keys and any combination of `count`,
`count-nonnull FIELD`, `count-distinct FIELD`, `first FIELD`, `last FIELD`,
`sum FIELD`, `avg FIELD`, `min FIELD`, `max FIELD`,
`median FIELD`, `p0 FIELD` through `p100 FIELD`, `product FIELD`,
`variance FIELD` and `stddev FIELD`.
With no measures it counts rows.
Output names are `count` and `OP_FIELD`. Groups appear in first-seen order
and retain typed keys.
A missing group key shares the null bucket. Numeric measures skip missing
or nonnumeric values and yield null when they have no numeric samples.
Variance and standard deviation use the population convention.
Memory grows with the number of groups and measures. An integer product
outside the signed 64-bit range reports an error.

Use `count` for rows, `count-nonnull FIELD` for values other than null,
and `count-distinct FIELD` for the exact number of different non-null
values. Both field counts skip missing keys and return zero on empty input.
Empty strings and `false` count as values. Distinct counts use the same
typed identity as `unique`, so `1`, `1.0` and `"1"` count as three values.
Each group stores one key per distinct value. Use `--runs` on clustered
data to release these keys at the end of each run.

```sh
from-ndjson --strict examples/pipelines/requests.jsonl \
  | summarize --by service count count-nonnull ms count-distinct status | to-table
```

For an exact percentile, use `math p95 ms` or include `p95 ms` in a
summary. For N numeric values in ascending order, `pK` selects the value
at one-based rank `max(1, ceil(K × N / 100))`. With two observations of
20 and 40 ms, `p50` returns 20, `median` returns 30 and `p95` returns 40.
The standalone `math` commands fail when there are no numeric samples.
Within each group, all percentiles and the median for a field share one
buffer of numeric samples. `--runs` releases that buffer at the end of each
contiguous group.

```sh
from-ndjson --strict examples/pipelines/requests.jsonl \
  | summarize --by service count p50 ms median ms p95 ms p99 ms | to-table
from-ndjson --strict examples/pipelines/requests.jsonl \
  | where status -ge 500 | math p95 ms
echo '[{"sku":"A","factor":2},{"sku":"A","factor":3}]' \
  | from-json | summarize --by sku product factor | to-table
```

`first` and `last` use the first and last **row in input order** for each
group. They preserve the selected value's type, including a list or record.
If the field is missing on that row, the value is null. Empty input gives
null for both fields in a global summary and no rows in a grouped summary.
For a time series, sort by time first if the rows are out of order.

```sh
from-ndjson --strict examples/pipelines/requests.jsonl \
  | summarize --by service first status last status count | to-table
```

For data already clustered by key, `summarize --runs --by FIELD` keeps the
current group and reads one row ahead to detect its end. A later recurrence
of the same key starts a new group. For example, the six sample requests
below produce five runs because only the last two requests are adjacent
requests to the same service. Omitting `--runs` produces three global groups.

```sh
from-ndjson --strict examples/pipelines/requests.jsonl \
  | summarize --runs --by service count sum ms | to-table
```

Structured deduplication keeps value types and nested structure intact.
`1`, `1.0`, `"1"`, `null`, and `""` remain distinct. `unique`,
`unique --count`, and `histogram` preserve the first representative of each
value. Record field order is part of that identity; floating positive and
negative zero share one identity. With a field argument, `unique field`
distinguishes a missing field from `null`, while `histogram field` counts
missing fields in the `null` bucket.

`range`, `skip`, `enumerate`, `wrap`, `flatten`, `select`, `reject`, `compact`,
`default`, `unique` without counts, `rename`, `into`, `format` and `str` can
preserve lazy input. Streamed records display one per line.
Append `to-table` for an aligned table or `to-json` for JSON. Table output aligns
Chinese, emoji, and combining characters by their terminal display width.

`first`, `last`, `take`, `skip`, and `drop` default to one item and reject
invalid or negative counts. `compact a b` requires both fields to be present
and non-null. `default 0 a b` fills missing or null values in both columns,
preserving existing values including `false` and zero.

`reject debug trace_id` removes both fields in one pass over each record,
preserving the order of the other fields. Missing and repeated names are
harmless. A following `take` can stop a streamed input early.

`count`, `length`, `reduce`, and the simple `math` aggregates consume streams
without retaining every input row. `last N` retains only the final N rows.
`math variance` and `math stddev` update running moments in constant space.
`math median` and `math p0` through `math p100` retain the projected numeric
samples. A global `sort` or `sort-by` followed by `take N`, `first N`
or `last N` can keep just the requested rows when N is known safely in
advance. `skip M | take N` can bound this to M + N. The optimizer can look
through column projections and reversal, so `sort-by score | reverse |
select name score | take 5` retains at most five rows in the sort. Reversal
also reverses ties. Use `sort-by -r score` to keep ties in source order.
Sorting still reads the whole source, including for `take 0`. A single-key
`sort-by score | get score` can store just the keys, using eight bytes per
integer before vector capacity and output costs. With NDJSON, CSV and
buffered or streaming JSON arrays, bounded sorts can delay decoding full
records until a row survives the window. The sort retains at most 16 MiB
of encoded candidates. Larger candidates can be kept as decoded values, so
total memory still depends on the window size and record contents.

Field predicates (`where field op value`), `chunks N`, and
`window N [--stride S]` also preserve streams. Chunk and window iterators retain
only O(N) input rows, produce output on demand, and do not read the source when
followed by `take 0`. Chunks include a final short group; windows contain only
complete groups. Sizes and strides must be positive integers.

`headers` consumes the first list for column names, then reads streamed rows
on demand. For example, `range 0..10000000 | chunks 2 | headers | first 1`
reads just two pairs. A short row gets nulls for missing cells. Errors in
rows past the requested prefix are never evaluated.

`merge` with a JSON object adds or replaces fields in each input record.
For example, `range 1..100000 | wrap n | merge '{"ok":true}' | first 1`
reads just the first row. With a JSON array, `merge` pairs rows by position
and stops when either side ends. In forked pipelines, jsh can limit
upstream reads for a known JSON array. Object merges and dynamic arguments
may still read ahead and report errors.

Use `from-ndjson --strict events.ndjson | columns` to inspect the first
record's field names, or replace `columns` with `values` for its cells in
the same order. Both commands stop after one row on a lazy input. An
invalid first row still fails, but later unread rows are unchecked.
`from-json events.json | columns` validates the entire JSON array.
A preceding `sort-by` still reads every row to find the winning record.

Immediately after `from-csv`, a predictable `select` or `reject` resolves
its field positions against the header once. Jsh still checks quoting,
UTF-8 and record width in discarded fields. It converts only retained cells
to typed values. For example, `from-csv logs.csv | select path ms | take 10`
keeps two cells per row and can stop after ten rows.

`rename old new` keeps the field in place. If both names are present,
the earlier field determines the position and the later field supplies
the value.

`any` and `all` stop at the first deciding result or predicate error;
`is-empty` needs at most two input items to preserve its singleton-empty rules.

`transpose` turns each input field into a row. Field names follow their
first appearance in the input. Missing cells become null. The default labels
are `column`, `row0`, `row1` and so on. You can replace them from left to right.
For example, this prints one row with `metric` set to `ms`, `before` to 8
and `after` to 5.

```sh
printf '%s\n' '[{"ms":8},{"ms":5}]' | jsh -c 'from-json | transpose metric before after | to-json'
```

The command reads the whole input before emitting rows. It moves cells into
their columns as it reads, then fills gaps in the output table.

Integer `math sum` uses an exact i128 accumulator and requires the final result
to fit in i64. For finite inputs, `sum` and `avg` in both `math` and
`summarize` accumulate the decoded binary values exactly and round once
at the end. For example, `[1e50, 1, 1e100, -1e50, -1e100]` sums to 1 in
any order. Decimal fractions such as `0.1` are already rounded to binary64
when parsed. A sum whose terms span too many bits for the inline
accumulator uses an extra 560 bytes per active total.

`math min`/`max`, relational predicates, and sorting compare integers and floats
without first rounding the integer to f64. By default (ascending),
`sort`/`sort-by` order nulls first,
then numbers (including numeric strings and booleans), then other values by
text; NaNs form a stable group at the end of the numeric category. Descending
sort reverses this order. Both directions preserve the input order of equal values.
`sort-by group name` orders by `group` first and breaks ties by `name`.
Use `-r` or `--reverse` for descending order and `--` before a field name
such as `-r`.

Pure closure expressions reuse their parsed form across rows and read captured
values without copying the entire scope. Integer arithmetic in typed closures
stays exact within `i64`; overflow reports an error. Division returns an integer
when exact and a float otherwise. This differs from the wrapping arithmetic of
the Bash-style `$((...))` syntax. Expression bodies are limited to 1,024 tokens
and 128 nesting/evaluation levels.
`par-each` shares that parsed expression across workers, preserves input
order and uses the same parameter bindings as `each`. Use `-t N` to cap the
workers (1–64). Full consumers can process bounded batches. For a stream
with a short chain such as `{|n| $n * 2 + 1}`, both mappers can apply up
to four operations with literal integer right operands directly. Each
intermediate step retains the usual overflow and division rules. Prefix and
live consumers use one row at a time to avoid speculative reads. Shell
command bodies run sequentially in the foreground. In a pure in-process
pipeline, `PIPESTATUS` contains one status per stage. A failure marks its
originating stage and every stage depending on it.

`str length` counts Unicode scalar values. Choose `--bytes`, `--graphemes`
or `--width` for UTF-8 bytes, grapheme clusters or terminal columns.
`str reverse` keeps grapheme clusters intact. `fill --display-width -w 20`
pads to 20 terminal columns even for wide emoji or combining marks.

Text pipelines also support zero-based field templates, and the line-based
`uniq` builtin preserves blank lines when collapsing adjacent duplicates (an
installed `uniq` program takes precedence; `builtin uniq` selects the builtin):

```sh
printf 'Ada 36\nLin 28\n' | jsh -c 'map "{1}: {0}"'
printf '\n\nalpha\nalpha\n' | jsh -c 'builtin uniq -c'
```

Check whether the surrounding environment can provide startup compatibility,
persistent state, trusted helpers, and optional AI without starting a shell or
making a network request:

```sh
jsh doctor
jsh doctor --json
jsh doctor --strict                 # exit 1 when any warning is present
jsh doctor --rcfile ./team.jshrc    # inspect an explicit startup file
```

## Builtins that share a name with a system program

A few jsh builtins carry the name of a program most systems install. jsh runs
the builtin only for its own forms; every other invocation runs the program
found on `PATH` with the same arguments, stdin, stdout, stderr, and exit
status, so `printf 'b\na\n' | sort`, `sort -t: -k2 file`, `date +%F`, and
`uniq -d` behave exactly as they do in Bash.

| Name | The jsh builtin runs for | For example, the program runs for |
|------|--------------------------|-----------------------------------|
| `sort` | typed input | `sort file`, `cmd \| sort -u`, `ls -l \| sort -k5n` |
| `date` | `date now`, `date format FMT`, typed input | `date`, `date +%s`, `date -u -d @0` |
| `split` | `split row SEP`, `split column SEP ...`, typed input | `split -l 100 file part_` |
| `last` | typed input; `last [N]` over piped or redirected text | `last`, `last -n 5`, `last root` |
| `zip` | `zip '[json list]'`, typed input | `zip -r out.zip dir` |
| `merge` | `merge '{json}'`, typed input | RCS `merge mine base theirs` |
| `rename` | typed input | `rename .htm .html *.htm` |
| `http` | `http get\|post\|put\|delete URL ...`, typed input (`ai` builds only) | HTTPie: `http GET example.org` |
| `sum` | numeric arguments: `sum 1 2 3` | `sum file`, `cmd \| sum` |
| `uniq` | nothing; the builtin is a fallback | every invocation |
| `context` | `context list\|show\|last-failed\|summary\|help` | ConTeXt: `context paper.tex` |
| `open` (macOS) | one file operand | `open .`, `open -a App`, `open https://...` |

*Typed input* means the command is piped directly from a jsh value command
that runs as a builtin, such as `from-json`, `open data.json`, `range`, or
`where` (commands inside a loop, brace group, or function in that stage are
ordinary shell code and do not count).
Text never counts, wherever it comes from: an external command, a classic
builtin, a file, here-doc or here-string redirection, or the `to-*`
serializers. `ls` and `ps` count as the system programs here, so `ls | sort`
sorts names, while `ls | where ...` still gets the structured listing. Thus
`from-json | sort` sorts values and `cat data.json | sort` sorts lines.

- `command sort` always runs the program; `builtin sort` always runs the builtin.
- When no program of that name is installed, the builtin keeps its behavior.
- `type` and `command -v` report what an ordinary invocation runs, and
  `help NAME` documents each command's rule.
- The decision is made before any input is read, so the program reads its
  stdin directly and streams.

## Command line

```text
jsh [OPTIONS] [SCRIPT [ARG ...]]
jsh [OPTIONS] -c COMMAND [NAME [ARG ...]]
jsh context <list|show|last-failed> [OPTIONS]
jsh doctor [--json] [--strict] [--rcfile FILE]
```

Important options:

- `-c, --command COMMAND` executes a command string. As in Bash, the following
  `NAME` becomes `$0`, and later values become `$1`, `$2`, and so on.
  Without `NAME`, `$0` keeps the original invocation, including any path
  prefix such as `./`.
- `--argv0 NAME` sets `$0` for a script file. For example,
  `jsh --argv0 worker -- ./job.jsh item` reads `./job.jsh` with `$0`
  set to `worker` and `$1` set to `item`.
- `-s, --stdin` reads a program from standard input. Here `$0` also keeps
  the invocation, and the first supplied argument becomes `$1`.
- `-a`, `-e`, `-f`, `-u`, `-x`, `-C`, `-E` and `-T` set the corresponding
  shell options before the first command. Use `+` to turn an option off.
  The named forms include `-o pipefail` and `+o pipefail`. Short options
  can precede, follow or share a cluster with `-c` and `-s`. For example,
  `-euc` and `-c -eu` both enable errexit and nounset. Use `--` to end
  option parsing before the first operand, as in `-s -e -- -x`. With
  `-cs` the command string wins and both mode letters appear in `$-`.
  The long form `--command` takes the next word literally. After
  `--stdin` and an optional `--`, all words are positional arguments.
- Use `-O NAME` and `+O NAME` to enable or disable a supported `shopt`
  setting before the first command. For example, `jsh -O lastpipe -c
  'printf "ok\n" | read result; echo "$result"'` prints `ok`. The shell
  applies `shopt` settings in order after processing regular shell flags.
  Both forms require a name. `-O extdebug` enables jsh's own tracing
  without loading bashdb.
- `-n, --noexec, --check` parses input without executing it. It reads the
  complete source and releases parsed commands as it goes, including
  commands inside a function. A syntax error returns status 2.
- `-i, --interactive` requires an interactive terminal editor and cannot be
  combined with syntax-check mode or an explicit command, script, or stdin.
- `--norc` skips the interactive startup file.
- `--rcfile FILE` selects an explicit interactive startup file.
- `--session ID` restores and persists a named interactive terminal session.
- `--help` and `--version` report the binary's interface and version.
- `doctor [--json] [--strict] [--rcfile FILE]` performs a read-only environment
  check. JSON reports carry `schema_version` and `healthy`; strict mode exits 1
  on warnings. Persistence checks include the execution journal's fixed lock
  sidecar. Reports describe credential presence, never values, and report
  malformed or unsupported Agent capability negotiation without echoing the
  supplied capability token.

Long options that take one value also accept `=` syntax, including
`--command=...`, `--rcfile=...`, and `--session=...`. Repeating `--rcfile` or
`--session` is an error rather than silently replacing the earlier value.

The startup-file options `--norc`, `--rcfile` and the session ID only affect
interactive editing. Use the following invocation to stop a script on
an unhandled failure, including a failure before the last pipeline stage.

```sh
jsh -euo pipefail -c 'printf "%s\n" "$1" | tr a-z A-Z' task ready
```

A fresh CLI process can skip environment import for empty input or a single
`echo`, ordinary `printf`, `:`, `true`, `false` or a simple `test` or `[` expression.
For example, `jsh -c '[ "$1" -ge 21 ]' guard 42` returns success without
loading shell variables. Checks of variable or option state such as
`test -v name` or `test -o nounset` use the full shell. Jsh checks the entire
command string, script or standard input first. It can also skip building
a syntax tree for a single builtin with words separated by spaces or tabs.
This covers a shebang, header comments, literal words, individually quoted
arguments, an optional trailing semicolon and trailing blank lines. A
comment after the last argument can end the line. A whole double-quoted
argument can be `"$0"`, `"$#"` or a supplied `"$1"` through `"$9"`.
A final `"$@"` reuses the argument strings. Formats such as `printf "%s\n" "$@"`
can take the same shortcut when double quoting leaves the backslash intact.
Jsh can join double-quoted values such as `"$1:$2"`, `"$HOST:$PORT"`
or `"${HOST}:${PORT}"` without constructing a syntax tree.
This shortcut handles up to eight
plain parameters per joined word and eight inherited lookups across
the command. During single-threaded CLI startup Jsh resolves the
inherited names in each such word together in one scan, without copying
unrelated values. For duplicate names it uses the last valid UTF-8 value.
Embedded callers use an owned snapshot.
Typed paths and more complex words go through the parser. Unset
variables, names initialized by the shell, parameter operators,
substitutions and unquoted expansions still use normal dispatch.
So do assignments, redirections, `printf -v`,
`printf %n` and supervised Workspace commands.
Syntax checks of a bare script name use the same
current-directory and PATH search as execution.

A fresh CLI can also run a complete numeric stream query without
importing shell variables. For example, to total the duration of failed
requests in a file, run

```sh
jsh -c 'from-ndjson --strict examples/pipelines/requests.jsonl | where status -ge 500 | math sum ms'
```

This applies to `from-ndjson`, `from-csv` and `from-json --stream`,
an optional field comparison with `where`, and a final `math` reduction,
`count` or `length`. Jsh checks all stages and their signatures before
opening the input. A one-line query of at most 4,096 bytes with up to
four arguments per stage can skip the syntax tree. This works with
plain words, single-quoted literals and double-quoted scalar parameters.
A double-quoted parameter can expand to a value containing spaces
or a pipe without splitting the argument. A pipe written directly
inside a quoted reader argument takes the normal parsing path.
For example, this prints `40` with the sample input.

```sh
jsh -c 'set -euo pipefail; from-ndjson --strict -- "$1" | where status -ge "$2" | math sum "$3"' query examples/pipelines/requests.jsonl 500 ms
```

A single literal `set` command enabling only `-e`, `-u` or `-o pipefail`
can precede an eligible builtin or query. Separate it from the command
with a semicolon or a newline. Unset parameters, substitutions,
redirections and other commands use normal execution. A malformed line
under `--strict` still fails the entire query.

Both shortcuts work with `-e`, `-u` and `-o pipefail`, including combinations
such as `jsh -euo pipefail ./report.jsh`. Other startup options, including
`-x`, keep normal dispatch. Short scripts stay in a 512-byte buffer until
EOF or until it fills. Further reads preserve the initial bytes, including
UTF-8 sequences split across reads.

A Bash-style function can use a subshell, arithmetic expression or
conditional as its body. For example, `function show (cd "$1" && pwd)`
leaves the caller's directory unchanged. In `function increment ((n += 1))`
the parentheses belong to the expression. A predicate such as
`is_log() [[ "$1" == *.log ]]` returns the test status when called.

With `-x`, Jsh writes the trace prefix, command and newline together.
When stderr is a pipe, lines no longer than `PIPE_BUF` bytes remain intact
even when several stages run at once. Their order can vary. A full trace
destination no longer turns a successful command into a shell panic.

CLI errors and syntax errors exit with status `2`. Command-not-found and
missing-script failures use `127`; commands or scripts that cannot be
executed or read use `126`.

Redirection errors stop the affected command before its body runs and report a
nonzero status. This includes builtins, functions, typed functions, compounds,
and external programs. File targets must expand to exactly one path; quote
variables that may contain spaces. Redirect-only commands such as `> output`
create or truncate the file. Temporary descriptors are restored after the
command, including descriptors that were originally closed, and nested
redirections cannot overwrite internal restoration descriptors.

`set -C` / `set -o noclobber` protects existing regular files from `>` and `&>`;
use `>|` (also `N>|`) for an explicit overwrite, or `>>` to append. Here-documents
preserve blank lines, carriage returns, and their final newline. Their backing
files are private and unlinked before data is written. Structured scalar output
is flushed to its own destination before descriptors are restored, and delayed
write errors become command failures.

`exec [-cl] [-a name] [--] command [args...]` replaces the current process and
keeps its PID. `-c` clears the replacement's environment, `-a` sets its argument
zero, and `-l` prefixes that argument with `-`. With no command, successful
`exec` redirections remain active in the shell. Failed process replacement
terminates a noninteractive shell unless `shopt -s execfail` is enabled.
Subshells still exit on failure. When a failed `exec` ends the shell,
an explicit path such as `./missing` discards its `EXIT` trap while
a missing bare command retains it. Jsh searches `PATH` before applying
`-c`. Once it finds an executable, a missing interpreter stops the search.

On Linux, `exec` returns 126 for a readable executable script whose `#!` line names
a missing interpreter, matching Bash 5.3. This includes a Windows line
ending that makes a carriage return part of the interpreter name.
The diagnostic displays the carriage return as `^M`. Set
`JSH_EXEC_COMPAT=5.2` to keep Bash 5.2's status of 127 for this case.
This setting also selects the older background signal behavior described below.
A missing program or a dangling link still returns 127.

If the kernel reports an unrecognized executable format, the CLI can
run an executable text file without a shebang as a Jsh script. It keeps
the arguments and any `-a` name. Embedded applications and calls with
non-UTF-8 operands retain the `/bin/sh` fallback. An unreadable script
at this stage exits with 126 even under `execfail`. Native programs
with execute-only permissions can still run.

`{name}>file`, `{name}<file` and `{name}>&N` open a descriptor numbered 10 or
higher and store its number in `name` (an array element such as
`{COPROC[1]}` works too); `{name}>&-` closes it. As in Bash, such descriptors
stay open after the command until the script closes them. `N>&M-` and `N<&M-`
move descriptor M to N; the moved-from descriptor stays closed afterwards.

With `set -e`, an unhandled failure in a `for`, arithmetic `for`, `while`, or
`until` body unwinds immediately. Direct compound commands retain the final
`&&`, `||`, or `!` exemption, and tested functions/loops keep conditional
suppression. `eval` and sourced programs propagate exit/return/error control;
loop-condition `break` and `continue` are consumed by their own loop.
`break N` and `continue N` act on the Nth enclosing loop of the current
function (the outermost when N is larger); a count below 1 is an error.

`test` and `[` return `0` for true, `1` for false, and `2` for an invalid
expression. `[` requires its final `]`; `test` treats `]` as ordinary data.
Both, like `[[ ]]`, accept `-v NAME` (also `NAME[SUBSCRIPT]`), `-o OPTION`, the
file tests `-a -b -c -d -e -f -g -G -h -k -L -N -O -p -r -s -S -t -u -w -x`
and `-nt`/`-ot`/`-ef`. Inside `[[ ]]`, a quoted right operand of `==`/`!=` is
matched literally (`[[ $x == "a*" ]]`). Quoted parts of an `=~` operand are
literal text inside the regex. The operands of `-eq`, `-lt` and the other
integer comparisons are arithmetic expressions (`[[ 1+1 -eq 2 ]]`, and
`010` is octal). `test` reads them as decimal integers.

Inside `[[ ]]`, `&&` and `||` skip expansion of unselected tests. With
`set -u`, `[[ ! -v path || -f "$path" ]]` is safe when `path` is unset.
A selected test sees earlier side effects. For example,
`[[ $id =~ ^job-([0-9]+)$ && ${BASH_REMATCH[1]} -gt 0 ]]` can use the
capture immediately. A malformed regex returns status 2. `set -x` prints
only the tests that actually ran.

`-v` checks an element without collecting all the keys. For an indexed
array, `[[ -v a[i+1] ]]` evaluates the index, including any side effects.
An unset index variable under `set -u` is an error. For an associative
array, `0+1`, `@` and `*` are literal keys. Use `[[ -v map[$key] ]]`
to check a key stored in a variable.

Parameter default and alternate words are evaluated only when selected, so
`${value:-$(command)}` does not run `command` when `value` is nonempty.
String lengths (`${#value}`) and substring offsets (`${value:1:2}`) count
Unicode characters, including for strings containing Chinese or emoji.
Integer arithmetic wraps at 64 bits, including boundary additions, shifts,
increments, `**` and division of the minimum signed integer by `-1`.
Arithmetic `&&`, `||`, and `?:` only evaluate the selected operands; skipped
branches cannot change variables or cause division-by-zero errors. Malformed
arithmetic reports a failure instead of silently substituting zero.
As in Bash, `$((...))`, `((...))`, `for ((...))` and array subscripts expand
`$var`, `$(...)` and nested `$((...))` in their text before evaluating it, a
variable whose value is itself an expression is evaluated recursively (up to
1024 levels), constants accept `base#digits` for bases 2 to 64, and `let`
evaluates each argument. `let NAME = EXPR`, with a bare `=`, remains jsh's
typed binding.

`printf` supports field flags, width and precision, dynamic `*` fields, and
`%s`, `%b`, `%c`, `%S`, `%C`, `%n`, `%q`, `%Q`, `%d`, `%i`, `%u`, `%o`, `%x`, `%X`,
`%f`, `%F`, `%e`, `%E`, `%g`, `%G`, `%a`, `%A` and `%(FORMAT)T`. Formats repeat over
remaining arguments. `%b` decodes escapes and stops output at `\c`.
With zero field width and no precision, it writes decoded bytes
directly into the output buffer. `%q` quotes its argument
for reuse as shell input, as bash does (`''`, backslash escapes, or `$'...'` for
control characters). `%Q` applies precision to the input
before quoting. For example, `printf '%.2Q' 'a b'` prints `a` followed by a
backslash and a space. With `%.2q` the space falls outside the two output
bytes. `%(FORMAT)T` formats an epoch time with strftime in the local time zone
(`TZ` is honored). Use `-1` or a missing argument for now, and `-2` for the
shell's start time, including time spent waiting for input.
Balanced parentheses are allowed inside the format. For example,
`TZ=UTC printf '%(%Y-%m-%d (%H:%M:%S))T\n' 0` prints
`1970-01-01 (00:00:00)`. The apostrophe flag in `%'d` is accepted.
The C and C.UTF-8 locales print numbers without grouping separators.

By default `printf` follows Bash 5.3 for these conversions. Set
`JSH_PRINTF_COMPAT=5.2` in the environment or before one call to select
Bash 5.2 behavior. Run `help printf` for a reminder.

- `%.*Q` takes the precision from an argument. Bash 5.2 consumes this
  argument but ignores its value. In the default mode, `%#q` and `%#Q`
  request single quotes.
- An explicit empty numeric argument or an overflowing integer reports
  an error and sets a failing status. Missing numeric arguments still
  default to zero. In 5.2 mode an empty number is zero and integer
  overflow can produce a warning with status zero.
- In UTF-8 locales `%lc` and `%C` select one character, and `%ls` and
  `%S` measure width and precision in characters. `%n` still counts
  bytes. In `C` and `POSIX` locales `%lc` and `%ls` retain byte behavior.
  Use `%c` and `%s` for bytes. In those locales `%C` accepts ASCII
  and `%S` requires zero precision. In 5.2 mode `%lc` and `%ls` use
  bytes in every locale, and `%C` and `%S` are unsupported.
- Length modifiers `h`, `l`, `L`, `j`, `z` and `t` do not narrow integer
  arguments. For example, `printf '%hhd' 65537` prints `65537`.

Use `printf --` before a format beginning with `-`.
`printf -v NAME` (or `NAME[SUBSCRIPT]`) assigns up to the first NUL and
limits formatted output to 64 MiB. Standard output retains embedded NULs.
A bad or missing conversion leaves the formatted prefix in the variable.
`%n` takes a variable name and assigns the byte count so far, including
NULs. The count starts at zero each time the format repeats. For example,
`printf -v line '[%s]%n' hello bytes` sets `line` to `[hello]` and `bytes` to
`7`. A malformed `*` operand such as `6x` uses its numeric prefix, reports
an error and continues formatting with a failing status.
Integer operands, widths and precisions accept binary notation such as
`0b101`. A direct temporary assignment like `n=tmp printf 'abc%n' n`
leaves `n` set to `3`. The same rule applies to `printf -v`.

In the `C` and `POSIX` locales, `%q` and `%Q` quote non-ASCII bytes with
three-digit octal escapes. Precision on `%Q` limits the bytes of the
input, while precision on `%q` limits the quoted output.

For a large indexed array, `printf '%s\n' "${rows[@]}"` can write
directly from the stored strings. This also works with literal text
and several plain `%s` conversions. A prefix assignment, redirection,
xtrace or stateful format uses ordinary expansion.

Width and precision are capped at 1,048,576 per field. Floating-point
input and output use the platform's `long double`. Precision, range and
the leading digit of a hexadecimal float can vary by target. For example,
`printf '%a\n' 1` prints `0x8p-3` on x86-64 Linux with glibc.
Precision on `%s` counts bytes. As in Bash,
`%c` writes just the first byte, even for a multibyte character. A scalar
assigned by `printf -v` retains incomplete UTF-8 for direct use in
`printf '%s' "$x"`, `echo`, plain copies like `y=$x`, exported values and
external arguments. A format assembled from a quoted scalar also keeps
these bytes alongside conversions, escapes and `%(...)T`. For numeric
operands starting with a single or double quote, `C` and `POSIX` locales
use the following byte. A UTF-8 locale uses the following character
or its first byte if decoding fails. Arrays, complex expansions and
other text operations
can still replace invalid bytes. Use a pipe or file for arbitrary binary
data. Output is streamed, and write failures return a failure status.
`echo -e` shares hexadecimal, octal and Unicode escapes and `\c` handling.
In C and POSIX locales, non-ASCII Unicode escapes stay in escaped form.
`shopt -s xpg_echo` or `jsh -O xpg_echo` enables escape processing by
default. With both `xpg_echo` and `set -o posix`, `echo` treats options
such as `-n` and `-E` as text and still interprets escapes.

```sh
jsh -c 'printf "%04d %.2f\n" 7 3.14159'
```

The `read` builtin accepts fractional decimal timeouts, such as
`read -t 0.5 value`. One deadline covers the whole read; timeout returns `142`
and assigns any partial input already received. `read -t 0` only checks input
readiness, without consuming data or changing variables. Without `-t`,
a positive `TMOUT` supplies the default timeout in seconds. An invalid or zero
`TMOUT` leaves the read untimed. Positive timeouts have no effect on regular
files. Invalid, negative, non-finite, and overflowing `-t` values fail before
reading. In a UTF-8 locale, `-n` and `-N` count characters. With `C` or
`POSIX` they count bytes, `-d` uses the first delimiter byte and each byte
of `IFS` can separate fields. For example, `LC_ALL=C read -rN1 byte` reads
one byte even if it starts a multibyte character. Plain scalar variables
retain the bytes for `printf '%s' "$byte"`. Arrays still store text.
`-n` also stops at the delimiter, while `-N` waits for the requested
count, EOF or timeout and assigns the input without field splitting.
`-d DELIM` ends the input at
`DELIM` instead of a newline (`-d ''` at a NUL byte), `-a NAME` assigns the
fields to an indexed array, and `-u FD` reads another descriptor. Fields are
split as in bash: leading and trailing IFS whitespace is trimmed, IFS
characters other than whitespace delimit possibly empty fields, and the last
name receives the rest of the line with its inner separators. Without `-r`, a
backslash quotes the next character and a backslash-newline joins lines. With no
names, `REPLY` gets the line untrimmed. At end of input `read` returns `1` but
still assigns what it read. `-p` prompts only when the input is a terminal.
The last count takes effect when `-n` or `-N` occurs more than once. Once
`-N` selects exact reads, a later `-n` changes the count and keeps that mode.
An invalid count fails before consuming input. Reading from a closed
descriptor fails without changing the destination variables.
On a terminal, `read -n 1` accepts a single key without waiting for Enter.
For redirected input, `read -Er name` accepts Bash 5.3's `-E` and reads
a raw line. Jsh accepts `-E`, `-e` and `-i` without invoking Readline.
A character count or custom delimiter temporarily disables line buffering.
The original terminal mode is restored on completion, timeout or interrupt.

One `read` collects at most 256 MiB. Each `mapfile` or `readarray` call
stores at most 256 MiB of text and at most 8,388,608 records on 64-bit
systems. The record limit also applies to empty lines. These commands
require a writable indexed array and check the target before reading.
When filling an empty array sequentially, `mapfile` can validate complete
records in the current buffer together. On a regular file,
`mapfile -t -s 1 -n 10 rows` skips the first record, loads up to ten and
leaves the next record for another reader on the same descriptor.
Dense loads without callbacks can use ASCII delimiters as record boundaries,
including when the delimiter is part of the value. A trimmed delimiter
uses at most one extra byte per record outside the text limit. A final
record without a delimiter can still use the sparse index. If a NUL
truncates a record before its delimiter and more records follow, Jsh
can switch to explicit offsets. For a dense regular file without a count
limit, the reader can use its remaining size to reserve up to 8 MiB of
text after validating a block. This hint does not change the input limits.
On Linux, when copying a validated block of at least 32 KiB, Jsh can ask
the kernel to prepare the full pages it is about to write. If that request
fails, the array continues to use ordinary writes.

With delimiter boundaries, the length and first and last values are available
directly. For occasional interior lookups Jsh searches from the nearer
end of a block of complete records. For scattered lookups in short records
it can index the delimiter count every 512 bytes and search only the
windows containing the requested boundaries. Heavy indexed reads and
general iteration can still build a shared offset table.
The lookup strategy does not change the returned strings.
A single `%s` followed by the same separator can write complete blocks.
Changing to another one-byte suffix, such as `\0`, uses at most 64 KiB
of scratch space. For more details, run `help mapfile`.

For example, to pass lines through the array, run

```sh
jsh -c 'mapfile -t rows || exit 1; printf "%s\n" "${rows[@]}"' < input.txt
```

This command adds a newline to an unterminated final line. To keep the
original line endings of a text file, use `mapfile rows` followed by
`printf '%s' "${rows[@]}"`. With no rows
the `printf` format still runs once. Indexed reads exclude trimmed
delimiters. Editing an element converts the records to individually
owned strings. Use `-n COUNT` with a positive
count to leave subsequent records available to the next reader.
With `read -a`, the check takes place after reading the line.
For sequential reads of a seekable regular file,
`read` can read blocks and rewind unused bytes before assigning variables.
Pipes, timed reads and character counts use exact reads. The next reader
continues where the previous call stopped. When multiple processes use a
shared file offset, synchronize them if each needs a complete record.

Patterns in `case`, `[[ ]]`, parameter expansion and file paths support
named classes such as `[[:digit:]]` and `[[:alpha:]]`. For example,
`${id//[[:digit:]]/X}` masks every ASCII digit. Extended patterns like
`[[ $id == +([[:digit:]]) ]]` work without enabling `extglob` in conditionals.
Class membership uses Unicode properties with ASCII digit and hexadecimal
classes. Results can differ from Bash under locale-specific collation.

Use `"${paths[@]##*/}"` to extract each basename, including names with
spaces. For trims and substitutions with literal text and unquoted stars,
Jsh searches for the literal parts in order. It prepares the pattern once
for the whole array. A star can match an empty string, so `"${x//*/new}"`
also replaces an empty, assigned value. Substrings such as `"${x: -3:2}"`
count Unicode characters from the end without building an offset table.

A prefix such as `A=one B=$A printenv B` expands left to right and exports
the values for that command. Its arguments and redirect targets see the
caller's variables. Without a command, assignments persist and redirect
targets see the new values. For example, `log=build.txt >"$log"` sets
`log` and creates or truncates `build.txt`.

An assignment-only command takes the status of its last command substitution.
For example, `out=$(false)` returns `1`. That status reaches `ERR` traps
and `set -e`. Inside the substitution, `exit` and an explicitly enabled
`set -e` stop the remaining commands before their output or status can
replace the failure. The parent shell's `errexit` and `ERR` trap are reset
there by default. Use `shopt -s inherit_errexit` and `set -E` to inherit them.

For a single input redirection, `text=$(<"$path")` reads the file without
forking. The filename expands in the calling shell. Command substitution
removes trailing line feeds and warns when it discards a NUL byte. Quote
the result to preserve whitespace. Here-documents inside substitutions
can have quoted delimiters and multiple bodies. A closing parenthesis in a
body does not end the surrounding substitution. The lexer allows up to
128 nested command substitutions.

Process substitution with `<(command)` or `>(command)` supplies a temporary
path for the current pipeline. Save `$!` immediately to keep the PID of the
last substitution started by the current shell. Use `wait "$producer"` to
collect its status. To keep the endpoint across commands, open it on a
descriptor with `exec` and close it explicitly when done. Close all writers
to `>(command)` before waiting so its reader can see end of file.

```sh
exec {fd}< <(printf '%s\n' first second)
producer=$!
read -r line <&"$fd"
printf '%s\n' "$line"
exec {fd}<&-
wait "$producer"
```

`trap` installs real signal handlers. A trapped signal's action runs between
commands, after a foreground command finishes, or when it interrupts `wait`
(which then returns 128 plus the signal number); a trapped `INT`, `HUP` or
`TERM` no longer terminates the shell. `trap '' SIG` ignores a signal in the
shell and its children, and `trap - SIG` restores the previous disposition.
Noninteractive CLI invocations respect inherited ignores for `HUP`, `INT`,
`QUIT`, `PIPE` and `TERM`. New traps for those ignored signals have no effect.
As in Bash 5.2, an explicit `trap - INT` can make the shell itself
interruptible again while `trap -p` and executed children still see the
inherited ignore. Jsh discovers other inherited ignores such as `XFSZ`
when a script first uses traps. An ignored `CHLD` reaches external commands
at exec time so the shell can still collect child statuses. The CLI
records `PIPE` before Rust startup. With a default disposition, a script
can catch `PIPE` and `trap - PIPE` restores termination on a broken pipe.
An inherited ignore remains visible in `trap -p PIPE` and survives `exec`.

Use `trap -P` to read just the action text, as in Bash 5.3. This example
prints `echo stopping` without running it.

```sh
trap 'echo stopping' TERM
trap -P TERM
trap - TERM
```

Give at least one signal name. Actions print in the requested order.
An ignored signal prints a blank line and an unset trap prints nothing.
Use `trap -p` separately for commands you can run to restore the traps.

With job control off, background programs and pipelines start with
`INT` and `QUIT` ignored. As in Bash 5.3, these temporary ignores also
reach the program in `true && program &` and survive an explicit
`exec` in a background job. Start Jsh with `JSH_EXEC_COMPAT=5.2` to
drop the temporary ignores in those two cases. Inherited ignores
and explicit `trap ''` settings apply in either mode.

In a background shell group, `trap - INT` restores the default interrupt
action for the shell and `trap - QUIT` keeps quit ignored by the shell.
Resetting a temporary ignore directly removes it for subsequent programs.
Resetting a handler installed over it restores the temporary ignore.
In `JSH_EXEC_COMPAT=5.2` mode, listing traps in a background group
can turn the temporary `INT` ignore into an inherited ignore, even when
the listing asks for a different signal. In the default 5.3 mode, listing
traps leaves that temporary setting alone.

Subshells and command substitutions reset caught signals and the `EXIT` trap
but still show the parent's traps to `trap -p` until they set their own; a
subshell runs its own `EXIT` trap when it ends. `ERR` fires after each failing
command outside a conditional context, `DEBUG` before each simple command and
`for`/`case`/`select`/`((` header, and `RETURN` when a function or sourced file
finishes. Functions inherit `ERR` under `set -E` and `DEBUG`/`RETURN` under
`set -T` or the per-function `declare -ft NAME`. A trap a function sets for
itself survives its return. Explicit `exit` runs `EXIT` once with the
function's arguments, locals and redirections in scope. Under `set -e` a
failed command in a function can leave the call stack visible to `EXIT`
after the main shell has unwound the local variables.
At the top level of a `-c` string, the shell restores the command's
redirections before running `EXIT`. After `eval` or `source`, an outer trap
sees the invoking command in `BASH_COMMAND`. A script's shebang counts as
line one.

`shopt -s extdebug` enables both trace flags. A nonzero `DEBUG` result
skips a pending simple command before word expansion. A `for` loop expands
its word list before the first iteration's trap. A result of 2 also returns
from the innermost function or sourced file. Each arithmetic `for` clause
gets its own `DEBUG` event. To find a function definition, run
`declare -F NAME` with `extdebug` on. The output includes the header line
and source when jsh has recorded them. Functions defined by `-c` use
`environment` as their source by default and `$0` with `JSH_EXEC_COMPAT=5.3`.
`shopt -u extdebug` turns off both trace flags.

`$LINENO`, `BASH_COMMAND`, `$_`, `FUNCNAME`, `BASH_SOURCE`, `BASH_LINENO` and
`caller` follow Bash's call stack, `local -` makes `set` options local to a
function, and `command_not_found_handle` is honoured. The `time [-p]` reserved
word reports a pipeline's real, user and system time on the shell's stderr using
`TIMEFORMAT`, keeping the pipeline's status.

### Function-local variables

Use `local` or `local -p` to list declarations in the current function,
including names without a value. A named query such as `local -p retries`
fails if only the caller has a local named `retries`. Use `local -` to
restore changes to `set` options on return. The query `local -p -` only
checks for a saved option set. For that query, Jsh defaults to the Bash 5.3
spelling `local -`. Set `JSH_EXEC_COMPAT=5.2` to get `declare -- -`.

Use `local -I name` to copy a visible variable into a new local. To make
inheritance the default for new locals, use `shopt -s localvar_inherit`.
This also applies to `declare` inside a function. It copies array elements
and attributes such as integer and export. A name reference contributes
its target's spelling without the reference attribute.

```sh
declare -i retries=2
retry() {
    local -I retries
    retries+=1
    echo "$retries"
}
retry             # 3
echo "$retries"   # 2
```

If a nested function unsets a caller's local, an outer binding normally
becomes visible. With `shopt -s localvar_unset`, that name stays unset
in the caller's scope until reassigned or the caller returns. Both
`localvar_*` options default to off. Use `unset -n ref` to remove a
reference itself. Use `unset 'a[@]'` to clear an indexed array and keep
its declaration. In an associative array, `@` is a literal key.

To inspect one variable, use `declare -p name`. With no operands,
`export -p` and `readonly -p` list variables with the corresponding
attribute. Supplying a name changes the variable, even with `-p`.
For example, `export -p mode=fast` sets and exports `mode`, and
`readonly -p mode` then prevents changes to its value.

A prefix on a declaration can persist in the caller. For example,
`x=one export x` exports `one`. In `x=one declare -x x+=two`, the
declaration appends to the temporary string and exports `onetwo`.
The command `x=one export x+=two` promotes the assignment's right-hand
side and exports `two`. Prefixes on unrelated variables remain temporary.
As in Bash 5.3, `declare` rejects changes to the type or case attributes
of a readonly variable. Use `JSH_EXEC_COMPAT=5.2` for the older behavior.
This setting also selects Bash 5.2's handling of a prefix assigned through
a function's local name reference. The temporary target can propagate to
the caller when the function returns. Unsetting it cancels that write.
If a prefixed declaration hides an existing local of the same name,
a callee that unsets the new binding can uncover the earlier one.

### Arguments in sourced files

For a bare name, `source` and `.` search the shell's current `PATH`, including
unexported changes. A readable regular file qualifies without execute
permission. By default a failed search also tries the current directory.
`shopt -u sourcepath` disables the search. POSIX mode disables the extra
current-directory fallback after a search. Use `source ./setup` to load the
local file even when `PATH` contains another file named `setup`.

Use Bash 5.3's `source -p lib:shared setup` or `. -p lib:shared setup` to
search only those two directories for `setup`. This works even with
`sourcepath` off. A trailing colon adds the current directory. An explicit
`./`, `../` or absolute path bypasses that search. In non-POSIX mode a
relative path such as `lib/setup` needs the leading `./` when using `-p`.

For a bare name with `sourcepath` enabled, an empty `PATH` selects the
current directory and `BASH_SOURCE[0]` includes `./`. Unsetting `PATH`
retains the bare spelling. `JSH_EXEC_COMPAT=5.2` also keeps that spelling
when `PATH` is empty. It does not disable `-p`.

`source file` and `. file` execute in the current shell and share its
positional parameters. A `shift` or `set --` in the file changes what
the caller sees. Supply arguments to give the file its own list for
the duration of the call. For example, `source -- -setup dev` loads
a file named `-setup` with `$1` set to `dev`. The value of `$0` stays
the same in both cases.

A shift of an explicit argument list is temporary. As in Bash 5.2,
an explicit `set --` in a top-level sourced file can replace the
caller's list even when the caller supplied arguments. Calling a
function or sourcing another file resets that replacement flag.
Inside a function, a source with its own arguments restores the
function's parameters on return.

One known difference concerns `-c` with a sourced file that calls a
function which sources another file. If `set -e` stops the inner file,
Bash 5.2.37 can report a `pop_var_context` error and leave the outer
source visible to `EXIT`. Jsh restores the top-level arguments and
call stack in this case.

`getopts` starts with `OPTIND=1` and `OPTERR=1`. Use `getopts --`
before the option string to end builtin option processing. A later
`--` in the arguments being scanned ends the caller's options.

`shift` accepts a decimal count after an optional `--`. A count larger
than `$#` returns 1 and leaves the arguments unchanged. Use
`shopt -s shift_verbose` to print a diagnostic in that case. Passing
extra operands after a valid number discards the rest of the current
input line. With `-c`, it ends the command string.

Use `alias -p` to print the current definitions in shell syntax. With
assignments on the same command line, the listing comes first. Use
`alias -- -g='git status'` to define a name that starts with a dash
and `unalias -- -g` to remove it.

`pwd -LP` resolves symbolic links and `pwd -PL` prints the logical path.
The last flag wins. Use `hash -p PATH NAME` or `hash -pPATH NAME` to record
a command location and `hash -l` to list entries with shell quoting.
The table is for inspection. Execution continues to search `PATH`.

## Startup and persistent state

Interactive shells import `~/.bashrc` by default for compatibility. Use
`--rcfile ~/.jshrc` for a native jsh startup file, or `--norc` for a clean
session. Non-interactive `-c`, script, and stdin execution do not implicitly
load interactive configuration or write interactive history.

In anvil, ember, frost, and forge, interactive `vim` uses the terminal's native
Vim buffer display. jsh restores the terminal-provided entry after startup files,
conda hooks, and session restoration replace `PATH`. User `vim` aliases and
functions still take precedence; `JTERM_VIM9_AUTO_GUI=0 vim file` uses ordinary
terminal Vim. Non-interactive execution keeps its existing command lookup.

A frontend that guarantees the bytes for legacy Enter can launch jsh with
`JSH_TERMINAL_ENTER=cr` or `JSH_TERMINAL_ENTER=crlf`. In `cr` mode, the next byte
belongs to the foreground command, including an intentionally empty input
line. In `crlf` mode, jsh waits for both bytes before submitting the command.
When a new PTY can receive either form, its launcher should clear any inherited
setting to use legacy compatibility handling. Complete keyboard escape sequences
for Enter work in every mode. The setting belongs to the current terminal and
is excluded from session snapshots.

History is stored at `~/.jsh_history`; named session snapshots live under
`~/.jsh/sessions`. New files are written with private permissions. History uses
a newline-safe JSONL format while retaining compatibility with the previous
tab-separated format. Session snapshots exclude process-specific variables and
names that look like credentials, tokens, passwords, or secrets.
Snapshots with read-only, traced or exported functions use version 2 to
preserve those attributes. Other snapshots retain version 1. This build
reads both versions. Older readers reject version 2.

Bookmarks (`~/.jsh_bookmarks`) and directory frecency (`~/.jsh_z`) coordinate
updates across new jsh instances. Each mutation acquires a bounded-wait lock,
reloads the shared file, applies only that operation, and atomically saves the
result. Concurrent additions accumulate and stale snapshots cannot resurrect
deletions. Existing text formats remain compatible; bookmark names and paths
keep leading and trailing spaces. Explicit add/remove commands report failures.
Read-only lists still use the current process snapshot, refreshed on its next
successful update or reload. Already-running older versions do not participate
in this locking protocol.

### Helper programs

A few features start a system program: `bash` for the `~/.bashrc` import and for
`source` of a script jsh's own parser cannot read, `git` for the prompt, and
`notify-send` for background-job notifications, plus `xdg-open` (Linux) or
`open` (macOS) for desktop file opening. jsh looks for these at fixed
absolute paths and never through `PATH`, which is mutable shell state any
sourced script can rewrite.

On a layout that does not use those paths — Nix, a Homebrew-style prefix, an
immutable root — say where the program is:

```sh
export JSH_HELPER_GIT=/run/current-system/sw/bin/git
export JSH_HELPER_BASH=/run/current-system/sw/bin/bash
export JSH_HELPER_NOTIFY_SEND=/run/current-system/sw/bin/notify-send
export JSH_HELPER_XDG_OPEN=/run/current-system/sw/bin/xdg-open
```

The variable name is `JSH_HELPER_` plus the program name uppercased, with `-`
becoming `_`. The path must be absolute and, after symlinks are resolved, must
be an executable file that no third party can replace — neither it nor any
directory above it may be group- or world-writable or owned by another user.
A path that fails those checks disables that integration and says so once; it
does not quietly fall back to a different binary than the one you named.

## Containers you just walk into

Typing `docker run -it ubuntu bash` gives you jsh, without anything being
installed in the container and without configuring anything anywhere:

```
$ docker run -it ubuntu bash
jsh: entering the container as jsh (read-only mount, nothing installed)
user@f8cb8dfe26b7 / ❯
```

The shell is a read-only bind mount of a static jsh over a path in the
container's `/dev`. That is a tmpfs the runtime creates, and one of the few
places in a container that both executes files and stays out of the image's
writable layer, so `docker diff` on the container is empty afterwards. A
container that is already running cannot be given a mount, so `docker exec -it
web bash` streams the same binary into that same tmpfs instead — still nothing
in the writable layer, and gone when the container stops.

It works on any image, including ones with no libc and no bash: a static binary
needs nothing from the image. Alpine, distroless, and Ubuntu all behave the
same, and the container starts as fast as it did before.

This only happens for a command that is plainly someone going in to look
around, and every rule fails closed:

| | |
|---|---|
| rewritten | `docker run -it IMAGE bash`, `docker exec -it NAME sh`, `docker run -it IMAGE` when the image's own default command is a shell — and the same for `podman` and `nerdctl` |
| left alone | no `-t`; a real command (`docker run -it img bash -c …`); an image with its own `ENTRYPOINT`; an explicit `--entrypoint`; a `--platform` this machine has no binary for; a remote `DOCKER_HOST`; any flag this shell does not recognise, since one of those could be hiding where the image name is |

`command docker …` runs exactly what you typed, and
`JSH_CONTAINER_SHELL=off` turns the whole thing off. The binary jsh injects is
itself, when jsh is a static build; otherwise the artifact
`scripts/jsh-remote.sh` stages, or whatever `JSH_CONTAINER_BINARY` names. When
none of those is static, nothing is rewritten — a dynamically linked shell
would fail inside the image with a "no such file or directory" naming a file
that is plainly there.

Once inside, jsh behaves like the shell it replaced: it reads the container's
own `~/.bashrc` and keeps its history in the container's home, exactly where
bash keeps `.bash_history`. Only the binary is a guest.

## ssh hosts you just walk into

The same idea works over ssh, where there is no mount to add but there has
always been a push:

```
$ ssh build-box
jsh: bringing jsh to build-box for this session (`command ssh` connects plain)
yj@build-box ~ ❯
```

An interactive `ssh destination` — no remote command, only session flags this
shell recognises (`-p`, `-i`, `-l`, `-o`, `-J`, …) — is routed through
`jsh-remote.sh` with the running binary as a candidate. It is lent directly
only when the destination has the same architecture; a different architecture
uses its matching release when one exists and otherwise falls back to shell
integration (or plain ssh when integration is unavailable), so an unsupported
host never blocks login. The destination keeps its own login shell; jsh's
dot-files and a cached copy of the binary land in your remote `$HOME`, so the
next connection skips the transfer. Anything else — `ssh host ls`, port
forwarding, `-N`, `-W`, a flag this shell does not know — runs exactly as typed,
as does `command ssh …`, and `JSH_SSH_SHELL=off` turns it off. Lending needs the
running jsh to be static, which the released Linux binaries now are.

## Remote hosts and containers

`scripts/jsh-remote.sh` runs jsh on a machine that does not have jsh installed.
It places a static musl build there, executes it, and takes it away again.
When the jsh running here is itself static — which a Linux install now is —
that binary is the artifact: nothing is fetched from anywhere, and the far
side runs exactly the version that sent it. Releases are the fallback for a
dynamically linked jsh or a different architecture:

```sh
./scripts/jsh-remote.sh build-box            # ssh
./scripts/jsh-remote.sh --docker my-service  # a running container
```

Completion, the prompt, history search, workflows, and the OSC 133 marks that
drive a terminal's Commands timeline all behave exactly as they do locally,
because the shell doing the work really is jsh.

The destination keeps its own shell. Nothing edits `.bashrc`, `.profile`,
`.zshrc`, `/etc/profile.d`, or the login shell in `/etc/passwd`; nothing needs
root or a package manager; and nothing is downloaded on the far side — the
release artifact is fetched and verified here by `install-jsh.sh --stage-dir`
and then pushed over the same connection, so an air-gapped host works too.

Two modes, because "install nothing" means two different things:

| | `--persist` (default) | `--incognito` |
|---|---|---|
| remote `$HOME` | keeps `~/.jsh_history`, `~/.jsh/`, and a cached binary under `~/.cache`, all private to your account | never written to |
| history across sessions | kept | discarded |
| repeat connections | skip the transfer | transfer each time |
| use it when | the account is yours | the account is shared |

`--incognito` points `HOME` and the XDG variables at a sandbox that is deleted
when the session ends, and sets `JSH_REAL_HOME` to the account's actual home.

That variable separates two questions that are normally the same one. `~`, `cd`
with no argument, the `~/…` abbreviation in the prompt and in completions, and
the startup file all follow `JSH_REAL_HOME`, because those are paths a person
writes. `$HOME` keeps pointing at the sandbox, because that is where programs
write — so history, session snapshots, bookmarks, and the frecency database
still cannot escape it. Set it yourself and the same split applies; leave it
unset, or set it to something that is not an existing absolute directory, and
nothing changes.

When a destination cannot execute a file at all — everything writable is
mounted `noexec` — there is still a middle tier, and it is the default. `bash
--rcfile` *reads* its argument and never runs it, and `noexec` refuses `execve`
while permitting `write`, so jsh can hand the destination's own bash a
throwaway startup file that emits the same OSC 133 and OSC 7 marks jsh does.
The terminal keeps blocks, cwd tracking and exit codes; jsh's completion and
structured pipelines are not there, because jsh is not there. The destination's
own `~/.bashrc` still runs first, and the file is deleted with the sandbox.
`--fallback bash` asks for the unmodified shell instead, and `--fallback fail`
refuses to connect.

Useful options: `--session ID` to forward a terminal session id, `--rcfile FILE`
to push a startup file, `--artifact FILE` to ship a binary you built yourself,
and `--dry-run` to see the plan. `--help` lists the rest.

Any of the four jterm terminals can use this without changes — run it in a pane,
or configure it as the command for a tab.

## Semantic commands and execution context

jsh keeps the terminal as one continuous scrollback while exposing semantic
command boundaries to terminal emulators. A compatible terminal can build a
chronological Commands timeline, jump to the original prompt, copy a command or
its rendered output, and offer rerun actions without imposing a block-based
layout.

The integration retains the portable OSC 133 lifecycle: `A` begins a prompt,
`B` begins command input, `C` begins output, and `D` finishes the command. jsh
adds percent-encoded, size-bounded metadata to `C` and `D`: an execution ID,
the exact command when it fits the protocol limit, the working directory, exit
status, and duration. Oversized commands are explicitly marked as truncated
rather than being presented as exact. The execution ID correlates terminal
scrollback with jsh's structured context. It is emitted only when it matches
the journal's exact 1–192-byte ASCII token grammar; a bad direct API input
still emits the portable lifecycle mark but cannot claim a durable correlation.
Commands containing non-structural controls or visually ambiguous formatting
take the non-exact OSC path and are refused by the journal writer. Newline and
tab remain valid multiline shell structure, but hidden formatting never enters
exact OSC or journal metadata.

Percent-encoded newline and tab bytes remain structural command text, so a
multiline command has the same identity in OSC metadata and the JSONL execution
journal. Repeated semantic metadata aliases are treated as ambiguous by the
shared terminal parser rather than resolved last-wins.

Display-only OSC values such as command titles and job notifications keep
ordinary Unicode readable but render controls, non-ASCII spacing, bidi
controls, zero-width text, and other default-ignorables as explicit
percent-encoded bytes. The redundant iTerm2 `CurrentDir` frame is emitted only
when the exact raw path is bounded and unambiguous; OSC 7 remains the canonical
encoded cwd signal. Cwd identity is never lossy-decoded or truncated: an
unrepresentable, oversized, or visually ambiguous value simply omits the
optional cwd metadata.

Query that context either inside an interactive jsh or from another process:

```sh
context list [-n N] [--session ID] [--cwd PATH] [--failed] [--json]
context show EXECUTION_ID [--json]
context last-failed [--session ID] [--cwd PATH] [--json]
context summary [-n N] [--session ID] [--cwd PATH] [--json]
context search [-n N] [--session ID] [--cwd PATH | --all] [--json] QUERY

jsh context list [-n N] [--session ID] [--cwd PATH] [--failed] [--json]
jsh context show EXECUTION_ID [--json]
jsh context last-failed [--session ID] [--cwd PATH] [--json]
jsh context summary [-n N] [--session ID] [--cwd PATH] [--json]
jsh context search [-n N] [--session ID] [--cwd PATH | --all] [--json] QUERY
```

`list` defaults to the newest 20 records and accepts a limit from 1 to 2,000.
`--cwd` matches the recorded start directory exactly; `--failed` keeps only
nonzero exits. `summary` returns a bounded Agent-friendly digest of recent and
failed executions without shipping captured output bodies. `list` reports only
output availability, truncation, and byte-count metadata; `show` and
`last-failed` include the captured output itself when available.

`context search "latest failed builds" -n 1` finds the most recent matching
execution in the current project. For example, a recorded nonzero `cargo check`
matches that query even though the command has different words. Queries can
combine a command category with an outcome such as `failed`, `succeeded`, or
`unfinished`. Other words match the recorded command text. The search labels
direct, recognizable commands such as build, test, lint, format, and Git
operations. An unfinished execution has a recorded start and an unconfirmed
exit.

The default scope includes the current Git worktree and its subdirectories
within the same project. A directory outside Git searches its own working
directory. `--cwd PATH` selects one exact recorded directory, including a known
archived path. `--all` searches across projects. Results are newest first and
contain execution IDs and command previews. Use `context show ID` to inspect
captured output for an individual result. A result with a complete recorded
session identity also includes `review_ref` in JSON and a `Review` line in text:
`jsh-exec-v1/SESSION/EXECUTION_ID/SEQUENCE/STARTED_AT_MS`. This reference carries
only the recorded identity, for explicit review by a compatible terminal host;
it does not encode a command, output, or file path and does not run anything.
Legacy sessionless results remain searchable and omit the reference.

Execution context is separate from `~/.jsh_history`. Its append-only JSONL
journal defaults to `$XDG_STATE_HOME/jsh/executions.jsonl`, falling back to
`~/.local/state/jsh/executions.jsonl`. The jsh state directory is mode `0700`;
the journal and its `executions.lock` sidecar are mode `0600` and coordinated
with `flock`. Existing journal or lock files that are group/world-writable are
rejected rather than repaired in place; extra read bits on an owner-only file
are tightened back to `0600`. At 32 MiB the journal is compacted to the newest
records, with a post-compaction limit of 24 MiB and 2,000 executions. A read
inspects at most 524,288 physical event lines, above the number of conforming v1
events that fit its byte window but finite for malformed short-line streams.
Compaction accepts the source under that same physical-line budget before it
can discard ignored future or unknown events and replace the journal.
It syncs the complete temporary file before rename and the parent directory
after rename. Pre-rename failures preserve the old inode and remove the
temporary; a post-rename parent-sync failure leaves the replacement visible,
reports an unknown commit state, and is safe to compact again without adding
events.
Append checks the prospective line budget before any automatic compaction, so
an exact-limit source is refused byte-for-byte intact instead of being erased
into apparent compliance. Its incremental peer counter charges an unterminated
tail once; a later LF only terminates it, and a compaction rename forces a safe
recount on the replacement inode.
An append after a torn final event charges its recovery newline to the same
reader byte ceiling and refuses an over-budget write before changing the file.
Every successful append data-syncs the journal before returning; creation of a
new journal pathname also syncs its parent directory. A durability-barrier
error happens after the event bytes may already be visible, so its commit state
is explicitly unknown and the writer does not retry the event internally. A
first-byte write failure removes a newly created empty pathname; a partial
write stays visible as a recoverable torn tail and is also commit-unknown.
Before executing an interactive command, jsh reconciles an unknown Start only
when a fresh read finds that exact complete Start as the sole matching identity
and final physical record, then retries only its data and parent barriers. It
returns an internal token containing the complete session/id/sequence Start
identity, so the later Finish cannot be correlated by execution ID alone. An
unknown Finish is likewise never appended twice: jsh retries only its durability
barriers when that token's unique Start and exact sole Finish remain intact and
the Finish is still the final physical record. Torn, duplicated, conflicted,
reset, or followed terminal records remain unbound and produce a
command-redacted, error-kind-only warning.
The OSC 133 `C` mark carries the same exact `session_id`, `id`, `seq`, and
`started_at_ms` generation fields so a terminal's asynchronous Output writer
can prove which Start it observed instead of persisting by ID alone. Invalid or
missing session identifiers omit that binding field and therefore cannot form
a durable Output capability.
Individual metadata and captured-output records also have hard size limits.
Exact duplicate finish or output delivery is idempotent; conflicting duplicates
poison only their own lifecycle slot until the next authoritative start.
Compaction keeps that safe unknown state as an additive `conflict` tombstone
that older v1 readers ignore. Start authority follows physical event order, so
a restart still clears both prior slots when its sequence or wall clock moves
backwards, and compaction cannot rebind those slots to the new generation.
Recursive duplicate-member validation runs before any event can mutate
lifecycle state, including an invalid start barrier. Decoded-key duplicates and
simultaneous canonical/legacy version names are invalid envelopes; compaction
refuses either before creating or renaming a replacement. Unknown event kinds
remain skippable for forward compatibility, but known v1 events reject extra
members so an injected identity or session hint cannot alter lifecycle
correlation. Compaction likewise refuses such a malformed finish/output event,
while still discarding unknown vendor events and future versions of known kinds
after accepting the source budget. A recognized v1 start with a valid execution
id retires that id's prior lifecycle before all remaining fields are decoded
strictly, so an invalid replacement cannot redirect later finish/output events
back to stale command or session data; malformed, future-version, and unknown
events remain non-barriers.
Working directories have no truncation bit in journal v1, so start/finish
events require the exact bounded, unambiguous value instead of recording a
prefix or a lossy UTF-8 replacement as though it were another real directory.
If a damaged or externally produced journal repeats an execution ID, the later
start event replaces the whole earlier lifecycle and takes its new chronological
position; stale status, output, and eviction age cannot attach to the new run.
Bounded retention uses physical Start order rather than untrusted timestamps or
sequence numbers. Compaction emits that same physical order so a later append
cannot resurrect a retired eviction age. `list` and `last-failed` keep physical
chronology across clock/sequence resets and identical metadata; timestamps are
display fields only.

The journal can contain sensitive commands, paths, and terminal output. Set
`JSH_EXECUTION_JOURNAL=0` to disable disk journaling while retaining OSC
integration for the terminal UI. Set `JSH_EXECUTION_JOURNAL_PATH` to override
the location; an empty value behaves like an unset override. A non-empty value
must be an absolute, terminal-visible file path no longer than 16 KiB whose
parent is owned by the current user and is not group/world-writable. Shared
namespaces such as `/tmp` are not valid overrides because the journal and its
fixed `executions.lock` sidecar share one trust boundary. The journal file
itself cannot use that reserved sidecar name, including case aliases on
case-insensitive filesystems. A non-empty override remains custom even when it
spells the default path; jsh never repairs that explicit namespace in place.
Relative paths and locations containing controls, terminal-invisible text, or
other unsafe bytes are rejected.

A supervising Workspace can opt an executing `jsh -c` invocation into a private
attempt journal by setting `JSH_WORKSPACE_JOURNAL_PATH`,
`JSH_WORKSPACE_EXECUTION_ID`, and `JSH_WORKSPACE_SESSION_ID` together. The absolute
journal filename must be new, under the supervisor's private directory. Both IDs
must match the supervisor-assigned run ID and satisfy the session-ID grammar.
jsh consumes these variables before constructing the command's environment and
reserves the filename atomically. It writes the existing v1 Start and Finish
events with sequence 1, exact working directories, and actual exit status. The
Start command field contains `sha256:` followed by the lowercase SHA-256 of the
exact command UTF-8 bytes. The journal contains no recipe text or output. Invalid
bindings or unconfirmed journal writes return status 74. A process replacement
through `exec` can leave a Start without a Finish. The supervisor must compare
its approved run, private journal, and supervised process result before accepting
evidence.

## AI, explicitly opt-in

AI integration is opt-in. Select a provider when starting jsh:

```sh
JSH_AI_PROVIDER=ollama jsh
JSH_AI_PROVIDER=openai jsh
JSH_AI_PROVIDER=anthropic jsh
```

For cloud providers, inject `OPENAI_API_KEY` or `ANTHROPIC_API_KEY` beforehand
through your normal secret manager or protected environment configuration; do
not type secrets directly into a recorded command line. `JSH_AI_MODEL` and
`JSH_AI_BASE_URL` override provider defaults. Requests include your prompt,
OS, and current-directory path. Cloud requests do not additionally include
recent history or Git status unless
`JSH_AI_SHARE_CONTEXT=1` is set. Generated commands are suggestions: inspect
them before execution, especially when they contain destructive operations.
Plain HTTP is accepted only for a syntactic loopback origin, for any provider;
remote endpoints require HTTPS. This supports local OpenAI-compatible and
Anthropic proxies as well as Ollama without weakening cloud transport. A
validated loopback HTTP request also bypasses environment proxy settings so
its credentials cannot leave the loopback hop; HTTPS keeps the user's normal
proxy configuration.
Every editor-AI history window uses jagent's reported request builder. If
older turns are omitted, jsh tells the model that its context is incomplete;
that notice and the trusted system instructions share a strict 64 KiB byte
ceiling. jsh fails the request rather than truncating the system prompt or
silently discarding the notice. Agent mode uses the stricter prepared request
path described below.

The interactive editor exposes three review-first AI actions:

- Type `# describe the command you want` and press Enter to request a command
  suggestion. The reply stays as ghost text until you explicitly accept it.
- Press `Ctrl-F` after a failed command to request a corrected suggestion.
- Press `Alt-E` with a command on the line to open a read-only explanation.
  Explanations use a separate model contract and display panel; they can never
  become command text or be submitted with Enter.

Each request carries an editor generation ID. Leaving the prompt with
`Ctrl-C`, submitting, editing while a response is pending, or starting another
request invalidates the old ID, so a late provider response cannot replace
newer input.

### Agent mode

The `agent` builtin runs a review-first agent loop on the shared
[jagent](https://github.com/beamiter/jagent) core (the same state machine used
by the anvil, ember, forge, and frost Shell Agent integrations):

```sh
agent find the largest files under target and free some space
```

To opt into private local checkpoints, choose a session ID:

```sh
agent --save build-review inspect the failing build
agent --list --json
agent --resume build-review
agent --forget build-review
```

IDs contain up to 64 ASCII letters, digits, `-` or `_`. Up to 32 saved sessions
live in `~/.jsh/agents`, with private files and exclusive ownership while open.
Resume from the same starting directory; the Agent's own last working directory
is restored and shown without changing the interactive shell's directory.
A pending proposal is shown again for explicit approval. A provider request or
command interrupted by a crash has an unknown outcome: resume does not repeat
it or infer success, and waits for a new deliberate user action. Checkpoint
failures stop further dispatch. Plain `agent GOAL` remains ephemeral. Saved
sessions contain local conversation data; `--forget` removes that checkpoint.
`agent --list [--json]` discovers private checkpoints for the current starting
directory without AI configuration. It shows IDs and saved states. The saved
state describes the checkpoint at its last write. An interrupted
`awaiting_model` or `awaiting_observation` has an unknown outcome. Listing leaves
ownership checks and restoration to explicit resume. Missing directories remain
absent. Unsafe, malformed and other-directory records are omitted.

The model may only *propose* one command per turn. Every proposal shows a
`[y] run  [e] edit  [i] insert  [n] reject  [q] quit` review prompt; recognized
dangerous commands additionally require typing `RUN`. `[i]` moves the command
into your next editor prompt for manual review without executing it and ends
the session. Approved commands execute through the normal jsh parser with
output teed to the terminal, and a bounded sample plus a real exit code is fed
back as the next model turn's observation. If the private snapshot, pipe, or
child boundary cannot start—or the boundary terminates without a normal
status—jsh records an explicit execution failure instead of fabricating exit
code 1. Parent and child coordinate over a separate one-byte readiness pipe:
the child closes it only after snapshot claim/load, state restore, and cwd
setup succeed, before parsing or executing the user command. stdout/stderr can
never forge that signal. Authentication requires one exact marker followed by
EOF. Control, final-cwd, and one-shot nonce descriptors must be three distinct
FIFO identities, not aliases under different fd numbers. The final cwd is a
nonce-bound length-prefixed frame: its prefix is checked incrementally, reads
have fixed per-pass work budgets, and malformed input closes the parent reader
so a writer cannot turn rejection into a shutdown hang. A signal or
status-observation failure after READY is
reported through jagent 0.7's conservative `Cancelled` compatibility bucket;
it is not claimed to be a normal shell exit. Malformed model replies fail
closed and never become proposals; duplicate JSON object members are rejected
recursively instead of being resolved by decoder order.

When a long session exceeds the 32 KiB replay budget, the Agent prioritizes
the current instruction, review feedback, recent results and the latest
failure. Older commands can retain their exit status with a marker in place
of verbose output. Repeated commands with matching outcomes can prompt the
model to reconsider its next step. Each proposal still requires review.

Agent requests use jagent 0.7's bound request/response path: the selected
system prompt, provider schema, delivery protocol, secret redaction report,
response decoder, and session ingestion cannot drift apart. The compatible
default is the JSON-in-text protocol over one complete response. A terminal or
other peer can advertise its protocol/delivery support through the canonical,
at-most-256-byte `JSH_AGENT_PEER_CAPABILITIES` token, for example:

```sh
export JSH_AGENT_PEER_CAPABILITIES='jagent-agent/1;protocols=text,native-tools;delivery=complete,streaming'
export JSH_AGENT_PROTOCOL=native-tools
# optional: force streaming when the peer advertises it
# export JSH_AGENT_DELIVERY=streaming
```

If the peer variable is absent, jsh assumes only the legacy `text+complete`
path; discovery never silently opts an existing integration into native tools.
An explicit `JSH_AGENT_PROTOCOL` remains authoritative, but jsh rejects it
unless both the selected provider and peer advertise that protocol for a
negotiable delivery. Negotiation prefers `complete` when both sides support it
and falls back to `streaming` for streaming-only peers. Set
`JSH_AGENT_DELIVERY=complete|streaming` to narrow that preference (fail closed
when the chosen delivery is unavailable). Streaming responses still decode to a
complete `AgentResponse` before review; partial stream tool-call events never
become executable proposals. Malformed, non-canonical, future-version,
whitespace-bearing, duplicate, or oversized peer tokens are rejected without
being printed. All three built-in providers support native `run`/`say`/`done`
calls. Tool calls remain proposals and pass through exactly the same review
prompt—selecting the native wire format never grants execution permission. Run
`jsh doctor` to inspect the effective negotiation without contacting the
provider or exposing credentials. Capability-token v2, which can express exact
protocol/delivery pairs rather than a Cartesian product, remains an explicit
peer-aware opt-in; default emission is v1 for rolling-upgrade safety. jsh
exact-pins the revision that supports both and replies in the decoded peer's
schema version.

Before either the ordinary AI client or the independently invokable hidden
Agent transport child touches DNS or an HTTP socket, it revalidates the decoded
public request's origin, canonical unique headers, JSON-object body, and byte
ceilings, including unique body members at every depth. Malformed child envelopes
and unknown provider names are rejected without echoing caller-controlled
values; duplicate or unknown outer envelope fields are rejected as well.
Successful ordinary editor AI replies remain bounded raw bytes until jagent's
canonical decoder has rejected recursive duplicate members, so an ambiguous
last-wins value can never become a suggestion. Both ordinary and Agent
provider responses are capped again after transparent content decoding
(currently gzip), so compressed input cannot expand beyond the same
encoded-envelope ceiling in memory.

The agent keeps its own working directory: an approved `cd` carries into the
following turns (shown as `cwd → …`), while the interactive shell's cwd is
never touched.

`JSH_AGENT_MAX_TURNS` (default 16) bounds the model-turn budget. The former
`JSH_AGENT_AUTO_APPROVE_READONLY` switch is retired: command text cannot prove
what aliases, functions, Git helpers, or tool flags will actually execute, nor
whether a seemingly harmless read would disclose a secret to the model. If the
old switch is still set, jsh warns and continues to require approval for every
proposal. Git branch/dirty metadata is attached only under the same
`JSH_AI_SHARE_CONTEXT` rules as other cloud context. Agent commands run in a
fresh one-shot jsh child initialized from a private, size-bounded snapshot that
is atomically claimed by only one child process. Aliases, functions, variables,
and shell options are therefore available without letting `export` or other
mutations change the interactive shell's state (`cd` persists only within the
agent session). AI worker queues hold at most one bounded request and response;
a detached descendant inheriting the output pipe cannot hold the Agent turn
open after the direct child exits. `Ctrl-C` also releases the Agent promptly
while a provider connection is stalled: cancellation kills and reaps the
transport process group, so there is no abandoned prior request or
single-flight shutdown gate blocking the next one.

Local context queries never send journal data over the network. Local Ollama
may use the most recent failed execution's captured terminal output for command
repair. Cloud providers receive execution output only when
`JSH_AI_SHARE_CONTEXT=1` explicitly opts in; otherwise AI repair falls back to
the command and exit status. Review journal contents before enabling cloud
context sharing because terminal output can contain source code, paths, tokens,
or other secrets.

## Completion

When no path matches an argument, Tab can suggest up to ten distinct
arguments from the current session's history. Matches from this
directory come first. Tab previews `!!`, `!^` and `!$` from the same
history used on submission, even if another shell changes the file.

Use `history 10` to show the last ten saved commands with their original
entry numbers. `history 0` prints nothing. The listing reads jsh's history
file and counts each multiline command once.

History Up/Down preserves the current draft and cursor position, including
empty and multiline drafts, in both Emacs and Vi editing modes.
In Emacs or Vi insert mode, type a command prefix such as `git switch `
and press PageUp to find an older match. The prefix is the literal text
before the cursor, including spaces and case. PageDown moves forward.
Passing the newest match restores your draft, cursor and undo history.
An empty prefix matches every entry.

Search history with Ctrl-R in Emacs or Vi insert mode and `/` in Vi
normal mode. An empty query lists up to 20 recent commands, newest first
with duplicates removed. Type or paste a single line to filter. Use
PageUp and PageDown to move a page, Home and End to jump to the first
or last match, or Ctrl-R to cycle. A long preview scrolls to show the
last matching character, keeping combining marks and emoji together.
Enter brings the complete command into the editor. Press Enter again to
run it. Esc cancels the search.
In the search panel, move through the query with Left/Right or Ctrl-B/F.
Ctrl-A and Ctrl-E jump to its start and end. Typing and pasting insert
at the cursor. Delete or Ctrl-D removes the next grapheme, Ctrl-K removes
the rest of the query, and Ctrl-W or Alt-Backspace removes the previous
word or path component. Ctrl-U clears the query and restores the recent list.
These edits leave the draft and the cut buffer alone.
Backspace removes a full grapheme in search, completion and workflow input.

Long drafts scroll around the cursor, leaving room for completions when
possible. Backspace can restore candidates filtered out in the current
menu without rerunning the completer. Use PageUp and PageDown to browse
a page at a time, or Home and End to preview the first and last filtered
items. Enter accepts the preview. The selected candidate is marked
even with `NO_COLOR` when the terminal is wide enough.

Use Ctrl-P and Ctrl-N to browse history, or to move between search results.
Alt-. inserts the previous command's last word with its original quoting.
Repeat it to replace just that word with one from an older command. In the
interactive command line, `!^` and `!$` recall the previous first argument
and last word. For example, after `printf '%s\n' 'a b'`, typing `echo !$`
preserves `'a b'` as a single argument.

Ctrl-T swaps adjacent graphemes on one line. Ctrl-F moves forward one
grapheme unless AI correction is available for a failed command.
In Emacs and Vi insert modes, use Alt-U, Alt-L or Alt-C to uppercase,
lowercase or capitalize from the cursor through the end of a word. Alt-T
swaps two words on the current line and keeps the separator between them.
At the end of a line this swaps the last two words. Press `Alt+\` to
delete spaces and tabs on both sides of the cursor, keeping line breaks
and the kill ring intact. Each edit takes one undo step.

Bracketed pastes larger than 64 MiB or containing invalid UTF-8 are
discarded through the end marker. The draft remains editable.
If a signal interrupts an unfinished bracketed paste, the editor discards
input already queued by the terminal, including any pending keystrokes.
Bytes that arrive later are treated as new input. A default Ctrl-C during
a foreground command cancels the rest of that interactive line. A program
that returns exit status 130 normally still follows ordinary shell control
flow.

In Emacs and Vi insert modes, Ctrl-B moves left one grapheme and Ctrl-H
acts as Backspace. Alt-B and Alt-F move by word, with a slash as a word
boundary. At the end of the input, Alt-F accepts the next word of a visible
suggestion.

Ctrl-U cuts to the start of the current line and Ctrl-K cuts to its end.
Ctrl-W or Alt-Backspace cuts the preceding word. Alt-D cuts forward.
Consecutive cuts form one entry in the original text order. Ctrl-Y inserts
the selected entry, even at the next prompt. Cutting or pressing Ctrl-Y
discards a tentative Tab preview first.

Immediately after Ctrl-Y, press Alt-Y to replace just the inserted text
with an earlier cut (Readline `yank-pop`). Repeat Alt-Y to cycle through
the entries. Any other key or a terminal paste ends cycling. Your selection
stays in effect for Ctrl-Y until you make a new cut. Ctrl-Y and all
following Alt-Y presses count as one undo step.

The editor keeps up to 10 cuts in memory across prompts, with a 1 MiB
storage limit. If the newest cut alone exceeds the limit, the editor
keeps only that cut, in full.

Use Ctrl-_ to undo and Alt-_ to redo. In Vi normal mode use `u` and Ctrl-R.
Consecutive typing forms one step. Paste, cuts and accepted completions
can be undone separately. Undo cancels a tentative preview first.
Browsing history preserves the draft's edit history. Each new prompt
resets undo and redo. Each direction holds at most 128 steps and 1 MiB
of text. Larger drafts cannot be saved as undo or redo steps.

- **Commands and syntax**: builtins, functions, aliases, `PATH` entries and
  shell keywords; the word after `do`, `then`, `else`, `|`, `&&`, `` ` `` and
  `$(` is a command position. Redirection targets are files, while `2>&` and
  `<&` take descriptors.
- **Repository state**: branches, tags, remotes, stashes, recent commits,
  modified files (`git add`), worktrees, and `git config` keys. `git branch -d`
  offers only branches Git would let you delete. After `git push -u`,
  `git pull --rebase` or `git fetch --depth 1`, Tab completes a remote.
  After the remote, Tab offers refs. With `git fetch --multiple` it
  continues offering unused remotes. Insertion quotes shell punctuation.
  Type `git checkout origin/ma` and press Tab to complete a remote-tracking
  branch. Jsh filters Git's output before applying the 4,096-item menu
  limit, so a narrow prefix can find a late tag or branch in a large
  repository. The Git probe still has an 8 MiB output limit.
  For `git -C project switch fe`, Tab looks up branches in `project`.
  Each relative `-C` starts in the previous directory. With `-C`, file
  suggestions come from the directory listing, so `git add` can include
  unchanged files. Completion skips command-line configuration supplied
  by `-c` and declines to guess a repository for `--git-dir` or `--work-tree`.
- **The machine's own state**: users and groups, jobs and signals, processes
  for `kill`, systemd units, Docker containers and images, ssh hosts from
  `~/.ssh/config` (following `Include`) and `known_hosts`, kubeconfig contexts
  and namespaces, `nvm`/`pyenv`/`rbenv` versions, and a project's virtual
  environment.
- **Project files**: npm scripts and dependencies, `make` targets, Cargo
  binaries, examples, tests, benchmarks, features and packages, and Compose
  services. Try `npm run --silent te<TAB>` or `npm run-script te<TAB>`.
  The menu shows script names as written and escapes spaces and shell
  punctuation on insertion. In `make -sj4 clean bu<TAB>`, Tab offers another
  target and skips `clean`. This works with `gmake` and `--jobs=4` too.
  Options such as `-C` and `-f` disable target discovery from the current
  project. In `cargo test --test` and `cargo bench --bench`, Tab includes
  explicitly declared targets and respects the manifest's automatic
  discovery settings. In `cargo build -Fserde,js<TAB>` the editor completes
  the last feature and skips `serde`. A literal `--manifest-path` selects the
  project. Suggestions include implicit optional features unless the manifest
  uses `dep:` to hide them. Repeated `-F` and `--features` options and quoted
  space-separated lists also exclude prior selections.
- **Typed pipelines** can suggest fields and types from a JSON, NDJSON, YAML,
  TOML or CSV file. For example, `from-csv sales.csv | summarize --by region
  sum amount | sort-by -r su<TAB>` suggests `sum_amount`. Tab follows known
  projections, renames, joins and summaries without executing the pipeline.
  For nested records try `get profile.ci<TAB>` or `get items.0.sk<TAB>`.
  Quoted negative indices also work, as in `get 'items[-1]' | get sk<TAB>`.
  A field named like an option needs the option terminator, as in
  `get -- -i`. Each sampled record has a 256 KiB budget for the estimated
  size of its nested fields. Tab can still suggest a parent field when
  its children exceed that budget.
  In `join-by`, Tab offers the input key first and samples the lookup file
  for `--right-key` and the added fields. It samples up to
  256 KiB for CSV, NDJSON and streamed JSON arrays. Computed paths and unknown
  transformations can leave the fields unknown. A `def` function's parameters
  complete by their declared type.
- **Flags and their values**: descriptions for everyday tools, and fixed value
  sets where they exist — `curl -X`, `git log --pretty=`, `find -type`,
  `journalctl -p`, `systemctl --state=`, `kubectl -o`, `test` operators,
  `chmod` modes, `man` sections.

Typing that is close but not exact still finds its target: paths fall back to
case-insensitive matching, and everything else to fuzzy subsequence matching,
only when nothing matches exactly — so precise typing keeps its precise order.
The menu underlines the characters that matched. Accepting a candidate is
remembered per command, so the next list leads with what you chose before.

Generated Git and path suggestions escape shell metacharacters, including
spaces, semicolons and dollar signs, so accepting a suggestion preserves the
argument's spelling. Generated arguments containing hidden terminal controls
are omitted.

Complete `~/`, `~+/` and `~-/` for the home, current and previous directories.
For `$DIR/` and `${DIR}/`, completion can quote the variable when its value
contains a field separator or wildcard. The variable still expands when
the command runs. Completion does not evaluate parameter operators.

Path completion preserves quoting when inserting filenames containing dollar
signs, command-substitution text, backticks, quotes, or backslashes. Names with
non-UTF-8 bytes or hidden terminal controls are omitted. Symlinks to directories
remain navigable. The scan and candidate budgets are separate:
up to 65,536 directory entries are examined and up to 4,096 candidates returned.
Descriptions are read for at most 64 candidates per matching pass, and directory
item counts stop at 257 entries and display `256+ items` above 256.

For directory arguments such as `cd` and `pushd`, ordinary files consume
no candidate slots and cannot hide a directory with different casing.
For example, `cd doc<TAB>` can suggest `Documents/` even alongside `doc.txt`.
The same directory filter applies to `compgen -d`, which keeps case-sensitive
matching and directory enumeration order. With a populated directory stack,
type `+` or `-` after `cd`, `pushd`, `popd` or `dirs` and press Tab to
preview numbered entries. A bare `cd -` shows the destination in `OLDPWD`.

When changing directories, `pushd` and `popd` also search `CDPATH` for
relative names. Use `./name` to select the local directory. A logical
`cd link/..` can return to the parent of the link, but `cd missing/..`
fails when the path does not exist.

With `shopt -s cdable_vars` or `jsh -O cdable_vars`, `cd PROJECT` tries
the value of `PROJECT` if both `CDPATH` and the direct lookup fail.
It treats the value as one path, including spaces, and prints that path on
success. Use `shopt -u cdable_vars` to turn this off.

Docker, Git and systemd completion sources use fixed, trusted binaries under a
timeout and an output cap, once per command line; other sources read files.
Helpers inherit the user's configuration, so Docker can contact a remote daemon
selected by its context or `DOCKER_HOST`. Kubernetes resource names and remote
`scp` paths are deliberately absent.

`complete` and `compgen` accept `-A action`. For a registered `complete -F`
function, Jsh supplies `COMP_WORDS`, `COMP_CWORD`, `COMP_LINE` and
`$1`/`$2`/`$3`. In scripts, `compgen -V` stores the results directly in an
indexed array. For example, this prints `red` and `rose` on separate lines.

```sh
if compgen -V hits -W 'red rose blue' r; then
    printf '%s\n' "${hits[@]}"
fi
```

If nothing matches, `compgen` clears the array and returns 1.
An invalid option returns 2
and leaves the array intact. `compgen -W` preserves repeated words and
understands quoting and backslash escapes. Jsh does not evaluate shell
code from that list or run `compgen -F` or `compgen -C` generators.

Use `compgen -o dirnames` to try directories when the initial candidate
list is empty, `-o plusdirs` to append them even when there are matches, and
`-o default` to try filenames if the combined list is empty. The additional
paths come after the `-X`, `-P` and `-S` steps. Scripted filename completion
keeps the original spelling, including spaces and quotes. An empty basename
can match hidden entries but skips `.` and `..`. Use `compgen -d dir/.` to
include `dir/.` and `dir/..` in directory order. Both `-df` and `-fd` list
all matching paths first, then repeat the matching directories.

Programmable completion keeps quoted/escaped arguments together in
`COMP_WORDS`, supports function `return`, and restores prior completion arrays,
positionals, exit/pipeline status, and control-flow state afterward. A registered
completion function is ordinary trusted shell code; explicit filesystem,
environment, and directory changes inside it are not sandboxed.

Specifications ship for `git`, `docker`, `cargo`, `kubectl`, `npm`, `gh`,
`systemctl`, `tmux`, `terraform` and `apt`, and more can be placed in
`~/.jsh/completions/`. A spec's argument may name a `generator` to reach any
of the dynamic sources above, and a spec may `wraps` another command when it
is the same interface under a different name — `podman` ships as nothing but
a link to `docker`.

`debug-completion '<command line>'` clears the completion cache before
each query. It shows the candidates at the end of the line and identifies
their source, including user-defined completion rules.
Both `complete -X` and `compgen -X` substitute
the current word for an unescaped `&`. A leading `!` keeps only matches.

## Workflows

Press `Ctrl-G` to search the local workflow registry. Choosing a workflow walks
through its parameters, showing descriptions, defaults, and suggestions, then
places the rendered command on the line for review; it never executes the
command. `Esc` cancels and restores the line that was present before opening
the workflow picker.

Workflow files live in `~/.jsh/workflows/`. Each `.json` file can contain one
workflow or an array. A minimal definition is:

```json
{
  "name": "serve",
  "description": "Serve a directory over HTTP",
  "command": "python3 -m http.server {{port}} --directory {{path}}",
  "parameters": [
    {"name": "port", "default": "8000", "suggestions": ["8000", "8080"]},
    {"name": "path", "description": "Directory to serve", "default": "."}
  ],
  "tags": ["python", "http"]
}
```

Only names declared in `parameters` are substituted. Other moustache syntax is
left untouched, so commands may safely contain Docker/Go/Helm expressions such
as `{{.Id}}`.

Use `workflow list` (or `wf list`) to inspect names and
`workflow show NAME` to inspect a template without entering the picker.

Noninteractive commands load completion and workflow definitions only
when first requested. They remember the startup directory for each registry
even if the script changes `HOME`. Interactive shells still load both on
startup.

## Development

The main verification commands are:

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --all-features --locked -- -D warnings
cargo test --all-features --locked --no-fail-fast
cargo test --no-default-features --locked --no-fail-fast
cargo doc --all-features --locked --no-deps
cargo build --release --all-features --locked
shellcheck -s sh scripts/install-jsh.sh scripts/jsh-remote.sh
./scripts/test-install-jsh.sh
./scripts/test-jsh-remote.sh
```

Benchmarks are available through `cargo bench` and the comparison scripts
`bench.sh` and `bench_nu.sh`.

For repeatable closure and streaming measurements:

```sh
cargo bench --bench bench_value -- 'value/(each|where|reduce)/.*n1000$'
cargo bench --bench bench_streaming
```

The streaming benchmark compares individual operations on identical generated
inputs. The [filtered JSON benchmarks](docs/PERFORMANCE_JSON_FILTER_2026-12-31.md)
compare `where` followed by `take` or `last` across two jsh releases, jq
and Nushell, with a separate check on unfiltered prefixes.
The [JSON layout measurements](docs/PERFORMANCE_JSON_LAYOUTS_2026-12-31.md)
cover changing UTF-8 strings, early escapes and exponents.
The [JSON tail and prefix results](docs/PERFORMANCE_JSON_TAIL_2026-12-30.md)
compare `last 5` and `take 5` when a record requires a different decoder.
The [JSON prefix follow-up](docs/PERFORMANCE_JSON_HEAD_2026-12-30.md)
measures `open events.json | take 5` with full document validation, including
variable-width rows and a late change in the data.
The [first-row and directory lookup benchmarks](docs/PERFORMANCE_FIRST_ROW_2026-12-30.md)
compare Jsh with jq, Nushell and Bash, and include the wide CSV follow-up.
The [file queries and shell report](docs/PERFORMANCE_SHELL_2026-12-27.md)
measures `open` on JSON and NDJSON, array basenames, Unicode slicing and
directory completion. The [predicate, nested array and completion report](docs/PERFORMANCE_GUARDS_2026-12-26.md)
covers single-command checks, large environments, streamed counts and
Tab filtering, with raw samples and a same-binary control.
The [script execution, JSON and history report](docs/PERFORMANCE_EXECUTION_2026-12-26.md)
covers repeated `eval` and `source`, option scanning, counted reads,
streamed array reductions and interactive editing.
The [script checks, bounded reads and completion report](docs/PERFORMANCE_CHECKS_2026-12-25.md)
compares syntax checks, NDJSON counts and filters, partial file reads
and live terminal completion with raw results from two rounds.
The [large environment and output report](docs/PERFORMANCE_ENVIRONMENT_2026-12-26.md)
compares startup with 2,048 extra variables, NDJSON memory and array output
with and without a final newline against `9e3139e`.
The [streaming, floating-point and startup report](docs/PERFORMANCE_FORMATS_2026-12-26.md)
compares parameterized queries, rotating fields and both forms of full
array output against `7918156`, with a separate repeat of the earlier
tmpfs measurement.
The [stream startup and array lookup report](docs/PERFORMANCE_PROBES_2026-12-26.md)
compares dynamic and rotating NDJSON, sparse and distributed array
lookups, full output, startup time and peak memory with `9080814`.
The [rotating NDJSON and mapfile measurements](docs/PERFORMANCE_CYCLES_2026-12-26.md)
include P95, P99 and the gap between them. Separate peak memory
comparisons cover three earlier builds. The direct comparison also
records context switches.
The [dynamic NDJSON and mapfile report](docs/PERFORMANCE_TAILS_2026-12-25.md)
compares direct launches, GNU time and a same-binary control.
The [streaming query report](docs/PERFORMANCE_STREAMING_2026-12-25.md)
includes peak memory and two separate series of NDJSON tail measurements.
The [NDJSON and array output report](docs/PERFORMANCE_NDJSON_2026-12-25.md)
compares four latency-sensitive workloads, shuffled input and six startup
cases. It includes an independent repeat for dynamic NDJSON and a
same-binary startup control. The [rotating fields and startup report](docs/PERFORMANCE_ROTATION_2026-12-25.md)
compares numeric queries, full array output and five launch cases. It
includes the raw observations and shows how each batch affects P99.
The [shuffled record and startup measurements](docs/PERFORMANCE_UNORDERED_2026-12-25.md)
cover the earlier scanner on fixed, rotating and shuffled fields.
The [single-command startup and NDJSON report](docs/PERFORMANCE_SCRIPTS_2026-12-25.md)
includes launch-order checks, comparisons with two earlier builds and
instructions for repeating the measurements. See the
[previous comparison across four CPUs](docs/PERFORMANCE_PREFIXES_2026-12-25.md)
for numeric reductions, array output and startup. The
[interleaved records and array output report](docs/PERFORMANCE_LAYOUTS_2026-12-25.md)
covers the first round of dynamic NDJSON, shuffled field order, printing large
arrays and four batches of startup P99 measurements.
The [startup and JSON tail latency report](docs/PERFORMANCE_TAIL_2026-12-25.md)
includes per-CPU P99 launch times and P95 intervals for changing records,
spaced queries and compact controls. The [NDJSON, array and launch report](docs/PERFORMANCE_2026-12-25.md)
checks changing fields, array memory use and P99 uncertainty across runs.
The [startup, compact query and mapfile follow-up](docs/PERFORMANCE_SHELL_2026-12-23.md)
includes startup distributions, wall and CPU time, and repeat measurements.
The [histogram, UTF-8 and input report](docs/PERFORMANCE_2026-12-23.md)
compares field projections, shell reads and history search, including
controls rerun on a second CPU. The [query and editing report](docs/PERFORMANCE_2026-12-20.md) includes
filtered summaries, large windows, stable sorting and long terminal edits.
The [startup and pipeline report](docs/PERFORMANCE_STARTUP_2026-12-19.md)
covers median and tail latency, script parsing, loops, grouped summaries and
narrow and wide CSV records. See also the [previous comparisons with Bash, jq
and Nushell](docs/PERFORMANCE_FOLLOWUP_2026-12-19.md),
[interactive measurements](docs/PERFORMANCE_2026-12-19.md) and
[earlier results](docs/UPGRADE_2026-12-15.md).
On Linux with GNU time, compare two local release binaries with

```sh
python3 scripts/bench_value_pipelines.py --baseline /path/to/old/jsh \
  --candidate target/release/jsh --samples 6 --warmups 1 --output results.json
python3 scripts/bench_editor.py --baseline /path/to/old/jsh \
  --candidate target/release/jsh --samples 10 --output edits.json
```

For a narrower comparison, pass `--case json_window_sum --case ndjson_get_sum`
to the value benchmark. Use `--case transpose_column --rows 100000` to
transpose a column and check its first and last cells. Use
`--case merge_prefix --rows 100000` to merge one field into a streamed
table and verify the first row. With `--case reject_wide --rows 5000`
the benchmark drops alternating fields from 128 columns and verifies
the entire CSV, including header order. Use `--case rename_wide` to rename
a single field in the same input, or `--case select_wide` to retain three
fields in a different order. For first-row queries, pass
`--case open_json_head --case json_columns --case ndjson_values --case ndjson_sorted_values`
and add `--references` to compare against local jq. Use `--nushell` in
place of `--baseline PATH --references` for the Nu comparison. Use
`--case dirs_index --references` with two builds and Bash to measure 3,000
indexed lookups in a directory stack with 256 saved entries. For the editor,
`--case scrolled --case completion` exercises a command longer than the screen
and a menu with 1,000 candidates.
Use `--enter cr` or `--enter crlf` for a known terminal convention. The default
keeps the editor's wait for a possible LF after CR.

Use `--case history` with the editor benchmark to include the terminal round
trip for Ctrl-R. Add `--case history-correction` to insert and erase a
typo 20 times in a search across 10,000 commands. The benchmark checks
each miss and the final selected command. To isolate the incremental
matcher, run
`python3 scripts/bench_history_search.py dc39c52 fddcaa6 HEAD --samples 63`
in a checkout containing all three revisions. This compiles the private
Rust matcher from each revision, rotates execution order and checks the
aggregate score for 50,000 commands before reporting median microseconds.
To include candidate filtering, ranking and highlighting, run
`python3 scripts/bench_history_search.py --panel 99d0e84 HEAD --samples 63`.
This measures typing `clippy8412` over 10,000 ASCII or mixed-language
entries and checks the visible results after each key. Use only trusted
revisions. Replace `HEAD` with `worktree` for local changes.

Add `--blocking-wait` to the pipeline benchmark to wait for each child
with a separate 120-second alarm. This avoids polling on Python versions
that use it for timed waits. To launch the shell directly without GNU
time, use `--direct-wait`. This uses the same blocking wait and reports
context switches and page faults in place of peak RSS. The summary script
keeps all three methods separate. Add `--references` to include local
Bash and jq commands. Add `--startup-samples 120` to time short
invocations without GNU time.
Pair it with `--startup-args 8192` to measure a second startup workload
that checks the number of positional arguments.

To measure launch latency on Linux, run the same commands with both a timed
wait and a blocking wait. The latter avoids delays from Python polling for
child exit. Each mode records every sample and reports median, P95 and P99.

```sh
python3 scripts/bench_startup.py --binary old /path/to/old/jsh \
  --binary new target/release/jsh --samples 1000 --case simple \
  --case short_script --output startup.json
```

Add `--method blocking` for just the blocking run. Use `--case terminated_builtin`
for a command ending in a newline. Use `--case many_positionals`
to check the output of 4,096 arguments, including empty and multiline values.
Use `--case commented_script` for a script with header and trailing comments,
or `--case stream_query` for a filtered sum over a three-record file.
Use `--case strict_script` or `--case strict_query` for the literal script
or the three-record query with `-euo pipefail`. Use `--case strict_header`
for `set -euo pipefail` inside the script and `--case parameter_query`
or `--case parameter_script` for quoted arguments in a query.
Use `--case quoted_fields` for joined positional values, `--case env_script`
for two quoted values from a large environment in a `-c` command and
`--case env_file` for a script file with braced names. Use `--case env_state`
to require an assignment with the same input. With `--method inherited`
the launcher prepares the environment once per case. This avoids rebuilding
the environment in Python on every launch. In the pipeline harness
`mapfile_index` reads four interior elements including a repeat,
`mapfile_distributed` reads 1,000 positions spread across the array
and `mapfile_nul_output` changes the output separator.
Compare `mapfile_lines` with `mapfile_verbatim` to measure removing and
restoring newlines versus keeping them in the array. Use
`mapfile_verbatim_unterminated` to check the same output without a final LF.
Use `scripts/summarize_startup.py` and `scripts/summarize_pipelines.py` to pool
paired reports from the same builds. The first estimates the change in P99
launch latency. The second estimates changes in both P95 and P99 pipeline
time and in the gap between them. A narrower gap means the slowest
percentiles are closer together. For GNU time reports it also estimates
the difference in median peak RSS and a paired 95% interval in KiB.
Use `--case ndjson_dynamic_file_sum`
to read a named file or `--case ndjson_irregular_layout_sum` for
shuffled field layouts.
When comparing two builds, use `--order-seed 3301` to shuffle which
build goes first, balanced every four measured pairs. The report records
the resulting order for each workload.

With `nu` on PATH, run the separate 17-query Nushell comparison using

```sh
python3 scripts/bench_value_pipelines.py --nushell --candidate target/release/jsh \
  --samples 6 --warmups 1 --output results-nu.json
```

Each timed invocation must return the expected bytes and exit successfully.
To check a single build against Python's JSON, CSV and statistics libraries, run

```sh
python3 scripts/check_value_pipelines.py --jsh target/release/jsh
```

The release build job runs the default 5,750 checks with a fixed seed
and adds `--precision` to compare integer means and mixed sums and means
with exact fractions, including cancellation and subnormal values.
On Linux, `--large` also checks 1.1 million rows in each of three formats
under a 96 MiB address space limit and a 1,048,577-row percentile window
under 64 MiB. Allow 1 GiB of temporary disk space.
Both scripts accept `GNU_TIME` as the path to a local GNU time executable.

## Current compatibility boundaries

jsh's Bash compatibility is measured against Bash 5.2 with a corpus of 1,269
small scripts (`tests/data/bash_probes/`) covering arithmetic, builtins,
variables, substitution, redirection, execution and traps, error recovery,
and coreutils-style commands. The comparison checks stdout and exit status.
1,266 scripts must match. Two deliberate syntax differences and one
timing-dependent `SECONDS` probe are documented in
[known_differences.txt](tests/data/bash_probes/known_differences.txt).
Indexed arrays interpret `010` as octal 8. Associative arrays use the
literal key `010`. The separate list expansion check compares 34,752 cases
including nested defaults, empty arrays and custom field separators.
The `read` comparison checks 52,200 combinations of input, field
separators and destinations per input mode. The `mapfile` comparison
includes 10,716 cases covering delimiters, numeric options, destination
arrays and callbacks. Another 1,414 cases check startup flags, positional
arguments and xtrace for command, script and stdin input. The source
comparison checks 1,120 combinations of search paths, shell options,
filenames, builtins and input modes. It compares output, exit status
and the presence of diagnostics with Bash 5.2. A separate
68-case Linux gate checks stdout, stderr, status and selected files with
no exceptions. The optional `scripts/check_printf.py` audit compares
stdout bytes, exit status and the presence of diagnostics. Choose the
same version as your reference Bash using `--printf-compat 5.2` or
`--printf-compat 5.3`. Without this flag the audit uses Jsh's default.
It includes binary widths, byte counts and incomplete UTF-8, and exits with
status 1 for any mismatch. The declaration comparison checks assignment
status and variable state for arrays, name references, command prefixes
and local scopes in 12,346 cases against Bash 5.2 or 5.3. Run the standard
comparisons with

```sh
cargo test --test bash_differential_tests -- --ignored
python3 scripts/check_local_scope.py --jsh target/debug/jsh
python3 scripts/check_declaration_attributes.py --jsh target/debug/jsh
python3 scripts/check_parameter_patterns.py --jsh target/debug/jsh
python3 scripts/check_list_splitting.py --jsh target/debug/jsh
python3 scripts/check_read_fields.py --jsh target/debug/jsh
python3 scripts/check_read_fields.py --jsh target/debug/jsh --pipe
python3 scripts/check_mapfile.py --jsh target/debug/jsh
python3 scripts/check_startup_options.py --jsh target/debug/jsh
python3 scripts/check_source_path.py --jsh target/debug/jsh
python3 scripts/check_directories.py --jsh target/debug/jsh
python3 scripts/bash_compat_gate.py --jsh target/debug/jsh
```

For a deeper Linux check, use the 500-case `printf` comparison including
byte-valued scalars. Add `--version-cases` for 367 extra probes and
`--format-cases` for 339 timestamp, grouping and escape probes, and
`--float-cases` for 412 floating-point comparisons. The
following commands assume that `/bin/bash` is 5.2. For 5.3 specify
`--bash /path/to/bash-5.3` and omit `--printf-compat 5.2`.
The signal comparison selects the reference shell's behavior automatically
(116 cases for Bash 5.2 and 129 for Bash 5.3 on Linux with `/dev/full`).
Use `--exec-compat default` to test Jsh with `JSH_EXEC_COMPAT` unset.
The source lookup comparison also selects the version automatically.
It includes 288 extra `source -p` cases on Bash 5.3. For `compgen -V`,
`read -E` and other option checks run `check_builtin_options.py` against
the same reference shell. `compgen -A builtin` lists jsh's builtins,
including its native pipeline commands. The `enabled` and `disabled`
actions follow `enable`. `compgen -G` expands wildcards in parent directories
and preserves an initial `./`. jsh sorts matches by default. Set
`JSH_EXEC_COMPAT=5.2` to use Bash 5.2's directory traversal order.
For recursive `**` matching, jsh enables `globstar` by default. Use
`shopt -u globstar` to treat `**` as an ordinary wildcard.
The numeric checks independently verify the sum or input error.
Add `--shuffled` to `check_numeric_rows.py` to exercise unordered records.
Use `check_ndjson_filters.py` for numeric boundaries, duplicate keys and
malformed rows rejected by a filter. Add `--large-count` to check a
million-line file, including strict failures and recovery. See the
[NDJSON count benchmark](docs/NDJSON_COUNT.md) for a paired comparison.
On Linux with `strace` fault
injection support, `check_mapfile_pages.py` checks that full output
and file offsets survive a failed page preparation request.
Pass `--baseline` for an additional byte comparison against an earlier
release. The script startup comparison requires that reference and
also checks redirection effects.

```sh
python3 scripts/check_echo.py --jsh target/release/jsh --bash /bin/bash
python3 scripts/check_printf.py --jsh target/release/jsh --byte-cases --version-cases --format-cases --float-cases --printf-compat 5.2
python3 scripts/check_background_signals.py --jsh target/release/jsh
python3 scripts/check_background_signals.py --jsh target/release/jsh --bash /path/to/bash-5.3
python3 scripts/check_source_path.py --jsh target/release/jsh --bash /path/to/bash-5.3
python3 scripts/check_builtin_options.py --jsh target/release/jsh --bash /path/to/bash-5.3
python3 scripts/check_numeric_rows.py --jsh target/release/jsh --baseline /path/to/old/jsh
python3 scripts/check_ndjson_filters.py --jsh target/release/jsh --baseline /path/to/old/jsh
python3 scripts/check_mapfile_pages.py --jsh target/release/jsh --baseline /path/to/old/jsh
python3 scripts/check_literal_startup.py --jsh target/release/jsh --baseline /path/to/old/jsh
python3 scripts/check_stream_startup.py --candidate target/release/jsh --baseline /path/to/old/jsh
```

To compare 250 `exec` cases on Linux, run
`python3 scripts/check_exec_failures.py --jsh target/release/jsh`.
The script uses a private `PATH` and returns 1 when differences remain.
Add `--verbose` to inspect the output and status of individual cases.
The default comparison uses the installed Bash and Jsh's default status.
Use `--bash /path/to/bash-5.3` for a specific reference. With Bash 5.2
add `--exec-compat 5.2` to test the older exit status explicitly.

On minimal hosts that lack an external `last`, set `JSH_BASH_PROBE_PATH`
to a complete search path including its installation directory. Both shells
use that path for the differential comparison.

Known differences and limits:

- Startup-file import can transfer environment variables, aliases, and selected
  shell options, but not every arbitrary Bash function or interactive plugin.
- `let NAME = EXPR` with a bare `=` is jsh's typed binding, and a word that is a
  JSON object literal (`{"a":1}`) stays one word; every other `let` and brace
  form follows Bash.
- Alias expansion stays enabled in non-interactive `-c` scripts and script
  files (Bash disables it there), so `type -t` reports aliases in both modes.
- Errors that stop a command follow Bash: a failed expansion or a refused
  assignment skips the rest of its line and the script continues, while
  `set -u`, `${x:?}` and bad array indexes end it. A script is parsed whole
  before it runs, though, so a syntax error on any line stops it before its
  first line runs; Bash runs the lines before the error.
- `readonly -f` protects a function from redefinition and removal.
  `export -f` exports definitions to Bash children and `export -nf` removes
  the attribute. jsh never evaluates inherited `BASH_FUNC_*` definitions
  during startup. The legacy `$[expr]` arithmetic spelling uses jsh's
  arithmetic evaluator. Prefer `$((expr))` for new scripts.
- A trapped signal does not interrupt a blocking `read`; its action runs once
  the read completes. The `extdebug` argument stacks `BASH_ARGC` and
  `BASH_ARGV` are not modelled.
- `shopt -s lastpipe` runs the final pipeline stage in the current shell when
  job control (`monitor`) is off. Interactive shells keep `monitor` on by
  default, matching Bash.
- Structured pipeline commands are jsh extensions and are not portable to Bash.
  Closure forms of `where` and `each` stream lazily when their input is a
  stream and the body is a pure expression; shell-command bodies and
  materialized input run eagerly, row by row. Median and percentile operations
  compare integers exactly. Fractional results, variance and standard deviation use floating
  point. The integer forms of `sum` and `product` report overflow.
- YAML conversion uses serde-saphyr with bounded parsing and optional
  include/property expansion disabled. YAML round trips preserve field order,
  ordinary `<<` keys, and non-finite floats. `to-json` writes non-finite floats
  as `null`. Some mixed-type mapping keys with identical text (such as boolean
  `true` and string `'true'`) are now
  rejected, explicit `!!timestamp` tags are unsupported, and nesting is limited
  to 32 levels so parsing stays within a normal worker thread's stack. Duplicate
  field names after conversion are errors; YAML quoting in field names derived
  from complex/tagged keys may differ from the previous parser. Uncommon global
  tags follow the new parser's type inference. Completion offers no candidates
  for a document that fails parsing.
- HTTP and AI features are available only in builds with the `ai` Cargo feature.

Please include the smallest reproducing command, expected status, actual status,
and platform details when reporting a compatibility issue.
