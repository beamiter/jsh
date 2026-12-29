# Bash 5.2 stable contract

This mandatory 68-case Linux CI gate is separate from the host-dependent
1,269-probe corpus. It has no allowlist. It covers byte-level behavior,
including function attributes, EXIT redirections, errexit, arithmetic,
read field splitting, integer whitespace, option flags, literal output,
NUL delimiters, quoted arrays and mapfile input consumption. It also checks
source argument scopes and search paths, repeated eval, getopts terminators,
local exports, predicates and file offsets after counted reads. The printf
cases check quoting precision, binary output, assignment, closed descriptors, byte counts and dynamic widths.
The integer overflow case selects `JSH_PRINTF_COMPAT=5.2` for one call.
The separate `scripts/check_printf.py --version-cases` audit also covers
the default Bash 5.3 behavior.
Array fixtures also cover appends after deletions and the highest signed index.
Alias fixtures cover saved definitions, invalid names and literal option names.
The `shift` cases check decimal operands, argument preservation on failure
and control flow after extra operands inside a function.
Bash must identify as 5.2.x or the gate fails (Ubuntu 24.04); its exact patch banner
is printed. Both shells receive the same clean environment and isolated working
directory. Raw stdout/stderr bytes and exit status are compared. Selected fixtures
also compare specified relative files' bytes and mode. This is not a recursive
filesystem, environment mutation, signal, job-control, or five-terminal contract.

Run `python3 scripts/bash_compat_gate.py --jsh target/debug/jsh` after building.
The harness's own failure-path tests run with
`python3 scripts/test_bash_compat_gate.py`.

Each trusted fixture starts a fresh session. Linux /proc session members are killed on timeout
and on normal shell exit, so ordinary background jobs in separate process groups cannot retain output
pipes indefinitely. Output uses temporary files with a sampled 1 MiB limit; this
is not a hard resource sandbox, and deliberately detached descendants are outside
the contract. Timeout/output exhaustion fails even if both shells exhaust alike.
Temporary work directories are deleted after collecting declared file outputs.
