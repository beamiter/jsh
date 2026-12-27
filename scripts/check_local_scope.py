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

    # The diagnostic and status on a failed write depend on the builtin
    # and on whether this is a listing or a query for a specific name.
    for query in (
        "local", "local -p", "local -p x", "local -F f", "declare", "declare -p",
        "declare -p x", "typeset -p x", "declare -F", "declare -f f", "declare -x",
        "export", "export -p", "export -f", "readonly", "readonly -p", "readonly -f",
    ):
        for redirect in ("1>&-", ">/dev/full 2>&1") if Path("/dev/full").exists() else ("1>&-",):
            yield (f"f() {{ local x=inside; {query} {redirect}; echo status=$?; }}; "
                   "export -f f; readonly -f f; f")

    # Diagnostics must not panic when stdout and stderr share a full file.
    if Path("/dev/full").exists():
        for command in ("readonly x=new", "export -p x=new", "unset x", "declare -p missing"):
            yield f"readonly x=old; {command} >/dev/full 2>&1; echo status=$?; declare -p x"

    for query in ("export -n", "export -np", "declare -rx", "declare -ir", "declare -arx"):
        yield ("probe_a=a; export probe_b=b; readonly probe_c=c; declare -i probe_d=4; "
               "declare -ar probe_e=(e); declare -a probe_f=(f); "
               f"{query} | grep '^declare -[^ ]* probe_'")

    # A circular reference has no target to mark. A failed assignment
    # through the same reference must still produce a nonzero status.
    for action in ("export -p x", "readonly -p x", "export x=value", "readonly x=value"):
        yield f"declare -n x=y; declare -n y=x; {action}; echo status=$?; declare -p x y"
    yield "declare -n x; export -n x=x; echo status=$?; declare -p x"
    for command in ("export", "readonly", "export -p", "readonly -p"):
        yield ("declare -i x=3; trap 'declare -p x y 2>/dev/null' EXIT; "
               f"{command} 'x=1/0' y=after; echo continued")

    # A typed readonly assignment has a global declaration step followed
    # by a separate attribute update in the visible scope. A scalar writes
    # index zero, whereas a quoted compound replaces the declared array.
    for outer, local, command, operand in product(
        ("unset x", "x=outer", "declare -a x", "declare -A x=([k]=v)",
         "declare -n x=y; y=(a b)"),
        ("local x=inner", "local -a x=(left right)", "local -n x", "local -n x=z"),
        ("readonly -a", "readonly -A"),
        ("x=val", "x+=tail", "'x=(foo bar)'"),
    ):
        yield (f"{outer}; f() {{ {local}; {command} {operand}; echo status=$?; "
               "declare -p x y z 2>/dev/null; }; f; declare -p x y z 2>/dev/null; :")

    for command, value in product(("readonly -a", "readonly -A"), ("1/0", "bad name")):
        yield ("declare -i x=3; trap 'declare -p x y 2>/dev/null' EXIT; "
               f"{command} 'x={value}' y=after; echo continued")

    for index, operand in product(("i++", "-1", "-4", "@", "1/0"), ("x=val", "'x=(a b)'")):
        yield (f"i=0; declare -n x='y[{index}]'; y=(one two); readonly -a {operand}; "
               "echo status=$? index=$i; declare -p x y")

    for reference, action, operator in product(
        ("declare -n x", "declare -n x=y; declare -n y", "declare -n x=y; declare -n y=x"),
        ("export", "export -n", "readonly", "readonly -a", "readonly -A"),
        ("=", "+="),
    ):
        yield (f"{reference}; {action} x{operator}(a b); echo status=$?; "
               "declare -p x y 2>/dev/null; :")

    # Indirect writes cannot turn a bare nameref into a new reference.
    for chain, command, operand in product(
        ("declare -n x=y", "declare -n x=z; declare -n z=y"),
        ("export", "export -n", "readonly", "readonly -p", "export -p"),
        ("x=val", "x+=val", "x=", "x=x", "x=1", "x=y[i++]", "'x=bad name'"),
    ):
        yield (f"i=0; {chain}; declare -n y; {command} {operand}; echo status=$? i=$i; "
               "declare -p x y z val 2>/dev/null; :")

    # Unlike declare -p, export -p and readonly -p still act on operands.
    for binding, command, operand in product(
        (
            ":", "local x=old", "local -x x=old", "local -r x=old", "local -rx x=old",
            "local -a x=(a b)", "local -n x=y", "local -n x='y[i++]'; y=(a b)",
        ),
        ("export", "export -p", "export -n", "export -np", "readonly", "readonly -p"),
        ("x", "x=new", "x+=more", "'x=(one two)'", "x[i++]=new"),
    ):
        yield (f"f() {{ local i=0; {binding}; {command} {operand}; echo status=$? index=$i; "
               "declare -p x y 2>/dev/null; :; }; f")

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
