//! Generate completions without applying the interactive editor's quoting.
use super::{read_array_target, short_flag_action, StdoutFd};
use crate::completer::append_compgen_paths;
use crate::environment::ShellState;
use std::io::Write;

/// Bash lists keywords in table order.
const BASH_KEYWORDS: &[&str] = &[
    "if", "then", "else", "elif", "fi", "case", "esac", "for", "select", "while", "until", "do",
    "done", "in", "function", "time", "{", "}", "!", "[[", "]]", "coproc",
];

// Bash generates each action once in this order, independent of the
// spelling and order of short flags and -A options.
const ACTIONS: &[&str] = &[
    "alias",
    "arrayvar",
    "binding",
    "builtin",
    "disabled",
    "enabled",
    "export",
    "function",
    "helptopic",
    "hostname",
    "job",
    "keyword",
    "running",
    "setopt",
    "shopt",
    "signal",
    "stopped",
    "variable",
    "command",
    "file",
    "user",
    "group",
    "service",
    "directory",
];

// Bash 5.3 accepts fullquote in addition to the older completion options.
const COMPLETION_OPTIONS: &[&str] = &[
    "bashdefault",
    "default",
    "dirnames",
    "filenames",
    "fullquote",
    "noquote",
    "nosort",
    "nospace",
    "plusdirs",
];

#[derive(Default)]
struct Options<'a> {
    actions: Vec<&'a str>,
    words: Option<&'a str>,
    glob: Option<&'a str>,
    filter: Option<&'a str>,
    prefix: &'a str,
    suffix: &'a str,
    array: Option<&'a str>,
    word: &'a str,
    dirnames: bool,
    plusdirs: bool,
    default_files: bool,
}

fn parse(mut args: &[String]) -> Result<Option<Options<'_>>, String> {
    let mut opts = Options::default();
    let mut any = false;
    while let Some((option, rest)) = args.split_first() {
        if option == "--" {
            args = rest;
            break;
        }
        let Some(flags) = option.strip_prefix('-').filter(|s| !s.is_empty()) else {
            break;
        };
        args = rest;
        any = true;
        let mut flags = flags.chars();
        while let Some(flag) = flags.next() {
            let action = short_flag_action(flag);
            if !action.is_empty() {
                if !opts.actions.contains(&action) {
                    opts.actions.push(action);
                }
                continue;
            }
            if !"VAWGPXSFoC".contains(flag) {
                return Err(format!("-{flag}: invalid option"));
            }
            let value = if !flags.as_str().is_empty() {
                flags.as_str()
            } else {
                let Some((value, rest)) = args.split_first() else {
                    return Err(format!("-{flag}: option requires an argument"));
                };
                args = rest;
                value.as_str()
            };
            match flag {
                'V' => {
                    if !crate::environment::is_valid_identifier(value) {
                        return Err(format!("`{value}': not a valid identifier"));
                    }
                    opts.array = Some(value);
                }
                'A' => {
                    if !ACTIONS.contains(&value) {
                        return Err(format!("{value}: invalid action name"));
                    }
                    if !opts.actions.contains(&value) {
                        opts.actions.push(value);
                    }
                }
                'W' => opts.words = Some(value),
                'G' => opts.glob = Some(value),
                'P' => opts.prefix = value,
                'S' => opts.suffix = value,
                'X' => opts.filter = Some(value),
                // Reject unknown options before -V can clear an existing array.
                'o' if !COMPLETION_OPTIONS.contains(&value) => {
                    return Err(format!("{value}: invalid option name"));
                }
                'o' => match value {
                    "dirnames" => opts.dirnames = true,
                    "plusdirs" => opts.plusdirs = true,
                    "default" => opts.default_files = true,
                    _ => {}
                },
                // Do not run a shell function or command to generate matches.
                'F' | 'C' => {}
                _ => unreachable!(),
            }
            break;
        }
    }
    opts.actions
        .sort_unstable_by_key(|action| ACTIONS.iter().position(|item| item == action));
    opts.word = args.first().map_or("", String::as_str);
    Ok(any.then_some(opts))
}

