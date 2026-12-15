//! File operands are independent of stdin. File streams use the same schema,
//! typed values, and error propagation rules as the existing byte readers.
use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

fn run(dir: &Path, script: &str, input: &[u8]) -> (String, String, i32) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["--norc", "-c", script])
        .current_dir(dir)
        .env("HOME", dir)
        .env_remove("JSH_SESSION_ID")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if !input.is_empty() {
        child.stdin.take().unwrap().write_all(input).unwrap();
    }
    let out = child.wait_with_output().unwrap();
    (
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
        out.status.code().unwrap_or(-1),
    )
}

fn success(dir: &Path, script: &str) -> String {
    let (out, err, code) = run(dir, script, &[]);
    assert_eq!(code, 0, "{script}\n{err}");
    assert!(err.is_empty(), "{script}\n{err}");
    out
}

fn rows(dir: &Path, script: &str) -> Value {
    serde_json::from_str(&success(dir, &format!("{script} | to-json"))).unwrap()
}

#[test]
fn file_operands_match_stdin_for_all_document_formats() {
    let dir = tempfile::tempdir().unwrap();
    for (format, source) in [
        ("json", "[{\"n\":123,\"title\":\"第三\"}]"),
        ("ndjson", "{\"a\":1}\n{\"a\":2}\n"),
        ("csv", "title,n\n\"第三\",123"),
        ("toml", "title = \"第三\"\nn = 123\n"),
        ("yaml", "title: 第三\nn: 123\n"),
        ("xml", "<item id=\"1\">第三</item>"),
    ] {
        fs::write(dir.path().join("-file 1"), source).unwrap();
        let script = format!("from-{format} - | to-json");
        let (expected, err, status) = run(dir.path(), &script, source.as_bytes());
        assert_eq!(status, 0, "{script} {err}");
        for cmd in [
            format!("from-{format} -- '-file 1' | to-json"),
            format!("builtin from-{format} -- '-file 1' | to-json"),
            format!("x='./-file 1'; from-{format} \"$x\" | to-json"),
        ] {
            assert_eq!(success(dir.path(), &cmd), expected, "{cmd}");
        }
    }
}

#[test]
fn a_file_operand_leaves_loop_input_alone_and_expands_once() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("rows"), "1\n2\n").unwrap();
    let script = r#"
        while IFS= read -r line; do
            printf '%s=' "$line"
            from-ndjson "$(printf x >> log; printf rows)" | math sum
        done
    "#;
    let (out, err, status) = run(dir.path(), script, b"a\nb\nc\n");
    assert_eq!(status, 0, "{err}");
    assert_eq!(out, "a=3\nb=3\nc=3\n");
    assert_eq!(fs::read(dir.path().join("log")).unwrap(), b"xxx");
    let (out, err, status) = run(
        dir.path(),
        r#"builtin from-ndjson rows; read tail; echo "$tail""#,
        b"tail\n",
    );
    assert_eq!(status, 0, "{err}");
    assert!(out.ends_with("\ntail\n"), "{out:?}");
}

#[test]
fn bad_options_and_non_regular_files_fail_without_consuming_stdin() {
    let dir = tempfile::tempdir().unwrap();
    for command in [
        "from-json --strict",
        "from-csv --stream rows",
        "from-csv a b",
        "from-ndjson --bogus",
        "from-xml absent",
        "from-toml .",
        "from-ndjson /dev/null",
        "from-csv /dev/null",
        "open --raw",
    ] {
        let script = format!("{command} | to-json; echo $?; read tail; echo \"$tail\"");
        let (out, err, code) = run(dir.path(), &script, b"still here\n");
        assert_eq!(code, 0);
        assert!(
            out == "1\nstill here\n" || out == "2\nstill here\n",
            "{script} {out:?}"
        );
        assert!(!err.is_empty(), "{command}");
    }
}

