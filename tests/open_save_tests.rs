use std::io::Write;
/// Phase 6a — `open` and `save` (file I/O bridges to converters).
use std::process::{Command, Stdio};

fn jsh_bin() -> String {
    env!("CARGO_BIN_EXE_jsh").to_string()
}

fn run_in(dir: &std::path::Path, script: &str) -> (String, String, i32) {
    let child = Command::new(jsh_bin())
        .current_dir(dir)
        .arg("-c")
        .arg(script)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    let out = child.wait_with_output().expect("wait");
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code().unwrap_or(-1),
    )
}

fn run_with_stdin(
    dir: &std::path::Path,
    script: &str,
    stdin: impl AsRef<[u8]>,
) -> (String, String, i32) {
    let mut child = Command::new(jsh_bin())
        .current_dir(dir)
        .arg("-c")
        .arg(script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(stdin.as_ref())
        .unwrap();
    let out = child.wait_with_output().expect("wait");
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code().unwrap_or(-1),
    )
}

#[test]
fn open_json_then_filter() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("t.json"), r#"[{"a":1},{"a":3}]"#).unwrap();
    let (out, err, code) = run_in(
        dir.path(),
        r#"open t.json | where {|r| [ $r.a -gt 1 ]} | to-json"#,
    );
    assert_eq!(code, 0, "stderr: {}", err);
    let p: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(p, serde_json::json!([{"a":3}]));
}

#[test]
fn open_yaml_dispatches_to_from_yaml() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("t.yaml"), "k: v\nn: 7\n").unwrap();
    let (out, err, code) = run_in(dir.path(), "open t.yaml | to-json");
    assert_eq!(code, 0, "stderr: {}", err);
    let p: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    let obj = if p.is_array() { p[0].clone() } else { p };
    assert_eq!(obj, serde_json::json!({"k":"v","n":7}));
}

#[test]
fn open_csv_preserves_quoted_records_written_by_to_csv() {
    let dir = tempfile::tempdir().unwrap();
    let records = serde_json::json!([{"title": "行", "note": "before\nafter\r\n  "}]);
    std::fs::write(dir.path().join("records.json"), records.to_string()).unwrap();
    let (out, err, code) = run_in(
        dir.path(),
        "open records.json | to-csv | save records.csv && open records.csv | to-json",
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&out).unwrap(),
        records
    );
}

#[test]
fn csv_field_completion_matches_imported_headers_and_types() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("records.csv"),
        concat!(
            "\"last, first\",flag,description,count,padded,missing\r\n\r\n",
            "\"Curie, Marie\",true,\"line one\r\nline two\",3,\" 007 \"\r\n"
        ),
    )
    .unwrap();

    let (out, err, code) = run_in(dir.path(), r#"debug-completion "open records.csv | get ""#);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("source: pipeline field"), "{out}");
    let fields: Vec<_> = out
        .lines()
        .filter_map(|line| line.strip_prefix("  ")?.split_once("  — "))
        .collect();
    assert_eq!(fields.len(), 6, "{out}");
    for field in [
        (r"last\,\ first", "string"),
        ("flag", "string"),
        ("description", "string"),
        ("count", "int"),
        ("padded", "string"),
        ("missing", "string"),
    ] {
        assert!(fields.contains(&field), "missing {field:?} in {out}");
    }

    let (field, _) = fields
        .iter()
        .find(|(name, _)| name.starts_with("last"))
        .unwrap();
    let script = format!("open records.csv | get {field} | to-json");
    let (out, err, code) = run_in(dir.path(), &script);
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&out).unwrap(),
        serde_json::json!(["Curie, Marie"])
    );
}

