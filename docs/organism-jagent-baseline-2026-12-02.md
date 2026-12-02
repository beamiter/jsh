# Organism shared Agent baseline

The shell candidate is based on jsh `6ba28ee`. Its immutable jagent dependency moves from `5513d173932656f44ee5132c8dc060aacd930e48` to `7c555e764164be6aeab93271c75be2cb10a9a0a5` (jagent 0.7.0).

The lockfile updates the jagent source and records jagent's `sha2` dependency. `sha2` was already a direct jsh dependency. No shell source changes were necessary for the updated APIs.

## Compatibility evidence

The following checks passed on this candidate.

| Check | Result |
| --- | --- |
| `cargo check --all-targets` | Pass |
| `cargo check --locked --no-default-features --all-targets` | Pass |
| `cargo test --locked --lib agent::tests -- --test-threads=2` | 45 passed, 4 helper entry points ignored by direct discovery |
| `cargo test --locked --lib execution::tests` | 59 passed |
| `cargo test --locked --lib ai::tests` | 17 passed |
| `cargo test --locked --test agent_cancel_tests --test ai_security_tests --test execution_semantics_tests --test model_transport_tests` | 74 passed |

The Agent tests cover review-before-execution, native and streaming protocol negotiation, stale/cancelled request handling, private child readiness and captured output. The journal tests exercise old records, shared jterm_core v1 output fixtures, duplicate members, lifecycle conflicts, torn tails, replay folding, lock safety and compaction. The integration checks cover real shell subprocess execution, cancellation and local HTTP fixtures for model transport. Provider tests use synthetic local fixtures.

The four ignored Agent entries are isolated subprocess helpers invoked by their containing tests. The executed tests account for 195 passes across the commands above.

This verifies the shell's current supported integration with the selected dependency. Five-terminal parity, remote provider behavior and the broader Organism roadmap still require their own integration evidence. The dependency update includes upstream prompt, redaction, streaming and recovery changes, so the old and new Agent internals are not asserted to be byte-identical for every input.

Reverting this candidate consists of restoring the previous jagent pin and its lock entry. Existing journal schema and shell parser/executor sources are unchanged by this candidate.
