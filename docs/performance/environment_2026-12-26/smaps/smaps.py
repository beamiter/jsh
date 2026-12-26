"""Linux diagnosis, synchronous pipe-fed NDJSON. Sampling does not time the child.
Both snapshots precede EOF, final output and process teardown. RSS is not peak RSS.
"""
import argparse
import fcntl
import hashlib
import itertools
import json
import os
import platform
import re
import statistics
import struct
import subprocess
import termios
import time
from pathlib import Path

COMMAND = ['--norc', '-c', 'from-ndjson --strict | math sum ms']
BLOCK = 65536
LAYOUTS = (
    b'{"service":"s0","status":200,"ms":%d,"region":"r0"}\n',
    b'{"ms": %d, "trace": true, "status": 503, "service": "s1"}\n',
    b'{"ms":-1,"status":200,"service":"s2","ms":%d,"region":"r2"}\n',
    b'{"status": 503,"ms": -1, "trace": null,"service":"s3","ms": %d}\n',
)
FIELDS = ('text', 'ro', 'rw', 'heap', 'stack', 'anon', 'other', 'total', 'anonymous')
HEADER = re.compile(r'^[0-9a-f]+-[0-9a-f]+\s')


def fixtures(n):
    # Match jsh scripts/bench_value_pipelines.py filtered_metrics and changing_layouts.
    return {
        'dynamic': b''.join(b'{"service":"s%d","status":%d,"ms":%d,"region":"r%d"}\n'
                            % (i % 16, 503 if i % 5 == 0 else 200, i, i % 3) for i in range(n)),
        'rotating': b''.join(LAYOUTS[i % 4] % i for i in range(n)),
    }


def waiting(proc, path):
    deadline = time.monotonic() + 5
    while True:
        if proc.poll() is not None:
            raise RuntimeError(f'child {proc.pid} exited before snapshot: {proc.returncode}')
        remaining, = struct.unpack('i', fcntl.ioctl(proc.stdin, termios.FIONREAD, bytes(4)))
        if remaining == 0 and 'pipe_read' in (path / 'wchan').read_text():
            return
        if time.monotonic() > deadline:
            raise RuntimeError(f'check wchan, FIONREAD and pid namespace: {path}')
        time.sleep(.0005)


def rss(path, binary):
    totals = dict.fromkeys(FIELDS, 0)
    for line in (path / 'smaps').read_text().splitlines():
        if HEADER.match(line):
            fields = line.split(None, 5)
            perms = fields[1]
            filename = fields[5] if len(fields) > 5 else ''
            if filename == str(binary):
                section = 'text' if 'x' in perms else 'rw' if 'w' in perms else 'ro'
            else:
                section = {'[heap]': 'heap', '[stack]': 'stack', '': 'anon'}.get(filename, 'other')
        elif line.startswith('Rss:'):
            n = int(line.split()[1])
            totals[section] += n
            totals['total'] += n
        elif line.startswith('Anonymous:'):  # Overlaps the mapping breakdown!
            totals['anonymous'] += int(line.split()[1])
    if not totals['text'] or not totals['stack'] or not totals['anonymous']:
        raise RuntimeError(f'could not classify mappings in {path}/smaps for {binary}: {totals}')
    return totals


def sample(binary, data, env, expected):
    with subprocess.Popen([binary, *COMMAND], cwd=binary.parent, env=env, stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE, bufsize=0) as proc:
        try:
            path = Path('/proc') / str(proc.pid)
            if fcntl.fcntl(proc.stdin, fcntl.F_GETPIPE_SZ) < BLOCK:
                fcntl.fcntl(proc.stdin, fcntl.F_SETPIPE_SZ, BLOCK)
            os.set_blocking(proc.stdin.fileno(), False)
            waiting(proc, path)
            idle = rss(path, binary)
            for i in range(0, len(data), BLOCK):
                block = data[i:i + BLOCK]
                if os.write(proc.stdin.fileno(), block) != len(block):
                    raise RuntimeError('short pipe write')
                waiting(proc, path)
            full = rss(path, binary)
            out, err = proc.communicate(timeout=5)
            if proc.returncode != 0 or err != b'' or out != expected:
                raise RuntimeError((proc.returncode, out, err, expected))
            return {'idle': idle, 'full': full, 'pid': proc.pid}
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait()