#[test]
fn yaml_field_completion_matches_imported_numeric_types() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("metrics.yaml"),
        "threshold: .inf\nwide: 18446744073709551615\nunused: null\n",
    )
    .unwrap();

    let (out, err, code) = run_in(dir.path(), r#"debug-completion "open metrics.yaml | get ""#);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("source: pipeline field"), "{out}");
    for entry in ["threshold  — float", "wide  — float", "unused  — null"] {
        assert!(out.contains(entry), "missing {entry:?} in {out}");
    }

    let (out, err, code) = run_in(
        dir.path(),
        "open metrics.yaml | get threshold | describe; open metrics.yaml | get wide | describe",
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "float\nfloat\n");
}

#[test]
fn toml_field_completion_matches_imported_non_finite_and_datetime_types() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("metrics.toml"),
        "threshold = inf\nnegative = -inf\nunknown = nan\ncreated = 1979-05-27T07:32:00Z\n",
    )
    .unwrap();

    let (out, err, code) = run_in(dir.path(), r#"debug-completion "open metrics.toml | get ""#);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("source: pipeline field"), "{out}");
    for entry in [
        "threshold  — float",
        "negative  — float",
        "unknown  — float",
        "created  — string",
    ] {
        assert!(out.contains(entry), "missing {entry:?} in {out}");
    }

    let (out, err, code) = run_in(
        dir.path(),
        "open metrics.toml | get threshold | describe; open metrics.toml | get created | describe",
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "float\nstring\n");
}

#[test]
fn open_csv_with_duplicate_headers_does_not_overwrite_save_destination() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("input.csv"), b"id,id\n1,2\n").unwrap();
    let destination = dir.path().join("output.json");
    std::fs::write(&destination, b"original\n").unwrap();

    let (out, err, code) = run_in(dir.path(), "open input.csv | save output.json");
    assert_eq!(code, 1, "{err}");
    assert!(out.is_empty(), "{out}");
    assert!(err.contains("duplicate column \"id\""), "{err}");
    assert_eq!(std::fs::read(destination).unwrap(), b"original\n");
}

#[test]
fn open_text_returns_string() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("t.txt"), "hello\n").unwrap();
    let (out, err, code) = run_in(dir.path(), "open t.txt");
    assert_eq!(code, 0, "stderr: {}", err);
    assert_eq!(out.trim(), "hello");
}

#[test]
fn open_missing_file_fails() {
    let dir = tempfile::tempdir().unwrap();
    let (_out, _err, code) = run_in(dir.path(), "open nope.json");
    assert_ne!(code, 0);
}

#[test]
fn invalid_utf8_toml_cannot_be_rewritten_by_open_and_save() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("settings.toml");
    let original = b"name = \"br\xffken\"\n";
    std::fs::write(&file, original).unwrap();

    let (out, err, code) = run_in(dir.path(), "open settings.toml | save settings.toml");
    assert_eq!(code, 1, "{err}");
    assert!(out.is_empty(), "{out}");
    assert!(err.contains("from-toml: invalid UTF-8"), "{err}");
    assert_eq!(std::fs::read(file).unwrap(), original);
}

#[test]
fn save_json_writes_file() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("src.json"), r#"[{"a":1},{"a":2}]"#).unwrap();
    let (_out, err, code) = run_in(dir.path(), "open src.json | save dst.yaml");
    assert_eq!(code, 0, "stderr: {}", err);
    let content = std::fs::read_to_string(dir.path().join("dst.yaml")).unwrap();
    assert!(content.contains("a: 1"));
    assert!(content.contains("a: 2"));
}

#[test]
fn save_passthrough_text_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let (_out, err, code) = run_with_stdin(dir.path(), "save out.txt", "abc\n");
    assert_eq!(code, 0, "stderr: {}", err);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("out.txt")).unwrap(),
        "abc\n"
    );
}

#[test]
fn save_append_concatenates() {
    let dir = tempfile::tempdir().unwrap();
    let _ = run_with_stdin(dir.path(), "save out.txt", "first\n");
    let (_out, err, code) = run_with_stdin(dir.path(), "save --append out.txt", "second\n");
    assert_eq!(code, 0, "stderr: {}", err);
    let s = std::fs::read_to_string(dir.path().join("out.txt")).unwrap();
    assert_eq!(s, "first\nsecond\n");
}

