#!/usr/bin/env python3
"""Audit printf against the installed Bash, including version-sensitive behavior.

Bash 5.2 builds can differ on binary numeric inputs such as 0b11. Temporary
assignments, incomplete UTF-8 in -v and byte counts for %c are also probes.
Compare both shells as-is unless --printf-compat explicitly sets the Jsh mode.
Use --printf-compat 5.2 with a Bash 5.2 reference. Add --version-cases to
exercise wide fields, quoting, empty numbers and numeric overflow.
Add --format-cases for nested timestamps, grouping flags and escapes.
Add --float-cases for hexadecimal floats, rounding and extended precision.
A difference exits 1, including intentional behavior. Setup errors exit 2.
"""

import argparse
import os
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
    r'''printf -v v '%300s%hhn:%03ld%zn' x a 7 b; echo "$?:$a:$b"''',
    r'''printf -v v '%.*Ls%ln:%Lb%tn' 2 abc a '\t' b; echo "$?:$a:$b:$v"''',
    r'''printf 'x%lld%hhn/' -42 n; echo "$?:$n"''',
    r'''printf '%ltQ|%hq|%jc' 'a b' 'x y' az''',
    r'''printf '%l(%Y)T' 0''',
    r'''printf -v v 'ok%ll' 2; echo "$?:$v"''',
    r'''printf -v v 'ok%j!' 2; echo "$?:$v"''',
    r'''printf 'x%l3d' 3''',
    r'''printf 'x%h%' 3''',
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
    ('%hhd:%hu:%lld', ['65537', '65537', '-42']),
    ('%zu:%jd:%td', ['10000000000', '99', '-7']),
    ('%#08llx:%.2Lf:%*.*ld', ['255', '1.25', '7', '4', '12']),
    ('%lld%hhn', ['42', 'count']), ('%#llx%*.*zn', ['255', '4', '1', 'n']),
)


# Each source assigns invalid UTF-8, including truncated characters and
# an escaped NUL terminator. Genuine replacement characters in operands
# must remain distinct from the text view of those original bytes.
BYTE_SOURCES = (
    r"printf -v x '\xff'",
    r"printf -v x '%.2s' 雪",
    r"printf -v x '\xff\0f'",
    r"printf -v x '%c' 😀",
    r"printf -v x '\xe5\xbb\x8f\xff'",
)

