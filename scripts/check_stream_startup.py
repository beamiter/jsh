#!/usr/bin/env python3
"""Compare one-shot stream queries with a forced stateful run and a baseline.
Run on Linux with --candidate target/release/jsh --baseline /path/to/previous/jsh.
Each case compares exit status, stdout and stderr. A leading no-op forces
the full shell path without changing stdin, arguments or the final status.
"""
import argparse
from array import array
from collections import Counter
import fcntl
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import termios
import time


def data_cases():
    # Values containing whitespace and shell operators must stay a single
    # argument. A malformed or unsupported suffix must still reach the parser.
    for header in ["", "set -eu; ", "set\t-euo pipefail\n# query\n"]:
        for source in ["'input file.jsonl'", '"$SOURCE"', '"${STEM}.jsonl"',
                       '"${SOURCE}"', '"$PIPE_FILE"', "'pipe | file.jsonl'"]:
            for tail in [
                'where "$2" -ge "$3" | math sum "$1"',
                'where \'p\' -ge "1" | math sum "${KEY}"',
                'where "field name" = "$QUOTED" | count',
                'math sum "$1"; false',
                'math sum "${missing:-n}"',
                'math sum "$1"suffix',
                'math sum "$9"',
                'math bad "$1"',
            ]:
                yield header + f"from-ndjson --strict -- {source} | {tail}", b"", "data"
    for src, rows in [
        ("from-ndjson", b'{"n":2,"p":1}\n{"n":1,"p":"1"}\n'),
        ("from-ndjson --strict", b'{\n'),
        ("from-json --stream", b'[{"n":2,"p":1},{"n":1,"p":"1"}]'),
        ("from-csv", b'n,p\n2,1\n1,1\n'),
    ]:
        # A single-line plain pipeline can bypass AST construction. Check
        # adjacent pipes, invalid stages and limits at either end of the line.
        for template in [
            "{src}|count", "{src} | \twhere p -gt 0|math sum n",
            "{src} | where p -gt | count", "{src} missing|where p -gt 2|math typo n",
            "{src} | math sum n # trailing", "{src} | count ;\n",
            "{src} | count\n;", "{src} | count |", "{src} || count",
            "{src} |& count", "{src} | count && echo ok", "{src} | count; false",
            "{src} | math sum $(echo n)", "{src} | math sum $OTHER",
            "{src} | math sum " + ("x" * 4096),
        ]:
            yield template.format(src=src), rows, "data"
        # Parameter expansion must preserve single fields and the consumer's
        # error order, even with strict options in the program itself.
        for setup in ["", "set -eu; ", "set -euo pipefail\n"]:
            for suffix in [
                '| math sum "$1"', '| math sum "$KEY"', '| math sum "$@"',
                '| math sum "$EMPTY"', '| math sum "$9"', '| math sum "$NOT_SET"',
                '| math sum "${NOT_SET:-n}"', '| math sum "$SHLVL"',
                '| math sum "$OPTIND"', '| math sum "$(echo n)"',
                '| where "$2" -gt "$3" | math sum "$1"',
                '| where "$2" -ge "$3" | math sum "$KEY"',
                '| where "$2" -gt "$3" | math sum "$@"',
                '| where "$2" -ge "$#" | count',
                '| where p = "$QUOTED" | length',
                '-- "$4" | math sum "$1"', '-- "$4" | math bad "$1"',
                '-- "$4" | where "$2" -ge "$NOT_SET" | count',
            ]:
                yield setup + src + " " + suffix, rows, "data"
        for field in ["n", "''", "'zz'", "'x y'", "--help", "--", "'a.*'", "'n[0]'"]:
            for op in ["sum", "avg", "p50", "variance"]:
                yield f"{src} | math {op} {field}", rows, "data"
        for predicate in [
            "p -gt '0'", "p = 1", "p = 01", "p = ''", "p -lt 'bad'",
            "p '>' 0", "'--' == 1", "p '=~' ''", "'p' != false",
        ]:
            for ending in ["count", "length", "math sum n", "math avg n"]:
                yield f"{src} | where {predicate} | {ending}", rows, "data"
        for middle in ["", " | where p -gt 0"]:
            for item in ["", " -", " -- -", " -- --strict", " /dev/null", " ./nonexistent", " missing", " .", " ''"]:
                yield f"{src}{item}{middle} | math sum n", rows, "data"
        for ending in ["count", "length", "math sum", "math min n", "math avg n"]:
            for payload in [
                b"", b"\n", b"\xff", b"{}\r\n", b"[]", b"1\n2\n", b"0.1e999\n",
                b"9223372036854775807\n1\n", b'{"x":1}\ninvalid\n',
            ]:
                yield f"{src} | {ending}", payload, "data"


