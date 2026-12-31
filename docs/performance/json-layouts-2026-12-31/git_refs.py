#!/usr/bin/env python3
"""Compare fresh jsh processes completing a tag in a local Git repository."""
import argparse
import hashlib
import json
import os
import random
import resource
import statistics
import subprocess
import tempfile
import time
from pathlib import Path

TAGS, WARMUPS, PAIRS, SEED = 6000, 4, 48, 92173
CASE, PREFIX = "git_checkout_tag", "tag-000001"


def sha(data):
    return hashlib.sha256(data).hexdigest()


def cpu_ms():
    r = resource.getrusage(resource.RUSAGE_CHILDREN)
    return (r.ru_utime + r.ru_stime) * 1000


def command(prefix):
    return f"debug-completion 'git checkout {prefix}'"


def expected(prefix, item):
    menu = f"count:  1\n  {item}\n" if item else "count:  0\n"
    return (f'line:   git checkout {prefix}\nword:   "{prefix}" (from byte 13)\n'
            f'source: command argument\n{menu}').encode()


def benchmark(root, binaries):
    home, repo = root / "home", root / "repo"
    home.mkdir()
    repo.mkdir()
    env = dict(PATH="/usr/bin:/bin", HOME=str(home), LC_ALL="C.UTF-8", NO_COLOR="1",
               GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull,
               GIT_DEFAULT_HASH="sha1", GIT_DEFAULT_REF_FORMAT="files",
               GIT_AUTHOR_DATE="2000-01-01T00:00:00Z", GIT_COMMITTER_DATE="2000-01-01T00:00:00Z")

    def run(*argv):
        p = subprocess.run(argv, cwd=repo, env=env, stdin=subprocess.DEVNULL, capture_output=True, timeout=20)
        if p.returncode or p.stderr:
            raise RuntimeError(f"{argv}: exit {p.returncode}, stderr {p.stderr!r}")
        return p.stdout

    run("git", "init", "-q", "-b", "main", "--template=")
    run("git", "-c", "user.name=fixture", "-c", "user.email=fixture@example.invalid",
        "commit", "-q", "--allow-empty", "-m", "fixture")
    run("git", "update-ref", "refs/remotes/origin/main", "HEAD")
    oid = run("git", "rev-parse", "HEAD").decode().strip()
    tags = "".join(f"{oid} refs/tags/tag-{i:06d}\n" for i in range(TAGS))
    packed = ("# pack-refs with: peeled fully-peeled sorted \n" + tags).encode()
    (repo / ".git" / "packed-refs").write_bytes(packed)
    refs = run("git", "for-each-ref", "--format=%(refname)")
    if len(refs.splitlines()) != TAGS + 2:
        raise RuntimeError("unexpected Git fixture")

    def launch(label, prefix, want):
        argv = (binaries[label], "--norc", "-c", command(prefix))
        cpu = cpu_ms()
        start = time.perf_counter_ns()
        actual = run(*argv)
        wall = (time.perf_counter_ns() - start) / 1e6
        cpu = cpu_ms() - cpu
        if actual != want:
            raise RuntimeError(f"{label} {prefix}: expected {want!r}, got {actual[:250]!r}")
        return round(wall, 3), round(cpu, 3)

    # Both timed outputs must equal the same bytes. Check changed behavior separately.
    want = expected(PREFIX, f"{PREFIX}  — tag")
    for label in binaries:
        launch(label, PREFIX, want)
    checks = {}
    for prefix, item in [("tag-005999", "tag-005999  — tag"), ("origin/ma", "origin/main  — remote (origin)")]:
        launch("baseline", prefix, expected(prefix, None))
        launch("candidate", prefix, expected(prefix, item))
        checks[prefix] = {"baseline": [], "candidate": [item]}

    labels = list(binaries)
    rng = random.Random(f"{SEED}:{CASE}")
    first = []
    for _ in range(PAIRS // 4):
        block = labels * 2
        rng.shuffle(block)
        first.extend(block)
    samples = {label: {"ms": [], "cpu_ms": []} for label in labels}
    for i in range(-WARMUPS, PAIRS):
        leader = labels[i % 2] if i < 0 else first[i]
        for label in labels if leader == labels[0] else labels[::-1]:
            wall, cpu = launch(label, PREFIX, want)
            if i >= 0:
                samples[label]["ms"].append(wall)
                samples[label]["cpu_ms"].append(cpu)
    for data in samples.values():
        for key in ("ms", "cpu_ms"):
            data["median_" + key] = round(statistics.median(data[key]), 4)
    affinity = sorted(os.sched_getaffinity(0))
    return {
        "git_version": run("git", "--version").decode().strip(),
        "rows": TAGS + 2, "packed_tags": TAGS, "packed_refs_sha256": sha(packed),
        "binary_sha256": {label: sha(path.read_bytes()) for label, path in binaries.items()},
        "cpu_affinity": affinity, "cpu_affinity_count": len(affinity),
        "wait_method": "direct", "warmups_per_binary": WARMUPS,
        "samples_per_binary": PAIRS, "order_seed": SEED, "checks": checks,
        "cases": {CASE: {"command": command(PREFIX), "candidate_command": command(PREFIX),
                         "output_sha256": sha(want), "output": want.decode(),
                         "first_build": first, **samples}},
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("old", "new", "output"):
        parser.add_argument(name, type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        report = benchmark(Path(tmp), {"baseline": args.old.resolve(), "candidate": args.new.resolve()})
    args.output.write_text(json.dumps(report, separators=(",", ":")) + "\n", encoding="utf-8")
