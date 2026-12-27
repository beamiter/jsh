#!/usr/bin/env python3
"""Check shortest/longest trims and replacements against a local Bash 5.2 or 5.3."""

import argparse
from itertools import product
from pathlib import Path
import shlex
import subprocess
import tempfile


# Exhaust short overlapping runs, then exercise escaped stars, Unicode,
# path separators and embedded newlines. Empty fields are significant.
VALUES = [
    "".join(chars) for length in range(6) for chars in product("ab", repeat=length)
] + [
    "雪", "👨‍👩‍👧", "雪.a.雪", "AbBa", ".a.b.b.a.", "a/b/雪.txt",
    "a*b*c", "a*雪", "axx雪", "xyxxyxyx", "a.b.cc.dd", "a a", "a\nb", "a*b*",
]
PATTERNS = [
    "".join(chars) for length in range(1, 6)
    for chars in product("ab*", repeat=length) if "*" in chars
] + [
    "*雪", "雪*", "*.*", "*/*", "*.", ".*", "*.*.", "*.*.*", "*👧", r"\**",
    r"*\*", r"*\**", r"a\**", "a*b*c", "x*xyx*yx", "a*雪", "* *", "*\n*",
    r"*?\*", r"*[ab]\*", "a*[[:alpha:]]", "*A*", "雪*雪",
]
OPERATORS = ("#$p", "##$p", "%$p", "%%$p", "/$p/<&>", "//$p/<&>", "/#$p/<&>", "/%$p/<&>")


def run(shell: Path, work: Path, script: str) -> bytes:
    result = subprocess.run(
        [shell, "--norc", "-c", script], cwd=work, capture_output=True,
        stdin=subprocess.DEVNULL, timeout=60,
        env={"PATH": "/usr/bin:/bin", "HOME": str(work), "LC_ALL": "C.UTF-8"},
    )
    if result.returncode or result.stderr:
        raise RuntimeError(f"{shell} exited {result.returncode}, stderr={result.stderr[:300]!r}")
    return result.stdout


def check(bash: Path, jsh: Path, work: Path) -> int:
    version = run(bash, work, 'echo "$BASH_VERSION"').decode().strip()
    if not version.startswith(("5.2.", "5.3.")):
        raise ValueError("expected a Bash 5.2 or 5.3 reference")
    words = " ".join('"${v' + op + '}"' for op in OPERATORS)
    script = (
        f"for p in {shlex.join(PATTERNS)}; do for v in {shlex.join(VALUES)}; do "
        + r"printf '%s\0' " + words + "; done; done"
    )
    count = len(PATTERNS) * len(VALUES) * len(OPERATORS)
    total = differences = 0
    for setup in ("", "shopt -s extglob", "shopt -s nocasematch"):
        # NUL framing preserves both empty values and embedded line breaks.
        expected, actual = (
            run(shell, work, setup + "\n" + script).split(b"\0") for shell in (bash, jsh)
        )
        if any(len(out) != count + 1 or out[-1] for out in (expected, actual)):
            raise RuntimeError(f"expected {count} NUL-terminated fields per shell")
        total += count
        if actual == expected:
            continue
        for case, left, right in zip(product(PATTERNS, VALUES, OPERATORS), expected, actual):
            if left != right:
                differences += 1
                if differences <= 10:
                    print(f"{setup!r} {case!r} Bash={left!r} jsh={right!r}")
    print(f"Bash {version} total={total} matched={total - differences} differences={differences}")
    return int(bool(differences))


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bash", type=Path, default=Path("/bin/bash"))
    parser.add_argument("--jsh", type=Path, default=Path("target/release/jsh"))
    args = parser.parse_args()
    try:
        with tempfile.TemporaryDirectory(prefix="jsh-patterns-") as directory:
            return check(args.bash.resolve(strict=True), args.jsh.resolve(strict=True), Path(directory))
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    raise SystemExit(main())