/// The same sorted names as `enable -a`, including native value commands.
/// Disabling a builtin moves it between the two subsets but leaves it in -b.
pub(crate) fn builtin_action_names<'a>(
    action: &'a str,
    state: &'a ShellState,
) -> impl Iterator<Item = &'static str> + 'a {
    super::toggleable_builtins().filter(move |name| match action {
        "builtin" => true,
        "disabled" => state.builtin_state.disabled.contains(*name),
        "enabled" => !state.builtin_state.disabled.contains(*name),
        _ => false,
    })
}

// A compgen pattern has already gone through shell quoting. Only a
// backslash quotes the next character here, including a literal wildcard.
fn literal_glob_part(part: &str) -> Option<std::borrow::Cow<'_, str>> {
    if crate::glob_match::contains_extglob(part) {
        return None;
    }
    if !part.contains(['\\', '[']) {
        return (!part.contains(['*', '?'])).then_some(part.into());
    }
    let mut literal = String::with_capacity(part.len());
    let mut bracket = false;
    let mut chars = part.chars();
    while let Some(c) = chars.next() {
        match c {
            '*' | '?' => return None,
            ']' if bracket => return None,
            '\\' => literal.extend(chars.next()),
            _ => {
                bracket |= c == '[';
                literal.push(c);
            }
        }
    }
    Some(literal.into())
}

fn append_glob_matches(pattern: &str, state: &ShellState, results: &mut Vec<String>) {
    use crate::glob_match::{CompiledPattern, MatchOptions};
    use std::path::Path;

    let bash52 = state.get_var("JSH_EXEC_COMPAT") == Some("5.2");
    let dotglob = !bash52 && state.shell_opts.dotglob;
    let skip_dots = super::shopt_enabled(state, "globskipdots");
    let options = MatchOptions {
        extglob: state.shell_opts.extglob,
        nocase: state.shell_opts.nocaseglob,
    };
    // Keep the spelling of literal prefixes (including ./ and repeated
    // separators). Each wildcard expands the current list of directories.
    let mut rest = pattern.trim_start_matches('/');
    // An empty pattern supplies one empty match, including with -V.
    let mut paths = vec![pattern[..pattern.len() - rest.len()].to_owned()];
    let mut expanded = false;
    while !rest.is_empty() && !paths.is_empty() {
        let written = &pattern[..pattern.len() - rest.len()];
        let (part, mut tail) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        let recursive = part == "**" && state.shell_opts.globstar;
        let mut collapsed = false;
        // Adjacent recursive components represent a single walk.
        while recursive && (tail == "/**" || tail.starts_with("/**/")) {
            tail = &tail[3..];
            collapsed = true;
        }
        rest = tail.trim_start_matches('/');
        let dirs_only = !tail.is_empty();
        if let Some(literal) = literal_glob_part(part) {
            // Bash returns the written directory verbatim when the final
            // component is empty and no wildcard has been expanded.
            if !expanded && dirs_only && rest.is_empty() {
                results.push(pattern.to_owned());
                return;
            }
            let separator = if expanded && dirs_only {
                "/"
            } else {
                &tail[..tail.len() - rest.len()]
            };
            for path in &mut paths {
                path.push_str(&literal);
                path.push_str(separator);
            }
            if rest.is_empty() {
                paths.retain(|p| Path::new(p).symlink_metadata().is_ok());
            }
            continue;
        }

        let mut next = Vec::new();
        let leaf = rest.trim_end_matches('/');
        let combined =
            recursive && leaf != "**" && !leaf.contains('/') && literal_glob_part(leaf).is_none();
        if recursive && !combined {
            if rest == "**" || rest.starts_with("**/") {
                expanded = true;
                continue;
            }
            for prefix in &paths {
                if !prefix.is_empty() && !Path::new(prefix).is_dir() {
                    continue;
                }
                // A trailing ** contributes the root itself. Bash removes one
                // separator from an expanded prefix, retaining explicit //.
                let strip = !dirs_only && (collapsed || (expanded && !written.ends_with("//")));
                let root = if strip {
                    prefix
                        .strip_suffix('/')
                        .filter(|s| !s.is_empty())
                        .unwrap_or(prefix)
                } else {
                    prefix
                };
                if !root.is_empty() || !rest.is_empty() {
                    next.push(root.to_owned());
                }
                let dir = if root.ends_with('/') { root } else { prefix };
                append_globstar(dir, dirs_only, rest.is_empty(), dotglob, &mut next);
            }
        } else {
            let pattern = if combined { leaf } else { part };
            let component = GlobComponent {
                matcher: CompiledPattern::new(pattern, options),
                // A case-sensitive literal suffix needs no character buffer.
                suffix: if options.nocase
                    || (options.extglob && crate::glob_match::contains_extglob(pattern))
                {
                    None
                } else {
                    pattern
                        .strip_prefix('*')
                        .filter(|s| !s.contains(['*', '?', '[', '\\']))
                },
                dirs_only: if combined {
                    rest.ends_with('/')
                } else {
                    dirs_only
                },
                dotglob,
                skip_dots,
                bash52,
            };
            for prefix in &paths {
                component.append(prefix, combined, &mut next);
            }
            if combined {
                rest = "";
            }
        }
        paths = next;
        expanded = true;
    }
    if !bash52 {
        paths.sort_unstable();
    }
    if results.is_empty() {
        *results = paths;
    } else {
        results.append(&mut paths);
    }
}