#[test]
fn csv_file_preserves_multiline_cells_headers_and_record_numbers() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rows.csv");
    let field = format!("{}\"引号\"\r\nnext\nline", "x".repeat(8192));
    let source = format!(
        "\u{feff}id,name\r1,\"{}\"\r\n\r\n2\r3,\" \"",
        field.replace('"', "\"\"")
    );
    fs::write(&path, source.as_bytes()).unwrap();
    let expected = json!([{"id":1,"name":field},{"id":2,"name":""},{"id":3,"name":" "}]);
    assert_eq!(rows(dir.path(), "from-csv rows.csv"), expected);
    assert_eq!(rows(dir.path(), "open rows.csv"), expected);
    fs::write(&path, format!("{source}\r\n4,extra,cell\n")).unwrap();
    assert_eq!(rows(dir.path(), "from-csv rows.csv | take 3"), expected);
    let (out, err, status) = run(dir.path(), "from-csv rows.csv | to-json", &[]);
    assert_eq!(status, 1, "{err}");
    assert!(out.is_empty());
    assert!(err.contains("record 6: expected at most 2 fields"), "{err}");
}

#[test]
fn buffered_lines_and_split_lines_keep_exact_bytes_and_strict_diagnostics() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    // The second line spans many file buffers. Later short records can
    // be parsed directly in the buffer, including empty and invalid lines.
    let large = "猫".repeat(24_000);
    let mut data = format!("1\r\n\"{large}\"\n\n2\n").into_bytes();
    data.extend_from_slice(b"\"\xff\"\na\0b\r\n3");
    fs::write(dir.join("input"), &data).unwrap();
    assert_eq!(
        rows(dir, "lines input"),
        json!([
            "1\r",
            format!("\"{large}\""),
            "",
            "2",
            "\"�\"",
            "a\0b\r",
            "3"
        ])
    );
    assert_eq!(rows(dir, "from-ndjson input"), json!([1, large, 2, 3]));
    assert_eq!(
        rows(dir, "from-ndjson --strict input | take 3"),
        json!([1, large, 2])
    );
    for (source, stdin) in [
        ("from-ndjson --strict input", &[][..]),
        ("from-ndjson --strict", data.as_slice()),
    ] {
        let (out, err, status) = run(dir, &format!("{source} | count"), stdin);
        assert_eq!(status, 1);
        assert!(out.is_empty(), "{source}: {out}");
        assert!(
            err.contains("line 5, column 2: invalid UTF-8"),
            "{source}: {err}"
        );
    }
}

#[test]
fn csv_trims_unicode_padding_only_outside_quotes_and_keeps_empty_records_distinct() {
    let dir = tempfile::tempdir().unwrap();
    let csv = "\u{2003}列\u{a0}, n \r\n\tα\u{2003},\t42\r\n\u{2003}\n\u{a0} \" 行,\r\n二 \" \t,\u{2003}3\r\n,";
    fs::write(dir.path().join("data.csv"), csv).unwrap();
    let expected = json!([
        {"列":"α","n":42},
        {"列":" 行,\r\n二 ","n":3},
        {"列":"","n":""}
    ]);
    for script in ["from-csv data.csv", "open data.csv"] {
        assert_eq!(rows(dir.path(), script), expected, "{script}");
    }
}

#[test]
fn file_prefix_can_stop_before_bad_records_beyond_the_document_limit() {
    let dir = tempfile::tempdir().unwrap();
    for (file, input, script) in [
        ("big.JSONL", "1\r\n2\nbad\n", "open big.JSONL | take 2"),
        ("rows", "1\n2\nbad\n", "from-ndjson --strict rows | take 2"),
        (
            "big.csv",
            "n\n1\n2\n3,bad\n",
            "from-csv big.csv | get n | take 2",
        ),
    ] {
        let mut f = fs::File::create(dir.path().join(file)).unwrap();
        f.write_all(input.as_bytes()).unwrap();
        f.set_len(128 * 1024 * 1024).unwrap();
        assert_eq!(rows(dir.path(), script), json!([1, 2]));
    }
}

