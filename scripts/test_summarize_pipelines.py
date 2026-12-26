"""Check pipeline timing, launch order and paired summaries."""

import contextlib
import io
import json
import random
import signal
import statistics
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

import bench_value_pipelines as bench
from summarize_pipelines import summarize


def report(first, count):
    values = list(range(first, first + count))
    case = {
        "command": "from-json | math sum n",
        "candidate_command": "from-json --stream | math sum n",
        "stdin": "input.json", "candidate_stdin": "input.json", "saved": None,
        "output_sha256": "f" * 64,
    }
    for label, wall in (("baseline", values), ("candidate", [i * 17 % 103 for i in values])):
        case[label] = {
            "ms": wall, "cpu_ms": [i / 2 for i in wall], "peak_rss_kib": [100 + i for i in wall],
        }
    return {
        "binary_sha256": {"baseline": "a" * 64, "candidate": "b" * 64},
        "rows": 300000, "samples_per_binary": count, "cases": {"sum": case},
    }


class PairOrderTests(unittest.TestCase):
    def test_reproducible_balanced_blocks_and_tails(self):
        for count in range(1, 32):
            first = bench.paired_first(0, "sum", count)
            self.assertEqual(first, bench.paired_first(0, "sum", count))
            self.assertEqual(len(first), count)
            for i in range(0, count, 4):
                block = first[i:i + 4]
                self.assertLessEqual(abs(block.count("baseline") - block.count("candidate")), 1)
        self.assertNotEqual(first, bench.paired_first(1, "sum", count))
        self.assertNotEqual(first, bench.paired_first(0, "count", count))

    def run_case(self, *options):
        with tempfile.TemporaryDirectory() as root:
            result = Path(root, "out.json")
            peer = [] if "--nushell" in options else ["--baseline", __file__]
            args = [
                "bench", *peer, "--candidate", bench.__file__,
                "--case", "text_count", "--samples", "9", "--warmups", "1",
                "--rows", "8", "--output", str(result), *options,
            ]
            with (
                mock.patch("sys.argv", args),
                mock.patch.object(bench, "GNU_TIME", Path(__file__)),
                mock.patch.object(bench, "measure", return_value=(2, 3, 1)) as measure,
                contextlib.redirect_stderr(io.StringIO()),
            ):
                bench.main()
            order = [
                "baseline" if call.args[1][0] == str(Path(__file__).resolve()) else "candidate"
                for call in measure.call_args_list
            ]
            return json.loads(result.read_text()), order

    def test_report_matches_measured_order_without_warmups(self):
        data, order = self.run_case("--order-seed", "0")
        self.assertEqual(data["order_seed"], 0)
        self.assertEqual(data["cases"]["text_count"]["first_build"], order[2::2])
        self.assertEqual(order[2::2], bench.paired_first(0, "text_count", 9))
        self.assertEqual(len(order), 20)
        self.assertTrue(all(a != b for a, b in zip(order[::2], order[1::2])))

    def test_unseeded_reports_keep_alternating_order(self):
        data, order = self.run_case()
        self.assertNotIn("order_seed", data)
        self.assertNotIn("first_build", data["cases"]["text_count"])
        self.assertEqual(order, ["candidate", "baseline", "baseline", "candidate"] * 5)

    def test_unsupported_modes_are_rejected(self):
        for args in [
            ("--references",), ("--nushell",), ("--startup-samples", "2"),
            ("--case", "json_percentiles"), ("--direct-wait", "--blocking-wait"),
        ]:
            with self.subTest(args=args), self.assertRaises(SystemExit) as err:
                self.run_case("--order-seed", "1", *args)
            self.assertEqual(err.exception.code, 2)


