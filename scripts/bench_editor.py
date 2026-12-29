#!/usr/bin/env python3
"""Compare interactive jsh edits on a fresh 80-column, 32-row Linux PTY."""

import argparse
import contextlib
import fcntl
import hashlib
import json
import os
import platform
import pty
import re
import select
import statistics
import struct
import subprocess
import sys
import tempfile
import termios
import time
from pathlib import Path

READY = b"\x1b[?2004h"
SUBMIT = b"\x1b[?2004l"
ENV = dict(PATH="/usr/bin:/bin", TERM="xterm-256color", NO_COLOR="1", LC_ALL="C.UTF-8")
# Each unit contains a known number of editing graphemes. In particular,
# modifiers, combining marks and halfwidth kana can span several code points.
CASES = {
    "ascii": ("a", 1, 1200),
    "mixed": ("a雪", 2, 600),
    "graphemes": ("a雪👍🏽e\u0301ﾊﾟ", 5, 240),
    "scrolled": ("a雪", 2, 3200),
}


def tty_child() -> None:
    os.setsid()
    fcntl.ioctl(0, termios.TIOCSCTTY, 0)


def exchange(fd: int, data: bytes = b"", marker: bytes = READY) -> tuple[bytes, int | None]:
    """Drain redraws while sending the keys, including on partial writes."""
    deadline = time.monotonic() + 15
    out = bytearray()
    submitted = None
    while data or marker:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError(f"PTY timed out waiting for {marker!r}, tail {out[-100:]!r}")
        readable, writable, _ = select.select([fd], [fd] if data else [], [], remaining)
        if writable:
            data = data[os.write(fd, data):]
        if readable and marker:
            chunk = os.read(fd, 65536)
            if not chunk or len(out) + len(chunk) > 16 * 1024 * 1024:
                raise RuntimeError("PTY closed or exceeded 16 MiB before the prompt")
            start = max(0, len(out) - max(len(marker), len(SUBMIT)) + 1)
            out.extend(chunk)
            if submitted is None and out.find(SUBMIT, start) >= 0:
                submitted = time.monotonic_ns()
            if not data and out.find(marker, start) >= 0:
                break
    return bytes(out), submitted


