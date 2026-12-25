//! Preserve field and error semantics as the whitespace and key order change.
use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn filtered_queries_validate_ignored_utf8_even_on_rejected_rows() {
    let rows = [
        r#"{"status":503,"ms":1}"#,
        "{ \"status\":\t503  , \"ms\" : 2,\t\"地区\":\"华东\"}",
        r#"{"ms":999,"status":503,"status":200}"#,
        r#"{"status":503, "ms":3, "地区":"é東𝄞"}"#,
        r#"{"status":200, "ms":7, "地区":"é東abc"}"#,
        r#"{"status":503,"ms":4}"#,
    ];
    for (reader, diagnostic) in [
        ("from-json", "invalid UTF-8"),
        ("from-json --stream", "array element 5"),
        ("from-ndjson --strict", "line 5,"),
        ("from-ndjson", ""),
    ] {
        let mut bytes = if reader.starts_with("from-ndjson") {
            rows.join("\r\n")
        } else {
            format!("[{}]", rows.join(", \n"))
        }
        .into_bytes();
        let pos = bytes.windows(3).position(|s| s == b"abc").unwrap();
        for invalid in [false, true] {
            if invalid {
                // A surrogate encoded as UTF-8, just after valid two- and
                // three-byte characters and within the short-string scan.
                bytes[pos..pos + 3].copy_from_slice(b"\xed\xa0\x80");
            }
            let query = format!(
                r#"{reader} | where status -ge 500 | math sum ms; echo "$? ${{PIPESTATUS[*]}}""#
            );
            let mut child = Command::new(env!("CARGO_BIN_EXE_jsh"))
                .args(["--norc", "-c", &query])
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(&bytes).unwrap();
            let out = child.wait_with_output().unwrap();
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "{reader}: {stderr}");
            if invalid && !diagnostic.is_empty() {
                assert_eq!(out.stdout, b"1 1 1 1\n", "{reader}");
                assert!(stderr.contains(diagnostic), "{reader}: {stderr}");
            } else {
                assert_eq!(out.stdout, b"10\n0 0 0 0\n", "{reader}");
                assert!(stderr.is_empty(), "{reader}: {stderr}");
            }
        }
    }
}
