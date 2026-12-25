"""Verify paired pipeline summaries on uneven runs and malformed reports."""

import json
import random
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace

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
        summary = summarize(self.args)
        self.assertEqual(summary["samples_per_binary"], 60)
        case = summary["cases"]["sum"]
        old = case["results"]["baseline"]
        self.assertEqual(old["wall_ms"], {"p50": 30.5, "p95": 57, "p99": 60})
        self.assertEqual(old["cpu_ms"], {"p50": 15.25, "p95": 28.5})
        self.assertEqual(old["median_peak_rss_kib"], 130.5)
        new_p95 = sorted(i * 17 % 103 for i in range(1, 61))[56]
        self.assertEqual(case["p95_wall_delta_ms"], new_p95 - 57)

        # Explicitly copy the same resampled rounds for both builds.
        rng = random.Random(self.args.seed)
        changes = []
        for _ in range(self.args.draws):
            blocks = rng.choices(range(5), k=5) + rng.choices(range(5, 15), k=10)
            baseline = [4 * block + i for block in blocks for i in range(1, 5)]
            candidate = [i * 17 % 103 for i in baseline]
            changes.append(sorted(candidate)[56] - sorted(baseline)[56])
        changes.sort()
        self.assertEqual(case["p95_wall_interval_95_ms"], [changes[4], changes[194]])

    def test_select_shared_workload(self):
        data = report(21, 40)
        data["cases"]["extra"] = data["cases"]["sum"]
        self.b.write_text(json.dumps(data))
        with self.assertRaisesRegex(ValueError, "different workloads"):
            summarize(self.args)
        self.args.case = ["sum"]
        self.assertEqual(list(summarize(self.args)["cases"]), ["sum"])

    def test_incompatible_runs_are_rejected(self):
        for path, value in [
            ("rows", 100), ("samples_per_binary", 39),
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
