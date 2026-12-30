#!/usr/bin/env python3
"""Check a local jsh binary against deterministic Python reference results.

Uses only the standard library. The optional Linux large-file checks use
GNU time and require about 1 GiB of temporary disk space. All input is local.
"""

from __future__ import annotations

import argparse
from collections import Counter
import csv
from fractions import Fraction
import hashlib
import io
import itertools
import json
import math
import os
from pathlib import Path
import random
import statistics
import subprocess
import sys
import tempfile

GNU_TIME = Path(os.environ.get("GNU_TIME", "/usr/bin/time")).resolve()


def encode(value: object) -> bytes:
    return json.dumps(value, ensure_ascii=False).encode()


def percentile(values: list[int], p: int) -> int:
    """Nearest rank, with p0 defined as the smallest observation."""
    return sorted(values)[max(1, math.ceil(Fraction(p * len(values), 100))) - 1]


def file_digest(path: Path) -> bytes:
    result = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            result.update(chunk)
    return result.digest()


def environment(work: Path) -> dict[str, str]:
    return {"HOME": str(work), "TMPDIR": str(work), "PATH": "/usr/bin:/bin", "LC_ALL": "C.UTF-8"}


def randomized(exe: Path, work: Path, trials: int, seed: int) -> None:
    rng = random.Random(seed)
    alphabet = [
        "λ",
        'a"b',
        "\\",
        "\r",
        " ",
        "Ω",
        "𒐫",
        "🧑🏽‍💻",
        "\x00",
        "\n",
        "\t",
        "a:b,",
        "[a,b]",
        "{x}",
        'quote"\\',
        " ",
        "é",
    ]
    checks = 0

    def word() -> str:
        return "".join(rng.choices(alphabet, k=rng.randint(0, 40)))

    def run(command: str, data: bytes = b"") -> bytes:
        nonlocal checks
        proc = subprocess.run(
            [exe, "--norc", "-c", command],
            input=data,
            capture_output=True,
            timeout=30,
            cwd=work,
            env=environment(work),
        )
        if proc.returncode or proc.stderr:
            raise RuntimeError((trial, command, proc.returncode, proc.stderr[:250]))
        checks += 1
        return proc.stdout

    def decode(command: str, data: bytes = b"") -> list:
        return json.loads(run(command + " | to-json", data))

    centers = (2**53, -(2**53), 2**63 - 10, -(2**63) + 10)
    for trial in range(trials):
        center = centers[trial % len(centers)]
        rows = [
            {
                "id": i,
                "tag": rng.choice([None, True, 1, "1", "A", "二"]),
                "score": rng.randint(-6, 6),
                "payload": [word(), {"ok": i % 3}],
            }
            for i in range(rng.randrange(1, 150))
        ]
        for row in rows:
            row["shifted"] = row["score"] + center
        data = encode(rows)
        (work / "rows.json").write_bytes(data)
        assert decode("from-json --stream", data) == rows
        assert decode("from-json --stream rows.json") == rows
        assert decode("from-json | math sum score", data) == [sum(r["score"] for r in rows)]
        assert decode("from-json rows.json | count") == [len(rows)]
        assert decode("from-json | take 4", data) == rows[:4]
        assert decode("from-json rows.json | last 4") == rows[-4:]
        limit = trial * 7 % (len(rows) + 3)
        assert int(run(f"from-json | last {limit} | count", data)) == min(limit, len(rows))
        assert int(run(f"from-json rows.json | drop {limit} | length")) == max(len(rows) - limit, 0)
        scores = [row["score"] for row in rows]
        assert decode("from-json | math median score", data) == [statistics.median(scores)]
        p = trial * 37 % 101
        assert decode(f"from-json | math p{p} score", data) == [percentile(scores, p)]
        assert decode("from-json | math product score", encode(rows[:10])) == [math.prod(scores[:10])]
        for stage in ["each", "par-each -t 4"]:
            mapped = decode(f"from-json | {stage} {{|n| $n * 2 + 1}}", encode(scores))
            assert mapped == [number * 2 + 1 for number in scores]
            reused = decode(f"from-json | {stage} {{|n| $n * 2 + $n}}", encode(scores))
            assert reused == [number * 3 for number in scores]
        shifted = [row["shifted"] for row in rows]
        spread = decode("from-json rows.json | math variance shifted")[0]
        assert math.isclose(spread, statistics.pvariance(shifted), abs_tol=1e-12, rel_tol=1e-12)
        ndjson = b"\n".join(map(encode, rows))
        assert decode("from-ndjson --strict", ndjson) == rows
        for reader, source in (("from-ndjson --strict", ndjson), ("from-json --stream", data)):
            assert decode(f"{reader} | count", source) == [len(rows)]
            assert decode(f"{reader} | math sum score", source) == [sum(scores)]
            assert decode(f"{reader} | math median score", source) == [statistics.median(scores)]
            assert decode(f"{reader} | math max shifted", source) == [max(shifted)]

        # Use the same signed, often repeated numbers for every reader.
        # Keep at least one match because math sum rejects an empty input.
        threshold = min(scores[trial % len(scores)], max(scores) - 1)
        filtered = [number for number in scores if number > threshold]
        events = [{"id": i, "n": number} for i, number in enumerate(scores)]
        events_json = encode(events)
        events_ndjson = b"\n".join(map(encode, events))
        (work / "events.json").write_bytes(events_json)
        (work / "events.jsonl").write_bytes(events_ndjson)
        buf = io.StringIO(newline="")
        writer = csv.DictWriter(buf, fieldnames=["id", "n"])
        writer.writeheader()
        writer.writerows(events)
        csv_bytes = buf.getvalue().encode()
        assert decode("from-csv | reject id missing id", csv_bytes) == [{"n": n} for n in scores]
        assert decode("from-csv | select n id n | columns", csv_bytes) == ["n", "id"]
        for reader, source in (
            ("from-ndjson", events_ndjson),
            ("from-json", events_json),
            ("from-json --stream", events_json),
            ("from-csv", csv_bytes),
            ("open events.json", b""),
            ("open events.jsonl", b""),
        ):
            # Test the row window independently of the fold. Vary the
            # bounds while leaving at least one numeric value for math.
            width = 1 + limit % len(scores)
            removed = len(scores) - width
            for stage, selected in (
                (f"take {width}", scores[:width]),
                (f"last {width}", scores[-width:]),
                (f"skip {removed}", scores[removed:]),
                (f"drop {removed}", scores[:width]),
            ):
                op = ("sum", "median", "min", "max")[trial % 4]
                reference = {"sum": sum, "median": statistics.median, "min": min, "max": max}[op]
                query = f"{reader} | {stage} | math {op} n"
                actual = decode(query, source)
                assert actual == [reference(selected)], (trial, query, selected, actual)

            ids = [row["id"] for row in events if row["n"] > threshold]
            matches = f"{reader} | where n -gt {threshold}"
            assert int(run(f"{matches} | math sum id", source)) == sum(ids)
            assert decode(f"{matches} | get id | math p95", source) == [percentile(ids, 95)]
            assert decode(f"{matches} | get --optional id", source) == ids
            assert int(run(f"{matches} | count", source)) == len(ids)
            counts = Counter(filtered)
            largest = max(counts.values())
            histogram = decode(f"{matches} | histogram n", source)
            assert histogram == [
                {"value": value, "count": count, "freq": count / len(filtered),
                 "bar": "*" * int(count / largest * 30 + 0.5)}
                for value, count in counts.most_common()
            ], (trial, reader, histogram)
            summary = decode(
                f"{matches} | summarize count sum id first id last id p99 id median id p50 id "
                "count-distinct n count-nonnull n",
                source,
            )
            assert summary == [
                {
                    "count": len(ids), "sum_id": sum(ids), "first_id": ids[0], "last_id": ids[-1],
                    "p99_id": percentile(ids, 99), "median_id": statistics.median(ids),
                    "p50_id": percentile(ids, 50),
                    "count-distinct_n": len(counts), "count-nonnull_n": len(filtered),
                }
            ]
            assert decode(f"{reader} | sort-by -r n | get n", source) == sorted(scores, reverse=True)
            # Compare entire rows. A key-only check cannot detect reordering
            # of equal scores or errors in a retained non-key field.
            reverse = trial % 2 == 0
            ordered = sorted(events, key=lambda row: row["n"], reverse=reverse)
            stage = "sort-by -r n" if reverse else "sort-by n"
            assert decode(f"{reader} | columns", source) == list(events[0])
            assert decode(f"{reader} | values", source) == list(events[0].values())
            assert decode(f"{reader} | {stage} | values", source) == list(ordered[0].values())
            tail = trial % 4 < 2
            window = f"last {width}" if tail else f"take {width}"
            expected_rows = ordered[-width:] if tail else ordered[:width]
            assert decode(f"{reader} | {stage} | {window}", source) == expected_rows
            pipeline = f"{matches} | get n"
            for op, expected in (("math sum", sum(filtered)), ("count", len(filtered))):
                command = f"{pipeline} | {op}"
                actual = int(run(command, source))
                assert actual == expected, (trial, command, expected, actual)

        output = run("from-json --stream | to-ndjson", data)
        assert list(map(json.loads, output.splitlines())) == rows

        ascending = sorted(rows, key=lambda x: x["score"])
        descending = sorted(rows, key=lambda x: x["score"], reverse=True)
        assert decode("from-json --stream | sort-by score", data) == ascending
        assert decode("from-json | sort-by -r score", data) == descending
        for k in (0, 1, rng.randint(1, len(rows)), len(rows) + 5):
            pipeline = "from-json --stream | sort-by"
            assert decode(f"{pipeline} score | take {k}", data) == ascending[:k]
            assert decode(f"{pipeline} -r score | last {k}", data) == (descending[-k:] if k else [])
            assert decode(f"{pipeline} -r score | skip 2 | take {k}", data) == descending[2 : 2 + k]

        projected = decode("from-json --stream | sort-by score | reverse | select id | take 5", data)
        assert projected == [{"id": r["id"]} for r in ascending[::-1][:5]]

        # Python compares True equal to 1. Serialize typed keys for both
        # references so the expected groups and matches remain distinct.
        def tag(row: dict) -> str:
            return json.dumps(row["tag"])

        runs = []
        for key, group in itertools.groupby(rows, tag):
            values = [r["score"] for r in group]
            runs.append({
                "tag": json.loads(key), "count": len(values), "sum_score": sum(values),
                "p95_score": percentile(values, 95),
            })
        actual = decode(
            "from-json --stream | summarize --runs --by tag count sum score p95 score", data
        )
        assert encode(actual) == encode(runs)
        # Bound the largest possible product independently of the number of trials.
        products = decode(
            "from-json --stream | summarize --runs --by tag median score product score",
            encode(rows[:10]),
        )
        expected_products = []
        for key, group in itertools.groupby(rows[:10], tag):
            values = [r["score"] for r in group]
            expected_products.append((key, statistics.median(values), math.prod(values)))
        actual_products = [(tag(r), r["median_score"], r["product_score"]) for r in products]
        assert actual_products == expected_products
        lookup = [{"tag": r["tag"], "ref": r["id"]} for r in rows[:8]]
        (work / "lookup.jsonl").write_bytes(b"\n".join(map(encode, lookup)))
        matches = [
            {"id": r["id"], "ref": other["ref"]}
            for r in rows if r["tag"] is not None
            for other in lookup if tag(other) == tag(r)
        ]
        assert decode("from-json --stream | join-by tag lookup.jsonl | select id ref", data) == matches
        assert decode("lines | take 2", b"\n".join(map(encode, rows))) == [
            encode(row).decode() for row in rows[:2]
        ]

        groups = {}
        for row in rows:
            # Serialized keys distinguish Python's equal True and 1.
            groups.setdefault(json.dumps(row["tag"]), []).append(row)
        command = (
            " | summarize --by tag count sum score avg score min score max score "
            "stddev score variance score avg shifted p99 shifted median shifted p0 shifted "
            "p95 score first payload last payload"
        )
        summaries = decode("from-json --stream" + command, data)
        assert decode("from-json" + command, data) == summaries
        consecutive = decode(
            "from-json --stream | summarize --runs --by tag first id last id", data
        )
        expected_runs = []
        for _, group in itertools.groupby(rows, key=tag):
            batch = list(group)
            expected_runs.append(
                {"tag": batch[0]["tag"], "first_id": batch[0]["id"], "last_id": batch[-1]["id"]}
            )
        assert encode(consecutive) == encode(expected_runs)
        assert len(summaries) == len(groups)
        moments = {"stddev": statistics.pstdev, "variance": statistics.pvariance}
        for summary, (key, members) in zip(summaries, groups.items(), strict=True):
            values = [member["score"] for member in members]
            assert summary["first_payload"] == members[0]["payload"]
            assert summary["last_payload"] == members[-1]["payload"]
            assert json.dumps(summary["tag"]) == key
            assert summary["count"] == len(values) and summary["sum_score"] == sum(values)
            exact = center + Fraction(sum(values), len(values))
            expected = int(exact) if exact.denominator == 1 else float(exact)
            assert summary["avg_shifted"] == expected, (trial, key, exact, summary)
            middle = center + Fraction(statistics.median(values))
            expected = int(middle) if middle.denominator == 1 else float(middle)
            assert summary["median_shifted"] == expected, (trial, key, middle, summary)
            assert summary["p0_shifted"] == center + min(values)
            assert summary["p99_shifted"] == center + percentile(values, 99)
            assert summary["p95_score"] == percentile(values, 95)
            assert summary["min_score"] == min(values) and summary["max_score"] == max(values)
            for op, reference in {"avg": statistics.mean, **moments}.items():
                actual = summary[f"{op}_score"]
                assert math.isclose(actual, reference(values), abs_tol=1e-13, rel_tol=1e-12)

        records = [
            {"id": i, "文本": word(), "cost": rng.randint(-500, 500)}
            for i in range(rng.randrange(1, 50))
        ]
        buf = io.StringIO(newline="")
        writer = csv.DictWriter(buf, fieldnames=records[0].keys(), quoting=csv.QUOTE_ALL)
        writer.writeheader()
        writer.writerows(records)
        data = buf.getvalue().encode()
        (work / "input.csv").write_bytes(data)
        assert decode("from-csv input.csv") == records
        assert decode("from-csv", data) == records
        assert int(run("from-csv | count", data)) == len(records)
        assert int(run("from-csv input.csv | math sum cost")) == sum(r["cost"] for r in records)
        assert int(run(f"from-csv | last {limit} | length", data)) == min(limit, len(records))
        output = run("from-json --stream | to-csv", encode(records))
        assert decode("from-csv", output) == records

        for offset in (0, 2**53, 2**63 - 10, -(2**63) + 10):
            numbers = [offset + row["score"] for row in rows]
            for op, reference in moments.items():
                actual = decode(f"from-json --stream | math {op}", encode(numbers))[0]
                assert math.isclose(actual, reference(numbers), abs_tol=1e-12, rel_tol=1e-12)
    print(f"Verified {checks} CLI runs with seed {seed}")


