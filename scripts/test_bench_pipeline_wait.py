"""Check the GNU time wait mode and its independent per-run deadline."""

import io
import json
import signal
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import bench_value_pipelines as bench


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
                    patch("sys.argv", args),
                    patch("sys.stderr", io.StringIO()),
                    patch.object(bench, "GNU_TIME", Path(__file__)),
                    patch.object(subprocess, "run", side_effect=run) as timed,
                    patch.object(bench, "run_blocking", side_effect=run) as blocking,
                ):
                    bench.main()
                data = json.loads(result.read_text())
                self.assertEqual(data["wait_method"], method)
                self.assertEqual(data["cases"]["text_count"]["candidate"]["peak_rss_kib"], [17])
                self.assertEqual((timed.call_count, blocking.call_count), (0, 4) if options else (4, 0))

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


if __name__ == "__main__":
    unittest.main()