#[test]
fn save_rejects_overwrites_and_appends_that_cannot_fit_the_file_limit() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("out.bin");
    let original = [b'x'; 900];
    std::fs::write(&file, original).unwrap();

    for (script, input) in [
        ("save out.bin", [b'o'; 2048].as_slice()),
        ("save --append out.bin", [b'a'; 256].as_slice()),
    ] {
        let script = format!("ulimit -f 1 || exit 99; {script}");
        let (_, err, code) = run_with_stdin(dir.path(), &script, input);
        assert_eq!(code, 1, "{script}: {err}");
        assert!(err.contains("save: out.bin:"), "{err}");
        assert_eq!(std::fs::read(&file).unwrap(), original, "{script}");
    }
}

#[test]
fn save_checks_the_limit_before_creating_a_file_through_a_dangling_link() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let link = dir.path().join("link.bin");
    let target = dir.path().join("target.bin");
    symlink("target.bin", &link).unwrap();
    for name in ["new.bin", "link.bin"] {
        let script = format!("ulimit -f 1 || exit 99; save {name}");
        let (_, err, code) = run_with_stdin(dir.path(), &script, [b'z'; 2048]);
        assert_eq!(code, 1, "{script}: {err}");
        assert!(err.contains(&format!("save: {name}:")), "{err}");
    }
    assert!(!dir.path().join("new.bin").exists());
    assert!(!target.exists());
    assert!(link.is_symlink());

    let (_, err, code) = run_with_stdin(dir.path(), "ulimit -f 1; save link.bin", b"created\n");
    assert_eq!(code, 0, "{err}");
    assert!(link.is_symlink());
    assert_eq!(std::fs::read(target).unwrap(), b"created\n");
}

#[test]
fn save_preserves_existing_links_and_inode_under_a_file_limit() {
    use std::os::unix::fs::{symlink, MetadataExt};

    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("target.bin");
    let hard = dir.path().join("hard.bin");
    let soft = dir.path().join("soft.bin");
    let original = [b'x'; 900];
    std::fs::write(&target, original).unwrap();
    std::fs::hard_link(&target, &hard).unwrap();
    symlink("target.bin", &soft).unwrap();
    let inode = std::fs::metadata(&target).unwrap().ino();

    let (_, err, code) = run_with_stdin(
        dir.path(),
        "ulimit -f 1 || exit 99; save --append soft.bin",
        [b'a'; 256],
    );
    assert_eq!(code, 1, "{err}");
    assert_eq!(std::fs::read(&target).unwrap(), original);
    assert_eq!(std::fs::read(&hard).unwrap(), original);

    for (script, bytes) in [
        ("save soft.bin", b"replaced".as_slice()),
        ("save -a hard.bin", b" appended".as_slice()),
    ] {
        let script = format!("ulimit -f 1 || exit 99; {script}");
        let (_, err, code) = run_with_stdin(dir.path(), &script, bytes);
        assert_eq!(code, 0, "{script}: {err}");
    }
    assert!(soft.is_symlink());
    for path in [&target, &hard, &soft] {
        assert_eq!(std::fs::read(path).unwrap(), b"replaced appended");
        assert_eq!(std::fs::metadata(path).unwrap().ino(), inode);
    }
}

#[test]
fn csv_staging_can_exceed_the_file_limit_when_the_final_rows_fit() {
    let dir = tempfile::tempdir().unwrap();
    // At 16 metadata bytes per row, each CSV stage spans two spill
    // files on 64-bit hosts. The final CSV including both batches fits.
    let (out, err, status) = run_in(
        dir.path(),
        r#"ulimit -f 1025 || exit 99
        range 1..70000 | wrap n | save rows.csv || exit 98
        range 70001..130000 | wrap n | save -a rows.csv || exit 97
        from-csv rows.csv | math sum n"#,
    );
    assert_eq!(status, 0, "{err}");
    assert_eq!(out.trim(), "8450065000");
}

