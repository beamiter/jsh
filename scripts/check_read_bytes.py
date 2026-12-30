#!/usr/bin/env python3
"""Compare byte-oriented scalar reads and descriptor offsets with Bash 5.2."""

import argparse
from itertools import product
from pathlib import Path
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
LOCALES = ("LC_ALL=C", "LC_CTYPE=POSIX")


def cases():
    lines = [
        b"", b"a", b"a:b", br"\:ab\\z", b"\xff", b"\xff\x80 ", b"  \x80\\:\xc2:Z ",
        b"\x80:\xc2\x80:\xff ", b"\xc2a", b"\xc3\xa9", b"\0x", "雪".encode(),
        "雪a雪".encode(), "前雪后".encode(), b"\x00:\xff\x00", b"\xe9\x9b",
        b"a" * 15 + "雪:test".encode(), b"a" * 32 + b"\xff:z", "🌞".encode(),
        b" \xff \xfe \x80 ",
    ]
    data = b"\n".join(lines) + b"\n"
    for locale, ifs, names, raw in product(LOCALES, ("", ":", "雪", " :"), ("a", "a b c", ""), ("", "-r")):
        fields = " ".join(f'"${name}"' for name in names.split() or ["REPLY"])
        script = f"""for ((i=0;i<{len(lines)};i++)); do
    {locale} IFS='{ifs}' read {raw} {names}
    printf '<%s>' "$?" {fields}
    echo
done"""
        yield script, data, len(lines)
    # Read repeatedly across byte and character boundaries. Dump the remaining
    # bytes too, so a successful assignment cannot hide an overread.
    for locale, options in product(
        LOCALES, ("-rn1", "-rN2", "-rN16", "-N1", "-n2", "-rN31", "-rd雪", "-d雪", "-rd ''")
    ):
        script = f"""for ((i=0;i<32;i++)); do
    {locale} IFS= read {options} a
    printf '<%s>' "$?" "$a"
done
cat"""
        yield script, data, 32


def run(shell: Path, script: str, path: Path, pipe: bool):
    with path.open("rb") as source:
        result = subprocess.run(
            [shell, "--norc", "-c", script],
            cwd=path.parent,
            input=source.read() if pipe else None,
            stdin=None if pipe else source,
            env={"HOME": str(path.parent), "LANG": "C.UTF-8", "PATH": "/bin:/usr/bin"},
            capture_output=True,
            timeout=15,
        )
    if result.returncode or result.stderr:
        raise RuntimeError(f"{shell} failed for {script!r}: {result!r}")
    return result.stdout


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--jsh", type=Path, default=ROOT / "target/release/jsh")
    parser.add_argument("--bash", type=Path, default=Path("/bin/bash"))
    args = parser.parse_args()
    shells = (args.bash.resolve(), args.jsh.resolve())
    reads = scripts = differences = 0
    with tempfile.TemporaryDirectory(prefix="jsh-byte-reads-") as work:
        path = Path(work) / "input"
        for script, data, count in cases():
            path.write_bytes(data)
            for pipe in (False, True):
                old, new = (run(shell, script, path, pipe) for shell in shells)
                reads += count
                scripts += 1
                if old != new:
                    differences += 1
                    if differences <= 5:
                        offset = next(
                            (i for i, (a, b) in enumerate(zip(old, new)) if a != b),
                            min(len(old), len(new)),
                        )
                        print(f"{script!r} pipe={pipe} offset={offset} "
                              f"bash={old[offset:offset+20]!r} jsh={new[offset:offset+20]!r}")
    print(f"reads={reads} scripts={scripts} differences={differences}")
    return int(differences != 0)


if __name__ == "__main__":
    raise SystemExit(main())
