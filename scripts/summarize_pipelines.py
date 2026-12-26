#!/usr/bin/env python3
"""Pool paired bench_value_pipelines.py reports and estimate timing and peak RSS changes.

By default all reports must cover the same cases. Use --case to select shared
workloads. Preserve file order and pair both builds within each launch round.
Resample contiguous nonoverlapping blocks independently within each report.
The block size must divide every report's sample count. Deltas are candidate
minus baseline in ms for time and KiB for peak RSS. In timed and blocking
reports each draw compares the two median peak RSS values using the same
blocks as wall time. P50 is the median. P95, P99 and the two endpoints of
the 95% bootstrap interval use nearest ranks. CPU percentiles and intervals
use child CPU time with the same resampled rounds as wall time. The change
in wall-time P99 minus P95 uses both ranks in each draw. Keep timed,
blocking and direct waits separate. Reports predating wait_method used timed waits.
"""

import argparse
import json
import statistics
from pathlib import Path

from bench_value_pipelines import COUNTERS, paired_first
from summarize_startup import check_digest, check_samples, interval, percentiles


LABELS = ("baseline", "candidate")
MEASURES = ("ms", "cpu_ms", "peak_rss_kib")


def case_identity(case):
    # Some benchmarks intentionally change the candidate invocation. Both
    # command lines and their input paths must be stable across reports.
    check_digest(case["output_sha256"], "output")
    paths = ("stdin", "candidate_stdin", "saved")
    fields = ("command", "candidate_command", *paths)
    for key in fields:
        value = case[key]
        if value is None and key in paths:
            continue
        if not isinstance(value, str) or not value.strip():
            raise ValueError(f"invalid {key}")
    return {key: case[key] for key in (*fields, "output_sha256")}


def summarize(args):
    reports = []
    groups = []
    total = 0
    cases = {}
    for path in args.files:
        try:
            report = json.loads(path.read_text(encoding="utf-8"))
            builds = {name: report["binary_sha256"][name] for name in LABELS}
            for name, digest in builds.items():
                check_digest(digest, name)
            rows, count = report["rows"], report["samples_per_binary"]
            if type(rows) is not int or rows <= 0:
                raise ValueError("rows must be a positive integer")
            if type(count) is not int or count <= 0 or count % args.block_size:
                raise ValueError("samples_per_binary must be a positive multiple of --block-size")
            if "order_seed" in report and type(report["order_seed"]) is not int:
                raise ValueError("order_seed must be an integer")
            if not isinstance(report["cases"], dict) or not report["cases"]:
                raise ValueError("expected a non-empty set of cases")
            method = report.get("wait_method", "timed")
            if method not in ("timed", "blocking", "direct"):
                raise ValueError("invalid wait_method")
            if reports:
                if method != first_method:
                    raise ValueError("wait_method differs from the first report")
                if builds != first_builds or rows != first_rows:
                    raise ValueError("binary digests or row count differ from the first report")
                if not args.case and set(report["cases"]) != set(cases):
                    raise ValueError("different workloads, use --case to select shared cases")
            else:
                first_builds, first_rows, first_method = builds, rows, method
            for name in args.case or report["cases"]:
                case = report["cases"][name]
                identity = case_identity(case)
                if cases.setdefault(name, identity) != identity:
                    raise ValueError(f"{name} command, input or output digest differs")
                metrics = ("ms", "cpu_ms", *COUNTERS) if method == "direct" else MEASURES
                check_samples(case, LABELS, count, metrics)
                if "order_seed" in report and case.get("first_build") != paired_first(
                    report["order_seed"], name, count
                ):
                    raise ValueError(f"{name} first_build does not match the seeded launch order")
            reports.append(report["cases"])
            groups.append(range(total // args.block_size, (total + count) // args.block_size))
            total += count
        except (KeyError, TypeError, ValueError, OverflowError, OSError) as exc:
            raise ValueError(f"{path}: invalid pipeline report ({exc})") from exc

    for name, case in cases.items():
        walls, cpus, rss = {}, {}, {}
        results = {}
        for label in LABELS:
            runs = [report[name][label] for report in reports]
            walls[label] = [x for run in runs for x in run["ms"]]
            cpus[label] = [x for run in runs for x in run["cpu_ms"]]
            results[label] = {
                "wall_ms": percentiles(walls[label]),
                "cpu_ms": percentiles(cpus[label]),
            }
            if first_method == "direct":
                results[label]["counter_totals"] = {
                    key: sum(sum(run[key]) for run in runs) for key in COUNTERS
                }
            else:
                rss[label] = [x for run in runs for x in run["peak_rss_kib"]]
                results[label]["median_peak_rss_kib"] = statistics.median(rss[label])
        case["results"] = results
        for percentile in (95, 99):
            key = f"p{percentile}"
            for measure, samples in (("wall", walls), ("cpu", cpus)):
                old, new = (results[label][f"{measure}_ms"][key] for label in LABELS)
                case[f"{key}_{measure}_delta_ms"] = round(new - old, 6)
                case[f"{key}_{measure}_interval_95_ms"] = interval(
                    args, groups, samples["baseline"], samples["candidate"], percentile=percentile
                )
        case["p99_minus_p95_wall_delta_ms"] = round(
            case["p99_wall_delta_ms"] - case["p95_wall_delta_ms"], 6
        )
        case["p99_minus_p95_wall_interval_95_ms"] = interval(
            args, groups, walls["baseline"], walls["candidate"], percentile=99, subtract_percentile=95
        )
        if first_method != "direct":
            old, new = (results[label]["median_peak_rss_kib"] for label in LABELS)
            case["median_peak_rss_delta_kib"] = round(new - old, 6)
            case["median_peak_rss_interval_95_kib"] = interval(
                args, groups, rss["baseline"], rss["candidate"], percentile=50
            )
    return {
        "wait_method": first_method,
        "rows": first_rows, "binary_sha256": first_builds, "samples_per_binary": total,
        "paired_bootstrap": {"seed": args.seed, "block_size": args.block_size, "draws": args.draws},
        "cases": cases,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--case", action="append", metavar="NAME", help="select a workload (repeatable)"
    )
    parser.add_argument("--block-size", type=int, default=4)
    parser.add_argument("--seed", type=int, default=811934)
    parser.add_argument("--draws", type=int, default=2000)
    parser.add_argument("files", type=Path, nargs="+")
    args = parser.parse_args()
    if args.block_size < 1 or args.draws < 1:
        parser.error("--block-size and --draws must be positive")
    if len({path.resolve() for path in args.files}) != len(args.files):
        parser.error("each pipeline report can be used only once")
    try:
        print(json.dumps(summarize(args), indent=2, allow_nan=False))
    except ValueError as exc:
        parser.error(str(exc))


if __name__ == "__main__":
    main()
