"""Summarize the raw pre-EOF RSS pairs without further launches."""
import sys
import json
from statistics import median
from pathlib import Path

def metrics(row):
    elf = sum(row[k] for k in ['text', 'ro', 'rw'])
    assert row['total'] == elf + sum(row[k] for k in ['heap', 'stack', 'anon', 'other'])
    return [row['total'], elf, row['total'] - elf, row['text'], row['heap'], row['stack'], row['anonymous']]

def show(rows):
    print(' '.join('%7g' % median(col) for col in zip(*rows)))

raw = json.loads(Path(sys.argv[1]).read_text())
print('KiB. medians by column. non-ELF excludes only mappings of the tested executable.')
print('allAnon = smaps Anonymous across all mappings, not an additive component.')
print('mode      bin    phase   total     ELF non-ELF    text    heap   stack allAnon')
for mode in raw['fixtures']:
    for name in raw['binaries']:
        group = [r for r in raw['runs'] if r['mode'] == mode and r['label'] == name]
        assert len(group) == raw['rounds']
        for phase in ['idle', 'full', 'delta']:
            rows = []
            for r in group:
                if phase == 'delta':
                    rows.append([f - i for f, i in zip(metrics(r['full']), metrics(r['idle']))])
                else:
                    rows.append(metrics(r[phase]))
            print(f'{mode:9} {name:6} {phase:5} ', end='')
            show(rows)