BYTE_PROBES = {
    "direct": (
        r'''echo "$x" "x=$x"''',
        r'''echo -ne "$x" "$x"''',
        r'''printf '%s:%c:%Q:%q:%b:%s%n' "$x" "$x" "$x" "$x" "$x" '�' cnt; echo "$cnt"''',
        r'''v="�"; echo "$v$x $x$v"''',
        r'''printf '%s' "$x" "$x" 'abc' "$x" "$x" "$x" "$x" "$x"''',
        r'''printf -v x '%s%s' "$x" "$x"; echo "$x"''',
        r'''printf -v u '%s%s' "$x" "$x"; echo "$u"''',
        r'''command printf -- '%s:' "$x"; builtin echo -n "$x"''',
        r'''printf -v out '[%*.*s]%n' 4 1 "$x" n; echo "$out/$n"''',
    ),
    "scopes": (
        r'''export x; /usr/bin/printenv x; x=reassigned; /usr/bin/printenv x''',
        r'''declare -n ref=x; echo "$ref" "x=$ref"''',
        r'''f(){ local x; printf -v x '\xfe'; echo "$x"; }; f; echo "$x"''',
        r'''export x; f(){ local x=local; /usr/bin/printenv x; }; f; /usr/bin/printenv x''',
        r'''x=prefix /usr/bin/printenv x; echo "$x"''',
        r'''x=prefix printf 'abc%n' x; echo "$x"''',
        r'''declare -n ref=y; printf -v ref '%s' "$x"; echo "$y:$ref"; ref=reset; echo "$y"''',
    ),
    "mixed_quotes": (
        r'''echo pre"$x"post "$x""$x"''',
        r'''echo "a$x"b"$x"c 'quoted * '"$x"''',
        r'''echo left\ "$x"\ right "$x"'!' ''',
        r'''printf '<%s>' -"$x" 'first'"$x"'last' "$x""$x"''',
        r'''printf -v y '<%s>' -"$x"; echo "[$y]"''',
        r'''/usr/bin/printf '<%s>' a"$x"b "$x"' tail' ''',
        r'''command /usr/bin/printf '%s' prefix"$x"suffix''',
    ),
    "external": (
        r'''/usr/bin/printf '%s' "$x"; command /usr/bin/printf '%s' "$x"''',
        r'''exec /usr/bin/printf '%s' "$x"''',
        r'''exec -a test /usr/bin/printf '%s:%s:%s' "$x" '�' "$x"''',
        r'''exec -c -- /usr/bin/printf '%s' a"$x"b''',
    ),
    "copy_reset": (
        r'''echo "$x"; x="�"; echo "$x"; unset x; echo "$x"''',
        r'''y=$x; z="$y"; x=$x; echo "$x:$y:$z"''',
        r'''y="$x"; x=reset; echo "$x:$y"; unset y; y='�'; echo "$y"''',
        r'''y=$x; printf -v x '%s' plain; echo "$x:$y"; printf -v y '�'; echo "$y"''',
        r'''y=$x; export y; x=other; /usr/bin/printenv y; y=ascii; /usr/bin/printenv y''',
        r'''y=$x; declare -n r=y; r=abc; echo "$x:$y:$r"''',
    ),
    "literal_format": (
        r'''printf "$x"''',
        r'''printf -- "[$x]" ignored arguments''',
        r'''printf -v y -- "<$x>" ignored; echo "$y"''',
        r'''printf -v x "$x"; echo "$x"''',
    ),
    "mixed_format": (
        r'''printf -- "$x<%s>$x" one "$x" '�' two''',
        r'''printf -v y "$x:%c:$x:%b:%s%n!" "$x" "$x" '�' n; echo "$?:$n:$y"''',
        r'''printf -v x "�$x[%s]$x�%n" "$x" n; echo "$?:$n:$x"''',
        r'''printf "�%q$x:%.1Q:$x%%�" "$x" "$x"''',
        r'''printf "\\$x\\t%s\\x41$x" '�' ''',
        r'''printf -v fmt '%s%%s%s' "$x" '�'; printf "$fmt" "$x" '�' ''',
    ),
    "quoted_number": (
        r'''printf '%d:%u:%x:%.1f' "'$x" "'$x" "'$x" "'$x"''',
        r'''printf '%i:%o:%g' "\"$x" "\"$x" "\"$x"''',
        # Bash 5.2 can carry incomplete decoder state to the next number.
        # Put genuine U+FFFD first to check its value on both 5.2 and 5.3.
        r'''printf '%d|' "'�" "'�$x" "'$x" "'$x�"''',
        r'''printf "$x%04d:%s:%d$x" "'�" '�' "'$x"''',
    ),
    # Report byte counts for large fields instead of dumping the padding.
    "dynamic_fields": (
        r'''printf -v out '%*s%n' "'$x" 'a' n; echo "$?:$n"''',
        r'''printf -v out '%.*d%n' "'$x" 7 n; echo "$?:$n"''',
        r'''printf -v out "$x[%*.*s]%n" 5 2 "$x" n; echo "$?:$n:$out"''',
        r'''printf -v out '%*.*d%n' 5 "'�$x" 7 n; echo "$?:$n"''',
    ),
    "time_format": (
        r'''printf "%($x%Y:$x)T%n" 0 n; echo ":$?:$n"''',
        r'''printf -v out "%16.12(�$x%S:%M:%H)T" "'$x"; echo "$?:$out"''',
    ),
}


