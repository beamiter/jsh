# Changelog

## Unreleased

### Filtered JSON queries and shell navigation

- Read the first or last matches of a field comparison without building
  the full table. Validate the complete JSON document even when the first
  few records fill the result.
- Resume batch validation after a single escape or digit-width change
  in the remaining records of a JSON prefix query.
- Use PageUp and PageDown in Emacs or Vi insert mode to revisit commands
  starting with the text before the cursor. Return to the draft with its
  cursor and undo history intact.
- Complete refs, remotes and paths in the repository selected by Git's
  `-C`, including repeated relative directory changes.
- Enable Bash-style directory variables with `shopt -s cdable_vars` or
  `jsh -O cdable_vars`. Ordinary directory lookups still take precedence.

### JSON validation, Git completion and shell editing

- Keep scanning JSON documents after isolated escapes, exponents or
  long numbers. Reuse validated layouts across varying UTF-8 labels
  when selecting the first or last records or counting rows.
- Search Git references before limiting the Tab menu to 4,096 entries.
  Complete remote-qualified revisions such as `origin/main` and keep
  literal branch and tag names when both share the same name.
- Edit a Ctrl-R query at the cursor, including paste, forward deletion
  and movement across emoji and combining characters.
- Honor `xpg_echo` at startup and in the shell, including its interaction
  with POSIX mode. Match Bash's Unicode escapes in C and POSIX locales.

### JSON tails, shell reads and interactive editing

- Resume JSON tail selection at the first unsupported record. Count only
  the remaining rows and decode just the retained records. After a prefix
  fills, validate runs of similar objects together.
- In C and POSIX locales, count bytes for `read -n` and `read -N`, split
  on delimiter and IFS bytes, and retain partial characters in scalars.
- Complete Git remotes and refs after transport options and quote shell
  punctuation in inserted names. Skip selected remotes in `fetch --multiple`.
- Scroll long Ctrl-R previews to the final query hit while preserving
  graphemes, highlights and the complete command for recall.

### JSON document prefixes and counts

- Validate repeated JSON records in fixed-size windows for `take`, `first`,
  `last`, `columns`, `values` and `count`. If a prefix query encounters an
  escape or complex number, resume full decoding at that row. Invalid
  data after the requested rows still fails the command.
- Read most of a large regular file directly into its reserved buffer.
  Retain file size limits even when the file grows after the size check.

### First-row queries, directory stacks and interactive search

- Read only the first available row for `columns` and `values` on lazy
  streams. Validate complete JSON documents and retain just the requested
  record for a direct `sort-by` followed by either command.
- Resolve `select` and `reject` against CSV headers when the field list is
  predictable. Validate all consumed fields and build only the requested cells.
- Rename a field in place without rebuilding every other entry. On a name
  collision, retain the first position and the last value.
- Check that a directory exists before simplifying `dir/..`. Search
  `CDPATH` in directory stack commands and look up numbered entries
  directly. Cover logical and physical paths with Bash differential tests.
- Follow literal Cargo `--manifest-path` arguments, include implicit optional
  features and omit earlier selections across repeated feature flags.
- Speed up Ctrl-R matching and highlighting in mixed-language commands.
  Retain whole-string case conversion for context-sensitive Greek sigma
  and expanding dotted capital I.

### History filtering, Make goals and positional parameters

- Prepare both cases of a single ASCII search key once per Ctrl-R refresh.
  Initialize candidate slots only for matching commands.
- Complete additional Make and gmake goals after options such as `-sj4`,
  `-j 4` and `--silent`. Prefer the nearest project and use GNU Make's
  file precedence within that directory.
- Match Bash's decimal parsing and `shift_verbose` handling for `shift`.
  Recover at the next input line after extra operands in a script or
  interactive session, and stop the command string with `-c`.
- Compact records once when `reject` removes multiple fields. Preserve
  field order and lazy consumption even when row schemas change.

### Search corrections, project completion and streaming merges

- Reuse a bounded set of Ctrl-R matches when a search suffix is erased
  or replaced. Keep matches outside the visible list eligible for promotion.
- Complete npm run-script, recognize common script switches and suggest
  additional Make goals. Escape special characters on insertion while
  displaying the original script, package or target name in the menu.
- Match Bash option handling for `alias` and `unalias`, including `--`,
  repeated flags and listing definitions before updates with `alias -p`.
  Import dash-prefixed aliases and literal quotes from Bash startup files.
  Preserve quotes and substitutions after a literal tilde in a word.
- Read `merge` inputs on demand in streaming value pipelines. Propagate
  known array limits through connected forked stages.

### Table transposition, Bash builtins and keyboard navigation

- Move cells into columns in a single pass through `transpose` input.
  Accept positional labels in value pipelines and fill missing cells with null.
- Support `history N` with original entry numbers and grouped `pwd -LP`
  options. Handle attached paths in `hash -pPATH`, quote `hash -l` entries
  and reject directory targets without replacing existing entries.
- Page through Tab results with PageUp and PageDown, or jump with Home
  and End. Edit a Ctrl-R query with Ctrl-W, Alt-Backspace and Ctrl-U.
  Render printable ASCII history highlights in contiguous runs.
- Complete Cargo test and benchmark targets. Keep earlier choices in
  comma-separated Cargo features and omit them from suggestions.

### Incremental search and large inputs

- Update ASCII history matches in place. Check scoring and highlights
  against a scalar scan for every split of the test queries.
- Bound command and variable completion ranking to 50 candidates while
  preserving tie order and command deduplication.
- Search long `read` fields for up to three ASCII separators in one byte
  scan when no escapes remain.
- Stream `headers` after consuming the column names. A following `first`
  or `take` can stop before later records or errors are reached.

### Interactive search, structured records and timed reads

- Resume Ctrl-R searches in multilingual commands at the last matched
  character. Preserve highlight positions when lowercase text expands.
- Use the same character matching for completion scores and highlighting.
  Keep long path matches visible and rank prefixes above subsequences.
- Move rows out of `window` when later windows no longer need them.
  Reuse record keys in `select` and keep field order when moving a column
  relative to itself.
- Use a positive `TMOUT` as the default for `read`. Explicit `-t` takes
  precedence. Skip timeout polling on regular files for positive deadlines.

### 2026-12-27 — same-field reductions and Bash builtin queries

- Batch integer records when `where` and `get` use the same field before
  a numeric reduction on NDJSON or a streamed JSON array. Preserve lazy
  prefix reads, duplicate-key handling and physical line numbers.
- Restrict `local -p` to the current function and include unassigned
  declarations. Keep `local -p -` from saving or changing shell options.
- Honor `compgen -o dirnames`, `-o plusdirs` and `-o default`. Match
  filesystem basenames literally and omit interactive hints in scripts.

### 2026-12-27 — file queries, local variables and path completion

- Plan queries through `open` for JSON, JSONL and NDJSON files. Keep the
  full-document check for JSON and strict, incremental reads for JSON Lines.
- Implement `local -I`, `localvar_inherit` and `localvar_unset`. Preserve
  array declarations on `unset 'a[@]'` for indexed arrays and remove a
  name reference itself with `unset -n`.
- Prepare a pattern once for array trims and substitutions. Search literal
  segments between stars directly and slice Unicode strings without an
  offset table. Fix replacement on an empty assigned value.
- Filter directory candidates before applying completion limits. Preview
  directory stack indices and use `OLDPWD` for the destination of `cd -`.
  Reject oversized negative stack indices without panicking.
- Add [paired timings and memory measurements](docs/PERFORMANCE_SHELL_2026-12-27.md)
  and differential checks for local scopes and parameter patterns.

### 2026-12-26 — numeric queries, scattered array reads and Bash 5.3 options

- Validate rotating NDJSON layouts in a shared loop. Reuse the eight-digit
  decoder for wider integers and write standalone scalar results directly.
- Look up inherited names in one protected startup word together.
- Use delimiter counts for scattered `mapfile` lookups before building the
  full offset table. Search from the nearer end for occasional lookups.
- Support `source -p`, `. -p`, `compgen -V` and redirected `read -E`.
  Match the Bash 5.3 source filename when `PATH` is empty. Use
  `JSH_EXEC_COMPAT=5.2` for the earlier spelling.
- Preserve command status when both output and diagnostics fail in a
  numeric pipeline. Avoid replaying failed `compgen` output after a redirect.

### 2026-12-26 — strict scripts, integer filters and trap queries

- Skip parsing eligible short queries with quoted parameters and scripts
  with one leading `set -euo pipefail`. Keep quoted paths intact.
- Compare NDJSON integers directly in filtered reductions and validate
  both fields even on rows that the filter rejects.
- On Linux, prepare full destination pages for large validated `mapfile`
  blocks when the kernel supports it.
- Add Bash 5.3 `trap -P SIGNAL...` and report failed trap output without
  retrying it after redirection. Match the effect of listing traps in
  background groups under `JSH_EXEC_COMPAT=5.2`.

### 2026-12-26 — large environments, stream memory and background signals

- Read quoted startup variables, including `"${HOST}:${PORT}"`, without
  copying unrelated values in the single-threaded CLI.
- Resume NDJSON integer scans after a change in field width. Defer the
  layout cache for other rows and skip it for short tails.
- Count and validate ASCII records together in `mapfile`. Keep a sparse
  index when the last line lacks a delimiter.
- Follow Bash 5.3 for temporary background ignores of `INT` and `QUIT`
  across `exec` and nested commands. Use `JSH_EXEC_COMPAT=5.2` to select
  the older behavior. Update `help exec` and `help mapfile`.
- Add [paired startup, peak memory and full output measurements](docs/PERFORMANCE_ENVIRONMENT_2026-12-26.md)
  including same-build controls and a launcher that inherits its environment.

### 2026-12-26 — parameterized queries, full array output and floating-point precision

- Scan recurring integer layouts in order and reuse validation across rows.
- Run eligible commands after a leading `set -euo pipefail` and accept
  quoted positional and environment values in standalone stream queries.
- Use retained ASCII delimiters to locate `mapfile` entries. Bound allocation
  for regular files and offset growth after NUL-truncated records.
- Add `printf` hexadecimal floats and use native `long double` for floating
  conversions. All source builds now require a target C compiler.
- Add [benchmarks and compatibility results](docs/PERFORMANCE_FORMATS_2026-12-26.md)
  for parameterized startup, full output and floating-point formatting.

### 2026-12-26 — stream startup, array lookup and printf formatting

- Validate repeated numeric NDJSON rows with precomputed byte ranges.
  Accumulate integer totals by block and align large reads from seekable
  inputs when the buffer has room, including across split records.
- Skip the syntax tree for plain one-line stream queries and simple
  quoted scalar joins. Keep the existing planner and input checks.
- Read isolated elements from a trimmed `mapfile` array using sparse
  checkpoints. Share a complete offset table after repeated lookups.
