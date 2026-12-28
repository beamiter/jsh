//! Directory-only completion must apply its type constraint before deciding
//! which case matches, which entries to describe, and when to stop scanning.
use jsh::completer::{clear_cache, complete, Completion};
use jsh::environment::ShellState;
use std::fs;
use std::path::Path;
use std::process::Command;

fn menu(line: &str, state: &mut ShellState) -> Vec<Completion> {
    clear_cache();
    complete(line, line.len(), state).1
}

fn run_in(cwd: &Path, script: &str, status: i32) -> Vec<String> {
    let result = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["--norc", "-c", script])
        .current_dir(cwd)
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(status), "{script}: {result:?}");
    assert!(result.stderr.is_empty(), "{script}: {result:?}");
    String::from_utf8(result.stdout)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

#[test]
fn file_matches_cannot_suppress_case_fallback_for_directories() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    fs::write(base.join("doc.txt"), "").unwrap();
    fs::create_dir(base.join("Documents 雪")).unwrap();
    fs::create_dir(base.join(".docs")).unwrap();

    let mut state = ShellState::new(false);
    for command in ["cd", "pushd", "pushd -n", "mkdir", "rmdir"] {
        let line = format!("{command} {}/doc", base.display());
        let items = menu(&line, &mut state);
        assert_eq!(items.len(), 1, "{line}: {items:?}");
        assert_eq!(items[0].display, "Documents 雪/");
        assert!(items[0].text.ends_with(r"/Documents\ 雪/"));
        assert!(items[0].is_dir);
    }

    // Generic file menus keep preferring an exact-case filename. Script
    // compgen is always case-sensitive and prints raw names without a slash.
    let items = menu(&format!("cat {}/doc", base.display()), &mut state);
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0].display, "doc.txt");
    assert!(run_in(base, "compgen -d doc", 1).is_empty());
    assert_eq!(run_in(base, "compgen -d Doc", 0), ["Documents 雪"]);
    for spec in ["-d", "-A directory"] {
        let script = format!("complete {spec} mytool; debug-completion 'mytool doc'");
        let output = run_in(base, &script, 0);
        assert!(output.iter().any(|s| s == "count:  1"), "{output:?}");
        assert!(
            output.iter().any(|s| s.starts_with(r"  Documents\ 雪/")),
            "{output:?}"
        );
    }
    fs::create_dir(base.join("docs")).unwrap();
    let items = menu(&format!("cd {}/doc", base.display()), &mut state);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].display, "docs/");
}

#[test]
fn stack_indices_match_the_order_of_dirs_and_preserve_pushd_options() {
    let mut state = ShellState::new(false);
    state.dir_stack.push("/first".into());
    state.dir_stack.push("/second".into());
    for cmd in ["cd", "pushd", "pushd -n", "popd", "dirs", "dirs -v"] {
        for (sign, expected) in [
            ('+', ["current directory", "/second", "/first"]),
            ('-', ["/first", "/second", "current directory"]),
        ] {
            let line = format!("{cmd} {sign}");
            let items = menu(&line, &mut state);
            for (i, path) in expected.into_iter().enumerate() {
                let item = items
                    .iter()
                    .find(|item| item.text == format!("{sign}{i}"))
                    .unwrap();
                assert_eq!(item.description.as_deref(), Some(path), "{line}");
                assert!(!item.is_dir);
            }
        }
    }
    let items = menu("pushd -", &mut state);
    assert!(items.iter().any(|item| item.text == "-n"));
    let items = menu("pushd +1", &mut state);
    assert_eq!(items.iter().filter(|item| !item.is_dir).count(), 1);
    assert!(items.iter().any(|item| item.text == "+1"));
    for (line, flag) in [("popd -", "-n"), ("dirs -", "-v")] {
        let items = menu(line, &mut state);
        assert!(items.iter().any(|item| item.text == flag));
        assert!(items.iter().all(|item| !item.is_dir));
    }
}

#[test]
fn oversized_stack_offsets_report_an_error_without_changing_the_stack() {
    let dir = tempfile::tempdir().unwrap();
    for cmd in ["cd", "pushd", "popd", "dirs"] {
        let script = format!(
            "pushd -n saved >/dev/null; {cmd} -{} 2>/dev/null; echo $?; dirs +1",
            usize::MAX
        );
        assert_eq!(run_in(dir.path(), &script, 0), ["1", "saved"], "{cmd}");
    }
}

