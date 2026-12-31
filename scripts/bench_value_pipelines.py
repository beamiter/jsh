#!/usr/bin/env python3
"""Compare local jsh builds or compare jsh and Nu on deterministic workloads.

Run on Linux. The default timer includes GNU time. Use --direct-wait to
launch the shell directly and collect context switches instead of peak RSS.
Every mode checks the output digest. No network or third-party modules.
"""

from __future__ import annotations

import argparse
import contextlib
import hashlib
import heapq
import json
import os
import platform
import random
import resource
import shutil
import signal
import statistics
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass
from pathlib import Path

GNU_TIME = Path(os.environ.get("GNU_TIME", "/usr/bin/time")).resolve()


def digest(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def file_digest(path: Path) -> str:
    result = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            result.update(chunk)
    return result.hexdigest()


def pretty(value: object) -> str:
    return digest((json.dumps(value, indent=2, ensure_ascii=False) + "\n").encode())


def number(n: int) -> str:
    return digest(f"{n}\n".encode())


@dataclass(frozen=True)
class Case:
    command: str
    expected: str
    stdin: str | None = None
    saved: str | None = None
    # Explicit opt-in readers have a separate invocation, possibly with
    # the fixture on stdin instead of a named file.
    candidate_command: str | None = None
    candidate_stdin: str | None = None


def fixtures(directory: Path, n: int) -> dict[str, Case]:
    """Build both compressed and pretty reference bytes without storing a table."""
    full_json = hashlib.sha256(b"[\n")
    with (
        (directory / "events.ndjson").open("wb") as lines,
        (directory / "events.json").open("wb") as document,
        (directory / "events.csv").open("wb") as csv,
    ):
        document.write(b"[")
        csv.write(b"n,v,tag\n")
        for i in range(n):
            line = b'{"n":%d,"v":true,"tag":"text"}' % i
            lines.write(line + b"\n")
            document.write((b"," if i else b"") + line)
            csv.write(b"%d,true,text\n" % i)
            if i:
                full_json.update(b",\n")
            full_json.update(b'  {\n    "n": %d,\n    "v": true,\n    "tag": "text"\n  }' % i)
        document.write(b"]\n")
    full_json.update(b"\n]\n")

    scores = heapq.nlargest(5, (i * 48271 % 2147483647 for i in range(1, n + 1)))
    top = [{"score": value} for value in scores]
    first = [{"n": i, "v": True, "tag": "text"} for i in range(5)]
    last = [{"n": i, "v": True, "tag": "text"} for i in range(n - 1, n - 6, -1)]
    middle = n // 2
    after = [{"n": i, "v": True, "tag": "text"} for i in range(middle, min(n, middle + 5))]
    before = [{"n": i, "v": True, "tag": "text"} for i in range(max(0, middle - 5), middle)]
    regex_rows = min(n, 20000)
    total = n * (n - 1) // 2
    threshold = n // 3
    filtered = number(total - threshold * (threshold + 1) // 2)
    return {
        "startup": Case("true", digest(b"")),
        "arithmetic_loop": Case(
            'total=0; for ((i=1;i<=50000;i++)); do ((total+=i)); done; echo "$total"',
            number(50000 * 50001 // 2),
        ),
        "function_loop": Case(
            'f(){ local x=$1; }; for ((i=0;i<50000;i++)); do f "$i"; done; echo "$i"',
            number(50000),
        ),
        "function_dispatch": Case(
            r"""op() {
    case "$1" in
        add) ((total += $2));;
        subtract) ((total -= $2));;
        scale) ((total *= $2));;
        reset) total=0;;
        show) printf '%s\n' "$total";;
        *) return 2;;
    esac
}
total=0
for ((i=1;i<=20000;i++)); do op add "$i"; done
op show""",
            number(20000 * 20001 // 2),
        ),
        "each_sum": Case(
            f"range 1..{5 * n} | each {{|n| $n * 2}} | math sum", number(5 * n * (5 * n + 1))
        ),
        "parallel_sum": Case(
            f"range 1..{5 * n} | par-each -t 4 {{|n| $n * 2}} | math sum",
            number(5 * n * (5 * n + 1)),
        ),
        "parallel_compound": Case(
            f"range 1..{5 * n} | par-each -t 4 {{|n| $n * 2 + 1}} | math sum",
            number(5 * n * (5 * n + 2)),
        ),
        "parallel_branch": Case(
            f"range 1..{5 * n} | par-each -t 4 {{|n| $n * 2 + $n}} | math sum",
            number(3 * (5 * n) * (5 * n + 1) // 2),
        ),
        "parallel_prefix": Case(
            f"range 1..{n} | par-each -t 4 {{|n| $n * 2}} | take 5 | to-json",
            pretty([2, 4, 6, 8, 10]),
        ),
        "unique_prefix": Case(
            f"range 1..{n} | each {{|n| $n % 127}} | unique | take 5 | to-json",
            pretty([1, 2, 3, 4, 5]),
        ),
        "stable_top_five": Case(
            f"range 1..{n} | each {{|n| $n * 48271 % 2147483647}}"
            " | wrap score | sort-by -r score | take 5 | to-json",
            pretty(top),
        ),
        "full_sort": Case(f"range 1..{n} | sort -r | count", number(n)),
        "regex_replace": Case(
            f'range 1..{regex_rows} | wrap n | format "abc{{n}}"'
            ' | str replace -r "[0-9]+" "hi" | unique -c | to-json',
            pretty([{"value": "abchi", "count": regex_rows}]),
        ),
        **{
            name: Case(
                f"{reader} | where n -gt {threshold} | get n | math sum", filtered, source
            )
            for name, reader, source in [
                ("ndjson_filtered_sum", "from-ndjson", "events.ndjson"),
                ("json_filtered_sum", "from-json", "events.json"),
                ("json_stream_filtered_sum", "from-json --stream", "events.json"),
                ("csv_filtered_sum", "from-csv", "events.csv"),
            ]
        },
        "ndjson_top_five": Case(
            "from-ndjson | sort-by -r n | take 5 | to-json", pretty(last), "events.ndjson"
        ),
        "projected_top_five": Case(
            "from-ndjson | sort-by n | reverse | select n | take 5 | to-json",
            pretty([{"n": row["n"]} for row in last]),
            "events.ndjson",
        ),
        "text_prefix": Case(
            "lines | take 5 | to-json",
            pretty([json.dumps(row, separators=(",", ":")) for row in first]),
            "events.ndjson",
        ),
        "text_count": Case("lines | count", number(n), "events.ndjson"),
        "ndjson_stream_sum": Case(
            "from-ndjson --strict | math sum n", number(total), "events.ndjson"
        ),
        "ndjson_file_count": Case("from-ndjson --strict events.ndjson | count", number(n)),
        "open_json_filtered_sum": Case(
            f"open events.json | where n -gt {threshold} | get n | math sum", filtered
        ),
        "open_ndjson_filtered_sum": Case(
            f"open events.ndjson | where n -gt {threshold} | get n | math sum", filtered
        ),
        "json_columns": Case("from-json events.json | columns | to-json", pretty(list(first[0]))),
        "ndjson_values": Case(
            "from-ndjson --strict events.ndjson | values | to-json", pretty(list(first[0].values()))
        ),
        "ndjson_sorted_values": Case(
            "from-ndjson --strict events.ndjson | sort-by -r n | values | to-json",
            pretty(list(last[0].values())),
        ),
        "open_json_head": Case("open events.json | take 5 | to-json", pretty(first)),
        "open_json_filtered_head": Case(
            f"open events.json | where n -ge {middle} | take 5 | to-json", pretty(after)
        ),
        "open_json_filtered_tail": Case(
            f"open events.json | where n -lt {middle} | last 5 | to-json", pretty(before)
        ),
        "json_stream_count": Case("from-json --stream events.json | count", number(n)),
        "ndjson_save_json": Case(
            "from-ndjson | save saved.json", full_json.hexdigest(), "events.ndjson", "saved.json"
        ),
        "ndjson_to_csv": Case(
            "from-ndjson | to-csv", file_digest(directory / "events.csv"), "events.ndjson"
        ),
        "ndjson_roundtrip": Case(
            "from-ndjson --strict | to-ndjson",
            file_digest(directory / "events.ndjson"),
            "events.ndjson",
        ),
        "csv_count": Case("from-csv events.csv | count", number(n)),
        "csv_named_sum": Case("from-csv events.csv | math sum n", number(total)),
        "csv_tail_count": Case(f"from-csv events.csv | last {n - 1} | length", number(n - 1)),
        "ndjson_tail_count": Case(
            f"from-ndjson --strict | last {n - 1} | count", number(n - 1), "events.ndjson"
        ),
        "json_document_sum": Case("from-json | math sum n", number(total), "events.json"),
        "json_document_median": Case(
            "from-json | math median n | to-json",
            pretty([(n - 1) // 2 if n % 2 else (n - 1) / 2]),
            "events.json",
        ),
        "json_document_product": Case("from-json | math product v", number(1), "events.json"),
        "json_file_count": Case("from-json events.json | count", number(n)),
        "json_document_head": Case("from-json | take 5 | to-json", pretty(first), "events.json"),
        "json_document_tail": Case(
            "from-json | last 5 | to-json", pretty(last[::-1]), "events.json"
        ),
        "json_stream_stdin": Case("from-json --stream | math sum n", number(total), "events.json"),
        "json_stream_sum": Case(
            "from-json | math sum n",
            number(total),
            "events.json",
            candidate_command="from-json --stream | math sum n",
            candidate_stdin="events.json",
        ),
        "json_array_prefix": Case(
            "from-json | take 5 | to-json",
            pretty(first),
            "events.json",
            candidate_command="from-json --stream events.json | take 5 | to-json",
        ),
        "csv_sum": Case("from-csv | math sum n", number(total), "events.csv"),
        "csv_file_sum": Case(
            "from-csv | math sum n",
            number(total),
            "events.csv",
            candidate_command="from-csv events.csv | math sum n",
        ),
    }


def json_slice_case(directory: Path, n: int, layout: str, *, tail: bool = False) -> Case:
    # Keep the row count and selection size fixed. Exercise more than one
    # layout and place a decoder change inside or before the selected tail.
    path = directory / f"head-{layout}.json"
    expected = []
    selected = range(n - 5, n) if tail else range(5)
    rng = random.Random(9324)
    with path.open("wb") as out:
        out.write(b"[")
        for i in range(n):
            if layout == "mixed":
                row = b'{"n":%d,"v":%s,"tag":"%04d"}' % (
                    i, b"false" if i % 2 else b"true", (i * 7919) % 10_000
                )
            elif layout == "variable":
                # More widths than the two adjacent layouts can retain.
                row = b'{"n":%d,"v":true,"tag":"%s"}' % (i, "行".encode() * (1 + i * 7 % 17))
            elif layout == "labels":
                # Both the bytes and the width change between records.
                label = chr(0x4e00 + i % 5000).encode() * rng.randrange(1, 28)
                row = b'{"n":%d,"v":true,"tag":"%s"}' % (i, label)
            elif layout == "irregular":
                label = rng.choice(["👍", "龍", "Ü", "b"]).encode() * rng.randrange(1, 24)
                row = b'{"n":%d,"v":true,"tag":"%s"}' % (i, label)
            elif layout == "nonfirst":
                row = b'{"v":true,"n":%d,"tag":"text"}' % i
            elif (
                (layout == "escaped" and i == n - 2)
                or (layout == "early" and i == 3)
                # The sixth row starts validation after the prefix fills.
                or (layout == "sixth" and i == 5)
                or (layout == "intermittent" and i % 4096 == 5)
                or layout == "dense"
            ):
                row = br'{"n":%d,"v":true,"tag":"te\u0078t"}' % i
            elif layout == "exponent" and i == n // 2:
                row = b'{"n":%d,"v":true,"tag":1.25e-2}' % i
            elif layout == "nested" and i == n - 2:
                row = b'{"n":%d,"v":true,"tag":{"nested":[1,null]}}' % i
            else:
                row = b'{"n":%d,"v":true,"tag":"text"}' % i
            if i in selected:
                expected.append(json.loads(row))
            out.write((b"," if i else b"") + row)
        out.write(b"]\n")
    verb = "last" if tail else "take"
    return Case(f"open {path.name} | {verb} 5 | to-json", pretty(expected))


def wide_record_cases(directory: Path, n: int) -> dict[str, Case]:
    # Drop alternating columns. Check both surviving values and header order.
    columns = [f"f{i}" for i in range(128)]
    expected = hashlib.sha256((",".join(columns[1::2]) + "\n").encode())
    selected = hashlib.sha256(b"f127,f1,f64\n")
    renamed = columns.copy()
    renamed[64] = "updated"
    rename_digest = hashlib.sha256((",".join(renamed) + "\n").encode())
    with (directory / "reject.csv").open("w", encoding="ascii") as stream:
        stream.write(",".join(columns) + "\n")
        for i in range(min(n, 10_000)):
            row = [str(i + j) for j in range(len(columns))]
            stream.write(",".join(row) + "\n")
            selected.update(f"{row[127]},{row[1]},{row[64]}\n".encode())
            rename_digest.update((",".join(row) + "\n").encode())
            expected.update((",".join(row[1::2]) + "\n").encode())
    args = " ".join(columns[::2])
    return {
        "reject_wide": Case(f"from-csv reject.csv | reject {args} | to-csv", expected.hexdigest()),
        "select_wide": Case("from-csv reject.csv | select f127 f1 f64 | to-csv", selected.hexdigest()),
        "rename_wide": Case("from-csv reject.csv | rename f64 updated | to-csv", rename_digest.hexdigest()),
    }


def wide_csv_export(directory: Path, n: int) -> Case:
    # Keep the input and independent reference bounded even on million-row runs.
    columns = [f"field_{i}" for i in range(12)]
    expected = hashlib.sha256((",".join(columns) + "\n").encode())
    with (directory / "metrics.jsonl").open("wb") as stream:
        for i in range(min(n, 100_000)):
            values = range(i, i + len(columns))
            record = dict(zip(columns, values, strict=True))
            stream.write(json.dumps(record, separators=(",", ":")).encode() + b"\n")
            expected.update((",".join(map(str, values)) + "\n").encode())
    return Case("from-ndjson --strict metrics.jsonl | to-csv", expected.hexdigest())


def shuffled_records(directory: Path, n: int, fmt: str = "ndjson") -> Case:
    """Sort a shuffled permutation so natural runs cannot dominate the comparison."""
    scores = list(range(n))
    random.Random(83022).shuffle(scores)
    expected = hashlib.sha256()
    reader, path = {
        "ndjson": ("from-ndjson --strict", "scores.jsonl"),
        "json": ("from-json", "scores.json"),
        "csv": ("from-csv", "scores.csv"),
    }[fmt]
    with (directory / path).open("wb") as stream:
        if fmt == "json":
            stream.write(b"[")
        elif fmt == "csv":
            stream.write(b"score\n")
        for i, score in enumerate(scores):
            if fmt == "json" and i:
                stream.write(b",")
            stream.write((b"%d\n" if fmt == "csv" else b'{"score":%d}\n') % score)
            expected.update(f"{i}\n".encode())
        if fmt == "json":
            stream.write(b"]\n")
    return Case(
        f"{reader} {path} | sort-by score | get score | to-ndjson",
        expected.hexdigest(),
    )


def order_statistics(n: int, ranks: list[int]) -> Case:
    """The shuffled scores are a permutation of zero through n - 1."""
    median = n // 2 if n % 2 else (n - 1) / 2
    expected = {"median_score": median}
    fields = ["median score"]
    for rank in ranks:
        expected[f"p{rank}_score"] = max(0, (n * rank + 99) // 100 - 1)
        fields.append(f"p{rank} score")
    return Case(
        "from-json scores.json | summarize " + " ".join(fields) + " | to-json",
        pretty([expected]),
    )


def floating_totals(directory: Path, n: int) -> dict[str, Case]:
    """Binary fractions give the old and new builds identical expected output."""
    with (
        (directory / "fractions.jsonl").open("wb") as stream,
        (directory / "fractions.csv").open("wb") as table,
        (directory / "mixed.jsonl").open("wb") as mixed,
    ):
        table.write(b"n\n")
        for i in range(n):
            stream.write(b'{"n":%d.25}\n' % i)
            table.write(b"%d.25\n" % i)
            mixed.write((b'{"n":%d.5}\n' if i % 2 else b'{"n":%d}\n') % i)

    def quarters(value: int) -> str:
        whole, fraction = divmod(value, 4)
        suffix = ("", ".25", ".5", ".75")[fraction]
        return digest(f"{whole}{suffix}\n".encode())

    total = 2 * n * (n - 1)
    return {
        "ndjson_float_sum": Case(
            "from-ndjson --strict | math sum n", quarters(total + n), "fractions.jsonl"
        ),
        "ndjson_mixed_sum": Case(
            "from-ndjson --strict | math sum n", quarters(total + 2 * (n // 2)), "mixed.jsonl"
        ),
        "csv_float_mean": Case(
            "from-csv | math avg n", quarters(2 * n - 1), "fractions.csv"
        ),
    }


def wide_json_array(directory: Path, n: int) -> Case:
    # Keep this fixture below 32 MiB even for the million-row runs.
    count = min(n, 30_000)
    padding = b"x" * 1024
    with (directory / "wide.json").open("wb") as stream:
        stream.write(b"[")
        for i in range(count):
            stream.write((b"," if i else b"") + b'{"n":%d,"text":"%s"}' % (i, padding))
        stream.write(b"]\n")
    return Case("from-json --stream wide.json | math sum n", number(count * (count - 1) // 2))


def grouped_summary(directory: Path, n: int, *, as_array: bool = False) -> Case:
    # Derive each group's count, sum and extrema from its arithmetic progression.
    path = "services.json" if as_array else "services.jsonl"
    with (directory / path).open("wb") as stream:
        if as_array:
            stream.write(b"[")
        for i in range(n):
            if as_array and i:
                stream.write(b",")
            stream.write(b'{"service":"s%d","n":%d}\n' % (i % 32, i))
        if as_array:
            stream.write(b"]\n")
    expected = []
    for first in range(min(32, n)):
        count = (n - 1 - first) // 32 + 1
        last = first + 32 * (count - 1)
        expected.append(
            {
                "service": f"s{first}",
                "count": count,
                "sum_n": (first + last) * count // 2,
                "min_n": first,
                "max_n": last,
            }
        )
    reader = "from-json" if as_array else "from-ndjson --strict"
    return Case(
        f"{reader} | summarize --by service count sum n min n max n | to-json",
        pretty(expected),
        path,
    )


CHANGING_LAYOUTS = (
    b'{"service":"s0","status":200,"ms":%d,"region":"r0"}',
    b'{"ms": %d, "trace": true, "status": 503, "service": "s1"}',
    b'{"ms":-1,"status":200,"service":"s2","ms":%d,"region":"r2"}',
    b'{"status": 503,"ms": -1, "trace": null,"service":"s3","ms": %d}',
)


def changing_layouts(directory: Path, n: int) -> dict[str, Case]:
    """Sum ms over four rotating layouts, with identical rows in both formats.

    Change key order, separator spacing and optional fields every row. Stick
    to compact or single-space separators understood by both readers. In
    two layouts the first ms is a decoy and the final occurrence must win.
    """
    with (
        (directory / "changing.json").open("wb") as array,
        (directory / "changing.jsonl").open("wb") as lines,
    ):
        array.write(b"[")
        for i in range(n):
            row = CHANGING_LAYOUTS[i % len(CHANGING_LAYOUTS)] % i
            array.write((b"," if i else b"") + row)
            lines.write(row + b"\n")
        array.write(b"]\n")

    expected = number(n * (n - 1) // 2)
    return {
        "json_changing_layout_sum": Case("from-json | math sum ms", expected, "changing.json"),
        "ndjson_changing_layout_sum": Case(
            "from-ndjson --strict | math sum ms", expected, "changing.jsonl"
        ),
    }


def irregular_layouts(directory: Path, n: int) -> Case:
    """Shuffle each group of four to preserve the rotating case's layout mix.

    Each full group has two duplicate ms fields. The final value is always
    the row number, so the expected sum is independent of the shuffle.
    """
    rng = random.Random(83022)
    layouts = list(CHANGING_LAYOUTS)
    with (directory / "irregular.jsonl").open("wb") as stream:
        for i in range(n):
            slot = i % len(layouts)
            if slot == 0:
                rng.shuffle(layouts)
            stream.write(layouts[slot] % i + b"\n")
    return Case("from-ndjson --strict | math sum ms", number(n * (n - 1) // 2), "irregular.jsonl")


def spaced_metrics(directory: Path, n: int) -> dict[str, Case]:
    """Flat UTF-8 records with the default JSON separators used by Python."""
    with (
        (directory / "spaced.json").open("wb") as array,
        (directory / "spaced.jsonl").open("wb") as lines,
    ):
        array.write(b"[")
        for i in range(n):
            row = ('{"service": "华东%d", "status": %d, "ms": %d, "region": "r%d"}'
                   % (i % 16, 503 if i % 5 == 0 else 200, i, i % 3)).encode()
            array.write((b", " if i else b"") + row)
            lines.write(row + b"\n")
        array.write(b"]\n")

    return {
        f"{label}_spaced_sum": Case(
            f"{reader} | where status -ge 500 | math sum ms", number(sum(range(0, n, 5))), path
        )
        for label, reader, path in (
            ("json", "from-json", "spaced.json"),
            ("json_stream", "from-json --stream", "spaced.json"),
            ("ndjson", "from-ndjson --strict", "spaced.jsonl"),
        )
    }


def histogram(indices: range) -> str:
    """Expected service frequencies, preserving insertion order on ties."""
    counts = {}
    for i in indices:
        key = f"s{i % 16}"
        counts[key] = counts.get(key, 0) + 1
    largest = max(counts.values())
    return pretty([
        {"value": key, "count": count, "freq": count / len(indices),
         "bar": "*" * int(count / largest * 30 + 0.5)}
        for key, count in sorted(counts.items(), key=lambda item: -item[1])
    ])


def filtered_metrics(directory: Path, n: int) -> dict[str, Case]:
    """Selective and unfiltered queries on records with several changing columns."""
    with (
        (directory / "requests.json").open("wb") as array,
        (directory / "requests.jsonl").open("wb") as lines,
        (directory / "requests.csv").open("wb") as table,
    ):
        array.write(b"[")
        table.write(b"service,status,ms,region\n")
        for i in range(n):
            values = i % 16, 503 if i % 5 == 0 else 200, i, i % 3
            row = b'{"service":"s%d","status":%d,"ms":%d,"region":"r%d"}' % values
            array.write((b"," if i else b"") + row)
            lines.write(row + b"\n")
            table.write(b"s%d,%d,%d,r%d\n" % values)
        array.write(b"]\n")

    selected = range(0, n, 5)
    all_services = histogram(range(n))
    errors = histogram(selected)
    groups = {}
    for i in selected:
        key = f"s{i % 16}"
        group = groups.setdefault(key, {"service": key, "count": 0, "sum_ms": 0, "max_ms": 0})
        group["count"] += 1
        group["sum_ms"] += i
        group["max_ms"] = i
    queries = {}
    for label, reader, source in (
        ("json", "from-json", "requests.json"),
        ("json_stream", "from-json --stream", "requests.json"),
        ("ndjson", "from-ndjson --strict", "requests.jsonl"),
        ("csv", "from-csv", "requests.csv"),
    ):
        # Service and region change on every row, before and after ms.
        # Include every row in the numeric reduction.
        if label in {"ndjson", "json"}:
            queries[f"{label}_dynamic_sum"] = Case(
                f"{reader} | math sum ms", number(n * (n - 1) // 2), source
            )
        if label == "ndjson":
            queries["ndjson_dynamic_file_sum"] = Case(
                f"{reader} {source} | math sum ms", number(n * (n - 1) // 2)
            )
        prefix = f"{reader} | where status -ge 500"
        queries[f"{label}_histogram"] = Case(
            f"{reader} | histogram service | to-json", all_services, source
        )
        queries[f"{label}_filtered_histogram"] = Case(
            f"{prefix} | histogram service | to-json", errors, source
        )
        queries[f"{label}_cross_sum"] = Case(
            f"{prefix} | math sum ms", number(sum(selected)), source
        )
        queries[f"{label}_get_sum"] = Case(
            f"{prefix} | get ms | math sum", number(sum(selected)), source
        )
        # A strict get might need the original keys for a singleton.
        # Locate the last row without allocating all preceding records.
        queries[f"{label}_late_get_sum"] = Case(
            f"{reader} | where ms -ge {n - 1} | get status | math sum",
            number(503 if (n - 1) % 5 == 0 else 200),
            source,
        )
        queries[f"{label}_optional_get_sum"] = Case(
            f"{prefix} | get --optional ms | math sum", number(sum(selected)), source
        )
        queries[f"{label}_filtered_groups"] = Case(
            f"{prefix} | summarize --by service count sum ms max ms | to-json",
            pretty(list(groups.values())), source,
        )
    return queries


# Exercise alternating layouts and values that require the regular reader.
# Use a fixed pair of records so the expected reduction is independent
# of both implementations, including when the row count is odd.
ARRAY_CONTROLS = {
    "json_stream_text_count": (
        b'{"n":"' + b'0' * 384 + b'42","p":500}', b'{"n":"' + b'0' * 384 + b'42","p":500}',
        "get -i n | count", 1, 1,
    ),
    "json_stream_mixed_count": (
        b'["text",true,false,null,{},{"n":123}]', b'0.125', "length", 1, 1,
    ),
    "json_stream_escaped_count": (
        br'{"k":{"v":"escaped\ntext"}}', br'["\u2603",{"p":-5}]', "count", 1, 1,
    ),
    "json_stream_nested_count": (
        b'{"k":{"t":[1,0,2]},"n":47}', b'{"k":[null,"xyz"],"n":1}',
        "count", 1, 1,
    ),
    "json_stream_quoted_sum": (
        b'{"k":"red","n":"142","p":"201"}', b'{"k":"blu","n":"768","p":"501"}',
        "math sum n", 142, 768,
    ),
    "json_stream_alternating_sum": (
        b'{"k":"red","n":142,"p":201}', b'{"n":432,"k":"blu","p":501}',
        "where p -ge 500 | math sum n", 0, 432,
    ),
}


def array_control(work: Path, rows: int, name: str) -> Case:
    first, second, consumer, a, b = ARRAY_CONTROLS[name]
    if name == "json_stream_text_count":
        rows = min(rows, 80000)
    path = work / f"{name}.json"
    with path.open("wb") as output:
        output.write(b"[")
        for i in range(rows):
            if i:
                output.write(b",")
            output.write(second if i % 2 else first)
        output.write(b"]\n")
    total = (rows // 2) * (a + b) + (rows % 2) * a
    return Case(f"from-json --stream {path.name} | {consumer}", number(total))


def references(cases: dict[str, Case], n: int) -> dict[str, list[str]]:
    """Local reference invocations with exactly the same expected output bytes."""
    return {
        **{
            name: ["bash", "--noprofile", "--norc", "-c", cases[name].command]
            for name in (
                "startup", "arithmetic_loop", "function_loop", "function_dispatch",
                "assignment_loop", "prefix_loop", "prefix_read", "read_wide", "array_presence",
                "mapfile_lines", "mapfile_verbatim", "mapfile_verbatim_unterminated",
                "mapfile_load", "mapfile_counted", "mapfile_skip",
                "mapfile_index", "mapfile_distributed", "mapfile_nul_output",
                "array_basenames", "unicode_slice", "compgen_directories", "dirs_index",
            )
            if name in cases
        },
        "ndjson_spaced_sum": [
            "jq", "-n", "reduce (inputs | select(.status >= 500)) as $r (0; . + $r.ms)",
        ],
        "json_spaced_sum": [
            "jq", "reduce (.[] | select(.status >= 500)) as $r (0; . + $r.ms)",
        ],
        "ndjson_filtered_sum": [
            "jq",
            "-n",
            f"reduce (inputs | select(.n > {n // 3})) as $r (0; . + $r.n)",
        ],
        "json_filtered_sum": [
            "jq", f"reduce (.[] | select(.n > {n // 3})) as $r (0; . + $r.n)"
        ],
        "open_json_head": ["jq", ".[:5]", "events.json"],
        "open_json_filtered_head": [
            "jq", f"[limit(5; .[] | select(.n >= {n // 2}))]", "events.json",
        ],
        "open_json_filtered_tail": [
            "jq", f"map(select(.n < {n // 2})) | .[-5:]", "events.json",
        ],
        "json_columns": ["jq", ".[0] | keys_unsorted", "events.json"],
        "ndjson_values": ["jq", "-n", "input | [.[]]", "events.ndjson"],
        "ndjson_sorted_values": [
            "jq", "-n",
            "reduce inputs as $r (null; if . == null or $r.n > .n then $r else . end) | [.[]]",
            "events.ndjson",
        ],
        "ndjson_top_five": ["jq", "-s", "sort_by(.n) | reverse | .[:5]"],
        "json_document_sum": ["jq", "reduce .[] as $r (0; . + $r.n)"],
        "grouped_summary": [
            "jq",
            "-n",
            "reduce inputs as $r ({}; .[$r.service] |= "
            "((. // {service:$r.service,count:0,sum_n:0,min_n:$r.n,max_n:$r.n})"
            " | .count += 1 | .sum_n += $r.n | .min_n = ([.min_n,$r.n] | min)"
            " | .max_n = ([.max_n,$r.n] | max))) | [.[]]",
        ],
    }


def nushell_cases(cases: dict[str, Case], n: int) -> tuple[dict[str, Case], dict[str, list[str]]]:
    """Select equivalent commands, matching file inputs and stdout byte for byte."""
    ndjson = "from json --objects --strict"
    pretty_json = "to json --indent 2"
    commands = {
        "each_sum": f"1..{5 * n} | each {{|n| $n * 2}} | math sum",
        "parallel_sum": f"1..{5 * n} | par-each -t 4 {{|n| $n * 2}} | math sum",
        "parallel_prefix": (
            f"1..{n} | par-each -t 4 --keep-order {{|n| $n * 2}} | first 5 | {pretty_json}"
        ),
        "unique_prefix": f"1..{n} | each {{|n| $n mod 127}} | uniq | first 5 | {pretty_json}",
        "stable_top_five": (
            f"1..{n} | each {{|n| $n * 48271 mod 2147483647}} | wrap score"
            f" | sort-by -r score | first 5 | {pretty_json}"
        ),
        "full_sort": f"seq 1 {n} | sort -r | length",
        "regex_replace": (
            f"1..{min(n, 20000)} | wrap n | " + 'format pattern "abc{n}"'
            ' | str replace -r "[0-9]+" "hi" | uniq -c | ' + pretty_json
        ),
        "ndjson_filtered_sum": f"{ndjson} | where n > {n // 3} | get n | math sum",
        "json_filtered_sum": f"from json --strict | where n > {n // 3} | get n | math sum",
        "csv_filtered_sum": f"from csv | where n > {n // 3} | get n | math sum",
        "open_json_head": f"open --raw events.json | from json --strict | first 5 | {pretty_json}",
        "open_json_filtered_head": (
            f"open --raw events.json | from json --strict | where n >= {n // 2} | first 5 | {pretty_json}"
        ),
        "open_json_filtered_tail": (
            f"open --raw events.json | from json --strict | where n < {n // 2} | last 5 | {pretty_json}"
        ),
        "json_columns": f"open --raw events.json | from json --strict | first | columns | {pretty_json}",
        "ndjson_values": f"open --raw events.ndjson | {ndjson} | first | values | {pretty_json}",
        "ndjson_sorted_values": (
            f"open --raw events.ndjson | {ndjson} | sort-by -r n | first | values | {pretty_json}"
        ),
        "ndjson_top_five": f"{ndjson} | sort-by -r n | first 5 | {pretty_json}",
        "ndjson_to_csv": f"{ndjson} | to csv",
        "json_document_sum": "from json --strict | get n | math sum",
        "json_array_prefix": f"open --raw events.json | from json --strict | first 5 | {pretty_json}",
        "csv_sum": "from csv | get n | math sum",
        "csv_file_sum": "open events.csv | get n | math sum",
        "grouped_summary": (
            f"{ndjson} | group-by service --to-table | "
            "each {|g| let ns = $g.items.n; {service: $g.service, count: ($ns | length), "
            "sum_n: ($ns | math sum), min_n: ($ns | math min), max_n: ($ns | math max)}}"
            f" | {pretty_json}"
        ),
    }
    selected, comparisons = {}, {}
    for name, command in commands.items():
        case = cases[name]
        if case.candidate_command:
            case = Case(case.candidate_command, case.expected, case.candidate_stdin)
        selected[name] = case
        flags = ["--stdin"] if case.stdin else []
        comparisons[name] = ["nu", "--no-config-file", *flags, "-c", command]
    return selected, comparisons


def environment(directory: Path) -> dict[str, str]:
    return {
        "HOME": str(directory),
        "TMPDIR": str(directory),
        "LC_ALL": "C.UTF-8",
        "PATH": "/usr/bin:/bin",
    }


def rotated_order(labels: list[str], run: int) -> list[str]:
    """Balance positions across both pairs and three-way comparisons."""
    if len(labels) > 2 and (run // len(labels)) % 2:
        labels = labels[::-1]
    shift = run % len(labels)
    return labels[shift:] + labels[:shift]


def paired_first(seed: int, name: str, samples: int) -> list[str]:
    """Balance first runs within blocks, independently of other workloads."""
    rng = random.Random(f"{seed}:{name}")
    labels = ["baseline", "candidate"]
    first = []
    for start in range(0, samples, 4):
        size = min(4, samples - start)
        block = labels * (size // 2)
        if size % 2:
            block.append(rng.choice(labels))
        rng.shuffle(block)
        first.extend(block)
    return first


def child_cpu_ms() -> float:
    """CPU consumed by waited children, including any timer and descendants."""
    usage = resource.getrusage(resource.RUSAGE_CHILDREN)
    return (usage.ru_utime + usage.ru_stime) * 1000


@contextlib.contextmanager
def startup_environment(env: dict[str, str], inherit: bool):
    """Prepare the environment outside the timer for inherited launches.

    The benchmark driver is single-threaded. Restore its own environment
    even if a child fails verification or a batch exceeds the deadline.
    """
    if not inherit:
        yield env
        return
    original = os.environ.copy()
    try:
        os.environ.clear()
        os.environ.update(env)
        yield None
    finally:
        os.environ.clear()
        os.environ.update(original)


def direct_startup(
    directory: Path,
    commands: dict[str, tuple[list[str], str | None]],
    samples: int,
    *,
    timeout: float | None = 10,
    expected_stdout: bytes = b"",
    first_build: list[str] | None = None,
    extra_env: dict[str, str] | None = None,
    inherit_env: bool = False,
) -> dict[str, object]:
    """Time fresh processes without the fixed overhead of GNU time."""
    env = environment(directory)
    if extra_env:
        env.update(extra_env)
    warmups = 6
    timings: dict[str, list[float]] = {label: [] for label in commands}
    cpu: dict[str, list[float]] = {label: [] for label in commands}
    labels = list(commands)
    if first_build is not None and (
        len(labels) != 2 or len(first_build) != samples or not set(first_build) <= set(labels)
    ):
        raise ValueError("expected two builds and one valid first build per sample")
    with startup_environment(env, inherit_env) as passed_env:
        for run in range(-warmups, samples):
            if first_build is None or run < 0:
                order = rotated_order(labels, run)
            else:
                order = labels if first_build[run] == labels[0] else labels[::-1]
            for label in order:
                command, _ = commands[label]
                before = child_cpu_ms()
                start = time.perf_counter_ns()
                proc = subprocess.run(
                    command,
                    cwd=directory,
                    env=passed_env,
                    stdin=subprocess.DEVNULL,
                    capture_output=True,
                    timeout=timeout,
                )
                elapsed = (time.perf_counter_ns() - start) / 1e6
                if proc.returncode or proc.stdout != expected_stdout or proc.stderr:
                    raise RuntimeError(f"unexpected startup result for {command!r}: {proc!r}")
                if run >= 0:
                    timings[label].append(round(elapsed, 4))
                    cpu[label].append(round(child_cpu_ms() - before, 3))
    return {
        **({"first_build": first_build} if first_build is not None else {}),
        "method": (
            ("Alternate fresh launches. " if first_build is None else "Paired fresh launches. ")
            + ("Inherit the prepared environment. " if inherit_env else "")
            + "Wall time includes Python launch and wait. CPU time is child user + system. Nearest-rank p95."
        ),
        "subprocess_timeout_seconds": timeout,
        "warmups_per_binary": warmups,
        "samples_per_binary": samples,
        "results": {
            label: {
                "median_ms": round(statistics.median(values), 4),
                "median_cpu_ms": round(statistics.median(cpu[label]), 4),
                "cpu_ms": cpu[label],
                "p95_ms": sorted(values)[(95 * samples - 1) // 100],
                "p99_ms": sorted(values)[(99 * samples - 1) // 100],
                "ms": values,
            }
            for label, values in timings.items()
        },
    }


def run_blocking(args: list[str | Path], *, timeout: float, **kwargs) -> subprocess.CompletedProcess:
    """Avoid timed waitpid polling while keeping a deadline for GNU time and its child."""

    def deadline(_signum, _frame):
        raise subprocess.TimeoutExpired(args, timeout)

    with subprocess.Popen(args, start_new_session=True, **kwargs) as process:
        previous = signal.signal(signal.SIGALRM, deadline)
        try:
            signal.setitimer(signal.ITIMER_REAL, timeout)
            stdout, stderr = process.communicate()
        except BaseException:
            with contextlib.suppress(ProcessLookupError):
                os.killpg(process.pid, signal.SIGKILL)
            raise
        finally:
            signal.setitimer(signal.ITIMER_REAL, 0)
            signal.signal(signal.SIGALRM, previous)
        return subprocess.CompletedProcess(args, process.returncode, stdout, stderr)


# Only this benchmark waits for children during a measurement. These
# counters accumulate, so differences describe the one command just run.
# ru_maxrss is a high-water mark and cannot be differenced this way.
COUNTERS = ("ru_nvcsw", "ru_nivcsw", "ru_minflt", "ru_majflt")


def measure(
    directory: Path, command: list[str], source: str | None, case: Case,
    *, blocking_wait: bool = False, direct: dict[str, list[int]] | None = None,
) -> tuple[float, int | None, float]:
    input_path = directory / source if source else Path(os.devnull)
    output = directory / "stdout"
    saved = directory / case.saved if case.saved else None
    if saved:
        saved.unlink(missing_ok=True)
    stats = directory / "rss"
    args = command if direct is not None else [GNU_TIME, "-f", "%M", "-o", str(stats), *command]
    env = environment(directory)
    run = run_blocking if blocking_wait or direct is not None else subprocess.run
    with input_path.open("rb") as stdin, output.open("wb") as stdout:
        before = resource.getrusage(resource.RUSAGE_CHILDREN)
        start = time.perf_counter_ns()
        process = run(
            args,
            stdin=stdin,
            stdout=stdout,
            stderr=subprocess.PIPE,
            cwd=directory,
            env=env,
            timeout=120,
        )
        elapsed = (time.perf_counter_ns() - start) / 1e6
        after = resource.getrusage(resource.RUSAGE_CHILDREN)
        cpu = ((after.ru_utime + after.ru_stime) - (before.ru_utime + before.ru_stime)) * 1000
        if direct is not None:
            for counter in COUNTERS:
                direct.setdefault(counter, []).append(getattr(after, counter) - getattr(before, counter))
    if process.returncode or process.stderr:
        raise RuntimeError(f"{command!r} exited {process.returncode} with {process.stderr[:500]!r}")
    if saved and output.stat().st_size:
        raise RuntimeError(f"unexpected stdout for {command!r}")
    actual = file_digest(saved or output)
    if actual != case.expected:
        sample = (saved or output).open("rb")
        with sample:
            raise RuntimeError(
                f"incorrect result for {command!r}, got {sample.read(150)!r} ({actual})"
            )
    rss = None if direct is not None else int(stats.read_text().strip())
    return round(elapsed, 3), rss, round(cpu, 3)


def summarize(samples: list[tuple[float, int | None, float]]) -> dict[str, object]:
    durations, rss, cpu = zip(*samples, strict=True)
    return {
        "median_ms": round(statistics.median(durations), 3),
        "p95_ms": sorted(durations)[(95 * len(durations) - 1) // 100],
        "median_cpu_ms": round(statistics.median(cpu), 3),
        "cpu_ms": cpu,
        "ms": durations,
        **({"median_peak_rss_kib": statistics.median(rss), "peak_rss_kib": rss}
           if rss[0] is not None else {}),
    }


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    peer = parser.add_mutually_exclusive_group(required=True)
    peer.add_argument("--baseline", type=Path)
    peer.add_argument(
        "--nushell", action="store_true", help="compare structured commands with nu on PATH"
    )
    parser.add_argument("--candidate", required=True, type=Path)
    parser.add_argument("--baseline-ref", default="local")
    parser.add_argument(
        "--case", action="append", metavar="NAME", help="run only this workload (repeatable)"
    )
    parser.add_argument("--rows", type=int, default=300000)
    parser.add_argument("--warmups", type=int, default=1)
    parser.add_argument("--samples", type=int, default=6)
    wait = parser.add_mutually_exclusive_group()
    wait.add_argument(
        "--direct-wait", action="store_true",
        help="launch directly with a blocking wait and record scheduling counters instead of RSS",
    )
    wait.add_argument(
        "--blocking-wait", action="store_true",
        help="block while waiting for GNU time, with a 120-second alarm per run",
    )
    parser.add_argument(
        "--order-seed", type=int, metavar="N",
        help="randomize which build runs first, balanced per four measured pairs",
    )
    parser.add_argument(
        "--startup-samples",
        type=int,
        default=0,
        help="extra startup measurements without GNU time (try 120)",
    )
    parser.add_argument(
        "--startup-args", type=int, default=0,
        help="also time and check this many 24-byte positional arguments with --startup-samples",
    )
    parser.add_argument("--references", action="store_true", help="also measure local Bash and jq")
    parser.add_argument("--output", type=Path, help="write JSON here instead of stdout")
    args = parser.parse_args()
    if args.order_seed is not None and (not args.baseline or args.references or args.startup_samples):
        parser.error("--order-seed requires --baseline without --references or --startup-samples")
    if args.startup_args < 0 or (args.startup_args and not args.startup_samples):
        parser.error("--startup-args requires a nonnegative count and --startup-samples")
    if args.nushell and (args.references or args.startup_samples or args.baseline_ref != "local"):
        parser.error("--references, --startup-samples and --baseline-ref require --baseline")
    if (
        args.startup_samples < 0
        or args.samples < 1
        or args.warmups < 0
        or not 5 <= args.rows <= 1_000_000
    ):
        parser.error(
            "use positive samples, nonnegative warmups/startup samples and 5 to 1000000 rows"
        )
    if not sys.platform.startswith("linux"):
        parser.error("this benchmark needs Linux")
    if not args.direct_wait and not GNU_TIME.is_file():
        parser.error("set GNU_TIME to the GNU time path or use --direct-wait")
    binaries = {"baseline": args.baseline.resolve()} if args.baseline else {}
    binaries["candidate"] = args.candidate.resolve()
    cases = {}
    report = {
        "baseline_ref": args.baseline_ref if args.baseline else None,
        "system": f"{platform.system()} {platform.machine()}",
        "cpu_affinity_count": len(os.sched_getaffinity(0)),
        "cpu_affinity": sorted(os.sched_getaffinity(0)),
        "wait_method": "direct" if args.direct_wait else "blocking" if args.blocking_wait else "timed",
        "method": (
            "Alternate fresh processes. " if args.order_seed is None else
            "Alternate warmups, then randomize first build in balanced blocks of four pairs. "
        ) + (
            "Direct launch, blocking wait in a new session with a 120-second alarm. "
            "Child CPU and counters from getrusage. No RSS. "
            if args.direct_wait else
            "Wall and child CPU times include GNU time. Peak RSS uses %M. "
        ) + "Verify SHA-256 after every run.",
        "binary_sha256": {label: file_digest(path) for label, path in binaries.items()},
        "rows": args.rows,
        "warmups_per_binary": args.warmups,
        "samples_per_binary": args.samples,
        "cases": cases,
    }
    if args.blocking_wait:
        report["method"] += " Block on GNU time in a new session with a 120-second alarm per run."
    if args.order_seed is not None:
        report["order_seed"] = args.order_seed
    with tempfile.TemporaryDirectory(prefix="jsh-pipelines-") as root:
        work = Path(root)
        workloads = fixtures(work, args.rows)
        if args.baseline:
            if args.case and "open_json_filtered_early" in args.case:
                workloads["open_json_filtered_early"] = Case(
                    "open events.json | where n -ge 0 | first 5 | to-json",
                    workloads["open_json_head"].expected,
                )
            if args.case and "open_json_filtered_empty" in args.case:
                workloads["open_json_filtered_empty"] = Case(
                    "open events.json | where tag = missing | take 5 | to-json", pretty([])
                )
            for layout in (
                "mixed", "variable", "nonfirst", "nested", "escaped", "exponent",
                "early", "dense", "labels", "irregular", "sixth", "intermittent",
            ):
                name = f"open_json_head_{layout}"
                if args.case and name in args.case:
                    workloads[name] = json_slice_case(work, args.rows, layout)
            # The first discarded row is the last of its integer width.
            for suffix, limit in (("nine", 9), ("ninetynine", 99)):
                name = f"open_json_head_{suffix}"
                if args.case and name in args.case:
                    expected = [
                        {"n": i, "v": True, "tag": "text"} for i in range(min(limit, args.rows))
                    ]
                    workloads[name] = Case(
                        f"open events.json | take {limit} | to-json", pretty(expected)
                    )
            for layout in ("escaped", "exponent", "early", "dense", "labels"):
                name = f"open_json_tail_{layout}"
                if args.case and name in args.case:
                    workloads[name] = json_slice_case(work, args.rows, layout, tail=True)
            if args.case and "open_json_tail" in args.case:
                workloads["open_json_tail"] = Case(
                    "open events.json | last 5 | to-json", workloads["json_document_tail"].expected
                )
            if args.case and "open_json_count" in args.case:
                workloads["open_json_count"] = Case("open events.json | count", number(args.rows))
            if args.case and {"reject_wide", "rename_wide", "select_wide"}.intersection(args.case):
                workloads.update(wide_record_cases(work, args.rows))
            if args.case and "merge_prefix" in args.case:
                # Hold output size constant as the input grows. Verify both
                # the original field and the broadcast value.
                workloads["merge_prefix"] = Case(
                    f"range 1..{args.rows} | wrap n"
                    """ | merge '{"ok":true}' | first 1 | to-json""",
                    pretty([{"n": 1, "ok": True}]),
                )
            if args.case and "transpose_column" in args.case:
                # Consume the whole stream and check both ends of the result
                # without measuring serialization of a very wide record.
                last = f"row{args.rows - 1}"
                workloads["transpose_column"] = Case(
                    f"range 1..{args.rows} | wrap n | transpose | select column row0 {last} | to-json",
                    pretty([{"column": "n", "row0": 1, last: args.rows}]),
                )
            if args.case and "array_basenames" in args.case:
                expected = hashlib.sha256()
                with (work / "paths").open("wb") as paths:
                    for index in range(args.rows):
                        name = b"entry-%d.txt\n" % index
                        paths.write(b"src/lib/" + name)
                        expected.update(name)
                workloads["array_basenames"] = Case(
                    r'''mapfile -t paths < paths && printf '%s\n' "${paths[@]##*/}"''',
                    expected.hexdigest(),
                )
            if args.case and "unicode_slice" in args.case:
                (work / "unicode.txt").write_bytes("a雪".encode() * args.rows)
                workloads["unicode_slice"] = Case(
                    'v=$(<unicode.txt); for ((i=0;i<20;i++)); do echo "${v: -3:2}"; done',
                    digest("雪a\n".encode() * 20),
                )
            if args.case and "dirs_index" in args.case:
                # Include stack setup and verify each lookup against a known entry.
                workloads["dirs_index"] = Case(
                    "for ((i=0;i<256;i++)); do pushd -n row$i >/dev/null; done; "
                    "for ((i=0;i<3000;i++)); do dirs +125; done",
                    digest(b"row131\n" * 3000),
                )
            if args.case and "compgen_directories" in args.case:
                # Stay under the 4096-result budget on both versions.
                pool = work / "pool"
                pool.mkdir()
                for index in range(4000):
                    (pool / f"entry-{index}").touch()
                (pool / "entry-dir").mkdir()
                workloads["compgen_directories"] = Case(
                    "for ((i=0;i<25;i++)); do compgen -d pool/entry-; done",
                    digest(b"pool/entry-dir\n" * 25),
                )
            if args.case and {"ndjson_float_sum", "ndjson_mixed_sum", "csv_float_mean"}.intersection(
                args.case
            ):
                workloads.update(floating_totals(work, args.rows))
            if args.case and {"json_changing_layout_sum", "ndjson_changing_layout_sum"}.intersection(
                args.case
            ):
                workloads.update(changing_layouts(work, args.rows))
            if args.case and "ndjson_irregular_layout_sum" in args.case:
                workloads["ndjson_irregular_layout_sum"] = irregular_layouts(work, args.rows)
            if args.case and any(name.endswith("_spaced_sum") for name in args.case):
                workloads.update(spaced_metrics(work, args.rows))
            if args.case and any(
                name.endswith((
                    "_cross_sum", "_get_sum", "_filtered_groups", "_histogram",
                    "_dynamic_sum", "_dynamic_file_sum",
                ))
                for name in args.case
            ):
                workloads.update(filtered_metrics(work, args.rows))
            for name in args.case or ():
                if name in ARRAY_CONTROLS:
                    workloads[name] = array_control(work, args.rows, name)
            if args.case and "assignment_loop" in args.case:
                workloads["assignment_loop"] = Case(
                    'set -u; for ((i=1; i<=50000; i++)); do output="item:$i"; done; echo "$output"',
                    digest(b"item:50000\n"),
                )
            if args.case and "prefix_loop" in args.case:
                workloads["prefix_loop"] = Case(
                    'unset p q; for ((i=1;i<=20000;i++)); do p=one q=two :; done; '
                    'echo "$i:${p-unset}:${q-unset}"',
                    digest(b"20001:unset:unset\n"),
                )
            if args.case and "array_presence" in args.case:
                # Check both hits and gaps, including the actual matched indices.
                workloads["array_presence"] = Case(
                    'a=(); for ((i=0;i<2048;i+=2)); do a[i]=x; done; '
                    'for ((i=0;i<2048;i++)); do if [[ -v a[i] ]]; then echo "$i"; fi; done',
                    digest(b"".join(b"%d\n" % i for i in range(0, 2048, 2))),
                )
            if args.case and {
                "mapfile_lines", "mapfile_verbatim", "mapfile_verbatim_unterminated",
                "mapfile_load", "mapfile_counted", "mapfile_skip",
                "mapfile_index", "mapfile_distributed", "mapfile_nul_output",
            }.intersection(args.case):
                # Verify every stored element, including whitespace and backslashes.
                path = work / "mapfile.txt"
                row = b"  %d\tline\\value  \n"
                with path.open("wb") as stream:
                    for i in range(args.rows):
                        stream.write(row % i)
                workloads["mapfile_lines"] = Case(
                    r'''mapfile -t rows || exit 1; printf '%s\n' "${rows[@]}"''',
                    file_digest(path),
                    path.name,
                )
                verbatim = r'''mapfile rows || exit 1; printf '%s' "${rows[@]}"'''
                if "mapfile_verbatim" in args.case:
                    workloads["mapfile_verbatim"] = Case(
                        verbatim, workloads["mapfile_lines"].expected, path.name,
                    )
                if "mapfile_verbatim_unterminated" in args.case:
                    # Change only the last delimiter, keeping the other case intact.
                    partial = work / "unterminated.txt"
                    shutil.copyfile(path, partial)
                    os.truncate(partial, partial.stat().st_size - 1)
                    workloads["mapfile_verbatim_unterminated"] = Case(
                        verbatim, file_digest(partial), partial.name,
                    )
                # Isolate array construction from expanding and printing all rows.
                workloads["mapfile_load"] = Case(
                    r'''mapfile -t rows || exit 1; printf '%s\n' "${#rows[@]}" "${rows[0]}" "${rows[-1]}"''',
                    digest(b"%d\n" % args.rows + row % 0 + row % (args.rows - 1)),
                    path.name,
                )
                # Require interior records in both directions, with a repeated lookup.
                indices = [args.rows // 2, 1, args.rows - 2, args.rows // 2]
                workloads["mapfile_index"] = Case(
                    r'''mapfile -t rows || exit 1; printf '%s\n' '''
                    + " ".join(f'"${{rows[{i}]}}"' for i in indices),
                    digest(b"".join(row % i for i in indices)),
                    path.name,
                )
                if "mapfile_distributed" in args.case:
                    # Spread 1,000 reads across the array to exercise the
                    # transition from sparse lookup to shared offsets.
                    probes = [(i * 104729 + args.rows // 2) % args.rows for i in range(1000)]
                    workloads["mapfile_distributed"] = Case(
                        r"""mapfile -t rows || exit 1; printf '%s\n' """
                        + " ".join(f'"${{rows[{i}]}}"' for i in probes),
                        digest(b"".join(row % i for i in probes)),
                        path.name,
                    )
                if "mapfile_nul_output" in args.case:
                    # Change the separator so that output cannot copy input blocks.
                    nul = hashlib.sha256()
                    with path.open("rb") as stream:
                        for block in iter(lambda: stream.read(1024 * 1024), b""):
                            nul.update(block.replace(b"\n", b"\0"))
                    workloads["mapfile_nul_output"] = Case(
                        r'''mapfile -t rows || exit 1; printf '%s\0' "${rows[@]}"''',
                        nul.hexdigest(),
                        path.name,
                    )
                # Separate the costs of loading and skipping. Check that the
                # next reader starts at the final row in both cases.
                for name, skip in (("mapfile_counted", 1), ("mapfile_skip", args.rows - 2)):
                    count = args.rows - skip - 1
                    workloads[name] = Case(
                        f"mapfile -t -s {skip} -n {count} rows || exit 1; "
                        "IFS= read -r next || exit 1; "
                        r'''printf '%s\n' "${#rows[@]}" "${rows[0]}" "${rows[-1]}" "$next"''',
                        digest(
                            b"%d\n" % count + row % skip + row % (args.rows - 2) + row % (args.rows - 1)
                        ),
                        path.name,
                    )
            if args.case and "prefix_read" in args.case:
                (work / "fields.txt").write_bytes(b"alpha,bravo\n" * 20000)
                workloads["prefix_read"] = Case(
                    'for ((i=1;i<=20000;i++)); do IFS=, read -r p q; done; echo "$i:$p:$q"',
                    digest(b"20001:alpha:bravo\n"),
                    "fields.txt",
                )
            if args.case and "read_wide" in args.case:
                # Include whitespace, a backslash and a different row number
                # on each line. Check all the bytes read and written.
                path = work / "records.txt"
                with path.open("wb") as stream:
                    for i in range(1024):
                        stream.write(b"  %04d\t" % i + b"ab\\c" * 253 + b"    \n")
                workloads["read_wide"] = Case(
                    'for ((i=0;i<1024;i++)); do IFS= read -r line || exit 1; '
                    r"""printf '%s\n' "$line"; done""",
                    file_digest(path),
                    path.name,
                )
            if args.case and {"csv_wide_sum", "csv_wide_count"}.intersection(args.case):
                count = min(args.rows, 30_000)
                with (work / "wide.csv").open("wb") as stream:
                    stream.write(b"n,v,tag\n")
                    for i in range(count):
                        stream.write(b"%d,true," % i + b"x" * 1024 + b"\n")
                workloads["csv_wide_sum"] = Case(
                    "from-csv wide.csv | math sum n", number(count * (count - 1) // 2)
                )
                workloads["csv_wide_count"] = Case("from-csv wide.csv | count", number(count))
            if args.case and "csv_quoted_sum" in args.case:
                with (work / "quoted.csv").open("wb") as stream:
                    stream.write(b"n,v,tag\r\n")
                    for i in range(args.rows):
                        stream.write(b'"%d",true,"x,y"\r\n' % i)
                workloads["csv_quoted_sum"] = Case(
                    "from-csv quoted.csv | math sum n", number(args.rows * (args.rows - 1) // 2)
                )
            if args.case and "json_late_fallback" in args.case:
                # An escape in the last key forces a retry after the compact prefix.
                path = work / "late.json"
                with path.open("wb") as out:
                    out.write(b"[")
                    for i in range(args.rows - 1):
                        out.write(b'{"n":%d,"v":true,"tag":"text"},' % i)
                    out.write(b'{"\\u006e":%d,"v":true,"tag":"text"}]' % (args.rows - 1))
                workloads["json_late_fallback"] = Case(
                    "from-json | math sum n", number(args.rows * (args.rows - 1) // 2), path.name
                )
            if args.case and "ndjson_varying_tag_sum" in args.case:
                # Same length, keys, types and query as ndjson_stream_sum.
                # Only the four bytes of the tag following n vary.
                path = work / "varying-tag.jsonl"
                with path.open("wb") as stream:
                    for i in range(args.rows):
                        stream.write(b'{"n":%d,"v":true,"tag":"%04d"}\n' % (i, i % 10_000))
                workloads["ndjson_varying_tag_sum"] = Case(
                    "from-ndjson --strict | math sum n",
                    number(args.rows * (args.rows - 1) // 2),
                    path.name,
                )
            # Keep fallback layouts separate. A fast run over compact integers
            # must not obscure costs on rows that need the general decoder.
            for name, template in (
                ("ndjson_filter_file", b'{"n":%d,"v":true,"tag":"text"}'),
                ("ndjson_filter_nested", b'{"n":%d,"meta":{"v":true,"tag":"text","nested":[1,2,null]}}'),
                ("ndjson_filter_escape", br'{"\u006e":%d,"v":true,"tag":"text"}'),
                ("ndjson_filter_exponent", b'{"n":%de0,"v":true,"tag":"text"}'),
                ("ndjson_filter_string", b'{"n":"%d","v":true,"tag":"text"}'),
            ):
                if args.case and name in args.case:
                    path = work / (name + ".ndjson")
                    with path.open("wb") as stream:
                        for i in range(args.rows):
                            stream.write(template % i + b"\n")
                    reference = workloads["ndjson_filtered_sum"]
                    workloads[name] = Case(
                        reference.command.replace("from-ndjson", f"from-ndjson {path.name}"),
                        reference.expected,
                    )
            # Keep compact CRLF rows and rows needing the general decoder
            # separate. They exercise different framing and validation paths.
            for name, template in (
                ("ndjson_crlf_sum", b'{"n":%d,"v":true,"tag":"text"}\r\n'),
                ("ndjson_escaped_sum", b'{"n":%d,"v":true,"tag":"a\\nb"}\n'),
                ("ndjson_nested_sum", b'{"n":%d,"meta":{"v":true,"tag":"text"}}\n'),
                ("ndjson_resume_sum", b'{"n":%d,"v":true,"tag":"text"}\n'),
            ):
                if args.case and name in args.case:
                    path = work / (name + ".jsonl")
                    with path.open("wb") as stream:
                        for i in range(args.rows):
                            # Short compact runs separated by an escaped key
                            # expose excessive backoff after a batch miss.
                            if name == "ndjson_resume_sum" and i % 64 == 0:
                                stream.write(b'{"\\u006e":%d,"v":true,"tag":"text"}\n' % i)
                            else:
                                stream.write(template % i)
                    workloads[name] = Case(
                        "from-ndjson --strict | math sum n",
                        number(args.rows * (args.rows - 1) // 2),
                        path.name,
                    )
            if args.case and "sort_shuffled_records" in args.case:
                workloads["sort_shuffled_records"] = shuffled_records(work, args.rows)
            if args.case and "csv_sort_shuffled_records" in args.case:
                workloads["csv_sort_shuffled_records"] = shuffled_records(work, args.rows, "csv")
            if args.case and {
                "json_sort_shuffled_records", "json_stream_sort_shuffled_records",
                "json_median", "json_percentiles", "json_all_percentiles",
            }.intersection(args.case):
                shuffled = shuffled_records(work, args.rows, "json")
                workloads["json_sort_shuffled_records"] = shuffled
                workloads["json_stream_sort_shuffled_records"] = Case(
                    shuffled.command.replace("from-json ", "from-json --stream "), shuffled.expected
                )
                workloads["json_median"] = order_statistics(args.rows, [])
            if args.case and "ndjson_to_wide_csv" in args.case:
                workloads["ndjson_to_wide_csv"] = wide_csv_export(work, args.rows)
            # Check the cost of last N when almost all rows survive.
            if args.case and "json_document_large_tail" in args.case:
                workloads["json_document_large_tail"] = Case(
                    f"from-json | last {args.rows - 1} | count", number(args.rows - 1), "events.json"
                )
            # Keep the original tail benchmark and add the equivalent
            # streaming queries. Dropping the first row (zero) leaves the sum
            # unchanged, so also exercise a smaller, nontrivial window.
            for label, reader, path in (
                ("json", "from-json", "events.json"),
                ("json_stream", "from-json --stream", "events.json"),
                ("ndjson", "from-ndjson --strict", "events.ndjson"),
                ("csv", "from-csv", "events.csv"),
            ):
                if label != "ndjson" and args.case and f"{label}_top_five" in args.case:
                    # In CSV the field "true" is a string.
                    expected = workloads["ndjson_top_five"].expected
                    if label == "csv":
                        expected = pretty([
                            {"n": i, "v": "true", "tag": "text"}
                            for i in range(args.rows - 1, args.rows - 6, -1)
                        ])
                    workloads[f"{label}_top_five"] = Case(
                        f"{reader} | sort-by -r n | take 5 | to-json", expected, path
                    )
                for suffix, k in [("tail_sum", args.rows - 1), ("window_sum", args.rows // 3)]:
                    name = f"{label}_{suffix}"
                    if args.case and name in args.case:
                        workloads[name] = Case(
                            f"{reader} | last {k} | math sum n",
                            number(k * (2 * args.rows - k - 1) // 2),
                            path,
                        )
            if args.case and "sort_numeric_records" in args.case:
                # Hash every sorted key so a count alone cannot mask wrong ordering.
                ordered = sorted(i * 48271 % 2147483647 for i in range(1, args.rows + 1))
                expected = hashlib.sha256()
                for score in ordered:
                    expected.update(f"{score}\n".encode())
                del ordered
                workloads["sort_numeric_records"] = Case(
                    f"range 1..{args.rows} | each {{|n| $n * 48271 % 2147483647}}"
                    " | wrap score | sort-by score | get score | to-ndjson",
                    expected.hexdigest(),
                )
            if not args.case or {"lines_wide_file", "lines_wide_stdin"}.intersection(args.case):
                count = min(args.rows, 30_000)
                with (work / "wide.txt").open("wb") as stream:
                    for _ in range(count):
                        stream.write(b"x" * 1024 + b"\n")
                workloads["lines_wide_file"] = Case("lines wide.txt | count", number(count))
                workloads["lines_wide_stdin"] = Case("lines | count", number(count), "wide.txt")
            if not args.case or "json_stream_wide" in args.case:
                workloads["json_stream_wide"] = wide_json_array(work, args.rows)
            # Older baseline binaries can lack summarize. Opt in to comparing it.
            if args.case and "json_grouped_summary" in args.case:
                workloads["json_grouped_summary"] = grouped_summary(work, args.rows, as_array=True)
        existing = set(workloads) if args.baseline else set()
        # Older binaries do not implement percentiles. Use json_median as a
        # paired control on the same permutation and check the new ranks only
        # on the candidate, even when both cases appear in the same report.
        if args.baseline and args.case and "json_percentiles" in args.case:
            workloads["json_percentiles"] = order_statistics(args.rows, [50, 90, 95, 99])
        if args.baseline and args.case and "json_all_percentiles" in args.case:
            workloads["json_all_percentiles"] = order_statistics(args.rows, list(range(101)))
        if args.references or args.nushell or (args.case and "grouped_summary" in args.case):
            workloads["grouped_summary"] = grouped_summary(work, args.rows)
            if args.baseline and args.case and "grouped_summary" in args.case:
                existing.add("grouped_summary")
        if args.nushell:
            workloads, comparisons = nushell_cases(workloads, args.rows)
        else:
            comparisons = references(workloads, args.rows) if args.references else {}
        if args.case:
            unknown = sorted(set(args.case) - workloads.keys())
            if unknown:
                parser.error(
                    f"unknown workload: {', '.join(unknown)}. Choose from {', '.join(workloads)}"
                )
            workloads = {name: workloads[name] for name in args.case}
            comparisons = {k: v for k, v in comparisons.items() if k in workloads}
        if args.order_seed is not None and not existing.issuperset(workloads):
            parser.error("--order-seed requires both builds for every selected workload")
        tools, paths = {}, {}
        for program in sorted({argv[0] for argv in comparisons.values()}):
            location = shutil.which(program)
            if not location:
                parser.error(f"comparison requires {program} on PATH")
            path = Path(location).resolve()
            paths[program] = str(path)
            version = subprocess.check_output(
                [path, "--version"],
                text=True,
                env=environment(work),
                cwd=work,
                timeout=10,
            ).splitlines()[0]
            tools[program] = {"version": version, "sha256": file_digest(path)}
        report["reference_tools"] = tools
        for name, case in workloads.items():
            print(f"Running {name}", file=sys.stderr, flush=True)
            commands = {
                key: ([str(path), "--norc", "-c", case.command], case.stdin)
                for key, path in binaries.items()
                if key != "baseline" or name in existing
            }
            if case.candidate_command:
                commands["candidate"] = (
                    [str(binaries["candidate"]), "--norc", "-c", case.candidate_command],
                    case.candidate_stdin,
                )
            if name in comparisons:
                program, *argv = comparisons[name]
                commands[program] = ([paths[program], *argv], case.stdin)
            if name == "startup" and args.startup_samples:
                report["direct_startup"] = direct_startup(work, commands, args.startup_samples)
                if args.startup_args:
                    # All startup invocations end in -c true. Keep each binary's
                    # option prefix and give it the same command and arguments.
                    script = f'test "$#" -eq {args.startup_args}'
                    operands = ["x" * 24] * args.startup_args
                    expanded = {
                        label: ([*argv[:-1], script, "bench", *operands], None)
                        for label, (argv, _) in commands.items()
                    }
                    report["argument_startup"] = {
                        "command": script,
                        "argument_count": args.startup_args,
                        "argument_bytes": 24,
                        **direct_startup(work, expanded, args.startup_samples),
                    }
            samples = {key: [] for key in commands}
            counters = {key: {} for key in commands}
            first = None
            if args.order_seed is not None:
                first = paired_first(args.order_seed, name, args.samples)
            for run in range(-args.warmups, args.samples):
                if first is not None and run >= 0:
                    order = [first[run], "candidate" if first[run] == "baseline" else "baseline"]
                else:
                    order = rotated_order(list(commands), run)
                for key in order:
                    argv, source = commands[key]
                    # Discard the warmup counters alongside their timings.
                    metrics = counters[key] if run >= 0 else {}
                    sample = measure(
                        work, argv, source, case, blocking_wait=args.blocking_wait,
                        direct=metrics if args.direct_wait else None,
                    )
                    if run >= 0:
                        samples[key].append(sample)
            cases[name] = {
                "command": case.command if name in existing else None,
                "stdin": case.stdin,
                "saved": case.saved,
                "candidate_command": case.candidate_command or case.command,
                "candidate_stdin": case.candidate_stdin if case.candidate_command else case.stdin,
                "reference_argv": comparisons.get(name),
                "output_sha256": case.expected,
                **{key: {**summarize(data), **counters[key]} for key, data in samples.items()},
            }
            if first is not None:
                cases[name]["first_build"] = first
    text = json.dumps(report, indent=2) + "\n"
    if args.output:
        args.output.write_text(text, encoding="utf-8")
    else:
        sys.stdout.write(text)


if __name__ == "__main__":
    main()
