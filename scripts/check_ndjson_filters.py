#!/usr/bin/env python3
"""Check NDJSON filters, numeric projections and diagnostics on complete commands.

Uses only the Python standard library. With --baseline, also compare exit
status, stdout and stderr byte for byte. Use regular files for both stdin
and named inputs to place selected bytes on a 64 KiB refill boundary.
With --large-count, also check a million physical lines in a named file.
"""

import argparse
from dataclasses import dataclass
import operator
from pathlib import Path
import re
import subprocess
import tempfile

ACCEPT = '{"地区": "华东", "p": 200, "ms": 91, "p": 503, "ms": -7}\r\n'.encode()
REJECT = '{"地区": "华东", "p": 503, "ms": 17, "p": 200, "ms": -3}\r\n'.encode()
FILTER = "where p -ge 500 | "
SUM = "math sum ms"
SOURCE = "input data.ndjson"


@dataclass(frozen=True)
class Check:
    data: bytes
    tail: str
    expected: int | float | None
    bad_line: int | None = None
    strict: bool = True
    file_only: bool = False


def comparison_cases():
    # Include adjacent integers beyond f64 precision. Give each key its own
    # bit in the sum so that different sets of selected keys cannot collide.
    limit, wide = 1 << 63, 1 << 53
    keys = [-limit, 1 - limit, -wide - 1, -42, -1, 0, 1, 42, 500, 503,
            wide, wide + 1, limit - 2, limit - 1]
    pairs = [(key, 1 << i) for i, key in enumerate(keys) for _ in range(7)]
    data = b"".join(b'{"p": %d, "ms": %d, "ok": true}\r\n' % pair for pair in pairs)

    def check(op, rhs, matches):
        total = sum(ms for key, ms in pairs if matches(key))
        # Every ms is positive. A zero total means math has no samples.
        return Check(data, f"where p '{op}' '{rhs}' | {SUM}", total or None)

    for op, compare in [
        ("-ge", operator.ge), ("-gt", operator.gt), ("-le", operator.le), ("-lt", operator.lt),
        (">=", operator.ge), (">", operator.gt), ("<=", operator.le), ("<", operator.lt),
    ]:
        for rhs in (500, wide + 1, -limit, limit - 1, float(wide), limit):
            # The first integer beyond i64::MAX parses as an exact power of two in f64.
            yield check(op, rhs, lambda key: compare(key, rhs))

    # Equality and substring tests use the displayed integer spelling.
    for rhs in ("01", "+1", "-0", "-42", str(limit - 1), str(wide + 1)):
        for op in ("=", "==", "!="):
            yield check(op, rhs, lambda key: (str(key) == rhs) != (op == "!="))
        yield check("=~", rhs, lambda key: rhs in str(key))


def crossing(row: bytes, cut: int) -> tuple[bytes, int]:
    # A short padding row followed by full rejected rows positions the cut.
    start, end = b'{"p":200,"ms":11,"x":"', b'"}\r\n'
    count, extra = divmod(65536 - cut - len(start) - len(end), len(REJECT))
    prefix = start + b"x" * extra + end + REJECT * count
    # Leave the final accepted row unterminated.
    return prefix + row + ACCEPT * 12 + ACCEPT[:-2], count + 2


def large_count_cases():
    # Each block has two blank lines, eight general records and 990 flat
    # objects. Only the escaped key and p=500..990 pass the filter.
    mixed = (
        b'\n \t\r\nnull\nfalse\n0\n[]\n{}\n{"p":null}\n'
        b'{"p":503,"p":12}\n{"\\u0070":503,"meta":{"n":1}}\n'
    )
    block = mixed + b"".join(b'{"p":%d}\r\n' % i for i in range(1, 991))
    parts = [block] * 1000
    parts[-1] = block.removesuffix(b"\r\n")
    data = b"".join(parts)
    yield Check(data, "count", 998_000, file_only=True)
    yield Check(data, FILTER + "count", 492_000, file_only=True)

    # Damage one repeated layout without changing its width. A second
    # malformed record after recovery must also be skipped in lenient mode.
    parts[749] = block.replace(b":777}", b":077}").replace(b":900}", b":900}junk")
    data = b"".join(parts)
    yield Check(data, "count", None, bad_line=749_787, file_only=True)
    yield Check(data, "count", 997_998, strict=False, file_only=True)
    yield Check(data, FILTER + "count", 491_998, strict=False, file_only=True)


