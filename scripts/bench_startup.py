#!/usr/bin/env python3
"""Measure Jsh launches with both the original timer and a blocking child wait.

Use Linux and Python 3.10+. For a pinned comparison run
taskset -c 3 python3 scripts/bench_startup.py --binary old ./old/jsh \
    --binary new ./target/release/jsh --output startup.json
"""

from __future__ import annotations

import argparse
import json
import os
import platform
import signal
import subprocess
import tempfile
from pathlib import Path

from bench_value_pipelines import direct_startup, environment, file_digest, paired_first

CASES = (
    "simple", "terminated_builtin", "literal_printf", "positional_printf", "literal_script",
    "commented_script", "strict_script", "strict_query", "stream_query", "quoted_script",
    "short_script", "arguments", "many_positionals", "getopts", "read_counted",
    "source_args", "eval_dispatch", "check_file", "check_function", "run_file",
    "predicate", "file_predicate", "env_script", "env_file", "env_joined", "env_predicate", "env_state",
    "quoted_fields", "predicate_loop", "strict_header", "parameter_query", "parameter_script",
)

METHODS = {"timed": 10, "blocking": None, "inherited": None}


def invocation(case: str, directory: Path) -> tuple[list[str], bytes]:
    if case == "simple":
        return ["-c", "true"], b""
    if case == "terminated_builtin":
        return ["-c", "true\n"], b""
    if case == "literal_printf":
        command = r'''printf '%s=%02d\n' 'first item' 7 second 23'''
        return ["-c", command], b"first item=07\nsecond=23\n"
    if case == "positional_printf":
        command = r'''printf '<%s>\n' "$0" "$#" "$@"'''
        argv = ["-c", command, "bench", "first item", "", "-e", "*"]
        return argv, b"<bench>\n<4>\n<first item>\n<>\n<-e>\n<*>\n"
    if case == "many_positionals":
        # 4,096 short fields keep argv below Linux's 128 KiB minimum limit
        # even with pointer overhead. NUL framing preserves empty arguments
        # and embedded newlines. Build and verify the bytes outside the timer.
        fields = [
            value
            for i in range(512)
            for value in (
                f"item {i}", "", f"-{i}", f"*?[{i}]", f"$name{i}",
                f"{i}'\"\\", f"line\n{i}", f"中\t{i}%s",
            )
        ]
        expected = b"".join(value.encode("utf-8") + b"\0" for value in fields)
        return ["-c", r'''printf '%s\0' "$@"''', "bench", *fields], expected
    if case == "commented_script":
        source = directory / "commented.jsh"
        source.write_bytes(
            b"#!/usr/bin/env jsh\n# Print an item and a blank line\n\n"
            b"printf '<%s>\\n' 'first item' '' # preserve the empty argument\n"
        )
        return [source.name], b"<first item>\n<>\n"
    if case in ("strict_script", "strict_query"):
        argv, expected = invocation("literal_script" if case == "strict_script" else "stream_query", directory)
        return ["-euo", "pipefail", *argv], expected
    if case == "strict_header":
        source = directory / "report.jsh"
        source.write_bytes(
            b'#!/usr/bin/env jsh\nset -euo pipefail\nprintf "<%s>\\n" "$@"\n'
        )
        return [source.name, "first item", ""], b"<first item>\n<>\n"
    if case in ("parameter_query", "parameter_script"):
        _, expected = invocation("stream_query", directory)
        query = 'from-ndjson --strict -- "$1" | where status -ge "$2" | math sum "$3"'
        args = ["batch.jsonl", "500", "ms"]
        if case == "parameter_script":
            source = directory / "query.jsh"
            source.write_text("#!/usr/bin/env jsh\nset -euo pipefail\n" + query + "\n")
            return [source.name, *args], expected
        return ["-c", query, "query", *args], expected
    if case == "stream_query":
        # Keep input tiny so process startup and query setup dominate.
        (directory / "batch.jsonl").write_bytes(
            b'{"status":503,"ms":4}\n{"ms":90,"status":200}\n'
            b'{"status": 501, "ms": 2, "ms": 3}\n'
        )
        return ["-c", "from-ndjson --strict batch.jsonl | where status -ge 500 | math sum ms"], b"7\n"
    if case == "quoted_script":
        # In double quotes the backslash before n reaches printf intact.
        source = directory / "quoted.jsh"
        source.write_bytes(b'#!/usr/bin/env jsh\nprintf "<%s>\\n" "$@"\n')
        return [source.name, "first item", ""], b"<first item>\n<>\n"
    if case == "literal_script":
        # Keep the file independent of positional expansion to measure the
        # cost of reading and launching a single constant builtin.
        source = directory / "literal.jsh"
        source.write_bytes(b"#!/usr/bin/env jsh\nprintf '<%s>\\n' 'first item' ''\n")
        return [source.name], b"<first item>\n<>\n"
    if case == "short_script":
        return ["-c", 'n=21; ((n *= 2)); test "$n" -eq 42'], b""
    if case in ("predicate", "env_predicate"):
        return ["-c", '[ "$1" -ge 21 ]', "guard", "42"], b""
    if case == "file_predicate":
        (directory / "exists.txt").write_text("present")
        return ["-c", 'test -s "$1"', "guard", "exists.txt"], b""
    if case == "env_script":
        # Read the first and last entries without modifying or splitting them.
        return ["-c", 'echo "$ITEM_0:$ITEM_2047"'], b"value-0:value-2047\n"
    if case == "env_file":
        source = directory / "env.jsh"
        source.write_bytes(b'#!/usr/bin/env jsh\necho "${ITEM_0}:${ITEM_2047}"\n')
        return [source.name], b"value-0:value-2047\n"
    if case == "env_joined":
        # One protected word at the startup lookup limit. Deliberately
        # request the entries in a different order from their environment.
        indices = (2047, 0, 1700, 128, 1023, 16, 64, 512)
        source = directory / "joined.jsh"
        names = ":".join(f"$ITEM_{i}" for i in indices)
        source.write_text(f'#!/usr/bin/env jsh\necho "{names}"\n')
        expected = ":".join(f"value-{i}" for i in indices)
        return [source.name], (expected + "\n").encode()
    if case == "env_state":
        # Assignments still need shell state. Read the same two variables.
        return ["-c", 'x=$ITEM_0; echo "$x:$ITEM_2047"'], b"value-0:value-2047\n"
    if case == "quoted_fields":
        return ["-c", r"""printf '%s\n' "$1:$2/$#" "$@" """, "bench", "first item", ""], (
            b"first item:/2\nfirst item\n\n"
        )
    if case == "predicate_loop":
        return [
            "-c", 'for ((i=0;i<10000;i++)); do [ "$i" -lt 10000 ] || exit 1; done; echo "$i"'
        ], b"10000\n"
    if case == "arguments":
        return ["-c", 'test "$#" -eq 8192', "bench", *(["x" * 24] * 8192)], b""
    if case == "source_args":
        # The sourced file sees the caller's arguments and updates its state.
        (directory / "params.jsh").write_text('((total += $#))\nlast=$1\n')
        script = (
            'total=0; for ((i=0;i<500;i++)); do . ./params.jsh; done; '
            'echo "$total:$last:$#"'
        )
        return ["-c", script, "bench", *(["item"] * 1024)], b"512000:item:1024\n"
    if case == "eval_dispatch":
        # Parse the same case statement on each call, expanding the current
        # loop variable and branching on its value at execution time.
        script = """total=0
program='case $((i % 3)) in
    0) ((total += i));;
    1) ((total -= i));;
    2) ((total += 2 * i));;
    *) exit 1;;
esac'
for ((i=0;i<9000;i++)); do eval "$program"; done
echo "$total"
"""
        expected = sum(i * (1, -1, 2)[i % 3] for i in range(9000))
        return ["-c", script], f"{expected}\n".encode()
    if case == "getopts":
        # Each call consumes one more option from a long positional list.
        script = 'n=0; while getopts a opt; do ((n+=1)); done; echo "$n:$OPTIND"'
        return ["-c", script, "bench", *(["-a"] * 1024)], b"1024:1025\n"
    if case == "read_counted":
        # Count Unicode characters across buffer boundaries and verify the
        # next read starts at exactly the first unconsumed byte.
        text = ("abc雪\n" * 8192).encode()
        (directory / "counted.txt").write_bytes(text + b"tail\n")
        script = (
            '{ read -rN 40960 chunk && read -r next; } < counted.txt || exit 1; '
            'printf "%s<%s>" "$chunk" "$next"'
        )
        return ["-c", script], text + b"<tail>"
    if case == "check_function":
        # A checker retaining the body until '}' would still keep the
        # whole script. Exercise nested lists, pipelines and conditionals.
        source = directory / "function.jsh"
        line = '''  printf '%s\\n' "$1" | cat && : || return 1\n'''
        source.write_text("report() {\n" + line * 10000 + "}\nexit 23\n", encoding="utf-8")
        return ["-n", source.name], b""
    # Each statement consumes its operands. Verify the result on execution,
    # and use the exact same bytes for the syntax check.
    source = directory / "commands.jsh"
    source.write_text(
        "n=0\n" + "((n += 1))\n" * 10000 + 'test "$n" -eq 10000\n', encoding="utf-8"
    )
    argv = ["-n", source.name] if case == "check_file" else [source.name]
    return argv, b""


