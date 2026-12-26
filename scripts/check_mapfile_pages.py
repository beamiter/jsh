#!/usr/bin/env python3
"""Check Linux mapfile page preparation and fallback using strace fault injection.

Run python3 scripts/check_mapfile_pages.py --jsh target/release/jsh [--baseline OLD].
Requires Linux, Python 3.10+ and strace with -X raw and inject support.
"""
import argparse
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
BLOCK = 64 * 1024
# Raw Linux MADV_POPULATE_WRITE (23) works even without symbolic decoding.
ADVICE = re.compile(r"madvise\((0x[\da-f]+), (\d+), 0x17\)\s+= (.*)")
KEEP = r'''mapfile rows || exit 70; printf '%s' "${rows[@]}"'''
RESTORE = r'''mapfile -t rows || exit 71; printf '%s\n' "${rows[@]}"'''
SECOND = r'''mapfile -t other < data || exit 72; printf '%s\n' "${other[@]}"'''


def check_calls(trace: str, label: str, arrays: int, inject: bool) -> int:
    page = os.sysconf("SC_PAGE_SIZE")
    calls = ADVICE.findall(trace)
    failures = 0
    for address, size, result in calls:
        if int(address, 16) % page or int(size) % page or not 0 < int(size) <= BLOCK:
            raise SystemExit(f"{label}: invalid page range {address} + {size}")
        if inject and not (result.startswith("-1 EINVAL ") and "(INJECTED)" in result):
            raise SystemExit(f"{label}: failed EINVAL injection: {result}")
        if result != "0":
            if not result.startswith(("-1 EINVAL ", "-1 ENOSYS ", "-1 EOPNOTSUPP ",
                                      "-1 EPERM ", "-1 EACCES ")):
                raise SystemExit(f"{label}: unexpected madvise result {result}")
            failures += 1
    # The first record is read separately, leaving less than a full
    # window for each bulk append. Large pages may never fit in a block.
    if page > BLOCK // 4 and not calls:
        return 0
    if inject or failures:
        if len(calls) != arrays or failures != arrays:
            raise SystemExit(f"{label}: expected one failure per array, got {calls}")
    elif (arrays and len(calls) <= arrays) or (not arrays and calls):
        raise SystemExit(f"{label}: expected multiple page preparations per array, got {calls}")
    if failures and not inject:
        print(f"{label}: kernel declined page preparation ({calls[0][2]}), checking fallback")
    return len(calls)


def check(args, work, name, script, data, expected, *, arrays=1, status=0, stderr=b""):
    path = work / "data"
    path.write_bytes(data)
    trace = work / "trace"
    counts = []
    runs = [("normal", args.jsh), ("EINVAL", args.jsh)]
    if args.baseline:
        runs.insert(0, ("baseline", args.baseline))
    for mode, exe in runs:
        label = f"{name}/{mode}"
        cmd = [str(exe.resolve(strict=True)), "--norc", "-c", script]
        if mode != "baseline":
            flags = ["strace", "-qq", "-X", "raw", "-e", "trace=madvise", "-o", str(trace)]
            if mode == "EINVAL":
                flags += ["-e", "inject=madvise:error=EINVAL"]
            cmd = flags + cmd
        with path.open("rb") as source:
            proc = subprocess.run(
                cmd, cwd=work, stdin=source, capture_output=True, timeout=10,
                env=dict(PATH=os.environ["PATH"], HOME=str(work), LC_ALL="C"),
            )
            pos = os.lseek(source.fileno(), 0, os.SEEK_CUR)
        if (proc.returncode, proc.stdout, proc.stderr, pos) != (status, expected, stderr, len(data)):
            raise SystemExit(
                f"{label}: status={proc.returncode}, stdout={len(proc.stdout)} bytes, "
                f"stderr={proc.stderr[:200]!r}, file offset={pos}"
            )
        if mode != "baseline":
            counts.append(check_calls(trace.read_text(), label, arrays, mode == "EINVAL"))
    print(f"{name}: passed, page calls normal={counts[0]}, injected={counts[1]}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--jsh", type=Path, default=ROOT / "target/release/jsh",
                        help="candidate shell (default: target/release/jsh)")
    parser.add_argument("--baseline", type=Path, help="also check these results on a prior jsh")
    args = parser.parse_args()
    if not sys.platform.startswith("linux") or not shutil.which("strace"):
        parser.error("requires Linux and strace with fault injection support")
    for path in (args.jsh, args.baseline):
        if path and not (path.is_file() and os.access(path, os.X_OK)):
            parser.error(f"missing or non-executable binary: {path}")
    page = os.sysconf("SC_PAGE_SIZE")
    if page > BLOCK // 4:
        print(f"{page}-byte pages may not fit. Checking output even if no advice is issued.")
    # Six windows of 32-byte records, with and without a final newline.
    lines = b"".join(b"%08d" % i + b" x\\y " + b"a" * 18 + b"\n" for i in range(6 * BLOCK // 32))
    tail = lines + b"last without LF"
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        check(args, work, "startup", "printf ready; exit 23", b"", b"ready", arrays=0, status=23)
        check(args, work, "restore LF", RESTORE, lines, lines)
        check(args, work, "keep LF", KEEP, lines, lines)
        check(args, work, "restore final LF", RESTORE, tail, tail + b"\n")
        check(args, work, "keep partial tail", KEEP, tail, tail)
        check(args, work, "two arrays", KEEP + "; " + SECOND, tail, tail * 2 + b"\n", arrays=2)
        check(args, work, "closed output", KEEP + " >&-", tail, b"", status=1,
              stderr=b"jsh: printf: write error: Bad file descriptor (os error 9)\n")


if __name__ == "__main__":
    main()
