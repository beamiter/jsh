#!/usr/bin/env python3
"""Compare single-command startup with a reference jsh across -c, files and stdin.

Run from the repository root with --baseline /path/to/old/jsh --jsh target/release/jsh.
Each case checks output, errors, exit status and the result of redirection.
"""
import argparse
import itertools
import subprocess
import sys
import tempfile
from collections import Counter
from pathlib import Path


MODES = ("command", "script", "stdin")
HEADS = (
    '', '#!/usr/bin/env jsh\n', '#!/bin/jsh -e\r\n', '#!\n', '#!echo \'"$() # \\\n',
)

ENDINGS = (
    '', '\n', ';', ' \t;', '  # 中\n', '\n\n', ';\n', '; ', '; # hi', '; false', '\necho é',
    '; echo 中', ';printf next', ' ;\ttrue', '; echo "more"\n', ';;', ';&', '; if', '\n"bad',
    ' >', '; >', '\n2>', '\\\n', ' \\\n', '\n\\', '\n#test\n', ';\n\n',
)

PAYLOADS = (
    '', 'abc', '123-_:./=+', '  a  b\tc ', 'label#x', '# yes', 'a;b', 'x && false', 'x \ny\n',
    '\n', '\r\n', 'line\nfalse', 'line\n#!jsh', 'a\x0b\x0c\t', 'x\r', '中文 ❄️', '🐈🐈', '~', '*',
    '[a-z]', '{a,b}', '%s%n', '2>side', '<<EOF\nx\nEOF', '"', "'", '$HOME', '$0', '$*',
    '${1:-oops}', '$(echo inner)', '`echo cmd`', '\\', '\\n', '\\\n', '\\x41', 'a\\"c', "a\\'c",
    'a\x01\x7f', '\xa0', '\u200b', 'x = y', '--------------------------------', 'tag=1', 'n',
    '-n', '-e', '-v', '--', ';', '||',
)

COMMANDS = (
    '# title\n# notes\necho yes # final', 'echo x # tail\nfalse', '# note\necho "$LINENO"',
    'echo "#data" # end\n;', 'echo x#literal', "echo x # comment\n>side",
    'printf "%s" "$@"', 'printf "$1" "$@"', 'printf "%n" "$@"',
    'true', 'false', ':', 'echo', 'printf', 'echo a b.c +d-e _X /path test=1',
    "printf '%s:%s\\n' 'first item' ''", 'echo "a b" \'c\' d "e" f', "echo ' '' '",
    "printf '' hello", "echo -e 'a\\tb' '\\x41'", "echo '-n' 'space here'", "printf '%s%n' n n",
    "printf -v x '%s' 'hi'", "printf -- '-%s\\n' z", "printf '%Q:%q' 'one two' '三'",
    "printf '%%s=%d' 0x2a", "printf '%b' '\\u03c0\\0\\377'",
    "printf '%s' one two three four five six seven eight", 'printf -n bad', "echo 'join'up",
    "echo a'bc'd", 'echo "a"b', 'echo \'\'""', "echo '\\'\nfalse", "echo 'ok'; false",
    "echo 'ok'&&false", 'true || echo BAD', 'echo one && echo two', "echo 'ok'\nfalse",
    "echo 'ok' # comment", "echo 'ok'\\\n'yes'", "echo 'ok'>side", "echo 'ok' > side; echo done",
    'echo data >&-', "printf '%s' hi >&-", 'echo "$1" "$#" "$@"', 'printf "%s\\n" "$@"',
    'echo "$HOME"', 'echo "${HOME#*/}"', 'echo "\\$HOME"', 'echo "$(printf inner)"',
    'echo "`printf inner`"', 'echo $((1+2))', 'echo {1..3}', 'echo ~', 'echo *.fixture',
    'echo "$LINENO"', 'printf "%s:%s" "$LINENO" "$?"', 'echo "$LINENO"\nprintf "%s" "$LINENO"',
    'echo $(printf hi) | cat', "echo 'abc' | cat", 'echo one; { echo two; }', 'false; echo "$?"',
    'true && { false; }', ': > side', 'X=yes echo "$X"', 'X=yes; echo "$X"',
    'echo() { printf overridden; }; echo a', 'builtin echo lit', 'printf %s "unfinished',
    "echo 'broken", 'echo "a\\"b"', 'echo hi;;', 'echo x;\n', '\n echo test', '#!jsh',
    'echo hi\r\n', 'echo "\n;\n"', 'echo "x\nfalse"', ': "${unset:?missing}"',
    'true "$(printf ran >side)"', "false '*>side'", 'echo \'x;false\' "y;false"',
    "printf '%n' x", "printf '%(%%)T' 0", "printf '%d' nope", "printf '%s\\n' 'line\nnext'",
    "echo '#' 'a\\\nb'", "echo '' '' ''", 'echo 一二三', 'echo "🌎 hi"', 'echo a\x00b',
    'echo "a\x00b"', "echo 'a\x00b'", "printf '%s' 'x\x00y'", "echo 'e'\t\t\t;",
    "printf '%s' 'z' \t #tail",
    'echo "$0" "$1" "$2" "$3" "$#";\n\n',
    'printf "<%s>" "$4" "$5" "$6" "$7" "$8" "$9"\n\n',
    'printf "<%s>" "$0" "$#" "$@" \t; \n\t\n', 'echo "$@"\n\n',
    'printf "<%s>" "$@" tail', 'echo "$1"suffix', 'echo pre"$@"',
    'printf "<%s>" "$10" "${1}" "$*"', 'echo "$@" >side', 'echo "$1";\nfalse',
    r'printf "\t<%s>\n\x41" "$@"', '\n \t\nprintf "%s\\n" "$1";\n\n',
    r'printf "%s\\n" x', r'printf "%s\" x', r'printf "say \"hi\"\n"',
    r'printf "\$1\n"', r'printf "%s$1\n" x', r'printf "\n$(echo hi)"',
    'printf "a\\\nb"', r'printf "%n\n" n', r'printf "%s" "\n"',
)


