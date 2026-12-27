use std::process::Command;

fn run(script: &str) -> (String, String, i32) {
    let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .arg("-c")
        .arg(script)
        .output()
        .expect("run jsh");
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
        output.status.code().unwrap_or(-1),
    )
}

#[test]
fn formerly_missing_value_commands_have_reachable_help() {
    let (output, error, status) = run("help def; help reverse");

    assert_eq!(status, 0, "{error}");
    assert!(output.contains("def ::"), "{output}");
    assert!(output.contains("reverse ::"), "{output}");
}

#[test]
fn every_catalog_command_is_reachable_through_help() {
    let commands = jsh::command_catalog::all_names()
        .iter()
        .map(|name| {
            assert!(!name.contains('\''));
            format!("help '{name}' >/dev/null")
        })
        .collect::<Vec<_>>()
        .join("; ");
    let (output, error, status) = run(&format!("set -e; {commands}"));

    assert_eq!(status, 0, "stdout: {output}\nstderr: {error}");
}

#[test]
fn compgen_builtin_discovers_value_commands_without_signatures_gap() {
    let (output, error, status) = run("compgen -A builtin def; compgen -A builtin reve");

    assert_eq!(status, 0, "{error}");
    let candidates: Vec<&str> = output.lines().collect();
    assert!(candidates.contains(&"def"), "{output}");
    assert!(candidates.contains(&"reverse"), "{output}");
}

#[test]
fn catalog_names_are_stable_and_context_routes_remain_external_by_default() {
    let names = jsh::command_catalog::all_names();
    assert!(names.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(names.contains(&"ls"));
    assert!(names.contains(&"ps"));
    assert!(!jsh::command_catalog::is_builtin("ls"));
    assert!(!jsh::command_catalog::is_builtin("ps"));
}

#[test]
fn classic_help_keeps_usage_and_record_schema_is_shared() {
    let (text, error, status) = run("help cd");
    assert_eq!(status, 0, "{error}");
    assert!(text.contains("Usage: cd [-] [dir]"), "{text}");
    assert!(text.contains("previous directory"), "{text}");

    let (classic, error, status) = run("help -r cd");
    assert_eq!(status, 0, "{error}");
    let (pipeline, error, status) = run("help -r cd | to-json");
    assert_eq!(status, 0, "{error}");
    let classic: serde_json::Value = serde_json::from_str(&classic).unwrap();
    let pipeline: serde_json::Value = serde_json::from_str(&pipeline).unwrap();
    assert_eq!(classic, pipeline[0]);
    assert_eq!(classic["canonical_name"], "cd");
    assert_eq!(classic["usage"], "cd [-] [dir]");

    let (signed, error, status) = run("help -r each");
    assert_eq!(status, 0, "{error}");
    let signed: serde_json::Value = serde_json::from_str(&signed).unwrap();
    assert_eq!(signed["canonical_name"], "each");
    assert_eq!(signed["value_route"], "always");
    assert_eq!(signed["signature"]["name"], "each");
}

#[test]
fn help_completion_includes_typed_user_functions() {
    let (output, error, status) = run("def catalog_user_fn [value:string] {|value| $value }; \
         debug-completion help catalog_user");
    assert_eq!(status, 0, "{error}");
    assert!(output.contains("catalog_user_fn"), "{output}");
}

#[test]
fn command_lookup_reports_typed_user_functions() {
    let (output, error, status) = run("def catalog_user_fn [value:string] {|value| $value }; \
         catalog_user_fn example; type -t catalog_user_fn; command -v catalog_user_fn; \
         command -V catalog_user_fn; hash catalog_user_fn");
    assert_eq!(status, 0, "{error}");
    assert_eq!(
        output,
        "example\nfunction\ncatalog_user_fn\ncatalog_user_fn is a typed function\n"
    );
    assert!(error.is_empty(), "{error}");
}

#[test]
fn user_defined_record_help_has_one_schema_on_both_routes() {
    let definition = "def catalog_user_fn [value:string rest...:int] \
                      {|value, rest| $value }";
    let (classic, error, status) = run(&format!("{definition}; help -r catalog_user_fn"));
    assert_eq!(status, 0, "{error}");
    let (pipeline, error, status) =
        run(&format!("{definition}; help -r catalog_user_fn | to-json"));
    assert_eq!(status, 0, "{error}");

    let classic: serde_json::Value = serde_json::from_str(&classic).unwrap();
    let pipeline: serde_json::Value = serde_json::from_str(&pipeline).unwrap();
    assert_eq!(classic, pipeline[0]);
    assert_eq!(classic["user_defined"], true);
    assert!(classic["params"].is_array());
    assert_eq!(classic["params"][0]["name"], "value");
}

#[test]
fn help_includes_examples_in_text_and_in_record_details() {
    for (name, example) in [
        ("from-ndjson", "where status -ge 500 | math sum ms"),
        ("from-ndjson", "where ms -ge 20 | get ms | math sum"),
        ("open", "open requests.jsonl | where status -ge 500"),
        ("local", "shopt -s localvar_inherit"),
        ("local", "local -p -"),
        ("declare", "-I to inherit"),
        ("unset", "shopt -s localvar_unset"),
        ("cd", "OLDPWD"),
        ("pushd", "dirs -v"),
        ("mapfile", "mapfile -t rows"),
        ("readarray", "mapfile -t rows"),
        ("mapfile", "printf '%s' \"${rows[@]}\""),
        ("exec", "JSH_EXEC_COMPAT=5.2"),
        ("trap", "trap -P INT"),
        ("source", "source -p lib:shared setup"),
        ("compgen", "compgen -V hits"),
        ("compgen", "-o plusdirs"),
        ("read", "read -Er name"),
        ("printf", "JSH_PRINTF_COMPAT=5.2"),
        ("printf", "printf '%a\\n' 1.5"),
    ] {
        let (text, error, status) = run(&format!("help {name}"));
        assert_eq!(status, 0, "{error}");
        assert!(text.contains(example), "{text}");
        let (piped, error, status) = run(&format!("help {name} | lines"));
        assert_eq!(status, 0, "{error}");
        assert_eq!(piped, text, "{name}");
        let (raw, error, status) = run(&format!("help -r {name}"));
        assert_eq!(status, 0, "{error}");
        let record: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert!(
            record["detail"].as_str().unwrap().contains(example),
            "{raw}"
        );
    }
    let (out, _, code) = run("help -r unknown_name");
    assert!(out.is_empty());
    assert_eq!(code, 1);
}

#[test]
fn help_write_failures_are_recoverable() {
    for cmd in ["help", "help printf", "help -r mapfile", "help from-ndjson"] {
        let (out, err, code) = run(&format!(r#"{cmd} >&-; echo "status=$?""#));
        assert_eq!(code, 0, "{err}");
        assert_eq!(out, "status=1\n", "{cmd}");
        assert!(err.contains("help: write error"), "{cmd} {err}");
        #[cfg(target_os = "linux")]
        {
            let (out, err, code) = run(&format!("{cmd} >/dev/full 2>/dev/full"));
            assert_eq!((out, err, code), (String::new(), String::new(), 1));
        }
    }
}
