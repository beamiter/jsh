//! CSV staging must preserve logical records across both spills and schema changes.
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn export(directory: &Path, stage: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_jsh"))
        .env("HOME", directory)
        .current_dir(directory)
        .args([
            "--norc",
            "-c",
            &format!("from-ndjson --strict rows.jsonl | {stage}"),
        ])
        .output()
        .unwrap()
}

#[test]
fn growing_header_pads_spilled_multiline_rows_on_all_output_paths() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    let long = "abc".repeat(1024);
    let row = format!("{{\"x\":\"{long}\\\"\\n\\n\\\"\\r\\nend\"}}\n");
    let csv = format!("\"{long}\"\"\n\n\"\"\r\nend\",,\n");
    let input = format!(
        "{{}}\n{}{{\"y\":1}}\n{{\"z\":2}}\n{{\"x\":3}}\n",
        row.repeat(360)
    );
    let expected = format!("x,y,z\n,,\n{},1,\n,,2\n3,,\n", csv.repeat(360));
    fs::write(path.join("rows.jsonl"), input).unwrap();
    for stage in ["to-csv", "save out.csv", "to-csv | save out.csv"] {
        let out = export(path, stage);
        assert!(out.status.success(), "{stage} {:?}", out.stderr);
        let actual = if stage == "to-csv" {
            out.stdout
        } else {
            let dest = path.join("out.csv");
            let bytes = fs::read(&dest).unwrap();
            fs::remove_file(dest).unwrap();
            bytes
        };
        assert!(actual == expected.as_bytes(), "{stage}");
    }
}

#[test]
fn append_skips_only_the_quoted_header_and_rejects_late_errors() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    let key = "k".repeat(8192);
    let value = "v".repeat(4096);
    let row = format!("{{\"{key}\\nname\":\"{value}\"}}\n");
    let input = row.repeat(260);
    let existing = format!("\"{key}\nname\"\nold");
    let expected = format!("{existing}\n{}", format!("{value}\n").repeat(260));
    let dest = path.join("out.csv");
    fs::write(&dest, existing).unwrap();
    fs::write(path.join("rows.jsonl"), &input).unwrap();
    let out = export(path, "save -a out.csv");
    assert!(out.status.success(), "{:?}", out.stderr);
    assert!(fs::read(&dest).unwrap() == expected.as_bytes());

    fs::write(path.join("rows.jsonl"), input + "{invalid}\n").unwrap();
    for stage in ["to-csv", "save -a out.csv", "save out.csv"] {
        let out = export(path, stage);
        assert!(!out.status.success(), "{stage}");
        assert!(out.stdout.is_empty(), "{stage}");
        assert!(fs::read(&dest).unwrap() == expected.as_bytes(), "{stage}");
    }
}

#[test]
fn intermediate_padding_does_not_require_a_second_spill() {
    let dir = tempfile::tempdir().unwrap();
    let fields = (0..1000)
        .map(|i| format!("\"{i}\":{i}"))
        .collect::<Vec<_>>()
        .join(",");
    let path = dir.path().join("input.jsonl");
    // The input fits in memory but the late columns make the CSV exceed 1 MiB.
    fs::write(&path, format!("{}{{{fields}}}\n", "{}\n".repeat(1100))).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .env("HOME", dir.path())
        .env("TMPDIR", dir.path().join("missing"))
        .current_dir(dir.path())
        .stdin(fs::File::open(path).unwrap())
        .args([
            "--norc",
            "-c",
            "from-ndjson --strict | to-csv | lines | count",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(output.stdout, b"1102\n");
}