def io_cases():
    for src, rows in [
        ("from-ndjson", b'{"n":3}\n'),
        ("from-csv", b"n\n3\n"),
        ("from-json --stream", b'[{"n":3}]'),
    ]:
        for ending in ["count", "math sum n", "where n -ge 1 | math sum n"]:
            for mode in ("epipe", "full", signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
                yield f"{src} | {ending}", rows, mode


def wait_for_input(child):
    # A time-based delay can deliver a signal before the shell even starts.
    # Leave a partial record open and wait for the reader to take the byte.
    child.stdin.write(b" ")
    child.stdin.flush()
    pending = array("i", [0])
    deadline = time.monotonic() + 5
    while True:
        fcntl.ioctl(child.stdin, termios.FIONREAD, pending)
        if not pending[0]:
            return
        if child.poll() is not None or time.monotonic() >= deadline:
            raise RuntimeError(f"reader did not consume stdin for {child.args!r}")
        time.sleep(.002)


def run(shell, query, rows, mode, work, full):
    env = {"HOME": work, "PATH": ".", "LC_ALL": "C.UTF-8"}
    env.update(KEY="n", EMPTY="", QUOTED="1*[a] b", SOURCE="input file.jsonl",
               STEM="input file", PIPE_FILE="pipe | file.jsonl")
    argv = [shell, "-c", query, "fixture", "n", "p", "1", "-missing [*]"]
    if mode == "data":
        result = subprocess.run(argv, input=rows, cwd=work, capture_output=True,
                                timeout=5, env=env)
        return result.returncode, result.stdout, result.stderr

    dest = full if mode == "full" else subprocess.PIPE
    with subprocess.Popen(argv, stdin=subprocess.PIPE, stdout=dest, stderr=subprocess.PIPE,
                          start_new_session=True, cwd=work, env=env) as child:
        try:
            if mode == "epipe":
                child.stdout.close()
                child.stdout = None
            if isinstance(mode, signal.Signals):
                wait_for_input(child)
                child.send_signal(mode)
                # EOF must not be necessary to interrupt the blocked reader.
                child.wait(timeout=5)
                rows = None
            out, err = child.communicate(rows, timeout=5)
            return child.returncode, out, err
        except BaseException:
            child.kill()
            child.wait()
            raise


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate", required=True, type=Path)
    parser.add_argument("--baseline", required=True, type=Path)
    parser.add_argument("--group", choices=["data", "io", "all"], default="all")
    args = parser.parse_args()
    candidate, baseline = args.candidate.resolve(strict=True), args.baseline.resolve(strict=True)
    totals, against_state, against_base = Counter(), Counter(), Counter()
    with tempfile.TemporaryDirectory(prefix="jsh-standalone-diff-") as work, open("/dev/full", "wb") as full:
        for name in ("input file.jsonl", "pipe | file.jsonl"):
            Path(work, name).write_bytes(
                b'{"n":2,"p":1,"field name":"1*[a] b"}\n{"p":0,"n":12}\n'
            )
        for group, cases in [("data", data_cases()), ("io", io_cases())]:
            if args.group not in ("all", group):
                continue
            for query, rows, mode in cases:
                outputs = [
                    run(shell, script, rows, mode, work, full)
                    for shell, script in [
                        (candidate, query),
                        (candidate, ":; " + query),
                        (baseline, query),
                    ]
                ]
                direct, stateful, previous = outputs
                if isinstance(mode, signal.Signals) and direct != (128 + mode, b"", b""):
                    raise AssertionError(f"{query} interrupted by {mode.name} yielded {direct!r}")
                totals[group] += 1
                against_state[group] += direct != stateful
                against_base[group] += direct != previous
                if direct != stateful or direct != previous:
                    print(f"{group} mode={mode!r} query={query!r} input={rows!r}")
                    print(f"  direct={direct!r} stateful={stateful!r} previous={previous!r}")
            print(f"{group} total={totals[group]} stateful_diff={against_state[group]} baseline_diff={against_base[group]}", flush=True)
    return int(any(against_state.values()) or any(against_base.values()))


if __name__ == "__main__":
    sys.exit(main())