#[test]
fn save_can_write_to_a_device_under_a_zero_file_limit() {
    let dir = tempfile::tempdir().unwrap();
    let (_, err, code) = run_with_stdin(
        dir.path(),
        "ulimit -f 0 || exit 99; save /dev/null",
        b"device output\n",
    );
    assert_eq!(code, 0, "{err}");
    assert!(err.is_empty(), "{err}");
}

#[test]
fn failed_stream_leaves_save_destinations_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let original = b"original data\n";
    let input = "\"first\"\ninvalid\n\"third\"\n";
    for (name, script) in [
        ("overwrite.txt", "from-ndjson --strict | save overwrite.txt"),
        (
            "append.bin",
            "from-ndjson --strict | save --append append.bin",
        ),
        (
            "table.json",
            "from-ndjson --strict | lines | save table.json",
        ),
    ] {
        let file = dir.path().join(name);
        std::fs::write(&file, original).unwrap();
        let (_, err, code) = run_with_stdin(dir.path(), script, input);
        assert_eq!(code, 1, "{script}: {err}");
        assert!(err.contains("from-ndjson: line 2"), "{err}");
        assert_eq!(std::fs::read(&file).unwrap(), original, "{script}");
    }

    let (_, err, code) = run_with_stdin(
        dir.path(),
        "from-ndjson --strict | save absent.txt",
        "1\ninvalid\n",
    );
    assert_eq!(code, 1, "{err}");
    assert!(!dir.path().join("absent.txt").exists());
}

#[test]
fn strict_ndjson_with_invalid_utf8_cannot_overwrite_a_file() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("out.txt");
    std::fs::write(&file, b"original\n").unwrap();

    for script in [
        "from-ndjson --strict | save out.txt",
        "cat | from-ndjson --strict | save out.txt",
    ] {
        let (_, err, code) = run_with_stdin(dir.path(), script, b"1\n\"br\xffken\"\n");
        assert_eq!(code, 1, "{script}: {err}");
        assert!(
            err.contains("from-ndjson: line 2, column 4: invalid UTF-8"),
            "{script}: {err}"
        );
        assert_eq!(std::fs::read(&file).unwrap(), b"original\n", "{script}");
    }
}

#[test]
fn mixed_pipeline_save_preserves_file_and_reports_each_stage() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("out.txt");
    std::fs::write(&file, b"original\n").unwrap();

    let (out, err, code) = run_in(
        dir.path(),
        r#"
        printf '%s\n' 1 invalid | from-ndjson --strict | save out.txt
        printf '%s:%s\n' "$?" "${PIPESTATUS[*]}"
        printf '%s\n' 1 invalid | from-ndjson --strict | command save out.txt
        printf '%s:%s\n' "$?" "${PIPESTATUS[*]}"
        alias decode='from-ndjson --strict' store='save'
        printf '%s\n' 1 invalid | decode | store out.txt
        status=$? stages="${PIPESTATUS[*]}"
        printf '%s:%s\n' "$status" "$stages"
        exit "$status"
        "#,
    );
    assert_eq!(code, 1, "{err}");
    assert_eq!(out, "1:0 1 1\n1:0 1 1\n1:0 1 1\n");
    assert_eq!(err.matches("from-ndjson: line 2").count(), 3, "{err}");
    assert_eq!(std::fs::read(file).unwrap(), b"original\n");
}

#[test]
fn mixed_pipeline_save_propagates_failure_through_builtins_with_lastpipe() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("out.txt");
    std::fs::write(&file, b"original\n").unwrap();

    let (out, err, code) = run_in(
        dir.path(),
        r#"
        set +m
        shopt -s lastpipe
        parser=from-ndjson sink=save
        : | command -p builtin "$parser" --strict < missing.jsonl | save --append out.txt
        printf '%s\n' "${PIPESTATUS[*]}"
        printf '%s\n' 1 invalid | "$parser" --strict | builtin lines | builtin "$sink" --append out.txt
        status=$? stages="${PIPESTATUS[*]}"
        printf '%s\n' "$stages"
        exit "$status"
        "#,
    );
    assert_eq!(code, 1, "{err}");
    assert_eq!(out, "0 1 1\n0 1 1 1\n");
    assert!(err.contains("missing.jsonl"), "{err}");
    assert!(err.contains("from-ndjson: line 2"), "{err}");
    assert_eq!(std::fs::read(file).unwrap(), b"original\n");
}

