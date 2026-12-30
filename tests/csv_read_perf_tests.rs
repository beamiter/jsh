//! Direct CSV reductions must match the ordinary record reader, including
//! diagnostics from fields that never contribute to a numeric result.
use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

fn check(csv: &[u8], query: &str, stdout: &str, stderr: &str) {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("data.csv"), csv).unwrap();
    for (source, input) in [("from-csv", csv), ("from-csv data.csv", &[][..])] {
        let script = format!(r#"{source} | {query}; echo status "$?" "${{PIPESTATUS[*]}}""#);
        let mut child = Command::new(env!("CARGO_BIN_EXE_jsh"))
            .args(["--norc", "-c", &script])
            .current_dir(dir.path())
            .env("HOME", dir.path())
            .env_remove("JSH_SESSION_ID")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{script}: {output:?}");
        assert_eq!(String::from_utf8_lossy(&output.stdout), stdout, "{script}");
        assert_eq!(String::from_utf8_lossy(&output.stderr), stderr, "{script}");
    }
}

#[test]
fn csv_columns_keep_quoting_integer_precision_and_short_records() {
    let data = format!(
        "\u{feff}a,\"n,m\",z\r\n\"{}\r\nnext\",\"9007199254740993\",\"a\"\"b\"\r  \n\
         foo,  -2  \r\n,\rshort\n\"\",\" 8 \"\nwhole,\"3\"",
        "界".repeat(10_000),
    );
    for (op, result) in [
        ("math sum 'n,m'", "9007199254740994"),
        ("math max 'n,m'", "9007199254740993"),
        ("count", "6"),
        ("length", "6"),
    ] {
        check(
            data.as_bytes(),
            op,
            &format!("{result}\nstatus 0 0 0\n"),
            "",
        );
    }
}

#[test]
fn csv_rows_preserve_mixed_numbers_and_skip_blank_lines_only() {
    let data = b"n\n \n\"\"\n\"1.5\"\n-2e1\ntext\n3\n";
    check(data, "math sum n", "-15.5\nstatus 0 0 0\n", "");
    check(data, "math median n", "1.5\nstatus 0 0 0\n", "");
    check(data, "count", "5\nstatus 0 0 0\n", "");
    for op in ["math sum", "math sum absent"] {
        check(data, op, "status 1 0 1\n", "math: no numeric values\n");
    }
    check(b"", "count", "0\nstatus 0 0 0\n", "");
    check(b"n\n", "length", "0\nstatus 0 0 0\n", "");
}

#[test]
fn csv_projections_report_source_failures_even_in_skipped_columns() {
    for (input, error) in [
        (&b"a,a\n"[..], "record 1: duplicate column \"a\""),
        (
            b"a,b\n1,2\n\n2,3,4\n",
            "record 4: expected at most 2 fields, found 3",
        ),
        (
            b"a,b\n1,2\n3,\"bad\"oops\n",
            "record 3: expected a delimiter after the closing quote",
        ),
        (
            b"a,b\n1,2\n3,\"bad\n",
            "record 3: unterminated quoted field",
        ),
        (
            b"a,b\n1,2\n3,qu\"ote\n",
            "record 3: quote inside an unquoted field",
        ),
        (b"a,b\n1,2\n3,\xff\n", "invalid UTF-8 at byte 3 of record"),
    ] {
        for op in ["math sum a", "count"] {
            check(
                input,
                op,
                "status 1 1 1\n",
                &format!("jsh: from-csv: {error}\n"),
            );
        }
    }
}

#[test]
fn csv_reductions_after_a_prefix_do_not_drain_the_tail() {
    check(
        b"n\n3\n4\n5,\"broken",
        "take 2 | math sum n",
        "7\nstatus 0 0 0 0\n",
        "",
    );
}

#[test]
fn csv_wide_records_validate_skipped_cells_and_trailing_separators() {
    let padding = "界".repeat(4096);
    let good = format!("n,pad,tail\r\n7,{padding},11\r\n-1,short\n4,\"a\r\nb\",13\n3,{padding},17");
    for (query, value) in [("count", 4), ("math sum n", 13), ("math sum tail", 41)] {
        check(
            good.as_bytes(),
            query,
            &format!("{value}\nstatus 0 0 0\n"),
            "",
        );
    }
    let extra = format!("{good},,\n");
    let bad_utf8 = [good.as_bytes(), b",\xff\n"].concat();
    for query in ["count", "math sum n"] {
        check(
            extra.as_bytes(),
            query,
            "status 1 1 1\n",
            "jsh: from-csv: record 5: expected at most 3 fields, found 5\n",
        );
        // UTF-8 validation precedes width errors, even in the final cell.
        check(
            &bad_utf8,
            query,
            "status 1 1 1\n",
            &format!(
                "jsh: from-csv: invalid UTF-8 at byte {} of record\n",
                padding.len() + 7
            ),
        );
    }
}

#[test]
fn csv_table_projections_resolve_header_order_and_pad_short_rows() {
    let data = b"z,\"a,a\",b,x\r\n1,\"keep\r\nthis\",9007199254740993,tail\r\n\r\n2\r\n";
    for (stage, expected) in [
        ("select b 'a,a' b missing z", "{\"b\":9007199254740993,\"a,a\":\"keep\\r\\nthis\",\"z\":1}\n{\"b\":\"\",\"a,a\":\"\",\"z\":2}\n"),
        ("reject x missing x 'a,a'", "{\"z\":1,\"b\":9007199254740993}\n{\"z\":2,\"b\":\"\"}\n"),
        ("select absent", "{}\n{}\n"),
        ("reject z 'a,a' b x", "{}\n{}\n"),
        ("select \"$(printf z)\"", "{\"z\":1}\n{\"z\":2}\n"),
    ] {
        check(data, &format!("{stage} | to-ndjson"), &format!("{expected}status 0 0 0 0\n"), "");
    }
}

#[test]
fn csv_table_projections_validate_discarded_cells_and_respect_prefixes() {
    let data = b"a,b\n1,first\n2,\"bad\"oops\n";
    for stage in ["select a", "reject b"] {
        check(
            data,
            &format!("{stage} | count"),
            "status 1 1 1 1\n",
            "jsh: from-csv: record 3: expected a delimiter after the closing quote\n",
        );
        check(
            data,
            &format!("{stage} | values | to-ndjson"),
            "1\nstatus 0 0 0 0 0\n",
            "",
        );
        check(
            b"a,a\n1,2\n",
            &format!("{stage} | count"),
            "status 1 1 1 1\n",
            "jsh: from-csv: record 1: duplicate column \"a\"\n",
        );
        check(
            b"a,b\n1,\xff\n",
            &format!("{stage} | count"),
            "status 1 1 1 1\n",
            "jsh: from-csv: invalid UTF-8 at byte 3 of record\n",
        );
    }
}