def measure(
    binary: Path, keys: bytes, expected: bytes, env: dict[str, str],
    menu_candidates: int = 0, history_entries: int = 0,
    expected_counts: list[int] | None = None, corrections: int = 0,
) -> tuple[float, float, int]:
    with tempfile.TemporaryDirectory() as home, contextlib.ExitStack() as stack:
        # Prepare the directory outside the measured interval. Equal-length
        # names leave exactly the typed common prefix on the first Tab.
        digits = len(str(menu_candidates - 1))
        for index in range(menu_candidates):
            Path(home, f"demo_{index:0{digits}d}").touch()
        if history_entries:
            # Every fixture is a harmless printf, including false matches.
            prefixes = ("git switch task-", "npm test -- case-", "cargo clippy -p api-",
                        "cargo test 集成-", "make target-")
            with Path(home, ".jsh_history").open("w", encoding="utf-8") as history:
                for i in range(history_entries):
                    history.write(f"printf '%s\\n' '{prefixes[i % len(prefixes)]}{i:04}'\n")
        master, slave = pty.openpty()
        stack.callback(os.close, master)
        with os.fdopen(slave, "rb", buffering=0) as tty:
            fcntl.ioctl(tty, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 80, 0, 0))
            child = subprocess.Popen(
                [binary, "--norc"], env=dict(env, HOME=home), cwd=home,
                preexec_fn=tty_child, stdin=tty, stdout=tty, stderr=tty,
            )
        try:
            os.set_blocking(master, False)
            exchange(master)
            start = time.monotonic_ns()
            output, submitted = exchange(master, keys)
            elapsed = (time.monotonic_ns() - start) / 1e6
            # The title also echoes the submitted command. Check the literal
            # printf output between the command start and success markers.
            result = output.partition(SUBMIT)[2].partition(b"\x1b]133;C")[2]
            result = result.partition(b"\x07")[2].partition(b"\x1b]133;D;0;")
            if submitted is None or not result[1] or result[0] != expected:
                raise RuntimeError(f"{binary} returned unexpected output {result[0][:100]!r}")
            if corrections:
                frames = output.partition(SUBMIT)[0]
                if frames.count(b"clippyz") != corrections or frames.count(b"[0/0]") != corrections:
                    raise RuntimeError(f"{binary} did not render {corrections} search misses")
            if expected_counts is not None:
                # The final selection alone could hide a skipped filter or erase.
                frames = output.partition(SUBMIT)[0]
                counts = [int(n) for n in re.findall(rb"1/(\d+) matches", frames)]
                if counts != expected_counts:
                    raise RuntimeError(f"{binary} returned unexpected menu counts {counts}")
            exchange(master, b"\x04", b"")
            if child.wait(timeout=3):
                raise RuntimeError(f"{binary} exited with status {child.returncode}")
            return round(elapsed, 3), round((submitted - start) / 1e6, 3), len(output)
        finally:
            if child.poll() is None:
                child.kill()
                child.wait()


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", required=True, type=Path)
    parser.add_argument("--candidate", required=True, type=Path)
    parser.add_argument("--samples", type=int, default=10)
    parser.add_argument(
        "--case", action="append",
        choices=(
            *CASES, "completion", "completion-filter",
            "history", "history-correction", "history-arguments",
        ),
        help="repeat to select workloads (default: all four cursor-editing cases)",
    )
    parser.add_argument(
        "--enter", choices=["legacy", "cr", "crlf"], default="legacy",
        help=(
            "legacy sends CR with the default 20 ms wait for an optional LF. "
            "cr declares CR-only input. crlf declares and sends CR followed by LF."
        ),
    )
    parser.add_argument("--output", type=Path, help="write JSON here instead of stdout")
    args = parser.parse_args()
    if args.samples < 1:
        parser.error("--samples must be positive")
    binaries = {"baseline": args.baseline.resolve(), "candidate": args.candidate.resolve()}
    env = dict(ENV)
    if args.enter != "legacy":
        env["JSH_TERMINAL_ENTER"] = args.enter
    enter = b"\r\n" if args.enter == "crlf" else b"\r"
    cases = {}
    report = {
        "system": f"{platform.system()} {platform.machine()}",
        "method": (
            "Alternate fresh 80x32 PTYs. Measure from the first key or paste to the next prompt, "
            "including submission to printf. Cursor edits send 600 Ctrl-B, 100 Right and X. "
            "The optional completion case opens a 1000-file menu, advances 200 times "
            "with Tab and accepts demo_200 with Enter. "
            "The completion-filter case narrows and widens a 4096-file menu "
            "40 times, then filters for 1 and accepts demo_0001. "
            "The optional history case opens Ctrl-R on 10000 entries, types clippy8412 "
            "and accepts the fuzzy match for cargo clippy -p api-8412. "
            "The history-correction case inserts and erases a typo 20 times after clippy. "
            "The history-arguments case completes a quoted argument with two Tabs "
            "against the same 10000 entries and accepts the newest matching value. "
            "The separate submit metric ends at the bracketed-paste disable marker, "
            "before the command, journal writes and next prompt. "
            "Check the full output line and command status after every run."
        ),
        "enter": args.enter,
        "enter_bytes_hex": enter.hex(),
        "warmups_per_binary": 1,
        "samples_per_binary": args.samples,
        "binary_sha256": {k: hashlib.sha256(p.read_bytes()).hexdigest() for k, p in binaries.items()},
        "cases": cases,
    }
    for name in args.case or CASES:
        expected_counts = None
        if name in ("history", "history-correction"):
            corrections = 20 if name == "history-correction" else 0
            keys = b"\x12clippy" + b"z\x7f" * corrections + b"8412" + enter * 2
            expected = b"cargo clippy -p api-8412\r\n"
            workload = {"history_entries": 10000}
            if corrections:
                workload["corrections"] = corrections
        elif name == "history-arguments":
            # First Tab extends the common prefix of the ten most recent
            # matches to 99, the second opens their menu.
            keys = b"\x1b[200~printf '%s\\n' 'cargo clippy -p api-\x1b[201~\t\t" + enter * 2
            expected = b"cargo clippy -p api-9997\r\n"
            workload = {"history_entries": 10000}
        elif name == "completion-filter":
            candidates, cycles = 4096, 40
            keys = (
                b"\x1b[200~printf '%s\\n' demo_\x1b[201~\t"
                + b"0\x7f" * cycles + b"1" + enter * 2
            )
            expected = b"demo_0001\r\n"
            workload = {"menu_candidates": candidates, "filter_cycles": cycles}
            suffixes = [f"{i:04d}" for i in range(candidates)]
            zeros = sum("0" in s for s in suffixes)
            ones = sum("1" in s for s in suffixes)
            expected_counts = [candidates] + [zeros, candidates] * cycles + [ones]
        elif name == "completion":
            keys = b"\x1b[200~printf '%s\\n' demo_\x1b[201~" + b"\t" * 201 + enter * 2
            expected = b"demo_200\r\n"
            workload = {"menu_candidates": 1000, "selection_steps": 200}
        else:
            unit, graphemes, repeat = CASES[name]
            text = unit * repeat
            keys = (
                b"\x1b[200~printf '%s\\n' " + text.encode() + b"\x1b[201~"
                + b"\x02" * 600 + b"\x1b[C" * 100 + b"X" + enter
            )
            trailing, partial = divmod(500, graphemes)
            assert not partial and trailing <= repeat
            expected = (unit * (repeat - trailing) + "X" + unit * trailing + "\r\n").encode()
            workload = {"input_graphemes": repeat * graphemes}
        runs = {key: [] for key in binaries}
        for run in range(args.samples + 1):
            for key in reversed(binaries) if run % 2 else binaries:
                sample = measure(
                    binaries[key], keys, expected, env,
                    workload.get("menu_candidates", 0), workload.get("history_entries", 0),
                    expected_counts, workload.get("corrections", 0),
                )
                if run:
                    runs[key].append(sample)
        cases[name] = {
            **workload,
            "output_sha256": hashlib.sha256(expected).hexdigest(),
        }
        for key, samples in runs.items():
            times, submit_times, sizes = zip(*samples, strict=True)
            cases[name][key] = {
                "median_ms": round(statistics.median(times), 3),
                "median_submit_ms": round(statistics.median(submit_times), 3),
                "median_pty_bytes": statistics.median(sizes),
                "ms": times,
                "submit_ms": submit_times,
                "pty_bytes": sizes,
            }
    data = json.dumps(report, indent=2) + "\n"
    if args.output:
        args.output.write_text(data, encoding="utf-8")
    else:
        sys.stdout.write(data)


if __name__ == "__main__":
    main()