#[test]
fn mixed_pipeline_save_accepts_empty_results_and_ordinary_producer_output() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let empty = dir.path().join("empty.txt");
    std::fs::write(&empty, b"original\n").unwrap();
    std::fs::create_dir(dir.path().join("bin")).unwrap();
    let external = dir.path().join("bin/date");
    std::fs::write(&external, b"#!/bin/sh\nprintf '%s\\n' external-date\n").unwrap();
    std::fs::set_permissions(&external, std::fs::Permissions::from_mode(0o700)).unwrap();

    let (out, err, code) = run_in(
        dir.path(),
        r#"
        printf '\n' | from-ndjson --strict | save empty.txt
        printf '%s:%s\n' "$?" "${PIPESTATUS[*]}"
        set -o pipefail
        sh -c 'printf "%s\n" ordinary; exit 7' | save output.txt
        printf '%s:%s\n' "$?" "${PIPESTATUS[*]}"
        from-json() { printf '%s\n' shadowed; return 6; }
        from-json | save shadowed.txt
        printf '%s:%s\n' "$?" "${PIPESTATUS[*]}"
        PATH=/no-such-directory
        PATH=./bin command date | save external.txt
        printf '%s:%s\n' "$?" "${PIPESTATUS[*]}"
        "#,
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "0:0 0 0\n7:7 0\n6:6 0\n0:0 0\n");
    assert!(err.is_empty(), "{err}");
    assert_eq!(std::fs::read(empty).unwrap(), b"");
    assert_eq!(
        std::fs::read(dir.path().join("output.txt")).unwrap(),
        b"ordinary\n"
    );
    assert_eq!(
        std::fs::read(dir.path().join("shadowed.txt")).unwrap(),
        b"shadowed\n"
    );
    assert_eq!(
        std::fs::read(dir.path().join("external.txt")).unwrap(),
        b"external-date\n"
    );
}

#[test]
fn mixed_pipeline_save_respects_replaced_pipe_descriptors() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("input.txt"), b"replacement\n").unwrap();
    std::fs::write(dir.path().join("empty.txt"), b"original\n").unwrap();
    for name in ["restored-input.txt", "restored-output.txt"] {
        std::fs::write(dir.path().join(name), b"preserve\n").unwrap();
    }

    let (out, err, code) = run_in(
        dir.path(),
        r#"
        printf '%s\n' invalid | from-ndjson --strict | save from-file.txt < input.txt
        printf '%s:%s\n' "$?" "${PIPESTATUS[*]}"
        printf '%s\n' invalid | from-ndjson --strict > detached.txt | save empty.txt
        printf '%s:%s\n' "$?" "${PIPESTATUS[*]}"
        printf '%s\n' invalid | from-ndjson --strict | save restored-input.txt 3<&0 < input.txt 0<&3
        printf '%s:%s\n' "$?" "${PIPESTATUS[*]}"
        printf '%s\n' invalid | from-ndjson --strict 3>&1 > detached.txt 1>&3 | save restored-output.txt
        printf '%s:%s\n' "$?" "${PIPESTATUS[*]}"
        : | from-ndjson --strict 3>&1 > missing/path 1>&3 | save restored-output.txt
        printf '%s:%s\n' "$?" "${PIPESTATUS[*]}"
        : | from-ndjson --strict {held}>&1 < missing/input | save restored-output.txt
        printf '%s:%s\n' "$?" "${PIPESTATUS[*]}"
        "#,
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        out,
        "0:0 1 0\n0:0 1 0\n1:0 1 1\n1:0 1 1\n1:0 1 1\n1:0 1 1\n"
    );
    assert_eq!(err.matches("from-ndjson: line 1").count(), 4, "{err}");
    assert!(err.contains("missing/path"), "{err}");
    assert!(err.contains("missing/input"), "{err}");
    assert_eq!(
        std::fs::read(dir.path().join("from-file.txt")).unwrap(),
        b"replacement\n"
    );
    assert_eq!(std::fs::read(dir.path().join("detached.txt")).unwrap(), b"");
    assert_eq!(std::fs::read(dir.path().join("empty.txt")).unwrap(), b"");
    for name in ["restored-input.txt", "restored-output.txt"] {
        assert_eq!(std::fs::read(dir.path().join(name)).unwrap(), b"preserve\n");
    }
}

