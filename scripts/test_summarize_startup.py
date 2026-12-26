"""Check the startup report's paired resampling against explicit copies."""

import json
import os
import random
import statistics
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace

from unittest.mock import patch

import bench_value_pipelines as bench
import summarize_startup as startup


class StartupTests(unittest.TestCase):
    def test_launch_order_excludes_warmups_and_honors_custom_labels(self):
        commands = {label: ([label], None) for label in ("prev", "next")}
        plan = ["next", "next", "prev", "prev", "next"]
        proc = SimpleNamespace(returncode=0, stdout=b"", stderr=b"")
        with patch.object(bench.subprocess, "run", return_value=proc) as run:
            result = bench.direct_startup(Path("."), commands, len(plan), first_build=plan)
        order = [call.args[0][0] for call in run.call_args_list]
        self.assertEqual(result["first_build"], plan)
        self.assertEqual(order[12::2], plan)
        self.assertEqual(order[13::2], ["prev", "prev", "next", "next", "prev"])
        self.assertEqual(len(result["results"]["prev"]["ms"]), len(plan))
        for invalid in [[], ["prev"], ["unknown"] * len(plan)]:
            with self.assertRaises(ValueError):
                bench.direct_startup(Path("."), commands, len(plan), first_build=invalid)

    def test_inherited_launches_restore_environment_on_error(self):
        directory = Path("work")
        original = os.environ.copy()
        extra = {"ITEM": "spaces = *", "EMPTY": ""}

        def check(*args, **kwargs):
            self.assertIsNone(kwargs["env"])
            self.assertEqual(dict(os.environ), {**bench.environment(directory), **extra})
            raise TimeoutError("batch timeout")

        with patch.object(bench.subprocess, "run", side_effect=check):
            with self.assertRaisesRegex(TimeoutError, "batch timeout"):
                bench.direct_startup(
                    directory, {"one": (["jsh"], None)}, 1, timeout=None,
                    extra_env=extra, inherit_env=True,
                )
        self.assertEqual(dict(os.environ), original)

    def test_rank_boundaries(self):
        self.assertEqual(
            startup.percentiles(range(1, 101)), {"p50": 50.5, "p95": 95, "p99": 99}
        )
        self.assertEqual(startup.percentiles(range(1, 102))["p99"], 100)

    def test_paired_intervals_match_explicit_block_resampling(self):
        args = SimpleNamespace(seed=17, draws=200, block_size=10)
        groups = [range(10), range(10, 30)]
        old = [i * 7 % 113 for i in range(300)]
        new = [i * 11 % 131 for i in range(300)]
        rng = random.Random(args.seed)
        changes = []
        for _ in range(args.draws):
            blocks = [b for group in groups for b in rng.choices(group, k=len(group))]
            order = [i for b in blocks for i in range(10 * b, 10 * b + 10)]
            before, after = (sorted(values[i] for i in order)[296] for values in (old, new))
            changes.append(after - before)
        changes.sort()
        self.assertEqual(
            startup.interval(args, groups, old, new), [changes[4], changes[194]]
        )
        self.assertEqual(startup.interval(args, groups, old, old), [0, 0])

    def test_paired_median_intervals_match_explicit_block_resampling(self):
        args = SimpleNamespace(seed=23, draws=200, block_size=3)
        for count in (21, 24):
            with self.subTest(count=count):
                groups = [range(3), range(3, count // 3)]
                old = [i * 7 % 31 for i in range(count)]
                new = [i * 11 % 17 for i in range(count)]
                rng = random.Random(args.seed)
                changes = []
                for _ in range(args.draws):
                    blocks = [b for group in groups for b in rng.choices(group, k=len(group))]
                    order = [i for b in blocks for i in range(3 * b, 3 * b + 3)]
                    before, after = (statistics.median(v[i] for i in order) for v in (old, new))
                    changes.append(after - before)
                changes.sort()
                self.assertEqual(
                    startup.interval(args, groups, old, new, percentile=50),
                    [changes[4], changes[194]],
                )

    def test_startup_wall_and_cpu_tails_are_independent(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory, "one.json")
            args = SimpleNamespace(
                baseline="old", candidate="new", case="simple", method="blocking",
                seed=0, draws=100, block_size=100, files=[path],
            )
            results = {
                "old": {"ms": [200] * 100, "cpu_ms": [100] * 100},
                "new": {"ms": [180] * 95 + [250] * 5, "cpu_ms": [102] * 95 + [110] * 5},
            }
            path.write_text(json.dumps({
                "binary_sha256": {"old": "a" * 64, "new": "b" * 64},
                "cases": {"simple": {"blocking": {"samples_per_binary": 100, "results": results}}},
            }))
            report = startup.summarize(args)
            for name, value in (("p95_wall", -20), ("p99_wall", 50),
                                ("p95_cpu", 2), ("p99_cpu", 10)):
                self.assertEqual(report[name + "_delta_ms"], value)
                self.assertEqual(report[name + "_interval_95_ms"], [value, value])

    def test_pooling_checks_binaries_and_sample_counts(self):
        with tempfile.TemporaryDirectory() as directory:
            a, b = (Path(directory, name) for name in ("a", "b"))
            args = SimpleNamespace(
                baseline="old", candidate="new", case="simple", method="blocking",
                seed=41, draws=100, block_size=2, files=[a, b],
            )
            samples = {"ms": [2, 3], "cpu_ms": [1, 2]}
            run = {"samples_per_binary": 2, "results": {"old": samples, "new": samples}}
            report = {
                "binary_sha256": {"old": "a" * 64, "new": "b" * 64},
                "cases": {"simple": {"blocking": run}},
            }
            a.write_text(json.dumps(report))
            b.write_text(json.dumps(report))
            self.assertEqual(startup.summarize(args)["samples_per_binary"], 4)
            report["binary_sha256"]["new"] = "c" * 64
            b.write_text(json.dumps(report))
            with self.assertRaisesRegex(ValueError, "digests differ"):
                startup.summarize(args)
            samples["cpu_ms"].pop()
            b.write_text(json.dumps(report))
            with self.assertRaisesRegex(ValueError, "cpu_ms"):
                startup.summarize(args)


if __name__ == "__main__":
    unittest.main()
