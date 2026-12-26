use std::process::Command;

fn run(script: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    for sub in ["lib", "alt"] {
        std::fs::create_dir(dir.path().join(sub)).unwrap();
    }
    for name in ["lib/part", "part", "alt/part", "alt/-part"] {
        std::fs::write(
            dir.path().join(name),
            r#"echo "${BASH_SOURCE[0]}|$1"; return 7"#,
        )
        .unwrap();
    }
    let result = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .env_clear()
        .env("PATH", "lib:/bin:/usr/bin")
        .env("LC_ALL", "C")
        .args(["--norc", "-c", script])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert!(result.stderr.is_empty(), "{result:?}");
    String::from_utf8(result.stdout).unwrap()
}

#[test]
fn source_explicit_path_is_scoped_and_does_not_fall_back() {
    let out = run(r#"
set -- caller
source -p alt part 'a b'
echo "$?:$1"
. -p missing part 2>/dev/null
echo status=$?
. -palt -- -part
source part
echo "$?:$1"
"#);
    assert_eq!(
        out,
        "alt/part|a b\n7:caller\nstatus=1\nalt/-part|caller\nlib/part|caller\n7:caller\n"
    );
}

#[test]
fn empty_source_search_preserves_the_selected_path_spelling() {
    let out = run(r#"
PATH=''
source part modern
JSH_EXEC_COMPAT=5.2
. part legacy
source -p '' part explicit
unset PATH JSH_EXEC_COMPAT
. part unset
PATH=''
shopt -u sourcepath
source part disabled
:
"#);
    assert_eq!(
        out,
        "./part|modern\npart|legacy\n./part|explicit\npart|unset\npart|disabled\n"
    );
}

#[test]
fn compgen_replaces_array_with_matches_and_clears_on_miss() {
    let out = run(r#"
hits=(stale)
compgen -V hits -W 'red rose red blue' -P pre -S suf r
echo "$?:${hits[*]}"
compgen -Vhits -W abc z
echo "$?:${#hits[@]}"
declare -n ref=hits
compgen -V ref -W "'a b' c"
echo "$?:${#hits[@]}:${hits[0]}"
"#);
    assert_eq!(out, "0:preredsuf prerosesuf preredsuf\n1:0\n0:2:a b\n");
}

#[test]
fn read_uppercase_e_supports_redirected_raw_input() {
    let out = run(r#"read -Er first last <<< 'a\b c d'; echo "$first:$last""#);
    assert_eq!(out, "a\\b:c d\n");
}

#[test]
fn failed_compgen_write_preserves_match_status_and_restores_stdout() {
    if std::path::Path::new("/dev/full").exists() {
        assert_eq!(
            run("compgen -W 'abc def' >/dev/full 2>&1; echo status=$?"),
            "status=0\n"
        );
    }
}
