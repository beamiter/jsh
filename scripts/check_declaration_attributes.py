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
    yield from extended_prefix_cases()
    yield from local_reference_cases()
    yield from reference_return_cases()


def extended_prefix_cases():
    """Check repeated operands, temporary bindings, local scope and child exports."""
    attributes = (
        "-u x=before", "-i x=2", "-n x=y; y=old", "-n x=y; export y=old",
        "-n x", "-A x=([0]=old)", "-a x=(old more)",
    )
    global_bindings = ("x=old", "export x=old", "readonly x=old") + tuple(
        f"declare {spec}" for spec in attributes
    )
    local_bindings = ("local x=old", "local -x x=old", "local -r x=old") + tuple(
        f"local {spec}" for spec in attributes
    )
    prefixes = ("x=temp", "x=temp y=side")
    operands = (
        "x x", "x x=b", "x=a x=b", "x+=a x+=b", "x=x", "x=i++", "x=y",
        "x y", "y x", "x y=b", "x=1 y=2", "x=1 y=2 x+=3",
        "bad-key x", "x bad-key", "x bad-key y",
    )
    declaration_operands = ("x", "x=b", "x+=c") + operands
    inspect = "echo status=$? i=$i; declare -p x y z"

    for binding, prefix, command, args in product(
        global_bindings, prefixes + ("y=side x=temp", "x=a x=b"),
        ("export", "export -n", "readonly"), operands,
    ):
        yield f"i=0; {binding}; {prefix} {command} {args}; {inspect}; :"

    for binding, prefix, command, args in product(
        global_bindings, prefixes, ("declare -x", "typeset -r", "declare -xr", "declare -ux"),
        declaration_operands,
    ):
        yield f"i=0; {binding}; {prefix} {command} {args}; {inspect}; :"

    # Inspect both the local binding and the caller after the function returns.
    for binding, prefix, command, args in product(
        local_bindings, prefixes, ("local", "declare -x", "local -r", "export", "readonly"),
        declaration_operands,
    ):
        yield (f"i=0; x=outer; f() {{ {binding}; {prefix} {command} {args}; "
               f"{inspect}; }}; f; declare -p x y z; :")

    # An unset variable and an exported empty string differ in the child.
    for binding, prefix, command in product(
        (
            "x=old; export side=orig", "export x=old; export y=yes", "declare -n x=y; y=old",
            "declare -n x=y; export y=old", "declare -i x=2", 'declare -n x="y[0]"; y=(a b)',
            "x=(a b)", "declare -n x",
        ),
        ("x=temp side=hidden", "x=1 y=2", "x=temp y=two side=hidden"),
        (
            "export x", "readonly x", "declare -x x", "declare -rx x", "export -n x",
            "export -n x=b", "export x=updated", "export y", "readonly y", "declare -x y",
            "declare -x x+=tail", "declare -r x y", "readonly x y", "export x y",
            "export x side", "export invalid-key x", "declare -x x x+=tail",
            "readonly -a x=value", "readonly -A x=value",
        ),
    ):
        yield (f"{binding}; {prefix} {command}; echo status=$?; declare -p x y side; "
               """/bin/sh -c 'echo "child=${x-unset}:${y-unset}:${side-unset}"'; :""")