def describe(path):
    s = path.stat()
    return {'path': str(path), 'sha256': hashlib.sha256(path.read_bytes()).hexdigest(),
            'dev': s.st_dev, 'ino': s.st_ino, 'bytes': s.st_size}


def collect(args):
    paths = [p.resolve(strict=True) for p in args.binaries]
    labels = [p.name for p in paths]
    bins = {p.name: describe(p) for p in paths}
    if len(bins) != len(paths):
        raise SystemExit('use distinct binary names')
    env = dict(PATH='/usr/bin:/bin', LC_ALL='C.UTF-8', HOME=str(paths[0].parent),
               TMPDIR=str(paths[0].parent))
    data = fixtures(args.rows)
    expected = f'{sum(range(args.rows))}\n'.encode()
    raw = {
        'uname': [platform.system(), '', platform.release(), platform.version(), platform.machine()], 'python': platform.python_version(),
        'page': os.sysconf('SC_PAGESIZE'), 'cpu': sorted(os.sched_getaffinity(0)),
        'binaries': bins, 'command': COMMAND, 'env': env, 'rows': args.rows,
        'block': BLOCK, 'expected': expected.decode(), 'rounds': args.rounds,
        'fixtures': {k: {'sha256': hashlib.sha256(v).hexdigest(), 'bytes': len(v)}
                     for k, v in data.items()}, 'runs': [],
    }
    # All permutations per six rounds for three binaries; alternate the input order.
    orders = itertools.cycle(itertools.permutations(paths))
    for i in range(args.rounds):
        order = next(orders)
        for mode in list(data)[::(-1 if i % 2 else 1)]:
            for binary in order:
                item = sample(binary, data[mode], env, expected)
                raw['runs'].append(dict(round=i, label=binary.name, mode=mode, **item))
    if bins != {p.name: describe(p) for p in paths}:
        raise RuntimeError('binary changed during sampling')
    return raw


def summarize(raw):
    print(f"Validated {len(raw['runs'])} processes, rows={raw['rows']}, CPU={raw['cpu']}")
    print('KiB medians. delta = median(full - idle) paired by PID. anonymous overlaps RSS columns.')
    print('mode      bin   phase  ' + ' '.join(f'{k:>8}' for k in FIELDS) + '  total range')
    for mode in raw['fixtures']:
        for label in raw['binaries']:
            group = [r for r in raw['runs'] if r['mode'] == mode and r['label'] == label]
            if len(group) != raw['rounds']:
                raise ValueError('incomplete run')
            for phase in ['idle', 'full', 'delta']:
                rows = [({k: r['full'][k] - r['idle'][k] for k in FIELDS}
                         if phase == 'delta' else r[phase]) for r in group]
                totals = [r['total'] for r in rows]
                medians = [statistics.median(r[k] for r in rows) for k in FIELDS]
                print(f'{mode:9} {label:5} {phase:6} ' + ' '.join(f'{x:8g}' for x in medians)
                      + f'  {min(totals)}..{max(totals)}')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binaries', type=Path, nargs='*')
    parser.add_argument('--json', type=Path)
    parser.add_argument('--summarize', type=Path)
    parser.add_argument('--rows', type=int, default=7000)
    parser.add_argument('--rounds', type=int, default=30)
    args = parser.parse_args()
    if args.summarize:
        summarize(json.loads(args.summarize.read_text()))
    else:
        if not args.binaries or min(args.rows, args.rounds) < 1:
            parser.error('provide binaries and positive rounds and rows')
        result = collect(args)
        if args.json:
            args.json.write_text(json.dumps(result, indent=2) + '\n')
        summarize(result)
