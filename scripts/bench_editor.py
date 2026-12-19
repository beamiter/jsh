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


def tty_child() -> None:
    os.setsid()
    fcntl.ioctl(0, termios.TIOCSCTTY, 0)


def exchange(fd: int, data: bytes = b"", marker: bytes = READY) -> bytes:
    """Drain redraws while sending the keys, including on partial writes."""
    deadline = time.monotonic() + 15
    out = bytearray()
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
            start = max(0, len(out) - len(marker) + 1)
            out.extend(chunk)
            if not data and out.find(marker, start) >= 0:
                break
    return bytes(out)


def measure(binary: Path, keys: bytes, expected: bytes) -> tuple[float, int]:
    with tempfile.TemporaryDirectory() as home, contextlib.ExitStack() as stack:
        master, slave = pty.openpty()
        stack.callback(os.close, master)
        with os.fdopen(slave, "rb", buffering=0) as tty:
            fcntl.ioctl(tty, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 80, 0, 0))
            child = subprocess.Popen(
                [binary, "--norc"], env=dict(ENV, HOME=home), cwd=home,
                preexec_fn=tty_child, stdin=tty, stdout=tty, stderr=tty,
            )
        try:
            os.set_blocking(master, False)
            exchange(master)
            start = time.monotonic_ns()
            output = exchange(master, keys)
            elapsed = (time.monotonic_ns() - start) / 1e6
            # The title also echoes the submitted command. Check the literal
            # printf output between the command start and success markers.
            result = output.partition(SUBMIT)[2].partition(b"\x1b]133;C")[2]
            result = result.partition(b"\x07")[2].partition(b"\x1b]133;D;0;")
            if not result[1] or result[0] != expected:
                raise RuntimeError(f"{binary} returned unexpected output {result[0][:100]!r}")
            exchange(master, b"\x04", b"")
            if child.wait(timeout=3):
                raise RuntimeError(f"{binary} exited with status {child.returncode}")
            return round(elapsed, 3), len(output)
        finally:
            if child.poll() is None:
                child.kill()
                child.wait()


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", required=True, type=Path)
    parser.add_argument("--candidate", required=True, type=Path)
    parser.add_argument("--samples", type=int, default=10)
    parser.add_argument("--output", type=Path, help="write JSON here instead of stdout")
    args = parser.parse_args()
    if args.samples < 1:
        parser.error("--samples must be positive")
    binaries = {"baseline": args.baseline.resolve(), "candidate": args.candidate.resolve()}
    cases = {}
    report = {
        "system": f"{platform.system()} {platform.machine()}",
        "method": (
            "Alternate fresh 80x32 PTYs. Measure from bracketed paste to the next prompt, "
            "including 600 Ctrl-B, 100 Right, insertion of X, and submission to printf. "
            "Check the full output line and command status after every run."
        ),
        "warmups_per_binary": 1,
        "samples_per_binary": args.samples,
        "binary_sha256": {k: hashlib.sha256(p.read_bytes()).hexdigest() for k, p in binaries.items()},
        "cases": cases,
    }
    for name, text in [("ascii", "a" * 1200), ("mixed", "a雪" * 600)]:
        keys = (
            b"\x1b[200~printf '%s\\n' " + text.encode() + b"\x1b[201~"
            + b"\x02" * 600 + b"\x1b[C" * 100 + b"X\r"
        )
        expected = (text[:-500] + "X" + text[-500:] + "\r\n").encode()
        runs = {key: [] for key in binaries}
        for run in range(args.samples + 1):
            for key in reversed(binaries) if run % 2 else binaries:
                sample = measure(binaries[key], keys, expected)
                if run:
                    runs[key].append(sample)
        cases[name] = {"output_sha256": hashlib.sha256(expected).hexdigest()}
        for key, samples in runs.items():
            times, sizes = zip(*samples, strict=True)
            cases[name][key] = {
                "median_ms": round(statistics.median(times), 3),
                "median_pty_bytes": statistics.median(sizes),
                "ms": times,
                "pty_bytes": sizes,
            }
    data = json.dumps(report, indent=2) + "\n"
    if args.output:
        args.output.write_text(data, encoding="utf-8")
    else:
        sys.stdout.write(data)


if __name__ == "__main__":
    main()
