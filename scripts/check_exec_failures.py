#!/usr/bin/env python3
"""Compare exec, execfail and EXIT traps against Bash on Linux.

Compare both shells as-is by default. A missing shebang interpreter
returns 126 in Bash 5.3 and 127 in Bash 5.2. To check Jsh's opt-in
5.2 behavior, use --exec-compat 5.2 with a Bash 5.2 reference.
Exit 1 on differences, 2 on setup errors.
"""

import argparse
import os
import subprocess
import sys
import tempfile
from collections import Counter
from pathlib import Path


# Linux resolves relative shebang interpreters from the working directory.
# Keep even malformed interpreters inside the fixture, independent of TMPDIR.
FILES = {
    "valid": b"#!/bin/sh\necho hit; exit 7\n",
    "plain": b"echo plain; exit 8\n",
    "empty": b"",
    "no-exec": b"#!/bin/sh\necho unexpected\n",
    "missing-interpreter": b"#!./missing\n",
    "denied-interpreter": b"#!./no-exec\n",
    "directory-interpreter": b"#!./directory\n",
    "crlf": b"#!./valid\r\n",
}


def targets(work: Path):
    for name, data in FILES.items():
        path = work / name
        path.write_bytes(data)
        path.chmod(0o644 if name == "no-exec" else 0o755)
    (work / "directory").mkdir()
    (work / "dangling").symlink_to("missing")
    for name in (*FILES, "directory", "dangling", "missing"):
        yield name, "absolute", str(work / name)
        yield name, "relative", f"./{name}"
        yield name, "PATH", name
    yield "/dev/null", "absolute", "/dev/null"


# Suppress exec's implementation-specific diagnostic. The output records
# continuation, trap order and child statuses even when the parent exits 0.
BODY = """trap 'echo exit=$?' EXIT; exec "$1" 2>/dev/null; echo survived=$?"""
PARENT = "trap 'echo parent=$?' EXIT; "
CONTINUE = "shopt -s execfail; "
SCRIPTS = {
    "fatal": BODY,
    "continue": CONTINUE + BODY,
    "subshell": PARENT + f"({BODY}); echo status=$?",
    "subshell-execfail": CONTINUE + PARENT + f"({BODY}); echo status=$?",
    "background": CONTINUE + PARENT + f"{{ {BODY}; }} & wait $!; echo status=$?",
    "pipeline": CONTINUE + PARENT + f": | {{ {BODY}; }}; echo status=$?",
    "substitution": CONTINUE + f'v=$({BODY}); echo status=$? value="$v"',
}


def cases(work: Path):
    for group, lookup, program in targets(work):
        for name, script in SCRIPTS.items():
            yield group, lookup, program, name, script

    # A script without a shebang must retain Bash syntax, the selected $0,
    # the original argument boundaries and the environment chosen by -c.
    plain = work / "-plain script"
    plain.write_bytes(b"""[[ $# == 0 || $1 == 'first item' ]] || exit 97
printf '<%s>' "$0" "$#" "$@" "$HOME"
exit 13
""")
    plain.chmod(0o755)
    for flags in ("", "-l", "-c", "-a 'alias one'", "-a ''", "-a --", "-cla alias"):
        script = f"""exec {flags} -- "$1" 'first item' '' --"""
        yield "script-argv", "PATH", plain.name, flags or "ordinary", script
    yield "script-argv", "relative", f"./{plain.name}", "no-args", 'exec "$1"'

    # Exercise the ELF signature without relying on an embedded NUL.
    (work / "bad-elf").write_bytes(b"\x7fELFbad")
    (work / "bad-elf").chmod(0o755)
    restricted = work / "execute-only"
    restricted.write_bytes(b"echo readable; exit 19\n")
    restricted.chmod(0o111)
    # Root may still read mode 0111. Report which case the host exercised.
    mode = "0111-readable" if os.access(restricted, os.R_OK) else "0111-denied"
    for name in ("fatal", "continue"):
        yield "bad-elf", "PATH", "bad-elf", name, SCRIPTS[name]
        yield mode, "PATH", restricted.name, name, SCRIPTS[name]


def check(work: Path, bash: Path, jsh: Path, verbose: bool, exec_compat: str = "default") -> int:
    # PATH contains only the private working directory. In particular, bare
    # missing names can never resolve to a program installed on the host.
    env = {"HOME": str(work), "PATH": ".", "LC_ALL": "C.UTF-8"}
    # Keep the reference independent. Do not inherit a caller's override
    # or switch the candidate automatically based on the reference version.
    jsh_env = env.copy()
    if exec_compat != "default":
        jsh_env["JSH_EXEC_COMPAT"] = exec_compat

    def run(shell, script, program, environment):
        proc = subprocess.run(
            [shell, "--norc", "-c", script, "probe", program], cwd=work, env=environment,
            stdin=subprocess.DEVNULL, capture_output=True, timeout=5,
        )
        return proc.returncode, proc.stdout, bool(proc.stderr)

    fixtures = list(cases(work))
    status, version, diagnostics = run(bash, 'echo "$BASH_VERSION"; exit 23', "", env)
    if status != 23 or not version.strip() or diagnostics:
        raise OSError(f"{bash} failed the Bash startup check")
    if run(bash, 'exec "$1"', "./valid", env) != (7, b"hit\n", False):
        raise OSError("Bash could not execute the control script; check TMPDIR permissions")
    if run(jsh, "echo ready; exit 23", "", jsh_env) != (23, b"ready\n", False):
        raise OSError(f"{jsh} failed the shell startup check")
    print(f"reference=Bash {version.decode(errors='replace').strip()} jsh_exec_compat={exec_compat}")

    counts, failures, by_lookup = Counter(), Counter(), Counter()
    for group, lookup, program, name, script in fixtures:
        expected = run(bash, script, program, env)
        actual = run(jsh, script, program, jsh_env)
        counts[group] += 1
        if actual != expected:
            failures[group] += 1
            by_lookup[lookup] += 1
            if verbose:
                print(f"{group}/{lookup}/{name}")
                print(f"  (status, stdout, has_stderr) Bash={expected!r} jsh={actual!r}")

    for group, count in counts.items():
        print(f"{group}: matched={count - failures[group]}/{count}")
    if by_lookup:
        print("differences by lookup:", " ".join(f"{key}={n}" for key, n in by_lookup.items()))
    total, different = sum(counts.values()), sum(failures.values())
    print(f"total={total} matched={total - different} differences={different}")
    return int(different != 0)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--jsh", type=Path, required=True)
    parser.add_argument("--bash", type=Path, default=Path("/bin/bash"))
    parser.add_argument(
        "--exec-compat", choices=("default", "5.2", "5.3"), default="default",
        help="set JSH_EXEC_COMPAT for Jsh only (default: leave it unset)",
    )
    parser.add_argument("--verbose", action="store_true", help="show each differing result")
    args = parser.parse_args()
    if not sys.platform.startswith("linux"):
        parser.error("this audit requires Linux shebang handling")
    try:
        with tempfile.TemporaryDirectory(prefix="jsh-exec-") as root:
            return check(
                Path(root).resolve(), args.bash.resolve(strict=True),
                args.jsh.resolve(strict=True), args.verbose, args.exec_compat,
            )
    except (OSError, subprocess.SubprocessError) as error:
        print(f"check failed: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