def deadline(_signal, _frame):
    raise TimeoutError("startup benchmark exceeded its deadline")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--binary", nargs=2, metavar=("LABEL", "PATH"), action="append", required=True
    )
    parser.add_argument(
        "--order-seed", type=int,
        help="randomize which of two binaries runs first, balanced in blocks of four pairs",
    )
    parser.add_argument("--samples", type=int, default=1000)
    parser.add_argument("--case", choices=CASES, action="append")
    parser.add_argument(
        "--method", choices=METHODS,
        help="default: timed and blocking. Use inherited for a blocking wait without rebuilding envp per launch",
    )
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    binaries = {label: Path(path).resolve() for label, path in args.binary}
    if len(binaries) != len(args.binary) or args.samples < 1:
        parser.error("use unique binary labels and a positive number of samples")
    if args.order_seed is not None and len(binaries) != 2:
        parser.error("--order-seed requires exactly two binaries")
    cases = {}
    report = {
        "system": f"{platform.system()} {platform.machine()}",
        "python": platform.python_version(),
        "cpu_affinity": sorted(os.sched_getaffinity(0)),
        **({"order_seed": args.order_seed} if args.order_seed is not None else {}),
        "binary_sha256": {name: file_digest(path) for name, path in binaries.items()},
        "cases": cases,
    }
    # A timed waitpid can poll with exponential backoff after the pipes close.
    # For the blocking control, put one wall-clock limit around the batch so
    # subprocess never has to poll for the individual child to exit.
    signal.signal(signal.SIGALRM, deadline)
    with tempfile.TemporaryDirectory(prefix="jsh-startup-") as tmp:
        # A no-op executable must not qualify as a successful shell.
        for binary in binaries.values():
            check = subprocess.run(
                [binary, "--norc", "-c", 'printf "%s" "$1"; exit 23', "bench", "ready"],
                cwd=tmp, env=environment(Path(tmp)), stdin=subprocess.DEVNULL,
                capture_output=True, timeout=10,
            )
            if (check.returncode, check.stdout, check.stderr) != (23, b"ready", b""):
                parser.error(f"{binary} did not pass the startup sanity check")
        for case in args.case or ["simple"]:
            argv, expected = invocation(case, Path(tmp))
            commands = {k: ([str(v), "--norc", *argv], None) for k, v in binaries.items()}
            extra_env = None
            if case in ("env_script", "env_file", "env_joined", "env_predicate", "env_state"):
                extra_env = {f"ITEM_{i}": f"value-{i}" for i in range(2048)}
            first = None
            if args.order_seed is not None:
                labels = dict(zip(("baseline", "candidate"), binaries, strict=True))
                first = [labels[k] for k in paired_first(args.order_seed, case, args.samples)]
            cases[case] = {}
            for method in ([args.method] if args.method else ("timed", "blocking")):
                timeout = METHODS[method]
                signal.alarm(30 + args.samples * len(commands))
                try:
                    result = direct_startup(
                        Path(tmp), commands, args.samples, timeout=timeout,
                        expected_stdout=expected, first_build=first, extra_env=extra_env,
                        inherit_env=method == "inherited",
                    )
                finally:
                    signal.alarm(0)
                cases[case][method] = result
                for label, times in result["results"].items():
                    print(case, method, label, times["median_ms"], times["p95_ms"], flush=True)
    args.output.write_text(json.dumps(report, separators=(",", ":")) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
