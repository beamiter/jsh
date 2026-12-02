# Model-driven research loop

`jsh research auto-*` connects the shared `jagent::research::author` validator to
an explicitly configured chat-completion HTTP endpoint and the existing frozen
local evaluator. Unlike the earlier proposal bridge, it can request source edits,
create a real detached Git commit, submit the bound candidate, evaluate it and
feed the measured outcome into the next round. jagent remains sans-IO.

This is an opt-in, bounded prototype, not a claim of scientific improvement or
of complete Flint/DLC deployment. Only local evaluation is implemented. The test
server is deterministic; it is not a real language model.

## Setup and commands

Run the normal research `init` and baseline `run --execute` first. The campaign
must have a valid baseline and no queued/running trials before `auto-init`.
Select 1..8 small tracked UTF-8 files that are already allowed by the frozen
manifest. Selected paths must be nonblank and free of Unicode control
characters. The author checks those path constraints before reserving an
attempt. Copy `examples/research/auto.json` and edit it for your model server.

```sh
jsh research --root ~/research/pilot auto-init auto.json
jsh research --root ~/research/pilot auto-run --execute --limit 2
jsh research --root ~/research/pilot auto-status
jsh research --root ~/research/pilot stop
```

Initialization is offline. It freezes the endpoint, model, selected paths and
budgets, validates the sources and creates private loop state. It never resets
an existing loop. `auto-run --execute` explicitly authorizes transmitting those
selected sources and evaluating generated candidate code. `--limit` caps attempts
in this invocation; the persistent configuration caps all invocations together.
The runner is foreground and serial, not a daemon or a scheduled task.

Native helpers are also available without network access:

```sh
jsh research author-prepare author-input.json
jsh research author-decode author-input.json http-response.json
```

The binary embeds the controllers; installation does not require a source checkout.
Python 3.10+, Git and Unix are required. Both AI-enabled and core-only builds use
the same shared jagent validation. Native helpers grant no execution authority.

## Model transport

Default scope is a literal loopback IP such as
`http://127.0.0.1:8080/v1/chat/completions`; the configured model name must match
your running server. A non-loopback endpoint must be HTTPS and requires explicit
`auto-init CONFIG --allow-remote`. This transmits selected source and bounded
research history to that endpoint: review privacy before opting in. Userinfo,
query/fragment credentials, port zero and ambiguous paths are rejected.

The non-streaming request uses messages, `max_tokens`, temperature=1, top_p=0.95
and top_k=20 by default. New configurations can select bounded sampling values
and the server's output-token parameter explicitly:

```json
{
  "token_limit_field": "max_completion_tokens",
  "sampling": {"temperature": 0.5, "top_p": 0.9, "top_k": null, "seed": 42}
}
```

These are optional fields in the `auto-init` configuration. `token_limit_field`
accepts only `max_tokens` (default) or `max_completion_tokens`; either sends the
same budgeted `max_tokens_per_call` value. Sampling accepts temperature in 0..2,
top_p in (0,1], top_k in 1..1,000,000 and an integer seed in 0..2^32-1. A null
value omits that field from the HTTP body, useful for servers without top_k or
models with fixed sampling. Omitted sampling fields retain historical defaults;
seed has no default and is not sent unless configured. Unknown fields and invalid
types fail during offline initialization. These settings are frozen with the loop;
existing loops retain their original request defaults. A configured seed requests
server behavior; it does not guarantee deterministic generation.

`response_format` can be `json_schema` (default) or `json_object`.
The latter appends the required schema as data but never relaxes native response
validation. Real server support for these fields must be checked on your chosen
Flint serving build; this implementation does not claim live-model compatibility
or performance measurements.

The key is read from `api_key_env` (default `JSH_RESEARCH_API_KEY`) at runtime and
sent only in the Authorization header. Its value is not written into requests,
state or diagnostic output. The HTTP child receives only its configured key and
a small runtime environment. Ambient HTTP proxies are ignored; redirects and
implicit retries are disabled. Response size is capped at 1 MiB, including any
reasoning metadata; truncated, refused or tool-calling responses fail validation.
A transport failure/timeout stops the invocation, even with `--limit > 1`.
An explicit later invocation may create a new budgeted attempt; it is not a replay.
The remote server may continue generation after the client disconnects.

## Candidate and evaluation boundary

The host reads the selected files at the current best commit, including original
Git blob IDs, and jagent accepts only complete replacements for those files.
Source snapshots use two Git processes for all 1..8 files: one bounded metadata
query and one blob batch. Sizes are checked before fetching content, and each
batch header, byte count, UTF-8 payload and separator is checked. Configured file
order, executable modes and exact line endings are preserved.
No arbitrary commands, fabricated commits, supplied scores, new/deleted files,
symlinks or submodules are accepted. The auto loop keeps total selected source
at most 64 KiB after editing so the next round can read it again. The shared
protocol separately supports up to 128 KiB replacement text.

Candidates are committed in private detached worktrees with hooks disabled.
When Git attributes specify a CRLF checkout, the loop accepts the exact CRLF
projection of the frozen source on disk.
Before committing, the loop checks that Git staged the exact validated
replacement bytes. A staging transformation such as line-ending normalization
rejects the candidate and leaves the validated plan in attempt evidence.
Original HEAD, working files and branches are not reset or merged. The ordinary
bridge admission rechecks campaign/revision/incumbent binding and protected
paths. The evaluator then checks the expected queue ID under its writer lock,
so another controller cannot redirect this attempt onto unrelated queued work.
Scores come from the existing screen/confirm evaluator, not model claims.