- Handle nested timestamp formats, partial numeric timestamps, grouping
  flags and escape diagnostics in `printf`. Stream unpadded `%b` output
  when no precision is set.
- Add [paired measurements and Bash checks](docs/PERFORMANCE_PROBES_2026-12-26.md).

### 2026-12-26 — rotating NDJSON, dense arrays and Bash 5.3 printf

- Validate recurring NDJSON layouts including line endings and decode
  up to eight integer digits together. Resume the regular scanner at the
  first unconsumed byte.
- Defer row offsets for trimmed ASCII `mapfile` records. Stream the entire
  array with a matching or replacement one-byte `printf` separator.
- Use Bash 5.3 `printf` behavior by default for dynamic `%Q` precision,
  alternate quoting, wide characters, empty numbers and overflow.
  Set `JSH_PRINTF_COMPAT=5.2` to keep the earlier behavior.
- Shorten startup for quoted scalar arguments and leave stateful
  expansions to the shell. Report help output errors without a panic.
- Add [paired timings, memory and compatibility checks](docs/PERFORMANCE_CYCLES_2026-12-26.md).

### 2026-12-26 — conditions, source lookup and nested array counts

- Run simple `test` and `[` commands without initializing shell variables.
  Keep short tests on the stack. Bound the environment name cache to 4 KiB.
- Look up sourced files in the shell's current `PATH` and honor
  `sourcepath` and POSIX search rules. Check counts before reading input
  and preserve `read` targets on closed descriptors.
- Validate and count shallow nested or mixed JSON array members directly
  in the input buffer. Fall back to the regular parser for split values,
  complex strings and deeper nesting.
- Reuse shared completion prefixes and keep undo history intact when
  Tab opens a preview or finds no matches after a large paste.
  Abbreviate only paths under the home directory in the prompt.
- Extend the Bash gate to 60 cases and add 1,120 source lookup comparisons.
  Publish [paired startup, streaming and terminal measurements](docs/PERFORMANCE_GUARDS_2026-12-26.md).

### 2026-12-26 — script execution, JSON arrays and history search

- Reuse parsed programs in `eval`, `source`, traps, closures and aliases.
  Keep invocation-specific arguments and redirects private. Check syntax
  while editing without filling the execution cache with partial lines.
- Let argumentless `source` and `.` share their caller's parameters.
  Accept `--` before filenames and honor parameter changes on return.
- Initialize `OPTIND` and `OPTERR`, handle `getopts --` and scan options
  without copying the argument list on every call. Buffer long `read -n`
  and `read -N` requests on eligible regular files.
- Fold runs of integer records directly from streamed JSON arrays.
  Recognize two alternating object layouts and keep checking ignored
  fields, array separators and the closing bracket.
  Count projected strings without parsing their numeric contents.
- Reuse ASCII matches as a Ctrl-R query grows and batch menu redraws.
  In Ctrl-R results, abbreviate only the home directory and its
  descendants with `~`.
- Add [paired measurements and controls](docs/PERFORMANCE_EXECUTION_2026-12-26.md)
  for scripts, array reductions and terminal input.

### 2026-12-25 — syntax checks, session history and bounded reads

- Release parsed commands during `jsh -n` and multiline completeness
  checks, including commands in large function bodies. Track source
  lines without allocating a newline index.
- Handle subshell, arithmetic and conditional function bodies. Reject
  malformed function headers and missing separators before execution.
- Use the current session's history for Tab previews. Prefer arguments
  from this directory and recognize `<&` as a descriptor redirection.
- Batch `mapfile -s` and `-n` on buffered files, leaving unread records
  for the next command. Quote non-ASCII bytes in `printf %q` and `%Q`
  under the C and POSIX locales.
- Fold filtered integer runs and counts directly from NDJSON buffers.
  Validate skipped fields and line endings even on rejected records.
- Publish [paired measurements and raw samples](docs/PERFORMANCE_CHECKS_2026-12-25.md)
  for syntax checks, NDJSON, partial file reads and Tab completion.

### 2026-12-25 — dynamic queries, array output and command traces

- Check repeated integer NDJSON records and line endings together.
  Resume the ordinary scanner on layout changes and partial records.
- Copy complete `mapfile` blocks and write matching `printf` separators
  directly, with checks for signals and partial writes.
- Borrow short script contents and let `-euo pipefail` use single-command
  dispatch when no shell state is needed. Add examples to `jsh --help`.
- Keep short `-x` traces intact in shared pipes and preserve the command
  status on trace write errors. Accept Bash 5.2 `printf` length modifiers.
- Add [direct and GNU time measurements](docs/PERFORMANCE_TAILS_2026-12-25.md)
  with a same-binary control and Linux scheduling counters.

### 2026-12-25 — numeric streams and Bash 5.3 exec

- Run a single literal numeric stream query without importing shell
  state. Fold matching NDJSON rows in the input buffer. Reuse checked
  integer layouts after an occasional missing or nonnumeric field.
- Avoid copying the local script path and moving the positional list
  for `printf FORMAT "$@"`. Recognize single builtins in commented scripts.
- Return 126 for `exec` of a readable executable script with a missing interpreter
  on Linux, matching Bash 5.3. Use `JSH_EXEC_COMPAT=5.2` to retain 127.
  Show the interpreter name and make a trailing carriage return visible.
- Add [paired measurements](docs/PERFORMANCE_STREAMING_2026-12-25.md)
  of peak memory and tail latency using separate wait methods.

### 2026-12-25 — NDJSON queries, array output and process replacement

- Validate two integer fields together in filtered JSON and NDJSON
  reductions. Reuse checked byte ranges for recurring field orders.
- Store sequential `mapfile` input in one text buffer with row offsets.
  Keep malformed UTF-8 replacements within the text budget and avoid
  unpacking the array when removing an index outside it.
- Recognize standalone `printf` formats with literal backslashes inside
  double quotes, including in scripts with leading blank lines.
- Honor inherited `SIGPIPE` across traps, children and `exec`. Resolve
  `PATH` before `exec -c` and distinguish lookup errors, missing
  interpreters, empty files and unrecognized executable formats.
- Run plain executable scripts with their original arguments. Support
  `--argv0 NAME` for script files and use it for `exec -a`.
- Publish [paired measurements and raw samples](docs/PERFORMANCE_NDJSON_2026-12-25.md)
  for NDJSON, array output and startup.

### 2026-12-25 — rotating JSON fields, positional arguments and background exec

- Reuse the checked bytes around a numeric field independently for each
  recurring layout. Return to field parsing when another value changes.
  Batch consecutive NDJSON rows rejected by a column filter up to the
  first match or the first record that requires normal line parsing.
- Validate complete `mapfile` records together in an existing read buffer.
  Keep bounded reads, callback timing and partially assigned arrays on errors.
- Skip syntax tree construction for single builtins with complete quoted
  positional arguments. Accept trailing blank lines and a final semicolon.
- Keep original bytes in `printf` formats, width and precision operands
  and quoted numbers. Honor `C` and `POSIX` character locale settings.
- Drop the temporary background `QUIT` ignore when replacing a process.
  Exit subshells on failed `exec` even under `execfail` and match Bash 5.2
  for `EXIT` traps on failed explicit paths.
- Publish [measurements for rotating fields, startup and array output](docs/PERFORMANCE_ROTATION_2026-12-25.md)
  with paired intervals and the effect of omitting each batch.

### 2026-12-25 — single-command scripts, dynamic rows and Bash compatibility

- Skip syntax tree construction for complete literal builtin scripts with
  a shebang and individually quoted arguments. Keep full parsing for
  expansions, redirects, mixed word parts and trailing syntax.
- Check bounded byte ranges in recurring short JSON and NDJSON records
  during numeric reductions. Reuse recurring layouts after field order
  changes unpredictably. Validate each row, including unused fields. See
  the [shuffled field measurements](docs/PERFORMANCE_UNORDERED_2026-12-25.md).
- Match Bash's binary integer operands, byte-oriented `%c` and temporary
  targets for `printf -v` and `%n`. Preserve incomplete UTF-8 for direct
  scalar output, copies, exports and external arguments.
- Preserve ignored signals in background jobs and external commands.
  Keep child statuses available for `wait` when `CHLD` was ignored.
- Add seeded, balanced startup comparisons and a
  [report with raw measurements](docs/PERFORMANCE_SCRIPTS_2026-12-25.md).

### 2026-12-25 — interleaved records, array output and signal handling

- Check a bounded sequence of JSON layouts when rows alternate between
  several key orders. Compare short field prefixes in two spans.
  Validate every field and keep the last duplicate.
- Account for numeric NDJSON rows per buffer. Read into spare capacity
  without clearing bytes that a short read will never expose.
- Stream quoted indexed arrays directly to string-only `printf` calls
  when normal expansion would copy each element.
- Recognize plain builtin invocations at startup. Retain inherited ignores
  for INT, QUIT, HUP and TERM in noninteractive CLI commands.