struct GlobComponent<'a> {
    matcher: crate::glob_match::CompiledPattern,
    suffix: Option<&'a str>,
    dirs_only: bool,
    dotglob: bool,
    skip_dots: bool,
    bash52: bool,
}

impl GlobComponent<'_> {
    // A terminal **/pattern can select children and match the pattern from
    // the same directory stream. Never descend through . or .., or through
    // a symlink. A named root may still match the immediate contents of a
    // symlink directory, just as in the separate ** and component passes.
    fn append(&self, prefix: &str, recursive: bool, paths: &mut Vec<String>) {
        use nix::dir::Type;
        use std::path::Path;

        enum Pending {
            Scan {
                parent: String,
                descend: bool,
                reverse: bool,
            },
            Matches(Vec<String>),
        }
        let mut stack = vec![Pending::Scan {
            parent: prefix.to_owned(),
            descend: recursive,
            reverse: false,
        }];
        let mut chars = Vec::new();
        while let Some(task) = stack.pop() {
            let (parent, descend, reverse) = match task {
                Pending::Matches(mut matches) => {
                    paths.append(&mut matches);
                    continue;
                }
                Pending::Scan {
                    parent,
                    descend,
                    reverse,
                } => (parent, descend, reverse),
            };
            let dir = if parent.is_empty() { "." } else { &parent };
            let Ok(entries) = crate::completer::open_compgen_dir(dir) else {
                continue;
            };
            let children = stack.len();
            let start = paths.len();
            for entry in entries.into_iter().map_while(Result::ok) {
                let Ok(name) = entry.file_name().to_str() else {
                    continue;
                };
                let special = matches!(name, "." | "..");
                if special && self.skip_dots {
                    continue;
                }
                let visible = !special && (self.dotglob || !name.starts_with('.'));
                if descend && visible {
                    let child = match entry.file_type() {
                        Some(Type::Directory) => Some(true),
                        Some(Type::Symlink) if !prefix.is_empty() => Some(false),
                        None => Path::new(dir)
                            .join(name)
                            .symlink_metadata()
                            .ok()
                            .filter(|m| m.is_dir() || (m.is_symlink() && !prefix.is_empty()))
                            .map(|m| m.is_dir()),
                        _ => None,
                    };
                    if let Some(descend) = child {
                        stack.push(Pending::Scan {
                            parent: format!("{parent}{name}/"),
                            descend,
                            reverse: !reverse,
                        });
                    }
                }
                let matched = if let Some(suffix) = self.suffix {
                    visible && name.ends_with(suffix)
                } else {
                    chars.clear();
                    chars.extend(name.chars());
                    self.matcher
                        .matches_filename(&chars, self.dotglob && !special)
                };
                if !matched {
                    continue;
                }
                let mut value =
                    String::with_capacity(parent.len() + name.len() + usize::from(self.dirs_only));
                value.push_str(&parent);
                value.push_str(name);
                if self.dirs_only {
                    match entry.file_type() {
                        Some(Type::Directory) => (),
                        Some(Type::Symlink) | None if Path::new(&value).is_dir() => (),
                        _ => continue,
                    }
                    value.push('/');
                }
                paths.push(value);
            }
            if self.bash52 {
                // Each directory prepends its own matches. Globstar also
                // reverses each subtree, so non-root even levels contribute
                // their own matches after their descendants.
                paths[start..].reverse();
                if reverse {
                    stack[children..].reverse();
                } else if parent != prefix && children < stack.len() && start < paths.len() {
                    stack.insert(children, Pending::Matches(paths.split_off(start)));
                }
            }
        }
    }
}

