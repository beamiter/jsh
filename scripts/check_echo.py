#!/usr/bin/env python3
"""Compare echo output, diagnostics and exit status with Bash 5.2."""

import argparse
from itertools import product
from pathlib import Path
import subprocess

ROOT = Path(__file__).resolve().parents[1]


def cases():
    # A single command exercises jsh's standalone path. Multi-command cases
    # below use shell state, including temporary and unexported assignments.
    yield (), r"echo -e '\u00e9 \U0001f422 \x80 \u \U \x'"
    for opts in (("-O", "xpg_echo"), ("+O", "xpg_echo"), ("-O", "xpg_echo", "+O", "xpg_echo")):
        yield opts, r"echo 'line\n' '\u96ea' '\0z'"
    yield (), r"""unset LC_ALL; LC_CTYPE=C; echo -e '\u96ea'
LC_ALL=C.UTF-8 echo -e '\u96ea'; echo -e '\u96ea'
LC_CTYPE=C.UTF-8; LC_ALL=POSIX echo -e '\u96ea'; echo -e '\u96ea'"""
    yield (), r"""shopt -s xpg_echo; (shopt -u xpg_echo; echo 'a\t')
echo 'b\t' | cat; shopt -u xpg_echo; echo 'c\t'"""
    flags = ("", "-n", "-e", "-E", "-neE", "-Een", "-E -e", "-e -E", "-nQ", "-", "-- -n")
    for xpg, posix, command in product(
        ("shopt -s xpg_echo", "shopt -u xpg_echo"),
        ("set -o posix", "set +o posix"),
        ("echo", "builtin echo", "command echo"),
    ):
        lines = [xpg, posix, r"printf -v byte '\377'"]
        for opts in flags:
            for args in (
                "",
                r"'' -n 'a\tb' '\c' ignored",
                r"'\a\b\e\E\f\n\r\t\v\\' '\x \u \U' '\q'",
                r"'\101 \0101 \0777 \0z \x00 \xff' '\u7f \u80 \U000096ea \U0001f422'",
                r'''"$byte" 'end\c' ignored''',
            ):
                lines.append(f"{command} {opts} {args}")
                lines.append(r"""printf '<%d>\n' "$?" """)
        yield (), "\n".join(lines)


def run(shell, locale, options, command):
    output = subprocess.run(
        [shell, "--norc", *options, "-c", command],
        env={"PATH": "/bin:/usr/bin", "LANG": locale},
        stdin=subprocess.DEVNULL,
        capture_output=True,
        timeout=15,
    )
    return output.returncode, output.stdout, output.stderr


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--jsh", type=Path, default=ROOT / "target/release/jsh")
    parser.add_argument("--bash", type=Path, default=Path("/bin/bash"))
    args = parser.parse_args()
    scripts = differences = 0
    for locale, (opts, script) in product(("C", "POSIX", "C.UTF-8"), cases()):
        scripts += 1
        ref, actual = (run(shell, locale, opts, script) for shell in (args.bash, args.jsh))
        if ref[0] or ref[2]:
            raise RuntimeError(f"Bash reference failed: {ref!r}")
        if ref != actual:
            differences += 1
            if differences <= 5:
                print(f"LANG={locale} options={opts} script={script[:100]!r}")
                offset = next(
                    (i for i, (a, b) in enumerate(zip(ref[1], actual[1])) if a != b),
                    min(len(ref[1]), len(actual[1])),
                )
                for name, (status, out, err) in (("bash", ref), ("jsh", actual)):
                    print(f"{name} status={status} stdout[{offset}:]={out[offset:offset+48]!r} "
                          f"stderr={err[:100]!r}")
    print(f"scripts={scripts} differences={differences}")
    return int(differences != 0)


if __name__ == "__main__":
    raise SystemExit(main())