#[cfg(unix)]
#[test]
fn fallback_survives_invalid_exact_bytes_and_unicode_length_changes() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    fs::create_dir(base.join(OsStr::from_bytes(b"doc\xff"))).unwrap();
    for name in ["Documents", "İ", "TEMP雪"] {
        fs::create_dir(base.join(name)).unwrap();
    }
    let mut state = ShellState::new(false);
    for (prefix, expected) in [
        ("doc", "Documents/"),
        ("i\u{307}", "İ/"),
        ("temp", "TEMP雪/"),
    ] {
        let items = menu(&format!("cd {}/{prefix}", base.display()), &mut state);
        assert_eq!(items.len(), 1, "{prefix}: {items:?}");
        assert_eq!(items[0].display, expected);
    }
}

#[cfg(unix)]
#[test]
fn only_links_to_directories_qualify_as_directories() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    fs::write(base.join("file"), "").unwrap();
    fs::create_dir(base.join("folder")).unwrap();
    symlink("missing", base.join("link-broken")).unwrap();
    symlink("file", base.join("link-file")).unwrap();
    symlink("folder", base.join("Link-folder")).unwrap();
    let mut state = ShellState::new(false);
    let items = menu(&format!("cd \"{}/link", base.display()), &mut state);
    assert_eq!(items.len(), 1);
    assert!(items[0].is_dir);
    assert_eq!(items[0].text, format!("\"{}/Link-folder/", base.display()));
    assert_eq!(items[0].description.as_deref(), Some("→ folder"));
    assert_eq!(
        run_in(base, "compgen -A directory Link", 0),
        ["Link-folder"]
    );
    assert!(run_in(base, "compgen -d link", 1).is_empty());
    let mut files = run_in(base, "compgen -f link", 0);
    files.sort();
    assert_eq!(files, ["link-broken", "link-file"]);
}

#[cfg(unix)]
#[test]
fn directories_after_the_file_candidate_budget_remain_visible() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    let paths = base.join("pool");
    fs::create_dir(&paths).unwrap();
    // Pick the directory by *actual* enumeration order. Change only a
    // symlink target outside the scanned tree so that order stays stable.
    for index in 0..4100 {
        let name = format!("item_{index:04}");
        symlink(format!("../{name}"), paths.join(name)).unwrap();
    }
    let names: Vec<String> = fs::read_dir(&paths)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    let late = &names[4097];
    fs::create_dir(base.join(late)).unwrap();

    let mut state = ShellState::new(false);
    let items = menu(&format!("cd {}/item", paths.display()), &mut state);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].display, format!("{late}/"));
    assert_eq!(items[0].description, Some(format!("→ ../{late}")));
    assert_eq!(
        run_in(base, "compgen -d pool/item", 0),
        [format!("pool/{late}")]
    );

    let raw = run_in(base, "compgen -f pool/item", 0);
    let mut expected: Vec<_> = names[..4096].iter().map(|s| format!("pool/{s}")).collect();
    assert_eq!(raw, expected);
    for options in ["-fd", "-df", "-f -o plusdirs"] {
        let combined = run_in(base, &format!("compgen {options} pool/item"), 0);
        assert_eq!(&combined[..4096], expected);
        assert_eq!(&combined[4096..], [format!("pool/{late}")]);
    }
    let items = menu(&format!("cat {}/item", paths.display()), &mut state);
    let files: Vec<_> = items
        .iter()
        .map(|i| format!("pool/{}", i.display))
        .collect();
    expected.sort();
    assert_eq!(files, expected);
}

