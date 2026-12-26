#!/usr/bin/env python3
"""Pool bench_startup.py samples and estimate paired P95 and P99 changes.

Report the launch and wait time separately from the CPU consumed by the child.

Pass files in the desired sampling order. Within each file the bootstrap
resamples whole, nonoverlapping blocks of launch rounds with replacement,
keeping the two builds paired. Use a block size dividing each run length.
All deltas are candidate minus baseline. P50 is the median, with nearest
ranks for P95, P99 and the 2.5% and 97.5% interval endpoints.
"""

import argparse
import json
import math
import random
import re
import statistics
from pathlib import Path


def check_digest(value, name):
    if not isinstance(value, str) or not re.fullmatch(r"[0-9a-f]{64}", value):
        raise ValueError(f"invalid SHA-256 for {name}")


def check_samples(results, labels, count, keys):
    for name in labels:
        for key in keys:
            values = results[name][key]
            if not isinstance(values, list) or len(values) != count or not all(
                type(x) in (int, float) and math.isfinite(x) and x >= 0 for x in values
            ):
                raise ValueError(f"expected {count} finite nonnegative {name}.{key} samples")


def read_run(path, args, labels):
    try:
        report = json.loads(path.read_text(encoding="utf-8"))
        run = report["cases"][args.case][args.method]
        count = run["samples_per_binary"]
        if type(count) is not int or count <= 0 or count % args.block_size:
            raise ValueError("samples_per_binary must be a positive multiple of --block-size")
        digests = {name: report["binary_sha256"][name] for name in labels}
        for name, digest in digests.items():
            check_digest(digest, name)
        check_samples(run["results"], labels, count, ("ms", "cpu_ms"))
        return digests, count, run["results"]
    except (KeyError, TypeError, ValueError, OverflowError, OSError) as exc:
        raise ValueError(f"{path}: invalid startup report ({exc})") from exc


def percentiles(samples):
    ordered = sorted(samples)
    return {
        "p50": round(statistics.median(ordered), 6),
        "p95": ordered[(95 * len(ordered) - 1) // 100],
        "p99": ordered[(99 * len(ordered) - 1) // 100],
    }


def interval(args, groups, baseline, candidate, percentile=99, *, subtract_percentile=None):
    """Interval for the change in one rank or in the gap between two ranks.

    P50 uses the median, averaging both middle values for even sample counts.
    A gap uses both ranks of the same resampled observations in each draw.
    Subtracting the endpoints of separate intervals would lose that pairing.
    """
    # Sort once. A block drawn k times contributes k copies of each sample.
    def index(values):
        blocks = ((value, i // args.block_size) for i, value in enumerate(values))
        return sorted(blocks, reverse=True)

    def quantile(ranked, weights, rank):
        # Skip n - ceil(n * percentile / 100) observations from the top.
        skip = len(ranked) * (100 - rank) // 100
        average_middle = rank == 50 and len(ranked) % 2 == 0
        observations = iter(ranked)
        for value, block in observations:
            skip -= weights[block]
            if skip < 0:
                return value
            if skip == 0 and average_middle:
                # The middle falls between copies. Skip any undrawn blocks.
                lower = next(v for v, b in observations if weights[b])
                return (value + lower) / 2

    old, new = index(baseline), index(candidate)
    rng = random.Random(args.seed)
    changes = []
    for _ in range(args.draws):
        weights = [0] * (len(old) // args.block_size)
        for group in groups:
            for block in rng.choices(group, k=len(group)):
                weights[block] += 1
        delta = quantile(new, weights, percentile) - quantile(old, weights, percentile)
        if subtract_percentile is not None:
            delta -= (quantile(new, weights, subtract_percentile)
                      - quantile(old, weights, subtract_percentile))
        changes.append(delta)
    changes.sort()
    return [round(changes[(q * len(changes) - 1) // 40], 6) for q in (1, 39)]


def summarize(args):
    labels = (args.baseline, args.candidate)
    walls = {name: [] for name in labels}
    cpus = {name: [] for name in labels}
    groups, builds = [], None
    for path in args.files:
        digests, count, results = read_run(path, args, labels)
        if builds is not None and digests != builds:
            raise ValueError(f"{path}: binary digests differ from the first report")
        builds = digests
        start = len(walls[args.baseline]) // args.block_size
        groups.append(range(start, start + count // args.block_size))
        for name in labels:
            walls[name].extend(results[name]["ms"])
            cpus[name].extend(results[name]["cpu_ms"])
    summary = {
        name: {"wall_ms": percentiles(walls[name]), "cpu_ms": percentiles(cpus[name])}
        for name in labels
    }
    report = {
        "case": args.case, "method": args.method, "samples_per_binary": len(walls[args.baseline]),
        "baseline": args.baseline, "candidate": args.candidate, "results": summary,
        "paired_bootstrap": {"seed": args.seed, "block_size": args.block_size, "draws": args.draws},
    }
    for metric, samples in (("wall", walls), ("cpu", cpus)):
        for rank in (95, 99):
            old, new = (summary[name][f"{metric}_ms"][f"p{rank}"] for name in labels)
            key = f"p{rank}_{metric}"
            report[f"{key}_delta_ms"] = round(new - old, 6)
            report[f"{key}_interval_95_ms"] = interval(
                args, groups, samples[args.baseline], samples[args.candidate], rank
            )
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--case", default="simple")
    parser.add_argument("--method", choices=("blocking", "timed", "inherited"), default="blocking")
    parser.add_argument("--baseline", default="previous")
    parser.add_argument("--candidate", default="new")
    parser.add_argument("--block-size", type=int, default=40)
    parser.add_argument("--seed", type=int, default=811934)
    parser.add_argument("--draws", type=int, default=2000)
    parser.add_argument("files", type=Path, nargs="+")
    args = parser.parse_args()
    if args.block_size < 1 or args.draws < 1:
        parser.error("--block-size and --draws must be positive")
    if args.baseline == args.candidate:
        parser.error("use distinct build labels")
    if len(set(args.files)) != len(args.files):
        parser.error("each startup report can be used only once")
    try:
        print(json.dumps(summarize(args), indent=2, allow_nan=False))
    except ValueError as exc:
        parser.error(str(exc))


if __name__ == "__main__":
    main()
