#!/usr/bin/env python3
"""Audit printf against the installed Bash, including version-sensitive behavior.

Bash 5.2 builds can differ on binary numeric inputs such as 0b11. Temporary
assignments, incomplete UTF-8 in -v and byte counts for %c are also probes.
A difference exits 1, including intentional behavior. Setup errors exit 2.
"""

import argparse
import shlex
import subprocess
import sys
import tempfile
from collections import Counter
from pathlib import Path


STATE = (
    r'''n=global; f(){ local n=local; printf 'é:%n!' n; echo "$?:$n"; }; f; echo $n''',
    r'''n=global; f(){ local -i n; printf -v v 'é%nn' n; echo "$?:$n:$v"; }; f; echo $n''',
    r'''n=global; f(){ local -r n=local; printf 'é:%n!' n; echo "$?:$n"; }; f; echo $n''',
    r'''n=global; f(){ local -n var=n; printf -v v 'ab%n!' var; echo "$?:$n:$var:$v"; }; f; echo $n''',
    r'''f(){ local -n var=$1; printf '123%n' var; }; n=7; f n; echo "$?:$n"''',
    r'''f(){ local n; g; echo "f:$n"; }; g(){ printf -v v '1234%n.' n; }; n=99; f; echo "g:$n"''',
    r'''a=(x y); declare -n ref=a; printf 'abc%n!' ref; echo "$?:${a[*]}"''',
    r'''a=(x y); declare -n ref='a[1]'; printf 'abc%n!' ref; echo "$?:${a[*]}"''',
    r'''declare -A map=([a]=old); declare -n ref='map[a]'; printf 'abc%n!' ref; echo "$?:${map[a]}"''',
    r'''declare -A map=([a]=old); printf 'abc%n!' map; echo "$?:${map[a]}:${map[0]}"''',
    r'''declare -n a=b; declare -n b=c; printf -v v 'ab%n:%s%n' a xyz b; echo "$?:$a:$b:$c:$v"''',
    r'''declare -n a=b; readonly b=ro; printf -v v 'abc%n!' a; echo "$?:$a:$b:$v"''',
    r'''readonly n=ro; printf -v v 'abc%n!' n; echo "$?:$n:$v"''',
    r'''readonly v=old; printf -v v 'abc%n!' n; echo "$?:$n:$v"''',
    r'''declare -i n; printf -v n '10%n+2' n; echo "$?:$n"''',
    r'''set -e; readonly n=ro; printf -v v 'abc%n!' n; echo "$?:$n:$v"''',
    r'''n=before; n=prefix printf 'abc%n!' n; echo "$?:$n"''',
    r'''n=before; n=prefix printf -v v 'abc%n!' n; echo "$?:$n:$v"''',
    r'''printf -v x[1] 'a%n%s!' x xyz; echo "$?:${x[0]}:${x[1]}"''',
    r'''declare -A x; printf -v 'x[k]' 'a%n%s!' x xyz; echo "$?:${x[0]}:${x[k]}"''',
    r'''readonly -a a=(x y); printf 'abc%n!' a; echo "$?:${a[*]}"''',
    r'''shopt -s expand_aliases; alias p='printf'; eval "p 'abc%n!' n"; echo "$?:$n"''',
    r'''shopt -s expand_aliases; alias printf='builtin printf'; eval "printf 'abc%n!' n"; echo "$?:$n"''',
    r'''printf(){ builtin printf "$@"; }; printf 'xy%n!' n; echo ":$n"''',
    r'''builtin printf 'xy%n!' n; echo ":$n"''',
    r'''command printf 'xy%n!' n; echo ":$n"''',
    r'''set -u; printf -v v 'a%n' n; echo "$?:$n:$v"''',
    r'''n=old; printf -v v '%s%n!' x n xy n; echo "$?:$n:$v"''',
    r'''printf -v v 'x%ny%nz' a b c d; echo "$?:$a:$b:$c:$d:$v"''',
    r'''printf -v v 'x%ny%nz' a bad! c d; echo "$?:$a:$b:$c:$d:$v"''',
    r'''v=old; printf -v v 'x%n%sQ%n' a 42 'bad!'; echo "$?:$a:$v"''',
    r'''v=old; printf -v v 'x%n%!' a; echo "$?:$a:$v"''',
    r'''printf '%s:%n:%s' a 'x[1]' b; echo "$?:$x"''',
    r'''x=before; printf -v x '%s%n' x 'x[1]'; echo "$?:$x"''',
    r'''printf -v x '%*s%n|' 5x x n 2y y m; echo "$?:$n:$m:$x"''',
    r'''printf -v x '%b%n|' 'a\0b' n; echo "$?:$n:$x"''',
    r'''printf -v x '%b%n|' 'a\cb' n; echo "$?:$n:$x"''',
    r'''printf -v x '%s%n|' '你好' n; echo "$?:$n:$x"''',
    r'''printf -v x '%.1s%n|' '你好' n; echo "$?:$n:$x"''',
    r'''printf '%c%n|' '你好' n; echo "$?:$n"''',
    r'''printf -v x '%*n!' 3 n; echo "$?:$n:$x"''',
    r'''printf '%s%n' 'x' 'BASH_VERSION'; echo "$?:$BASH_VERSION"''',
    r'''printf 'abc%n!' UID; echo "$?:$UID"''',
    r'''printf 'abc%n!' SECONDS; echo "$?:$SECONDS"''',
    r'''printf 'abc%n!' IFS; echo "$?:$IFS"''',
    r'''printf 'abc%n!' OPTIND; echo "$?:$OPTIND"''',
    r'''printf 'abc%n!' LC_ALL; echo "$?:$LC_ALL"''',
)