// Never descend through a symlink found by **. Keep traversal iterative
// and close each directory before visiting the next. Bash 5.2 prepends
// each subtree, reversing its traversal order at every level.
fn append_globstar(
    prefix: &str,
    dirs_only: bool,
    terminal: bool,
    dotglob: bool,
    paths: &mut Vec<String>,
) {
    enum Pending {
        Scan(String, bool),
        Emit(String),
    }
    // A leading **/ used to find parents skips symlinks. A named root
    // can also match a link as the parent of the next component.
    let include_links = terminal || !prefix.is_empty();
    let mut stack = vec![Pending::Scan(prefix.to_owned(), false)];
    while let Some(task) = stack.pop() {
        let (parent, reverse) = match task {
            Pending::Emit(path) => {
                paths.push(path);
                continue;
            }
            Pending::Scan(parent, reverse) => (parent, reverse),
        };
        let dir = if parent.is_empty() { "." } else { &parent };
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let start = stack.len();
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            // In **/*.txt, avoid allocating a name and a full path for
            // every file before matching the final component.
            if dirs_only
                && !(kind.is_dir() || (include_links && kind.is_symlink() && entry.path().is_dir()))
            {
                continue;
            }
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if !dotglob && name.starts_with('.') {
                continue;
            }
            if kind.is_dir() {
                stack.push(Pending::Scan(format!("{parent}{name}/"), !reverse));
            }
            let mut path = format!("{parent}{name}");
            if dirs_only {
                path.push('/');
            }
            stack.push(Pending::Emit(path));
        }
        if reverse {
            stack[start..].reverse();
        }
    }
}