The selected model-key variable is removed from the evaluation environment and
restored in the serial controller afterwards. **This is not credential isolation
or an OS sandbox.** Other ambient variables, files, Git configuration, build tools
and same-user processes remain accessible. Run generated code in a disposable,
nonprivileged VM/container without personal credentials or network access, with
read-only evaluator/data and host-enforced quotas. Worktrees and path checks do
not prevent a hostile same-user program from forging its result or reading files.

## Budgets, evidence and recovery

`max_attempts`, total reserved output tokens, elapsed controller time and a
consecutive-failure limit persist in `autoloop/auto.json`. A worst-case time and
full per-call output-token reservation is charged **before** a model call. Failed
or truncated calls still consume tokens/attempts. Token reservations are a local
cap on requested output, not measured usage, input-token accounting or billing.
On normal completion the controller replaces the completed record's time
reservation with measured elapsed time and sums the recorded charges. Crash
recovery retains the full reservation for an interrupted operation. Timeouts
are cooperative and polled.

Each running attempt has one monotonic deadline spanning preparation, model IO,
candidate creation, admission and evaluation. Its window is bounded by both the
reservation and the remaining persistent controller-time budget. Native helpers,
Git calls and HTTP requests use the smaller of their own timeout and the time
remaining; later stages never reset the deadline. A complete frozen evaluation
window must still fit before a queued trial can start. If time runs out, the loop
returns `auto_budget_exhausted`, retains its stage-specific failure category and
evidence, and starts no further work. An admitted but unevaluated candidate remains queued
for explicit inspection/execution. Stop requests take priority over a concurrent
budget timeout. Blocking filesystem operations and cleanup can still overshoot a
cooperative deadline; their measured elapsed time is charged rather than hidden.

An `auto-run` that starts no attempt because the campaign was already stopped
or an ordinary budget limit was already reached exits with code 0. The JSON
report still includes the complete attempt history. An active stop still
interrupts the current run.

An attempt's identity and reservation are persisted before its evidence directory
is created. A failed reservation write leaves no directory blocking a retry.
Directory-allocation failures become recorded preparation failures, and a crash
after reservation is handled by `auto-recover` without replaying the model call.
Existing evidence directories are never overwritten or deleted on admission.
An evidence path already present at the next index returns
`attempt_evidence_conflict` before the loop reserves an attempt. Inspect any
orphaned evidence and preserve it outside the next attempt's path before retrying.
An attempt that cannot allocate its directory has a ledger record only; later
attempts use their own indices subject to the existing failure and budget limits.

Completed stages retain source/context, model-request body (no key), response,
parsed plan and candidate commit/proposal alongside the ledger outcome. These
files can contain proprietary code or model text; keep the directory private.
Full source/worktree evidence is retained, not automatically garbage-collected.
The authoring input uses compact UTF-8 JSON and fits the native validator's
512 KiB limit, including its trailing newline. If the context and files alone
exceed the limit, the loop uses the bridge's trial compaction policy. It then
keeps up to four recent feedback records and removes the oldest as needed.
Retained records keep their original attempt numbers. The required context and
complete source files must fit within the limit. `auto-init` checks this before
freezing the configuration. For existing loops, `auto-preflight` and `auto-run`
report `author_input_too_large` when even the compacted handoff exceeds the
limit. This result spends zero attempts and output-token reservations. Preflight
reports `validator_check_failed` when a bounded handoff reaches the validator and
fails there. The loop also checks proposal size before creating a candidate commit.

Offline preflight and reporting read the auto ledger before the campaign
snapshot so that saved trial IDs resolve even when a run completes during
inspection. Preflight rechecks both ledgers before reporting readiness.

After an unclean shutdown, inspect processes and both state files first:

```sh
jsh research --root ~/research/pilot status
jsh research --root ~/research/pilot auto-status
# Recover a crashed evaluator first, when applicable and no process remains alive.
jsh research --root ~/research/pilot recover
jsh research --root ~/research/pilot auto-recover
jsh research --root ~/research/pilot resume
```

Recovery never sends another HTTP request or kills an arbitrary persisted PID.
Reconciling a trial with an author attempt requires a matching request ID and
the candidate commit saved by the attempt before admission. If the attempt also
saved a trial ID, it must match. Unknown attempts retain their reservation and
become interrupted. Live recorded process groups block recovery. A queued
admitted candidate is not automatically
executed by recovery; inspect it and explicitly use `run --execute` when appropriate.
There is a small process-spawn/record crash window; inspect the host after SIGKILL.
Successful outcome reconciliation does not incorrectly consume a failure streak.

## Validation and remaining work

The read-only CI uses a local HTTP fixture with the actual Rust/jagent validator,
Git commits/worktrees and frozen evaluator. It exercises successive improvements,
malformed/truncated responses, stale snapshots, budget persistence, interruption,
transport failures, proxy/redirect handling, secret scope and crash recovery.
It uses no model credentials, no real Flint weights and no DLC resources.

Not implemented: DLC submit/poll/cancel/artifact adapters, authenticated remote
callbacks, GPU-hour budgets, parallel research workers, an adversarially isolated
judge, automatic publication/merge, or a scientific significance criterion.
The current loop improves a single objective via repeated frozen evaluations;
a truly untouched final test set and independent review are still required.

## Optional remote staging foundation

The local loop above remains serial/local. The separate
[remote execution client](autoresearch-remote.md) now supports authenticated
submit/status/result/cancel/recover, durable GPU reservations and fault-tested
recovery through a configurable gateway. It does not switch `auto-run` to DLC,
promote remote measurements, or deploy an Alibaba Cloud gateway. Real GPU
integration has not been validated.
