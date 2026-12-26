use std::process::{Command, Output};

fn run(shell: &str, command: &str, args: &[&str]) -> Output {
    let mut script = command.to_owned();
    for argument in args {
        script.push_str(" '");
        script.push_str(&argument.replace('\'', "'\\''"));
        script.push('\'');
    }
    Command::new(shell)
        .args(["-c", &script])
        .env("LC_ALL", "C.UTF-8")
        .env_remove("JSH_PRINTF_COMPAT")
        .env_remove("BASH_ENV")
        .env_remove("SHELLOPTS")
        .env_remove("BASHOPTS")
        .env_remove("POSIXLY_CORRECT")
        .output()
        .expect("run printf fixture")
}

fn matches_bash(command: &str, args: &[&str]) {
    let expected = run("/bin/bash", command, args);
    let actual = run(env!("CARGO_BIN_EXE_jsh"), command, args);
    assert_eq!(
        actual.status.code(),
        expected.status.code(),
        "{args:?}: {:?}",
        actual.stderr
    );
    assert_eq!(actual.stdout, expected.stdout, "{args:?}");
    assert_eq!(
        actual.stderr.is_empty(),
        expected.stderr.is_empty(),
        "{args:?}"
    );
}

#[test]
fn numeric_width_precision_and_flags_match_bash() {
    matches_bash(
        "printf",
        &[
            "[%+08d][%#x][%#o][%.2f][%10.3e][%.4g]",
            "42",
            "255",
            "9",
            "1.25",
            "1.5",
            "1.23456",
        ],
    );
    matches_bash(
        "printf",
        &[
            "[%08.4d][%-8.3s][% d][%X][%u]",
            "42",
            "abcdef",
            "7",
            "0xff",
            "-1",
        ],
    );
}

#[test]
fn hexadecimal_floats_match_the_hosts_long_double_format() {
    // The leading digit and the number of significant digits depend on
    // the target's long double representation and C library.
    for fmt in ["%a", "%A", "%#012.0a", "%-+15.3A", "%.La", "%.19la"] {
        matches_bash(
            "printf",
            &[
                fmt,
                "0",
                "-0.0",
                "0.1",
                "-0x1.8p+5",
                "0x1.fp-5",
                "0x1.ffffp+3",
                "'A",
                "inf",
                "NaN",
            ],
        );
    }
    matches_bash("printf", &["[%a][%A]"]);
    matches_bash(
        "printf",
        &["[%*.*a]", "-12", "-1", "-1.5", "30", "14", "3.25"],
    );
}

#[test]
fn float_precision_and_range_survive_the_parse_format_boundary() {
    // Passing through f64 would lose the low bit of 2^53 + 1 on hosts
    // where Bash can keep it in a long double.
    matches_bash(
        "printf",
        &[
            "%.30g:%.21f:%.25e",
            "9007199254740993",
            "0.1",
            "1.0000000000000000001",
        ],
    );
    for script in [
        r#"printf -v out '[%#.200a]%n[%+.20G]%n' 0.1 x 1.125 y; echo "$?:$x:$y:$out""#,
        r#"printf -v out '%a%n:%A%n:%s' 0x1.4p+3tail x error y next; echo "$?:$x:$y:$out""#,
        r#"printf '%a:%A:%f:%s' 0x1.p+3 0x1p-64 0x1.000000000000001p+1 ok"#,
        r#"printf '%a' 0.1; builtin printf '%a' 0.1; command printf '%a' 0.1"#,
    ] {
        matches_bash(script, &[]);
    }
}

#[test]
fn float_overflow_continues_and_respects_printf_compat() {
    for (command, status) in [("printf", 1), ("JSH_PRINTF_COMPAT=5.2 printf", 0)] {
        let out = run(
            env!("CARGO_BIN_EXE_jsh"),
            command,
            &["%A:%s", "-1e99999", "next"],
        );
        assert_eq!(out.status.code(), Some(status));
        assert_eq!(out.stdout, b"-INF:next");
        assert!(!out.stderr.is_empty());
        let out = run(env!("CARGO_BIN_EXE_jsh"), command, &["%a:%s", "", "next"]);
        assert_eq!(out.status.code(), Some(status));
        assert_eq!(out.stdout, b"0x0p+0:next");
        assert_eq!(out.stderr.is_empty(), status == 0);
    }
}