#[test]
fn mixed_pipeline_save_preserves_destination_after_expansion_failure() {
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("protected.txt");
    for (setup, producer) in [
        ("", "'from-json'"),
        ("decoder=from-json;", "\"$decoder\""),
        ("alias decode='builtin from-json';", "decode"),
        (
            "set +m; shopt -s lastpipe;",
            "mode=test builtin command -- from-json",
        ),
        ("", "builtin to-json"),
    ] {
        std::fs::write(&destination, b"original\n").unwrap();
        let script = format!(
            r#"unset jsh_missing_arg; {setup}
            : | {producer} "${{jsh_missing_arg:?missing before dispatch}}" | save protected.txt
            printf '%s:%s\n' "$?" "${{PIPESTATUS[*]}}""#
        );
        let (out, err, code) = run_in(dir.path(), &script);
        assert_eq!(code, 0, "{script}\n{err}");
        assert_eq!(out, "1:0 127 1\n", "{script}\n{err}");
        assert!(err.contains("missing before dispatch"), "{script}\n{err}");
        assert_eq!(
            std::fs::read(&destination).unwrap(),
            b"original\n",
            "{script}"
        );
    }
}

#[test]
fn debug_trap_can_bind_a_producer_before_its_redirects() {
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("protected.txt");
    std::fs::write(&destination, b"original\n").unwrap();
    let (out, err, code) = run_in(
        dir.path(),
        r#"
        trap 'case "$BASH_COMMAND" in
            decode*) alias decode="from-ndjson --strict"; trap - DEBUG;;
        esac' DEBUG
        : | decode < missing-input | save protected.txt
        printf '%s:%s\n' "$?" "${PIPESTATUS[*]}"
        "#,
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "1:0 1 1\n", "{err}");
    assert!(err.contains("missing-input"), "{err}");
    assert_eq!(std::fs::read(destination).unwrap(), b"original\n");
}

#[test]
fn lastpipe_debug_trap_can_save_its_own_input() {
    let dir = tempfile::tempdir().unwrap();
    let outer = dir.path().join("outer.txt");
    std::fs::write(&outer, b"original\n").unwrap();

    let (_, err, code) = run_in(
        dir.path(),
        r#"
        set +m
        shopt -s lastpipe
        trap 'case "$BASH_COMMAND" in
            "save outer.txt") printf "%s\n" from-trap | save nested.txt;;
        esac' DEBUG
        printf '%s\n' invalid | from-ndjson --strict | save outer.txt
        "#,
    );
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("from-ndjson: line 1"), "{err}");
    assert_eq!(std::fs::read(outer).unwrap(), b"original\n");
    assert_eq!(
        std::fs::read(dir.path().join("nested.txt")).unwrap(),
        b"from-trap\n"
    );
}

#[test]
fn save_renders_a_complete_lazy_stream_as_text() {
    let dir = tempfile::tempdir().unwrap();
    let (_, err, code) = run_in(dir.path(), "range 1..3 | save rows.txt");
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        std::fs::read(dir.path().join("rows.txt")).unwrap(),
        b"1\n2\n3"
    );
}

