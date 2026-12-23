#!/usr/bin/env python3
"""Compare shell option letters, positionals, xtrace and status against Bash 5.2."""

import argparse
from itertools import product
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
FLAGS = "aefuxCET"
SOURCE = r'''printf '%s/%s/%s\n' "$-" "$#" "$1"'''


def invocations():
    for mask in product((False, True), repeat=len(FLAGS)):
        flags = "".join(letter for letter, enabled in zip(FLAGS, mask) if enabled)
        yield [f"-{flags}c", SOURCE, "task", "first arg"]
        yield [f"-{flags}s", "--", "first arg"]
        yield ([f"-{flags}"] if flags else []) + ["./probe", "first arg"]


def check(work: Path, bash: Path, jsh: Path) -> int:
    source = (SOURCE + "\n").encode()
    (work / "probe").write_bytes(source)
    env = {"PATH": "/usr/bin:/bin", "HOME": str(work), "LC_ALL": "C.UTF-8"}

    def run(shell: Path, argv: list[str]) -> tuple[int, bytes, bytes]:
        child = subprocess.run(
            [shell, "--norc", *argv], cwd=work, env=env, input=source,
            capture_output=True, timeout=15,
        )
        return child.returncode, child.stdout, child.stderr

    total = differences = 0
    for argv in invocations():
        expected = run(bash, argv)
        if expected[0] or not expected[1].endswith(b"/1/first arg\n"):
            raise RuntimeError(f"Bash reference failed for {argv!r}: {expected!r}")
        actual = run(jsh, argv)
        total += 1
        if actual != expected:
            if differences < 10:
                print(f"{argv!r} Bash={expected!r} jsh={actual!r}")
            differences += 1
    print(f"total={total} matched={total - differences} differences={differences}")
    return int(differences != 0)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bash", type=Path, default=Path("/bin/bash"))
    parser.add_argument("--jsh", type=Path, default=ROOT / "target/release/jsh")
    args = parser.parse_args()
    try:
        with tempfile.TemporaryDirectory(prefix="jsh-startup-options-") as temp:
            return check(Path(temp), args.bash.resolve(strict=True), args.jsh.resolve(strict=True))
    except (OSError, RuntimeError, subprocess.TimeoutExpired) as error:
        print(f"check failed: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