- Add `Alt+\` in Emacs and Vi insert modes to remove horizontal space
  around the cursor without changing the kill ring.
- Report paired P99 pipeline intervals alongside P95, with named-file
  and irregular-layout controls. Support balanced, seeded launch order.
  See the [measurements and instructions](docs/PERFORMANCE_PREFIXES_2026-12-25.md).

### 2026-12-25 — startup latency, JSON field scans and shell editing

- Recognize a single builtin after checking the end of input. Reuse final
  quoted positional arguments and defer PATH lookup for local scripts.
  Preserve invocation paths in `$0` for command strings and stdin.
- Reuse validated key separators across JSON objects with spaces and tabs.
  Check every changing value in numeric projections and fall back on a
  layout mismatch.
- Support `printf %n` byte counts, retain partial `-v` output on invalid
  conversions and continue formatting after a malformed dynamic field.
- Add Alt-U, Alt-L, Alt-C and Alt-T word editing in Emacs and Vi insert
  modes, with Unicode case conversion and single-step undo.
- Raise the Linux Bash gate to 47 cases. Add a 4,096-argument startup
  benchmark, rotating JSON layouts and paired P95 pipeline intervals.
  See the [startup and JSON measurements](docs/PERFORMANCE_TAIL_2026-12-25.md)
  for raw data, confidence intervals and compatibility limits.

### 2026-12-25 — NDJSON sums, shell arrays and command-line editing

- Reduce complete NDJSON records directly in the read buffer. Verify
  unchanged bytes around a selected field and fall back when records differ.
- Store sequential indexed array elements contiguously, including those
  read by `mapfile`. Keep large sparse indices and correctly resolve negative
  subscripts even when the last index is the largest signed integer.
- Parse Bash options after `-c` and `-s`. Avoid importing the environment for
  more single-builtin programs and retain the shell start time during reads.
- Add `printf %Q`, reuse repeated string formats, report closed output
  descriptors and stop variable assignment at the first NUL.
- Use Alt-Y after Ctrl-Y to cycle through up to ten recent cuts. Undo
  restores the line before the initial yank.
- Expand the stable Bash 5.2 gate to 42 cases and check 1,288 startup
  combinations against Bash. The [performance report](docs/PERFORMANCE_2026-12-25.md)
  includes raw samples, controls and paired startup intervals.

### 2026-12-23 — startup, compact queries and array loading

- Apply Bash-style shell options such as `-euo pipefail` on startup and
  reflect command and stdin modes in `$-`. Resolve scripts consistently
  for syntax checking. Avoid initializing a full shell for constant
  output and status builtins in a single command string.
- Reuse short, validated JSON key spellings across records. Validate
  each object and test the final predicate value before converting
  projected output cells. Check NDJSON record boundaries in the same pass.
- Bulk-load empty, ordinary indexed arrays and avoid per-byte expansion
  masks for standalone quoted lists. Preserve callbacks, sparse writes
  and partial input on errors. Match Bash on signed zero and numeric
  whitespace in `mapfile` and on leading whitespace in `test`.
- Add Ctrl-P, Ctrl-N, Ctrl-T and Alt-. to the editor. Preserve quoting
  in `!^` and `!$`. Reject oversized and invalid UTF-8 bracketed pastes
  without replacing the draft.
- Add a 10,716-case array comparison, extend the Bash gate to 36 cases
  and measure child CPU time alongside wall time.

### 2026-12-23 — field counts, history search and shell input

- Add `summarize count-nonnull FIELD` and `count-distinct FIELD`, with
  grouped, adjacent-run and global counts. Both skip missing and null
  cells. Distinct counts preserve types and nested structure.
- Project only the columns needed by `histogram FIELD` and a preceding
  simple `where`. Recognize unescaped UTF-8 and common separator spacing
  in flat JSON records while continuing to validate unselected fields.
- Open history search on recent distinct commands, filter incrementally
  and support PageUp, PageDown, Home and End. Keep the end of long
  queries visible and allow selection on short terminals.
- Let terminal reads with character limits and custom delimiters complete
  without Enter. Restore terminal settings after a timeout and reduce
  copying in long raw reads from regular files.
- Validate indexed array destinations and `mapfile` options, handle NUL
  delimiters and cap the number of records even when each entry is empty.
- Add [benchmarks and comparison data](docs/PERFORMANCE_2026-12-23.md) for
  histograms, UTF-8 logs, history search and shell input.

### 2026-12-20 — shell substitutions, typed queries and terminal editing

- Read `$(<"$path")` without forking. Parse quoted, continued and multiple
  here-documents inside substitutions. Bound nested substitutions during
  lexing and allow Ctrl-C to interrupt a blocked file substitution.
- Release process substitution descriptors at the end of their pipeline.
  Save the current shell's latest PID in `$!` and keep its exit status for
  `wait`. Use `exec {fd}< <(command)` to retain a reader across commands.
  Close a new descriptor if the shell cannot assign it to the chosen variable.
- Expand command prefixes in order before opening redirect targets. Stop on
  expansion errors before starting an external command or truncating a file.
  A command without words commits its assignments before opening redirects.
- Keep external `command` redirections in the child. Stop arithmetic
  evaluation on a refused write, including a write to a readonly variable.
- Check `set -u` at each variable read in expansion order. Skip unselected
  `[[ ]]` operands, make regex captures available in the next test and
  preserve the failed command's `PIPESTATUS` across `ERR` traps.
- Look up array elements directly for `-v`. Keep associative keys literal
  and propagate failures while evaluating an indexed subscript.
- Speed up sequential `read` on seekable regular files. Rewind unused
  bytes before the next command and avoid prefetching in background jobs.
- Parse repeated `!` and `time` pipeline prefixes. Even pairs of negations
  restore the original exit status and the usual `set -e` and `ERR` behavior.
  A lone `!` suppresses nested failures when `-e` is on at pipeline entry.
  Command groups and control flow retain the last inner `PIPESTATUS`,
  including when their own redirections fail before the body runs.
- Add exact nearest-rank percentiles `p0` through `p100` to `math` and
  `summarize`. Multiple percentiles and the median share a sample buffer
  for each field in a group. The median still averages the two middle
  observations when the sample count is even.
- Accumulate finite integer and floating-point inputs exactly for `sum`
  and `avg`. Retain small residuals through cancellation and round mixed
  integer and floating-point medians only after combining the two values.
- Read just the columns needed by eligible filters, lookups, summaries and
  numeric reductions over slices. Preserve strict singleton diagnostics,
  unread stream tails and source error locations. Interrupting a lookup
  while it waits for another row no longer reports a spurious missing key.
- Reduce storage for sorted columns and bounded sorts. Keep stable ties and
  validate the entire source even when the requested window is empty.
- Scroll long commands with the cursor, reuse Unicode layout information,
  batch bracketed paste and restore menu candidates on backspace. Clear
  completion rows on Ctrl-C and discard queued input when a signal
  interrupts an unfinished paste.
- Add [reproducible query, memory and terminal measurements](docs/PERFORMANCE_2026-12-20.md).

### 2026-12-19 — startup, script parsing and data pipelines

- Dispatch builtins without first building the command discovery tables.
  Skip terminal probes in noninteractive mode and import the environment once.
- Noninteractive prompt expansions `\h` and `\H` now use the kernel host name
  when available. This can differ from `/etc/hostname`. Interactive prompts
  and inherited `HOSTNAME` keep their previous behavior.
- Parse single-use scripts and syntax checks once. Reuse literal words,
  command text and variable storage in the parser and executor.
- Expand large braced argument indices such as `${8192}`. The unbraced
  form `$10` still expands the first argument followed by a literal zero.
- Borrow complete CSV records from the read buffer, project small JSON
  summaries and reuse the sort window on ordered input.
- Validate compact ASCII records in one pass for NDJSON projections.
  Other records still receive full UTF-8 and JSON checks.
- Compare startup latency using timed and blocking waits in the
  [performance report](docs/PERFORMANCE_STARTUP_2026-12-19.md).

### 2026-12-19 — filtered columns, CSV export and shell loops

- Read only the requested column for eligible `where FIELD OP VALUE | get FIELD`
  pipelines. A following numeric reduction can consume matching cells directly.
  Keep missing fields distinct from nulls and validate unselected input.
- Recognize compact JSON records for numeric reductions, counts and small
  slices. Use the full decoder when a record needs it, including on late escapes.
- Skip trimming unused fields during CSV counts and numeric reductions.
  Check row widths and keep the full parser for quoted records.
- Stage fixed-column CSV output once. Backfill earlier records only when
  the union of column names grows.
- Move command arguments into shell functions, reuse call stack arrays and
  cache tokens for static arithmetic loop headers. Process startup arguments
  in one pass and install noninteractive signal handlers once.
- Add randomized cross-format checks, memory-limited filtered sums and
  repeatable [performance comparisons](docs/PERFORMANCE_FOLLOWUP_2026-12-19.md).

### 2026-12-19 — column selection, slice counts and interactive latency

- Count slices without retaining their rows. Keep full validation for
  documents and demand-driven prefix reads for streams.
- Decode selected fields for JSON group summaries and CSV numeric reductions.
  Reuse escaped JSON column names when consecutive records share a schema.
- Cache numeric sort keys with their input positions and verify field names
  before reusing a position for mixed records.
- Avoid repainting fully visible wrapped input during cursor motion when
  hints and text are unchanged. Filter history prefixes before matching
  whole commands and directory preferences.
- Add end-to-end tests for interactive edits, full sort order, CSV projections
  and large counted tails under a 96 MiB address-space limit.

### 2026-12-15 — streaming queries, undo and nested completion

- Extract numeric values directly for eligible streaming JSON and NDJSON
  counts and reductions. Keep validation and error reporting for all fields.
  Small document slices validate skipped rows without building them.
  Large tails use a single pass to avoid a second scan.
- Reuse CSV column positions, publish staged files with fewer copies and
  recover when staging uses the last descriptor needed by a destination.
- Add Ctrl-_ and Alt-_ for undo and redo, plus `u` and Ctrl-R in Vi normal
  mode. Preserve the draft while browsing history and discard tentative
  completions before opening search and workflow panels.
- Complete nested paths through `get`, `flatten`, `rename`, `select` and
  `move`. Honor option terminators when a field name is also a `get` flag.
- Apply arithmetic radix rules consistently to indexed array subscripts
  and stop processing later `unset` operands on a fatal subscript error.
  Preserve empty fields in nested list defaults.

### 2026-12-15 — numeric summaries and interactive editing

- Add `median FIELD` and `product FIELD` to `summarize`, including grouped
  and consecutive runs. Exact median retains each group's numeric samples.
- Read only the required numeric values for direct JSON array reductions
  while validating the entire document. Reduce copying in line, CSV and
  NDJSON readers and in checked integer maps that reuse the input.
- Split large temporary exports under finite file size limits. Protect
  staging files from writes through descriptor aliases.
- Keep empty fields during custom IFS expansion and distinguish `$*` from
  `${*}` when whitespace meets another delimiter.
- Complete tilde shortcuts and variable directories containing spaces.
  Add word movement, consecutive cuts and Ctrl-Y across editor prompts.

### 2026-12-15 — ordered summaries, JSON arrays and shell editing

- Add `summarize first FIELD last FIELD` for whole groups and adjacent
  runs. Keep the selected values in input order, including nulls.
- Decode complete JSON arrays one member at a time for direct summaries,
  head and tail queries. Validate the entire document before returning
  rows. Reuse buffered array members for `from-json --stream`.
- Evaluate short integer arithmetic chains with checked intermediate
  results and promote inexact divisions to floating point.
- Complete field names in bounded inline data, including here-strings,
  and expose the new summary fields in downstream completions.
- Normalize CRLF in bracketed paste, cancel tentative completions when
  pasting, and restore the desired column after crossing a short line.
- Retry pending history entries in order on the next successful append
  and attempt to roll back partial records after a reported write failure.
- Handle quoting, embedded slashes and ampersands in Bash parameter
  replacements, including the `patsub_replacement` option.
- Try the [Chinese quick start](docs/QUICKSTART.zh-CN.md) with the
  sample requests and owners files.

### 2026-12-15 — streaming joins, text input and interactive editing

- Add `join-by FIELD FILE` with inner, left, semi and anti joins, typed
  keys, duplicate matches, column prefixing and Tab completion on both sides.
- Add `summarize --runs --by FIELD` to reduce one adjacent group at a time.
  A recurring key starts a new group. Ordinary summaries still group globally.
- Stream `lines [FILE]` on regular files and supported stdin pipelines.
  Prefix reads can now leave later lines for another command. File operands
  previously rejected by pipeline arity checking now select a named input.
- Retain bounded sort windows across projections, reversal and safe uses
  of `enumerate`. Preserve tie order, row indices and upstream errors.
- Preserve drafts in Ctrl-R and Vi search. Keep the selection visible,
  route pasted text to the query and handle wide and combined graphemes
  during cursor movement, deletion, suggestion acceptance and wrapping.
- Prevent stale history snapshots from restoring evicted entries. Retry
  failed appends at save time, keep shared files intact when history is
  disabled, and reduce decoding work when loading recent entries.
- Support named character classes in shell patterns. Fix quoted patterns,
  literal stars in input and Unicode offsets under `nocasematch`. Avoid
  per-character recursion for repeated extended groups.
- Reduce complete JSON arrays one record at a time for direct counts and
  common numeric aggregates. Preserve whole-document validation, NDJSON
  fallback and the originating stage of parse and arithmetic errors.
- Bind simple integer arithmetic once per `each` or `par-each` stage.
  Avoid thread setup for these expressions on streams.
- See the [upgrade report](docs/UPGRADE_2026-12-15.md) for examples,
  compatibility details, measurements and validation.

### 2026-12-13 — Agent replay and locked dependencies

- Pin jagent to [`8385f46`](https://github.com/beamiter/jagent/commit/8385f462d18de61fca277f139fba9ac71bad8c9d).
  Long Agent sessions prioritize user instructions, review feedback and
  recent failures. Older verbose results can be replaced by an omission marker.
- Update the locked Serde crates from the withdrawn 1.0.229 to 1.0.230.

### 2026-12-12 — large structured inputs, completion and Bash behavior

- Read files directly with the six `from-*` readers. Stream NDJSON, CSV and
  top-level JSON arrays (`from-json --stream`). Write compact `to-ndjson`,
  append typed CSV and JSON lines, and check upstream errors before `save`
  opens its destination.
- Add `summarize` for grouped counts, sums, averages, extrema and population
  statistics in one pass. Bound memory for top-k sorts and ordered `par-each`.
  Keep more row transforms lazy and attribute delayed errors in `PIPESTATUS`.
- Keep grapheme clusters together in `str reverse`. Add length units and
  terminal-width padding. Prepare format strings and regexes once per stage.
- Complete projected and aggregated columns, command options and function
  names. Pick up late PATH scans and same-size name replacements. Defer
  loading completion rules and workflow definitions in noninteractive shells.
- Preserve function context for `EXIT`, support `readonly -f`, `declare -ft`,
  outbound `export -f` and legacy `$[expr]` arithmetic. Start with non-UTF-8
  process environment entries and preserve them for child programs.
- Restore `BASH_COMMAND` after nested `eval` and `source`. Count script
  shebangs in line numbers. Reuse dense `PIPESTATUS` storage and share
  parsed function bodies via the new Rust `FunctionTable` type.
- **Behavior changes** include strict `open` decoding for `.jsonl` and
  `.ndjson` (`--raw` keeps bytes), rejection of invalid UTF-8 in JSON and
  CSV documents, row-by-row stream rendering, and version 2 session files
  when functions have attributes. See the [upgrade notes](docs/UPGRADE_2026-12-12.md)
  for compatibility details and reproducible measurements.

### 2026-10-28 — end-to-end auto-attempt deadlines

- Keep one monotonic deadline across preparation, model IO, candidate admission
  and evaluation, bounded by the attempt reservation and remaining total time.
- Cap Git/native/HTTP operations to remaining time and require a complete frozen
  evaluation window before launch. Preserve evidence and measured charges when
  a deadline stops the attempt; stop requests retain priority.
- Pin jagent's cross-checks between typed feedback and visible trial evidence.

### 2026-10-28 — durable auto-attempt allocation

- Persist auto-attempt identity and budget before creating its evidence directory.
  Failed writes no longer strand the next attempt; directory failures are recorded
  and reserved-but-unallocated attempts recover without replaying a model call.
- Pin jagent's complete-history best/baseline identity checks.

### 2026-10-28 — campaign ledger and repeatable recovery

- Validate total time against the per-trial ledger, unique trial/request IDs,
  parent references, outcome states and the best-candidate pointer on load.
- Keep revision and prepared proposals unchanged when recovery has no work.
- Use the same complete-seed evidence projection for status/export and agent
  context; pin jagent's additional readiness consistency validation.
- Repair macOS compilation by using the platform random device outside
  Linux/Android and making platform-specific signal table entries conditional.

### 2026-10-28 — autoresearch evidence, model configuration and source snapshots

- Share complete ordered-seed, numeric and guardrail validation across bridge
  context and auto reports; retain incumbent scores within bounded model memory.
- Add frozen sampling/seed configuration and selectable output-token field,
  including explicit omission for unsupported sampling parameters.
- Read up to eight selected files with two Git processes, preserving exact source
  bytes and rejecting oversize content before blob reads.
- Report per-seed improvement summaries against the actual historical incumbent;
  honor stop/deadline during preparation and result validation.
- See the [upgrade notes](docs/autoresearch-upgrade-2026-10-28.md) for configuration,
  benchmark measurements and cross-repository validation.

### 2026-10-27 — Bash parity, value pipelines, and startup

- Bash compatibility is now measured with an opt-in differential test that
  runs 1,114 small scripts under bash 5.2 and jsh and compares stdout and exit
  status (`cargo test --test bash_differential_tests -- --ignored`); 1,110
  match and the four others are listed with reasons.
- Arithmetic follows bash: `((...))` text is read verbatim (no stray
  redirections), `**`, compound assignments, `base#digits`, recursive values,
  array operands, the `let` builtin, and bounded nesting. Brace expansion
  splits on top-level commas and leaves invalid sequences literal.