#[test]
fn dynamic_fields_and_format_reuse_match_bash() {
    matches_bash(
        "printf",
        &["[%*.*f][%s]\n", "8", "2", "1.25", "ok", "-8", "1", "7"],
    );
    matches_bash("printf", &["[%.*s][%s]", "-1", "hello"]);
    matches_bash("printf", &["plain %% text", "ignored", "arguments"]);
    matches_bash("printf", &["%d:%f:%s"]);
}

#[test]
fn numeric_bases_and_character_constants_match_bash() {
    matches_bash(
        "printf",
        &["%d:%i:%u:%o:%x", "0x10", "010", "-1", "16", "255"],
    );
    matches_bash("printf", &["%d:%d:%f", "'A", "\"Z", "'B"]);
    matches_bash(
        "printf",
        &["%d:%u:%f", " 12", "0xffffffffffffffff", "0x1.8p+2"],
    );
    matches_bash("printf", &["[%*s]", "0x5", "x"]);
    matches_bash("printf", &["%d:%f", "12x", "1.2abc"]);
}

#[test]
fn format_and_argument_escapes_preserve_bytes() {
    matches_bash("printf", &[r"\101|\0101|\x41|\u4e2d|\U0001f642|\xff"]);
    matches_bash("printf", &["%b", r"\1\01\001\0001\x41\u4e2d\xff"]);
    matches_bash("printf", &[r#"\?\"\'\%s\%%"#, "x"]);
    matches_bash("printf", &["%b", r#"\?\"\'\%s\%%"#]);
    matches_bash("echo", &["-ne", r#"\?\"\'\%s\%%"#]);
    matches_bash("printf", &[r"a\cb"]);
    matches_bash("printf", &["%bTAIL%s", r"a\cb", "unreachable"]);
}

#[test]
fn echo_combined_flags_and_escape_termination_match_bash() {
    matches_bash("echo", &["-nne", r"one\ttwo\cignored", "unreachable"]);
    matches_bash("echo", &["-eE", r"literal\n"]);
    matches_bash("echo", &["-e", r"\0101|\x41|\u4e2d|\xff|\1"]);
    matches_bash("echo", &["-not-a-flag", "text"]);
}

#[test]
fn malformed_conversions_and_resource_extremes_fail_without_panicking() {
    for args in [
        vec!["%"],
        vec!["%n", "0"],
        vec!["%1048577d", "1"],
        vec!["%.999999999999999999999999f", "1"],
        vec!["%*s", "-9223372036854775808", "x"],
    ] {
        let output = run(env!("CARGO_BIN_EXE_jsh"), "printf", &args);
        assert_eq!(
            output.status.code(),
            Some(1),
            "{args:?}: {:?}",
            output.stderr
        );
        assert!(!output.stderr.is_empty());
        assert!(!String::from_utf8_lossy(&output.stderr).contains("panicked"));
    }
}

#[test]
fn invalid_numbers_report_failure_and_missing_numbers_default_to_zero() {
    let output = run(
        env!("CARGO_BIN_EXE_jsh"),
        "printf",
        &["%d|%.1f", "bad", "bad"],
    );
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, b"0|0.0");
    assert!(!output.stderr.is_empty());
    matches_bash("printf", &["%d|%.1f"]);
}

#[test]
fn printf_option_separator_and_missing_format_match_bash() {
    matches_bash("printf", &["--", "-%s", "value"]);
    matches_bash("printf", &[]);
    matches_bash("printf", &["-invalid"]);
}

#[test]
fn character_conversion_emits_one_byte_even_in_multibyte_locales() {
    matches_bash("printf", &["%c:%c", "中文", "🙂ok"]);
    matches_bash("printf", &["[%3.0c][%-3c][%c][%c]", "é", "中", ""]);
    matches_bash(r#"printf '%c%n|' '你好' n; echo "$?:$n""#, &[]);
}

#[test]
fn length_modifiers_preserve_shell_numeric_ranges_and_count_targets() {
    for script in [
        "printf '%hhd:%hu:%lld:%zu:%jd:%td' 65537 65537 -42 10000000000 99 -7",
        "printf '%#08llx:%.2Lf:%*.*ld' 255 1.25 7 4 12",
        "printf '%l(%Y)T' 0",
        "printf '%ltQ|%hq|%jc' 'a b' 'x y' az",
        r#"printf -v v '%300s%hhn:%03ld%zn' x a 7 b; echo "$?:$a:$b""#,
        r#"printf -v v '%.*Ls%ln:%Lb%tn' 2 abc a '\t' b; echo "$?:$a:$b:$v""#,
        r#"printf -v v 'ok%ll' 2; echo "$?:$v""#,
        "printf 'x%l3d' 3",
        "printf 'x%j!' 3",
        // A standalone %n with modifiers still needs shell state.
        "printf '%lld%hhn' 42 count",
    ] {
        matches_bash(script, &[]);
    }
    matches_bash(r#"printf "$@""#, &["%#llx%*.*zn", "255", "4", "1", "n"]);
}

#[test]
fn modified_strings_and_characters_count_bytes_like_bash_52() {
    // Bash 5.3 adds wide-character handling to %lc and %ls.
    let result = run(
        env!("CARGO_BIN_EXE_jsh"),
        r#"JSH_PRINTF_COMPAT=5.2 printf '%lc:%.2ls:%hhn' 雪 雪 n; echo "$n""#,
        &[],
    );
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"\xe9:\xe9\x9b:5\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn wide_fields_count_characters_and_store_the_byte_count() {
    let result = run(
        env!("CARGO_BIN_EXE_jsh"),
        r#"printf -v x '[%4.2ls][%-4lc][%.1S][%.0C]%n' 雪xy 🦀abc '👨‍👧' 雪 n; printf '%s:%s' "$x" "$n""#,
        &[],
    );
    assert!(
        result.status.success() && result.stderr.is_empty(),
        "{result:?}"
    );
    assert_eq!(result.stdout, "[  雪x][🦀   ][👨][]:25".as_bytes());

    let result = run(
        env!("CARGO_BIN_EXE_jsh"),
        r#"printf -v x '\xff'; printf '[%4lc][%4ls][%.1ls][%.2ls][%C]%n' "$x" "$x" "a$x" "a$x" "雪$x" n; echo "$?:$n""#,
        &[],
    );
    assert!(
        result.status.success() && result.stderr.is_empty(),
        "{result:?}"
    );
    assert_eq!(result.stdout, "[   ][   ][a][][雪]0:20\n".as_bytes());

    let result = run(
        env!("CARGO_BIN_EXE_jsh"),
        r#"LC_ALL=C printf '%lc:%.2ls:%n' 雪 雪 n; echo "$n""#,
        &[],
    );
    assert!(
        result.status.success() && result.stderr.is_empty(),
        "{result:?}"
    );
    assert_eq!(result.stdout, b"\xe9:\xe9\x9b:5\n");
}

#[test]
fn byte_locale_uppercase_fields_are_checked_without_passing_user_text_to_libc() {
    for (fmt, arg) in [("%C", "雪"), ("%S", "abc")] {
        let script = format!("LC_ALL=C printf -v x 'before{fmt}after' '{arg}'; echo \"$?:$x\"");
        let result = run(env!("CARGO_BIN_EXE_jsh"), &script, &[]);
        assert_eq!(result.stdout, b"1:before\n");
        assert!(!result.stderr.is_empty());
    }
    let result = run(
        env!("CARGO_BIN_EXE_jsh"),
        "LC_ALL=C printf '[%C][%2.0S]' abc xyz",
        &[],
    );
    assert!(
        result.status.success() && result.stderr.is_empty(),
        "{result:?}"
    );
    assert_eq!(result.stdout, b"[a][  ]");
}

#[test]
fn empty_number_is_diagnosed_but_missing_operands_still_default_to_zero() {
    let result = run(
        env!("CARGO_BIN_EXE_jsh"),
        r#"printf -v x '[%*.*Q][%d][%.1f]%n' '' '' abc '' '' n; echo "$?:$n:$x""#,
        &[],
    );
    assert_eq!(result.stdout, b"1:12:[''][0][0.0]\n");
    assert_eq!(
        result
            .stderr
            .split(|&b| b == b'\n')
            .filter(|line| !line.is_empty())
            .count(),
        4
    );
    let result = run(
        env!("CARGO_BIN_EXE_jsh"),
        r#"printf '[%*.*Q][%d][%.1f]'"#,
        &[],
    );
    assert!(
        result.status.success() && result.stderr.is_empty(),
        "{result:?}"
    );
    assert_eq!(result.stdout, b"[''][0][0.0]");
}

#[test]
fn bash_53_alternate_quotes_and_dynamic_precision_preserve_raw_bytes() {
    let result = run(
        env!("CARGO_BIN_EXE_jsh"),
        r#"printf '%#q|%#q|%#Q|%#.*Q|%.*Q|%.*Q' 'a b' "a'b" $'a\nb' 2 雪人 2 'x y' -2 'x y'"#,
        &[],
    );
    assert!(
        result.status.success() && result.stderr.is_empty(),
        "{result:?}"
    );
    assert_eq!(
        result.stdout,
        br"'a b'|'a'\''b'|$'a\nb'|$'\351\233'|x\ |x\ y"
    );
}

#[test]
fn printf_compatibility_setting_applies_to_literal_and_scoped_invocations() {
    for (mode, expected) in [
        (None, br"[x\ ][''][x\ y]".as_slice()),
        (Some("5.3"), br"[x\ ][''][x\ y]"),
        (Some("other"), br"[x\ ][''][x\ y]"),
        (Some("5.2"), br"[x\ y][x\ y][x\ y]"),
    ] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_jsh"));
        command.env_clear().env("LC_ALL", "C.UTF-8");
        if let Some(mode) = mode {
            command.env("JSH_PRINTF_COMPAT", mode);
        }
        let result = command
            .args(["-c", "printf '[%.*Q]' 2 'x y' 0 'x y' -1 'x y'"])
            .output()
            .unwrap();
        assert!(
            result.status.success() && result.stderr.is_empty(),
            "{result:?}"
        );
        assert_eq!(result.stdout, expected);
    }

    let result = run(
        env!("CARGO_BIN_EXE_jsh"),
        r#"JSH_PRINTF_COMPAT=5.2 printf '<%#q>' 'x y'; printf '<%#q>' 'x y'; JSH_PRINTF_COMPAT=5.2; printf '%.*Q' 2 'x y'"#,
        &[],
    );
    assert!(
        result.status.success() && result.stderr.is_empty(),
        "{result:?}"
    );
    assert_eq!(result.stdout, br"<x\ y><'x y'>x\ y");
}

#[test]
fn binary_operands_apply_to_integer_fields_and_dynamic_widths() {
    // The host Bash may be linked to pre-C23 strto* functions that do
    // not accept 0b. Assert the C23 results independently of that ABI.
    for (args, expected, status) in [
        (
            vec!["%d:%i:%x:%u", "-0b101", " +0B010", "0b1101", "-0b1"],
            "-5:2:d:18446744073709551615",
            0,
        ),
        (vec!["[%*.*s]", "0b11", "0B1", "1234"], "[  1]", 0),
        (vec!["[%*.*f]", "0b11", "0B1", "1234"], "[1234.0]", 0),
        (vec!["%d:%d:%d", "-0b01012", "0b-1", "0b"], "-5:0:0", 1),
        (vec!["%f", "0b11"], "0.000000", 1),
    ] {
        let out = run(env!("CARGO_BIN_EXE_jsh"), "printf", &args);
        assert_eq!(out.status.code(), Some(status), "{args:?}");
        assert_eq!(out.stdout, expected.as_bytes(), "{args:?}");
        assert_eq!(out.stderr.is_empty(), status == 0, "{args:?}");
    }
}

#[test]
fn printf_writes_through_its_own_temporary_target_only() {
    for script in [
        r#"n=before; n=prefix printf 'abc%n!' n; echo "$?:$n""#,
        r#"n=before; n=prefix printf -v v 'abc%n!' n; echo "$?:$n:$v""#,
        r#"n=before; n=prefix printf -v n 'abc%n!' n; echo "$?:$n""#,
        r#"n=before; n=prefix command printf 'xy%n' n; echo "$n""#,
        r#"n=before; n=prefix builtin printf -v n 'abc'; echo "$n""#,
        r#"n=(a b); n=x printf 'abc%n' n; echo "${n[*]}""#,
        r#"n=(a b); n=x printf -v 'n[1]' k; echo "${n[*]}""#,
        r#"n=old; f(){ local -n r=n; n=x printf 'ab%n' r; }; f; echo "$n""#,
        r#"n=before; declare -n ref=n; n=prefix printf 'abc%n' ref; echo "$n""#,
        r#"n=before; f(){ local n=local; n=prefix printf 'abc%n' n; echo "$n"; }; f; echo "$n""#,
        r#"n=before; f(){ printf 'abc%n' n; echo "$n"; }; n=prefix f; echo "$n""#,
        r#"n=before; n=prefix eval 'printf "abc%n" n; echo "$n"'; echo "$n""#,
        r#"n=before; n=prefix eval 'n=other printf "abc%n" n; echo "$n"'; echo "$n""#,
        r#"n=before; n=prefix printf -v 'x[n]' 'abc%n!' n; echo "$n:${x[3]}""#,
        r#"n=before; n=prefix read n <<< 'value'; echo "$n""#,
    ] {
        matches_bash(script, &[]);
    }
}

// Keep both version-specific statuses independent of the host's /bin/bash.
#[test]
fn numeric_overflow_continues_with_a_version_specific_status() {
    for (command, status) in [("printf", 1), ("JSH_PRINTF_COMPAT=5.2 printf", 0)] {
        let actual = run(
            env!("CARGO_BIN_EXE_jsh"),
            command,
            &["%d:%s", "18446744073709551615", "after"],
        );
        assert_eq!(actual.status.code(), Some(status));
        assert_eq!(actual.stdout, b"9223372036854775807:after");
        assert!(!actual.stderr.is_empty());
        assert_eq!(
            String::from_utf8_lossy(&actual.stderr).contains("warning:"),
            status == 0
        );
    }
}

#[test]
fn uppercase_q_quotes_after_slicing_as_in_bash_52() {
    // %Q is version dependent. Keep the 5.2 result even on older Bash hosts.
    let output = run(
        env!("CARGO_BIN_EXE_jsh"),
        "JSH_PRINTF_COMPAT=5.2 printf",
        &[
            r"[%Q][%.2Q][%6.2Q][%-6.2Q][%.0Q][%.Q][%.2q][%.2Q][%.2Q][%.*Q][%*.2Q][%Q]",
            "x y",
            "a b",
            "a b",
            "a b",
            "abc",
            "abc",
            "a b",
            "aé",
            "\na b",
            "2",
            "x y",
            "5",
            "a b",
        ],
    );
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        output.stdout,
        br"[x\ y][a\ ][   a\ ][a\    ][''][][a\][$'a\303'][$'\na'][x\ y][  a\ ]['']"
    );

    let output = run(
        env!("CARGO_BIN_EXE_jsh"),
        r#"printf -v x '%.1s' '雪'; printf '%q|%Q|%.1s|%b' "$x" "$x" "$x" "$x""#,
        &[],
    );
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    assert_eq!(output.stdout, b"$'\\351'|$'\\351'|\xe9|\xe9");
}

#[test]
fn repeated_string_fields_keep_all_bytes_and_fill_missing_values() {
    let values = &["x", "y", "ø", " \n", "", "a%b", "中", "\\n", "z"];
    for format in [
        r"%s\n",
        r#"\?\"\'\%s\%%"#,
        r"%s\0",
        r"[%%:%s]:%s\\\xFF\n",
        r"\u2192%s%s%s%s\000",
        r"%s%d",
        r"%s%!",
        r"%s%.3s",
        r"%% without fields",
    ] {
        let mut args = vec![format];
        args.extend(values);
        matches_bash("printf", &args);
    }
    matches_bash("printf", &["%127d:%128d:%129d", "7", "8", "9"]);
}

#[test]
fn printf_v_stops_at_first_nul_and_stdout_keeps_raw_bytes() {
    for script in [
        r#"printf -v v 'a\0b:%s' c; printf '<%s:%s>' "$?" "$v""#,
        r#"printf -v 'a[2]' '%b' 'x\0y'; printf '<%s:%s>' "$?" "${a[2]}""#,
        r#"printf -v x '%s\0' a b c d e f g h; printf '%s/%s\0%s' "$?" "$x" end"#,
        r#"printf -v x '%c' ''; printf '[%s]' "$x""#,
        r#"readonly x=old; printf -v x new; printf '%s/%s' "$?" "$x""#,
    ] {
        matches_bash(script, &[]);
    }
}

#[test]
fn printf_uses_original_bytes_in_formats_and_quoted_numbers() {
    for script in [
        r#"printf -v x '\xff'; printf "�:$x<%s>%n\\n" abc a d b; echo "$a/$b""#,
        r#"printf -v x '%.2s' 雪; printf -v v "[$x]:%s:$x%%" "$x"; echo "$v""#,
        r#"printf -v x '\xff'; printf "%($x)T" 0"#,
        r#"printf -v x '\xff'; printf '%d:%f:%d' "'$x" "'$x" "'�""#,
        r#"printf -v x '\xc3'; printf -v y '\xa9'; printf '%d' "'$x$y""#,
        r#"printf -v x '\x80'; printf '%*.*s%n' "'$x" "'$x" xyz n; echo "$n""#,
        r#"printf -v x '\xff'; printf "a\\$x\\u03c0%s$x" b"#,
    ] {
        matches_bash(script, &[]);
    }
}

#[test]
fn quoted_numeric_operands_follow_the_character_locale() {
    // The first byte of é is 195, its Unicode code point is 233. Check
    // both number conversions and the width consumed before the string.
    let print = r#"printf '%d:%f:%*s\n' "'é" "'é" "'é" x"#;
    for setup in [
        "LC_ALL=C",
        "LC_ALL=POSIX",
        "LC_ALL= LC_CTYPE=C LANG=C.UTF-8",
        "LC_ALL=C.UTF-8 LC_CTYPE=C",
        "unset LC_ALL; LC_CTYPE=C; LANG=C.UTF-8;",
        "unset LC_ALL; LC_CTYPE=C.UTF-8; LANG=C;",
        "unset LC_ALL LC_CTYPE; LANG=POSIX;",
        "unset LC_ALL LC_CTYPE LANG;",
    ] {
        // A command prefix must leave the next printf's locale intact.
        matches_bash(&format!("{setup} {print}; {print}"), &[]);
    }
}

#[test]
fn shell_quoting_honors_the_character_locale_and_byte_precision() {
    for setup in [
        "LC_ALL=C",
        "LC_ALL=POSIX",
        "LC_ALL= LC_CTYPE=C LANG=C.UTF-8",
        "LC_ALL=C.UTF-8 LC_CTYPE=C",
        "unset LC_ALL; LC_CTYPE=C;",
    ] {
        let script = format!(
            r#"{setup} printf -v x '[%q][%q][%q]%n' '雪 雪' $'\t中\n' "a'b😀" n; printf '%s:%s:%q' "$x" "$n" '雪 雪'"#
        );
        matches_bash(&script, &[]);
    }
    // A standalone invocation must consult the inherited locale too.
    let actual = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args([
            "--norc",
            "-c",
            r#"printf '[%Q][%.4Q][%.4q][%q]' '雪' '12雪' '12雪' '雪 雪'"#,
        ])
        .env_clear()
        .env("LC_ALL", "C")
        .output()
        .unwrap();
    assert!(
        actual.status.success() && actual.stderr.is_empty(),
        "{actual:?}"
    );
    assert_eq!(
        actual.stdout,
        br"[$'\351\233\252'][$'12\351\233'][$'12][$'\351\233\252 \351\233\252']"
    );
}

#[test]
fn printf_reports_closed_stdout_and_keeps_format_error_prefix() {
    for script in [
        "printf '%s' x >&-",
        "printf '%s' '' >&-",
        "printf '%s' x >&-; printf 'restored:%s' \"$?\"",
        "printf '%9000s' x >&-",
        "printf -v value ok >&-; printf '%s/%s' \"$?\" \"$value\"",
        "printf 'prefix:%s:%!' value",
    ] {
        matches_bash(script, &[]);
    }
    if std::path::Path::new("/dev/full").exists() {
        matches_bash("printf '%9000s' x >/dev/full", &[]);
    }
}

#[test]
fn count_conversion_stores_bytes_per_pass_in_shell_variables() {
    for script in [
        r#"printf 'é\0中\n%s%n|%q%n.' abc a 'x y' b; echo "|$?:$a:$b""#,
        r#"printf 'hi%n:%s%n.' a b c d e f; echo "|$?:$a:$c:$d:$f""#,
        r#"printf 'hi%4n:%s%*n.' a b 10 c; echo "|$?:$a:$c""#,
        r#"printf 'abc%nz' ''; printf 'x%n.'; printf '|%s\n' "$?""#,
        r#"printf '%b%n' 'a\0b' a; echo "|$?:$a""#,
        r#"printf -v x 'a\0b%n' n; echo "|$?:$x:$n""#,
        r#"printf -v x 'abc%nz' x; echo "|$?:$x""#,
        r#"x=old; printf -v x 'abc%nz' 'bad!'; echo "|$?:$x""#,
        r#"readonly z=z; printf 'abc%nz' z; echo "|$?:$z""#,
        r#"a=(ab xy); printf 'abc%nz' a; echo "|$?:${a[*]}""#,
        r#"a=(ab xy); printf 'abc%nz' 'a[1]'; echo "|$?:${a[*]}""#,
        r#"f() { local n; printf '123%n' n; echo "$n"; }; n=outer; f; echo "$n""#,
        r#"printf 'abc%n' n >&-; echo "|$?:$n""#,
        r#"printf '%9000s%n' abc n >/dev/null; echo "$n""#,
        r#"printf '%%n\n%s%04n' abc count"#,
        r#"printf 'abc%n' count"#,
    ] {
        matches_bash(script, &[]);
    }
}

#[test]
fn bad_dynamic_fields_keep_numeric_prefix_and_continue() {
    for args in [
        &["[%*s][%s]", "6x", "abc", "tail"][..],
        &["[%.*s][%s]", "bad", "abc", "tail"],
        &["[%*.*s]", "-6x", "2x", "abc"],
        &["[%.*s]", "2x", "abc", "1", "xyz"],
    ] {
        matches_bash("printf", args);
    }
}

#[test]
fn variable_receives_output_before_a_bad_conversion_but_not_on_limit_failure() {
    for script in [
        r#"v=old; printf -v v 'x%n%!' a; echo "$?:$a:$v""#,
        r#"v=old; printf -v v 'abc%'; echo "$?:$v""#,
        r#"v=old; printf -v v 'abc%*' 2; echo "$?:$v""#,
        r#"v=old; printf -v v '%!'; echo "$?:$v""#,
        r#"v=old; printf -v v 'abc\0def%!'; echo "$?:$v""#,
    ] {
        matches_bash(script, &[]);
    }
    let limited = run(
        env!("CARGO_BIN_EXE_jsh"),
        r#"v=old; printf -v v 'abc%1048577s' x; echo "$?:$v""#,
        &[],
    );
    assert_eq!(limited.stdout, b"1:old\n");
    assert!(!limited.stderr.is_empty());
}

#[test]
fn readonly_count_under_errexit_stops_before_more_output_or_assignment() {
    for script in [
        r#"set -e; readonly n=x; printf 'abc%n.tail' n; echo unexpected"#,
        r#"set -e; readonly n=x; trap 'echo ERR' ERR; trap 'echo EXIT-$?' EXIT; if printf 'abc%n.tail' n; then echo unexpected; fi; echo after"#,
        r#"set -e; readonly n=x; v=old; trap 'echo EXIT-$?-$v' EXIT; printf -v v 'abc%n.tail' n || echo fallback; echo after"#,
    ] {
        matches_bash(script, &[]);
    }
}

#[test]
fn quoted_indexed_printf_preserves_order_bytes_and_last_argument() {
    for script in [
        r#"a=('x y' '' '*' '?' '中' '%' '\n' '-x' 'last value'); printf '%s\n' "${a[@]}"; echo "$?:$_""#,
        r#"a=(a b c d e f g h i); unset 'a[2]'; a[1000000]=tail; printf '[%%:%s]:%s\0' "${a[@]}"; echo "$_""#,
        r#"a=(a b c d e f g ''); readonly -a a; declare -n ref=a; printf "<%s>" "${ref[@]}"; echo "|$_""#,
        r#"a=(a b c d e f g h); trap 'a[2]=new' DEBUG; printf %s "${a[@]}""#,
        r#"a=(a b c d e f g h); printf '%s\n' "${a[@]}" | cat"#,
        r#"a=(); printf '<%s>' "${a[@]}"; echo "$_""#,
    ] {
        matches_bash(script, &[]);
    }
}

#[test]
fn quoted_indexed_printf_respects_dispatch_options_and_errors() {
    for script in [
        r#"a=(a b c d e f g h); printf() { echo "function:$#:$2"; }; printf '%s' "${a[@]}""#,
        r#"a=(a b c d e f g h); set -x; printf '%s' "${a[@]}""#,
        r#"a=(a b c d e f g h); a=tmp printf '%s' "${a[@]}""#,
        r#"a=(a b c d e f g h); printf -v a '%s' "${a[@]}"; echo "$a""#,
        r#"a=(a b c d e f g h); printf '%s%n' "${a[@]}"; echo "$b$d$f$h""#,
        r#"a=(a b c d e f g h); printf '-%s' "${a[@]}""#,
        r#"a=(a b c d e f g h); printf '%s%!' "${a[@]}""#,
        r#"a=(a b c d e f g h); printf '%s' "${a[@]}" >/dev/null; echo "$?:$_""#,
        r#"a=(a b c d e f g h); { printf '%s' "${a[@]}"; } >&-; echo "$?""#,
    ] {
        matches_bash(script, &[]);
    }
}

#[test]
fn mapfile_printf_streams_past_the_output_buffer() {
    matches_bash(
        r#"mapfile -t a < <(printf '  line %s \\*\n' {1..5000}); printf '%s\n' "${a[@]}""#,
        &[],
    );
}

#[test]
fn byte_valued_printf_targets_survive_direct_expansion_and_reassignment() {
    for script in [
        r#"printf -v x '%.1s%n|' '你好' n; echo "$?:$n:$x""#,
        r#"printf -v x '%.2s' '你好'; echo "$x" '�' "$x"; printf '%s:%c:%s' "$x" "$x" '�'"#,
        r#"printf -v x '%.1s' '雪'; printf -v y 'a%s%s%n' "$x" "$x" n; echo "$y:$n""#,
        r#"printf -v x '\377'; echo -e "x\n$x"; x='�'; echo "$x""#,
        r#"printf -v x '\377'; printf '%.1s|%s|%c|' "$x" "$x" "$x"; unset x; echo "$x""#,
        r#"printf -v x '%.1s' '雪'; f(){ local x=other; echo "$x"; }; f; echo "$x""#,
        r#"printf -v x '%.1s' '雪'; command printf '%s' "$x"; builtin echo "$x""#,
        r#"printf -v x '%.1s' '雪'; printf '%s' "$x" | cat; echo $x"#,
        r#"printf -v x '\377'; y=$x; z="$y"; x=$x; echo "$x:$z"; exec /usr/bin/printf '%s' "$y""#,
        r#"printf -v x '\377'; printf "$x"; echo "$x""$x" a"$x"b; /usr/bin/printf '%s' -"$x""#,
        r#"printf -v x '\377\0abc'; /usr/bin/printf '%s\n' "$x"; export x; /usr/bin/printenv x"#,
    ] {
        matches_bash(script, &[]);
    }
}

#[test]
fn time_conversions_allow_nested_literals_and_keep_the_numeric_prefix() {
    for script in [
        r#"TZ=UTC printf '[%(%Y-%m-%d (%Z))T] %s\n' 0 one 86400 two"#,
        r#"TZ=UTC printf -v out '[%*.*((%Y (%H:%M:%S)))T]%n' -24 18 123abc n; echo "$?:$n:$out""#,
        r#"TZ=UTC printf '[%(%Y-%m-%d (%H:%M:%S))T]' 123abc -55x 08 0x10 3600"#,
        r#"TZ=UTC printf -v out '[%(%Y-%m-%d (%H:%M:%S))T]%n' 9223372036854775807 n; echo "$?:$n:$out""#,
    ] {
        matches_bash(script, &[]);
    }
}

#[test]
fn apostrophe_flag_keeps_width_and_count_semantics() {
    matches_bash("printf", &["[%'d][%'09u][%'+.3f]", "123456", "42", "2.5"]);
    matches_bash("printf", &["%'*.*s:%'q", "-5", "3", "abcdef", "a b"]);
    matches_bash(r#"printf -v out "[%'d]%'n" 1234 n; echo "$?:$n:$out""#, &[]);
    // A count conversion must never take the stateless path.
    matches_bash(r#"printf "xx%'n" result"#, &[]);
}

#[test]
fn escaped_unicode_respects_printf_locale_in_formats_and_arguments() {
    for locale in ["C", "POSIX", "C.UTF-8"] {
        let command = format!("LC_ALL={locale} printf");
        let escape = r"\u7fZ\u0080\u00e9\U000096ea\U0001f642\xff";
        matches_bash(&command, &[escape]);
        matches_bash(&command, &["[%b][%*.*b]", escape, "20", "8", escape]);
        matches_bash(
            &command,
            &[r"%s\u00e9", "a", "b", "c", "d", "e", "f", "g", "h"],
        );
        matches_bash(
            &format!(r#"{command} -v value '%b%n!' '\u00e9\U0001f642' n; echo "$?:$n:$value""#),
            &[],
        );
    }
    matches_bash(
        r#"LC_ALL=C; a=(a b c d e f g h); printf '%s\u96ea' "${a[@]}""#,
        &[],
    );
}

#[test]
fn missing_escape_digits_warn_without_aborting_or_consuming_the_next_field() {
    for escape in [r"\x", r"\u", r"\U"] {
        let format = format!("{escape}%s");
        matches_bash("printf", &[&format, "a", "b", "c", "d", "e", "f", "g", "h"]);
        matches_bash("printf", &["[%b][%4.1b]", escape, escape]);
        matches_bash("echo", &["-ne", escape]);
    }
    matches_bash(
        r#"printf -v out '%b:%b%n!' '\xg' '\u?' n; echo "$?:$n:$out""#,
        &[],
    );
    matches_bash(
        r#"printf '%b%n:%b%n:%s' '雪\0a' x 'b\c\U' y later; echo "$?:$x:$y""#,
        &[],
    );
}