def version_cases():
    """Version-sensitive probes, independent of the 500-case audit."""
    # Exercise both the literal shortcut and full dispatch. A missing
    # operand and an explicit empty operand have different statuses in 5.3.
    for fmt in ("%d", "%u", "%x", "%.2f", "%(%Y)T", "%*s", "%.*s", "%*.*Q"):
        for args in ([], [""], ["", ""]):
            if not args and fmt == "%(%Y)T":
                continue  # Avoid reading the clock across a year boundary.
            yield "empty", 'printf "$@"', [f"[{fmt}]", *args]
    for fmt, arg in (
        ("%d", "18446744073709551615"), ("%d", "-9223372036854775809"),
        ("%u", "18446744073709551616"), ("%x", "0x10000000000000000"),
    ):
        yield "range", 'printf "$@"', [fmt, arg]
        yield "range", 'printf -v x "$@"; echo "$?:$x:$n"', [fmt + ":%s%n", arg, "ok", "n"]
    for fmt, fields in (
        ("%#q", []), ("%#Q", []), ("%#6.2q", []), ("%#-6.2Q", []),
        ("%.*Q", ["2"]), ("%#*.*Q", ["-7", "2"]),
    ):
        for arg in ("", "'", "can't", "a b", "x\ny", "雪山", "x雪", "👨‍👨‍👧"):
            yield "quoting", 'printf "$@"', [f"[{fmt}]", *fields, arg]
            yield "quoting", 'printf -v v "$@"; echo "$?:$n:$v"', [fmt + "%n", *fields, arg, "n"]
    for precision in ("-3", "0", "1", "3", "bad", ""):
        yield "quoting", "printf '[%.*Q]' \"$@\"", [precision, "a b", "2", "c d"]
    for conv in ("lc", "ls", "C", "S", "lls", "Lc"):
        for prefix in ("", "5.0", "-6.2", "*.*"):
            fmt = f"[%{prefix}{conv}]"
            fields = ["-5", "2"] if prefix == "*.*" else []
            for value in ("", "ascii", "雪x山", "🦀e\u0301"):
                yield "wide", 'printf "$@"', [fmt, *fields, value]
                yield "wide", 'printf -v x "$@"; echo "$?:$n:$x"', [fmt + "%n", *fields, value, "n"]
        for source in BYTE_SOURCES:
            yield "wide_bytes", f"""{source}; printf '[%4.2{conv}]%n' "$x" n; echo "$?:$n" """, []
        for locale in ("C", "POSIX"):
            yield "wide_locale", f"""LC_ALL={locale} printf '[%4.2{conv}]%n' 雪 n; echo "$?:$n" """, []


def format_cases():
    """Extra timestamp, grouping flag and escape probes for both versions."""
    for fmt in (
        "%(%Y-%m-%d (%H:%M:%S))T", "%((%Y-%m-%d) (%Z))T", "%20.12((%Y (%Z)))T",
        "%-18.15(%H:(%M):%S)T", "%(%s)T",
    ):
        for arg in (
            "0", "-55", "3600", "123abc", "0x20!", "08", "", "bad", "9223372036854775807",
            "-9223372036854775808", "9223372036854775808", "-9223372036854775809",
        ):
            yield "timestamps", 'printf "$@"', [f"[{fmt}]", arg, "0"]
            yield "timestamps", 'printf -v out "$@"; echo "$?:$n:$out"', [fmt + "%n", arg, "n"]
    for conv in "diuoxXfFeEgGsbcqQ":
        for prefix in ("'", "'-12.4", "+'08"):
            fmt = f"[%{prefix}{conv}]"
            yield "grouping", 'printf "$@"', [fmt, "123456", "12"]
            yield "grouping", 'printf -v out "$@"; echo "$?:$n:$out"', [fmt + "%'n", "42", "n"]
    for locale in ("C", "POSIX", "C.UTF-8"):
        command = f"LC_ALL={locale} printf"
        for escape in (
            r"\x", r"\u", r"\U", r"\xg", r"\u?", r"\x80", r"\u007f", r"\u0080",
            r"\u00e9", r"\U0000ffff", r"\U000096ea", r"\U00010000", r"\U0001f642",
        ):
            yield "escapes", command + ' "$@"', [escape + "%s", *list("abcdefgh")]
            yield "escapes", command + ' "$@"', ["[%b][%10.3b]", escape, escape]
            yield "escapes", command + ' -v out "$@"; echo "$?:$n:$out"', [
                escape + ":%b%n", escape, "n",
            ]