#[test]
fn ndjson_is_typed_compact_and_composable_at_each_boundary() {
    let dir = tempfile::tempdir().unwrap();
    let source = " \n{\"z\":9007199254740993,\"a\":\"✈\\nnext\"}\r\n[3,true]\nnull\n\"中文\"";
    let lines = "{\"z\":9007199254740993,\"a\":\"✈\\nnext\"}\n[3,true]\nnull\n\"中文\"\n";
    fs::write(dir.path().join("in.jsonl"), source).unwrap();
    for script in [
        "open in.jsonl | to-ndjson",
        "from-ndjson --strict in.jsonl | to-ndjson",
        "open --raw in.jsonl | from-ndjson --strict | to-ndjson",
        "open in.jsonl | to-ndjson | from-ndjson --strict | to-ndjson",
        "open in.jsonl | to-ndjson | cat",
        "open in.jsonl | save out.ndjson && open out.ndjson | to-ndjson",
        "open in.jsonl | to-ndjson | save out.jsonl && open --raw out.jsonl",
    ] {
        assert_eq!(success(dir.path(), script), lines, "{script}");
    }
    assert_eq!(success(dir.path(), "range 1..5 | take 0 | to-ndjson"), "");
    assert_eq!(success(dir.path(), "open --raw in.jsonl"), source);
    assert_eq!(
        success(
            dir.path(),
            "open in.jsonl | save in.jsonl && open --raw in.jsonl"
        ),
        lines
    );
}

#[test]
fn diagnostic_and_partial_output_depend_on_the_destination() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("broken.ndjson"), "1\n\nbad\n2\n").unwrap();
    assert_eq!(
        success(dir.path(), "from-ndjson broken.ndjson | to-ndjson"),
        "1\n2\n"
    );
    let (out, err, status) = run(dir.path(), "open broken.ndjson | to-ndjson", &[]);
    assert_eq!(out, "1\n");
    assert!(err.contains("line 3, column"), "{err}");
    assert_eq!(status, 1);
    fs::write(dir.path().join("broken.csv"), "a,a\n1,2\n").unwrap();
    for (script, message) in [
        (
            "from-ndjson --strict broken.ndjson | take 3 | save out.json",
            "line 3",
        ),
        ("from-csv broken.csv | save -a out.json", "duplicate column"),
        ("open broken.ndjson | count | save out.json", "line 3"),
        ("open broken.ndjson | to-json", "line 3"),
    ] {
        fs::write(dir.path().join("out.json"), "keep").unwrap();
        let (out, err, code) = run(dir.path(), script, &[]);
        assert_eq!(code, 1, "{script} {err}");
        assert!(out.is_empty(), "{script} {out}");
        assert!(err.contains(message), "{script} {err}");
        assert_eq!(fs::read(dir.path().join("out.json")).unwrap(), b"keep");
    }
}

#[test]
fn json_array_stream_matches_document_types_and_delimits_rows_lazily() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("-array");
    let row = format!("{}\\\\\",]λ", "x".repeat(8190));
    let values =
        json!([row, [null, 1, 2], {"a": 9007199254740993_i64, "b": "]\"["}, 42, true, null]);
    fs::write(&path, serde_json::to_string_pretty(&values).unwrap()).unwrap();
    for reader in [
        "from-json --stream -- -array",
        "from-json -- -array",
        "builtin from-json --stream -- -array",
    ] {
        assert_eq!(rows(dir.path(), reader), values, "{reader}");
    }
    fs::write(&path, b" \t[\n ]\r\n").unwrap();
    assert_eq!(rows(dir.path(), "from-json --stream ./-array"), json!([]));
    fs::write(&path, b"[1, 2, bad").unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(128 * 1024 * 1024)
        .unwrap();
    assert_eq!(
        rows(dir.path(), "from-json --stream ./-array | take 2"),
        json!([1, 2])
    );
    assert_eq!(
        rows(
            dir.path(),
            "from-json --stream ./-array | each {|n| $n + 10} | take 2"
        ),
        json!([11, 12])
    );
    let (out, err, status) = run(dir.path(), "from-json ./-array | count", &[]);
    assert!(
        out.is_empty() && !err.is_empty() && status != 0,
        "{out} {err}"
    );
}