def precision(exe: Path, work: Path) -> None:
    """Compare final rounding with exact ratios, including cancellation."""
    rng = random.Random(4341543)

    def query(command: str, data: bytes = b"") -> list:
        proc = subprocess.run(
            [exe, "--norc", "-c", command],
            input=data,
            capture_output=True,
            timeout=60,
            cwd=work,
            env=environment(work),
        )
        assert not proc.returncode and not proc.stderr, (
            command,
            proc.returncode,
            proc.stderr[:250],
        )
        return json.loads(proc.stdout)

    lo, hi = -(2**63), 2**63
    expected = []
    with (work / "groups.jsonl").open("wb") as stream:
        for i in range(16500):
            n = rng.randrange(1, 41)
            centers = (
                hi - 2000,
                lo + 2000,
                2**53,
                -(2**53),
                2**52,
                -(2**52),
                2**62,
                -(2**62),
                0,
                rng.randrange(lo + 2000, hi - 2000),
            )
            center = centers[i % len(centers)]
            values = [center + rng.randrange(-2000, 2000) for _ in range(n)]
            if i % 13 == 0:
                values = [rng.randrange(lo, hi) for _ in range(n)]
            if i % 17 == 0:
                values[:2] = [hi - 1, lo]
            if i % 19 == 0:
                values = [center] * n
            for value in values:
                stream.write(b'{"i":%d,"v":%d}\n' % (i, value))
            mean = Fraction(sum(values), len(values))
            expected.append(int(mean) if mean.denominator == 1 else float(mean))
    result = query("from-ndjson --strict groups.jsonl | summarize --by i avg v | to-json")
    assert len(result) == len(expected)
    for i, (item, mean) in enumerate(zip(result, expected, strict=True)):
        assert item == {"i": i, "avg_v": mean}, (item, mean)
        if isinstance(mean, int):
            assert isinstance(item["avg_v"], int), (item, mean)

    checks = 0
    for bits in range(51, 64):
        for sign in (-1, 1):
            base = sign * 2**bits
            for delta in (-7, -3, -1, 0, 1, 3, 7):
                if not lo <= base + delta < hi:
                    continue
                # The .0 is significant. Exactly one input must be a float.
                data = f"[{base + delta},{-base}.0]".encode()
                for op in ("avg", "median"):
                    answer = query(f"from-json | math {op} | to-json", data)
                    assert answer == [delta / 2], (op, data, answer)
                    checks += 1
    print(f"Verified {len(expected)} group means and {checks} mixed averages and medians")

    # Round only the final exact ratio. Supply binary64 values as
    # round-tripping decimal strings to isolate the numeric fold from the
    # reader's handling of JSON number literals.
    cases = []
    with (work / "mixed.jsonl").open("wb") as stream:
        for i in range(2048):
            powers = [
                math.ldexp(rng.random() + 0.5, rng.randrange(-1074, 1010))
                for _ in range(rng.randrange(1, 16))
            ]
            values = [*powers, *(-v for v in powers)]
            if i % 4 == 0:
                # The smallest term decides which side of a tie to round.
                values.extend([2**53 + 1, rng.choice((-1e-17, 1e-17))])
            elif i % 4 == 1:
                values.extend([rng.randrange(lo, hi), rng.random(), -rng.random()])
            elif i % 4 == 2:
                values.append(math.ldexp(1.0, rng.randrange(-1074, -1021)))
            else:
                values.extend(powers[::2])
            rng.shuffle(values)
            for value in values:
                stream.write(encode({"i": i, "v": str(value)}) + b"\n")
            total = sum(map(Fraction, values), Fraction())
            cases.append({"i": i, "sum_v": float(total), "avg_v": float(total / len(values))})
    for mode in ("", " --runs"):
        command = f"from-ndjson --strict mixed.jsonl | summarize{mode} --by i sum v avg v | to-json"
        result = query(command)
        for item, reference in zip(result, cases, strict=True):
            assert item == reference, (command, item, reference)
    print(f"Verified {len(cases)} exact mixed sums and means in grouped and adjacent summaries")


