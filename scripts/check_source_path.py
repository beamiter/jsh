#!/usr/bin/env python3
"""Compare source and dot lookup, argument passing and failures with Bash 5.2 or 5.3."""

import argparse
from itertools import product
from pathlib import Path
import subprocess
import sys
import tempfile


ROOT = Path(__file__).resolve().parents[1]


def programs(explicit=False):
    paths = (
        "first:second", "second:first", ":first", "first:", "first//", "./first",
        "dir:first", "denied:first", "missing", "missing:", "", None, "~/first", "~+/first",
    )
    options = (
        ":", "shopt -u sourcepath", "set -o posix", "export -n PATH",
        "set -o posix; shopt -u sourcepath",
    )
    for path, option, operand, command in product(
        paths, options, ("one", "./one", "other", "missing"), (".", "source")
    ):
        assign = "unset PATH" if path is None else f"PATH='{path}'"
        yield f'{assign}; {option}; {command} {operand} arg; echo "after=$?"'

    if explicit:
        # Neither PATH nor a local duplicate can rescue a failed -p search.
        for option, path, operand, command in product(
            (":", "shopt -u sourcepath", "set -o posix"),
            ("first", "second:first", ":second", "missing", "missing:", ""),
            ("one", "./one", "other", "first/one"), (".", "source")
        ):
            yield f'PATH=second; {option}; {command} -p "{path}" {operand} arg; echo "after=$?"'


def check(work: Path, bash: Path, jsh: Path) -> int:
    # A directory and a non-readable file can both precede a usable file.
    # The first regular script deliberately lacks execute permission.
    for name in ("first", "second", "dir/one", "denied"):
        (work / name).mkdir(parents=True)
    for name in ("one", "first/one", "first/other", "second/one", "denied/one"):
        (work / name).write_text('echo "${BASH_SOURCE[0]}|$1"\n')
        (work / name).chmod(0o600)
    (work / "second/one").chmod(0o700)
    (work / "denied/one").chmod(0)
    env = {"HOME": str(work), "PATH": "/bin:/usr/bin", "LC_ALL": "C.UTF-8"}

    legacy = False

    def run(shell: Path, argv: list[str]) -> tuple[int, bytes, bool]:
        child = subprocess.run(
            [shell, "--norc", *argv], cwd=work, stdin=subprocess.DEVNULL,
            env={**env, "JSH_EXEC_COMPAT": "5.2"} if shell == jsh and legacy else env,
            capture_output=True, timeout=5,
        )
        # Diagnostics include the shell name and line number.
        return child.returncode, child.stdout, bool(child.stderr)

    for shell in (bash, jsh):
        if run(shell, ["-c", ". ./one arg"]) != (0, b"./one|arg\n", False):
            raise RuntimeError(f"{shell} failed to load the control fixture")
    total = differences = 0
    version = run(bash, ["-c", 'echo "$BASH_VERSION"'])[1]
    # The shell keeps a bare BASH_SOURCE for PATH='' only in Bash 5.2.
    legacy = version.startswith(b"5.2.")
    for program in programs(version.startswith(b"5.3.")):
        (work / "main").write_text(program + "\n")
        for argv in (["-c", program], ["./main"]):
            expected = run(bash, argv)
            actual = run(jsh, argv)
            total += 1
            if expected != actual or expected[0] < 0:
                if differences < 10:
                    print(f"{argv[0]} {program!r} Bash={expected!r} jsh={actual!r}")
                differences += 1
    print(f"total={total} matched={total - differences} differences={differences}")
    return int(differences != 0)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bash", type=Path, default=Path("/bin/bash"))
    parser.add_argument("--jsh", type=Path, default=ROOT / "target/release/jsh")
    args = parser.parse_args()
    try:
        with tempfile.TemporaryDirectory(prefix="jsh-source-") as directory:
            return check(Path(directory), args.bash.resolve(strict=True), args.jsh.resolve(strict=True))
    except (OSError, RuntimeError, subprocess.TimeoutExpired) as error:
        print(f"check failed: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
