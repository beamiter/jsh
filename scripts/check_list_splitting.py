#!/usr/bin/env python3
"""Compare list splitting in a local jsh with Bash (reference version 5.2).

Run from the repository root. Differences exit 1, execution errors exit 2.
"""

from __future__ import annotations

import argparse
from collections import Counter
from itertools import product
from pathlib import Path
import shlex
import subprocess
import sys
import tempfile


# Each matrix varies IFS, the elements of both lists, the expansion and its
# surrounding text. None means unset IFS, distinct from an empty IFS.
DIRECT = (
    (None, "", ":", " ", ": ", " :", "@", ","),
    (
        ("", ""), ("a", "", "c"), ("", "x"), ("a", ""), ("a", " ", "x"),
        ("a:", "x"), ("a", "::x"), (" ", ": b", ""), ("a:", "", " x", ""),
        ("x", "a", "b"), ("", " ", "x"), ("x", "ü", ""), ("", "", "b"),
        ("a:b", ":", " c"), ("", "a", "b", "", ""),
    ),
    (
        "$*", "$@", "${*}", "${@}", "${a[*]}", "${a[@]}", "${*:1}", "${@:1}",
        "${a[*]:0}", "${a[@]:0}", "${a[*]/x/y}", "${a[@]/x/y}",
    ),
    ("{0}", "p{0}q", "p{0}", "{0}q", '"{0}"', '"p{0}q"'),
)
COMBINED = (
    (":", " :", ": ", "", " ", None, ":,", " ,:", "\t,:", "*,", "@", ";"),
    (
        ("a", "", ":b"), ("", "a"), ("", ""), ("",), (), ("a:", "b:"),
        (":a", ":b"), (" ", ":", " "), ("a,", ",", "b"), ("a", ",", ""),
        ("x", "", ":", "z", " "), ("::", "  ", "c"), ("", " ", " "),
        ("", "  :", ":"), (" :", ": "), (" ", ": :", " "),
    ),
    (
        "$*", "$@", "${a[*]}", "${a[@]}", "${u:-$@}", "${u:-$*}",
        "${u:-${a[@]}}", "${u:-${a[*]}}",
    ),
    (
        "{0}{0}", '""{0}""', '""{0}', '{0}""', '"left "{0}/', "{0}X",
        '{0}"$@"', '"$@"{0}', "{0}$z", "${{z}}{0}", "p{0}w{0}q",
    ),
)

# Test each default operator directly and inside a selected default.
# The latter changes how Bash preserves null @ members for custom IFS.
DEFAULTS = (
    (" ", ":", ": ", " :", "", "*,"),
    ((), ("",), ("", ""), ("a",), ("a", "b"), (" ", "b")),
    tuple(
        "${" + ref + op + "q}"
        for ref, op in product(("@", "*", "a[@]", "a[*]"), ("+", ":+", "-", ":-"))
    ),
    (
        "{0}", '"{0}"', "p{0}q", '"p{0}q"', "{0}$x", "$x{0}", '"{0}"$x', '$x"{0}"',
        "${{u:-{0}}}", '"${{u:-{0}}}"', '${{u:-"{0}"}}', "p${{u:-{0}}}q",
        '"p${{u:-{0}}}q"', '${{u:-"{0}"}}$x', "${{u:-{0}}}$x", 'p${{u:-"{0}"}}q',
    ),
)


def run(shell: Path, script: str, work: Path) -> list[str]:
    result = subprocess.run(
        [shell, "--norc", "-c", script],
        cwd=work,
        env={"HOME": str(work), "TMPDIR": str(work), "PATH": "/usr/bin:/bin", "LC_ALL": "C.UTF-8"},
        stdin=subprocess.DEVNULL,
        capture_output=True,
        timeout=30,
    )
    if result.returncode or result.stderr:
        raise RuntimeError(f"{shell} exited {result.returncode}, stderr={result.stderr[:300]!r}")
    return result.stdout.decode("utf-8").splitlines()


def check(args: argparse.Namespace, work: Path) -> int:
    bash = args.bash.resolve(strict=True)
    jsh = args.jsh.resolve(strict=True)
    (version,) = run(bash, 'echo "$BASH_VERSION"', work)
    if not version:
        raise RuntimeError(f"{bash} did not report BASH_VERSION")
    print(f"Bash {version} ({bash}) vs {jsh} with LC_ALL=C.UTF-8")

    total = differences = 0
    matrices = [("direct", DIRECT), ("combined", COMBINED), ("defaults", DEFAULTS)]
    for name, (delimiters, lists, forms, contexts) in matrices:
        counts = Counter()
        checked = 0
        for ifs in delimiters:
            # One process per IFS. The count distinguishes no fields from one
            # empty field, which printf alone would render identically.
            lines = [
                "set -f; unset u z; x=' :k'",
                """report() { printf '%s' "$#"; printf '[%s]' "$@"; echo; }""",
                "unset IFS" if ifs is None else f"IFS={shlex.quote(ifs)}",
            ]
            cases = []
            for items in lists:
                lines.append(f'set -- {shlex.join(items)}; a=("$@")')
                for form, context in product(forms, contexts):
                    word = context.format(form)
                    lines.append(f"report {word}")
                    cases.append((items, form, word))
            script = "\n".join(lines)
            expected = run(bash, script, work)
            actual = run(jsh, script, work)
            if len(expected) != len(cases) or len(actual) != len(cases):
                raise RuntimeError(
                    f"{name} IFS={ifs!r} expected {len(cases)} lines, "
                    f"got Bash={len(expected)} jsh={len(actual)}"
                )
            checked += len(cases)
            for (items, form, word), left, right in zip(cases, expected, actual):
                if left == right:
                    continue
                counts[form] += 1
                if args.all or counts[form] == 1:
                    print(
                        f"  IFS={ifs!r} args={items!r} word={word!r} "
                        f"Bash={left!r} jsh={right!r}"
                    )
        total += checked
        differences += sum(counts.values())
        print(f"{name} checked={checked} differences={sum(counts.values())}")
        for form, count in counts.items():
            print(f"  {form} differences={count}")

    print(f"total={total} matched={total - differences} differences={differences}")
    return int(differences != 0)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--jsh", type=Path, default=Path("target/release/jsh"))
    parser.add_argument("--bash", type=Path, default=Path("/bin/bash"))
    parser.add_argument("--all", action="store_true", help="print every difference instead of samples")
    args = parser.parse_args()
    try:
        with tempfile.TemporaryDirectory(prefix="jsh-list-check-") as root:
            return check(args, Path(root))
    except (OSError, ValueError, RuntimeError, subprocess.TimeoutExpired) as error:
        print(f"check failed: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