FIELDS = (
    ("4x", "2x"), ("bad", "3"), ("2", "x"), ("-4", "-2"), ("04", "02"),
    ("08", "09"), (" 5", "2 "), ("+3xx", "-2xx"), ("-", "+"), ("", ""),
    ("0x5", "0x02"), ("0b11", "0b1"), ("3.1", "1.2"), ("' ", "'a"), ("1e2", "+01"),
)

FORMATS = (
    ('abc%n', ['n']), ('abc%n:%s', ['n', 'next']), ('abc%*.*n:%s', ['3x', '2y', 'n', 'next']),
    ('%s%n:%s', ['prefix', 'n', 'tail']), ('%s%n:%s', ['prefix', 'bad!', 'tail']),
    ('%s%04n:%s', ['prefix', 'n', 'tail']), ('%%n:%s', ['tail']),
    ('%8.2nabc', ['n']), ('%n%s', ['xyz', 'ok']), ('%.n!', ['n']), ('%+#0.6n!', ['n']),
    ('%*s%n', ['6x', 'abc', 'n']), ('%*s%n', ['6x', 'abc', 'bad!']), ('%b%n', ['abc\\0xy', 'n']),
    ('[%s]%n|', ['abc', 'n', '-e', 'm', '', 'q', 'a b', 's']), ('%s%n%s', ['one', 'n', 'two words']),
    ('x%n:%s', ['abc', 'y', 'count', 'q']), ('%s%n%s', ['abc', 'n', 't', 'abc', 'n', 'x']),
    ('%s%n:%s', ['abc', 'n', '*', 'x y', 'n', '']), ('prefix:%n', ['']), ('abc%n', []),
)


def cases():
    for script in STATE:
        yield "state", script, []
    for width, precision in FIELDS:
        for conversion in "sdfqQ":
            argv = [f"[%*.*{conversion}]%n|", width, precision, "1234", "n"]
            yield "fields", 'printf -v out "$@"; echo "status=$?:n=$n:out=$out"', argv
    # Exercise both direct dispatch and fallback with all arguments intact.
    for fmt, args in FORMATS:
        yield "standalone", f'printf {shlex.quote(fmt)} "$@"', args
        for script in ('printf "$@"', 'printf -- "$@"', 'printf "$1" "$@"'):
            yield "standalone", script, [fmt, *args]


def check(work: Path, bash: Path, jsh: Path) -> int:
    env = {"HOME": str(work), "PATH": "/usr/bin:/bin", "LC_ALL": "C.UTF-8", "TZ": "UTC"}

    def run(shell, script, argv):
        proc = subprocess.run(
            [shell, "--norc", "-c", script, "probe", *argv], cwd=work, env=env,
            stdin=subprocess.DEVNULL, capture_output=True, timeout=10,
        )
        return proc.returncode, proc.stdout, bool(proc.stderr)

    counts, failures = Counter(), Counter()
    for group, script, argv in cases():
        reference = run(bash, script, argv)
        actual = run(jsh, script, argv)
        counts[group] += 1
        if actual != reference:
            failures[group] += 1
            print(f"{group} {script!r} {argv!r}")
            print(f"  (status, stdout, has_stderr) Bash={reference!r} jsh={actual!r}")
    for group, count in counts.items():
        print(f"{group}: matched={count - failures[group]}/{count}")
    total, different = sum(counts.values()), sum(failures.values())
    print(f"total={total} matched={total - different} differences={different}")
    return int(different != 0)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bash", type=Path, default=Path("/bin/bash"))
    parser.add_argument("--jsh", type=Path, required=True)
    args = parser.parse_args()
    try:
        with tempfile.TemporaryDirectory(prefix="jsh-printf-") as temp:
            return check(Path(temp), args.bash.resolve(strict=True), args.jsh.resolve(strict=True))
    except (OSError, subprocess.TimeoutExpired) as error:
        print(f"check failed: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
