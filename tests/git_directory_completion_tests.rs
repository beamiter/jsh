//! End-to-end Tab queries in a repository other than the shell's cwd.
//! The input lines are passed to debug-completion and never executed.
use std::fs;
use std::process::Command;

#[test]
fn git_directory_completion_uses_target_refs_and_relative_paths() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let repo = root.join("projects/with spaces");
    fs::create_dir_all(&repo).unwrap();
    let run = |program: &str, args: &[&str]| {
        let output = Command::new(program)
            .args(args)
            .current_dir(root)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("LC_ALL", "C.UTF-8")
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let git = |args: &[&str]| {
        run("git", &[&["-C", "projects/with spaces"], args].concat());
    };
    git(&["init", "-q", "-b", "main", "--template="]);
    git(&[
        "-c",
        "user.name=fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "test",
    ]);
    git(&["branch", "topic/it's$work;demo"]);
    git(&["tag", "topic/it's$work;demo"]);
    git(&["remote", "add", "team$west", "../unused.git"]);
    git(&["remote", "add", "--", "--all", "../unused.git"]);
    git(&["config", "core.fsmonitor", "touch probe-ran; exit 1"]);
    fs::create_dir(root.join("-repo")).unwrap();
    fs::write(repo.join("--dry-run"), "").unwrap();
    fs::write(repo.join("topicfile"), "").unwrap();
    fs::write(repo.join("target $file"), "").unwrap();
    fs::write(root.join("target-wrong-directory"), "").unwrap();

    for (line, expected) in [
        ("git -C projects -C wi", "with\\ spaces/"),
        ("git -C -re", "-repo/"),
        (
            r"git -C projects/with\ spaces remote get-url ",
            r"team\$west",
        ),
        (r"git -C projects/with\ spaces add -- -", "--dry-run"),
        (r"git -C projects/with\ spaces checkout -- top", "topicfile"),
        (
            r"git -C projects/with\ spaces branch -d -- top",
            r"topic/it\'s\$work\;demo",
        ),
        (
            r"git -C projects/with\ spaces tag -d -- top",
            r"topic/it\'s\$work\;demo",
        ),
        (
            r#"git -C projects -C "with spaces" switch top"#,
            r"topic/it\'s\$work\;demo",
        ),
        (r"git -C projects/with\ spaces push -u te", r"team\$west"),
        (
            r"git -C projects/with\ spaces branch -d ",
            r"topic/it\'s\$work\;demo",
        ),
        (
            r"git -C projects/with\ spaces tag -d ",
            r"topic/it\'s\$work\;demo",
        ),
        (r"git -C projects/with\ spaces add tar", r"target\ \$file"),
        (
            r"git -C projects/with\ spaces checkout -- tar",
            r"target\ \$file",
        ),
    ] {
        let script = format!("debug-completion '{line}'");
        let output = run(env!("CARGO_BIN_EXE_jsh"), &["--norc", "-c", &script]);
        assert!(output.contains("count:  1\n"), "{output}");
        assert!(
            output.lines().any(|s| s.trim_start().starts_with(expected)),
            "{output}"
        );
    }
    let output = run(
        env!("CARGO_BIN_EXE_jsh"),
        &[
            "--norc",
            "-c",
            r"debug-completion 'git -C projects/with\ spaces add '",
        ],
    );
    assert!(output.contains("  ./--dry-run  "), "{output}");
    assert!(!output.contains("  --dry-run  "), "{output}");

    for (setup, dir) in [
        ("cd 'projects/with spaces'", "~+"),
        ("cd 'projects/with spaces'; cd ../..", "~-"),
    ] {
        let script = format!("{setup}; debug-completion 'git -C {dir} switch top'");
        let output = run(env!("CARGO_BIN_EXE_jsh"), &["--norc", "-c", &script]);
        assert!(output.contains(r"topic/it\'s\$work\;demo"), "{output}");
    }
    assert!(!repo.join("probe-ran").exists());
}