#[test]
fn json_array_errors_never_commit_a_partial_result() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("input");
    for (data, error) in [
        ("", "top-level"),
        ("{}", "top-level"),
        ("[", "EOF"),
        ("[] null", "trailing data"),
        ("[1,2]x", "trailing data"),
        ("[1,2", "element 2"),
        ("[1,]", "trailing comma"),
        ("[,1]", "missing value"),
        ("[1,,2]", "element 2"),
        ("[1 2]", "element 1"),
        ("[1,1e99e]", "element 2"),
        (r#"[0,{"x":3,}]"#, "element 2"),
        (r#"[0,"\uD800"]"#, "element 2"),
        (r#"[0,"unclosed]"#, "EOF"),
    ] {
        fs::write(&path, data).unwrap();
        let (out, err, status) = run(dir.path(), "from-json --stream input | to-json", &[]);
        assert!(out.is_empty(), "{data:?} {out}");
        assert_eq!(status, 1, "{data:?}");
        assert!(err.contains(error), "{data:?} {err}");
    }
    fs::write(&path, b"[1,2, \xff]").unwrap();
    fs::write(dir.path().join("kept.ndjson"), "keep\n").unwrap();
    let (out, err, status) = run(
        dir.path(),
        "from-json --stream input | save kept.ndjson",
        &[],
    );
    assert_eq!(status, 1);
    assert!(out.is_empty() && err.contains("element 3"), "{out} {err}");
    assert_eq!(fs::read(dir.path().join("kept.ndjson")).unwrap(), b"keep\n");
}

#[test]
fn typed_csv_has_a_single_ordered_header_even_when_appending() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input.json");
    let csv = dir.path().join("output.csv");
    let records = json!([{}, {"k\n1":"a,b"}, {"k\n1":"x\"y", "flag":"on"}, {"flag":"off"}]);
    fs::write(&input, records.to_string()).unwrap();
    let converted = success(dir.path(), "from-json --stream input.json | to-csv");
    assert_eq!(
        converted,
        "\"k\n1\",flag\n,\n\"a,b\",\n\"x\"\"y\",on\n,off\n"
    );
    success(
        dir.path(),
        "from-json --stream input.json | save output.csv",
    );
    assert_eq!(fs::read_to_string(&csv).unwrap(), converted);
    let prefix = "\u{feff}\"k\n1\",\"flag\"\r\nold,start";
    fs::write(&csv, prefix).unwrap();
    success(dir.path(), "open input.json | save -a output.csv");
    assert_eq!(
        fs::read_to_string(&csv).unwrap(),
        format!("{prefix}\n,\n\"a,b\",\n\"x\"\"y\",on\n,off\n")
    );
    let expected = json!([
        {"k\n1":"old","flag":"start"},
        {"k\n1":"","flag":""},
        {"k\n1":"a,b","flag":""},
        {"k\n1":"x\"y","flag":"on"},
        {"k\n1":"","flag":"off"},
    ]);
    assert_eq!(rows(dir.path(), "from-csv output.csv"), expected);

    let original = fs::read(&csv).unwrap();
    for cmd in [
        "range 1..2 | wrap other | save -a output.csv",
        "range 1..2 | save output.csv",
    ] {
        let (out, err, status) = run(dir.path(), cmd, &[]);
        assert!(
            status == 1 && out.is_empty() && err.contains("CSV"),
            "{cmd} {err}"
        );
        assert_eq!(fs::read(&csv).unwrap(), original);
    }
    success(dir.path(), "range 1..2 | take 0 | save -a output.csv");
    assert_eq!(fs::read(&csv).unwrap(), original);
}

#[test]
fn typed_ndjson_append_inserts_only_the_required_separator() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("out.jsonl");
    for old in ["", "0", "0\n", "0\r", "0\r\n"] {
        fs::write(&dest, old).unwrap();
        success(dir.path(), "range 1..2 | save --append out.jsonl");
        let extra = if old.is_empty() || old.ends_with('\n') {
            ""
        } else {
            "\n"
        };
        assert_eq!(
            fs::read_to_string(&dest).unwrap(),
            format!("{old}{extra}1\n2\n")
        );
    }
    fs::write(&dest, "1".repeat(1022)).unwrap();
    let (_out, err, status) = run(
        dir.path(),
        "ulimit -f 1; range 1..1 | save -a out.jsonl",
        &[],
    );
    assert_eq!(status, 1, "{err}");
    assert_eq!(fs::read_to_string(&dest).unwrap(), "1".repeat(1022));
}