fn matches(opts: &Options<'_>, state: &mut ShellState) -> Vec<String> {
    let mut results = Vec::new();
    let directory_action = opts.actions.contains(&"directory");
    let mut directories = None;
    for &action in &opts.actions {
        if matches!(action, "builtin" | "disabled" | "enabled") {
            // Scripted matches need neither menu descriptions nor fuzzy ranking.
            results.extend(
                builtin_action_names(action, state)
                    .filter(|name| name.starts_with(opts.word))
                    .map(str::to_owned),
            );
            continue;
        }
        if action == "keyword" {
            results.extend(
                BASH_KEYWORDS
                    .iter()
                    .filter(|s| s.starts_with(opts.word))
                    .map(|s| s.to_string()),
            );
            continue;
        }
        if matches!(action, "arrayvar" | "variable") {
            // Only assigned variables participate. Inspect each binding
            // itself, since a nameref pointing at an array is not an array.
            results.extend(
                state
                    .visible_variables()
                    .into_iter()
                    .filter(|(name, _, var)| {
                        name.starts_with(opts.word)
                            && var.is_set()
                            && (action == "variable" || var.is_array())
                    })
                    .map(|(name, _, _)| name.to_owned()),
            );
            continue;
        }
        if action == "file" {
            let extra = (directory_action || opts.plusdirs).then(|| directories.insert(Vec::new()));
            append_compgen_paths(opts.word, state, Some(&mut results), extra);
            continue;
        }
        if action == "directory" {
            continue;
        }
        let mut found: Vec<String> = crate::completer::action_candidates(action, opts.word, state)
            .into_iter()
            .map(|candidate| candidate.text)
            .filter(|value| value.starts_with(opts.word))
            .collect();
        found.sort();
        found.dedup();
        results.extend(found);
    }

    // Bash emits directory matches last among actions, even for -df.
    // Keep the raw list for a post-filter fallback or -o plusdirs.
    let read_directories = || {
        let mut dirs = Vec::new();
        append_compgen_paths(opts.word, state, None, Some(&mut dirs));
        dirs
    };
    if directory_action {
        let dirs = directories.get_or_insert_with(read_directories);
        if opts.plusdirs || opts.dirnames {
            results.extend_from_slice(dirs);
        } else {
            results.append(dirs);
        }
    }

    // -G supplies its own pattern, independent of the typed word.
    if let Some(pattern) = opts.glob {
        append_glob_matches(pattern, state, &mut results);
    }
    if let Some(words) = opts.words {
        results.extend(crate::completer::literal_completion_words(words, opts.word));
    }
    if let Some(filter) = opts.filter {
        let keep = crate::completer::completion_filter(filter, opts.word, state);
        results.retain(|s| keep(s));
    }
    if !opts.prefix.is_empty() || !opts.suffix.is_empty() {
        for word in &mut results {
            word.insert_str(0, opts.prefix);
            word.push_str(opts.suffix);
        }
    }
    // Bash applies -X/-P/-S to generated matches only. A directory pass
    // runs at most once, even when both options are set. The final file
    // fallback sees the combined result.
    if opts.plusdirs || (opts.dirnames && results.is_empty()) {
        results.extend(directories.unwrap_or_else(read_directories));
    }
    if opts.default_files && results.is_empty() {
        append_compgen_paths(opts.word, state, Some(&mut results), None);
    }
    results
}

pub(super) fn run(args: &[String], state: &mut ShellState) -> i32 {
    let opts = match parse(args) {
        Ok(Some(options)) => options,
        Ok(None) => return 0,
        Err(error) => {
            crate::io_guard::diagnostic(format_args!("jsh: compgen: {error}"));
            return 2;
        }
    };
    let results = matches(&opts, state);
    let status = i32::from(results.is_empty());
    if let Some(name) = opts.array {
        let name = match read_array_target("compgen", name, state) {
            Ok(name) => name,
            Err(status) => return status,
        };
        // Bash replaces the array even on no match. Install literal data:
        // integer or case attributes must not reinterpret filenames.
        state.set_array(&name, Vec::new());
        let Some(var) = state
            .slot_of(&name)
            .and_then(|slot| state.var_at_mut(slot, &name))
        else {
            return 1;
        };
        var.value = crate::variables::VarValue::Indexed(
            crate::variables::IndexedArray::from_values(results),
        );
        state.sync_env(&name);
    } else {
        // Both Bash versions return the match status even on a failed
        // write. Keep this buffer local so it cannot escape redirection.
        let _ = std::io::stdout().flush();
        let mut output = std::io::BufWriter::new(StdoutFd);
        let _ = results
            .iter()
            .try_for_each(|s| writeln!(output, "{s}"))
            .and_then(|()| output.flush());
        let _ = output.into_parts();
    }
    status
}