- Variables use one model with bash's dynamic scoping, attributes
  (`-i -l -u -c -r -n -x -a -A`), sparse indexed and ordered associative
  arrays, namerefs, RANDOM/SECONDS and other specials, and full
  `${...}` operators including `@` transformations. `declare`, `local`,
  `export`, `readonly` and `unset` are rewritten to match.
- New builtins: getopts, mapfile/readarray, umask, ulimit, times, kill,
  enable and a real `hash`; `printf -v`, `%q`, `%(fmt)T`; `read` follows
  bash's splitting and option rules; `type`, `command`, `test`/`[[ ]]`,
  `wait`, `cd`/`pwd`, and `pushd`/`popd`/`dirs` match bash. `type` and
  `declare -f` print function definitions through a new AST printer.
- Traps run on real signals at safe points; ERR, DEBUG and RETURN follow
  bash's inheritance rules; LINENO, FUNCNAME, BASH_SOURCE, BASH_LINENO,
  `caller` and BASH_COMMAND come from a call stack. Added `break/continue N`,
  `time`, `{name}` and `N>&M-` redirections, `select`, named coprocesses,
  `local -` and `command_not_found_handle`.
- An error that stops a command now skips only the rest of its line, as in
  bash, instead of ending the script; `eval`, `source` and trap actions
  recover inside their own text, and subshells exit. `set -u` and `${x:?}`
  end a `-c` string with status 127 and a script file with 1. Empty compound bodies (`while do done`) are
  syntax errors. Non-interactive shells no longer announce background jobs.
- Builtins that share a name with a system program (`sort`, `date`, `uniq`,
  `sum`, ...) run the program unless used in jsh's own form or fed typed
  input; `command NAME` always runs the program.
- Value pipelines honor Ctrl-C and SIGTERM, leave stdin alone when their
  first command is a source such as `range`, and end a single scalar result
  with a newline. Closure `where`/`each` stream lazily over streams;
  `from-ndjson --strict` fails at the first malformed line. `math product`
  and `math avg` keep integers exact.
- A signal sent right after a command is forked (`sleep 5 & kill $!`) is no
  longer lost.
- Performance (release build, medians): startup 5.8 → 2.8 ms (no more
  `tput` spawns), `${v// /_}` on 5,000 characters 14.3 s → 5 ms, parameter
  operators 10× faster, assignment loops about 1.8× faster, and
  `range 0..10000000 | where ... | take 3` 1.55 s / 792 MiB → 3.7 ms / 12 MiB.

### 2026-10-26 — execution, interactive completion, shared state, and data streams

- Propagate the first unhandled errexit through nested loops and compounds,
  preserve conditional exemptions, and stop eval/source after exit or return.
  Consume loop-condition break/continue locally and avoid reporting the same
  handled compound failure twice. Completion and EXIT traps preserve the new
  transient execution state.
- Redirections now fail before command execution on I/O, descriptor, or
  ambiguous-target errors. A scoped descriptor guard restores originally
  closed descriptors and protects all active frames from nested descriptor
  collisions. Assignment-only, typed-function, and typed-binding redirects
  are honored. Delayed structured-output failures cannot spill buffered data
  into the next command.
- Enforce `noclobber` for regular output files and add `>|` / `N>|` overrides.
  Here-documents retain blank lines, carriage returns, and trailing newlines;
  private, unlinked backing files work even when standard input was closed.
- Implement real process replacement for `exec`, including `-a`, `-c`, `-l`,
  status 126/127, `execfail`, signal disposition restoration on failure, and
  persistent redirection-only `exec`.
- Preserve supported UTF-8 filenames through unquoted, single-quoted, and
  double-quoted path completion; handle directory symlinks, assignment values,
  and escaped tilde prefixes. Omit names containing non-UTF-8 bytes or hidden
  terminal controls. Separate the scan/candidate limits and bound description work.
- Programmable completion uses quote-aware words, a real function-return
  context, and saved completion/status/control-flow state.
- Serialize bookmark and directory-frecency mutations as locked read-modify-
  write operations. Preserve concurrent additions, cumulative visits, and
  deletions; report explicit write failures and retain bookmark whitespace.
- Keep field predicates, chunks, and windows lazy; short-circuit any/all and
  bounded emptiness inspection. Validate window/stride arguments and avoid
  oversized capacity reservations and usize overflow.
- Preserve large integers in sum/min/max, comparisons, and sorting. Integer
  sums fail explicitly outside i64; mixed sorting has a transitive order and
  equal values remain stable in both directions.
- Install minisign and ShellCheck explicitly in the installer CI job so
  signed installer and remote-deployment acceptance tests run on fresh runners.
- Compile the helper parent-death syscall only on Linux/Android, restoring
  macOS source compatibility while retaining portable isolation and cleanup.
- Update rustls to 0.23.46, rustls-webpki to 0.103.16, and webpki-roots to 1.0.10
  for the current TLS and certificate advisories. Replace serde_yaml_ng and its
  unmaintained unsafe-libyaml dependency with serde-saphyr 2; keep optional
  include/property expansion disabled and reject the old YAML dependency chain
  in cargo-deny without adding advisory exceptions.
