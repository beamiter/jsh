#!/usr/bin/env python3
"""Compare mapfile status, indices, elements and callbacks with Bash 5.2."""

import argparse
from itertools import product
from pathlib import Path
import shlex
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
INPUTS = (
    b"", b"\n", b"a", b"x\\\t \n\ta \n\nz", b"\0\0\nx\0y\nz\0",
    b"*\n[ab]\nx:y\n : \n", b"a:b:c\n::e:\n:x",
    b"first\nsecond\nthird\nfourth\nfifth\n", "雪\n\n雪 中 \nx:y".encode(),
)
NUMBERS = (
    "-0", "-1", "+0", "+1", " 2 ", " \t3", "08", "0008", "077", "0x20",
    "2147483648", "2147483649", "4294967295", "4294967296", "9223372036854775807",
    "xxx", "", "-000000", "\n+0", "\f2", " 3\t", "\xa00", "0\xa0", "0\v", "0\r",
    "0\n", "0\f", "\v0", "\n1\t", "0\t",
)
# NUL separates fields. An array with no indices differs from an array
# holding one empty value. The inputs and callbacks contain no ASCII RS.
REPORT = r"""printf '%s\0' "$?" "${!a[*]}" "${a[@]}"; printf '\036'"""
BATCH = 128


def records() -> list[str]:
    scripts = []
    for source, delim, trim, count, skip, origin, target in product(
        range(len(INPUTS)), ("", "-d ''", "-d :"), ("", "-t"),
        ("", "-n1", "-n3", "-n0"), ("", "-s1", "-s8"),
        ("", "-O0", "-O2", "-O4294967295"),
        ("", "a=(old older third); ", "declare -au a; ", "a=old; "),
    ):
        flags = " ".join(filter(None, (delim, trim, count, skip, origin)))
        scripts.append(f"unset a; {target}mapfile {flags} a <input{source}; {REPORT}")
    return scripts


def options() -> list[str]:
    # Invalid numbers have shell-specific diagnostics. Compare the status
    # and contents of the previous destination instead.
    return [
        f"unset a; a=(old older third); mapfile -{flag} {shlex.quote(value)} "
        f"-t a <input{source} 2>/dev/null; {REPORT}"
        for flag, value, source in product("nsOc", NUMBERS, (3, 7))
    ]


def callbacks() -> list[str]:
    # Observe the destination before each assignment, including when
    # the callback reads another line or changes the array's attributes.
    scripts = []
    for origin, skip, action, quantum in product(
        ("", "-O4", "-O0"), ("", "-s1"),
        (":", "false", "a[$1]=Y", "a+=(hello)", 'read -r next; echo "read $next"', "declare -gu a"),
        (1, 2, 3),
    ):
        callback = 'cb() { echo "$1:$2:${#a[@]}"; ' + action + "; }"
        scripts.append(
            f"unset a next; a=(old older); {callback}; "
            f"mapfile {origin} {skip} -t -n4 -C cb -c{quantum} a <input7; {REPORT}"
        )
    return scripts


def check(args: argparse.Namespace, work: Path) -> int:
    bash = args.bash.resolve(strict=True)
    jsh = args.jsh.resolve(strict=True)
    env = {"HOME": str(work), "TMPDIR": str(work), "PATH": "/usr/bin:/bin", "LC_ALL": "C.UTF-8"}
    for i, data in enumerate(INPUTS):
        (work / f"input{i}").write_bytes(data)

    def run(shell: Path, scripts: list[str]) -> list[bytes]:
        proc = subprocess.run(
            [shell, "--norc", "-c", "\n".join(scripts)], cwd=work, env=env,
            stdin=subprocess.DEVNULL, capture_output=True, timeout=30,
        )
        output = proc.stdout.split(b"\x1e")
        if proc.returncode or proc.stderr or output[-1] or len(output) != len(scripts) + 1:
            raise RuntimeError(
                f"{shell} status={proc.returncode} cases={len(output) - 1}/{len(scripts)} "
                f"stderr={proc.stderr[:300]!r} trailing={output[-1][:100]!r}"
            )
        return output[:-1]

    total = differences = 0
    for matrix in (records, options, callbacks):
        cases = matrix()
        before = differences
        for offset in range(0, len(cases), BATCH):
            batch = cases[offset:offset + BATCH]
            expected = run(bash, batch)
            actual = run(jsh, batch)
            for script, left, right in zip(batch, expected, actual):
                if left != right:
                    if differences < 10:
                        print(f"script={script!r} Bash={left!r} jsh={right!r}")
                    differences += 1
        total += len(cases)
        print(f"{matrix.__name__} checked={len(cases)} differences={differences - before}")
    print(f"total={total} matched={total - differences} differences={differences}")
    return int(differences != 0)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--jsh", type=Path, default=ROOT / "target/release/jsh")
    parser.add_argument("--bash", type=Path, default=Path("/bin/bash"))
    args = parser.parse_args()
    try:
        with tempfile.TemporaryDirectory(prefix="jsh-mapfile-") as directory:
            return check(args, Path(directory))
    except (OSError, ValueError, RuntimeError, subprocess.TimeoutExpired) as error:
        print(f"check failed: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
