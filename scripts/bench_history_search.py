#!/usr/bin/env python3
"""Compare incremental Ctrl-R matching across trusted local jsh revisions.

Run from a git checkout with rustc available. This isolates FuzzyProgress
from sorting, terminal I/O and highlighting. Add --panel to measure a full
query with ranking, highlighting and candidate caching. For the PTY workload use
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

PANEL_RUN = """
// Model the in-memory ring only. Building and populating it is not timed.
pub(crate) struct History {
    entries: std::collections::VecDeque<StoredHistoryEntry>,
}
impl History {
    fn len(&self) -> usize { self.entries.len() }
    fn iter(&self) -> impl DoubleEndedIterator<Item = &HistoryEntry> {
        self.entries.iter().map(|row| &row.entry)
    }
    FUZZY_RESULTS
}

pub fn run(commands: &[String], query: &[char]) -> (u128, i64) {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let history = History {
        entries: commands.iter().enumerate().map(|(i, command)| StoredHistoryEntry {
            entry: HistoryEntry { command: command.clone(), timestamp: i as u64, cwd: None },
            encoded_size: command.len(),
            original_line: None,
        }).collect(),
    };
    let mut frames = Vec::with_capacity(query.len());
    let mut text = String::with_capacity(query.len());
    let mut panel = HistorySearch::default();
    let start = std::time::Instant::now();
    for &ch in query {
        text.push(ch);
        frames.push(panel.refresh(&history, &text));
    }
    let elapsed = start.elapsed().as_micros();
    // Check every visible command, rank, highlight and timestamp outside
    // the measurement. The expected winner also checks fixture generation.
    assert!(frames.last().unwrap()[0].0.contains("cargo clippy -p api-8412"));
    let mut digest = DefaultHasher::new();
    frames.hash(&mut digest);
    (elapsed, digest.finish() as i64)
}
"""

PANEL_MAIN = r"""
fn main() {
    for (label, test) in [("ascii", "cargo test phase-"), ("mixed", "cargo test 集成-")] {
        let prefixes = ["git switch task-", "npm test -- case-", "cargo clippy -p api-",
                        test, "make target-"];
        let commands: Vec<_> = (0..10000)
            .map(|i| format!("printf '%s\\n' '{}{i:04}'", prefixes[i % prefixes.len()]))
            .collect();
        measure(label, &commands, "clippy8412");
    }
}
"""

MAIN = """
fn main() {
    for (pattern, query) in [
        ("deploy production --service=east --mode=normal ", "deploy"),
        ("git commit -m whatever more text ", "gcmit"),
        ("部署生产环境 --服务=东区 --模式=正式 ", "部署生产环境"),
    ] {
        let commands: Vec<_> = (0..50000).map(|i| format!("{pattern}{i}")).collect();
        measure(query, &commands, query);
    }
}
"""

MEASURE = r"""
fn measure(label: &str, commands: &[String], query: &str) {
    let runners: &[fn(&[String], &[char]) -> (u128, i64)] = &[RUNNERS];
    let chars: Vec<_> = query.chars().collect();
    let mut times = vec![Vec::new(); runners.len()];
    let mut expected = None;
    for pass in 0..=SAMPLES {
        for offset in 0..runners.len() {
            let index = (pass + offset) % runners.len();
            let (elapsed, checksum) = runners[index](commands, &chars);
            assert_eq!(checksum, *expected.get_or_insert(checksum));
            if pass > 0 {
                times[index].push(elapsed);
            }
        }
    }
    print!("{label}");
    for mut samples in times {
        samples.sort_unstable();
        print!("\t{}", samples[samples.len() / 2]);
    }
    println!();
}
"""


def matcher(rev: str, panel: bool) -> str:
    if rev == "worktree":
        source = (ROOT / "src/history.rs").read_text(encoding="utf-8")
    else:
        source = subprocess.check_output(
            ["git", "show", "--end-of-options", f"{rev}:src/history.rs"],
            cwd=ROOT, encoding="utf-8",
        )
    if panel:
        def section(start: str, end: str) -> str:
            begin = source.index(start)
            return source[begin:source.index(end, begin)]

        return "\n".join([
            section("const MAX_FUZZY_RESULTS:", "const HISTORY_LOCK_TIMEOUT:"),
            section("pub struct HistoryEntry {", "/// On-disk JSONL"),
            section("struct StoredHistoryEntry {", "impl StoredHistoryEntry"),
            section("pub(crate) type HistoryMatch", "impl History {"),
            section("fn fuzzy_match_indices(", "#[cfg(test)]"),
            PANEL_RUN.replace(
                "FUZZY_RESULTS", section("    fn fuzzy_results(", "    pub fn format_relative_time(")
            ),
        ])
    start = source.index("/// A greedy subsequence")
    body = source[start:source.index("#[cfg(test)]", start)]
    update = "" if "fn extend(\n        &mut self," in body else "*row ="
    return body + RUN.replace("UPDATE", update)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("revisions", nargs="*", default=["HEAD", "worktree"])
    parser.add_argument("--samples", type=int, default=21)
    parser.add_argument(
        "--panel", action="store_true",
        help="measure full Ctrl-R filtering over 10,000 ASCII and mixed-language commands",
    )
    args = parser.parse_args()
    if args.samples < 1 or args.samples % 2 == 0:
        parser.error("--samples must be positive and odd")
    modules = []
    runners = []
    for i, revision in enumerate(args.revisions):
        modules.append(f"#[allow(dead_code)]\nmod revision{i} {{\n{matcher(revision, args.panel)}\n}}")
        runners.append(f"revision{i}::run")
    modules.append(MEASURE.replace("RUNNERS", ", ".join(runners)).replace("SAMPLES", str(args.samples)))
    modules.append(PANEL_MAIN if args.panel else MAIN)
    with tempfile.TemporaryDirectory() as directory:
        src = Path(directory, "history.rs")
        src.write_text("\n".join(modules), encoding="utf-8")
        binary = src.with_suffix("")
        subprocess.run(["rustc", "--edition=2021", "-O", src, "-o", binary], check=True)
        print("median_us", *args.revisions, sep="\t", flush=True)
        subprocess.run([binary], check=True)


if __name__ == "__main__":
    main()
