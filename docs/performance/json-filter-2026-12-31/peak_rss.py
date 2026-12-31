#!/usr/bin/env python3
"""Linux per-process peak RSS for jsh JSON slices. Requires cc and an executable temporary directory."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import statistics
import subprocess
import tempfile

CASES = {
    "where_take": ("open events.json | where n -ge 50000 | take 5 | to-json", 50000),
    "where_last": ("open events.json | where n -lt 50000 | last 5 | to-json", 49995),
    "take": ("open events.json | take 5 | to-json", 0),
}
ROWS = 100_000
RUNS = 3
FLAGS = ["--norc", "-c"]
FIXTURE_SHA = "3bd74667b37f70980381c7e33aa46f179524e35156df7eb9e7dbaf1a6e89a101"

# Fork from a fresh C process to isolate jsh from Python's resident pages.
# Linux wait4 propagates the largest waited child peak. Reap any orphans too.
HELPER = r'''
#define _GNU_SOURCE
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/prctl.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <unistd.h>
int main(int argc, char **argv) {
    if (argc == 2) { /* check waited and orphaned grandchildren */
        pid_t child = fork();
        if (child == -1) return 121;
        if (!child) {
            volatile char *p = malloc(16<<20);
            if (!p) _exit(122);
            for (size_t i = 0; i < (16<<20); i += 4096) p[i] = 1;
            _exit(0);
        }
        if (*argv[1] == 'w' && waitpid(child, NULL, 0) != child) return 123;
        return 0;
    }
    if (prctl(PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0)) return 124;
    pid_t target = fork();
    if (target < 0) return 125;
    if (!target) {
        execv(argv[1], argv+1);
        _exit(127);
    }
    long peak = 0;
    int rc = 126, adopted = 0;
    for (;;) {
        int status;
        struct rusage usage;
        pid_t pid = wait4(-1, &status, 0, &usage);
        if (pid == -1 && errno == EINTR) continue;
        if (pid == -1 && errno == ECHILD) break;
        if (pid < 0) return 125;
        if (usage.ru_maxrss > peak) peak = usage.ru_maxrss;
        if (pid == target) rc = WIFEXITED(status) ? WEXITSTATUS(status) : 128+WTERMSIG(status);
        else adopted++;
    }
    FILE *out = fopen("rss.measure", "w");
    if (!out) return 125;
    fprintf(out, "%ld %d\n", peak, adopted);
    if (fclose(out)) return 125;
    return rc;
}
'''


def file_hash(path):
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for block in iter(lambda: source.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def write_fixture(path):
    # Same compact array and trailing newline as bench_value_pipelines.fixtures.
    with path.open("wb") as output:
        output.write(b"[")
        for i in range(ROWS):
            output.write((b"," if i else b"") + b'{"n":%d,"v":true,"tag":"text"}' % i)
        output.write(b"]\n")
    if file_hash(path) != FIXTURE_SHA:
        raise RuntimeError("fixture checksum mismatch")


def run(helper, argv, expected):
    report = helper.parent / "rss.measure"
    report.unlink(missing_ok=True)
    child = subprocess.run(
        [helper, *argv], cwd=helper.parent, stdin=subprocess.DEVNULL,
        env={"PATH": os.defpath, "HOME": str(helper.parent), "LC_ALL": "C.UTF-8"},
        capture_output=True, timeout=30,
    )
    actual = hashlib.sha256(child.stdout).hexdigest()
    if child.returncode or child.stderr or actual != expected:
        raise RuntimeError(
            f"{argv!r}: exit={child.returncode}, stderr={child.stderr[:300]!r}, "
            f"SHA-256={actual}, expected={expected}"
        )
    peak, adopted = map(int, report.read_text().split())
    return peak, adopted


def self_test(helper):
    true = shutil.which("true", path=os.defpath)
    if not true:
        raise RuntimeError("external true required for launcher control")
    empty = hashlib.sha256(b"").hexdigest()
    floor = [run(helper, [true, "probe"], empty)[0] for _ in range(RUNS)]
    probes = {mode: run(helper, [helper, mode], empty) for mode in ("waited", "orphaned")}
    for mode, (peak, adopted) in probes.items():
        if peak < 15000 or peak <= max(floor) or adopted != int(mode == "orphaned"):
            raise RuntimeError(f"descendant RSS self-test failed: {mode} {peak=} {adopted=}")
    return floor, probes


def measure(helper, shells, cmd, start, index, floor):
    values = [dict(n=i, v=True, tag="text") for i in range(start, start + 5)]
    expected = hashlib.sha256((json.dumps(values, indent=2) + "\n").encode()).hexdigest()
    peaks = {key: [] for key in shells}
    orders = []
    for i in range(RUNS):
        order = ["old", "new"] if (i + index) % 2 == 0 else ["new", "old"]
        orders.append(order)
        for key in order:
            peak, adopted = run(helper, [shells[key], *FLAGS, cmd], expected)
            if peak <= floor or adopted:
                raise RuntimeError(f"{key} {cmd}: unusual {peak=} or {adopted=}")
            peaks[key].append(peak)
    return {
        "command": cmd,
        "stdout_sha256": expected,
        "order": orders,
        "peak_rss_kib": peaks,
        "median_peak_rss_kib": {key: statistics.median(v) for key, v in peaks.items()},
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("old", "new", "out"):
        parser.add_argument(f"--{name}", type=Path, required=True)
    args = parser.parse_args()
    if platform.system() != "Linux":
        parser.error("Linux required")
    shells = {name: getattr(args, name).resolve(strict=True) for name in ("old", "new")}
    if args.out.exists() and any(args.out.samefile(path) for path in shells.values()):
        parser.error("--out must differ from both binaries")
    hashes = {key: file_hash(path) for key, path in shells.items()}
    with tempfile.TemporaryDirectory(prefix="jsh-rss-") as temp:
        fixture = Path(temp) / "events.json"
        write_fixture(fixture)
        helper = Path(temp) / "rss"
        subprocess.run(
            ["cc", "-O2", "-Wall", "-x", "c", "-", "-o", helper],
            cwd=temp, input=HELPER.encode(), check=True,
        )
        floor, probes = self_test(helper)
        result = {
            "method": "Linux wait4 ru_maxrss in KiB. Largest single-process peak across "
                      "jsh, waited descendants and subreaped orphans. A small C launcher "
                      "forks the measured binary after exec.",
            "kernel": platform.release(),
            "cpu_affinity": sorted(os.sched_getaffinity(0)),
            "sha256": hashes,
            "rows": ROWS,
            "fixture_sha256": FIXTURE_SHA,
            "fixture_bytes": fixture.stat().st_size,
            "launcher_control_bin_true_kib": floor,
            "descendant_check_kib_and_adopted": probes,
            "samples_per_binary": RUNS,
            "checks": "exit 0, stderr empty and expected stdout SHA-256 for every run",
            "flags": FLAGS,
            "cases": {},
        }
        for index, (name, (cmd, start)) in enumerate(CASES.items()):
            case = measure(helper, shells, cmd, start, index, max(floor))
            result["cases"][name] = case
            print(name, case["median_peak_rss_kib"])
        if file_hash(fixture) != FIXTURE_SHA or any(
            file_hash(path) != hashes[key] for key, path in shells.items()
        ):
            raise RuntimeError("binary or fixture replaced during run")
    args.out.write_text(json.dumps(result, indent=2) + "\n")


if __name__ == "__main__":
    main()
