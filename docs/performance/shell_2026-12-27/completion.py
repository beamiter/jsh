"""Paired end-to-end completion timings. Run from the jsh checkout."""
import os
from pathlib import Path
from statistics import median
import subprocess
import sys
from tempfile import TemporaryDirectory
from time import perf_counter_ns

if len(sys.argv) != 3:
    sys.exit(f"usage: {sys.argv[0]} BASELINE CANDIDATE")
base, candidate = [Path(arg).resolve(strict=True) for arg in sys.argv[1:]]
if base == candidate:
    sys.exit("supply two different binaries")

with TemporaryDirectory() as td:
    root = Path(td)
    pool = root / 'pool'
    pool.mkdir()
    for i in range(4000):
        (pool / f'entry-{i:04d}.txt').touch()
    for i in range(4):
        (pool / f'entry-subdir-{i}').mkdir()

    repeat = 20
    cases = {
        'cd broad': 'debug-completion "cd pool/entry-"',
        'cat precise': 'debug-completion "cat pool/entry-3059"',
    }
    for case, line in cases.items():
        script = f'for ((i=0;i<{repeat};i++)); do {line}; done'

        def run(exe):
            start = perf_counter_ns()
            p = subprocess.run([exe, '--norc', '-c', script], env={**os.environ, 'HOME': td},
                               cwd=td, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=30, check=True)
            ms = (perf_counter_ns() - start) / 1e6 / repeat
            assert not p.stderr, p.stderr
            lines = p.stdout.splitlines()
            if 'cd ' in line:
                assert lines.count(b'count:  4') == repeat
                assert sum(row.startswith(b'  pool/entry-subdir-') for row in lines) == repeat * 4
            else:
                assert lines.count(b'count:  1') == repeat
                assert sum(row.startswith(b'  pool/entry-3059.txt') for row in lines) == repeat
            # Hint text may legitimately change as the metadata budget is
            # only charged for eligible entries. Compare full visible names.
            return ms, [s.split('  — '.encode())[0] for s in lines]

        reference = run(base)[1]
        assert run(candidate)[1] == reference
        samples = {base: [], candidate: []}
        for i in range(64):
            for exe in ((candidate, base) if i % 2 else (base, candidate)):
                dt, rows = run(exe)
                assert rows == reference
                samples[exe].append(dt)
        before = median(samples[base])
        after = median(samples[candidate])
        print(case, [round(t,4) for t in samples[base]], [round(t,4) for t in samples[candidate]])
        print(f'{case:20s} {before:.3f} -> {after:.3f} ms/tab  ({before/after:.2f}x, {(1 - after / before)*100:+.1f}% less wall)', flush=True)
