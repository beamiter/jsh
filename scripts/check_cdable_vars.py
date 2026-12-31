#!/usr/bin/env python3
"""Compare Bash directory variable fallback, cd options and directory stacks."""

import argparse
from itertools import product
from pathlib import Path
import re
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]


def cases():
    modes = ("set +o posix", "set -o posix", "set -P")
    searches = ("unset CDPATH", "CDPATH=search", "CDPATH=:search")
    operands = (
        "PROJECT", "plain", "file", "missing", "EMPTY", "BAD", "INDIRECT", "SPACE",
        "REF", "ARR", "'ARR[0]'", "PARENT", "ONLY", "./PROJECT", "PROJECT/",
    )
    for mode, path, flag, target in product(modes, searches, ("", "-L", "-P"), operands):
        yield (), f"shopt -s cdable_vars; {mode}; {path}; cd {flag} {target}"
    commands = (
        "cd PROJECT", "builtin cd PROJECT", "command cd PROJECT", "cd -- PROJECT",
        "PROJECT='with space' cd PROJECT", "f() { local PROJECT=plain; cd PROJECT; }; f",
        "PROJECT=$PWD/link; cd PROJECT", "PROJECT=missing; cd PROJECT",
        "cd PROJECT && cd -", "HOME=PROJECT; cd", "OLDPWD=PROJECT; cd -",
        "pushd PROJECT", "pushd -n PROJECT; popd", "pushd -n PROJECT; PROJECT=plain; pushd",
        "pushd -n BAD; popd", "pushd -n PROJECT; pushd +1", "pushd BAD",
        "shopt -u cdable_vars; cd PROJECT", "shopt -s cdable_vars; cd PROJECT",
    )
    for options, command in product(
        ((), ("-O", "cdable_vars"), ("-O", "cdable_vars", "+O", "cdable_vars"),
         ("+O", "cdable_vars", "-O", "cdable_vars")),
        commands,
    ):
        yield options, command


def run(shell, root, options, command):
    setup = """OLDPWD=keep; PROJECT=link; plain=link; file=link; EMPTY=; BAD=file
INDIRECT=PROJECT; SPACE='with space'; declare -n REF=PROJECT
ARR=(link plain); PARENT=link/..; ONLY=other"""
    # Record cd's own status before any subsequent command overwrites it.
    # Check both paths before displaying the logical stack. Under set -P
    # Bash's dirs also changes its internal working directory cache.
    script = setup + '\n' + command + '\necho "$?:$PWD:$OLDPWD"; pwd; pwd -L; pwd -P; set +P; dirs -l'
    output = subprocess.run(
        [shell, "--norc", *options, "-c", script],
        cwd=root, stdin=subprocess.DEVNULL,
        env={"PATH": "/usr/bin:/bin", "HOME": str(root), "LC_ALL": "C.UTF-8"},
        capture_output=True, timeout=5,
    )
    # Strip only the shell / source line prefix, preserving command, operand and error.
    errors = tuple(re.sub(rb"^[^:]+: (?:line [0-9]+: )?", b"", line)
                   for line in output.stderr.splitlines())
    return output.returncode, output.stdout, errors


def check(root, bash, jsh):
    for name in ("real/sub", "with space", "plain", "search/plain", "search/other"):
        (root / name).mkdir(parents=True)
    (root / "link").symlink_to("real/sub")
    (root / "file").touch()
    differences = 0
    for total, (opts, command) in enumerate(cases(), 1):
        expected, actual = (run(shell, root, opts, command) for shell in (bash, jsh))
        if expected != actual or expected[0] != 0:
            if differences < 6:
                print(f"{opts!r} {command!r}\nbash={expected!r}\njsh={actual!r}")
            differences += 1
    print(f"total={total} matched={total - differences} differences={differences}")
    return int(differences != 0)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bash", type=Path, default=Path("/bin/bash"))
    parser.add_argument("--jsh", type=Path, default=ROOT / "target/release/jsh")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="jsh-cdable-") as tmp:
        raise SystemExit(check(Path(tmp).resolve(), args.bash.resolve(), args.jsh.resolve()))
