use std::io::Write;
use std::process::{Command, Output, Stdio};

fn run_with_input(command: &str, input: &[u8]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["-c", command])
        .env("LC_ALL", "C.UTF-8")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn jsh");
    child
        .stdin
        .take()
        .expect("stdin pipe")
        .write_all(input)
        .expect("write stdin fixture");
    child.wait_with_output().expect("wait for jsh")
}

#[test]
fn data_builtin_reports_stdin_decode_errors() {
    let output = run_with_input("filter visible", b"visible\n\xff\n");

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&output.stdout), "visible\n");
    assert!(String::from_utf8_lossy(&output.stderr).contains("jsh: filter: stdin:"));
}

#[test]
fn stream_builtin_reports_stdin_decode_errors() {
    let output = run_with_input("upper", b"visible\n\xff\n");

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&output.stdout), "VISIBLE\n");
    assert!(String::from_utf8_lossy(&output.stderr).contains("jsh: upper: stdin:"));
}

#[test]
fn read_leaves_unconsumed_bytes_for_the_next_external_command() {
    let cases: &[(&str, &[u8], &[u8])] = &[
        ("read value", b"first\nsecond\n", b"<first>second\n"),
        ("read -n 2 value", b"abremaining\n", b"<ab>remaining\n"),
        ("read -N 2 value", b"abremaining\n", b"<ab>remaining\n"),
        ("read value", "前\n后\n".as_bytes(), "<前>后\n".as_bytes()),
        (
            "read -d 雪 value",
            "前雪后\n".as_bytes(),
            "<前>后\n".as_bytes(),
        ),
        // -N counts characters, as in bash: 雪 is one of the three.
        (
            "read -N 3 value",
            "雪remaining\n".as_bytes(),
            "<雪re>maining\n".as_bytes(),
        ),
        ("read value", b"partial-at-eof", b"<partial-at-eof>"),
    ];
    for (read, input, expected) in cases {
        let command = format!(r#"{read}; printf '<%s>' "$value"; /usr/bin/cat"#);
        let output = run_with_input(&command, input);
        assert_eq!(output.status.code(), Some(0), "{read}: {:?}", output.stderr);
        assert_eq!(output.stdout, *expected, "{read}");
    }
}

#[test]
fn read_preserves_record_boundaries_on_both_files_and_pipes() {
    use std::io::Seek;
    let cases: &[(&str, &[u8], &[u8])] = &[
        ("read -r v", b"a\0b\ntail", b"0:<ab>tail"),
        ("read -N3 v", b"a\0b\nend", b"0:<ab\n>end"),
        ("read -n3 v", b"a\0b\nend", b"0:<ab>end"),
        ("read -rd '' v", b"a\nb\0end", b"0:<a\nb>end"),
        ("read v", b"a\\\0b\nend", b"0:<a>end"),
        ("read v", b"a\xe2\nend", "0:<a�>end".as_bytes()),
        ("read -r v", b"a\xe2\nend", "0:<a�>end".as_bytes()),
        ("read -r v", b" a\0b  ", b"1:<ab>"),
        ("IFS= read -r v", b" a\0b  ", b"1:< ab  >"),
        ("read -r v", b"\nnext", b"0:<>next"),
        ("read -r v", b"", b"1:<>"),
    ];
    for (read, input, expected) in cases {
        let command = format!(r#"{read}; printf '%s:<%s>' "$?" "$v"; /usr/bin/cat"#);
        let pipe = run_with_input(&command, input);
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(input).unwrap();
        file.rewind().unwrap();
        let regular = Command::new(env!("CARGO_BIN_EXE_jsh"))
            .args(["--norc", "-c", &command])
            .env("LC_ALL", "C.UTF-8")
            .stdin(file)
            .output()
            .unwrap();
        for output in [pipe, regular] {
            assert_eq!(output.status.code(), Some(0), "{read}: {:?}", output.stderr);
            assert_eq!(output.stdout, *expected, "{read}: {input:?}");
        }
    }
}

#[test]
fn invalid_array_targets_keep_their_values_and_respect_input_position() {
    for (declaration, check) in [
        ("declare -A rows=([key]=old)", "${rows[key]}"),
        ("readonly rows=old", "$rows"),
        ("a=(old); declare -n rows='a[0]'", "${a[0]}"),
    ] {
        for (builtin, expected) in [
            ("read -a rows", "1:<old>second\n"),
            ("mapfile -t rows", "1:<old>first\nsecond\n"),
            ("readarray -O 1 rows", "1:<old>first\nsecond\n"),
        ] {
            let script = format!(
                r#"{declaration}; {builtin}; printf '%s:<%s>' "$?" "{check}"; /usr/bin/cat"#
            );
            let output = run_with_input(&script, b"first\nsecond\n");
            assert_eq!(output.stdout, expected.as_bytes(), "{script}");
            assert!(!output.stderr.is_empty());
        }
    }
}

#[test]
fn mapfile_rejects_oversized_options_before_consuming_input() {
    for flag in ["-n", "-s", "-O", "-c"] {
        for value in ["4294967296", "18446744073709551615"] {
            let script = format!("mapfile {flag} {value} rows; echo $?; /usr/bin/cat");
            let output = run_with_input(&script, b"a\nb\n");
            assert_eq!(output.stdout, b"1\na\nb\n", "{script}");
            assert!(!output.stderr.is_empty());
        }
    }
}

#[test]
fn read_stops_assignments_at_first_invalid_or_readonly_target() {
    for (builtin, expected) in [
        ("read 1bad a", "1:<old>:<fixed>:<old>one two three\ntail\n"),
        ("read a 1bad b", "1:<one>:<fixed>:<old>tail\n"),
        ("read a fixed b", "1:<one>:<fixed>:<old>tail\n"),
        ("read -a 1bad", "1:<old>:<fixed>:<old>tail\n"),
    ] {
        let script = format!(
            r#"a=old b=old; readonly fixed=fixed; {builtin}; printf '%s:<%s>:<%s>:<%s>' "$?" "$a" "$fixed" "$b"; /usr/bin/cat"#
        );
        let output = run_with_input(&script, b"one two three\ntail\n");
        assert_eq!(output.stdout, expected.as_bytes(), "{script}");
        assert!(!output.stderr.is_empty());
    }
}

#[test]
fn mapfile_bulk_and_incremental_reads_replace_malformed_text_after_trimming() {
    let input = b"a\xff\n\xf0\x9f\x92\0ignored\n\nlast\xc3";
    for options in ["", "-C : -c 2"] {
        let script = format!(r#"mapfile -t {options} a && printf '<%s>' "${{a[@]}}""#);
        let result = run_with_input(&script, input);
        assert_eq!(result.status.code(), Some(0), "{:?}", result.stderr);
        assert_eq!(result.stdout, "<a�><�><><last�>".as_bytes());
    }
}

#[test]
fn mapfile_printf_preserves_empty_rows_delimiters_and_the_last_argument() {
    let cases: &[(&str, &[u8], &[u8])] = &[
        // With no arguments printf still evaluates its format once.
        (r#"mapfile -t a; printf '%s\n' "${a[@]}""#, b"", b"\n"),
        (
            r#"mapfile a; printf '%s' "${a[@]}""#,
            b"a\n\nb\nc\nd\ne\nf\ng",
            b"a\n\nb\nc\nd\ne\nf\ng",
        ),
        (
            r#"mapfile -d '' a; printf '%s\0' "${a[@]}""#,
            b"a\0\0b\0c\0d\0e\0f\0g",
            b"a\0\0b\0c\0d\0e\0f\0g\0",
        ),
        (
            r#"mapfile -td : a; printf '%s:' "${a[@]}"; printf '[%s]' "$_"; printf '%s,' "${a[@]}""#,
            b"a::b:c:d:e:f:g",
            b"a::b:c:d:e:f:g:[g]a,,b,c,d,e,f,g,",
        ),
        (
            r#"mapfile -td : a; printf '%s:%s:' "${a[@]}"; unset 'a[1]'; printf '%s:' "${a[@]}""#,
            b"a::b:c:d:e:f:g:h",
            b"a::b:c:d:e:f:g:h::a:b:c:d:e:f:g:h:",
        ),
    ];
    for &(script, input, expected) in cases {
        let output = run_with_input(script, input);
        assert!(output.status.success(), "{script}: {:?}", output.stderr);
        assert_eq!(output.stdout, expected, "{script}");
    }
}

#[test]
fn mapfile_printf_replaces_only_boundaries_across_output_blocks() {
    let mut data = b"head:\n:2::4:5:6:7:".to_vec();
    data.resize(64 * 1024 - 1, b'x');
    data.extend_from_slice("雪::last".as_bytes());
    let output = run_with_input(
        r#"mapfile -td : a; printf '%s\0' "${a[@]}"; printf '%s:' "${a[@]}""#,
        &data,
    );
    assert!(output.status.success(), "{:?}", output.stderr);
    data.push(b':');
    let mut expected = data.clone();
    expected
        .iter_mut()
        .filter(|b| **b == b':')
        .for_each(|b| *b = 0);
    expected.extend_from_slice(&data);
    assert_eq!(output.stdout, expected);
}

#[test]
fn mapfile_printf_reports_a_closed_output_descriptor() {
    let output = run_with_input(
        r#"mapfile -t a; { printf '%s\n' "${a[@]}"; } >&-; echo "$?""#,
        b"a\nb\nc\nd\ne\nf\ng\nh\n",
    );
    assert_eq!(output.stdout, b"1\n");
    assert!(String::from_utf8_lossy(&output.stderr).contains("printf: write error"));
}

#[test]
fn mapfile_buffered_records_leave_split_unicode_and_binary_tails_intact() {
    use std::io::Seek;

    // The first byte of the three-byte character ends a 64 KiB read.
    // Include enough records for borrowed array printing.
    let mut input = b"first\n\n3\n4\n5\n6\n7\n8\n".to_vec();
    input.resize(64 * 1024 - 1, b'x');
    input.extend_from_slice("中\n".as_bytes());
    input.extend_from_slice(b"after\nshort\0ignored\nlast\xff");
    let mut expected = input[..input.len() - b"short\0ignored\nlast\xff".len()].to_vec();
    expected.extend_from_slice("short\nlast�\n".as_bytes());
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(&input).unwrap();
    file.rewind().unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["-c", r#"mapfile -t a && printf '%s\n' "${a[@]}""#])
        .stdin(file)
        .output()
        .unwrap();
    assert!(result.status.success(), "{:?}", result.stderr);
    assert_eq!(result.stdout, expected);
}

#[test]
fn mapfile_keeps_complete_records_before_an_input_error() {
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;

    // Leave the writer open. After these bytes, the next nonblocking read
    // fails with EAGAIN rather than reaching the end of a partial record.
    let (input, mut writer) = UnixStream::pair().unwrap();
    input.set_nonblocking(true).unwrap();
    writer.write_all(b"one\ntwo\nunfinished").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args([
            "--norc",
            "-c",
            r#"mapfile -t items; printf '%s\n' "$?" "${items[@]}""#,
        ])
        .stdin(OwnedFd::from(input))
        .output()
        .unwrap();
    assert_eq!(output.stdout, b"1\none\ntwo\n");
    assert!(String::from_utf8_lossy(&output.stderr).contains("mapfile: read error"));
}
