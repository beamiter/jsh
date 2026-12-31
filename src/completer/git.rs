//! Resolve Git's global options without evaluating shell expressions, applying
//! command-line configuration, or changing the shell's working directory.
use super::*;

pub(super) enum Context {
    Here,
    In(PathBuf),
    Menu(Vec<Completion>),
}

pub(super) fn globals(words: &mut Vec<&str>, prefix: &str, state: &ShellState) -> Context {
    let mut dir = PathBuf::new();
    let mut index = 1;
    while let Some(&word) = words.get(index).filter(|w| w.starts_with('-')) {
        index += 1;
        match word {
            "-C" => {
                let Some(&raw) = words.get(index) else {
                    return Context::Menu(paths(&dir, prefix, state, true));
                };
                index += 1;
                let mut decoded = unescape_shell_word(raw);
                let expansion = leading_path_expansion(raw);
                // A completed -C operand is a directory even when the user
                // omitted the slash after ~+, ~- or a login name.
                if expansion == Some('~') && !decoded.contains('/') {
                    decoded.push('/');
                }
                // Git treats an empty -C as a no-op. Each subsequent relative
                // directory starts at the previous one, including symlinks.
                let expanded;
                let path = if expansion.is_none() {
                    &decoded
                } else if let Some(value) = path_variable(&decoded, state) {
                    value
                } else if let Some(value) = expand_completion_prefix(&decoded, state) {
                    expanded = value;
                    &expanded
                } else {
                    return Context::Menu(Vec::new());
                };
                if path.is_empty() {
                    continue;
                }
                if path.len() > MAX_COMPLETION_TEXT_BYTES {
                    return Context::Menu(Vec::new());
                }
                dir.push(path);
                if dir.as_os_str().len() > MAX_COMPLETION_TEXT_BYTES || !dir.is_dir() {
                    return Context::Menu(Vec::new());
                }
            }
            "-c" => {
                if words.get(index).is_none() {
                    return Context::Menu(Vec::new());
                }
                index += 1;
            }
            "-p"
            | "--paginate"
            | "-P"
            | "--no-pager"
            | "--no-replace-objects"
            | "--no-optional-locks"
            | "--no-lazy-fetch"
            | "--no-advice"
            | "--literal-pathspecs"
            | "--glob-pathspecs"
            | "--noglob-pathspecs"
            | "--icase-pathspecs" => {}
            _ if word.starts_with("--config-env=") => {}
            // In particular, don't mistake --git-dir or --work-tree values
            // for a subcommand, or offer data from an unrelated repository.
            _ => return Context::Menu(Vec::new()),
        }
    }
    words.drain(1..index);
    if dir.as_os_str().is_empty() {
        Context::Here
    } else {
        Context::In(dir)
    }
}

fn paths(dir: &Path, prefix: &str, state: &ShellState, folders: bool) -> Vec<Completion> {
    let mut paths = scan_completion_paths(prefix, state, folders, dir);
    paths.sort_by(|a, b| a.text.cmp(&b.text));
    paths
}

/// A -C target need not be a trusted checkout. Only list names there.
/// In particular, status can invoke a repository's filters or fsmonitor.
pub(super) fn arguments(
    dir: &Path,
    subcmd: &str,
    args: &[&str],
    prefix: &str,
    state: &ShellState,
) -> Vec<Completion> {
    // For branch and tag deletion, -- ends options but the remaining
    // operands are still names. For checkout and diff they are paths.
    let options = args.split(|arg| *arg == "--").next().unwrap_or_default();
    let revisions = match subcmd {
        "branch"
            if options
                .iter()
                .any(|arg| matches!(*arg, "-d" | "-D" | "--delete")) =>
        {
            return names(dir, "refs/heads", "branch", prefix);
        }
        "tag"
            if options
                .iter()
                .any(|arg| matches!(*arg, "-d" | "--delete" | "-v" | "--verify")) =>
        {
            return names(dir, "refs/tags", "tag", prefix);
        }
        _ if options.len() < args.len() => false,
        "checkout" | "switch" | "merge" | "rebase" | "diff" | "log" | "show" | "reset"
        | "branch" => true,
        "restore" => matches!(args.last(), Some(&"-s" | &"--source")),
        "remote" if !args.is_empty() => {
            let mut remotes = complete_git_remotes_at(Some(dir), &unescape_shell_word(prefix));
            remotes.retain(|item| valid_project_argument(&item.text));
            return rank_project_arguments(remotes, prefix);
        }
        _ => false,
    };
    if revisions {
        let refs = complete_git_refs_at(Some(dir), prefix, GitRefMode::Revision);
        rank_project_arguments(refs, prefix)
    } else {
        let mut items = paths(dir, prefix, state, false);
        // Shell quoting alone cannot stop Git parsing a filename as a flag.
        // After -- the literal spelling is already unambiguous.
        if options.len() == args.len() {
            for item in &mut items {
                if item.display.starts_with('-') && unescape_shell_word(&item.text).starts_with('-')
                {
                    item.text.insert_str(0, "./");
                }
            }
        }
        items
    }
}