def local_reference_cases():
    """Exercise prefix merging across local and global targets at function return."""
    for target, prefix, command, args in product(
        (
            "y=old", "export y=old", "local y=old", "local -x y=old", ":",
            "declare -gi y=4", "declare -gA y=([0]=old [1]=more)", "declare -ga y=(old more)",
            "local -i y=5", "local -a y=(old more)", "local -A y=([0]=old [1]=more)",
            "local -u y=old",
        ),
        ("x=temp", "x=temp y=side", "y=side", "y=side x=temp"),
        ("export", "export -n", "readonly"),
        (
            "x", "x=b", "x+=c", "x x", "x x=b", "x=a x=b", "x+=a x+=b", "x=x", "x=i++",
            "x=y", "x y", "y x", "x y=b", "x=1 y=2", "x=1 y=2 x+=3", "bad-key x",
            "x bad-key", "x bad-key y", "x=b y", "x=b y=more", "x=b y+=more",
            "y x=b", "y=more x=b", "y+=more x=b", "x=17", "x+=1",
        ),
    ):
        yield (f"i=0; x=outer; f() {{ local -n x=y; {target}; {prefix} {command} {args}; "
               "echo status=$? i=$i; declare -p x y z; }; f; declare -p x y z; :")

    # An initially empty local reference can acquire a target during
    # the command, including a second name with a temporary binding.
    for outer, prefix, command, args in product(
        (
            ":", "x=old", "declare -u x=old", "declare -n x=y; y=old", "readonly y=old",
            "declare -n y=z", "declare -ra y=(v)", "declare -i y=3", "declare -i x=3",
        ),
        ("x=temp", "x=temp y=side"),
        ("export", "readonly", "export -n"),
        (
            "x=x", "x=y", "x=y x=b", "x x=b", "x=y x", "x=y x+=tail", "x x", "x+=y",
            "x=a x=b", "x+=a x+=b", "x=y y=final", "x=a[i++]", "x=1", "x=x x", "x=a x=y",
        ),
    ):
        yield (f"i=0; {outer}; f() {{ local -n x; {prefix} {command} {args}; "
               "echo st=$? i=$i; declare -p x y z a b temp; }; f; declare -p x y z a b temp; :")


def reference_return_cases():
    """Follow chains to the final prefix and observe each scope after conversion."""
    for first, second, prefix, command in product(
        ("local -n x=ref", "declare -gn x=ref"),
        ("local -n ref=y", "declare -gn ref=y"),
        ("x=temp", "ref=temp", "y=temp"),
        ("export x", "export x=v", "export -n x=v", "readonly x", "readonly x+=v"),
    ):
        yield (f"y=old; f() {{ {first}; {second}; {prefix} {command}; echo status=$?; "
               "declare -p x ref y; }; f; declare -p x ref y; :")

    # The temporary environment is gone before the integer conversion.
    # An invalid expression may fail only on return to a typed caller.
    for outer, local, prefix, command in product(
        ("y=outer", "declare -i y=4"), (":", "local -i y=3"),
        ("x=y+1", "x=i++", "x=i++ i=7", "x=1/0"),
        ("export x", "readonly x=5"),
    ):
        yield (f"{outer}; i=3; f() {{ local -n x=y; {local}; {prefix} {command}; "
               "echo inside=$? i=$i; declare -p y; }; f; echo outer=$? i=$i; declare -p y; :")

    for before, inner, after in product(
        (":", "local y=before", "local -u y=before"),
        ("local y", "local -I y", "local -x y"),
        ("y=new", "unset y"),
    ):
        yield (f"y=outer; child() {{ {inner}; declare -p y; {after}; }}; "
               f"f() {{ local -n x=y; {before}; x=tmp export x; child; "
               "local -p y; echo status=$?; declare -p y; }; f; declare -p y; :")

    # A prefixed local declaration can hide a previous local of the
    # same name. An unset in a callee can reveal that older binding.
    for before, layer, action in product(
        ("local y=first", "local -u y=first", "local -a y=(one two)",
         "local -n x=y; x=first export x", "local -n x=y; local -u y=old; x=first export x"),
        ("y=second local y", "y=second local y; y=third local y",
         "y=second declare y=a y=b", "y=second local -r y"),
        ("inner", "inner; inner", "unset y", "unset y; inner", "y=changed",
         "shopt -s localvar_unset; inner"),
    ):
        yield ("y=outer; inner() { unset y; echo unset=$?; declare -p y; }; "
               f"f() {{ {before}; {layer}; {action}; echo status=$?; declare -p y; }}; "
               "f; declare -p y; :")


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
    cases = list(dict.fromkeys(programs()))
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