- Keep the concurrent bookmark regression strict about all 32 committed names,
  while allowing bounded retries for the production lock's documented timeout
  on a busy filesystem. Other I/O failures now include their underlying error.

### Earlier unreleased changes

- Pure closure expressions cache parsed syntax and borrow argument/capture
  bindings. Integer operations and mixed integer/float comparisons avoid
  precision loss; typed integer overflow reports an error.
- `par-each` shares the compiled expression, moves input chunks, and collects
  worker-local results in order. Capture/parameter bindings match `each`, and
  worker failures cannot silently leave null placeholders.
- Streamed `count`, `length`, `reduce`, simple math aggregates and `last N`
  avoid whole-input retention. A new streaming benchmark compares these with
  their prior materializing algorithms.
- Arithmetic logical chains and ternaries short-circuit side effects while
  consuming all syntax. Equality and relational precedence are distinct;
  malformed arithmetic fails instead of silently becoming zero. Nested
  arithmetic parentheses are extracted correctly in quoted and unquoted words.
- History navigation restores drafts and cursor positions, including empty
  drafts and edits whose cursor is in the middle of a line.
- Agent readiness and guarded Conda startup regressions run in isolated
  processes so concurrent test forks cannot delay pipe EOF or inherit locks.

- Numeric `printf` now supports flags, width, precision, dynamic fields and
  scientific/general formats, with bounded per-field buffers and streaming
  output. `%b` and `echo -e` decode octal, hexadecimal and Unicode escapes and
  honor `\c`; output errors return failure without panicking.
- Keep `enumerate`, `wrap`, `flatten`, `select`, `reject`, `compact`, and
  `default` lazy on stream input. Row-count commands reject invalid counts;
  `take`/`skip` expose their one-item defaults. `compact` accepts column names,
  and `default` fills every requested column.
- Integer arithmetic explicitly wraps at 64-bit boundaries in all build
  profiles, including shifts and minimum-integer division. Command substitution
  preserves trailing carriage returns and retries interrupted reads.
- Vi word-end movement lands on the final character. Character edits and
  horizontal movement preserve line breaks; deletion keeps the cursor on valid
  Unicode characters.

- Structured `unique`, `unique --count`, and `histogram` now distinguish
  typed and nested values instead of merging values with identical display
  text. Counted deduplication keeps stable order without a second key list.
- Keep `skip` lazy for stream input, and allow inclusive ranges ending at
  `i64::MAX` without overflow. Both table renderers align Unicode display
  columns correctly.
- Git and filesystem ghost suggestions escape shell metacharacters and omit
  hidden terminal controls. Next-command chains match complete command words.
- Parameter defaults and alternatives evaluate only the selected operand.
  String lengths and substrings count Unicode characters; extended globs in
  Unicode directories no longer panic and scan paths in one pass.
- `test` and `[` preserve literal brackets and operator-shaped string
  operands, require a closing `]` for `[`, and report malformed expressions
  instead of accepting trailing arguments or hiding errors in compound tests.
- Text `uniq` preserves blank-line runs and their counts. `map` applies its
  zero-based field template once, leaving unknown fields unchanged.

- Agent delivery negotiation now prefers `complete` and falls back to
  `streaming` when a peer is streaming-only. `JSH_AGENT_DELIVERY` can narrow
  the preference; streaming bodies still fold through jagent into a complete
  response before the review-first approval prompt, so partial stream tool-call
  events never become executable proposals. Doctor reports the negotiated
  delivery.
- Release installs verify a detached minisign signature over `manifest.json`
  against a pubkey pinned in the installer, then take the archive digest from
  that signed manifest and cross-check the published `.sha256` sidecar. See
  `docs/release-signing.md`.
- `context list` accepts `--cwd` and `--failed`; `last-failed` accepts session
  and cwd filters; `context summary` and `agent_digest` return a bounded
  recent/failed JSON digest without output bodies. Extended AI context can
  include that digest when context sharing is enabled.
- `shopt -s lastpipe` runs the final pipeline stage in-shell when job control is
  inactive. Process substitutions reuse command-substitution inheritance and
  `execute_program`. `fg`/`bg`/`wait`/`disown` accept `%%`/`%+`/`%-`/`%N`.
  `DEBUG`/`RETURN` traps remain accepted but unfired.

- The jagent revision is exact-pinned at `a462ec8`. Ordinary editor AI replies
  now remain bounded raw bytes until jagent's canonical response decoder, so a
  recursive duplicate member cannot be erased by `serde_json::Value` and turn
  into an executable last-wins suggestion. Agent request bodies reject
  duplicate JSON members recursively at the final transport boundary, while
  complete/streaming response and action decoding rejects duplicates
  recursively before anything can become a proposal. The independently
  invokable model-transport child also decodes its private envelope directly
  into a strict typed schema, rejecting duplicate or unknown outer fields
  before DNS or a socket. Ordinary and Agent response limits are enforced again
  after content decoding, preventing a small compressed body from expanding
  into an unbounded JSON allocation or child-process String. Feature-unified
  serde_json RawValue sentinel
  members are rejected before they can trigger a second unchecked JSON parse.
- Assignment-only commands now preserve the exit status of their last command
  substitution. `out=$(false)` therefore returns 1, fires an `ERR` trap, and
  obeys `set -e` instead of silently reporting success. Command-substitution
  children also use the normal program termination gate, so `exit` and an
  explicitly enabled `set -e` cannot fall through to later commands that
  overwrite their status. Parent `errexit` and `ERR` state is reset by default;
  `inherit_errexit` and `errtrace` now provide Bash-compatible opt-in
  inheritance.
- Agent child control channels now use typed, byte-budgeted nonblocking state
  machines. READY requires one marker plus EOF; the cwd frame rejects bad
  magic, length, nonce, NUL, and extra bytes as soon as decidable, and an
  invalid report closes the reader so a flooding same-process writer cannot
  hang child shutdown. The three inherited channels must also identify three
  distinct FIFOs, and descriptor/nonce text has exact size and EOF contracts.
- Agent command capture now carries jagent's public `CommandExecutionOutcome`
  from the one-shot child boundary directly into `observe_execution`, removing
  the local compatibility enum while preserving real-exit versus failed-start
  semantics. Capability negotiation replies in the decoded peer's schema
  version. Final cwd state now returns over a separately framed, bounded
  CLOEXEC pipe rather than an enumerable file; the child clears the capability
  name and keeps the writer CLOEXEC before approved commands run, while the
  parent accepts exactly one complete, nonce-authenticated raw-path frame.
  Closing or replacing that same-process writer makes the update fail closed
  instead of aborting the child. AI
  model/base-URL/key validation also uses the exact bytes
  that request construction sees, including fail-closed numeric hosts and
  visible-ASCII credentials.
- Agent command execution now distinguishes a real process exit from failure
  to create the private snapshot, pipe, or child. Setup and signal failures use
  jagent's explicit failure lifecycle and never masquerade as exit code 1. A
  separate CLOEXEC readiness pipe also covers claim/load/cwd failures inside
  the spawned one-shot child; its stdout/stderr cannot forge readiness.
- Agent peers can advertise a strict, versioned protocol/delivery token through
  `JSH_AGENT_PEER_CAPABILITIES`. Legacy peers still default to Text+Complete;
  explicit native-tools selection now fails unless both provider and peer
  support Complete delivery. Doctor reports malformed and unsupported
  negotiation without printing the token.
- Agent transport now uses jagent 0.7's protocol-bound preparation and
  response path end to end. Provider envelopes return intact from the
  cancellable HTTP child, preserving completion metadata and enabling
  `JSH_AGENT_PROTOCOL=native-tools` without bypassing proposal review. The
  previous local action-size, Unicode, and danger-policy backports were removed
  in favor of the shared core and its preparation report.

- Command discovery now has one catalog shared by dispatch checks, `help`,
  `compgen`, interactive completion, syntax highlighting, and typo repair.
  Every shipped command has reachable help; value commands such as `def` and
  `reverse` no longer disappear from some discovery surfaces, while bare
  `ls`/`ps` retain their external-command behavior.
- AI generation, repair, and explanation are distinct request types. `Alt-E`
  explanations render in a bounded read-only panel and can never enter the
  executable buffer; request IDs also make late replies harmless after
  `Ctrl-C`, submission, user edits, or a newer request.
- The Ctrl-G workflow picker now fills parameters interactively, exposes
  defaults and suggestions, scrolls with its selection, restores the original
  line on cancellation, and only inserts the completed command for review.
  The new `workflow`/`wf` builtin lists and inspects the same registry. Literal
  Docker/Go/Helm moustache expressions remain untouched unless their names are
  declared workflow parameters. The public Rust workflow rendering/session
  helpers now return `Result` so validation and size failures are explicit.
- Agent command capture now creates close-on-exec pipes. A detached continuous
  writer receives `SIGPIPE` when capture ends instead of surviving with an
  orphaned one-shot jsh process; the regression test verifies process exit as
  well as prompt latency. The portable fallback preserves macOS source builds,
  now covered by CI.
- Closure expression string literals now preserve UTF-8, including through
  `par-each`; non-ASCII text is decoded by character rather than by byte.
- Interactive startup helpers now cancel promptly on termination signals, so a
  slow Conda hook cannot delay SIGTERM shutdown or leave the terminal hanging.
- CI now enforces warning-free Clippy for both feature sets, runs both feature
  test suites without stopping at the first failing target (while retaining
  doctests and avoiding benchmark execution), and builds API docs.

- Interactive SSH entry now accepts recognised session options after the
  destination, matching OpenSSH spellings such as `ssh host -p 2222`, so these
  sessions still receive remote jsh completion and suggestions.
- `jsh doctor` now performs a read-only health check across the runtime,
  startup file, persistent-state namespaces, trusted helpers, and opt-in AI
  configuration. `--json` emits a stable support-tool envelope, and the report
  never starts a helper, contacts a provider, or includes credential values.
- Directory frecency now records interactive navigation only. A `cd` inside a
  script no longer mutates `~/.jsh_z`, and a read-only HOME can no longer add an
  unrelated z-jump warning to otherwise successful non-interactive output.
- The next diagnostics/CLI pass adds ten concrete refinements: doctor strict
  status for CI; a versioned JSON schema with an explicit health bit; explicit
  rcfile diagnosis; `JSH_REAL_HOME` awareness; startup readability, size and
  symlink checks; private persistence-file integrity checks; accurate separate
  session and execution-journal namespaces including journal overrides;
  interactive `TERM` validation; `--command=`, `--rcfile=` and `--session=`
  forms; and rejection of duplicate single-value options plus broken-pipe-safe
  help/version output.