#[test]
fn round_trip_json_to_yaml_to_json() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.json"), r#"[{"k":"v"}]"#).unwrap();
    let _ = run_in(dir.path(), "open a.json | save b.yaml");
    let (out, err, code) = run_in(dir.path(), "open b.yaml | to-json");
    assert_eq!(code, 0, "stderr: {}", err);
    let p: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(p, serde_json::json!([{"k":"v"}]));
}

#[cfg(target_os = "linux")]
#[test]
fn finite_staging_preserves_output_with_tight_descriptor_limits() {
    let dir = tempfile::tempdir().unwrap();
    for script in [
        "ulimit -n 10 || exit 98; ulimit -f 1025 || exit 99; range 1..500000 | to-csv",
        "ulimit -n 4 || exit 98; ulimit -f 1025 || exit 99; range 1..200000 | save /dev/null",
    ] {
        let out = Command::new(jsh_bin())
            .current_dir(dir.path())
            .env("HOME", dir.path())
            .args(["--norc", "-c", script])
            .stdout(Stdio::null())
            .output()
            .unwrap();
        assert!(
            out.status.success() && out.stderr.is_empty(),
            "{script}: {out:?}"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn save_never_writes_back_into_a_spill_file_through_a_descriptor_alias() {
    let dir = tempfile::tempdir().unwrap();
    let query = "ulimit -f 2560 || exit 99; range 1..200000 | save /dev/fd/3";
    let (_, err, status) = run_in(dir.path(), &format!("exec 3>&- || exit 98; {query}"));
    assert_eq!(status, 1, "{err}");
    assert!(err.contains("save: /dev/fd/3:"), "{err}");

    // A descriptor that the caller opened deliberately is still usable.
    let (_, err, status) = run_in(dir.path(), &format!("exec 3>kept || exit 98; {query}"));
    assert_eq!(status, 0, "{err}");
    let records = std::fs::read_to_string(dir.path().join("kept")).unwrap();
    assert_eq!(records.lines().count(), 200000);
}

#[cfg(target_os = "linux")]
#[test]
fn save_releases_a_spill_descriptor_if_the_destination_needs_it() {
    let dir = tempfile::tempdir().unwrap();
    // With three standard descriptors, the target must reuse the only
    // available slot after staging. Exercise both create and typed append.
    let (out, err, status) = run_in(
        dir.path(),
        r#"ulimit -n 4 || exit 98
           range 1..200000 | save rows.jsonl || exit 97
           range 200001..400000 | save --append rows.jsonl || exit 96
           from-ndjson --strict rows.jsonl | math sum"#,
    );
    assert_eq!(status, 0, "{err}");
    assert_eq!(out.trim(), "80000200000");
    assert!(err.is_empty(), "{err}");
}

#[test]
fn spill_publication_preserves_prefetched_csv_rows_and_append_order() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("items.csv");
    std::fs::write(&file, "n\n0").unwrap();
    let (_, err, status) = run_in(dir.path(), "range 1..200000 | wrap n | save -a items.csv");
    assert_eq!(status, 0, "{err}");
    let contents = std::fs::read_to_string(&file).unwrap();
    assert!(contents.ends_with('\n'));
    let mut lines = contents.lines();
    assert_eq!(lines.next(), Some("n"));
    assert!(lines.eq((0..=200000).map(|n| n.to_string())));
}

#[test]
fn late_decode_failure_after_a_spill_leaves_existing_files_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("items.jsonl");
    let original = b"1\n";
    std::fs::write(&file, original).unwrap();
    let large = format!("\"{}\"\ninvalid\n", "x".repeat(1_200_000));
    std::fs::write(dir.path().join("bad.jsonl"), large).unwrap();
    for mode in ["", "-a"] {
        let (out, err, status) = run_in(
            dir.path(),
            &format!("from-ndjson --strict bad.jsonl | save {mode} items.jsonl"),
        );
        assert_eq!(status, 1, "{err}");
        assert!(out.is_empty());
        assert!(err.contains("line 2"), "{err}");
        assert_eq!(std::fs::read(&file).unwrap(), original);
    }
}
