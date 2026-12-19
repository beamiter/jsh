use jsh::cli::{parse_from, run, ParseResult};
use jsh::parser::{cache_clear, cache_stats};
use std::process::Command;

#[test]
fn checking_a_command_does_not_fill_the_interactive_parse_cache() {
    cache_clear();
    let ParseResult::Run(invocation) =
        parse_from(["jsh", "--check", "-c", "exit 91; echo never"]).unwrap()
    else {
        panic!("expected a shell invocation")
    };
    assert_eq!(run(invocation), 0);
    assert_eq!(cache_stats().unwrap().entries, 0);
}

#[test]
fn check_preserves_file_and_command_diagnostics_for_late_errors() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("program.jsh");
    for (ending, message) in [
        ("echo 'open", "incomplete input"),
        (")", "syntax error: unexpected token RParen"),
    ] {
        let source = format!("{}{ending}", "echo ignored\n".repeat(512));
        std::fs::write(&path, &source).unwrap();
        let command = Command::new(env!("CARGO_BIN_EXE_jsh"))
            .args(["-n", "-c", &source])
            .output()
            .unwrap();
        let file = Command::new(env!("CARGO_BIN_EXE_jsh"))
            .arg("--check")
            .arg(&path)
            .output()
            .unwrap();
        assert_eq!(command.status.code(), Some(2));
        assert_eq!(file.status.code(), Some(2));
        assert!(command.stdout.is_empty() && file.stdout.is_empty());
        assert_eq!(command.stderr, format!("jsh: {message}\n").as_bytes());
        assert_eq!(
            file.stderr,
            format!("jsh: {}: {message}\n", path.display()).as_bytes()
        );
    }
}
