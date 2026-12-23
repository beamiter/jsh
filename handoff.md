# Engineering handoff

## 2026-12-23 — launch, arrays and compact queries

- Preserve full program parsing and redirection, glob and substitution
  side effects when extending the standalone builtin path. Test the
  command beside an ordinary `:; COMMAND` invocation and with `SHLVL=999`.
  Run `scripts/check_startup_options.py` for all supported short flag
  combinations in command, stdin and script modes.
- A projected JSON row can reuse a key spelling only after comparing
  every byte, including its closing quote. Cache positions never replace
  validation. Duplicate keys use the final value. Test rejected rows,
  invalid tails and CRLF boundaries before changing the scanner.
- Bulk array loading needs an empty plain indexed target, no callback
  and no per-element transformations. The incremental route handles
  existing elements, special variables and callback side effects.
  Run `scripts/check_mapfile.py` and `scripts/check_list_splitting.py`.
- Keep invalid bracketed pastes in discard mode through the end marker.
  A Ctrl-C follows the separate terminal input flush path.
- The benchmark scripts report user plus system CPU time and wall time.
  Compare `mapfile_load` with `mapfile_lines` to separate loading costs
  from array expansion and printing.

## 2026-12-23 — field counts, histograms and input

- Project histogram values and field counts as original typed cells. A
  shared numeric measure must not coerce those cells at the reader.
  Histograms include missing and null in the same bucket. Both field
  counts skip them. Check an explicit empty string, record field order,
  mixed numbers, negative zero and a duplicated JSON key.
- Keep the projected histogram in the consumer stage. A late parse
  failure must discard the tentative counts and report the source
  status. Use `scripts/check_value_pipelines.py --precision --large`
  to check grouped output and working memory on all four readers.
- The flat JSON scanner also receives multiple NDJSON records at once.
  A space after a separator is legal, but crossing LF could combine
  records. Validate non-ASCII text even in unselected fields.
- The history search cache lives for one open panel. Narrow the entire
  candidate set only when the lowercased query is an extension. Results
  outside the visible top 20 can move to the front on the next key.
- Run `scripts/check_read_fields.py` with and without `--pipe`. Restore
  terminal modes and return unused file bytes before assigning shell
  variables. Validate array targets before input for `mapfile` and after
  input for `read -a`. A callback can change the target attributes between
  records.

## 2026-12-20 — value plans, substitutions and terminal input

- `src/executor/value_plan.rs` prepares only predictable builtin arguments.
  Keep expansion and validation at the original stage. A complete document
  may retry the NDJSON decoder before publishing any result. A lazy source
  can leave unread bytes for the next command. Check both file and pipe
  inputs, including the status of each stage after a source error.
- A strict streamed `get` needs the keys and selected value from the first
  matching record. CSV headers can supply those keys. JSON readers can
  reject an earlier record once its predicate and framing both validate.
  Only a missing first field needs a peek at another row. An explicit null
  is present. A failed or interrupted peek cannot establish a singleton.
- A bounded numeric window counts rows before ignoring missing or
  nonnumeric values. Exact percentiles share one sample buffer per field
  and group. Compute the existing median before partitioning for other
  ranks to preserve its representation on equal numbers of different types.
- Global summaries that need one numeric accumulator can reuse the same
  reader and window as `math`. Finish them with their full summary plan
  to retain output names, order, empty-group nulls and overflow diagnostics.
  Compact decimals require an exactly representable significand and scale.
  Keep negative zero and defer longer decimals and exponents to serde.
- Keep integer totals in i128. Mixed finite totals use the smallest
  binary64 subnormal as their unit. A wider sum needs 35 signed limbs of
  63 bits each. Clamp precision only after accounting for the divisor.
  Run the exact-ratio and cancellation checks with `--precision`.
- The compact JSON scanners must validate ignored fields, duplicates and
  the outer delimiter before committing a row. A bounded sort may retain
  up to 16 MiB of encoded candidates and decoded rows outside that budget.
  Keep the original position as the final ordering key for stable ties.
- Scope process substitution descriptors to the pipeline. Retain the
  status after a background reap so `wait` can still collect it. Distinguish
  an actual interrupt from a command that deliberately exits with 130.
- Prepare command prefixes before redirects, then apply them for the
  actual command. Export earlier assignments when a later expansion might
  start a child. Without a command, the assignments persist and take
  effect before redirects. Keep a named descriptor owned until variable
  assignment succeeds so a rejected writer cannot block `wait`.
- A group or loop leaves its last executed pipeline in `PIPESTATUS`.
  Distinguish a redirect failure on the group from one in its body.
  Only the latter reaches the group's final `!` inversion.
- A lone `!` exempts its own result. It propagates suppression to the
  body if `-e` was active at entry. Track the current inversion separately
  for the foreground interrupt path, which runs before status inversion.
- A file-backed `read` can prefetch in the main shell. Drop its rewind
  guard before assigning to a target that might run more shell code.
  Subshells, background jobs and `lastpipe` can share a file offset.
  Check their combined byte counts instead of assuming record atomicity.
- Evaluate `[[ ]]` from the original words. Only unquoted operators are
  syntax, and skipped tests must never expand operands. Check `set -u`
  at each read so earlier assignments and regex captures are visible.
  Run `ERR` for `[[ ]]` and `(( ))` while redirects and the previous
  `PIPESTATUS` are still active. A failed expansion can publish 1 while
  the enclosing `-c` invocation exits with 127.
- Exercise editing in a short PTY as well as a large one. The benchmark
  checks the submitted command's output and records the time to submission
  and the time to the next prompt separately. See the [measurements and
  reproduction commands](docs/PERFORMANCE_2026-12-20.md).

## 2026-12-19 — slice counts, grouped summaries and interactive edits

- A bare `count` or `length` after a predictable slice can consume a row
  count. Keep both commands in the executor loop for argument expansion
  and status reporting. A streamed prefix must preserve the unread tail.
  Check `json_tail_sum` as well as `json_document_large_tail` when measuring
  changes to `last`. Only the sum needs the selected records.
- JSON summary slots used by keys or first/last keep the original value
  even when a numeric measure uses the same column. Finish decoding the
  record before updating a group. CSV projections validate width and
  quoting through the final cell of every requested record.
- Field positions are hints. Check the name on each row. Numeric sort
  keys include the original position for ties in both directions.
  The JSON writer caches at most one layout of up to 64 fields with
  at most 4,096 bytes of unescaped field names.
- The history prefix filter only rules out candidates. Check original
  text and directory before returning a match. Keep the ring of prefix
  keys in sync on eviction and reload.
- Reuse the painted input only when the cursor can move within the visible
  rows, with unchanged text and hints. The PTY benchmark validates the
  command output after insertion on wrapped ASCII and mixed-width input.

## 2026-12-15 — streaming numeric readers and editing

- A projected stream still yields one value per valid row. Null is a
  placeholder for counts or a skipped numeric sample. Only choose this
  path for a known direct numeric consumer. Let it pull after its argument
  checks so errors keep the original stage and any pending signal wins.
- The array reader verifies the delimiter before committing a buffered
  projection. A member crossing the buffer boundary uses the full parser
  and then the same numeric conversion. Preserve both paths in tests.
- Complete document `last N` may count and then revisit the buffered
  input. For requests above 4,096 or at least one row per 64 input bytes,
  use the single-pass rolling buffer. Compare `json_document_large_tail`
  and `json_document_tail` together when adjusting that heuristic.
- CSV publication must include bytes already prefetched by append header
  validation. Recover a file descriptor only if opening the destination
  fails with descriptor exhaustion. Keep the original staged data intact.
- Keep tentative completion text out of the editor's undo and redo stacks.
  Field previews track source order, including changes from `select`
  and `move` before a colliding `rename`.
- For transport cleanup tests, identify the stalled shell's own children
  before killing it. A concurrent test can launch the same helper.

## 2026-12-15 — numeric projection and list expansion

- Keep `NumberProjection` consistent with value decoding for duplicate
  keys, nonnumeric fields and invalid data anywhere in the document.
  Exact median is the only numeric fold that retains all samples.
- A CSV staging pass can use more bytes than the final document. Every
  spill part obeys the file size limit, and device output can exceed it.
  Preserve the buffered header reader's unread bytes on append.
- `WordPart::BracedStar` preserves a distinction that matters during
  splitting and when printing functions. Run
  `python3 scripts/check_list_splitting.py --jsh target/release/jsh`
  against Bash 5.2 alongside the general Bash differential suite.

## 2026-12-15 — ordered summary fields and document queries

- `GroupedSummary` is shared by streamed summaries and whole-document
  decoding. `--runs` keeps its original lookahead and demand behavior.
  The first and last measures retain the chosen field, including nulls.
- The direct buffered JSON reader commits only when serde returns a
  complete member with a following outer separator. An incomplete prefix
  goes through the incremental scanner with the original bytes intact.
- Never attach row-specific binding information to the expression cache.
  Keep the order of checked arithmetic operations unchanged.
- History retries are a suffix of the retained deque. Trimming must keep
  that invariant. A short write can be rolled back only if the descriptor
  and length still match. A process crash can still leave a partial record.
- For interactive changes, run both the editor units and Linux PTY suites.
  Completion must bound the input before copying stored scalars and must
  decline shell code. Recheck the Bash probes when changing how quoted
  bracket expressions and parameter replacement operands are parsed.