#[test]
fn spilled_documents_are_published_only_after_the_final_record_succeeds() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("input.jsonl");
    let text = "λ".repeat(32 * 1024);
    let mut line = json!({"name": text}).to_string();
    line.push('\n');
    let valid = line.repeat(20);
    assert!(valid.len() > 1024 * 1024);
    fs::write(&src, &valid).unwrap();
    for (ext, writer) in [
        ("csv", "to-csv"),
        ("json", "to-json"),
        ("ndjson", "to-ndjson"),
    ] {
        let path = dir.path().join(format!("large.{ext}"));
        let displayed = success(dir.path(), &format!("open input.jsonl | {writer}"));
        assert!(displayed.len() > 1024 * 1024);
        success(dir.path(), &format!("open input.jsonl | save large.{ext}"));
        assert_eq!(fs::read(&path).unwrap(), displayed.as_bytes());
        assert_eq!(
            success(dir.path(), &format!("open large.{ext} | count")),
            "20\n"
        );
        fs::write(&src, format!("{valid}invalid\n")).unwrap();
        for app in ["", "-a"] {
            let cmd = format!("open input.jsonl | save {app} large.{ext}");
            let (out, err, code) = run(dir.path(), &cmd, &[]);
            assert!(
                out.is_empty() && err.contains("line 21") && code == 1,
                "{cmd} {err}"
            );
            assert_eq!(fs::read(&path).unwrap(), displayed.as_bytes());
        }
        if ext != "ndjson" {
            let cmd = format!("open input.jsonl | {writer}");
            let (out, err, code) = run(dir.path(), &cmd, &[]);
            assert!(
                out.is_empty() && err.contains("line 21") && code == 1,
                "{cmd} {err}"
            );
        }
        fs::write(&src, &valid).unwrap();
    }
}

#[test]
fn invalid_utf8_document_input_cannot_replace_the_original_file() {
    let dir = tempfile::tempdir().unwrap();
    for (ext, malformed) in [
        ("json", b"[\"br\xffken\"]".as_slice()),
        ("csv", b"heading\nbr\xffken\n".as_slice()),
    ] {
        let file = format!("same.{ext}");
        let path = dir.path().join(&file);
        fs::write(&path, malformed).unwrap();
        // Supply malformed bytes only on the channel under test. A file
        // reader can exit before a concurrent stdin writer gets scheduled.
        for (reader, stdin) in [
            (format!("open {file}"), &[][..]),
            (format!("from-{ext} {file}"), &[][..]),
            (format!("from-{ext} -"), malformed),
        ] {
            let cmd = format!("{reader} | save {file}");
            let (out, err, status) = run(dir.path(), &cmd, stdin);
            assert!(
                status == 1 && out.is_empty() && err.contains("invalid UTF-8"),
                "{cmd}: {err}"
            );
            assert_eq!(fs::read(&path).unwrap(), malformed);
        }
    }
}

#[test]
fn redirected_serializers_keep_shell_redirection_rules_and_restore_stdout() {
    let dir = tempfile::tempdir().unwrap();
    let script = r#"
        dst='my file'
        range 1..2 | wrap n | to-ndjson > "$dst"
        echo "$?" "${PIPESTATUS[*]}"
        range 3..4 | wrap n | to-ndjson 1>> "$dst"
        from-ndjson --strict "$dst" | to-csv > records.csv
        from-csv records.csv | each {|r| $r.n * 2} | to-json > records.json
        set -C
        range 1..1 | to-json > records.json
        echo "$?" "${PIPESTATUS[*]}"
        range 1..2 | to-json >| "$dst"
        echo "restored"
    "#;
    let (out, err, status) = run(dir.path(), script, &[]);
    assert_eq!(status, 0, "{err}");
    assert_eq!(out, "0 0 0 0\n1 0 1\nrestored\n", "{err}");
    assert!(err.contains("records.json"), "{err}");
    assert_eq!(rows(dir.path(), "open records.json"), json!([2, 4, 6, 8]));
    assert_eq!(rows(dir.path(), "from-json 'my file'"), json!([1, 2]));
    assert_eq!(
        fs::read_to_string(dir.path().join("records.csv")).unwrap(),
        "n\n1\n2\n3\n4\n"
    );
}

