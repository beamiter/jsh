#!/usr/bin/env python3
"""Check sums and diagnostics for compact JSON and NDJSON around 96 and 128 bytes.

Uses only the Python standard library. With --baseline, also compare the two
shells' exit status, stdout (including PIPESTATUS) and stderr byte for byte.
With --shuffled, run the same mutations after warming the unordered layout index.
"""

import argparse
import json
from pathlib import Path
import re
import subprocess
import tempfile

# Widths exclude the delimiter. A compact run needs space for both
# the object and a comma (one byte) or CRLF (two bytes).
WIDTHS = (64, 78, 94, 95, 96, 97, 98, 113, 125, 126, 127, 128, 129)
READERS = ("from-ndjson --strict", "from-ndjson", "from-json")
COMMAND = r''' | math sum n; set -- "$?" "${PIPESTATUS[*]}"; printf 'stages=%s\n' "$2"; exit "$1"'''

# Each letter names a row's first key. The first two rows break FieldRun,
# then 'a' starts the sequence. Each subsequent miss predicts 'a' again,
# filling all eight slots with three recurring layouts. The next 'b' builds
# the index. An unseen 'z' must still be projected, then known keys resume
# before the mutation probes the indexed duplicate-n layout.
SHUFFLED = "nc" "anbnbcnc" "bcnncbnacbznacbn"

# Change a single fragment after several records with matching field widths.
# The first n is a decoy unless the mutation renames the final n.
CHANGES = (
    (b'"n":10017', (
        b'"z":10017', br'"\u006e":78901', b'"n":70000,"n":-99000',
        b'"":123', b'"n;:12345',
    )),
    (b"10017", (
        b"-20", b"   99", b"99999", b"01017", b"1001:", b"1001e",
        b"999999999999999999", b"1000000000000000000", b"-999999999999999999",
        b'"334"', b'"2"', b'"-37"', br'"\u0039"',
    )),
    (b"a2-3", (
        "汉3".encode(), "😇".encode(), br"a\-3", b"a\x80-3", b"\xed\xa0\x803",
        b"a2\x1f3", br'a\"3', br"\ud83d\ude01", b"", b"\x7f2-3",
        b" !#!", b"]#[#", b"\x7f[#[", b'a"21', br"a2\3",
        b"a2\xc0\x80", b"\xf4\x90\x80\x80", b"a2\x003",
    )),
    (b"345", (b"-00", b"045", b"987", b"false", b"aa1", b"123.4", b"-12", b'[{"n":9}]')),
    (b"-7", (b"00",)),
    (b"345,", (b"345;",)),
    (b'"ctx"', (br'"c\x"',)),
    (b"}", (b"}text",)),
)


def row(i: int, width: int, first: str = "n") -> bytes:
    raw = b'{"%s":-7,"ctx":"a2-3","x":345,"n":%d,"note":"%d"}' % (
        first.encode(), 10000 + i, i % 4,
    )
    return raw.replace(b"a2-3", b"a2-3" + b"q" * (width - len(raw)))


def cases(shuffled: bool = False):
    for width in WIDTHS:
        if shuffled:
            prefix = [row(i, width, key) for i, key in enumerate(SHUFFLED, 100)]
        else:
            prefix = [row(i, width) for i in range(13)]
        suffix = [row(i, width) for i in range(13, 16)]
        subtotal = sum(json.loads(item)["n"] for item in prefix + suffix)
        target = row(17, width)
        for old, replacements in CHANGES:
            for new in replacements:
                changed = target.replace(old, new, 1)
                if len(target) != width or changed == target:
                    raise ValueError(f"invalid fixture at width {width} for {old!r}")
                try:
                    # Decode explicitly. json.loads(bytes) tolerates some invalid UTF-8.
                    value = int(json.loads(changed.decode("utf-8"))["n"])
                except (UnicodeDecodeError, json.JSONDecodeError):
                    value = None
                rows = [*prefix, changed, *suffix]
                for reader in READERS:
                    if reader == "from-json":
                        data = b"[" + b",".join(rows) + b"]"
                    else:
                        data = b"\r\n".join(rows) + b"\r\n"
                    total = subtotal + value if value is not None else None
                    if value is None and reader == "from-ndjson":
                        total = subtotal
                    # Keep warm-up and mutation together even in an 8 KiB reader.
                    if len(data) > 8192:
                        raise ValueError("numeric fixture exceeds one read buffer")
                    yield (reader, width, old, new, len(prefix) + 1), data, total


def run(shell: Path, reader: str, work: Path):
    env = {"HOME": str(work), "TMPDIR": str(work), "PATH": "/usr/bin:/bin", "LC_ALL": "C.UTF-8"}
    # Use a regular file so complete records can be consumed in one buffer.
    with (work / "rows").open("rb") as source:
        proc = subprocess.run(
            [shell, "--norc", "-c", reader + COMMAND], cwd=work, env=env,
            stdin=source, capture_output=True, timeout=10,
        )
    return proc.returncode, proc.stdout, proc.stderr


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--jsh", required=True, type=Path)
    parser.add_argument("--baseline", type=Path)
    parser.add_argument("--shuffled", action="store_true",
                        help="warm the layout index with irregular records before each mutation")
    args = parser.parse_args()
    candidate = args.jsh.resolve()
    baseline = args.baseline.resolve() if args.baseline else None
    with tempfile.TemporaryDirectory(prefix="jsh-numeric-") as tmp:
        work = Path(tmp)
        for count, (case, data, total) in enumerate(cases(args.shuffled), 1):
            reader, line = case[0], case[-1]
            (work / "rows").write_bytes(data)
            result = run(candidate, reader, work)
            if total is None:
                if reader == "from-json":
                    error = (
                        rb"jsh: (cannot parse pipeline input as JSON: .+"
                        rb"|invalid UTF-8 at byte \d+ in JSON input)\n"
                    )
                else:
                    error = rb"jsh: from-ndjson: line %d, column \d+: (invalid UTF-8|invalid JSON: .+)\n" % line
                if result[:2] != (1, b"stages=1 1\n") or not re.fullmatch(error, result[2]):
                    raise SystemExit(f"{case!r}: expected input error, got {result!r}")
            elif result != (0, f"{total}\nstages=0 0\n".encode(), b""):
                raise SystemExit(f"{case!r}: expected sum {total}, got {result!r}")
            if baseline:
                reference = run(baseline, reader, work)
                if result != reference:
                    raise SystemExit(f"{case!r}: baseline {reference!r}, candidate {result!r}")
    kind = "shuffled numeric" if args.shuffled else "numeric"
    print(f"{count} {kind} row checks passed" + (" and matched baseline" if baseline else ""))


if __name__ == "__main__":
    main()