#[test]
fn compgen_directory_options_run_once_after_filtering_and_decoration() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    fs::create_dir(base.join("doc folder")).unwrap();
    fs::write(base.join("doc.txt"), "").unwrap();
    for (args, expected) in [
        ("-o dirnames -W doc", vec!["[doc]"]),
        ("-odirnames -W missing", vec!["doc folder"]),
        ("-o dirnames -W doc -X '*'", vec!["doc folder"]),
        ("-o plusdirs -W doc", vec!["[doc]", "doc folder"]),
        ("-o plusdirs -o dirnames -W missing", vec!["doc folder"]),
        (
            "-o plusdirs -o plusdirs -d",
            vec!["[doc folder]", "doc folder"],
        ),
        ("-o default -o dirnames", vec!["doc folder"]),
    ] {
        let script = format!("compgen {args} -P '[' -S ']' doc");
        assert_eq!(run_in(base, &script, 0), expected, "{args}");
    }
}

#[test]
fn compgen_default_falls_back_to_raw_files_and_replaces_the_destination() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    fs::create_dir(base.join("pool")).unwrap();
    fs::write(base.join("pool/report $x"), "").unwrap();
    let script = r#"
hits=(old)
compgen -V hits -o dirnames -o default -P ignored -W unmatched pool/re
echo "$?:${#hits[@]}:${hits[0]}"
compgen -V hits -o plusdirs -o default pool/missing
echo "$?:${#hits[@]}"
"#;
    assert_eq!(run_in(base, script, 0), ["0:1:pool/report $x", "1:0"]);
    assert!(run_in(base, "compgen -o dirnames pool/re", 1).is_empty());
    assert_eq!(
        run_in(base, "compgen -o default -W pool/ready pool/re", 0),
        ["pool/ready"]
    );
}

#[test]
fn compgen_treats_the_basename_as_data_and_includes_hidden_entries() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    fs::create_dir(base.join("pool")).unwrap();
    fs::create_dir(base.join("pool/.hidden")).unwrap();
    fs::write(base.join("pool/a'b"), "").unwrap();
    fs::write(base.join(r"pool/c\d"), "").unwrap();
    assert_eq!(run_in(base, "compgen -d pool/", 0), ["pool/.hidden"]);
    assert_eq!(run_in(base, r#"compgen -f "pool/a'""#, 0), ["pool/a'b"]);
    assert_eq!(
        run_in(base, r"compgen -o default 'pool/c\'", 0),
        [r"pool/c\d"]
    );
    // Word-list matching removes quoting before it decides to fall back.
    assert_eq!(
        run_in(base, r"compgen -o default -W pool/candidate 'pool/c\'", 0),
        ["pool/candidate"]
    );
    let mut state = ShellState::new(false);
    let items = menu(&format!("cat {}/pool/", base.display()), &mut state);
    assert!(items.iter().all(|item| !item.display.starts_with('.')));
}

#[test]
fn compgen_word_list_distinguishes_leading_and_embedded_quotes() {
    let temp = tempfile::tempdir().unwrap();
    let script = r#"
compgen -W "'foo\z' fooz" '"foo\z'
compgen -W "'foo\z' fooz" '"foo\z"'
compgen -W "'foo\z' fooz" "'foo\z'"
compgen -W "'foo\z' fooz" 'foo"\z"'
"#;
    assert_eq!(
        run_in(temp.path(), script, 0),
        ["fooz", "fooz", "fooz", r"foo\z"]
    );
}

#[test]
fn compgen_includes_dot_directories_only_for_explicit_dot_prefixes() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    let pool = base.join("pool");
    fs::create_dir(&pool).unwrap();
    fs::create_dir(pool.join("..nested")).unwrap();
    fs::write(pool.join(".name"), "").unwrap();

    let mut dirs = run_in(base, "compgen -d pool/.", 0);
    dirs.sort();
    assert_eq!(dirs, ["pool/.", "pool/..", "pool/..nested"]);
    let mut files = run_in(base, "compgen -o default pool/.", 0);
    files.sort();
    assert_eq!(files, ["pool/.", "pool/..", "pool/..nested", "pool/.name"]);
    let mut parent = run_in(base, "compgen -o dirnames pool/..", 0);
    parent.sort();
    assert_eq!(parent, ["pool/..", "pool/..nested"]);
    assert_eq!(run_in(base, "compgen -d pool/", 0), ["pool/..nested"]);
    assert!(run_in(base, "compgen -d pool/...", 1).is_empty());
    assert!(run_in(base, "compgen -f missing/.", 1).is_empty());
}

