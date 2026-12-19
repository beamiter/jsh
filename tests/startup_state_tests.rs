//! End-to-end checks for environment import and scalar writes.
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::symlink;
use std::process::Command;

fn jsh(script: &str) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jsh"));
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", "/")
        .args(["--norc", "-c", script]);
    cmd
}

#[test]
fn same_directory_preserves_logical_pwd_and_an_invalid_one_is_replaced() {
    let root = tempfile::tempdir().unwrap();
    let physical = root.path().canonicalize().unwrap().join("physical");
    let logical = root.path().join("logical");
    std::fs::create_dir(&physical).unwrap();
    symlink(&physical, &logical).unwrap();

    for (pwd, expected) in [
        (physical.as_path(), &physical),
        (logical.as_path(), &logical),
        (root.path(), &physical),
    ] {
        let out = jsh(r#"echo "$HOSTNAME:$SHLVL:$PWD"; printenv PWD"#)
            .env("PWD", pwd)
            .env("HOSTNAME", "fixture")
            .env("SHLVL", "7")
            .current_dir(&physical)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert!(out.stderr.is_empty(), "{out:?}");
        let path = expected.display();
        assert_eq!(out.stdout, format!("fixture:8:{path}\n{path}\n").as_bytes());
    }
}

#[test]
fn an_unrepresentable_inherited_value_is_removed_by_an_unexported_write() {
    let out = jsh("printenv OPAQUE; OPAQUE=local; OPAQUE+=2; printenv OPAQUE || echo absent")
        .env("OPAQUE", OsStr::from_bytes(b"raw\xff"))
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
    assert_eq!(out.stdout, b"raw\xff\nabsent\n");
}

#[test]
fn repeated_writes_preserve_attributes_and_the_exported_outer_scope() {
    let out = jsh(r#"
        v=aa; v=bb; v+=c
        declare -n ref=v; ref+=D
        arr=(a b); arr+=Q
        declare -u upper=abc; upper=xyz; upper+=w
        echo "$v:${arr[*]}:$upper"
        export x=10
        f() { local +x x=4; x+=2; ((x+=3)); echo "$x"; printenv x; }
        f
        echo "$x"
        set -a; v=exported; printenv v
    "#)
    .output()
    .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
    assert_eq!(out.stdout, b"bbcD:aQ b:XYZW\n45\n10\n10\nexported\n");
}

#[test]
fn prompt_escapes_use_the_live_host_and_preserve_an_inherited_hostname() {
    let uname = Command::new("uname").arg("-n").output().unwrap();
    assert!(uname.status.success(), "{uname:?}");
    let host = std::str::from_utf8(&uname.stdout)
        .unwrap()
        .trim_end_matches('\n');
    let short = host.split('.').next().unwrap();
    for inherited in [None, Some("provided.example")] {
        let mut cmd = jsh(r#"fmt='\h|\H'; echo "${fmt@P}|$HOSTNAME""#);
        if let Some(value) = inherited {
            cmd.env("HOSTNAME", value);
        }
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{out:?}");
        assert!(out.stderr.is_empty(), "{out:?}");
        let expected = format!("{short}|{host}|{}\n", inherited.unwrap_or(host));
        assert_eq!(out.stdout, expected.as_bytes());
    }
}
