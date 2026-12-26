"""Count stdin read destinations on Linux without recording absolute addresses."""

import argparse
import re
import subprocess
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[4] / "scripts"))
from bench_value_pipelines import changing_layouts, digest, file_digest, filtered_metrics


def inspect(binary, path, command, expected):
    with path.open("rb") as stream:
        result = subprocess.run(
            ["strace", "-qq", "-e", "trace=read", "-e", "raw=read", "--",
             str(binary), "--norc", "-c", command],
            stdin=stream, capture_output=True, check=True,
        )
    if digest(result.stdout) != expected:
        raise ValueError(f"unexpected sum for {command}")
    offsets = [
        int(addr, 16) % 4096
        for addr in re.findall(rb"read\(0, 0x([0-9a-fA-F]+), 0x10000\)", result.stderr)
    ]
    if not offsets:
        raise ValueError("expected hexadecimal strace output for 64 KiB reads")
    return len(offsets), sum(1 <= n <= 31 for n in offsets), sum(n % 64 == 0 for n in offsets)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binaries", nargs="+", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        workloads = {
            "dynamic": filtered_metrics(root, 300_000)["ndjson_dynamic_sum"],
            "rotating": changing_layouts(root, 300_000)["ndjson_changing_layout_sum"],
        }
        print("sha256 input syntax calls offset_1_to_31 aligned_64")
        for binary in args.binaries:
            checksum = file_digest(binary)
            for name, case in workloads.items():
                for syntax, cmd in [
                    ("plain", case.command),
                    ("quoted", case.command.replace("--strict", "'--strict'")),
                    ("stateful", ":; " + case.command),
                ]:
                    counts = inspect(binary.resolve(), root / case.stdin, cmd, case.expected)
                    print(checksum, name, syntax, *counts)


if __name__ == "__main__":
    main()