#[test]
fn compgen_combines_actions_in_bash_order_and_reuses_raw_directory_names() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    fs::create_dir(base.join("doc folder")).unwrap();
    fs::write(base.join("doc.txt"), "").unwrap();

    let mut expected = run_in(base, "compgen -f doc", 0);
    expected.push("doc folder".into());
    assert_eq!(run_in(base, "compgen -df doc", 0), expected);
    assert_eq!(run_in(base, "compgen -fd doc", 0), expected);
    assert_eq!(run_in(base, "compgen -f -o plusdirs doc", 0), expected);
    assert_eq!(
        run_in(base, "compgen -df -X '*' -o plusdirs -P pre doc", 0),
        ["doc folder"]
    );
}

#[test]
fn compgen_glob_orders_only_its_own_matches_and_preserves_the_written_prefix() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    for name in ["read-b", "read-a", "read-z", ".hidden"] {
        fs::write(base.join(name), "").unwrap();
    }
    let script = "compgen -b -G './read*' -W readonly -- readonly";
    let modern = format!("JSH_EXEC_COMPAT=5.3; {script}");
    assert_eq!(
        run_in(base, &modern, 0),
        ["readonly", "./read-a", "./read-b", "./read-z", "readonly"]
    );
    let mut matches = run_in(base, "compgen -f ./read", 0);
    matches.reverse();
    matches.insert(0, "readonly".into());
    matches.push("readonly".into());
    assert_eq!(
        run_in(base, &format!("JSH_EXEC_COMPAT=5.2; {script}"), 0),
        matches
    );
    assert_eq!(run_in(base, "compgen -G '.*'", 0), [".hidden"]);
}

#[test]
fn compgen_builtin_actions_keep_native_names_and_append_directories_last() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    for (prefix, native) in [("s", "sum"), ("t", "to-json"), ("b", "bookmark")] {
        let dir = format!("{prefix}-dir");
        fs::create_dir(base.join(&dir)).unwrap();
        let mut expected: Vec<_> = jsh::command_catalog::builtin_names()
            .iter()
            .copied()
            .filter(|name| name.starts_with(prefix))
            .collect();
        assert!(expected.contains(&native));
        expected.push(&dir);
        let setup = format!("enable -n {native}; compgen -d -A");
        let all = format!("{setup} builtin -- {prefix}");
        assert_eq!(run_in(base, &all, 0), expected);

        let disabled = format!("{setup} disabled -- {prefix}");
        assert_eq!(run_in(base, &disabled, 0), [native, &dir]);
        expected.retain(|name| *name != native);
        let enabled = format!("{setup} enabled -- {prefix}");
        assert_eq!(run_in(base, &enabled, 0), expected);
    }
}

#[test]
fn compgen_orders_mixed_actions_independently_of_option_order() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    fs::create_dir(base.join("foo_dir")).unwrap();
    fs::write(base.join("foo.txt"), "").unwrap();
    let mut expected = vec!["for".to_string()];
    expected.extend(run_in(base, "foo_var=yes; compgen -v fo", 0));
    expected.extend(run_in(base, "compgen -f fo", 0));
    expected.push("foo_dir".into());
    for options in ["-dfvk", "-kvfd", "-A file -kd -A variable -f"] {
        let script = format!("foo_var=yes; compgen {options} -- fo");
        assert_eq!(run_in(base, &script, 0), expected, "{options}");
    }
}

#[test]
fn debug_completion_reports_the_rule_that_answered_this_query() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("local-file"), "").unwrap();
    let lines = run_in(
        temp.path(),
        r#"complete -W 'blue green' paint
           debug-completion 'echo $HO'
           debug-completion 'paint bl'
           debug-completion 'paint local-f'"#,
        0,
    );
    let sources: Vec<_> = lines
        .iter()
        .filter_map(|s| s.strip_prefix("source: "))
        .collect();
    assert_eq!(sources, ["variable", "programmable completion", "path"]);
}