#[test]
fn finite_file_limits_fail_the_serializer_without_killing_the_shell() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("result");
    for converter in ["to-json", "to-csv", "to-ndjson"] {
        for (redirect, rows) in [(">", 1000), (">>", 1)] {
            let original = [b'k'; 1023];
            fs::write(&path, original).unwrap();
            let script = format!(
                r#"ulimit -f 1 || exit 99
                   range 1..{rows} | wrap n | {converter} {redirect}result
                   echo "$?" "${{PIPESTATUS[*]}}"
                   echo continued"#
            );
            let (out, err, status) = run(dir.path(), &script, &[]);
            assert_eq!(status, 0, "{script}\n{err}");
            assert_eq!(out, "1 0 0 1\ncontinued\n", "{script}\n{err}");
            assert!(err.contains(&format!("{converter}:")), "{script}\n{err}");
            let expected: &[u8] = if redirect == ">>" { &original } else { &[] };
            assert_eq!(fs::read(&path).unwrap(), expected);
        }
    }

    fs::write(&path, [b'k'; 1022]).unwrap();
    success(dir.path(), "ulimit -f 1; range 1..1 | to-ndjson >>result");
    assert_eq!(&fs::read(&path).unwrap()[1022..], b"1\n");
    success(dir.path(), "ulimit -f 0; range 1..2 | to-json >/dev/null");
}

#[test]
fn an_inherited_regular_stdout_uses_its_offset_or_append_mode() {
    use std::io::{Seek, SeekFrom};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("result");
    for (append, offset, expected) in [(true, 0, 1), (false, 1023, 1), (false, 0, 0)] {
        let mut bytes = vec![b'x'; 1024];
        fs::write(&path, &bytes).unwrap();
        let mut file = fs::OpenOptions::new()
            .write(true)
            .append(append)
            .open(&path)
            .unwrap();
        file.seek(SeekFrom::Start(offset)).unwrap();
        let result = Command::new(env!("CARGO_BIN_EXE_jsh"))
            .current_dir(dir.path())
            .env("HOME", dir.path())
            .env_remove("JSH_SESSION_ID")
            .args([
                "--norc",
                "-c",
                "ulimit -f 1 || exit 99; range 1..1 | to-ndjson",
            ])
            .stdin(Stdio::null())
            .stdout(file)
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(expected), "{result:?}");
        if expected == 0 {
            bytes[..2].copy_from_slice(b"1\n");
        }
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
}

#[test]
fn redirected_exports_do_not_run_substitutions_twice_or_bypass_overrides() {
    let dir = tempfile::tempdir().unwrap();
    let script = r#"
        range 1..2 | to-json > "$(echo once >> calls; printf result)"
        to-json() { cat >/dev/null; echo custom; }
        range 1..2 | to-json > override
        cat calls override
    "#;
    assert_eq!(success(dir.path(), script), "once\ncustom\n");
    assert_eq!(rows(dir.path(), "from-json result"), json!([1, 2]));
}

#[test]
fn redirect_failure_statuses_and_invalid_sources_do_not_leak_into_later_output() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("bad.jsonl"), "1\nbad\n").unwrap();
    let script = r#"
        range 1..3 | to-csv > missing/dir
        echo "$?" "${PIPESTATUS[*]}"
        open bad.jsonl | wrap n | to-json > rows.json
        echo "$?" "${PIPESTATUS[*]}"
        range 1..3 | count
    "#;
    let (out, err, code) = run(dir.path(), script, &[]);
    assert_eq!(code, 0);
    assert_eq!(out, "1 0 1\n1 1 1 1\n3\n", "{err}");
    assert!(
        err.contains("missing/dir") && err.contains("line 2"),
        "{err}"
    );
    assert!(fs::read(dir.path().join("rows.json")).unwrap().is_empty());
}

