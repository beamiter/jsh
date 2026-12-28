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
    # Each case names the argv, stdin program, and expected tail of Bash's
    # output. A malformed reference invocation must not count as agreement.
    for mask in product((False, True), repeat=len(FLAGS)):
        flags = "".join(letter for letter, enabled in zip(FLAGS, mask) if enabled)
        suffix = b"/1/first arg\n"
        yield [f"-{flags}c", SOURCE, "task", "first arg"], SOURCE, suffix
        yield [f"-{flags}s", "--", "first arg"], SOURCE, suffix
        script = ([f"-{flags}"] if flags else []) + ["./probe", "first arg"]
        yield script, SOURCE, suffix

    # Short input selectors can precede flags, repeat or occur together.
    # A lone + is an empty option group, so the following -e still applies.
    selectors = (
        "-c", "-s", "-sc", "-cs", "-c -s", "-s -c", "-ec -s", "-s -c -e", "-s -s", "-c -c",
    )
    options = (
        "", "-e", "-u", "-x", "-f", "-T", "-E", "-a", "-C", "-o pipefail",
        "-xe +x", "-eu +e", "+o nounset",
    )
    # Pair each boundary with an explicit literal $0 for command mode.
    boundaries = (("", "-u"), ("--", "./tools/worker"), ("-", "+"), ("+ -e --", "--"))
    stdin = r'''printf '%s/%s/' "$-" "$#"; printf '<%s>\n' "$@"'''
    command = r'''printf '%s/%s/' "$-" "$#"; printf '<%s>\n' "$0" "$@"'''
    for selector, flags, (boundary, name) in product(selectors, options, boundaries):
        argv = [*selector.split(), *flags.split(), *boundary.split()]
        is_command = "c" in selector
        if is_command:
            argv.extend([command, name])
        first = "-e" if boundary or is_command else "first arg"
        positional = [first, "--", "+u", "-", "+", "two words", ""]
        fields = [name, *positional] if is_command else positional
        suffix = f"/{len(positional)}/" + "".join(f"<{value}>\n" for value in fields)
        yield argv + positional, stdin, suffix.encode()

    # Explicit changes override startup defaults, including jsh's globstar.
    # Bash -O extdebug tries to load the external bashdb debugger.
    shopts = (
        "dotglob", "execfail", "extglob", "failglob", "globskipdots", "globstar",
        "inherit_errexit", "lastpipe", "localvar_inherit", "localvar_unset",
        "nocaseglob", "nocasematch", "nullglob", "patsub_replacement", "sourcepath",
    )
    for name, flags in product(shopts, (("-O",), ("+O",), ("-O", "+O"), ("+O", "-O"))):
        source = f'shopt -q {name}; echo "$?/$#/$1"'
        suffix = b"0/1/-x\n" if flags[-1] == "-O" else b"1/1/-x\n"
        argv = [arg for flag in flags for arg in (flag, name)]
        yield [*argv, "-c", source, "task", "-x"], "", suffix
        yield ["-s", *argv, "--", "-x"], source, suffix

    # Named options apply after all of the regular shell flags.
    for flags in (["-ET"], ["-o", "functrace"], ["-o", "errtrace"]):
        for argv in (["+O", "extdebug", *flags], [*flags, "+O", "extdebug"]):
            yield [*argv, "-c", 'echo "$-"'], "", b"hBc\n"


def check(work: Path, bash: Path, jsh: Path) -> int:
    (work / "probe").write_bytes((SOURCE + "\n").encode())
    env = {"PATH": "/usr/bin:/bin", "HOME": str(work), "LC_ALL": "C.UTF-8"}

    def run(shell: Path, argv: list[str], source: str) -> tuple[int, bytes, bytes]:
        child = subprocess.run(
            [shell, "--norc", *argv], cwd=work, env=env,
            input=(source + "\n").encode(), capture_output=True, timeout=15,
        )
        return child.returncode, child.stdout, child.stderr

    total = differences = 0
    for argv, source, suffix in invocations():
        expected = run(bash, argv, source)
        if expected[0] or not expected[1].endswith(suffix):
            raise RuntimeError(f"Bash reference failed for {argv!r}: {expected!r}")
        actual = run(jsh, argv, source)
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