- History, z-jump and the execution journal are kept in a directory the user
  owns, whatever its mode bits say. Refusing a group- or world-writable parent
  was a second, weaker statement of something the file's own descriptor already
  proves — `O_NOFOLLOW`, one hard link, owned by this user, forced to 0600, and
  created `O_EXCL` under a name only this process knows. What it did prove was
  that a container image shipping `$HOME` at 0777 gave every shell inside it no
  history at all, and a line saying so at every start. A directory belonging to
  another account is still refused, and so is a data file that another account
  owns.

- The jsh a container is entered with is identified by its bytes, not by its
  version. `docker exec` puts a copy in the container's tmpfs and skipped that
  when one was already there, deciding "already there" by asking it for
  `--version` — which is `CARGO_PKG_VERSION`, and so is equal for every build
  between two releases. A container that stayed up went on running the copy
  from before a rebuild, and a fix built for that container looked as though it
  had not worked. A marker written beside the binary now names the exact bytes
  in the tmpfs; a copy placed by an older jsh has no marker and is replaced
  once.

- `~/.bashrc` is imported as the interactive file it is. Every distribution
  opens it with `case $- in *i*) ;; *) return;; esac`, and the helper bash jsh
  hands it to was not interactive, so the file returned at its fourth line and
  the import came back empty — no PATH entries, no aliases, no `conda init`
  block. Nothing reported it; the first sign was `conda activate` answering
  "run 'conda init' before 'conda activate'" in a shell whose `conda init` had
  been run years ago. The helper is now `bash --norc -i`, which is also what
  the `source` builtin uses when it falls back to bash.
- A helper that is interactive wants a terminal, and jsh has one. Asking for
  the foreground process group from a background one is answered with
  `SIGTTOU`, which stops the helper rather than failing it, so the startup
  import died on its deadline instead. Helpers that source a startup file now
  run in a session of their own, where there is no terminal to ask for. Their
  own "no job control in this shell" notice no longer reaches the user, while
  real errors from the file still do.
- The conda shell hook is loaded from a `$CONDA_EXE` under the user's own
  directories even when the permissions there are loose, which in the
  container images this keeps being reported from means mode 0777. jsh has
  already sourced the equally loose `.bashrc` that named the binary, and bash
  has already run it, so refusing it lost the hook without closing anything.
  A `$CONDA_EXE` owned by a third account is still refused — and said so.
  Every way of failing to load the hook now names the path and the reason,
  where each one used to be a bare `return`.

- A source install builds the checkout it is run from, uncommitted work
  included. `./scripts/install-jsh.sh` used to hand the build to
  `cargo install --git` regardless, so the local fix being tested — the reason
  to run the installer from a working tree at all — was left out of the binary
  that got installed, and the version banner gave no hint of it. Piped from
  curl there is no checkout to find and the repository build is unchanged.
  `--source-dir DIR` names a tree explicitly, `--git` asks for the published
  repository from inside a checkout, and `--version` still means a published
  build: it keeps the repository unless the named tree really is that version.
  The build line now says which tree it read and whether that tree was dirty.

- `compgen` and `complete -A` now reach the same implementation of each
  action the Tab completer uses, so a script and a keystroke cannot disagree
  about what a user, a service or a builtin is. `compgen` previously carried
  its own smaller answers for seven of them.
- Specifications ship for `gh`, `systemctl`, `tmux`, `terraform` and `apt`
  alongside the existing five, and a spec can now say it `wraps` another
  command when it is the same interface under a different name — `podman`
  ships as nothing but a link to `docker`. A test checks every shipped spec
  parses, passes the safety bounds, and describes each subcommand and option
  it offers, so a spec that would be silently dropped at load time fails the
  build instead.
- Git aliases complete as the subcommands they are: `git co<TAB>` offers the
  alias this repository defines, described by what it stands for. `--` ends
  the options, so `rm -- -f<TAB>` means the file named `-f`.
- Typing with the completion menu open narrows it rather than closing it —
  the list opened because the word was ambiguous, and continuing to type is
  the natural way to resolve that. Backspace widens it again, and a character
  no candidate has closes the menu and leaves the word as typed.
- `debug-completion '<command line>'` reports what completion would answer at
  the end of that line and which source answered — spec, probe, history
  fallback, cache, or one of the argument kinds. A completion list shows what
  is on offer but never why, and why is the first question when an answer
  looks wrong.
- The completion engine is now a module tree rather than one file: reading
  the command line, ranking candidates, and the static tables each have their
  own file and their own explanation of what belongs there.

- Bash completion scripts work as written. `complete -A <action>` resolves to
  this shell's own sources — users, groups, hostnames, services, jobs,
  signals, aliases, functions, builtins, keywords, variables, exports, shopt
  and set options — as do the short spellings (`-c`, `-u`, `-v`, …), and
  actions jsh has no notion of yield nothing rather than something wrong. A
  `-F` function now receives the whole command line: `COMP_WORDS`,
  `COMP_CWORD`, `COMP_LINE` and `$1`/`$2`/`$3` as bash sets them. It
  previously saw only the typed prefix, so every function that looked at
  `${COMP_WORDS[1]}` — which is most of bash-completion — concluded it was
  completing a command name.
- A `def` function's parameters complete by their declared type: a `path`
  parameter completes paths, a `bool` offers true and false, a union offers
  each member, and a type that could be anything falls through to the ordinary
  completions rather than inventing a list. Each candidate names the parameter
  it is filling.
- Ghost suggestions can be taken one word at a time with `Ctrl-Right` or
  `Alt-F`, keeping the rest as a ghost — a suggestion is often right at the
  start and wrong at the end. Paths arrive one directory per press. `cd -`
  completes with where it would go back to, and `cd ..` completes upward with
  the directory each level lands in.
- The completion menu underlines the characters the typed text matched, so a
  fuzzy match explains itself: `chk` landing on `checkout` is no longer
  arbitrary.
- Completing a variable no longer rebuilds every name on each keystroke; the
  list is built once per shape of the environment and ranked in place. A
  repeated `$JSH<TAB>` went from 159µs to 8µs.
- `2>&<TAB>` completes file descriptors rather than files, and `!<TAB>`
  completes history expansions — `!!`, `!$`, `!^` and `!prefix` — each showing
  the command it would reach.
- A randomised test drives completion over deliberately awkward command lines
  — unclosed quotes, escapes, substitutions, multi-byte text, redirections —
  at every cursor position, asserting that nothing panics and that the offset
  it returns is always a usable character boundary.

- Completion remembers what was taken. Accepting a candidate records it
  against the command whose argument it was, scored by the same frecency `z`
  uses for directories, and the next list leads with what was chosen before —
  among candidates the typed text matches equally well. It is a ranking hint
  only: nothing is added to a list because of it and nothing is removed, the
  command name itself is never learned (there the typed prefix decides), and
  a habit that stops being one fades. Ghost text reads the same record, so
  `git checkout ma` fills in the branch that gets chosen without waiting for
  Tab. The record lives in `~/.jsh_completions`, private and bounded.
- A multi-word alias completes as the command it stands for. With `alias
  gs='git status'`, `gs --<TAB>` is a `git status` flag position and `dc
  lo<TAB>` reaches `docker compose logs` — the head word is expanded as many
  times as it names an alias, with `alias ls='ls --color=auto'` expanding
  once as the shell itself resolves it, and a cycle terminating.
- Value-aware builtins complete field names from the pipeline's own source:
  `from-json orders.json | where cust<TAB>` offers `customer`, labelled with
  the type it holds, and the same for `select`, `sort-by`, `group-by` and
  their siblings across JSON, NDJSON, YAML, TOML and CSV. The file is parsed,
  never executed, and only when an earlier stage names one — a pipeline fed
  by a command's output would have to run that command to know.
- Options whose value is a fixed set now offer it, in both spellings:
  `curl -X <TAB>`, `git log --pretty=<TAB>`, `find -type <TAB>`, `journalctl
  -p <TAB>`, `systemctl --state=<TAB>`, `kubectl -o <TAB>`, `docker
  --restart <TAB>`, `ps -o <TAB>` and more, each value with a word on what it
  means. `test`, `[` and `[[` complete their operators the same way, `chmod`
  completes both numeric and symbolic modes with what each grants, and `man
  3<TAB>` completes manual sections.
- Completing at command position no longer rebuilds its candidate list on
  every keystroke. The list of every builtin, keyword, alias, function and
  PATH entry is built once and rebuilt only when one of those changes, and
  ranking now scores candidates in place instead of cloning several thousand
  of them per Tab: a repeated Tab at command position went from 671µs to
  4.6µs.

- Path completion understands the prefixes people actually type. `~alice<TAB>`
  completes user names as the home directory they stand for, `~alice/pro<TAB>`
  scans that home, and `$HOME/pro<TAB>` and `${HOME}/pro<TAB>` scan the
  variable's value — while the candidate keeps the spelling that was typed, so
  a `$HOME/` stays `$HOME/` in the command line instead of being expanded or
  escaped into `\$HOME/`. Candidates are now built by appending to the text
  already on the line rather than re-escaping the whole path, which is what
  makes that possible.
- Commands are recognised where shell syntax puts them: after `do`, `then`,
  `else`, `elif`, `if`, `while`, `until`, `!` and `{`, so `while read line; do
  gr<TAB>` completes a command instead of an argument, and inside backtick
  substitution as well as `$(…)`. Shell keywords themselves complete at
  command position, each with a word on what it opens.
- `git` completion reaches further: `git config` offers the keys already set
  here alongside the well-known ones, `git branch -d` offers branches only —
  never a tag, a remote ref, or the branch that is checked out, which Git
  would refuse — `git worktree remove` offers worktree paths labelled with
  what is checked out in each, and `git tag -d` offers tags.
- Flags for everyday tools now complete with an explanation of each: `ps`,
  `df`, `du`, `curl`, `wget`, `sed`, `awk`, `xargs`, `sort`, `uniq`, `head`,
  `tail`, `wc`, `rsync`, `journalctl`, `systemctl`, `ssh`, `scp`, `jq`, `ln`,
  `mv`, `ping` and `diff`. The existing table for `ls`, `grep`, `find` and
  friends was unreachable at the first argument — `ls -<TAB>` never consulted
  it — and now is.
- A completion spec can name a dynamic source. `{"template": {"generator":
  "git_branches"}}` in a spec file reaches the same branch, host, container,
  unit, service, context and project sources the built-in completions use.
  A generator is a fixed name resolved inside the shell, never a command
  line: a spec file is data, and data that could run a program on Tab would
  make every downloaded spec an execution vector. Unknown names yield
  nothing, so a spec written for another shell degrades quietly.
- `source <TAB>` finds a project's virtual environment: the activate script
  leads the listing, three directories deep as it is, with the ordinary
  listing behind it. `nvm`, `pyenv`, `rbenv` and `jenv` complete the versions
  installed here, newest first, read from the directory each keeps them in —
  asking the tool itself would mean sourcing a shell function on Tab.
