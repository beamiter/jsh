#!/usr/bin/env python3
"""Compare cd, pwd, pushd, popd and dirs with Bash on the same directory tree."""

import argparse
from itertools import product
from pathlib import Path
import subprocess
import tempfile


def programs():
    for mode, path, flag, target in product(
        ("set -o posix", "set +o posix"),
        ("unset CDPATH", "CDPATH=../search", "CDPATH=:../search",
         "CDPATH=../search:.", "CDPATH='~:~-'"),
        ("", "-L", "-P"),
        ("", "-", "''", "target", "alias", "alias/../target", "link",
         "link/../peer", "link/../link", "broken/..", "file/..", "filelink/..",
         "absent/..", "link/../file/..", "link/../peer/..", "..", "./link",
         "/", "//", "///", "//usr", "//usr/..", "///usr/..", "//usr; cd ..",
         "//; cd usr", "/; cd usr", "../base", "../base/.."),
    ):
        yield f"{mode}; OLDPWD=../search; {path}; cd {flag} {target}"

    stack_commands = [
        "pushd", "pushd -", "pushd -n", "pushd link", "pushd -n link",
        "pushd -n bad; pushd", "pushd -n bad; popd", "pushd -n -- +1",
        "pushd -- +1", "pushd +1 -n", "pushd -n -", "pushd -n bad; pushd +1",
        "pushd -n target; popd", "pushd -n target; pushd", "pushd target",
        "pushd alias", "pushd -n -; popd", "pushd -x", "pushd -- -n",
        "pushd -n -- -n", "pushd -n +x", "pushd -n link -n", "pushd --",
        "pushd -n --", "pushd +2 +1", "pushd +1 +2", "popd +1 +2",
        "popd -- +1", "popd bad", "popd -", "dirs --", "dirs -v -- +1",
        "dirs -c foo", "dirs -c -v", "dirs -lp", "dirs -p -l", "dirs -v -p",
        "dirs -v +1", "dirs -v -1", "dirs -v +1 -2", "dirs -c +9",
    ]
    for command, flag, sign, index in product(
        ("pushd", "popd", "dirs"), ("", "-n", "-v"), ("+", "-"), range(5),
    ):
        stack_commands.append(f"{command} {flag} {sign}{index}")
    for before, command in product(
        (":", "pushd -n ../local", "pushd -n ../local; pushd -n link; pushd -n ../tree"),
        stack_commands,
    ):
        yield f"OLDPWD=link; CDPATH=../search; {before}; {command}"


def check(root: Path, bash: Path, jsh: Path) -> int:
    for name in ("base", "local", "search/target", "tree/sub", "tree/peer"):
        (root / name).mkdir(parents=True)
    (root / "search/alias").symlink_to("../tree/sub")
    base = root / "base"
    (base / "link").symlink_to("../tree/sub")
    (base / "broken").symlink_to("missing")
    (base / "file").touch()
    (base / "filelink").symlink_to("file")

    def run(shell: Path, script: str):
        script += '; echo "$?:$PWD:$OLDPWD"; dirs -l; pwd -L; pwd -P'
        child = subprocess.run(
            [shell, "--norc", "-c", script], cwd=base, stdin=subprocess.DEVNULL,
            env={"HOME": str(base), "PATH": "/bin:/usr/bin", "LC_ALL": "C.UTF-8"},
            capture_output=True, timeout=5,
        )
        # Diagnostics include the shell name and line number.
        return child.returncode, child.stdout, bool(child.stderr)

    differences = 0
    for total, script in enumerate(programs(), 1):
        expected = run(bash, script)
        actual = run(jsh, script)
        if expected != actual or expected[0] != 0:
            if differences < 10:
                print(f"{script!r} Bash={expected!r} jsh={actual!r}")
            differences += 1
    print(f"total={total} matched={total - differences} differences={differences}")
    return int(differences != 0)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bash", type=Path, default=Path("/bin/bash"))
    parser.add_argument("--jsh", type=Path, default=Path(__file__).resolve().parents[1] / "target/release/jsh")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="jsh-directories-") as work:
        raise SystemExit(check(Path(work).resolve(), args.bash.resolve(strict=True), args.jsh.resolve(strict=True)))
