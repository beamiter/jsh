#![cfg(feature = "ai")]
use jagent::AgentSession;
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

fn private_dir(path: &Path) {
    fs::create_dir_all(path).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}
fn checkpoint(path: &Path, origin: &Path, id: &str) {
    let mut session = AgentSession::new(4);
    session
        .submit_user("SECRET_GOAL_NOT_FOR_LIST_OUTPUT")
        .unwrap();
    let bytes = serde_json::to_vec(
        &serde_json::json!({"version":1,"id":id,"origin_cwd":origin,"cwd":origin,
        "snapshot":session.snapshot().unwrap().to_json().unwrap()}),
    )
    .unwrap();
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}
fn run(home: &Path, cwd: &Path, command: &str) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["-c", command])
        .current_dir(cwd)
        .env_clear()
        .env("HOME", home)
        .env("PATH", "/usr/bin:/bin")
        .env("JSH_AI_ENABLED", "0")
        .output()
        .unwrap()
}
#[test]
fn fresh_shell_discovers_unknown_checkpoint_without_ai_config_or_transcript_and_keeps_resume_fence()
{
    let root = tempfile::tempdir().unwrap();
    private_dir(root.path());
    let home = root.path().join("home");
    let project = root.path().join("project");
    private_dir(&home);
    private_dir(&project);
    let states = home.join(".jsh/agents");
    private_dir(&states);
    checkpoint(&states.join("remembered.json"), &project, "remembered");
    let before = fs::read(states.join("remembered.json")).unwrap();
    let output = run(&home, &project, "agent --list --json");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let listed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        listed,
        serde_json::json!({"snapshot_only":true,"sessions":[{"id":"remembered","state":"awaiting_model"}]})
    );
    assert!(!String::from_utf8_lossy(&output.stdout).contains("SECRET_GOAL"));
    assert!(output.stderr.is_empty());
    assert_eq!(fs::read(states.join("remembered.json")).unwrap(), before);
    let other = root.path().join("other");
    private_dir(&other);
    let output = run(&home, &other, "agent --list --json");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()["sessions"],
        serde_json::json!([])
    );
    let text = run(&home, &project, "agent --list");
    assert!(text.status.success());
    assert!(String::from_utf8_lossy(&text.stdout).contains("remembered\tawaiting_model"));
    // Explicit resume retains the old AI-configuration and lease boundaries;
    // discovery itself never restores/rearms or sends a provider request.
    let resume = run(&home, &project, "agent --resume remembered");
    assert!(!resume.status.success());
    assert_eq!(fs::read(states.join("remembered.json")).unwrap(), before);
}
#[test]
fn absent_discovery_does_not_create_agent_storage_or_migrate_shell_snapshots() {
    let root = tempfile::tempdir().unwrap();
    private_dir(root.path());
    let home = root.path().join("home");
    private_dir(&home);
    let output = run(&home, root.path(), "agent --list --json");
    assert!(output.status.success());
    assert!(!home.join(".jsh/agents").exists());
    assert!(!home.join(".jsh/sessions").exists());
}

#[test]
fn listing_legacy_only_home_leaves_both_storage_roots_unchanged() {
    fn inventory(root: &Path) -> Vec<(std::path::PathBuf, Vec<u8>)> {
        fn visit(root: &Path, path: &Path, rows: &mut Vec<(std::path::PathBuf, Vec<u8>)>) {
            if !path.exists() {
                return;
            }
            for entry in fs::read_dir(path).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    rows.push((path.strip_prefix(root).unwrap().to_owned(), vec![]));
                    visit(root, &path, rows);
                } else {
                    rows.push((
                        path.strip_prefix(root).unwrap().to_owned(),
                        fs::read(&path).unwrap(),
                    ));
                }
            }
        }
        let mut rows = vec![];
        visit(root, root, &mut rows);
        rows.sort();
        rows
    }
    let root = tempfile::tempdir().unwrap();
    private_dir(root.path());
    let home = root.path().join("home");
    private_dir(&home);
    private_dir(&home.join(".rsh/sessions"));
    fs::write(
        home.join(".rsh/sessions/legacy.json"),
        b"private legacy sentinel",
    )
    .unwrap();
    let before = inventory(&home);
    let output = run(&home, root.path(), "agent --list --json");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        inventory(&home),
        before,
        "listing must not trigger legacy data migration"
    );
}