class PipelineWaitTests(unittest.TestCase):
    def test_wait_mode_matches_report_for_warmups_and_samples(self):
        def run(args, *, stdin, stdout, timeout, **kwargs):
            self.assertEqual(timeout, 120)
            stdout.write(f"{len(stdin.readlines())}\n".encode())
            Path(args[4]).write_text("17\n")
            return subprocess.CompletedProcess(args, 0, stderr=b"")

        for options, method in (([], "timed"), (["--blocking-wait"], "blocking")):
            with self.subTest(method=method), tempfile.TemporaryDirectory() as root:
                result = Path(root, "out.json")
                args = [
                    "bench", "--baseline", __file__, "--candidate", bench.__file__,
                    "--case", "text_count", "--samples", "1", "--warmups", "1",
                    "--rows", "8", "--order-seed", "1", "--output", str(result), *options,
                ]
                with (
                    mock.patch("sys.argv", args),
                    mock.patch("sys.stderr", io.StringIO()),
                    mock.patch.object(bench, "GNU_TIME", Path(__file__)),
                    mock.patch.object(subprocess, "run", side_effect=run) as timed,
                    mock.patch.object(bench, "run_blocking", side_effect=run) as blocking,
                ):
                    bench.main()
                data = json.loads(result.read_text())
                self.assertEqual(data["wait_method"], method)
                self.assertEqual(data["cases"]["text_count"]["candidate"]["peak_rss_kib"], [17])
                self.assertEqual((timed.call_count, blocking.call_count), (0, 4) if options else (4, 0))

    def test_direct_launch_skips_gnu_time_and_excludes_warmup_counters(self):
        with tempfile.TemporaryDirectory() as root:
            folder = Path(root)
            shell = folder / "count"
            shell.write_text("#!/bin/sh\nwc -l\n")
            shell.chmod(0o700)
            result = folder / "out.json"
            args = [
                "bench", "--baseline", str(shell), "--candidate", str(shell),
                "--case", "text_count", "--samples", "4", "--warmups", "2",
                "--rows", "8", "--order-seed", "1", "--output", str(result), "--direct-wait",
            ]
            with (
                mock.patch("sys.argv", args), mock.patch("sys.stderr", io.StringIO()),
                mock.patch.object(bench, "GNU_TIME", folder / "unavailable"),
            ):
                bench.main()
            report = json.loads(result.read_text())
            self.assertEqual(report["wait_method"], "direct")
            settings = SimpleNamespace(case=None, files=[result], block_size=4, draws=5, seed=7)
            case = summarize(settings)["cases"]["text_count"]
            self.assertNotIn("median_peak_rss_delta_kib", case)
            self.assertNotIn("median_peak_rss_interval_95_kib", case)
            summary = case["results"]
            for label in ("baseline", "candidate"):
                series = report["cases"]["text_count"][label]
                self.assertNotIn("peak_rss_kib", series)
                self.assertNotIn("median_peak_rss_kib", summary[label])
                for key in bench.COUNTERS:
                    self.assertEqual(len(series[key]), 4)
                    self.assertEqual(sum(series[key]), summary[label]["counter_totals"][key])
            series["ru_nivcsw"].pop()
            result.write_text(json.dumps(report))
            with self.assertRaisesRegex(ValueError, "ru_nivcsw"):
                summarize(settings)

    def test_direct_launch_still_checks_bytes_and_exit_status(self):
        with tempfile.TemporaryDirectory() as root:
            case = bench.Case("true", bench.digest(b"ok"))
            for cmd in ("printf wrong", "printf ok; exit 23", "printf ok; echo bad >&2"):
                with self.subTest(cmd=cmd), self.assertRaises(RuntimeError):
                    bench.measure(Path(root), ["/bin/sh", "-c", cmd], None, case, direct={})

    def test_blocking_reports_exit_status_and_stderr(self):
        handler = signal.getsignal(signal.SIGALRM)
        result = bench.run_blocking(
            [sys.executable, "-c", "import sys; sys.stderr.write('error'); sys.exit(23)"],
            stderr=subprocess.PIPE, timeout=10,
        )
        self.assertEqual((result.returncode, result.stderr), (23, b"error"))
        self.assertEqual(signal.getsignal(signal.SIGALRM), handler)
        self.assertEqual(signal.getitimer(signal.ITIMER_REAL), (0, 0))

    def test_alarm_interrupts_stderr_read_and_wait(self):
        handler = signal.getsignal(signal.SIGALRM)
        for stderr in (subprocess.PIPE, subprocess.DEVNULL):
            with self.subTest(stderr=stderr), self.assertRaises(subprocess.TimeoutExpired):
                bench.run_blocking(
                    [sys.executable, "-c", "import time; time.sleep(2)"],
                    stderr=stderr, timeout=0.05,
                )
            self.assertEqual(signal.getsignal(signal.SIGALRM), handler)
            self.assertEqual(signal.getitimer(signal.ITIMER_REAL), (0, 0))


class PipelineTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.a, self.b = [Path(directory.name, name) for name in ("a", "b")]
        self.args = SimpleNamespace(
            case=None, files=[self.a, self.b], block_size=4, draws=200, seed=31,
        )
        self.a.write_text(json.dumps(report(1, 20)))
        self.b.write_text(json.dumps(report(21, 40)))

    def test_nearest_ranks_and_paired_blocks_within_files(self):
        # At 120 observations P99 is the second largest sample.
        self.b.write_text(json.dumps(report(21, 100)))
        summary = summarize(self.args)
        self.assertEqual(summary["samples_per_binary"], 120)
        case = summary["cases"]["sum"]
        old = case["results"]["baseline"]
        self.assertEqual(old["wall_ms"], {"p50": 60.5, "p95": 114, "p99": 119})
        self.assertEqual(old["cpu_ms"], {"p50": 30.25, "p95": 57, "p99": 59.5})
        self.assertEqual(old["median_peak_rss_kib"], 160.5)
        new = sorted(i * 17 % 103 for i in range(1, 121))
        self.assertEqual(case["p95_wall_delta_ms"], new[113] - 114)
        self.assertEqual(case["p99_wall_delta_ms"], new[118] - 119)
        self.assertEqual(case["median_peak_rss_delta_kib"], statistics.median(new) - 60.5)

        # Explicitly copy the same resampled rounds for both builds and tails.
        rng = random.Random(self.args.seed)
        changes = {"p95": [], "p99": []}
        rss = []
        for _ in range(self.args.draws):
            blocks = rng.choices(range(5), k=5) + rng.choices(range(5, 30), k=25)
            baseline = sorted(4 * block + i for block in blocks for i in range(1, 5))
            candidate = sorted(i * 17 % 103 for i in baseline)
            changes["p95"].append(candidate[113] - baseline[113])
            changes["p99"].append(candidate[118] - baseline[118])
            rss.append(statistics.median(candidate) - statistics.median(baseline))
        rss.sort()
        self.assertEqual(case["median_peak_rss_interval_95_kib"], [rss[4], rss[194]])
        gaps = sorted(b - a for a, b in zip(changes["p95"], changes["p99"], strict=True))
        self.assertEqual(case["p99_minus_p95_wall_delta_ms"], new[118] - new[113] - 5)
        self.assertEqual(case["p99_minus_p95_wall_interval_95_ms"], [gaps[4], gaps[194]])
        for key, deltas in changes.items():
            deltas.sort()
            self.assertEqual(case[f"{key}_wall_interval_95_ms"], [deltas[4], deltas[194]])
            self.assertEqual(case[f"{key}_cpu_interval_95_ms"], [deltas[4] / 2, deltas[194] / 2])

    def test_same_binary_control_stays_separate_from_version_comparisons(self):
        control = report(21, 40)
        control["binary_sha256"]["baseline"] = control["binary_sha256"]["candidate"]
        case = control["cases"]["sum"]
        case["candidate"]["ms"] = case["baseline"]["ms"].copy()
        case["candidate"]["cpu_ms"] = case["baseline"]["cpu_ms"].copy()
        case["candidate"]["cpu_ms"][-1] = 42
        self.b.write_text(json.dumps(control))
        with self.assertRaisesRegex(ValueError, "binary digests"):
            summarize(self.args)

        self.args.files = [self.b]
        result = summarize(self.args)["cases"]["sum"]
        self.assertEqual(result["p99_wall_interval_95_ms"], [0, 0])
        self.assertEqual(result["p99_cpu_delta_ms"], 12)
        self.assertEqual(result["p99_cpu_interval_95_ms"], [0, 12])
        self.assertEqual(result["results"]["candidate"]["cpu_ms"]["p99"], 42)
        self.assertEqual(result["results"]["baseline"]["cpu_ms"]["p99"], 30)

    def test_constant_speedup_leaves_tail_gap_unchanged(self):
        data = report(1, 200)
        case = data["cases"]["sum"]
        case["candidate"]["ms"] = [v - 1 for v in case["baseline"]["ms"]]
        self.a.write_text(json.dumps(data))
        self.args.files = [self.a]
        result = summarize(self.args)["cases"]["sum"]
        self.assertEqual(result["p99_wall_delta_ms"], -1)
        self.assertEqual(result["p99_minus_p95_wall_delta_ms"], 0)
        self.assertEqual(result["p99_minus_p95_wall_interval_95_ms"], [0, 0])

    def test_odd_sample_count_with_constant_peak_rss_change(self):
        data = report(1, 27)
        data["wait_method"] = "blocking"
        case = data["cases"]["sum"]
        case["candidate"]["peak_rss_kib"] = [v - 12 for v in case["baseline"]["peak_rss_kib"]]
        self.a.write_text(json.dumps(data))
        self.args.files = [self.a]
        self.args.block_size = 3
        result = summarize(self.args)["cases"]["sum"]
        self.assertEqual(result["results"]["baseline"]["median_peak_rss_kib"], 114)
        self.assertEqual(result["results"]["candidate"]["median_peak_rss_kib"], 102)
        self.assertEqual(result["median_peak_rss_delta_kib"], -12)
        self.assertEqual(result["median_peak_rss_interval_95_kib"], [-12, -12])

    def test_wait_methods_do_not_mix(self):
        data = report(21, 40)
        for method in ("timed", "blocking", "direct", "invalid", None, False):
            data["wait_method"] = method
            self.b.write_text(json.dumps(data))
            with self.subTest(method=method):
                if method == "timed":
                    self.assertEqual(summarize(self.args)["wait_method"], "timed")
                else:
                    with self.assertRaisesRegex(ValueError, "wait_method"):
                        summarize(self.args)
        self.args.files = [self.b]
        data["wait_method"] = "blocking"
        self.b.write_text(json.dumps(data))
        self.assertEqual(summarize(self.args)["wait_method"], "blocking")

    def test_select_shared_workload(self):
        data = report(21, 40)
        data["cases"]["extra"] = data["cases"]["sum"]
        self.b.write_text(json.dumps(data))
        with self.assertRaisesRegex(ValueError, "different workloads"):
            summarize(self.args)
        self.args.case = ["sum"]
        self.assertEqual(list(summarize(self.args)["cases"]), ["sum"])

    def test_seeded_order_is_checked_alongside_legacy_reports(self):
        data = report(21, 40)
        data["order_seed"] = 0
        case = data["cases"]["sum"]
        order = bench.paired_first(0, "sum", 40)
        case["first_build"] = order
        self.b.write_text(json.dumps(data))
        self.assertEqual(summarize(self.args)["samples_per_binary"], 60)

        for broken in (order[:-1], order + order[:1], order[1:] + order[:1], None):
            with self.subTest(broken=broken):
                if broken is None:
                    del case["first_build"]
                else:
                    case["first_build"] = broken
                self.b.write_text(json.dumps(data))
                with self.assertRaisesRegex(ValueError, "sum first_build"):
                    summarize(self.args)

    def test_incompatible_runs_are_rejected(self):
        for path, value in [
            ("rows", 100), ("samples_per_binary", 39),
            ("order_seed", False), ("order_seed", None), ("order_seed", "0"),
            ("binary_sha256.candidate", "c" * 64), ("binary_sha256.baseline", "bad"),
            ("cases.sum.output_sha256", "d" * 64), ("cases.sum.candidate_command", "other"),
            ("cases.sum.stdin", "other.json"), ("cases.sum.baseline.ms", []),
            ("cases.sum.candidate.cpu_ms", [float("nan")] * 40),
            ("cases.sum.baseline.peak_rss_kib", [-1] * 40),
        ]:
            with self.subTest(path=path):
                data = target = report(21, 40)
                *parents, key = path.split(".")
                for parent in parents:
                    target = target[parent]
                target[key] = value
                self.b.write_text(json.dumps(data))
                with self.assertRaises(ValueError):
                    summarize(self.args)


if __name__ == "__main__":
    unittest.main()
