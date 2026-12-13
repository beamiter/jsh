use std::process::Command;

fn run(script: &str) -> (String, String, i32) {
    let home = tempfile::tempdir().expect("isolated workflow home");
    let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["--norc", "-c", script])
        .env("HOME", home.path())
        .output()
        .expect("run jsh");
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
        output.status.code().unwrap_or(-1),
    )
}

#[test]
fn workflow_builtin_lists_and_shows_the_shared_registry() {
    let (list, error, status) = run("workflow list");
    assert_eq!(status, 0, "{error}");
    assert!(list.contains("http-serve"), "{list}");

    let (show, error, status) = run("wf show http-serve");
    assert_eq!(status, 0, "{error}");
    assert!(show.contains("python3 -m http.server {{port}}"), "{show}");
    assert!(show.contains("port"), "{show}");
}

#[test]
fn a_script_keeps_the_startup_workflow_directory_across_home_and_cwd_changes() {
    let root = tempfile::tempdir().unwrap();
    for (name, value) in [("initial", "original"), ("other", "replacement")] {
        let dir = root.path().join(name).join(".jsh/workflows");
        std::fs::create_dir_all(&dir).unwrap();
        let workflow = serde_json::json!({
            "name": "http-serve", "description": "local override",
            "command": format!("echo {value}"),
        });
        std::fs::write(dir.join("local.json"), workflow.to_string()).unwrap();
    }
    let result = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args([
            "--norc",
            "-c",
            "cd other && export HOME=$PWD && wf render http-serve",
        ])
        .current_dir(root.path())
        .env("HOME", root.path().join("initial"))
        .env_remove("JSH_SESSION_ID")
        .output()
        .unwrap();
    assert!(
        result.status.success() && result.stderr.is_empty(),
        "{result:?}"
    );
    assert_eq!(result.stdout, b"echo original\n");
}

#[test]
fn workflow_render_fills_defaults_and_overrides_without_executing() {
    let (output, error, status) = run("workflow render http-serve port=9090");
    assert_eq!(status, 0, "{error}");
    assert_eq!(output, "python3 -m http.server 9090\n");
}

#[test]
fn workflow_render_refuses_missing_and_unknown_parameters() {
    let (_, missing, status) = run("workflow render tar-compress output=archive");
    assert_eq!(status, 2);
    assert!(missing.contains("missing value for 'input'"), "{missing}");

    let (_, unknown, status) = run("workflow render http-serve typo=1");
    assert_eq!(status, 2);
    assert!(unknown.contains("no parameter 'typo'"), "{unknown}");

    let (_, duplicate, status) = run("workflow render http-serve port=1 port=2");
    assert_eq!(status, 2);
    assert!(duplicate.contains("duplicate value"), "{duplicate}");
}