## 2026-12-15 — JSON document reductions and integer maps

See the [follow-up measurements](docs/UPGRADE_2026-12-15.md#follow-up-measurements).
JSON array reductions are tentative until the parser checks the end of
the document. On failure, discard the accumulator and run the standard
decoder on the same bytes. The next stage still expands and validates its
arguments before finalizing the answer. Keep `RowExpr` bindings local to
the stage. Compiled syntax can be shared between closures that bind the
same name differently.

## 2026-12-15 — file joins, adjacent groups and interactive reliability

Based on `a6f08c78869b6ac81f7be9aed200d2f99a2ddf8f`. See the
[upgrade report](docs/UPGRADE_2026-12-15.md) and the
[lookup fixture](examples/pipelines/owners.csv).

- `join-by` builds an immutable right index and owns a cursor for duplicate
  matches. It uses the same typed identity as `unique`. Keep left-side
  errors lazy and validate the right side before returning a stream.
- The planner treats `summarize --runs` as a transform. The global form
  still drains its input. Run boundaries need a single lookahead row.
  Raw `lines` shares the NDJSON record framing. Preserve LF and UTF-8
  behavior when changing the text bridge.
- Tab and query execution share the join grammar. PTY tests cover both
  new operators. Signal fixtures wait for the shell before starting their
  timers. Run tests with a process reaper on minimal Linux containers.
- History uses its locked file as the shared source of truth. Successful
  appends must stay retired after another shell prunes the file. Only
  failed local appends are candidates for a later retry.
- Shell globbing uses character positions in the original input even with
  case folding. Compare `tests/data/bash_probes/pattern_classes.txt` against
  Bash after touching expansion or conditional parsing.

## 2026-12-12 — large structured files, startup and Bash execution

Based on `a9a94b6ef971fe74a2aefe39c52fdc7ca67f03db`. See the
[upgrade report](docs/UPGRADE_2026-12-12.md) for reproduction commands,
measurements, API changes and operational limits.

- Use `from-csv FILE`, `from-ndjson --strict FILE` or `from-json --stream FILE`
  for large inputs. The stdin budget stays at 64 MiB. The
  [summary example](examples/pipelines/request-summary.jsh) demonstrates
  grouped running statistics and a stable bounded sort.
- The executor recognizes pure transforms, prefix consumers and full scans.
  Keep `src/shadowing.rs` and the demand, output and file tests in sync
  when adding stages. Late failures carry their originating stage through
  `PIPESTATUS`. `save` stages typed output before opening the destination.
- Completion infers columns without executing a pipeline. Noninteractive
  registry loading is lazy. Function calls share parsed bodies through
  `FunctionTable`. Only sessions with function attributes require version 2.
- `EXIT` retains the function context on explicit exit. The Bash contract
  has 26 cases. The opt-in suite matched 1,177 or 1,178 of 1,180 probes
  across three runs. Two intentional syntax differences remain and the
  `SECONDS` test varies with timing.
- Both glibc and musl passed 2,020 tests with all features and 1,909
  without default features on x86-64 Linux, including live Tab completion.
  The ARM64 Linux release builds passed the Bash contract, PTY tests,
  structured file tests and numeric checks under QEMU. Apple Silicon
  macOS was checked at compile time only.
- The release build job runs the fixed-seed Python comparisons. Run
  `scripts/check_value_pipelines.py --precision --large` to check rounding
  against exact ratios and 1.1 million rows under a 96 MiB address space limit.

## 2026-10-27 — Bash parity, value pipelines, and startup

Based on `7ac5feaab346deaad27a01015e8b190a54ea37e0`. Details, validation and
performance tables are in [the upgrade report](docs/UPGRADE_2026-10-27.md).

- Bash mode was rebuilt against differential probes: arithmetic and `let`,
  brace expansion, a single variable model (dynamic scoping, attributes,
  sparse/associative arrays, namerefs, specials, all `${...}` operators),
  missing builtins (getopts, mapfile, umask, ulimit, times, kill, enable,
  hash) and bash-identical `read`, `printf`, `type`, `test`/`[[ ]]`, `wait`,
  `cd`, `pushd`. Traps, the call stack and LINENO/FUNCNAME/BASH_* follow bash.
- Errors that stop a command now skip only the rest of the line, as in bash;
  `set -u`/`${x:?}` end a `-c` string with 127. Empty compound bodies are
  syntax errors.
- Builtins that shadow system programs (`sort`, `date`, `uniq`, ...) defer to
  the program unless used in jsh's own form (`src/shadowing.rs`).
- Value pipelines: lazy closure `where`/`each`, `from-ndjson --strict`,
  Ctrl-C/SIGTERM handling, no stray stdin reads, scalar newline, exact
  integer `math product`/`avg`.
- Signals sent right after fork are no longer lost; startup no longer spawns
  `tput`; function calls and assignments avoid the environment path.
- `tests/data/bash_probes/` holds 1,114 bash-verified probes; run them with
  `cargo test --test bash_differential_tests -- --ignored` (1,110 match, four
  listed in `known_differences.txt`).
- Suites: all-feature 1,665 passed, 0 failed, 8 ignored; core-only 1,564
  passed, 0 failed, 4 ignored. Clippy (both configurations), fmt, docs,
  release build, 78 benchmark smoke cases and the PTY checks pass. As root,
  run the suite under `setpriv` without `CAP_DAC_OVERRIDE` (see the report)
  or the unreadable-file tests fail.

## 2026-10-26 — execution, completion, persistence, and streaming

Based on `1f0d5dab6501448870c9a884b3d2d4f7de10138d`. The current validation and
behavior notes are in [the upgrade report](docs/UPGRADE_2026-10-26.md); older
entries below are historical and do not describe current dependency pins or
validation status.

- Redirection errors stop execution; nested descriptor scopes restore correctly;
  noclobber and `>|` work; here-doc bytes are preserved. Real process-replacing
  `exec` handles option/environment/signal semantics and persistent redirects.
- Nested compounds unwind on unhandled errexit. Eval/source and loop-condition
  control flow retain their proper exit/return/break/continue behavior.
- Completion preserves quoted paths and caller state with bounded metadata work.
  Bookmark/frecency changes use locked read-modify-write transactions.
- Field filters/chunks/windows stay lazy, deciding consumers short-circuit,
  large integers retain their precision, and mixed sorting is transitive/stable.
- 104 added tests. All-feature suite: 1,398 passed, 0 failed, 7 ignored. Core-only
  suite: 1,297 passed, 0 failed, 3 ignored. Strict Clippy in both configurations,
  formatting, docs, Release build, 78 benchmark smoke cases, and PTY checks pass.
- CI follow-up updates the TLS/YAML dependency chain, supplies installer-test
  prerequisites, and gates Linux-only helper APIs. Known Bash, malformed-NDJSON,
  eager-closure, old-writer, and completion boundaries are documented explicitly.

## Historical entries

Updated: 2026-09-30 (refresh pending jagent tip hashes through sticky FF1A/1805/MAX-12 final align)

## 2026-09-30 (pending jagent tip refresh — sticky FF1A/1805/MAX-12 final align)

- Pending jagent tip `d05c9cf` and jterm_core HEAD `cb3c8e6` remain
  path-patch-only until the tip cohort is pushed/repinned.

Updated: 2026-09-30 (refresh pending jagent tip hashes through sticky 1805/1804/MAX-11 final align)

## 2026-09-30 (pending jagent tip refresh — sticky 1805/1804/MAX-11 final align)

- Pending jagent tip `49655f5` and jterm_core HEAD `00fde9b` remain
  path-patch-only until the tip cohort is pushed/repinned.

Updated: 2026-09-30 (refresh pending jagent tip hashes through wave-39 leftovers/deepen)

## 2026-09-30 (pending jagent tip refresh — wave-39 leftovers/deepen)

- Pending jagent tip `8b59260` and jterm_core HEAD `ee694b7` remain
  path-patch-only until the tip cohort is pushed/repinned. Covers wave-39
  user/session inventory leftover pin + chpst/envdir/setuidgid STAGE deepen.
  Ember/frost smoke left for peer.


Updated: 2026-09-30 (refresh pending jagent tip hashes through wave-39 leftovers/deepen)

## 2026-09-30 (pending jagent tip refresh — wave-39 leftovers/deepen)

- Pending jagent tip  and jterm_core HEAD  remain
  path-patch-only until the tip cohort is pushed/repinned.


Updated: 2026-09-30 (refresh pending jagent tip hashes through wave-39 leftovers/deepen)

## 2026-09-30 (pending jagent tip refresh — wave-39 leftovers/deepen)

- Pending jagent tip  and jterm_core HEAD  remain
  path-patch-only until the tip cohort is pushed/repinned. Covers wave-39
  user/session inventory leftover pin + chpst/envdir/setuidgid STAGE deepen.
  Ember/frost smoke left for peer.


Updated: 2026-09-30 (refresh pending jagent tip hashes through sticky 1804/1803/MAX-10 final align)

## 2026-09-30 (pending jagent tip refresh — sticky 1804/1803/MAX-10 final align)

- Pending jagent tip `cbbe241` and jterm_core HEAD `bbb361e` remain
  path-patch-only until the tip cohort is pushed/repinned.

Updated: 2026-09-30 (refresh pending jagent tip hashes through wave-38 / round-60 final align)

## 2026-09-30 (pending jagent tip refresh — wave-38 / round-60 final align)

- Pending jagent tip `f85723f` and jterm_core HEAD `d442073` remain
  path-patch-only until the tip cohort is pushed/repinned.


Updated: 2026-09-30 (refresh pending jagent tip hashes through wave-38 / round-60 final align)

## 2026-09-30 (pending jagent tip refresh — wave-38 / round-60 final align)

- Pending jagent tip `da51c1c` and jterm_core HEAD `7b1f1c0` remain
  path-patch-only until the tip cohort is pushed/repinned.


Updated: 2026-09-30 (refresh pending jagent tip hashes through wave-38 / round-60)

## 2026-09-30 (pending jagent tip refresh — wave-38 leftovers/deepen + round-60)

- Pending jagent tip `cedee08` and jterm_core HEAD `4844296` remain
  path-patch-only until the tip cohort is pushed/repinned. Covers wave-38
  process-table monitor leftover pin + softlimit/cgexec STAGE deepen beside
  ember/frost round-60 smoke.


Updated: 2026-09-30 (refresh pending jagent tip hashes through sticky 1804/1803/MAX-10 final align)

## 2026-09-30 (pending jagent tip refresh — sticky 1804/1803/MAX-10 final align)

- Pending jagent tip `b323602` and jterm_core HEAD `46c602c` remain
  path-patch-only until the tip cohort is pushed/repinned.

Updated: 2026-09-30 (refresh pending jagent tip hashes through sticky 1804/1803/MAX-10 final align)

## 2026-09-30 (pending jagent tip refresh — sticky 1804/1803/MAX-10 final align)

- Pending jagent tip `097b607` and jterm_core HEAD `e178407` remain
  path-patch-only until the tip cohort is pushed/repinned.

Updated: 2026-09-30 (refresh pending jagent tip hashes through sticky 1803/1802/MAX-9 final align)

## 2026-09-30 (pending jagent tip refresh — sticky 1803/1802/MAX-9 final align)

- Pending jagent tip `8825c4f` and jterm_core HEAD `8a8e607` remain
  path-patch-only until the tip cohort is pushed/repinned.

Updated: 2026-09-29 (refresh pending jagent tip hashes through sticky 1802/1801/MAX-8 final align)

## 2026-09-29 (pending jagent tip refresh — sticky 1802/1801/MAX-8 final align)

- Pending jagent tip `2204f36` and jterm_core HEAD `5fa0f0b` remain
  path-patch-only until the tip cohort is pushed/repinned.

Updated: 2026-09-29 (refresh pending jagent tip hashes through sticky 1802/1801/MAX-8 final align)

## 2026-09-29 (pending jagent tip refresh — sticky 1802/1801/MAX-8 final align)

- Pending jagent tip `92efbed` and jterm_core HEAD `7e3fdf5` remain
  path-patch-only until the tip cohort is pushed/repinned.

Updated: 2026-09-29 (refresh pending jagent tip hashes through sticky 1801/FE07/MAX-7 final align)

## 2026-09-29 (pending jagent tip refresh — sticky 1801/FE07/MAX-7 final align)

- Pending jagent tip `e8272a4` and jterm_core HEAD `f530cfb` remain
  path-patch-only until the tip cohort is pushed/repinned.

Updated: 2026-09-29 (refresh pending jagent tip hashes through wave-35 / round-54)

## 2026-09-29 (pending jagent tip refresh — wave-35 leftovers/deepen + round-54)

- Pending jagent tip `9eeb4ce` and jterm_core HEAD `5f81dc6` remain
  path-patch-only until the tip cohort is pushed/repinned. Covers wave-35
  host/hw inventory leftover pin + chrt/ionice STAGE deepen beside ember/frost
  round-54 smoke.


Updated: 2026-09-29 (refresh pending jagent tip hashes through sticky FE07/FE06/MAX-6 final align)

## 2026-09-29 (pending jagent tip refresh — sticky FE07/FE06/MAX-6 final align)

- Pending jagent tip `7284159` and jterm_core HEAD `0a637a7` remain
  path-patch-only until the tip cohort is pushed/repinned.

Updated: 2026-09-29 (refresh pending jagent tip hashes through wave-35 / round-54)

## 2026-09-29 (pending jagent tip refresh — wave-35 leftovers/deepen + round-54)

- Pending jagent tip `a4ee569` and jterm_core HEAD `858ccf6` remain
  path-patch-only until the tip cohort is pushed/repinned. Covers wave-35
  host/hw inventory leftover pin + chrt/ionice STAGE deepen beside ember/frost
  round-54 smoke.


Updated: 2026-09-29 (refresh pending jagent tip hashes through sticky FE07/FE06/MAX-6 and round-53)

## 2026-09-29 (pending jagent tip refresh — sticky FE07/FE06/MAX-6 + round-53 hashes)

- Pending jagent tip `c773911` and jterm_core HEAD `85bbcac` remain
  path-patch-only until the tip cohort is pushed/repinned.

Updated: 2026-09-29 (refresh pending jagent tip hashes through sticky FE06/FE05/MAX-5 final align)

## 2026-09-29 (pending jagent tip refresh — sticky FE06/FE05/MAX-5 final align)

- Pending jagent tip `1c3d308` and jterm_core HEAD `a4d3b5d` remain
  path-patch-only until the tip cohort is pushed/repinned.


Updated: 2026-09-29 (refresh pending jagent tip hashes through sticky FE06/FE05/MAX-5 final align)

## 2026-09-29 (pending jagent tip refresh — sticky FE06/FE05/MAX-5 final align)

- Pending jagent tip `1c3d308` and jterm_core HEAD `a4d3b5d` remain
  path-patch-only until the tip cohort is pushed/repinned.


Updated: 2026-09-29 (refresh pending jagent tip hashes through sticky FE06/FE05/MAX-5 and round-52)

## 2026-09-29 (pending jagent tip refresh — sticky FE06/FE05/MAX-5 + round-52 hashes)

- Pending jagent tip `1c3d308` and jterm_core HEAD `a4d3b5d` remain
  path-patch-only until the tip cohort is pushed/repinned.


Updated: 2026-09-29 (pending jagent tip through sticky FE06/FE05/MAX-5 and round-52)

## 2026-09-29 (pending jagent tip refresh — sticky FE06/FE05/MAX-5 + round-52)

- Pending jagent tip `1c3d308` and jterm_core HEAD `a4d3b5d` remain
  path-patch-only until the tip cohort is pushed/repinned. Covers anvil 179–183 /
  forge 225–230 sticky FE06/Manchu-full-stop + FE05 find + MAX-5 cancel +
  Celebrate/Rest verify + SitNear/Inspect→Unknown beside round-52 smoke.


Updated: 2026-09-29 (refresh pending jagent tip hashes through sticky FE05/find/MAX-4 final align)

## 2026-09-29 (pending jagent tip refresh — sticky FE05/find/MAX-4 final align)

- Pending jagent tip `d62a9da` and jterm_core HEAD `938e88a` remain
  path-patch-only until the tip cohort is pushed/repinned.


Updated: 2026-09-29 (refresh pending jagent tip hashes through sticky FE05/find/MAX-4 and round-51)

## 2026-09-29 (pending jagent tip refresh — sticky FE05/find/MAX-4 + round-51 hashes)

- Pending jagent tip `d62a9da` and jterm_core HEAD `938e88a` remain
  path-patch-only until the tip cohort is pushed/repinned.


Updated: 2026-09-29 (pending jagent tip through sticky FE05/find/MAX-4 and round-51)

## 2026-09-29 (pending jagent tip refresh — sticky FE05/find/MAX-4 + round-51)

- Pending jagent tip `d62a9da` and jterm_core HEAD `938e88a` remain
  path-patch-only until the tip cohort is pushed/repinned. Covers anvil 175–178 /
  forge 220–224 sticky FE05/Manchu + FE04 find + MAX-4 cancel + Rest→Unknown
  beside round-51 smoke.


Updated: 2026-09-29 (refresh pending jagent tip hashes through sticky FE04/find/MAX-3 final align)

## 2026-09-29 (pending jagent tip refresh — sticky FE04/find/MAX-3 final align)

- Pending jagent tip `de5f73d` and jterm_core HEAD `8b9db5a` remain
  path-patch-only until the tip cohort is pushed/repinned.


Updated: 2026-09-29 (refresh pending jagent tip hashes through sticky FE04/find/MAX-3 and round-50)

## 2026-09-29 (pending jagent tip refresh — sticky FE04/find/MAX-3 + round-50 hashes)

- Pending jagent tip `de5f73d` and jterm_core HEAD `8b9db5a` remain
  path-patch-only until the tip cohort is pushed/repinned.


Updated: 2026-09-29 (pending jagent tip through sticky FE04/find/MAX-3 and round-50)

## 2026-09-29 (pending jagent tip refresh — sticky FE04/find/MAX-3 + round-50)

- Pending jagent tip `de5f73d` and jterm_core HEAD `8b9db5a` remain
  path-patch-only until the tip cohort is pushed/repinned. Covers anvil 171–174 /
  forge 215–219 sticky FE04/syllable + FE03 find + MAX-3 cancel + Celebrate→
  Unknown beside round-50 smoke.


Updated: 2026-09-29 (pending jagent tip through sticky/find/Watch* and round-48)

## 2026-09-29 (pending jagent tip refresh — sticky/find/Watch* + round-48)

- **Cargo.toml stays on published `628811b`** — local jagent HEAD `8690705`
  and jterm_core HEAD `baf880a` remain path-patch-only until the tip cohort is
  pushed; then repin jsh with the family. Anvil `f40fa66` (rounds 161–164) /
  forge `7302823` (203–207) / ember-frost round-48 smokes sit beside.


Updated: 2026-09-29 (pending jagent tip through wave-33 leftovers/setsid + round-49)

## 2026-09-29 (pending jagent tip refresh — wave-33 + round-49)

- **Cargo.toml stays on published `628811b`** — local jagent HEAD `564f716`
  and jterm_core HEAD `e6f94bf` remain path-patch-only until the tip cohort is
  pushed; then repin jsh with the family. Anvil `db42070` (rounds 158–160) /
  forge `acd144e` (200–202) / ember-frost round-49 smokes sit beside wave-33
  device/sysctl leftovers + setsid deepen (CLASSIFY/DISPATCHES STAGE 71).


Updated: 2026-09-29 (pending jagent tip through cancel cohort and round-47)

## 2026-09-29 (pending jagent tip refresh — cancel cohort + round-47)

- **Cargo.toml stays on published `628811b`** — local jagent HEAD `fe74fba`
  and jterm_core HEAD `e72436c` remain path-patch-only until the tip cohort is
  pushed; then repin jsh with the family. Anvil `db42070` (rounds 155–159) /
  forge `acd144e` (196–201) / ember-frost round-47 smokes sit beside.


Updated: 2026-09-29 (pending jagent tip through VS/marks/GlanceAside and round-47)

## 2026-09-29 (pending jagent tip refresh — VS/marks/GlanceAside + round-47)

- **Cargo.toml stays on published `628811b`** — local jagent HEAD `25d0da7`
  and jterm_core HEAD `be18f3c` remain path-patch-only until the tip cohort is
  pushed; then repin jsh with the family. Anvil `042fe04` (rounds 155–157) /
  forge `29fc73d` (196–199) / ember-frost round-47 smokes sit beside the prior
  tip cohort.


Updated: 2026-09-29 (pending jagent tip through bidi/ambient + round-45/46)

## 2026-09-29 (pending jagent tip refresh — bidi/ambient + round-45/46)

- **Cargo.toml stays on published `628811b`** — local jagent HEAD `cf9cb68`
  and jterm_core HEAD `bedcc55` remain path-patch-only until the tip cohort is
  pushed; then repin jsh with the family. Anvil `36a2a79` (rounds 152–154) /
  forge `a9d9eea` (192–195) / ember-frost round-45 smokes sit beside the
  wave-32 / round-46 tip cohort.


Updated: 2026-09-29 (pending jagent tip through bidi/ambient + round-45/46)

## 2026-09-29 (pending jagent tip refresh — bidi/ambient + round-45/46)

- **Cargo.toml stays on published `628811b`** — local jagent HEAD `3883d57`
  and jterm_core HEAD `8f79132` remain path-patch-only until the tip cohort is
  pushed; then repin jsh with the family. Anvil `36a2a79` (rounds 152–154) /
  forge `a9d9eea` (192–195) / ember-frost round-45 smokes sit beside the
  wave-32 / round-46 tip cohort.


Updated: 2026-09-29 (pending jagent tip through bidi/ambient pins and round-45)

## 2026-09-29 (pending jagent tip refresh — bidi/ambient + round-45)

- **Cargo.toml stays on published `628811b`** — local jagent HEAD `f0bc04a`
  and jterm_core HEAD `af7487e` remain path-patch-only until the tip cohort is
  pushed; then repin jsh with the family. Anvil `36a2a79` (rounds 152–154) /
  forge `a9d9eea` (192–195) / ember-frost round-45 smokes also pending the
  push/repin cohort.


Updated: 2026-09-29 (pending jagent tip through Idle/Rest Guard + round-44)

## 2026-09-29 (pending jagent tip refresh — Idle/Rest Guard + round-44)

- **Cargo.toml stays on published `628811b`** — local jagent HEAD `8c9dbf7`
  and jterm_core HEAD `b279e41` remain path-patch-only until the tip cohort is
  pushed; then repin jsh with the family. Anvil `446f3fc` (rounds 148–151) /
  forge `ad2a539` (188–191) / ember-frost round-44 smokes also pending the
  push/repin cohort.


Updated: 2026-09-29 (pending jagent tip through sticky/find/organism and round-42)

## 2026-09-29 (pending tip — round-42 smoke)

- jagent `adeeea8` / jterm_core `c660336` still
  path-patch-only after ember/frost round-42 smoke and anvil 137–140 /
  forge 175–179 Ogham sticky + All whitespace + Guard/Celebrate Full-motion
  pins beside STAGE 71 / between() 93. Push/repin cohort pending.


Updated: 2026-09-29 (pending jagent tip through wave-31 PATH leftovers + round-43)

## 2026-09-29 (pending jagent tip refresh — wave-31 PATH leftovers + round-43)

- **Cargo.toml stays on published `628811b`** — local jagent HEAD `adeeea8`
  and jterm_core HEAD `c660336` remain path-patch-only until the tip cohort is
  pushed; then repin jsh with the family. Anvil
  `1842efb` (rounds 133–136) / forge `7429dbd` (170–174) /
  ember-frost round-43 smokes also pending the push/repin cohort.


Updated: 2026-09-29 (pending jagent tip through sticky/find/notice + round-41)

## 2026-09-29 (pending jagent tip refresh — sticky/find/notice + round-41)

- **Cargo.toml stays on published `628811b`** — local jagent HEAD `eddbaf1`
  and jterm_core HEAD `786f924` remain path-patch-only until the tip cohort is
  pushed; then repin jsh with the family. Anvil
  `82450d0` (rounds 131–132) / forge `96f7bb1` (167–169) /
  ember-frost round-41 smokes also pending the push/repin cohort.


Updated: 2026-09-29 (pending jagent tip through sticky/find/notice + round-40)

## 2026-09-29 (pending jagent tip refresh — sticky/find/notice + round-40)

- **Cargo.toml stays on published `628811b`** — local jagent HEAD `aefca5f`
  and jterm_core HEAD `ef2727c` remain path-patch-only until the tip cohort is
  pushed; then repin jsh with the family. Anvil
  `9adb857` (rounds 129–130) / forge `a25aaf4` (164–166) /
  ember-frost round-40 smokes also pending the push/repin cohort.


Updated: 2026-09-29 (pending jagent tip through STAGE 71 deepen + round-38)

## 2026-09-29 (pending jagent tip refresh — STAGE 71 busybox/DISPATCHES + round-38)

- **Cargo.toml stays on published `628811b`** — local jagent HEAD `aefca5f`
  (openvt/daemonize busybox + pipe-to-bash nests) and jterm_core HEAD
  `ef2727c`
  (DISPATCHES set-eq with STAGE 71 + busybox arity/pipe peels beside
  Inspect/Sit→Unknown `between()` 93) remain path-patch-only until the tip
  cohort is pushed; then repin jsh with the family. Anvil
  `ed761b8` (rounds 122–125) / forge `29d1716` (156–160) /
  ember-frost round-38 smokes also pending the push/repin cohort.


Updated: 2026-09-29 (pending jagent tip through openvt 71 + round-37)

## 2026-09-29 (pending jagent tip refresh — openvt STAGE 71 + between 93 + round-37)

- **Cargo.toml stays on published `628811b`** — local jagent HEAD `ef296ac`
  (openvt STAGE peel + timeout/nice nest) and jterm_core HEAD `04cc282`
  (openvt 71 classify nest beside Inspect/Sit→Unknown `between()` 93) remain
  path-patch-only until the tip cohort is pushed; then repin jsh with the
  family. Anvil `82c17b2` (rounds 117–121) / forge `dd42415` (151–155) /
  ember-frost round-37 smokes also pending the push/repin cohort.

Updated: 2026-09-29 (pending jagent tip through wave-27 PATH leftovers + ambient None)

Updated: 2026-09-29 (pending jagent tip through CelebrateBig 91 lockstep + round-36)

## 2026-09-29 (pending jagent tip refresh — CelebrateBig 91 + ambient hold/rest + round-36)

- **Cargo.toml stays on published `628811b`** — local jagent HEAD `746040c`
  (PATH wave-28 systemd inspector leftovers) and jterm_core HEAD `99d72d2`
  (ambient→hold/rest None beside `between()` 91 / STAGE 70) remain
  path-patch-only until the tip cohort is pushed; then repin jsh with the
  family. Anvil `7822f4a` (rounds 111–116) / forge `fb58cb9` (145–150) /
  ember-frost round-36 smokes also pending the push/repin cohort.

## 2026-09-29 (pending jagent tip refresh — wave 27 PATH identity/agent + ambient)

- **Cargo.toml stays on published `628811b`** — local jagent HEAD `cd32d7a`
  (PATH identity/agent leftover non-peel pin: chcon/sg/newgrp/ssh-agent/…) and
  jterm_core HEAD `89c2320` (ambient→vigil/celebrate None + STAGE leftovers
  lockstep, `between()` still 91, STAGE len 70) remain path-patch-only until
  the tip cohort is pushed; then repin jsh with the family. Anvil `006e4bf`
  (rounds 105–107) / forge `5f17d66` (139–141) / ember-frost round-34 smokes
  also pending the push/repin cohort.

Updated: 2026-09-29 (pending jagent tip through busybox/pipe nests + CLASSIFY set-eq)

## 2026-09-29 (pending jagent tip refresh — wave 27 busybox/pipe + CLASSIFY)

- **Cargo.toml stays on published `628811b`** — local jagent HEAD `9cd0211`
  (busybox applet + pipe-to-bash nest deepenings for uclampset/gamemoderun/
  gnome-session-inhibit) and jterm_core HEAD `68982a3` (STAGE arity/pipe peels +
  CLASSIFY_FORMS set-eq with STAGE_PREFIXES len 70) remain path-patch-only
  until the tip cohort is pushed; then repin jsh with the family. Anvil
  `e0eb8b2` (rounds 101–104) / forge `178d09b` (135–138) / ember-frost
  round-32 smokes also pending the push/repin cohort.

Updated: 2026-09-29 (pending jagent tip through wave-26 PATH leftovers)

## 2026-09-29 (pending jagent tip refresh — wave 26 PATH non-launcher leftovers)

- **Cargo.toml stays on published `628811b`** — local jagent HEAD `3a11135`
  (PATH non-launcher leftover pin: snice/skill/run-mailcap/xdg-open) and
  jterm_core HEAD `511aec1` (STAGE len 70 + wave-26 leftovers out of STAGE)
  remain path-patch-only until the tip cohort is pushed; then repin jsh
  with the family.

Updated: 2026-09-29 (pending jagent tip through STAGE 70 + gnome arity/nest)

## 2026-09-29 (pending jagent tip refresh — wave 25 STAGE 70 + gnome nest)

- **Cargo.toml stays on published `628811b`** — local jagent HEAD `543415b`
  (uclampset/gamemoderun see-through; gnome-session-inhibit timeout/nice nest)
  and jterm_core HEAD `ee39a12` (STAGE len 70 + membership/DISPATCHES/
  CLASSIFY_FORMS lockstep + gnome-session-inhibit arity edges + classify nest)
  remain path-patch-only until the tip cohort is pushed; then repin jsh with
  the family.

Updated: 2026-09-29 (pending jagent tip through STAGE 70 wave 25)

## 2026-09-29 (pending jagent tip refresh — wave 25 uclampset/gamemoderun STAGE 70)

- **Cargo.toml stays on published `628811b`** — local jagent HEAD `543415b`
  (uclampset / gamemoderun see-through; gnome-session-inhibit nest deepen) and
  jterm_core HEAD `ee39a12` (STAGE len 70 + Guard*→Celebrate* None + classify
  nest/arity polish) remain path-patch-only until the tip cohort is pushed;
  then repin jsh with the family.

Updated: 2026-09-29 (pending jagent tip through STAGE 68 wave 24)

## 2026-09-29 (pending jagent tip refresh — wave 24 gnome-session-inhibit STAGE 68)

- **Cargo.toml stays on published `628811b`** — local jagent HEAD `a8dad03`
  (gnome-session-inhibit see-through; timeout/nice nest deepen; setuidgid `--`)
  and jterm_core HEAD `09d3a97` (STAGE len 68 + fail-closed nest/transparency
  + output_notice/organism polish) remain path-patch-only until the tip cohort
  is pushed; then repin jsh with the family.

Updated: 2026-09-29 (pending jagent tip through STAGE 67 wave 23)

## 2026-09-29 (pending jagent tip refresh — wave 23 daemonize STAGE 67)

- **Cargo.toml stays on published `628811b`** — local jagent HEAD `a7474e9`
  (daemonize / setlock / s6-setuidgid see-through; PATH-probe leftovers for
  s6-sudo / multilog / runsv) and jterm_core HEAD `a442971` (STAGE len 67 +
  classify see-through + leftover outs + nested/arity pins) remain
  path-patch-only until the tip cohort is pushed; then repin jsh with the
  family.

Updated: 2026-09-29 (pending jagent tip through STAGE 64 + wave 23)

## 2026-09-29 (pending jagent tip refresh — STAGE 64 + wave 23)

- **Cargo.toml stays on published `628811b`** — local jagent HEAD `967c2d4`
  (systemd-socket-activate STAGE 64; daemonize/setlock/s6-setuidgid) and
  jterm_core HEAD `55c798a` (STAGE len 67, `between()` 76) remain
  path-patch-only until the tip cohort is pushed; then repin jsh with the
  family.

Updated: 2026-09-29 (pending jagent tip through systemd-socket-activate STAGE 64)

## 2026-09-29 (pending jagent tip refresh — wave 22 socket-activate + STAGE 64)

- **Cargo.toml stays on published `628811b`** — local jagent HEAD `af4f101`
  (systemd-socket-activate see-through; PATH-probe leftovers for dbus-launch /
  flatpak-spawn / snap; chrt/schedtool/setpriv already STAGE) and jterm_core
  HEAD `1391c88` (STAGE len 64 + classify see-through + membership pin)
  remain path-patch-only until the tip cohort is pushed; then repin jsh with
  the family.

Updated: 2026-09-29 (pending jagent tip through systemd-inhibit STAGE 63)

## 2026-09-29 (pending jagent tip refresh — wave 21 systemd-inhibit + STAGE 63)

- **Cargo.toml stays on published `628811b`** — local jagent HEAD `c4e71a2`
  (systemd-inhibit see-through; PATH-probe leftovers for socket-activate /
  aa-enabled) and jterm_core HEAD `81c4679` (STAGE len 63 + ambient
  VisualTransition N/A pin + CrossBlockSearchReport constructor contract)
  remain path-patch-only until the tip cohort is pushed; then repin jsh with
  the family.

Updated: 2026-09-29 (pending jagent tip through wave 20 edge pins + classify STAGE audit)

## 2026-09-29 (pending jagent tip refresh — wave 20 edge pins + classify STAGE audit)

- **Cargo.toml stays on published `628811b`** — local jagent HEAD `5e09180`
  (systemd-cat / aa-exec edge-case pins; see-through; PATH-probe leftovers)
  and jterm_core HEAD `60c7378` (STAGE len 62 + classify membership pin for
  all prefixes) remain path-patch-only until the tip cohort is pushed; then
  repin jsh with the family.

Updated: 2026-09-29 (pending jagent tip through wave 20 systemd-cat/aa-exec)

## 2026-09-29 (pending jagent tip refresh — wave 20 systemd-cat / aa-exec)

- **Cargo.toml stays on published `628811b`** — local jagent HEAD `ae81682`
  (systemd-cat / aa-exec see-through; PATH-probe leftover notes; strace /
  scriptlive and prior wrapper arms) remains path-patch-only until the tip
  cohort is pushed; then repin jsh with the family. jterm_core STAGE_PREFIXES
  len == 62 mirrors those two launchers (+ wave 19's strace/scriptlive).

## 2026-09-29 (pending jagent tip refresh — wave 19 strace / scriptlive)

- **Cargo.toml stays on published `628811b`** — local jagent HEAD `17a89b7`
  (strace / scriptlive see-through; dbus-run-session / runcon / xvfb-run and
  prior wrapper arms) remains path-patch-only until the tip cohort is pushed;
  then repin jsh with the family. jterm_core STAGE_PREFIXES len == 60 mirrors
  those two launchers (+ wave 18's three).

## 2026-09-29 (pending jagent tip refresh — wave 18 launchers)

- **Cargo.toml stays on published `628811b`** — local jagent HEAD `804c320`
  (dbus-run-session / runcon / xvfb-run see-through; catchsegv/run-parts/qemu
  probe notes; bubblewrap/bwrap danger parity and prior wrapper arms) remains
  path-patch-only until the tip cohort is pushed; then repin jsh with the
  family. jterm_core STAGE_PREFIXES len == 58 mirrors those three launchers.

## 2026-09-29 (pending jagent tip refresh — bubblewrap / unshare note)

- **Cargo.toml stays on published `628811b`** — local jagent HEAD `476c015`
  (bubblewrap/bwrap danger reason parity for `--ro-bind / / rm -rf /`;
  unshare/nsenter documented as PIPE_INTERPRETERS not STAGE_PREFIXES;
  annotate-output and prior wrapper see-through arms) remains
  path-patch-only until the tip cohort is pushed; then repin jsh with the
  family.

## 2026-09-29 (vendored-script header parity)

- **Bodies still match `jterm_core` vendored copies** — `install-jsh.sh` pin
  `b6928e5` and `jsh-remote.sh` pin `fd605616` unchanged; only provenance
  headers differ on the core side. No header/body resync needed this wave.

## 2026-09-29 (pending jagent tip refresh)

- **Cargo.toml stays on published `628811b`** — local jagent HEAD `1aaad24`
  (annotate-output / torsocks / proxychains / cgexec / schedtool / fakeroot /
  proot / firejail / softlimit / chpst / setuidgid / envdir / rlwrap /
  eatmydata / chronic / numactl / flock see-through) remains path-patch-only
  until the tip cohort is pushed; then repin jsh with the family.

## 2026-09-29 (pending jagent repin)

- **Cargo.toml stays on published `628811b`** — do not repin to unpublished
  local tips. Local jagent HEAD `10eca1a` (and intervening
  `bde9376`/`9471b1b`/`323119c`/`2e966a9`) adds wrapper see-through arms that
  `jterm_core` already path-patches for DISPATCHES tests. After those tips are
  pushed, repin jsh (and the family) in one cohort; until then keep the
  published rev and treat local tips as path-patch-only.

## 2026-09-29 (vendored script sync note)

- **Vendored jterm copies stay body-identical** — `jterm_core` provenance pins
  `jsh-remote.sh` at `fd605616` and `install-jsh.sh` at `b6928e5` (last commits
  that touched each script). Bodies match this tree; only the four-/five-line
  provenance headers differ. No script body resync needed this wave.

## 2026-09-29 (family pin align)

- **jagent pin `6ed0b9f` → `628811b`** — same exec-child classification waves as
  `jterm_core` / forge. No jterm_core dependency.

Updated: 2026-09-28 (wave 8)

## 2026-09-28 (wave 8)

- **`jobs -ps` / clustered shorts** — `-p` with `-s` prints stopped PIDs only
  (mirroring `-pr` for running). Clustered spellings such as `-ps`/`-sp` are
  accepted; unknown letters still fail closed. A unit regression pins the
  stopped-pid filter.

## 2026-09-28 (wave 7)

- **`jobs -s`** — restricts listings to stopped jobs only; `-r` and `-s` are
  mutually exclusive with status 2. A unit regression pins the stopped-only
  filter.

## 2026-09-28 (wave 6)

- **`jobs -r`** — restricts listings or pid output to running jobs only;
  `-pr`/`-rp` prints running PIDs without stopped ones. Extra arguments after
  flags are rejected with status 2. A unit regression pins the running-only
  filter.

## 2026-09-27 (wave 5)

- **`jobs -p`** — prints one decimal pid per line for each active (running or
  stopped) job, mirroring bash's machine-readable listing. Extra arguments are
  rejected with status 2. A unit regression pins the active-only filter.

This baseline unifies command discovery, separates executable AI suggestions
from read-only explanations, completes workflow parameter filling, and fixes
Agent capture, closure UTF-8, and assignment-only command-substitution status
regressions on top of the diagnostics, AI, persistence, execution I/O,
parser/completion, terminal text, helper-resolution, and installer hardening
described below.

## 2026-08-22 ten-round AI and Agent boundary hardening

1. `AiConfig` Debug exposes only provider/length/presence metadata.
2. `AiRequest` and nested `AiContext` Debug expose counts and byte lengths,
   never prompt, cwd, history, Git, or failure contents.
3. An explicitly empty or padded `JSH_AI_MODEL` is preserved for validation
   instead of silently selecting the default model.
4. `JSH_AI_BASE_URL` follows the same exact-value, absence-only default rule.
5. Ollama proxies can use exact `OLLAMA_API_KEY` or the app-scoped fallback;
   invalid key bytes still fail at the shared request boundary.
6. Explain-command JSON escapes its own closing-tag spelling without changing
   the string obtained by JSON decoding.
7. The extra shell-context JSON envelope applies the same representation-safe
   closing-tag rule.
8. Agent READY authentication now requires the marker followed by clean EOF,
   not merely a marker observed on an open channel.
9. Inherited control/report/nonce descriptors accept only canonical ASCII
   decimal spellings with no signs, spaces, or leading-zero aliases.
10. The fixed-size cwd capability nonce is checked with a full-length,
    non-short-circuit XOR comparison before any reported cwd is considered.

## 2026-08-22 twenty-round Agent child-channel hardening

1. Readiness failures now retain a typed unexpected/duplicate/read issue.
2. The channel accepts one exact `R` marker and no alternative byte.
3. A readiness drain has a fixed 64-byte work budget per event-loop pass.
4. The readiness state machine stops reading immediately after its first
   protocol issue.
5. Authentication still requires both the one marker and clean EOF.
6. Descriptor environment text has an explicit 10-byte pre-parse ceiling.
7. Control, cwd-report, and nonce channels must be three distinct FIFO
   identities, not merely three different descriptor numbers.
8. Nonce input requires exactly 32 bytes followed by EOF; short and extra
   inputs have direct regressions.
9. The cwd accumulator records its declared expected frame size as soon as the
   eight-byte prefix arrives.
10. A wrong magic prefix is rejected on the first mismatching byte.
11. Zero and oversized declared cwd lengths are rejected before the payload is
    retained.
12. Any byte beyond the declared frame size rejects the report immediately.
13. Each cwd-report drain is capped at 64 KiB while a maximum legal frame
    completes across successive nonblocking passes.
14. An invalid report closes the parent reader, giving a would-be flooding
    writer `EPIPE` instead of allowing it to block child shutdown.
15. Cumulative received-byte accounting remains available without retaining
    bytes past the frame ceiling.
16. Encoded and decoded cwd paths explicitly reject NUL bytes.
17. Empty/relative cwd paths remain invalid at both encode and decode gates.
18. Frame-buffer Debug and setup errors expose status/counts only, never cwd or
    nonce bytes; cwd setup errors no longer echo the path.
19. Regressions cover duplicate readiness floods, early malformed frames,
    invalid-writer closure, and the 65,576-byte maximum valid frame.
20. README now documents EOF authentication, distinct pipe identities,
    incremental framing, per-pass fairness, and fail-closed reader shutdown.

## Completed since the previous handoff

- Job specs `%−`, `%N`, and bare `N` now ignore completed entries that are still
  waiting for a done notification, and `fg`/`bg` refuse them instead of
  resurrecting a reaped pid. Regressions cover the stale-table window and the
  builtin refusal path.
- `%?substring` (and bare `?substring`) now resolve to the newest active job
  whose command contains the substring; empty patterns and completed jobs are
  rejected. Regressions cover match order and refusal paths.
- `disown` accepts multiple job specs in one invocation, mirroring `wait`, and
  returns the last failing status when any spec is invalid.
- `expand_command_sub` now records the reaped child's exact exit or signal
  status at the existing `ShellState` handoff. Assignment-only commands consume
  the last such status, including across multiple assignments, so
  `out=$(false)` no longer returns 0 and bypasses `ERR`/`set -e`. Pipe, fork,
  and wait failures fail closed with status 1. The child executes its parsed
  body through `execute_program`, so `exit` and an explicitly enabled `set -e`
  stop the body instead of letting a later command overwrite output and status.
  Before that handoff it applies Bash's inheritance gates: parent `errexit` is
  cleared unless `inherit_errexit` is enabled, and the inherited `ERR` trap is
  cleared unless tracked `errtrace`/`set -E` is enabled. A trap declared inside
  the substitution remains intact. Execution regressions cover arbitrary
  nonzero status, rightmost-substitution precedence, both child termination
  paths, default and opt-in inheritance, explicit inner traps, outer `ERR`, and
  outer errexit.
- The jagent pin advances to `a462ec8` and both ordinary AI and Agent traffic
  adopt its full `HttpRequest::validate_transport` postcondition. The hidden
  model child revalidates its decoded public request immediately before
  constructing an HTTP client, so duplicate/non-canonical headers,
  duplicate body members recursively, non-object/oversized bodies, remote
  cleartext origins, and port zero never reach DNS or a socket. The new shared
  raw-JSON preflight also rejects recursive duplicate members across complete
  responses, stream deltas, JSON-in-text actions, and native-tool arguments
  before session ingestion. Ordinary editor AI now carries bounded response
  bytes directly into that preflight instead of first decoding a last-wins
  `serde_json::Value`. The independently invokable hidden transport also
  decodes its private outer envelope into a deny-unknown-fields typed schema,
  rejecting duplicate or unknown fields before DNS or a socket. Unknown
  provider values are classified without being echoed. Loopback HTTP policy is
  now provider-neutral, matching jagent and jterm_core for local
  OpenAI-compatible and Anthropic proxies as well as Ollama. Both ureq clients
  force these validated clear-text loopback requests to connect directly
  rather than forwarding credentials through an inherited `*_PROXY`; HTTPS
  retains the user's proxy configuration. The shared preflight also rejects
  serde_json's private RawValue sentinel before a feature-unified Value decoder
  could reinterpret its string as a second, unchecked JSON document.
- The public execution-journal v1 bounds now include execution/session id
  ceilings, and a frozen jterm_core output-event fixture is folded by jsh's
  own reader. Its twin core fixture covers start/finish/output, multiline
  commands, and the migrated `rsh_execution_version` spelling.
- `command_catalog` is the discovery contract above the classic and value
  execution tables. Help, command completion, `compgen`, highlighting, typo
  repair, and builtin classification now consume its sorted, unique view.
  Contract tests prove it is exactly the union of both routing tables, every
  public command has help metadata, aliases resolve canonically, and `ls`/`ps`
  remain value-aware only in pipeline context. `def` and `reverse` now carry
  signatures instead of disappearing from signature-driven surfaces.
- Editor AI requests explicitly name Generate, Fix, or Explain and carry a
  monotonically increasing request ID. Explanations have a separate system
  prompt, response validator, size/line bounds, and read-only render state with
  no route into the command buffer or ghost suggestion. A response changes the
  editor only when both its ID and response type match the active request;
  leaving a prompt or editing during a request invalidates that authority and
  late replies are drained.
- Ctrl-G workflow selection now enters a real parameter session. Defaults and
  suggestions are visible and editable, completion inserts the final command
  for review only, cancellation restores the original editor line, and long
  lists scroll around the selected item. Template rendering is single-pass and
  bounded so substituted values cannot recursively create placeholders or
  expand a valid definition without limit. Only declared parameters are
  substituted; Docker/Go/Helm moustache expressions remain literal.
  `workflow`/`wf` exposes the same registry non-interactively. The public Rust
  rendering/session helpers now return `Result`, an intentional 0.x API change
  that prevents callers from silently accepting invalid or oversized output.
- Agent capture pipes are `O_CLOEXEC`. The one-shot child receives only the
  duplicated stdout/stderr destinations, never the capture reader, so a
  detached continuous writer gets `SIGPIPE` after capture closes instead of
  leaving itself and a waiting jsh orphaned. The regression test records the
  writer PID and proves it exits. Linux/Android use atomic `pipe2`; other Unix
  targets use a checked `fcntl(FD_CLOEXEC)` fallback, and CI now checks the
  macOS source-install path.
- Closure expression strings advance on UTF-8 character boundaries. Unicode
  literals now round-trip through both `each` and `par-each` instead of being
  rebuilt as one Latin-1 character per source byte.
- CI matches the documented release gate more closely: warning-free Clippy is
  enforced for both feature sets, tests use no-fail-fast without accidentally
  running Criterion benchmarks or excluding doctests, and API documentation is
  built in its own job.

- `jsh doctor` inspects runtime/terminal state, the effective startup home and
  startup file, persistence namespaces and existing private files, trusted
  helpers, the configured execution journal, and opt-in AI configuration. It
  never sources a file, starts a helper, contacts a provider, or prints a
  credential. JSON reports have `schema_version: 1` and a `healthy` bit;
  `--strict` turns warnings into status 1 for CI, and `--rcfile` diagnoses the
  exact file an interactive launch would use.
- Startup and persistence diagnostics distinguish `JSH_REAL_HOME` from the
  state-writing `$HOME`, and distinguish `$HOME/.jsh/sessions` from the XDG
  execution journal. Existing persistence entries are checked with
  `symlink_metadata` for file type, owner, hard links, and unsafe write bits
  without following them. Custom/disabled journal configuration is reflected
  in the paths that are checked.
- Long single-value options accept `--command=`, `--rcfile=`, and `--session=`.
  Repeated `--rcfile`/`--session` values are rejected instead of silently
  replacing one another, and immediate help/version output treats a closed
  downstream pipe as a normal consumer exit.
- Directory frecency records interactive navigation only. A script's `cd` no
  longer mutates `~/.jsh_z` or emits a persistence warning from an otherwise
  unrelated non-interactive command.

- The optional Agent integration now exact-pins jagent 0.7 and uses
  `prepare_agent_request`/`AgentRequestSpec` plus
  `accept_agent_response` end to end. The cancellable HTTP child returns the
  intact provider envelope instead of discarding completion/tool metadata;
  the parent decodes it with the same prepared value that built the request.
  `JSH_AGENT_PROTOCOL=text|native-tools` selects the wire encoding (Text is the
  compatible default), while both converge on the same explicit proposal
  review state machine. Local action-size, visual-spoof, and danger-policy
  backports removed by this migration now come from the shared 0.7 core.
- The pin advances to jagent `d52002e` and jsh now intersects provider support
  with a strict `JSH_AGENT_PEER_CAPABILITIES` token before preparing a request.
  Missing discovery retains the legacy Text+Complete path; explicit protocol
  selection wins only when both sides support it, and this transport never
  guesses streaming. `jsh doctor` reports malformed/version/unsupported
  negotiation using bounded generic diagnostics that never echo the token.
- Approved-command capture now carries a typed private `Exited`/`Failed`
  result into jagent's existing observation APIs. Snapshot, pipe, setup, and
  spawn failures are reported as `FailedToStart`. The one-shot child has a
  separate CLOEXEC readiness pipe and emits its sole byte only after claim,
  bounded load, state restore, and cwd setup; stdout/stderr are never control
  data, so an internal child exit 1 before READY is also `FailedToStart`.
  Post-READY signal or status-observation failures use the current pin's
  conservative `Cancelled` bucket because it has no signal/unknown variant.
  None becomes synthetic exit code 1. Regressions cover parent pre-spawn
  failure, child pre-READY exit 1, real post-READY exit 1, one-winner readiness,
  and jagent snapshot restore. jagent's compatibility-first v1 emission, v2
  peer-aware opt-in, and public execution-outcome type must be published first;
  only then should jsh repin and replace this compatibility bridge.

- The single outbound AI funnel uses jagent's reported request builder and
  fails closed if jagent would omit anything after jsh has already bounded the
  history. The reported omission count drives a model-facing incomplete-context
  notice. Raw and redacted system text, the optional separator, and that notice
  share jagent's 64 KiB byte limit with checked arithmetic; trusted system
  instructions are never shortened and an omission notice is never dropped to
  make a request fit.

- `SessionSnapshot` no longer derives `Deserialize`. `decode_snapshot` is the
  only wire path into one, and it drives `DeserializeSeed`/`Visitor`
  implementations that charge as they build: every map and sequence stops at the
  first entry past *its own* limit, every string is measured before it is owned,
  and the text budget is shared across fields rather than reset per collection.
  The structural preflight bounded the document; it could not express "8 000
  functions and 8 000 environment variables are the same shape and only one of
  them is allowed", so those per-field rules were previously met only after the
  whole structure existed. `validate_snapshot_logical` is unchanged and is now a
  backstop rather than the only check. Legacy migration is untouched: unknown
  fields are still ignored so a snapshot from a newer build restores what this
  one understands, `environment_context` still defaults, and every other field
  is still required. Repeated fields are now refused rather than resolved to the
  last one — two values for `session_id` in one document is not something this
  build wrote, and picking either is a guess. The limit tests call
  `decode_snapshot` directly, without the audit, so a rejection there is proof
  the check moved into decoding rather than merely still existing.

- `jsh-remote.sh` has three tiers rather than two, and the new middle one is the
  default. Deployment needs a directory that can *execute* a file; integration
  needs one that can merely be *written* to, because `bash --rcfile` reads its
  argument and never runs it — `noexec` refuses `execve` and permits `write(2)`,
  so the middle tier survives precisely the case that strands the first. It
  hands the destination's own bash a throwaway rc that emits the same OSC 133
  A/B/C/D and OSC 7 marks `src/osc.rs` does, so the terminal keeps blocks, cwd
  tracking and exit codes; it buys back none of jsh, because jsh is not there.
  The destination's `~/.bashrc` is sourced first so aliases and prompt survive,
  and the file is deleted with the sandbox. `C` comes from `PS0`, not a `DEBUG`
  trap: `PS0` is printed after a command is read and before it runs, which is
  that point exactly, and it fires once per command line with no guards against
  firing for `PROMPT_COMMAND` itself. Below bash 4.4 there is no `PS0`, so the
  other three marks are installed and blocks do not form; `ash`-only images fall
  through to the plain shell as before.

- `JSH_HELPER_<NAME>` names an explicit absolute path for a helper program, so a
  layout that does not use the fixed candidate list — Nix, a Homebrew-style
  prefix, an immutable root — keeps the `.bashrc` import, the Git prompt and
  desktop notifications instead of silently losing them. It is not a return to
  PATH lookup: PATH is mutable shell state any sourced script can rewrite, while
  this is one path that must still pass `trusted_explicit_executable`. That check
  now resolves symlinks (`/run/current-system/sw/bin/git` and
  `/etc/alternatives` indirection are the normal case) and walks the *whole*
  resolved directory chain rather than the leaf and its immediate parent: a
  binary in a private directory under a world-writable ancestor is not safe,
  because the ancestor can be renamed away and replaced wholesale. A configured
  path that fails yields no helper rather than falling back to the automatic
  candidate — starting a different binary than the one that was named is worse
  than the feature being missing — and says so once per helper per process,
  because resolution happens from a prompt callback and a notification thread.

- Model requests are cancellable rather than merely abandonable, on **both** AI
  lanes. A blocking ureq read cannot be interrupted in place, so running it on a
  worker thread only ever achieved half the job: INT released the foreground, but
  the request stayed connected and billed — and held the single-flight slot —
  until the provider's read timeout, refusing every request in that window with
  "a previous model request is still shutting down". The request now runs in a
  child process (`--jsh-internal-model-request`, dispatched from
  `internal_child_entrypoint` before any startup work), and cancelling it kills
  the process group. The in-flight gate is gone entirely because there is no
  longer a previous request to wait for.

  The editor's everyday AI — `#`+Enter, Ctrl-F, Alt-E — goes through the same
  child. It used to be the counterexample: `AiWorker` ran ureq on the
  `jsh-ai-worker` thread and `Editor::invalidate_ai_request` only dropped the
  reply, so Ctrl-C restored the prompt while the request stayed connected for up
  to 30 s and, with both worker channels holding exactly one item, the next AI
  keypress could do nothing at all with nothing shown. `AiCancellation` is the
  editor's half: a shared high-water mark of the last request id the editor gave
  up on, so cancelling is race-free against a request that is still queued, and
  the worker polls it as the transport's cancel predicate. A submission the
  worker refuses now reports *why* — a busy slot and a dead worker read
  differently — instead of returning a bare `false`. The envelope carries a
  `lane`, because the two lanes do not share their budgets: the Agent waits
  minutes for a megabyte, the editor 30 s with response-header caps, and the
  child answers with the provider's status plus its untouched body so each
  lane's parent applies its own precedence (the editor reports the provider's
  own error member; the Agent discards a non-2xx body unseen). The child is this same binary, so TLS verification, the
  zero-redirect policy, the response header caps and the body ceiling are the
  unchanged code in `perform_model_request`; only where it runs moved. The
  ceiling now wraps the transparently decoded body reader (currently gzip) as
  well as ureq's lower wire reader, so compressed responses cannot expand into
  an unbounded child String. The
  envelope travels on stdin — never argv — because it carries the API key, and
  it is jsh's own versioned JSON rather than serde on jagent's types.
- Agent `[i] insert` applies jsh's own exact-review gate before a proposal can
  reach the prompt. `[y]` re-scans the approved command and demands the literal
  word RUN; `[e]` re-checks what the user retyped; `[i]` had neither, yet it is
  the branch whose result lands in the line buffer as ordinary typed input that
  one Enter executes. jagent's `validate_command` is not that gate: its
  invisible-character table is deliberately a subset of jsh's, stopping at
  U+FFF8 and keeping the assigned interlinear annotation anchors U+FFF9..=U+FFFB
  that a terminal still renders as nothing — so a proposal could be displayed as
  a visible `\u{fff9}` escape and then executed spelled as nothing at all.
  `review_proposal` now refuses such a command before the session moves to
  ManualReview, and `Editor::take_editor_prefill` enforces the same rule at the
  seam itself, so the invariant belongs to the boundary rather than to its
  current only producer.
- `io_guard::bounded_command_session` generalises `bounded_command_output` with a
  stdin payload, a cancellation predicate polled every ≤100 ms, and an opt-in
  `PR_SET_PDEATHSIG`. The payload is written from a helper thread that is always
  joined: writing inline would deadlock against our own drain loop once it
  exceeds the pipe buffer, and detaching it would outlive the child holding a
  copy of whatever secret it carries. `die_with_parent` closes the one edge a
  process has that a thread did not — a `SIGKILL`ed shell cannot run any of its
  own kill paths, so without it a request could outlive the shell entirely.
  `tests/model_transport_tests.rs` asserts that with a positive control: it
  proves a transport child *is* running against a stalled provider before
  asserting that none survives, and reads `/proc` rather than grepping `ps`,
  whose output contains the harness's own command line.
- `scripts/jsh-remote.sh` runs jsh on a destination that has no jsh: it probes
  the machine, stages a verified static musl artifact locally, pushes it, proves
  its identity after it lands, executes it, and tears the sandbox down.
  `--persist` (default) caches the binary under the destination's `$HOME` and
  lets jsh keep its own dot-files there; `--incognito` redirects `HOME` and the
  XDG variables at a sandbox that is deleted on exit, so a shared account is
  never written to. ssh and `docker exec` are both supported; ssh reuses the
  same `ControlPath` jterm1 builds, so the probe, the push, the session, and the
  teardown share one authenticated connection. A sandbox that recorded an owner
  pid is swept the moment that owner is gone rather than waiting out an age
  guard — SIGKILL is the only way one outlives its session, and for `--incognito`
  that directory is precisely what the mode promised would not survive; the age
  guard now applies only to a sandbox that never recorded an owner, which is the
  one case it was actually for. `scripts/test-jsh-remote.sh`
  covers both transports against stub `ssh`/`docker` binaries — the ssh stub
  reproduces ssh's join-the-words-and-reparse behaviour, which is what makes the
  quoting testable at all.
- `JSH_REAL_HOME` splits "the home a person types" from "the home this shell
  writes to". `ShellState::home_dir` — which already backed `~`, bare `cd`, the
  prompt's `~/…` abbreviation, completion display, and startup-file lookup — now
  resolves through `environment::resolve_home_dir`, while every state path keeps
  calling `dirs::home_dir` and therefore keeps landing in `$HOME`. That is what
  makes `--incognito` usable: the sandbox still captures everything jsh writes,
  but `cd ~` goes where the operator means. An override that is not an existing
  absolute directory is ignored, never fatal, and the variable is excluded from
  session snapshots so one machine's home cannot follow a session to another.
- jterm1 and jterm4 can drive `jsh-remote.sh` from `[[remote_hosts]]` via a
  `deploy` key. The script is vendored into `jterm_core/scripts/` and published
  by `jterm_core::vendored_script`, the same way `install-jsh.sh` already was, so
  changing the canonical copy here means re-vendoring there.
- `install-jsh.sh --stage-dir DIR [--target TRIPLE]` downloads, checksums, and
  unpacks a release artifact without installing it, so the remote launcher does
  not carry a second copy of the download-and-verify logic. Staging deliberately
  skips the `--version` probe: the artifact is usually for another architecture
  and cannot run here, so the identity check moves to the destination.

- `scripts/install-jsh.sh` requires a published, format-checked SHA-256 and
  refuses to install unverified bytes; verifies a detached minisign signature
  over `manifest.json` against a pubkey pinned in the installer before trusting
  any digest or version from that manifest; still requires the same-origin
  `.tar.gz.sha256` sidecar and demands it equal the signed-manifest digest;
  bounds every download by size and keeps redirects on HTTPS; validates the
  version, target, and base-URL grammars before they reach a URL or a path,
  including the version read from the release manifest; lists an archive and
  refuses links, special files, traversal, absolute paths, and extra members
  before extracting only the expected binary; makes the update-check cache, the
  staged binary, and the rollback restore use unpredictable, private,
  atomically replaced names; and bounds the `--version` probe with a deadline
  plus a file instead of a pipe, so a descendant that inherits the probe's
  stdout cannot hang the installer.
  `scripts/test-install-jsh.sh` covers the absent and malformed checksum, the
  missing/bad manifest signature, a sidecar that disagrees with the signed
  manifest, the symlink, extra-member and traversal archives, the rejected
  grammars, and the cache's permissions and symlink safety. It also injects a
  failed installed-binary self-check to verify both atomic rollback and the
  truthful fallback when the rollback rename itself fails.
- `post_chat_response` enforces explicit response-header count and
  cumulative-byte limits before reading a body. The body cap is applied both
  below ureq's content decoder and to the decoded reader, so compressed input
  cannot expand past the jagent JSON envelope ceiling; headers are parsed and
  retained before either body limit applies.

## Remaining boundaries

After changing either canonical script, synchronize and test every vendored
jterm copy. `jterm_core/scripts/install-jsh.sh` carries `install-jsh.sh`, and
`jterm_core/scripts/jsh-remote.sh` carries the launcher. Vendor bodies match
script tips `b6928e5e8291deed5d19e44f47cc6d836668ffc3` (installer) and
`fd605616b56bd73265a3a6141c814938aa2859f9` (remote); each differs from its
canonical copy only by a short provenance header. Signature/tool failures in
`--check --json` now return an error object with no latest version or update
offer. Digest extraction works on older mawk while still requiring exactly
64 hexadecimal characters. Installer and remote acceptance tests use real,
ephemeral minisign signatures, including failed verification and deployment.

## Release checks

```text
cargo fmt --all -- --check
cargo test --locked --all-features --no-fail-fast
cargo test --locked --no-default-features --no-fail-fast
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo clippy --locked --all-targets --no-default-features -- -D warnings
cargo doc --locked --all-features --no-deps
shellcheck -s sh scripts/install-jsh.sh scripts/jsh-remote.sh
./scripts/test-install-jsh.sh
./scripts/test-jsh-remote.sh
```

## 2026-10-27 — request-bound Agent completion

Pinned jagent f269c3c6. The model loop now captures its request identity before
transport and uses checked success/failure APIs; stale callbacks cannot offer
retry or consume the current turn. Protocol failures retain the existing bounded
retry policy, interrupt handling, explicit proposal review and execution path.
No persistent wire format or prompt/decoder policy changed.

Validation: Rust 1.99.1 Agent tests 47 passed, 4 ignored; Rust 1.89.0 locked
check passed. Rust 1.86 is blocked by pre-existing lockfile dependencies:
serde-saphyr 2.0 requires 1.89; annotate-snippets/encoding_rs require 1.88.
The shared consumer lifecycle suite covers delayed, duplicate, cross-session,
restored and concurrent-retry callbacks. No live-provider requests were made.

## 2026-10-30: remote experiment staging foundation

Added embedded `remote-*` commands and a replaceable signed HTTPS gateway client.
The fsynced remote ledger binds campaign/manifest/config/trial/commit/stage/seed,
reserves full GPU-seconds before IO, records cancel intent, and recovers by lookup
without a second submit. Signed nonce-bound responses, stable JobId, metric hash,
lease and frozen guardrails are checked before evidence is stored. Unknown remote
outcomes never release budget. Production Alibaba gateway/watchdog/SDK integration
is NOT included or validated. No DLC credentials/resource allocation were available.

Remote evidence is staged separately: existing local `run`/`auto-run`, incumbent
selection and jagent dependency pin are unchanged. This explicitly avoids mixing
local and remote evaluator populations. New protocol tests use a real local HTTP
mock, not real GPUs. See docs/autoresearch-remote.md for commands, limits, failure
semantics, official API mapping and remaining deployment requirements.

Validation: 16 remote HTTP/embedded tests passed; all seven targeted native
research integration tests passed (auto, bridge, CLI, ledger, remote). Existing
Python research discovery passed 161 tests with 30 binary-only skips before the
last three additional remote cases; the native suites subsequently exercised
binary paths. Strict all-target no-default-features Clippy, cargo check, formatting
and whitespace checks passed. No Rust 1.86 rerun or real DLC integration was done.