def cases():
    names = ("true", "false", "echo", ":", "printf", "/bin/true")
    for name, indent, tail, mode in itertools.product(names, ("", "  ", " \t"), ENDINGS, MODES):
        yield "separator", mode, indent + name + tail, []

    # Vary separators, terminators, input mode and shebang without taking
    # the full Cartesian product for every quoted payload.
    builtins = ("echo", r"printf '<%s>\n'", "true", "false", ":")
    for i, (q, value, name) in enumerate(itertools.product(("'", '"'), PAYLOADS, builtins)):
        if q in value and "\\" not in value:
            continue
        indent, gap = (("", " "), ("  ", "\t "), ("\t", "  \t"))[i % 3]
        end = ("", ";", "\n", " \t", " \t;")[i % 5]
        code = HEADS[i % len(HEADS)] + indent + name + gap + q + value + q + end
        yield "quoted", MODES[i % 3], code, []

    # Include both pure primaries and forms that need shell state.
    predicates = (
        "", "''", "-n", '-n "$1"', '-z "$2"', "-v 1", "-v OPTIND",
        "-o nounset", "-R HOME", "-e 1.fixture", "-f 2.fixture", "-s 1.fixture",
        "-t -1", "3 -eq 03", "x -ge 4", "a = b", "']' = ']'", "1.fixture -ef 1.fixture",
        '"$@"', '"$#" -gt 1', '-n "$9"', '"$3" = "*"', '"" -o ""', "'!' -n x",
        '-e *.fixture', '-n "$HOME"', 'x -a -n "$1"', '-v "a[0]"', '-n x >side',
    )
    for mode, flags, expression in itertools.product(MODES, ([], ["-eu"], ["-x"]), predicates):
        for code in (f"test {expression}", f"[ {expression} ]", f"[ {expression}"):
            yield "predicate", mode, code, flags

    # Concatenated quoted scalars and constructs that must use full expansion.
    scalars = (
        '"雪${ITEM}${EMPTY}ü$1:${HOME}${ITEM}${EMPTY}"',
        '"$ITEM$EMPTY$HOME$PATH$LC_ALL$TZ$TMPDIR$ITEM"',
        '"$ITEM$EMPTY$HOME$PATH$LC_ALL$TZ$TMPDIR$ITEM$HOME"',
        '"$ITEM$EMPTY$HOME$PATH" "$LC_ALL$TZ$TMPDIR$ITEM" "$HOME"',
        '"$ITEM$EMPTY$HOME$PATH$LC_ALL$TZ$TMPDIR$NOT_SET"',
        '"$HOME"', '"$HOME:$PATH"', '"$HOME/$1:$2:$#"', '"$HOME $2" "$@"',
        '"$1$2:$#=$ITEM/$0" "$@"', '"$1[-1]:$2"', '"$1$10"', '"$1:$-"',
        '"$1:$2.field"', '"$1:$(false)"', '"$1/$2 = $ITEM,$3"', '"$HOME$HOME:$ITEM"',
        '"$HOME" "$@" "$PATH"', '"$HOME$HOME$HOME$HOME$HOME$HOME$HOME$HOME$HOME"',
        '"${ITEM}${EMPTY}:${ITEM}"', '"${ITEM}word"', '"${ITEM}${ITEM}${EMPTY}"',
        '"${ITEM}${BAD:-fallback}"', '"${#ITEM}"', '"${ITEM[0]}"', '"${ITEM}.key"',
        '"${ITEM}${1}${2}"', '"${ITEM}${NOT_SET}"', '"${ITEM}${SHLVL}"',
        '"${HOME}/${TMPDIR}"', '"$ITEM:$LC_ALL"', '"$EMPTY"', '"$NOT_SET"',
        '"$HOME:$NOT_SET"', '"$HOME:$9"', '"$SHLVL:$IFS:$OPTIND:$OPTERR:$LINENO"',
        '"$HOME:${item:=a b}:$item"', '"${NOT_SET:-$HOME}"', '"$HOME:$*"', '$ITEM',
        '"$HOME:$(printf cmd)"', '"$HOME" "$(echo "$ITEM" >side)"', '"$HOME:$((2+3))"',
    )
    for mode, flags, head, expr in itertools.product(
        MODES, ([], ["-eu"]), ("echo", r"printf '<%s>\n'", "test -n"), scalars
    ):
        yield "quoted-scalar", mode, f"{head} {expr}", flags

    for i, code in enumerate(COMMANDS):
        for j, mode in enumerate(MODES):
            if mode == "command" and "\0" in code:
                continue  # A Unix argv entry cannot contain a NUL byte.
            for head in ("", HEADS[1], HEADS[2 + (i + j) % 3]):
                yield "shebang" if head else "direct", mode, head + code, []

    for n in (510, 511, 512, 513, 8191, 8192, 8193, 8704):
        for suffix in ("中'\n", "z'; false\n", "x'\n# done", "ok'\nif true"):
            for mode in MODES[1:]:
                prefix = "printf '%s' '"
                yield "read-boundary", mode, prefix + "x" * (n - len(prefix)) + suffix, []

    strict = (
        'echo "$0" "$1" "$@"', 'echo "$9"', 'echo "$missing"', 'echo "$-"',
        'printf "%s\\n" "$@"', 'printf "%d\\n" bad', 'printf "%n" n', 'false',
        'echo hi; false | true', 'true; echo "$9"', 'true X="$missing"',
        'echo "$(echo sub)"', 'echo "$@" >side', 'true || echo "$9"',
    )
    for mode, code, flags in itertools.product(
        MODES, strict, (["-eu"], ["-euo", "pipefail"], ["-x", "-u"], ["-u", "+u"])
    ):
        # Concurrent pipeline stages can trace in either order. The CLI
        # integration test checks intact lines without imposing an order.
        if "-x" in flags and "|" in code:
            continue
        yield "strict", mode, HEADS[1] + code, flags

    preambles = (
        "set -e", "set -u", "set -eu", "set -ueo pipefail", "set -e -u -o pipefail",
        "set -exo pipefail", "set -o nounset", "set -eu --", "set -u >side",
        "set -e && false", "set -q", "set -u; set +u",
        "set -euo pipefail; # header", "set\t-u -e -o pipefail\n# note", "set -u;;",
        "set -e; # comment\n:", "set -eu; false", "set -o pipefail -u;",
    )
    for mode, setup, body in itertools.product(MODES, preambles, (
        'printf "%s\\n" "$@"', 'echo "$1:$2/$#"', 'echo "$UNSET"', 'echo "$LINENO"',
        'echo "$-"', 'echo "$_"', 'test -o nounset', 'test -o pipefail', 'false',
        'printf "%d" bad', 'echo "$ITEM"', 'echo "$1" >side',
    )):
        yield "set-options", mode, HEADS[1] + setup + "\n" + body, []

    options = ("-x", "-n", "-e", "-u")
    samples = ("echo quoted", "printf '%s\\n' \"hi there\"", 'echo "$UNSET"', "false")
    for opt, code, mode in itertools.product(options, samples, MODES[:2]):
        yield "options", mode, HEADS[1] + code, [opt]

    for code in ("echo 'ok'", "echo 'ok'\nfalse", "printf '%s' 'αβγ'", "printf '%n' count"):
        for head in ("#!\0\n", "#!env # '\"\n", "#!/usr/bin/env foo\\\n", "#!!\n#!!\n",
                     "#!\n\n", "#!x\r", "\ufeff#!jsh\n", " \t#!jsh\n"):
            for mode in MODES[1:]:
                yield "comment", mode, head + code, []