// Avoid loading commit subjects and sorting on object data at a -C target.
// Ask Git to identify the checked-out branch in this particular worktree.
fn names(dir: &Path, namespace: &str, kind: &str, prefix: &str) -> Vec<Completion> {
    let Some(output) = probe(
        Some(dir),
        namespace,
        &[
            "for-each-ref",
            "--format=%(HEAD)%09%(refname:strip=2)",
            namespace,
        ],
    ) else {
        return Vec::new();
    };
    let names = output.lines().filter_map(|line| {
        let (head, name) = line.split_once('\t')?;
        (head != "*").then_some((name, ()))
    });
    let matches = git_name_matches(
        names,
        &unescape_shell_word(prefix),
        GitRefMode::Revision,
        |()| kind.to_owned(),
    );
    rank_project_arguments(matches, prefix)
}

pub(super) fn probe(dir: Option<&Path>, key: &str, args: &[&str]) -> Option<String> {
    let scoped;
    let key = if let Some(path) = dir {
        scoped = format!("{key}:{}", path.to_str()?);
        &scoped
    } else {
        key
    };
    probe_text_once(key, || {
        crate::prompt::bounded_git_stdout(
            dir.unwrap_or_else(|| Path::new(".")),
            args,
            MAX_GIT_COMPLETION_BYTES,
        )
        .map(|out| String::from_utf8_lossy(&out).into_owned())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(line: &str, state: &mut ShellState) -> Vec<String> {
        complete(line, line.len(), state)
            .1
            .into_iter()
            .map(|item| item.text)
            .collect()
    }

    #[test]
    fn changing_directories_separates_cached_probes_and_prompt_hints() {
        let mut state = ShellState::new(false);
        state.cached_git_remote = Some("unrelated".into());
        state.cached_git_branch = Some("unrelated".into());
        let root = tempfile::tempdir().unwrap();
        let path = root.path().display();
        state.home_dir = root.path().to_path_buf();
        state
            .aliases
            .insert("gp".into(), "git -C ~/one push -u".into());
        clear_cache();
        probe_text_once("git:refs", || Some("refs/heads/here\n".into()));
        for dir in ["one", "two"] {
            fs::create_dir(root.path().join(dir)).unwrap();
            probe_text_once(&format!("git:refs:{path}/{dir}"), || {
                Some(format!("refs/heads/topic/{dir}\n"))
            });
            probe_text_once(&format!("git:remotes:{path}/{dir}"), || {
                Some(format!("origin-{dir}\n"))
            });
        }
        for (line, text) in [
            ("git -P checkout ", "here"),
            ("git -C ~/one checkout ", "topic/one"),
            ("git -C ~/two switch ", "topic/two"),
            ("git -C ~/two fetch --depth 1 ", "origin-two"),
            ("git -C ~/two pull --rebase origin-two ", "topic/two"),
            ("gp ", "origin-one"),
            ("gp --repo=or", "--repo=origin-one"),
            ("gp origin-one ", "topic/one"),
            ("git checkout ", "here"),
        ] {
            assert_eq!(texts(line, &mut state), [text], "{line}");
        }
        for line in [
            "git -C ~/missing checkout ",
            "git -C ~/one --git-dir x switch ",
            "git -c ",
        ] {
            assert!(texts(line, &mut state).is_empty(), "{line}");
        }
        clear_cache();
    }

    #[test]
    fn global_option_values_do_not_choose_the_subcommand() {
        let mut state = ShellState::new(false);
        clear_cache();
        for line in [
            "git -C . push --force-with-l",
            "git -c 'alias.test=checkout -b' push --force-with-l",
            "sudo git --no-pager -C . -C '' -c x.y=push push --force-with-l",
        ] {
            assert_eq!(texts(line, &mut state), ["--force-with-lease"], "{line}");
        }
        assert_eq!(texts("git -C . checko", &mut state), ["checkout"]);
        clear_cache();
    }
}
