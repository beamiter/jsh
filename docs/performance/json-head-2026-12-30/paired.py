#!/usr/bin/env python3
"""Median paired speedup (baseline time / candidate time) and 95% bootstrap interval.

Each report contributes its own non-overlapping blocks of four launch pairs.
Resample the same number of blocks with replacement within each report, then
pool the sampled pairs and take their median. The interval uses the 2.5th and
97.5th percentiles of those medians. A ratio above 1 favors the candidate.
"""
import argparse
import json
import math
import random
import statistics
import sys
from collections import defaultdict
from pathlib import Path


def interval(reports, draws, seed):
    rng = random.Random(seed)
    estimate = statistics.median(x for blocks in reports for block in blocks for x in block)
    samples = []
    for _ in range(draws):
        sample = []
        for blocks in reports:
            for _ in blocks:
                sample.extend(rng.choice(blocks))
        samples.append(statistics.median(sample))
    cuts = statistics.quantiles(samples, n=40, method="inclusive")
    return estimate, cuts[0], cuts[-1]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("reports", type=Path, nargs="+")
    parser.add_argument("--metric", choices=("ms", "cpu_ms"), default="ms")
    parser.add_argument("--draws", type=int, default=10000)
    parser.add_argument("--seed", type=int, default=20261230)
    args = parser.parse_args()
    if args.draws < 2 or len({p.resolve() for p in args.reports}) != len(args.reports):
        parser.error("use at least two draws and distinct report paths")

    groups = defaultdict(list)
    workloads = {}
    for path in args.reports:
        report = json.loads(path.read_text())
        hashes = report["binary_sha256"]
        if not hashes.get("baseline") or not hashes.get("candidate"):
            parser.error(f"{path}: need both binary hashes")
        for name, case in report["cases"].items():
            key = (hashes["baseline"], hashes["candidate"], report["rows"], report["wait_method"], name)
            signature = tuple(case.get(k) for k in (
                "command", "candidate_command", "stdin", "candidate_stdin", "saved", "output_sha256"
            ))
            if workloads.setdefault(key, signature) != signature:
                parser.error(f"{path}: incompatible commands, inputs or output for {name}")
            if "baseline" not in case or "candidate" not in case:
                parser.error(f"{path}: missing paired measurements for {name}")
            base, cand = (case[k][args.metric] for k in ("baseline", "candidate"))
            if len(base) != len(cand) or len(base) < 4:
                parser.error(f"{path}: need equal lengths and at least four pairs for {name}")
            if not all(math.isfinite(x) and x > 0 for x in base + cand):
                parser.error(f"{path}: expected positive finite times for {name}")
            ratios = [a / b for a, b in zip(base, cand)]
            if len(ratios) % 4:
                print(f"{path}: {name} omits {len(ratios) % 4} trailing pairs from both estimates",
                      file=sys.stderr)
            groups[key].append([ratios[i:i + 4] for i in range(0, len(ratios) - 3, 4)])

    print("baseline_sha256", "candidate_sha256", "rows", "wait", "case", "metric",
          "reports", "pairs", "median_speedup", "p025", "p975", sep="\t")
    for key, reports in sorted(groups.items()):
        stats = interval(reports, args.draws, args.seed)
        print(*key, args.metric, len(reports), 4 * sum(map(len, reports)),
              *(f"{x:.5f}" for x in stats), sep="\t")


if __name__ == "__main__":
    main()