def run(binary, cwd, mode, source, flags):
    target = cwd / "side"
    target.unlink(missing_ok=True)
    argv = ["jsh", "--norc", *flags]
    data = b""
    if mode == "command":
        argv.extend(["-c", source, "literal-test", "A B", "", "*"])
    elif mode == "script":
        (cwd / "probe.jsh").write_bytes(source.encode())
        argv.extend(["./probe.jsh", "A B", "", "*"])
    else:
        data = source.encode()
    env = dict(HOME=str(cwd), TMPDIR=str(cwd), PATH="/bin:/usr/bin", LC_ALL="C.UTF-8", TZ="UTC")
    env.update(ITEM="a b\n*[1]$HOME", EMPTY="")
    result = subprocess.run(
        argv, executable=binary, input=data, capture_output=True, cwd=cwd, env=env, timeout=5,
    )
    return (result.returncode, result.stdout, result.stderr,
            target.read_bytes() if target.exists() else None)


def check(cwd, binaries):
    for path in binaries:
        sanity = run(path, cwd, "command", 'printf "%s" "$1"; exit 23', [])
        if sanity != (23, b"A B", b"", None):
            print(f"invalid shell {path}: {sanity!r}", file=sys.stderr)
            return 2
    for name in ("1.fixture", "2.fixture"):
        (cwd / name).touch()
    counts = Counter()
    errors = 0
    for group, mode, source, flags in cases():
        before, after = [run(path, cwd, mode, source, flags) for path in binaries]
        counts[group] += 1
        if before != after or after[0] < 0 or b"panicked" in after[2]:
            errors += 1
            if errors <= 10:
                print(f"{mode} {flags!r} {source!r}\n  baseline={before!r}\n  jsh={after!r}")
    print(f"total={sum(counts.values())} differences={errors} cases={dict(counts)}")
    return int(errors > 0)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", type=Path, required=True)
    parser.add_argument("--jsh", type=Path, required=True)
    args = parser.parse_args()
    try:
        paths = [p.resolve(strict=True) for p in (args.baseline, args.jsh)]
        with tempfile.TemporaryDirectory(prefix="jsh-literals-") as temp:
            return check(Path(temp), paths)
    except (OSError, subprocess.TimeoutExpired) as error:
        print(f"check failed: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