def float_cases():
    """Check rounding, range and each target's long double representation."""
    operands = (
        "0", "-0", "-0.0", "+1.25", "0.1", "0x1.8p-3", "-0x1.8p+5", "0x1.fp+0",
        "1.0000000000000000001", "9007199254740993", "18446744073709551615",
        "inf", "-Infinity", "nan", "-NaN", "NaN(42)", "'A", '"雪',
    )
    for fmt in ("%a", "%A", "%#.0a", "%-16.1A", "%+020.5La", "% .19la", "%'A"):
        for value in operands:
            yield "hex_floats", 'printf "$@"', [f"[{fmt}]", value, "-0.5"]
            yield "hex_floats", 'printf -v x "$@"; echo "$?:$n:$x"', [fmt + "%n", value, "n"]
    for fmt in ("%a", "%A", "%.24g", "%.30e"):
        for value in (
            "", "bad", "0x1p", "-1.75tail", "0b11", "1e309", "1e-340", "-1e4932",
            "0x1p-16445", "0x1p-16446", "1e99999", "-1e-99999", "1e99999!",
        ):
            yield "float_range", 'printf "$@"', [f"[{fmt}]:%s", value, "after"]
            yield "float_range", 'printf -v x "$@"; echo "$?:$n:$x"', [fmt + "%n", value, "n"]
    for conv in "aAfFeEgG":
        yield "float_rounding", 'printf "$@"', ["%" + conv]
        for prec in ("-1", "0", "1", "15", "22", "200"):
            yield "float_rounding", 'printf "$@"', [
                "%#+0*.*" + conv, "20", prec, "0x1.ffffp+1",
                "-16", prec, "0.1", "3", prec, "9007199254740993.5",
            ]


def cases(
    byte_cases: bool = False, versions: bool = False, formats: bool = False, floats: bool = False,
):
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
    if byte_cases:
        for group, probes in BYTE_PROBES.items():
            for source in BYTE_SOURCES:
                for probe in probes:
                    yield f"bytes_{group}", f"{source}; {probe}", []

    if versions:
        yield from version_cases()
    if formats:
        yield from format_cases()
    if floats:
        yield from float_cases()


def check(
    work: Path, bash: Path, jsh: Path, byte_cases: bool = False,
    versions: bool = False, printf_compat: str | None = None, formats: bool = False,
    floats: bool = False,
) -> int:
    env = {"HOME": str(work), "PATH": "/usr/bin:/bin", "LC_ALL": "C.UTF-8", "TZ": "UTC"}

    jsh_env = env.copy()
    if printf_compat is not None:
        jsh_env["JSH_PRINTF_COMPAT"] = printf_compat

    def run(shell, script, argv, settings):
        proc = subprocess.run(
            [shell, "--norc", "-c", script, "probe", *argv], cwd=work, env=settings,
            stdin=subprocess.DEVNULL, capture_output=True, timeout=10,
        )
        return proc.returncode, proc.stdout, bool(proc.stderr)

    counts, failures = Counter(), Counter()
    for group, script, argv in cases(byte_cases, versions, formats, floats):
        reference = run(bash, script, argv, env)
        actual = run(jsh, script, argv, jsh_env)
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
    parser.add_argument(
        "--byte-cases", action="store_true",
        help="also check byte-valued scalars, expansion, export and external argv on Linux",
    )
    parser.add_argument(
        "--version-cases", action="store_true",
        help="exercise version differences in quoting, numbers and wide fields",
    )
    parser.add_argument(
        "--format-cases", action="store_true",
        help="exercise parenthesized timestamps, grouping flags and locale-specific escapes",
    )
    parser.add_argument(
        "--float-cases", action="store_true",
        help="exercise hexadecimal and decimal floats, rounding, precision and range errors",
    )
    parser.add_argument(
        "--printf-compat", choices=("5.2", "5.3"),
        help="set JSH_PRINTF_COMPAT for Jsh only (default: leave it unset)",
    )
    args = parser.parse_args()
    if args.byte_cases:
        for program in ("/usr/bin/printf", "/usr/bin/printenv"):
            if not os.access(program, os.X_OK):
                parser.error(f"--byte-cases requires {program}")
    try:
        with tempfile.TemporaryDirectory(prefix="jsh-printf-") as temp:
            return check(
                Path(temp), args.bash.resolve(strict=True), args.jsh.resolve(strict=True),
                byte_cases=args.byte_cases, versions=args.version_cases,
                printf_compat=args.printf_compat, formats=args.format_cases, floats=args.float_cases,
            )
    except (OSError, subprocess.TimeoutExpired) as error:
        print(f"check failed: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