#[test]
#[cfg(target_os = "linux")]
fn redirect_of_a_bounded_sort_stays_below_the_eager_table_size() {
    let dir = tempfile::tempdir().unwrap();
    let script = r#"
        ulimit -v 131072 || exit 99
        range 1..1000001 | wrap n | sort-by -r n | take 3 | to-json > result.json || exit $?
        echo "${PIPESTATUS[*]}"
    "#;
    assert_eq!(success(dir.path(), script), "0 0 0 0 0\n");
    assert_eq!(
        rows(dir.path(), "open result.json | get n"),
        json!([1000001, 1000000, 999999])
    );
}

#[test]
fn plain_streams_stop_at_original_eof_when_stdout_appends_through_a_hard_link() {
    use std::io::{Seek, SeekFrom};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("input.jsonl");
    let alias = dir.path().join("alias");
    fs::write(&path, "").unwrap();
    fs::hard_link(&path, &alias).unwrap();
    for (script, prefix, source) in [
        ("open input.jsonl | where {|x| $x > 0}", "", "1\n2\n"),
        (
            "from-ndjson --strict input.jsonl | each {|x| $x}",
            "",
            "1\n2\n",
        ),
        ("from-csv input.jsonl | get n", "", "n\n1\n2\n"),
        ("from-json --stream input.jsonl | math abs", "", "[-1,-2]\n"),
        (
            "from-ndjson --strict | each {|x| $x}",
            "skipped\n",
            "1\n2\n",
        ),
        ("from-csv | get n", "skipped\n", "n\n1\n2\n"),
        ("from-json --stream | math abs", "skipped\n", "[-1,-2]\n"),
    ] {
        fs::write(&path, format!("{prefix}{source}")).unwrap();
        let mut input = fs::File::open(&path).unwrap();
        input.seek(SeekFrom::Start(prefix.len() as u64)).unwrap();
        let file = fs::OpenOptions::new().append(true).open(&alias).unwrap();
        let result = Command::new(env!("CARGO_BIN_EXE_jsh"))
            .current_dir(dir.path())
            .env("HOME", dir.path())
            .env_remove("JSH_SESSION_ID")
            .args(["--norc", "-c", &format!("ulimit -f 2 || exit 99; {script}")])
            .stdin(input)
            .stdout(file)
            .output()
            .unwrap();
        assert!(
            result.status.success() && result.stderr.is_empty(),
            "{script}: {result:?}"
        );
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            format!("{prefix}{source}1\n2\n"),
            "{script}"
        );
    }
}

#[test]
fn ndjson_to_inherited_append_target_never_reads_its_own_output() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("input.jsonl");
    let run_to_file = |source: &str| {
        fs::write(&path, source).unwrap();
        let file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        Command::new(env!("CARGO_BIN_EXE_jsh"))
            .current_dir(dir.path())
            .env("HOME", dir.path())
            .args([
                "--norc",
                "-c",
                "ulimit -f 2 || exit 99; from-ndjson --strict input.jsonl | to-ndjson",
            ])
            .stdout(file)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let valid = run_to_file("1\n2\n");
    assert!(valid.status.success(), "{valid:?}");
    assert_eq!(fs::read(&path).unwrap(), b"1\n2\n1\n2\n");
    let failed = run_to_file("1\nbad\n");
    assert_eq!(failed.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&failed.stderr).contains("line 2"));
    assert_eq!(fs::read(&path).unwrap(), b"1\nbad\n");
}