#[test]
fn registered_filters_and_compgen_use_the_same_word_and_match_options() {
    let temp = tempfile::tempdir().unwrap();
    for filter in ["!&b*", "!@(VERB|VERBOSE)", "vers*"] {
        let options = format!("-W 'verb verbose version' -X '{filter}'");
        let setup = "shopt -s extglob nocasematch";
        let expected = run_in(temp.path(), &format!("{setup}; compgen {options} ver"), 0);
        let lines = run_in(
            temp.path(),
            &format!("{setup}; complete {options} probe; debug-completion 'probe ver'"),
            0,
        );
        let actual: Vec<_> = lines.iter().filter_map(|s| s.strip_prefix("  ")).collect();
        assert_eq!(actual, expected, "{filter}");
    }
}

#[test]
fn compgen_glob_applies_each_component_and_keeps_the_literal_prefix() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    for dir in ["dir a", "dir b", ".dir c", "dir*"] {
        fs::create_dir(base.join(dir)).unwrap();
        for file in ["key.txt", ".hide.txt"] {
            fs::write(base.join(dir).join(file), "").unwrap();
        }
    }
    let modern = "JSH_EXEC_COMPAT=5.3";
    assert_eq!(
        run_in(
            base,
            &format!("{modern}; compgen -G './* ?/*.txt' unrelated"),
            0
        ),
        ["./dir a/key.txt", "./dir b/key.txt"]
    );
    assert_eq!(
        run_in(base, r"compgen -G './dir\*/key.txt'", 0),
        ["./dir*/key.txt"]
    );
    assert_eq!(
        run_in(
            base,
            &format!("{modern}; shopt -s dotglob; compgen -G './* ?/.h*'"),
            0
        ),
        [
            "./.dir c/.hide.txt",
            "./dir a/.hide.txt",
            "./dir b/.hide.txt"
        ]
    );
    assert!(run_in(base, "compgen -G './* ?/missing/'", 1).is_empty());
}

#[cfg(unix)]
#[test]
fn compgen_globstar_stops_at_links_and_includes_zero_levels() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    fs::create_dir_all(base.join("tree/nest")).unwrap();
    fs::write(base.join("tree/item"), "").unwrap();
    fs::write(base.join("tree/nest/item"), "").unwrap();
    symlink(".", base.join("tree/nest/loop")).unwrap();
    symlink("missing", base.join("tree/broken")).unwrap();
    let glob = |pattern| {
        run_in(
            base,
            &format!("JSH_EXEC_COMPAT=5.3; shopt -s globstar; compgen -G '{pattern}'"),
            0,
        )
    };
    assert_eq!(
        glob("tree/**"),
        [
            "tree/",
            "tree/broken",
            "tree/item",
            "tree/nest",
            "tree/nest/item",
            "tree/nest/loop"
        ]
    );
    assert_eq!(glob("tree/**/"), ["tree/", "tree/nest/", "tree/nest/loop/"]);
    assert_eq!(glob("**/**/item"), ["tree/item", "tree/nest/item"]);
    assert_eq!(
        run_in(base, "shopt -u globstar; compgen -G 'tree/**/item'", 0),
        ["tree/nest/item"]
    );
}

#[test]
fn globstar_leaf_matches_keep_bash_subtree_order_and_extglob_groups() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    for dir in ["tree", "tree/a", "tree/a/b", "tree/a/b/c", "tree/a/b/c/d"] {
        fs::create_dir(base.join(dir)).unwrap();
        fs::write(base.join(dir).join("file.dat"), "").unwrap();
    }
    for leaf in ["*.dat", "*(file).dat"] {
        let script = format!("shopt -s globstar extglob; compgen -G 'tree/**/{leaf}'");
        assert_eq!(
            run_in(base, &format!("JSH_EXEC_COMPAT=5.2; {script}"), 0),
            [
                "tree/file.dat",
                "tree/a/file.dat",
                "tree/a/b/c/file.dat",
                "tree/a/b/c/d/file.dat",
                "tree/a/b/file.dat",
            ]
        );
        assert_eq!(
            run_in(base, &format!("JSH_EXEC_COMPAT=5.3; {script}"), 0),
            [
                "tree/a/b/c/d/file.dat",
                "tree/a/b/c/file.dat",
                "tree/a/b/file.dat",
                "tree/a/file.dat",
                "tree/file.dat",
            ]
        );
    }
}
