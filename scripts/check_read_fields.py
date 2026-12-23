#!/usr/bin/env python3
"""Compare read status, field boundaries and values with Bash 5.2."""

import argparse
from itertools import product
from pathlib import Path
import random
import shlex
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
SEPARATORS = ("", " ", " \t", ":", ",", " :\t", ":,", " ,:", ",\t:", " ,\t:")
TARGETS = ("", "v", "a b", "a b c", "-a items")


def records() -> list[str]:
    lines = [
        "", " ", "\t", "  ", "雪", "::", ":", ": ", " :", " , ", " ::", ": : ",
        " : : x  :  ", "x : y  :  z  ", "x :y:\t", r"\ ", r"x\ ", r"  x\ ", r"\ :a",
        r"\雪 x ", r"a雪b\雪c雪", "  \t\t :  :   ",
    ]
    # Each token keeps a physical line intact and leaves | free for framing.
    tokens = (" ", "\t", ":", "雪", "x", "α", "a", ",", r"\ ", r"\:", r"\雪", r"\x", r"\\")
    rng = random.Random(421)
    lines.extend("".join(rng.choices(tokens, k=rng.randint(0, 16))) for _ in range(500))
    return lines


def check(args: argparse.Namespace, work: Path) -> int:
    lines = records()
    payload = ("\n".join(lines) + "\n").encode()
    path = work / "records"
    path.write_bytes(payload)
    env = {"HOME": str(work), "TMPDIR": str(work), "PATH": "/usr/bin:/bin", "LC_ALL": "C.UTF-8"}

    def run(shell: Path, script: str) -> list[str]:
        with path.open("rb") as source:
            proc = subprocess.run(
                [shell, "--norc", "-c", script],
                cwd=work, env=env, capture_output=True, timeout=30,
                stdin=None if args.pipe else source, input=payload if args.pipe else None,
            )
        output = proc.stdout.decode().splitlines()
        if proc.returncode or proc.stderr or len(output) != len(lines):
            raise RuntimeError(
                f"{shell} status={proc.returncode} lines={len(output)} "
                f"stderr={proc.stderr[:300]!r} script={script!r}"
            )
        return output

    bash = args.bash.resolve(strict=True)
    jsh = args.jsh.resolve(strict=True)
    total = differences = 0
    for ifs, raw, targets in product(SEPARATORS, ("", "-r"), TARGETS):
        # Array length distinguishes an empty array from one empty element.
        values = '"${#items[@]}" "${items[@]}"' if targets == "-a items" else " ".join(
            f'"${name}"' for name in (targets.split() or ["REPLY"])
        )
        script = (
            f"for ((i=0;i<{len(lines)};i++)); do IFS={shlex.quote(ifs)} read {raw} {targets}; "
            f"""printf '%s|' "$?" {values}; echo; done"""
        )
        expected = run(bash, script)
        actual = run(jsh, script)
        for line, left, right in zip(lines, expected, actual):
            total += 1
            if left != right:
                if differences < 10:
                    print(f"IFS={ifs!r} read {raw} {targets} input={line!r} Bash={left!r} jsh={right!r}")
                differences += 1
    print(f"total={total} matched={total - differences} differences={differences}")
    return int(differences != 0)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--jsh", type=Path, default=ROOT / "target/release/jsh")
    parser.add_argument("--bash", type=Path, default=Path("/bin/bash"))
    parser.add_argument("--pipe", action="store_true", help="use a pipe instead of a regular file")
    args = parser.parse_args()
    try:
        with tempfile.TemporaryDirectory(prefix="jsh-read-") as directory:
            return check(args, Path(directory))
    except (OSError, ValueError, RuntimeError, subprocess.TimeoutExpired) as error:
        print(f"check failed: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