- The completion menu answers the arrow keys while it is open, instead of
  walking off into history with no way back, and Shift-Tab and Up wrap around
  at the ends. The selected row keeps its description — it is the one whose
  meaning is being asked for — and a scrolled menu says how many matches
  there are and where the selection sits among them.

- Completion probes run once per command line instead of once per keystroke.
  Every external probe and its result — Git refs and status, the Docker
  daemon, systemd, and the decoded history file — is remembered for the
  command being typed and dropped when it runs, so a growing prefix stops
  re-forking Git. Failures are remembered too: a stopped Docker daemon costs
  one timeout while a word is typed rather than one per keystroke. A repeated
  Tab through the history fallback went from 584µs to 0.7µs, and fuzzy
  ranking itself is about 40% cheaper — it no longer lowercases the pattern
  once per candidate, allocates nothing for candidates that are already
  lowercase, and its run bonus is no longer an accidental O(n²) scan that
  compared against the wrong character. `benches/bench_completion.rs` covers
  the paths a keystroke actually takes.
- Redirection targets complete as plain files wherever they appear: `git add
  > n<TAB>` and `cd > n<TAB>` offer the file being written rather than dirty
  files or directories. `>&` is left alone, since its operand is a file
  descriptor. Completing inside an unclosed quote keeps the quoting style
  instead of replacing it with backslashes — a file closes the quote, a
  directory leaves it open because the path continues.
- Commands that open one kind of file offer that kind: `source` and the
  shells offer scripts, `python` offers `.py`, `unzip` offers archives,
  `java` offers jars. Directories always remain, since they are the way to
  reach the file, and a directory holding nothing of that kind keeps its
  whole listing rather than showing an empty menu — the guess is a
  convenience, never a restriction.
- jsh's own builtins complete their arguments: `shopt` and `set -o` name
  their options with what each does and whether it is on by default, `hook
  add` names the hook kinds and then any function, `hook remove` names only
  the hooks actually registered for that kind, and `workflow` names the
  workflows in the registry with their descriptions.
- ssh completion follows `Include`. Aliases now come from the whole config
  chain — `Include config.d/*.conf`, `~` paths, and bare relative paths
  resolved against `~/.ssh` the way ssh resolves them — with a file read at
  most once, so an include cycle terminates, and a depth and file-count
  bound so a keystroke stays cheap. A `Match host …` condition is no longer
  mistaken for a host alias.
- `docker compose` and `docker-compose` complete service names from the
  project's own compose file, labelled with the image or build context, so
  the services about to be started complete before any of them is running.
  `kubectl` completes contexts, clusters, users and namespaces from the
  local kubeconfig — `-n`, `--context`, the inline `--flag=` forms, and
  `kubectl config use-context`, plus `kubectx`/`kubens` — with the current
  context marked as such. `KUBECONFIG` is read from this shell's own
  environment, so an `export` typed at this prompt takes effect at the next
  Tab. Deliberately file-only: a resource name would mean a network round
  trip to a cluster that may be unreachable, and a keystroke must never be
  that.

- Tab completion understands more of what the argument actually is instead of
  falling back to filenames. The ssh family (`ssh`, `scp`, `sftp`, `rsync`,
  `mosh`, `ssh-copy-id`) completes destinations from `~/.ssh/config` aliases
  and `known_hosts` — a `user@` prefix is preserved, `scp`/`rsync` hosts come
  with the `:` already typed, and hashed `known_hosts` entries are skipped
  because they cannot be spelled back. `export`, `unset`, `readonly`,
  `declare` and `local` complete bare variable names (`unset -f` completes
  functions), `alias`/`unalias` complete alias names showing their expansion,
  `which`/`type`/`whereis`/`man` complete command names, and `fg`/`bg`/
  `wait`/`disown`/`kill` complete job specs labelled with the job's command —
  `kill` also offers PIDs and, after `-`, signal names. `${PREF<TAB>`
  completes braced variables closed (`${PREFIX}`), a `VAR=/pa<TAB>`
  assignment completes its value as a path with the assignment kept on the
  inserted text, and `z` ranks the frecency database's directories above the
  plain subdirectory listing.
- Ghost suggestions know every local branch, not just the current one. The
  once-per-prompt Git probe now also caches local branch names, most
  recently committed first, so `git checkout fea` ghosts `feature-x` while
  checkout and switch still prefer the current branch when both match — and
  `git merge`/`git rebase` suggest other branches only, never the one that
  is checked out. Outside a repository no extra Git process is spawned.
- Ghost suggestions follow the command being typed now, not the whole line:
  after `cargo build && git p` the ghost completes `push`, pipes and
  connectors included, with history, abbreviations, git context and the
  filesystem probe all matching against the active segment (whole-line
  history matches still win when they exist). `z` gets the same resolved-path
  preview `cd` has. And arriving in a directory suggests what is usually run
  there: after `cd`/`z`, an empty prompt ghosts the command most often typed
  in that directory — three occurrences before it counts as a habit,
  navigation commands never suggest more navigation.
- Completion forgives typing that is close but not exact. Path completion
  falls back to case-insensitive prefix matches when nothing matches the
  typed case — `cd doc<TAB>` completes `Documents/`, while an exact-case
  match keeps winning outright. Everything else falls back to fuzzy
  subsequence matches when nothing starts with the typed text — subcommand
  tables (`git chk<TAB>` finds checkout), Git refs, dirty files and remotes,
  ssh hosts, docker containers and images, systemctl units, users and
  groups, variable, alias, and bookmark names, npm scripts and dependencies,
  make targets, cargo arguments, and trap signals — and prefix matches keep
  their curated order, so nothing changes while the typing is exact.
  Completion lists from merged sources (pipe suggestions plus PATH commands,
  refs plus files) no longer repeat an entry; the higher-priority spelling
  wins.
- `systemctl` completes unit names probed from systemd itself, with the same
  bounded trusted-binary probe: `start`/`enable`/`mask` list unit files so
  units systemd has not loaded still complete, the rest list loaded units
  labelled with their active state and description, `--user` scopes the
  probe, and `journalctl -u`/`--unit=` completes the same names. Template
  units (`getty@.service`) are skipped — they cannot be operated on without
  an instance. `chown` completes users (and the group half once the `:` is
  typed), `chgrp` completes groups, `su`/`passwd`/`id`/`groups` complete
  users, and `sudo -u <TAB>`/`-g <TAB>` completes the option's value while
  still inside sudo's own option zone — human accounts sort ahead of system
  ones. `trap 'handler' <TAB>` completes signal and shell-condition names
  (EXIT, ERR, DEBUG, INT, …) with a word on when each fires.
- Docker arguments complete from the local daemon, probed the same bounded
  way Git arguments are (fixed trusted binary path, two-second timeout,
  byte-capped output): `docker exec`/`stop`/`restart` and friends complete
  running container names labelled with image and status, `docker
  start`/`rm`/`logs` include stopped ones, and `docker rmi`/`run`/`tag`
  complete image references. `docker container <sub>` and `docker image
  <sub>` reach the same completions one level deeper, and once `docker exec
  app` has its container the arguments beyond it belong to the command inside
  and complete as paths again. `kill` completes the user's own processes from
  /proc — newest first, labelled with the command name, the shell itself
  excluded — alongside the existing job specs. `npm uninstall`, `pnpm
  remove`, `yarn upgrade` and their spellings complete dependency names from
  the nearest package.json, labelled with the declared version.
- When no path matches at an argument position, Tab falls back to arguments
  the same command has been given before: `git checkout release-2<TAB>`
  recalls the branch spelling from history even though nothing in the working
  tree matches. Entries typed in the current directory come first, newest
  first, with quoted arguments kept exactly as typed; pipelines, `sudo`-style
  wrappers, and one-word aliases in old command lines are all seen through to
  the command they ran. `cd` gets the same treatment from the frecency
  database instead: local directories keep priority, and only when none match
  does `cd proj<TAB>` complete the frecent directory from anywhere.
- Entering a container that runs as a non-root user works again. The typed
  `docker exec -it <name> bash` upgrade streams jsh into the container's
  `/dev` tmpfs, and an image that says `USER ubuntu` had that write refused —
  the rewrite then gave up silently and the person landed in plain bash with
  no completion. The push now retries once as uid 0 when the default user is
  refused (whoever can reach the daemon already has root in the container);
  the session itself still runs as whoever was asked for, and the binary
  still lives only in the tmpfs, gone when the container stops.
- `install-jsh.sh` defaults to `--channel source` and refuses to downgrade a
  static build. A bare install now cargo-builds the static musl binary instead
  of consulting the release tree first, and a missing musl toolchain is an
  error naming the package to install (`musl-tools`) rather than a warning
  followed by a dynamically linked build that cannot lend itself into
  containers or onto ssh hosts. Staging (`--stage-dir`) keeps the release
  channel — a staged artifact is for another machine — and an explicit
  `--channel release` still falls back to source when no release exists.
  `JSH_INSTALL_TARGET=<arch>-unknown-linux-gnu` remains the way to ask for a
  glibc build on purpose.
- A helper under a user-private group is trusted again. Ubuntu, Debian and
  Fedora give each user a group of their own and ship umask 002, so every
  helper a person installs into their home — `~/miniconda3`, `~/.local`,
  `~/.cargo` — is mode 0775 with a group containing only them. Reading that
  bit as "somebody else can write here" refused all of it: on a stock Ubuntu
  the conda shell hook stopped loading and `conda activate` answered "Run
  'conda init' before 'conda activate'" in every new shell, with nothing said
  about why. The group bit is now judged by who is in the group instead — the
  owner's primary group with no other members grants exactly the access the
  owner bit already grants — while world-writable, a shared group, and a group
  the owner merely belongs to stay refused as before.
- `jsh-remote.sh` lends the local jsh instead of fetching a release. When the
  jsh on this machine is static and the destination runs the same
  architecture, it is the artifact: pushed as-is, verified by its banner after
  landing, cached on the far side under its own digest. No release lookup, no
  network, and the far side runs exactly the version that sent it — the same
  self-lending the shell itself does for a typed `ssh` or `docker` command,
  now for every terminal that drives the launcher from a host picker.
  Explicit `--artifact` and `--version` behave as before, a jsh already on
  the destination is still preferred over any transfer, and a dynamically
  linked local jsh still goes through published releases.
- A bare `install-jsh.sh` works before the first release: when the release
  manifest cannot be read it falls back to `--channel source` on its own,
  saying why and what it costs, and switches to verified artifacts the moment
  a release exists. Strictly a not-found fallback — staging still dies (its
  artifact is for another machine), and failed checksum verification still
  dies rather than building something else instead.