def large(exe: Path, work: Path) -> None:
    n = 1_100_000
    with (
        (work / "data.jsonl").open("wb") as lines,
        (work / "data.json").open("wb") as document,
        (work / "compact.json").open("wb") as compact,
        (work / "data.csv").open("wb") as csv_file,
    ):
        document.write(b"[")
        compact.write(b"[")
        csv_file.write(b"n,grp,note\n")
        text = b"abcdefghij" * 6
        for i in range(n):
            line = b'{"n":%d,"grp":"g%d","note":"%s"}' % (i, i % 10, text)
            lines.write(line + b"\n")
            csv_file.write(b"%d,g%d,%s\n" % (i, i % 10, text))
            document.write((b"," if i else b"") + line)
            compact.write((b"," if i else b"") + b'{"n":%d,"k":%d}' % (i, i % 10))
        document.write(b"]\n")
        compact.write(b"]\n")

    def check(
        command: str,
        oversized_stdin: str | None = None,
        *,
        expected_error: bytes | None = None,
        limit_mib: int = 96,
    ) -> bytes:
        script = f"ulimit -v {limit_mib * 1024} || exit 99; " + command
        stats = work / "peak"
        source = work / oversized_stdin if oversized_stdin else Path(os.devnull)
        with source.open("rb") as stream:
            proc = subprocess.run(
                [GNU_TIME, "-f", "%M", "-o", stats, exe, "--norc", "-c", script],
                stdin=stream,
                cwd=work,
                env=environment(work),
                capture_output=True,
                timeout=180,
            )
        peak = int(stats.read_text().splitlines()[-1])
        print(f"{peak:6} KiB peak RSS   {command}")
        if oversized_stdin:
            assert proc.returncode == 1 and not proc.stdout, proc
            assert b"67108864 byte limit" in proc.stderr, proc
        elif expected_error:
            assert proc.returncode == 1 and not proc.stdout, proc
            assert proc.stderr == expected_error, proc
        else:
            assert proc.returncode == 0 and not proc.stderr, proc
        return proc.stdout

    expected = [
        {"grp": f"g{i}", "count": n // 10, "sum_n": (n // 10) * (2 * i + n - 10) // 2}
        for i in (9, 8, 7)
    ]
    width = n - n // 4
    windows = [
        (f"last {width}", width * (2 * n - width - 1) // 2),
        (f"drop {width}", (n - width) * (n - width - 1) // 2),
    ]
    descending = hashlib.sha256()
    for i in reversed(range(n)):
        descending.update(b"%d\n" % i)
    for reader, path in (
        ("from-ndjson --strict", "data.jsonl"),
        ("from-json --stream", "data.json"),
        ("from-csv", "data.csv"),
    ):
        assert (work / path).stat().st_size > 64 * 1024 * 1024
        result = check(
            f"{reader} {path} | summarize --by grp count sum n | sort-by -r sum_n | take 3 | to-json"
        )
        assert json.loads(result) == expected
        assert int(check(f"{reader} {path} | math sum n")) == n * (n - 1) // 2
        threshold = n // 3
        filtered = f"{reader} {path} | where n -gt {threshold} | get n | math sum"
        assert int(check(filtered)) == (n * (n - 1) - threshold * (threshold + 1)) // 2
        assert int(check(f"{reader} {path} | count")) == n
        buckets = check(f"{reader} {path} | histogram grp | select value count | to-json")
        assert json.loads(buckets) == [{"value": f"g{i}", "count": n // 10} for i in range(10)]
        column = check(f"{reader} {path} | sort-by -r n | get n | to-ndjson")
        assert hashlib.sha256(column).digest() == descending.digest()
        top = check(f"{reader} {path} | sort-by -r n | first 5 | to-json")
        assert json.loads(top) == [
            {"n": i, "grp": f"g{i % 10}", "note": text.decode()}
            for i in range(n - 1, n - 6, -1)
        ]
        selected = f"{reader} {path} | where grp == g9"
        assert int(check(selected + " | math sum n")) == expected[0]["sum_n"]
        assert json.loads(check(selected + " | summarize --by grp count sum n | to-json")) == expected[:1]
        assert int(check(f"{reader} {path} | last {n - 1} | count")) == n - 1
        for stage, expected_sum in windows:
            assert int(check(f"{reader} {path} | {stage} | math sum n")) == expected_sum
        check(f"{reader} | math sum n", oversized_stdin=path)
    # One row past a power of two forces the window to grow. Include a
    # wraparound, then compute multiple ranks without a second full buffer.
    tail = (1 << 20) + 1
    ranks = check(
        f"from-ndjson --strict data.jsonl | last {tail} | summarize p0 n median n p95 n | to-json",
        limit_mib=64,
    )
    assert json.loads(ranks) == [{
        "p0_n": n - tail,
        "median_n": n - tail + tail // 2,
        "p95_n": n - tail + (tail * 95 + 99) // 100 - 1,
    }]
    # This whole document fits the byte limit. Retaining all of its decoded
    # records would exceed the address space limit before the reducer runs.
    assert int(check("from-json compact.json | math sum n")) == n * (n - 1) // 2
    assert int(check("from-json compact.json | count")) == n
    counts = check("from-json compact.json | summarize count-distinct k count-nonnull k | to-json")
    assert json.loads(counts) == [{"count-distinct_k": 10, "count-nonnull_k": n}]
    buckets = check("from-json compact.json | where n -ge 0 | histogram k | get count | to-json")
    assert json.loads(buckets) == [n // 10] * 10
    selected = "from-json compact.json | where k == 9"
    assert int(check(selected + " | math sum n")) == expected[0]["sum_n"]
    assert int(check(selected + " | get n | math sum")) == expected[0]["sum_n"]
    assert int(check("from-json compact.json | get n | math sum")) == n * (n - 1) // 2
    check(
        f"from-json compact.json | where n == {n - 1} | get nn | count",
        expected_error=b"get: path 'nn' not found, did you mean 'n'?\n",
    )
    assert json.loads(check(selected + " | summarize --by k count sum n | to-json")) == [
        {"k": 9, "count": n // 10, "sum_n": expected[0]["sum_n"]}
    ]
    projected = "from-json compact.json | where n -ge 0 | get n"
    assert int(check(projected + " | math sum")) == n * (n - 1) // 2
    assert int(check(projected + " | count")) == n
    assert int(check(f"from-json compact.json | last {n - 1} | length")) == n - 1
    for stage, expected_sum in windows:
        assert int(check(f"from-json compact.json | {stage} | math sum n")) == expected_sum
    assert int(check("from-json compact.json | last | get n")) == n - 1
    assert int(check("from-json compact.json | take 1 | get n")) == 0
    column = check("from-json compact.json | sort-by -r n | get n | to-ndjson")
    assert hashlib.sha256(column).digest() == descending.digest()
    top = check("from-json compact.json | sort-by -r n | first 5 | to-json")
    assert json.loads(top) == [{"n": i, "k": i % 10} for i in range(n - 1, n - 6, -1)]
    summary = check("from-json compact.json | summarize --by k first n last n count | to-json")
    assert json.loads(summary) == [
        {"k": i, "first_n": i, "last_n": n - 10 + i, "count": n // 10} for i in range(10)
    ]
    stats = check(
        "from-json compact.json | summarize --by k p99 n p50 n median n p90 n p95 n | to-json"
    )
    assert json.loads(stats) == [
        {
            "k": i, "median_n": (n - 10) // 2 + i,
            **{f"p{p}_n": i + 10 * (p * (n // 10) // 100 - 1) for p in (50, 90, 95, 99)},
        }
        for i in range(10)
    ]
    assert int(check("lines data.jsonl | count")) == n
    assert int(check("from-csv data.csv | summarize --runs --by n | count")) == n
    (work / "weights.csv").write_text("grp,weight\ng0,2\ng1,3\n", encoding="utf-8")
    assert int(check("from-ndjson --strict data.jsonl | join-by grp weights.csv | math sum weight")) == n // 2
    top = check("from-csv data.csv | sort-by n | reverse | select n | take 5 | to-json")
    assert json.loads(top) == [{"n": n - 1 - i} for i in range(5)]
    # Both exports fit the 128 MiB file limit. Staging either entirely in
    # memory would exceed the 96 MiB address-space limit during growth.
    for limits in ("", "ulimit -f 131072 || exit 98; "):
        assert not check(limits + "from-csv data.csv | save rows.jsonl")
        assert file_digest(work / "rows.jsonl") == file_digest(work / "data.jsonl")
        assert not check(limits + "from-ndjson --strict data.jsonl | to-csv >rows.csv")
        assert file_digest(work / "rows.csv") == file_digest(work / "data.csv")
    assert not check("from-json --stream data.json | save final.json")
    assert int(check("from-json --stream final.json | math sum n")) == n * (n - 1) // 2
    print(f"Verified {n} rows per format under 96 MiB and a {tail}-row rank window under 64 MiB")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--jsh", type=Path, default=Path("target/release/jsh"))
    parser.add_argument("--trials", type=int, default=50)
    parser.add_argument("--seed", type=int, default=92173)
    parser.add_argument(
        "--precision",
        action="store_true",
        help="also check exact integer and mixed-input sums, averages and medians",
    )
    parser.add_argument(
        "--large", action="store_true", help="also check large files and input caps"
    )
    args = parser.parse_args()
    if not __debug__:
        parser.error("this script requires Python assertions")
    if args.trials < 0 or not (args.trials or args.large or args.precision):
        parser.error("choose positive trials, --precision or --large")
    if args.large and (not sys.platform.startswith("linux") or not GNU_TIME.is_file()):
        parser.error("--large requires Linux and GNU time (set GNU_TIME to its path)")
    exe = args.jsh.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="jsh-pipeline-checks-") as root:
        work = Path(root)
        if args.trials:
            randomized(exe, work, args.trials, args.seed)
        if args.precision:
            precision(exe, work)
        if args.large:
            large(exe, work)


if __name__ == "__main__":
    main()