#[test]
fn shipped_summary_example_works_with_a_file_and_stdin_and_checks_the_tail() {
    let dir = tempfile::tempdir().unwrap();
    let script =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/pipelines/request-summary.jsh");
    let file = dir.path().join("input with spaces.jsonl");
    let fixture = include_bytes!("../examples/pipelines/requests.jsonl");
    fs::write(&file, fixture).unwrap();
    let invoke = |named: bool| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_jsh"));
        command
            .current_dir(dir.path())
            .env("HOME", dir.path())
            .arg("--norc")
            .arg(&script);
        if named {
            command.arg(&file).stdin(Stdio::null());
        } else {
            command.stdin(fs::File::open(&file).unwrap());
        }
        command.output().unwrap()
    };
    let mut expected = Vec::new();
    for named in [true, false] {
        let out = invoke(named);
        assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
        if named {
            expected = out.stdout.clone();
        }
        assert_eq!(out.stdout, expected);
        let text = std::str::from_utf8(&out.stdout).unwrap();
        let data = text
            .lines()
            .skip(2)
            .flat_map(str::split_whitespace)
            .collect::<Vec<_>>();
        assert_eq!(
            data,
            [
                "api", "2", "60", "30", "40", "10", "search", "2", "50", "25", "35", "10", "web",
                "2", "16", "8", "8", "0"
            ]
        );
    }
    fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap()
        .write_all(b"bad\n")
        .unwrap();
    for named in [true, false] {
        let out = invoke(named);
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty(), "{out:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("line 7"));
    }
}

#[test]
fn lines_reads_files_or_stdin_with_the_same_lf_and_utf8_rules() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let bytes = b"first\r\n\n\xff\nx\n";
    fs::write(dir.join("-a log"), bytes).unwrap();
    let expected = json!(["first\r", "", "�", "x"]);
    assert_eq!(rows(dir, "lines -- '-a log'"), expected);
    let (out, err, code) = run(dir, "lines - | to-json", bytes);
    assert_eq!(code, 0, "{err}");
    assert_eq!(serde_json::from_str::<Value>(&out).unwrap(), expected);
    fs::write(dir.join("log"), "one\n二").unwrap();
    let (out, err, code) = run(
        dir,
        "lines log | count; read tail; echo \"$tail\"",
        b"saved\n",
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "2\nsaved\n");
    let (out, err, code) = run(
        dir,
        "lines | take 2 | count; read tail; echo \"$tail\"",
        b"a\nb\nremaining\n",
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "2\nremaining\n");
    assert_eq!(rows(dir, "/bin/cat log | lines | take 1"), json!(["one"]));
    for bad in ["lines a b", "lines --bogus", "lines /dev/null"] {
        let script = format!("{bad} | count; echo $?; read tail; echo \"$tail\"");
        let (out, err, _) = run(dir, &script, b"saved\n");
        assert!(
            !err.is_empty() && matches!(out.as_str(), "1\nsaved\n" | "2\nsaved\n"),
            "{bad}: {out:?}"
        );
    }
}

#[test]
fn projected_top_k_preserves_ties_indices_and_late_failures() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let data =
        r#"[{"n":1,"v":"a"},{"n":3,"v":"b"},{"n":1,"v":"c"},{"n":2,"v":"d"},{"n":3,"v":"e"}]"#;
    fs::write(dir.join("rows.json"), data).unwrap();
    let base = "from-json --stream rows.json | sort-by n";
    assert_eq!(
        rows(
            dir,
            &format!("{base} | select v | enumerate | skip 1 | take 2")
        ),
        json!([{"index":1,"item":{"v":"c"}},{"index":2,"item":{"v":"d"}}])
    );
    assert_eq!(
        rows(dir, &format!("{base} | reverse | reject n | take 2")),
        json!([{"v":"e"},{"v":"b"}])
    );
    assert_eq!(
        rows(dir, &format!("{base} | enumerate | last 1")),
        json!([{"index":4,"item":{"n":3,"v":"e"}}])
    );
    fs::write(dir.join("rows.json"), format!("{data}broken")).unwrap();
    let (out, err, code) = run(dir, &format!("{base} | select n | take 0 | to-json"), &[]);
    assert_eq!(code, 1);
    assert!(out.is_empty() && !err.is_empty());
}
