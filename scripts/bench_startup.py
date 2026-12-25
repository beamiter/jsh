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
    "short_script", "arguments", "many_positionals", "check_file", "check_function", "run_file",
)

METHODS = {"timed": 10, "blocking": None}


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
    if case == "arguments":
        return ["-c", 'test "$#" -eq 8192', "bench", *(["x" * 24] * 8192)], b""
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
    parser.add_argument("--method", choices=METHODS, help="run just one wait method (default: both)")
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
            first = None
            if args.order_seed is not None:
                labels = dict(zip(("baseline", "candidate"), binaries, strict=True))
                first = [labels[k] for k in paired_first(args.order_seed, case, args.samples)]
            cases[case] = {}
            for method, timeout in METHODS.items():
                if args.method and args.method != method:
                    continue
                signal.alarm(30 + args.samples * len(commands))
                try:
                    result = direct_startup(
                        Path(tmp), commands, args.samples, timeout=timeout,
                        expected_stdout=expected, first_build=first,
                    )
                finally:
                    signal.alarm(0)
                cases[case][method] = result
                for label, times in result["results"].items():
                    print(case, method, label, times["median_ms"], times["p95_ms"], flush=True)
    args.output.write_text(json.dumps(report, separators=(",", ":")) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
