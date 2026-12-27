#!/usr/bin/env python3
"""Compare variable attributes, assignment outcomes and scope with Bash 5.2/5.3.

Exercise direct assignments and command prefixes across types and scopes.
Diagnostics differ by shell. Compare stdout, the status of the builtin
and the status of its subshell, including when arithmetic aborts the line.
"""

import argparse
from itertools import product
from pathlib import Path
import subprocess
import sys
import tempfile


ROOT = Path(__file__).resolve().parents[1]


def prefix_cases():
    # Keep the original cases first. A second matrix varies the initial
    # binding and covers unexporting without an assignment as well.
    yield from product(
        ("declare -x x=old", "declare -rx x=old", "declare -n x=y;readonly y=test", "declare -n x"),
        ("export -n x=val", "readonly -p x", "export x", "readonly x", "export -np x", "export x+=val"),
    )
    yield from product(
        (
            ":", "x=old", "declare -x x=old", "declare -i x=5", "declare -u x=b",
            "declare -a x=(old two)", "declare -A x=([0]=old [1]=next)", "declare -n x",
            "declare -n x=y; y=old", "declare -n y=x; x=old",
        ),
        (
            "export x", "export x=b", "export x+=b", "export -n x", "export -n x=b",
            "export -n x+=b", "readonly x", "readonly x=b", "readonly x+=b",
        ),
    )


def programs():
    # Probe an element reference separately from a direct subscript. The
    # counter makes a missing or repeated evaluation observable.
    for binding, command, operand in product(
        (
            ":", "x=old", "declare -n x=y", "declare -n x",
            "declare -n x=y;declare -n y=z", "declare -n x=y;declare -n y",
            "declare -n x=y;readonly y=v", "declare -n x=y;declare -a y=(v two)",
            "declare -n x='y[i++]';declare -a y=(v two)",
            "declare -n x=y;declare -A y=([key]=v)",
            "declare -n x='y[key]';declare -A y=([key]=v)",
            "declare -i x=3", "declare -l x=MIX", "declare -ra x=(one two)",
            "declare -a x", "declare -A x=([key]=one)", "declare -ar x",
            "declare -x x=old", "readonly x=old", "declare -rn x=y",
            "declare -n x=y;declare -n y=x",
        ),
        ("export", "export -n", "readonly", "readonly -a", "readonly -A", "readonly -p", "export -p"),
        (
            "x", "x=val", "x+=val", "x=", "x=x", "x=1", "x=y[i++]", "'x=bad name'",
            "x=(a b)", "x+=(a b)", "x[0]=new", "x[i++]=new", "'x=(a b)'",
        ),
    ):
        yield (f"i=0; {binding}; {command} {operand}; echo status=$? i=$i; "
               "declare -p x y z; :")

    for binding, command in dict.fromkeys(prefix_cases()):
        yield f"a=2;{binding}; x=temp {command}; echo status=$?; declare -p x y; :"

    # Top-level declare promotes exported or readonly temporary bindings.
    # A function takes a fresh local copy, even over a prior typed local.
    options = (
        "-x x", "-r x", "-x x=b", "-x x+=b", "-r x=b", "-gx x",
        "-rx x", "-u x", "-xu x", "+x x", "-x x=b x+=c",
    )
    for binding, option in product(
        ("x=old", "declare -n x=y; y=hello", "declare -n x", "declare -i x=5",
         "declare -a x=(o p)", "declare -u x=abc"), options,
    ):
        yield (f"{binding}; x=temp declare {option}; echo status=$?; "
               "declare -p x y temp b; :")
    for binding, command in product(
        (":", "local x=loc", "local -i x=7"),
        [f"declare {option}" for option in options]
        + ["local -r x", "local -x x", "local -x x+=b", "local x", "local x+=b"],
    ):
        yield (f"x=old; f() {{ {binding}; x=temp {command}; echo status=$?; "
               "declare -p x; }; f; declare -p x")

    for binding, command in product(
        ("x=old", "declare -i x=10", "declare -a x=(hey ho)", "declare -u x=old",
         "declare -n x=y; y=old", "declare -n x"),
        ("readonly x x", "readonly x=b x", "readonly x x+=b", "export x x",
         "export x=b x", "readonly -a x", "readonly -a x=b", "declare -rx x x",
         "declare -xl x=b", "declare -xi x=10", "declare -r x x", "declare -rx x=b x"),
    ):
        yield (f"{binding}; x=temp {command}; echo status=$?; "
               "declare -p x y temp; :")
    for value in ("bad name", "x", "a[i++]"):
        yield (f"i=0; declare -n x; x='{value}' declare -rx x; echo status=$? i=$i; "
               "declare -p x a 'bad name'; :")


def check(work: Path, bash: Path, jsh: Path) -> int:
    env = {"HOME": str(work), "PATH": "/usr/bin:/bin", "LC_ALL": "C"}

    def run(shell, code):
        child = subprocess.run(
            [shell, "--norc", "-c", code], cwd=work, env=env,
            stdin=subprocess.DEVNULL, capture_output=True, timeout=30,
        )
        if child.returncode or child.stderr:
            raise ValueError(f"{shell} failed with status {child.returncode}: {child.stderr[:300]!r}")
        return child.stdout

    version = run(bash, 'echo "$BASH_VERSION"').decode().strip()
    if not version.startswith(("5.2.", "5.3.")):
        raise ValueError("expected a Bash 5.2 or 5.3 reference")
    if version.startswith("5.2."):
        env["JSH_EXEC_COMPAT"] = "5.2"

    # One subshell per case isolates readonly names and arithmetic errors.
    # Batch launches so the full comparison is inexpensive to repeat.
    cases = list(programs())
    differences = 0
    for start in range(0, len(cases), 100):
        batch = cases[start:start + 100]
        script = "\n".join(
            f"( {code} ) 2>/dev/null; echo subshell=$?; echo '---'" for code in batch
        )
        expected = run(bash, script).split(b"---\n")
        actual = run(jsh, script).split(b"---\n")
        for output in (expected, actual):
            if len(output) != len(batch) + 1 or output[-1]:
                raise ValueError(f"incomplete results for cases starting at {start}")
        for code, reference, candidate in zip(batch, expected, actual):
            if reference != candidate:
                differences += 1
                if differences <= 10:
                    print(f"{code!r}\n  Bash {reference!r}\n  Jsh  {candidate!r}", file=sys.stderr)
    total = len(cases)
    print(f"Bash {version} total={total} matched={total - differences} differences={differences}")
    return int(differences != 0)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--jsh", type=Path, default=ROOT / "target/release/jsh")
    parser.add_argument("--bash", type=Path, default=Path("/bin/bash"))
    args = parser.parse_args()
    try:
        with tempfile.TemporaryDirectory(prefix="jsh-attributes-") as work:
            return check(Path(work), args.bash.resolve(strict=True), args.jsh.resolve(strict=True))
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    sys.exit(main())
