//! Directory variables are opt-in and used only after a normal cd fails.
use std::fs;
use std::process::Command;

fn check(options: &[&str], command: &str, expected: &str, diagnostic: Option<&str>) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    for dir in [
        "real/sub",
        "with space",
        "plain",
        "search/plain",
        "search/other",
    ] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    std::os::unix::fs::symlink("real/sub", root.join("link")).unwrap();
    fs::write(root.join("file"), "").unwrap();
    let script = format!(r#"OLDPWD=keep; PROJECT=link; {command}; echo "$?:$PWD:$OLDPWD""#);
    let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .arg("--norc")
        .args(options)
        .args(["-c", &script])
        .env_clear()
        .env("HOME", &root)
        .env("LANG", "C.UTF-8")
        .env("PATH", "/bin:/usr/bin")
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(output.status.success(), "{script}: {output:?}");
    let stdout = String::from_utf8(output.stdout)
        .unwrap()
        .replace(root.to_str().unwrap(), ".");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(stdout, expected, "{script}: {stderr}");
    if let Some(message) = diagnostic {
        assert!(stderr.contains(message), "{script}: {stderr}");
    } else {
        assert!(stderr.is_empty(), "{script}: {stderr}");
    }
}

const ENABLED: &[&str] = &["-O", "cdable_vars"];

#[test]
fn directory_variables_require_an_enabled_option() {
    for options in [&[][..], &["-O", "cdable_vars", "+O", "cdable_vars"]] {
        check(options, "cd PROJECT", "1:.:keep\n", Some("cd: PROJECT:"));
    }
    check(
        ENABLED,
        "shopt -u cdable_vars; cd PROJECT",
        "1:.:keep\n",
        Some("cd: PROJECT:"),
    );
    check(
        &[],
        "shopt -s cdable_vars; cd PROJECT",
        "link\n0:./link:.\n",
        None,
    );
}

#[test]
fn cdpath_and_real_directories_win_over_variables() {
    check(ENABLED, "plain=link; cd plain", "0:./plain:.\n", None);
    check(
        ENABLED,
        "CDPATH=search; plain=link; cd plain",
        "./search/plain\n0:./search/plain:.\n",
        None,
    );
    check(ENABLED, "file=link; cd file", "link\n0:./link:.\n", None);
}

#[test]
fn variable_values_are_literal_single_paths_with_logical_or_physical_resolution() {
    check(
        ENABLED,
        "PROJECT='with space' cd PROJECT",
        "with space\n0:./with space:.\n",
        None,
    );
    check(ENABLED, "cd -P PROJECT", "link\n0:./real/sub:.\n", None);
    check(
        ENABLED,
        "PROJECT=link/..; cd -L PROJECT",
        "link/..\n0:.:.\n",
        None,
    );
    check(
        ENABLED,
        "declare -n REF=PROJECT; cd REF",
        "link\n0:./link:.\n",
        None,
    );
}

#[test]
fn no_second_lookup_or_implicit_home_or_oldpwd_substitution() {
    for command in [
        "CDPATH=search; NAME=other; cd NAME",
        "NAME=PROJECT; cd NAME",
    ] {
        check(ENABLED, command, "1:.:keep\n", Some("cd: NAME:"));
    }
    check(
        ENABLED,
        "HOME=PROJECT; cd",
        "1:.:keep\n",
        Some("cd: PROJECT:"),
    );
    check(
        ENABLED,
        "OLDPWD=PROJECT; cd -",
        "1:.:PROJECT\n",
        Some("cd: PROJECT:"),
    );
    check(
        ENABLED,
        "NAME=file; cd NAME",
        "1:.:keep\n",
        Some("cd: NAME: Not a directory"),
    );
}

#[test]
fn directory_stack_resolves_variables_only_when_changing_directory() {
    check(
        ENABLED,
        "pushd PROJECT",
        "link\n~/link ~\n0:./link:.\n",
        None,
    );
    check(
        ENABLED,
        "pushd -n PROJECT; PROJECT=plain; popd",
        "~ PROJECT\nplain\n~/plain\n0:./plain:.\n",
        None,
    );
}