- A source build aims for the static musl target too. `--channel source` — and
  the automatic fallback to it when no prebuilt artifact fits — used to hand
  cargo the host's default target, so the one install path left produced the
  one binary that cannot lend itself out. It now targets
  `<arch>-unknown-linux-musl`, adds the std through rustup when it is missing,
  and gives the TLS dependency's C sources the musl compiler by the same
  variable the release workflow uses. When a piece is missing — no musl C
  compiler, no rustup — it builds for the host toolchain instead and says
  exactly what was missed (`sudo apt install musl-tools`) and what the dynamic
  result cannot do, rather than failing an install that would otherwise work.
  `JSH_INSTALL_TARGET` picks any other triple for source builds exactly as it
  does for release downloads.
- The Linux install is the static musl build. The installer used to pick a
  glibc artifact whenever the host's glibc was new enough, which produced a jsh
  that could not lend itself out: container entry bind-mounts the running
  binary and ssh entry pushes it, and both need it to be static. musl runs on
  every distribution and libc, `jsh-remote.sh` has only ever deployed musl,
  and now what you install is the same thing you deploy. The gnu artifacts are
  still published; `JSH_INSTALL_TARGET=<arch>-unknown-linux-gnu` selects one.
- `ssh build-box`, typed, arrives as jsh. An interactive ssh session with no
  remote command is routed through `jsh-remote.sh` — which travels inside the
  binary and is published to the cache on first use — with the running jsh as
  the artifact. The destination keeps its own login shell, and jsh's files
  land exactly where the launcher's persist mode has always put them: dot-files
  in the remote `$HOME`, the binary cached so the next connection skips the
  transfer. Everything else fails closed: a remote command, forwarding flags,
  any flag this shell does not recognise, a value the launcher would re-split,
  or a non-static running binary all leave the command exactly as typed.
  `command ssh …` bypasses it; `JSH_SSH_SHELL=off` ends it.
- Containers you just walk into. `docker run -it ubuntu bash` and `docker exec
  -it web bash` now give you jsh, with nothing installed in the container and
  nothing configured anywhere: for `run` the shell is a read-only bind mount of
  a static jsh over a path in the container's `/dev` — a tmpfs the runtime
  creates, so the image's writable layer never sees it and `docker diff` stays
  empty — and for a container already running, where a mount cannot be added,
  the binary is streamed into that same tmpfs. Any image works, including ones
  with no libc and no bash. Rewriting a typed command fails closed everywhere
  it is not obviously right: no terminal, a real command rather than a bare
  shell, an image with its own entrypoint, a remote `DOCKER_HOST` (whose `-v`
  would name someone else's filesystem), a platform this host has no binary
  for, or any flag that could be hiding where the image name is. `command
  docker …` and `JSH_CONTAINER_SHELL=off` are the ways out.
- An incognito container session now sandboxes itself in `/dev` rather than
  `/var/tmp`: same tmpfs, so nothing it does reaches the image's writable
  layer. Real machines are unaffected — there `/dev` is devtmpfs, and only the
  docker transport is offered it.
- A startup file is a sourced script. `return` at the top level of one now
  ends the file instead of printing "can only return from a function or sourced
  script" and reading on, and `${BASH_SOURCE[0]}` names the file rather than
  being empty — an rc that locates itself with
  `$(dirname "${BASH_SOURCE[0]}")` was resolving to whatever directory the
  shell started in. `PS1` is also set for an interactive shell, because
  `[ -z "$PS1" ] && return` is how a distribution rc asks whether anyone is
  listening; unset, it made jsh look non-interactive to the file it was about
  to read. Together these are what every stock `.bashrc` opens with, and
  `jsh-remote.sh --incognito` passes exactly such a file with `--rcfile`, so a
  container session began with an error on every start.
- `jsh-remote.sh` takes its session down with it on the docker transport. ssh
  hangs up the remote pty when it goes; `docker exec` leaves what it started
  running, so a closed tab left a jsh in the container with its sandbox
  unlinked underneath it, and every open and close added another. Teardown now
  signals the recorded pid — but only after proving, through the sandbox name
  the session carries in its environment, that the process is really this
  session and not a reused pid. HUP first, since that is what a terminal going
  away means and jsh answers it by saving its session; KILL only for a shell
  that will not leave.
- A root shell trusts the system helpers it could write. "Can the current user
  replace this binary" is a trust signal only for an unprivileged user; root
  can write every file on the system, so the automatic-helper check answered
  yes for `/usr/bin/git` and `/usr/bin/bash` on every root shell and silently
  dropped Git completion, the Git prompt, desktop notifications and the
  `.bashrc` import. Containers run as root by default, which is where this
  showed: the same image reached through `--docker-user` had all of it. For
  euid 0 the question is now whether some *other* user owns the path, matching
  the rule an explicitly configured `JSH_HELPER_*` already used. Group- and
  world-writable is still refused for everyone, and unprivileged behaviour is
  unchanged.
- `jsh-remote.sh` forwards `TERM` and `COLORTERM` into a container. ssh sends
  them for us; `docker exec` sends nothing and the daemon substitutes its own
  default, so a container session drew in 8 colours while every other tab in
  the same terminal drew in 16 million. Only a bare terminal name is
  forwarded, and `LANG` deliberately is not: naming a locale the image never
  generated is worse than inheriting none.

- Retired `JSH_AGENT_AUTO_APPROVE_READONLY`: command text alone cannot prove
  that aliases, functions, Git helpers, or flag-dependent tools are read-only,
  so every Agent proposal now requires explicit approval.
- The complete all-target benchmark suite runs again: the reduce benchmark now
  passes its initializer through the supported `-i` interface.
- Cleared the strict all-feature Clippy backlog and made stdin line processors
  stop on persistent I/O errors instead of repeatedly discarding them. An
  unterminated quoted associative-array initializer now fails closed instead
  of constructing an invalid slice.
- Hardened history persistence: history and lock files no longer follow
  symlinks or block on special files, only regular files are accepted, and
  their descriptors close across `exec`. Per-record/file/entry limits bound
  startup and compaction memory, lock waits are finite, and a renamed lock
  sidecar cannot split cooperating writers onto different lock inodes.
  Newly created state directories start private and writable shared parent
  namespaces are rejected.
- Applied the same descriptor, ownership, hard-link, size, and bounded-lock
  rules to the structured execution journal; decoding retains a fixed newest
  window and atomic compaction never publishes an oversized journal.
- Session snapshots now use no-follow, nonblocking descriptor I/O, reject
  hard links and identity mismatches, enforce a 4 MiB read/write ceiling, and
  preserve the last good snapshot when a replacement exceeds that ceiling.
  Credential-bearing URLs and private-key material are filtered even when the
  environment-variable name itself does not look secret.
- Agent provider envelopes are capped before JSON decoding, and detached
  descendants, including continuous writers, can no longer keep an approved
  command's capture pipe open indefinitely after the direct jsh child exits.
  Approved commands now execute in a fresh one-shot jsh process initialized
  from a private bounded snapshot that is atomically claimed by exactly one
  child, preserving aliases, functions, variables, and options without running
  Rust code after a fork in the threaded shell. AI request/response channels
  and their history/output payloads now have explicit entry and byte ceilings.
  Model prose, provider errors, and displayed working directories are
  control-escaped and display-bounded before they reach the terminal; approval
  cards also expose invisible/bidirectional Unicode and require the deliberate
  dangerous-command confirmation for it. High-confidence secrets are redacted
  from local AI diagnostics too, and Agent prompts now respond promptly to
  terminal interrupts, including while a provider socket is stalled; only one
  timed-out request worker may remain in flight. HUP/TERM status stays latched
  through orderly cleanup, preventing an early executor check from turning
  termination into exit 0.
- Git dependencies are pinned to immutable revisions so a moving branch cannot
  silently change a locked build.

- `source ~/.nvm/nvm.sh` no longer recurses until the stack overflows, and
  `nvm` runs. Three fixes: `$-` now reports the enabled options instead of
  expanding to the literal text `$-` (nvm's "is errexit set?" guard was always
  true, so every call re-invoked itself); redirections and the assignment
  prefix on a shell-function call are now applied to the function body, so
  `f 2>/dev/null` silences it and `V=x f` scopes V to the call; and
  `command NAME ...` execs the already-expanded argv instead of re-joining it
  with spaces and re-parsing, which used to shred any argument containing
  whitespace or newlines.

- `${...}` now picks its operator from the character right after the parameter
  name instead of searching the whole body for each operator in turn. A `-`,
  `=` or `+` inside a pattern used to hijack the expansion, so `${v##*a-b*}`
  was read as `${v##*a}` defaulting to `b*` — which made
  `/etc/profile.d/xdg_dirs_desktop_session.sh` prepend a directory to
  `XDG_CONFIG_DIRS` that was already there. Added `${var:?message}`,
  `${var?message}` and the `^ ^^ , ,,` case-conversion operators, taught
  `${var/pat/rep}` to expand variables in both halves and to accept an escaped
  `\/`, and extended `${var:offset:length}` to negative lengths.

- `source /opt/ros/humble/setup.bash` (and ament setup scripts generally) now
  works. Four Bash gaps were in the way: double quotes did not nest inside a
  backtick substitution, so `"`dirname "$f"`"` cut the command short;
  `${BASH_SOURCE[0]}` was unset, so a sourced script could not find its own
  directory; `:` was not a builtin; and `IFS` started unset, so the common
  `old=$IFS; ...; IFS=$old` idiom emptied it and killed word splitting for the
  rest of the session.
- Publish prebuilt Linux binaries (glibc and static musl, x86_64 and aarch64)
  from tagged releases, together with checksums and a `manifest.json` served at
  a stable "latest" URL.
- Added `scripts/install-jsh.sh`, the one-command install and update path. It
  verifies checksums, checks that the new binary identifies itself as jsh,
  swaps it in atomically, keeps the previous binary for rollback, and reports
  when `PATH` resolves `jsh` to an unrelated binary instead. `--check --json`
  reports installed and latest versions for tooling, backed by a shared cache
  at `~/.cache/jsh/update-check.json`.

## 0.2.0

- Added a documented CLI contract with help, version, syntax-check, stdin,
  startup-file, and session options.
- Corrected Bash-style `$0`/positional arguments, exit propagation, `shift N`,
  `errexit`, and rightmost-nonzero `pipefail` behavior.
- Unified top-level execution across command strings, scripts, stdin, and the
  interactive editor.
- Rejects unterminated quotes, substitutions, and here-documents consistently,
  and propagates INT/HUP/TERM to foreground jobs with conventional statuses.
- Hardened history and session persistence with private permissions, atomic
  writes, multiline-safe history, legacy migration, and secret filtering.
- Made AI assistance explicitly opt-in and removed environment-value leakage
  from completion descriptions.
- Removed the duplicate binary module graph so the executable uses the library
  implementation directly.
- Added end-user documentation and package metadata.

## 0.1.0

- Initial experimental release with Bash-compatible execution, structured
  pipelines, an interactive editor, completion, workflows, sessions, and
  optional AI integration.
