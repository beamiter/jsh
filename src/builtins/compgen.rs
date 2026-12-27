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

fn append_glob_matches(pattern: &str, state: &ShellState, results: &mut Vec<String>) {
    use crate::glob_match::{contains_extglob, CompiledPattern, MatchOptions};
    let path = pattern.trim_end_matches('/');
    let (prefix, basename) = path.split_at(path.rfind('/').map_or(0, |i| i + 1));
    // A single directory can be read directly in native order. Keep the
    // general walker for literal paths, wildcard parents and recursive **.
    if prefix.contains(['*', '?', '[', '\\'])
        || contains_extglob(prefix)
        || (basename == "**" && state.shell_opts.globstar)
        || !(basename.contains(['*', '?', '[']) || contains_extglob(basename))
    {
        if let Ok(paths) = glob::glob(pattern) {
            results.extend(
                paths
                    .flatten()
                    .filter_map(|path| path.into_os_string().into_string().ok()),
            );
        }
        return;
    }
    let dir = if prefix.is_empty() { "." } else { prefix };
    let Ok(entries) = crate::completer::open_compgen_dir(dir) else {
        return;
    };
    let matcher = CompiledPattern::new(
        basename,
        MatchOptions {
            extglob: state.shell_opts.extglob,
            nocase: state.shell_opts.nocaseglob,
        },
    );
    let bash52 = state.get_var("JSH_EXEC_COMPAT") == Some("5.2");
    let dotglob = !bash52 && state.shell_opts.dotglob;
    let skip_dots = super::shopt_enabled(state, "globskipdots");
    let dirs_only = path.len() != pattern.len();
    let start = results.len();
    for entry in entries.into_iter().map_while(Result::ok) {
        let Ok(name) = entry.file_name().to_str() else {
            continue;
        };
        let special = matches!(name, "." | "..");
        if (special && skip_dots)
            || !matcher.matches_filename(&matcher.prepare(name), !special && dotglob)
        {
            continue;
        }
        let mut value = format!("{prefix}{name}");
        if dirs_only {
            if !std::path::Path::new(&value).is_dir() {
                continue;
            }
            value.push('/');
        }
        results.push(value);
    }
    // Bash 5.2 prepends each match. 5.3 sorts only the glob's contribution.
    if bash52 {
        results[start..].reverse();
    } else {
        results[start..].sort_unstable();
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
        let mut pattern = String::new();
        let mut chars = filter.strip_prefix('!').unwrap_or(filter).chars();
        while let Some(ch) = chars.next() {
            match ch {
                '&' => pattern.push_str(opts.word),
                '\\' => {
                    pattern.push(ch);
                    if let Some(next) = chars.next() {
                        pattern.push(next);
                    }
                }
                _ => pattern.push(ch),
            }
        }
        results.retain(|s| {
            crate::expand::pattern_matches(&pattern, s, state) == filter.starts_with('!')
        });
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
