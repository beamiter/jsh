#!/usr/bin/env python3
"""Compare GNU time peak RSS across independent executable copies on Linux.

From the repo root, set GNU_TIME if GNU time is outside /usr/bin.
    python3 docs/performance/environment_2026-12-26/copies.py collect BASE NEW RAW 3 0 2 4
    python3 docs/performance/environment_2026-12-26/copies.py summarize RAW

Each raw round lists [label, KiB] pairs in launch order. Label medians pool
all measured launches. For each contrast, subtract the two six-run medians
within each group, then take the median of the group differences. Each draw
resamples whole groups with replacement within each CPU, keeping all three
contrasts paired. Interval endpoints are the nearest 2.5% and 97.5% ranks.
"""
import argparse
import itertools
import json
import os
import random
import shutil
import sys
import tempfile
from pathlib import Path
from statistics import median

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "scripts"))
import bench_value_pipelines as bench

ROWS = 300_000
GROUPS = 12
SEED = 811934
DRAWS = 2000
LABELS = ("old", "new", "twin")
ORDERS = list(itertools.permutations(LABELS))
CONTRASTS = (("new", "old"), ("twin", "old"), ("new", "twin"))


def run_case(work, paths, case, warmup, rng):
    def launch(order):
        peaks = []
        for label in order:
            command = [str(paths[label]), "--norc", "-c", case.command]
            _, rss, _ = bench.measure(work, command, case.stdin, case, blocking_wait=True)
            peaks.append([label, rss])
        return peaks

    return {
        "warmup": launch(warmup),
        "rounds": [launch(order) for order in rng.sample(ORDERS, len(ORDERS))],
    }


def collect(base, new, cpus):
    sources = {"old": base, "new": new, "twin": new}
    hashes = {label: bench.file_digest(path) for label, path in sources.items()}
    rng = random.Random(SEED)
    groups = []
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp).resolve()
        cases = {
            name: fixture(work, ROWS)[name]
            for name, fixture in (
                ("ndjson_dynamic_sum", bench.filtered_metrics),
                ("ndjson_changing_layout_sum", bench.changing_layouts),
                ("ndjson_spaced_sum", bench.spaced_metrics),
            )
        }
        for cpu in cpus:
            os.sched_setaffinity(0, {cpu})
            # Keep all 36 files until this CPU's last group to avoid inode reuse.
            with tempfile.TemporaryDirectory(dir=work) as folder:
                for i in range(GROUPS):
                    order = ORDERS[i % len(ORDERS)]
                    paths = {}
                    for pos, label in enumerate(order):
                        path = Path(folder) / f"jsh-{i:02d}-{pos}"
                        shutil.copyfile(sources[label], path)
                        path.chmod(0o700)
                        if bench.file_digest(path) != hashes[label]:
                            raise ValueError(f"copy digest mismatch for {label}")
                        paths[label] = path
                    results = {}
                    warmup = ORDERS[(i + 1) % len(ORDERS)]
                    for name in bench.rotated_order(list(cases), i):
                        results[name] = run_case(work, paths, cases[name], warmup, rng)
                    groups.append({
                        "cpu": cpu, "group": i, "copy_order": order,
                        "inode": {key: path.stat().st_ino for key, path in paths.items()},
                        "cases": results,
                    })
            print(f"CPU {cpu} complete", file=sys.stderr, flush=True)
        return {
            "rows": ROWS, "cpus": cpus, "seed": SEED, "binary_sha256": hashes,
            "cases": {
                name: {"command": case.command, "output_sha256": case.expected,
                       "stdin_sha256": bench.file_digest(work / case.stdin)}
                for name, case in cases.items()
            },
            "groups": groups,
        }


def summarize(data):
    summary = {}
    for name in data["cases"]:
        pooled = {label: [] for label in LABELS}
        strata = {cpu: [] for cpu in data["cpus"]}
        for group in data["groups"]:
            rounds = group["cases"][name]["rounds"]
            orders = [tuple(label for label, rss in run) for run in rounds]
            if sorted(orders) != sorted(ORDERS):
                raise ValueError(f"incomplete launch orders for {name}")
            samples = {label: [] for label in LABELS}
            for run in rounds:
                for label, rss in run:
                    samples[label].append(rss)
                    pooled[label].append(rss)
            middle = {label: median(values) for label, values in samples.items()}
            strata[group["cpu"]].append([middle[a] - middle[b] for a, b in CONTRASTS])
        if any(len(rows) != GROUPS for rows in strata.values()):
            raise ValueError("incomplete CPU group")

        rng = random.Random(data["seed"])
        observed = [row for rows in strata.values() for row in rows]
        draws = [[] for _ in CONTRASTS]
        for _ in range(DRAWS):
            chosen = [row for rows in strata.values() for row in rng.choices(rows, k=len(rows))]
            for i, column in enumerate(zip(*chosen)):
                draws[i].append(median(column))
        differences = {}
        for i, (a, b) in enumerate(CONTRASTS):
            ordered = sorted(draws[i])
            differences[f"{a}-{b}"] = {
                "median": median(row[i] for row in observed),
                "interval_95": [ordered[(q * DRAWS - 1) // 40] for q in (1, 39)],
            }
        summary[name] = {
            "median_peak_rss_kib": {label: median(values) for label, values in pooled.items()},
            "paired_group_delta_kib": differences,
        }
    return {
        "rows": data["rows"], "cpus": data["cpus"], "groups": len(data["groups"]),
        "seed": data["seed"], "draws": DRAWS, "cases": summary,
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    collect_args = commands.add_parser("collect")
    collect_args.add_argument("base", type=Path)
    collect_args.add_argument("new", type=Path)
    collect_args.add_argument("raw", type=Path)
    collect_args.add_argument("cpus", nargs="+", type=int)
    commands.add_parser("summarize").add_argument("raw", type=Path)
    args = parser.parse_args()
    if args.action == "collect":
        if len(set(args.cpus)) != len(args.cpus):
            parser.error("use distinct CPUs")
        raw = collect(args.base, args.new, args.cpus)
        args.raw.write_text(json.dumps(raw) + "\n")
    else:
        print(json.dumps(summarize(json.loads(args.raw.read_text())), indent=2))