def cases(large_count: bool = False):
    yield from comparison_cases()

    # Both the predicate key and the output key must use their last occurrence.
    data = (ACCEPT * 13 + REJECT * 11) * 3
    for reducer, expected in [
        (SUM, -7 * 39), ("math sum p", 503 * 39), ("count", 39),
        ("math min ms", -7), ("math avg ms", -7),
        ("get p | math sum", 503 * 39), ("get p | count", 39),
    ]:
        yield Check(data, FILTER + reducer, expected)

    # Six additional matches. Missing and null output cells count as rows.
    mixed = (
        b'{"p":501.5,"ms":2.5}\n{"p":"503","ms":"11"}\n'
        b'{"p":501,"ms":null}\n{"p":505}\n{"p":504,"ms":true}\n'
        b'{"\\u0070":503,"ms":-5,"extra":[1,2]}\n'
        b'{"p":null,"ms":1}\n{"p":false,"ms":2}\n{"p":true,"ms":3}\n'
        b'{"p":503,"p":null,"ms":4}\n{"ms":1}\n'
    )
    data = ACCEPT * 13 + mixed + REJECT * 17 + ACCEPT * 4
    yield Check(data, FILTER + "count", 17 + 6)
    yield Check(data, FILTER + SUM, -7 * 17 + 2.5 + 11 + 1 - 5)
    yield Check(data, FILTER + "get p | math sum", 503 * 17 + sum((501.5, 503, 503, 505, 504, 501)))

    # In strict mode a rejected record must still report malformed input.
    for bad in [
        REJECT.replace(b"17", b"01"), REJECT.replace(b"17", b"1e999"),
        REJECT.replace("东".encode(), b"\xff"), REJECT.replace(b"}", b"}junk"),
        REJECT.replace(b"200", b"2e"),
    ]:
        data = ACCEPT * 12 + REJECT * 8 + bad + ACCEPT * 3
        yield Check(data, FILTER + SUM, None, bad_line=21)
        yield Check(data, FILTER + SUM, -7 * 15, strict=False)
        yield Check(data, FILTER + "get p | count", None, bad_line=21)
        yield Check(data, FILTER + "get p | count", 15, strict=False)

    for cut in [
        1, ACCEPT.index("东".encode()) + 1, ACCEPT.index(b"503") + 1,
        ACCEPT.index(b"-7") + 1, len(ACCEPT) - 2, len(ACCEPT) - 1, len(ACCEPT),
    ]:
        data, _ = crossing(ACCEPT, cut)
        yield Check(data, FILTER + SUM, -7 * 14)
        yield Check(data, FILTER + "get p | math sum", 503 * 14)
    bad = REJECT.replace(b"17", b"01")
    for cut in [bad.index(b"01") + 1, len(bad) - 1]:
        data, line = crossing(bad, cut)
        yield Check(data, FILTER + SUM, None, bad_line=line)

    if large_count:
        yield from large_count_cases()


def run(shell: Path, work: Path, command: str, stdin: Path):
    env = {"HOME": str(work), "TMPDIR": str(work), "PATH": "/usr/bin:/bin", "LC_ALL": "C.UTF-8"}
    with stdin.open("rb") as source:
        proc = subprocess.run(
            [shell, "--norc", "-c", command], cwd=work, env=env,
            stdin=source, capture_output=True, timeout=10,
        )
    return proc.returncode, proc.stdout, proc.stderr


def check_result(case: Check, result, label: str) -> None:
    if case.bad_line is not None:
        error = rb"jsh: from-ndjson: line %d, column \d+: (invalid UTF-8|invalid JSON: .+)\n"
        if result[:2] != (1, b"") or not re.fullmatch(error % case.bad_line, result[2]):
            raise SystemExit(f"{label}: expected error on line {case.bad_line}, got {result!r}")
    else:
        expected = ((1, b"", b"math: no numeric values\n") if case.expected is None
                    else (0, f"{case.expected}\n".encode(), b""))
        if result != expected:
            raise SystemExit(f"{label}: expected {expected!r}, got {result!r}")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--jsh", required=True, type=Path)
    parser.add_argument("--baseline", type=Path)
    parser.add_argument("--large-count", action="store_true",
                        help="also verify counting and error recovery over a million lines")
    args = parser.parse_args()
    candidate = args.jsh.resolve(strict=True)
    baseline = args.baseline.resolve(strict=True) if args.baseline else None
    with tempfile.TemporaryDirectory(prefix="jsh-ndjson-filters-") as tmp:
        work = Path(tmp)
        # A named reader must open the file, even when stdin is empty.
        empty = work / "empty"
        empty.touch()
        for count, case in enumerate(cases(args.large_count), 1):
            (work / SOURCE).write_bytes(case.data)
            flags = " --strict" if case.strict else ""
            source = f" -- '{SOURCE}'" if case.file_only or count % 2 == 0 else ""
            stdin = empty if source else work / SOURCE
            header = "set -euo pipefail; " if count % 3 == 2 else ""
            command = f"{header}from-ndjson{flags}{source} | {case.tail}"
            label = f"case {count} ({command})"
            result = run(candidate, work, command, stdin)
            check_result(case, result, label)
            if baseline:
                reference = run(baseline, work, command, stdin)
                if result != reference:
                    raise SystemExit(f"{label}: baseline {reference!r}, candidate {result!r}")
    print(f"{count} NDJSON filter checks passed" + (" and matched baseline" if baseline else ""))


if __name__ == "__main__":
    main()
