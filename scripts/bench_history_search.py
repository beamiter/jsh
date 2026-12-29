#!/usr/bin/env python3
"""Compare incremental Ctrl-R matching across trusted local jsh revisions.

Run from a git checkout with rustc available. This isolates FuzzyProgress
from sorting, terminal I/O and highlighting. For the PTY workload use
bench_editor.py --case history. Only benchmark trusted revisions, since
their matching code is compiled and executed.
"""

import argparse
from pathlib import Path
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]

# Compile the actual private matcher from each revision without adding a
# public API to jsh. The old matcher returned a replacement cursor.
RUN = """
pub fn run(commands: &[String], query: &[char]) -> (u128, i64) {
    let mut rows = vec![FuzzyProgress::default(); commands.len()];
    let start = std::time::Instant::now();
    for i in 0..query.len() {
        for (row, command) in rows.iter_mut().zip(commands) {
            UPDATE row.extend(std::hint::black_box(&query[..=i]), i, command, |_| {}).unwrap();
        }
    }
    let elapsed = start.elapsed().as_micros();
    let checksum = rows.iter().map(|row| i64::from(row.score)).sum();
    (elapsed, checksum)
}
"""

MAIN = """
fn main() {
    let runners: &[fn(&[String], &[char]) -> (u128, i64)] = &[RUNNERS];
    for (pattern, query) in [
        ("deploy production --service=east --mode=normal ", "deploy"),
        ("git commit -m whatever more text ", "gcmit"),
        ("部署生产环境 --服务=东区 --模式=正式 ", "部署生产环境"),
    ] {
        let commands: Vec<_> = (0..50000).map(|i| format!("{pattern}{i}")).collect();
        let chars: Vec<_> = query.chars().collect();
        let mut times = vec![Vec::new(); runners.len()];
        let mut expected = None;
        for pass in 0..=SAMPLES {
            for offset in 0..runners.len() {
                let index = (pass + offset) % runners.len();
                let (elapsed, score) = runners[index](&commands, &chars);
                assert_eq!(score, *expected.get_or_insert(score));
                if pass > 0 {
                    times[index].push(elapsed);
                }
            }
        }
        print!("{query}");
        for mut samples in times {
            samples.sort_unstable();
            print!("\\t{}", samples[samples.len() / 2]);
        }
        println!();
    }
}
"""


def matcher(rev: str) -> str:
    if rev == "worktree":
        source = (ROOT / "src/history.rs").read_text(encoding="utf-8")
    else:
        source = subprocess.check_output(
            ["git", "show", "--end-of-options", f"{rev}:src/history.rs"],
            cwd=ROOT, encoding="utf-8",
        )
    start = source.index("/// A greedy subsequence")
    body = source[start:source.index("#[cfg(test)]", start)]
    update = "" if "fn extend(\n        &mut self," in body else "*row ="
    return body + RUN.replace("UPDATE", update)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("revisions", nargs="*", default=["HEAD", "worktree"])
    parser.add_argument("--samples", type=int, default=21)
    args = parser.parse_args()
    if args.samples < 1 or args.samples % 2 == 0:
        parser.error("--samples must be positive and odd")
    modules = []
    runners = []
    for i, revision in enumerate(args.revisions):
        modules.append(f"mod revision{i} {{\n{matcher(revision)}\n}}")
        runners.append(f"revision{i}::run")
    modules.append(MAIN.replace("RUNNERS", ", ".join(runners)).replace("SAMPLES", str(args.samples)))
    with tempfile.TemporaryDirectory() as directory:
        src = Path(directory, "history.rs")
        src.write_text("\n".join(modules), encoding="utf-8")
        binary = src.with_suffix("")
        subprocess.run(["rustc", "--edition=2021", "-O", src, "-o", binary], check=True)
        print("median_us", *args.revisions, sep="\t", flush=True)
        subprocess.run([binary], check=True)


if __name__ == "__main__":
    main()
