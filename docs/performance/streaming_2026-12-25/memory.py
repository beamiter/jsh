#!/usr/bin/env python3
"""Compare peak KiB of a single numeric pipeline and the same query after a no-op.

Run at the repository root with three release paths and the output path.
Uses the benchmark's validated inputs and GNU time. Only memory is recorded.
"""
import argparse
import json
import os
from pathlib import Path
import random
import statistics
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "scripts"))
import bench_value_pipelines as bench


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("earlier", "previous", "new", "output"):
        parser.add_argument(name, type=Path)
    args = parser.parse_args()
    builds = {name: getattr(args, name).resolve(strict=True) for name in ("earlier", "previous", "new")}
    rows, rounds, seed = 300000, 32, 12340
    rng = random.Random(seed)
    report = {
        "binary_sha256": {key: bench.file_digest(path) for key, path in builds.items()},
        "rows": rows, "rounds": rounds, "seed": seed,
        "cpu_affinity": sorted(os.sched_getaffinity(0)), "cases": {},
    }
    with tempfile.TemporaryDirectory(prefix="jsh-rss-") as root:
        work = Path(root)
        for name, make in (
            ("ndjson_changing_layout_sum", bench.changing_layouts),
            ("ndjson_dynamic_sum", bench.filtered_metrics),
            ("ndjson_spaced_sum", bench.spaced_metrics),
        ):
            case = make(work, rows)[name]
            commands = {
                f"{key}-{mode}": [str(path), "--norc", "-c", prefix + case.command]
                for key, path in builds.items()
                for mode, prefix in (("single", ""), ("stateful", ":; "))
            }
            samples = {label: [] for label in commands}
            order = list(commands)
            for _ in range(rounds):
                rng.shuffle(order)
                for key in order:
                    _, rss, _ = bench.measure(work, commands[key], case.stdin, case, blocking_wait=True)
                    samples[key].append(rss)
            report["cases"][name] = {
                "command": case.command, "stdin": case.stdin, "output_sha256": case.expected,
                "peak_rss_kib": samples,
            }
            print(name, {k: statistics.median(v) for k, v in samples.items()}, flush=True)
    args.output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
