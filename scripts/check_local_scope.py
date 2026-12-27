#!/usr/bin/env python3
"""Compare local declarations, namerefs and unset with Bash 5.2 or 5.3."""

import argparse
from itertools import product
from pathlib import Path
import subprocess
import sys
import tempfile


ROOT = Path(__file__).resolve().parents[1]


def programs():
    # A named query must not expose callers or silently capture set options.
    # A full listing reads the function's own scope even under a new prefix.
    for caller, snapshot, query in product(
        (":", "local -", "local -x outer=caller", "local - outer=caller"),
        (":", "local -", "local -- -"),
        (
            "local", "local -p", "local -pi", "local -x", "local -F",
            "local -p outer", "local -p x missing x", "local -p un ref a x",
            "local -p -", "local -p -- -", "declare -p -", "local -p - x",
            "local +p outer", "x=prefix local -p x", "x=prefix local -p",
            "local -p prefix",
        ),
    ):
        yield ("outer=global; "
               f"parent() {{ {caller}; prefix=temp child; }}; "
               "child() { local x=inside un; local -n ref=outer; local -a a=(one two); "
               f"{snapshot}; {query}; echo status=$?; set -f; }}; parent; "
               'case $- in *f*) echo globoff;; *) echo globon;; esac')

    for query in ("local", "local -p", "local -p x"):
        for redirect in ("1>&-", ">/dev/full 2>&1") if Path("/dev/full").exists() else ("1>&-",):
            yield f"f() {{ local x=inside; {query} {redirect}; echo status=$?; }}; f"

    # Both switches default to off. Cross them to check that one never
    # changes the other and that the default still reveals a caller's parent.
    for inherit, unset in product(("", "localvar_inherit"), ("", "localvar_unset")):
        setup = f"shopt -s {inherit} {unset}; " if inherit or unset else ""
        for outer, declaration in product(
            (
                "declare -n x=y; y=value", "declare -n x=missing",
                "declare -n x='y[2]'; y[2]=value", "declare -i x=42",
                "declare -a x=(a b)", "declare -A x=([k]=v)",
                "declare -u x=name", "declare -ix x=24", "readonly x=42",
            ),
            (
                "local x", "local -I x", "local +I x", "local x+=1", "local x=3",
                "declare x", "local -a x", "local -A x", "local -n x", "local -n x=dest",
            ),
        ):
            yield (setup + f"{outer}; f() {{ {declaration}; echo status=$?; "
                   'declare -p x y 2>/dev/null; echo "value=${x-unset}"; }; f; '
                   'echo "global=${x-unset}"')

        for caller, command in product(
            (
                "local x=local", "local -ir x=42", "local -r x=local", "local -ix x=42",
                "local -A x=([k]=v)", "local -a x=(abc)", "local -n x=y; y=5",
            ),
            (
                "local x", "local -I x", "local x=3", "declare x", "unset x",
                "unset -n x", "unset x; x=3", "unset 'x[0]'", "unset 'x[1]'",
                "unset 'x[-1]'", "unset 'x[@]'", "unset 'x[*]'",
            ),
        ):
            yield (setup + f"x=global; f() {{ {caller}; g; "
                   'echo "caller=${x-unset}"; }; '
                   f"g() {{ {command}; echo status=$?; declare -p x 2>/dev/null; "
                   'echo "callee=${x-unset}"; }; f; echo "global=${x-unset}"')

        for declaration, operand in product(
            (
                "declare x", "declare -i x", "declare -a x", "declare -A x",
                "declare -x x=0", "declare -n x=y; y=(foo bar)",
            ),
            (
                "'x[0]'", "'x[1]'", "'x[-1]'", "'x[@]'", "'x[*]'",
                "-n x", "-n 'x[0]'", "-vn 'x[1]'",
            ),
        ):
            yield (setup + f"{declaration}; unset {operand}; echo status=$?; "
                   "declare -p x y 2>/dev/null; :")

        # A scalar converted by a declaration and one converted by a
        # plain assignment can have different initial element zero values.
        for binding, command in product(
            ("local x=old", "local x", "local x=(one two)"),
            ("local x+=(new)", "local -a x", "local x[i++]=new", "x+=(new)"),
        ):
            yield (setup + f"x=global; f() {{ local i=2; {binding}; {command}; "
                   'echo "$?:$i"; declare -p x; }; x=prefix f; declare -p x')

        # Compare implicit and explicit element writes with whole-array
        # appends. A side effect in the subscript must run exactly once.
        for binding, command in product(
            ("local x=old", "local -u x=word", "local x=(one two)"),
            ("x=abc", "x+=abc", "x[0]+=abc", "x[i++]=abc", "x+=(abc)"),
        ):
            yield (setup + f"x=(first second); f() {{ local i=2; {binding}; "
                   f"declare -gx {command}; "
                   'echo "$?:$i"; declare -p x; }; f; declare -p x')

        # A prefix binding, an exported local and a plain local have
        # different lifetimes. Observe both the shell and a child process.
        for binding, command in product(
            ("local x=local", "local -x x=local", "local x", ":"),
            ("unset x", "unset x; x=changed"),
        ):
            yield (setup + "export x=outer; "
                   f"f() {{ {binding}; g; observe; }}; g() {{ h; observe; }}; "
                   f"h() {{ {command}; observe; }}; "
                   """observe() { echo "shell=${x-unset}"; /bin/sh -c 'echo "child=${x-unset}"'; }; """
                   "x=prefix f; observe")


def check(work: Path, bash: Path, jsh: Path) -> int:
    env = {"HOME": str(work), "PATH": "/bin:/usr/bin", "LC_ALL": "C"}

    def run(shell: Path, code: str) -> tuple[int, bytes, bool]:
        child = subprocess.run(
            [shell, "--norc", "-c", code], cwd=work, stdin=subprocess.DEVNULL,
            env=env, capture_output=True, timeout=5,
        )
        # Diagnostics name the shell and may include a source line number.
        return child.returncode, child.stdout, bool(child.stderr)

    version = run(bash, 'echo "$BASH_VERSION"')[1].decode().strip()
    if not version.startswith(("5.2.", "5.3.")):
        raise ValueError("expected a Bash 5.2 or 5.3 reference")
    # Named local -p - reports the snapshot as 'declare -- -' in 5.2.
    if version.startswith("5.2."):
        env["JSH_EXEC_COMPAT"] = "5.2"
    total = differences = 0
    for code in programs():
        total += 1
        expected = run(bash, code)
        actual = run(jsh, code)
        if expected != actual or expected[0] < 0:
            differences += 1
            if differences <= 10:
                print(f"{code!r}\n  Bash {expected!r}\n  Jsh  {actual!r}", file=sys.stderr)
    print(f"Bash {version} total={total} matched={total - differences} differences={differences}")
    return int(differences != 0)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--jsh", type=Path, default=ROOT / "target/release/jsh")
    parser.add_argument("--bash", type=Path, default=Path("/bin/bash"))
    args = parser.parse_args()
    try:
        with tempfile.TemporaryDirectory(prefix="jsh-local-") as directory:
            return check(Path(directory), args.bash.resolve(strict=True), args.jsh.resolve(strict=True))
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    sys.exit(main())
