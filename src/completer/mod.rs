/// Tab completion engine: context-aware completion for commands, paths, variables,
/// with configurable completion specs (Phase 7).
use crate::environment::ShellState;
use crate::history::History;

mod fields;
use fields::pipeline_field_completions;
#[cfg(test)]
use fields::structured_fields;
mod git;
mod ranking;
mod syntax;
mod tables;

pub(crate) use ranking::matches_subsequence;
pub use ranking::{filter_completions, fuzzy_match_score, match_positions};
use ranking::{lowered, promote_accepted, rank_prefix_then_fuzzy, top_matches};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
pub(crate) use syntax::active_command_segment;
pub use syntax::resolve_alias;
pub(crate) use syntax::{escape_shell_word, unescape_shell_word};
// `first_command` is exercised only by the tests below, which assert the
// wrapper- and alias-skipping rules directly.
#[cfg(test)]
use syntax::first_command;
use syntax::{
    active_command_segment_start, alias_expanded_segment, assignment_value_start, command_words,
    effective_command_index, extract_word_at, is_command_position, is_redirect_target,
    leading_path_expansion, open_quote_context, push_in_quote, push_shell_word, quote_aware_words,
    resolve_transparent_alias, split_command_segments, trailing_quote_context,
    without_line_continuations, wrapper_value_kind, WrapperValueKind,
};
use tables::{
    command_file_extensions, option_value_choices, COMMON_FLAGS, COMPOSE_FILE_NAMES,
    GIT_CONFIG_KEYS, KILL_SIGNALS, SHELL_KEYWORDS, SSH_VALUE_OPTIONS, TEST_OPERATORS, TRAP_SIGNALS,
    VENV_DIR_NAMES,
};

const MAX_COMPLETION_ITEMS: usize = 4096;
const MAX_PATH_SCAN_ENTRIES: usize = 65_536;
const MAX_PATH_METADATA_ITEMS: usize = 64;
const MAX_DIRECTORY_DESCRIPTION_ITEMS: usize = 256;
const MAX_COMPLETION_TEXT_BYTES: usize = 16 * 1024;
const MAX_COMPLETION_PROJECT_FILE_BYTES: usize = 4 * 1024 * 1024;
const MAX_GIT_COMPLETION_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompletionKind {
    Command,
    Builtin,
    Alias,
    Function,
    Directory,
    File,
    Variable,
    Subcommand,
    Flag,
    Other,
}

#[derive(Debug, Clone)]
pub struct Completion {
    pub text: String,
    pub display: String,
    pub description: Option<String>,
    pub kind: CompletionKind,
    pub is_dir: bool,
}

impl Completion {
    fn new(text: String, kind: CompletionKind) -> Self {
        let is_dir = kind == CompletionKind::Directory;
        Completion {
            display: text.clone(),
            text,
            description: None,
            kind,
            is_dir,
        }
    }

    fn with_desc(mut self, desc: &str) -> Self {
        self.description = Some(desc.to_string());
        self
    }
}

/// Completion cache entry with frequency tracking
#[derive(Debug, Clone)]
struct CacheEntry {
    completions: Vec<Completion>,
    hit_count: u32,
}

/// LRU completion cache
#[derive(Debug)]
struct CompletionCache {
    cache: HashMap<(bool, String), CacheEntry>,
    max_size: usize,
}

impl CompletionCache {
    fn new(max_size: usize) -> Self {
        CompletionCache {
            cache: HashMap::new(),
            max_size,
        }
    }

    fn get(&mut self, key: &(bool, String)) -> Option<Vec<Completion>> {
        if let Some(entry) = self.cache.get_mut(key) {
            entry.hit_count += 1;
            return Some(entry.completions.clone());
        }
        None
    }

    fn insert(&mut self, key: (bool, String), completions: Vec<Completion>) {
        if self.cache.len() >= self.max_size && !self.cache.contains_key(&key) {
            // Remove the least frequently used entry
            if let Some(lfu_key) = self
                .cache
                .iter()
                .min_by_key(|(_, entry)| entry.hit_count)
                .map(|(k, _)| k.clone())
            {
                self.cache.remove(&lfu_key);
            }
        }

        self.cache.insert(
            key,
            CacheEntry {
                completions,
                hit_count: 0,
            },
        );
    }

    fn clear(&mut self) {
        self.cache.clear();
    }
}

// Thread-local cache for completion results
thread_local! {
    static COMPLETION_CACHE: std::cell::RefCell<CompletionCache> =
        std::cell::RefCell::new(CompletionCache::new(256));
    /// Raw output of each external probe and each project file read, for the
    /// current command line. Keyed by source rather than by prefix: the
    /// completion cache above keys on the typed word, so without this a
    /// growing prefix re-forks Git or Docker on every keystroke.
    static PROBE_CACHE: std::cell::RefCell<HashMap<String, Option<Vec<u8>>>> =
        std::cell::RefCell::new(HashMap::new());
}

const MAX_PROBE_CACHE_ENTRIES: usize = 64;

/// Run a probe at most once per source per command line. A probe that fails
/// or finds nothing is remembered too — a stopped Docker daemon must cost one
/// timeout while a word is typed, not one per keystroke.
fn probe_once(key: &str, produce: impl FnOnce() -> Option<Vec<u8>>) -> Option<Vec<u8>> {
    if let Some(cached) = PROBE_CACHE.with(|cache| cache.borrow().get(key).cloned()) {
        return cached;
    }
    let produced = produce();
    PROBE_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() < MAX_PROBE_CACHE_ENTRIES {
            cache.insert(key.to_string(), produced.clone());
        }
    });
    produced
}

/// [`probe_once`] for the probes whose output is text.
fn probe_text_once(key: &str, produce: impl FnOnce() -> Option<String>) -> Option<String> {
    probe_once(key, || produce().map(String::into_bytes))
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

thread_local! {
    /// Which dispatch arm answered the last completion, for
    /// `debug-completion`. A completion list says what was offered but not
    /// why, and "why" is the first question when one looks wrong.
    static LAST_SOURCE: std::cell::RefCell<Option<&'static str>> =
        const { std::cell::RefCell::new(None) };
}

fn record_source(source: &'static str) {
    LAST_SOURCE.with(|cell| *cell.borrow_mut() = Some(source));
}

/// The name of the source that answered the last completion, if any.
pub fn last_source() -> Option<&'static str> {
    LAST_SOURCE.with(|cell| *cell.borrow())
}

/// Tab inserts the shared spelling directly into the command line. Avoid
/// leaving an unfinished escape when the next characters differ.
pub fn common_prefix(completions: &[Completion]) -> String {
    let mut prefix = ranking::common_prefix(completions);
    if completions.len() > 1 && prefix.ends_with('\\') {
        let escapes = prefix.len() - prefix.trim_end_matches('\\').len();
        if escapes % 2 == 1 && trailing_quote_context(&prefix) != Some('\'') {
            prefix.pop();
        }
    }
    prefix
}

pub fn complete(buffer: &str, cursor: usize, state: &mut ShellState) -> (usize, Vec<Completion>) {
    complete_with_history(buffer, cursor, state, None)
}

/// Tab must preview the same history ring the shell will expand on Enter.
/// A sibling shell can append to or prune the file while this prompt is open.
pub(crate) fn complete_with_history(
    buffer: &str,
    cursor: usize,
    state: &mut ShellState,
    history: Option<&History>,
) -> (usize, Vec<Completion>) {
    let buf = &buffer[..cursor];
    let (word, word_start) = extract_word_at(buf);
    let word = without_line_continuations(&word);
    let typed_before = active_command_segment(&buf[..word_start]);
    let is_cmd_pos = is_command_position(typed_before);
    // Completion may run with the caret in an earlier stage; inspect the
    // entire editable buffer so `l<TAB> | where ...` still sees that `ls` is
    // a valid context-only route.
    let in_pipeline = buffer_contains_pipeline(buffer);
    let standalone_path_completion =
        state.interactive && !in_pipeline && buf[..word_start].trim().is_empty();

    // Everything after the command name reasons about the alias-expanded
    // line: with `alias gs='git status'`, `gs -<TAB>` is a `git status` flag
    // position, not the first argument of some command named `gs`.
    let expanded_before = alias_expanded_segment(typed_before, &state.aliases);
    let cmd = command_words(expanded_before.trim())
        .next()
        .unwrap_or("")
        .to_string();

    // `sudo -u <TAB>` sits at what the wrapper-skipping logic counts as a
    // command position; the value the option expects is a user or group.
    let wrapper_value = wrapper_value_kind(&buf[..word_start]);

    // A redirection target is a plain file wherever it appears. Without this
    // the word still belongs to the command being written, so `git add > n`
    // would offer dirty files and `cd > n` only directories.
    let redirect_target = is_redirect_target(&buf[..word_start]);

    // Create cache key based on context
    let cache_key = if redirect_target {
        format!("redir:{word}")
    } else if let Some(kind) = wrapper_value {
        format!("wrapval:{kind:?}:{word}")
    } else if is_cmd_pos {
        // A repeated Tab must pick up the first completed PATH scan, even
        // when the user has not edited the prefix since the initial timeout.
        let revision = if word.starts_with(['!', '$']) || assignment_value_start(&word).is_some() {
            0
        } else {
            command_candidate_generation(state)
        };
        let pipeline = if in_pipeline { &buf[..word_start] } else { "" };
        format!(
            "cmd:{}:{standalone_path_completion}:{revision}:{pipeline}:{word}",
            if in_pipeline { "pipe" } else { "bare" }
        )
    } else if word.starts_with('$') && !word.contains('/') {
        format!("var:{word}")
    } else {
        // Argument completion depends on the full command and repository
        // context, not just the last word (which is often empty after a space).
        format!(
            "arg:{}:{}:{}:{}:{}",
            cmd,
            &buf[..word_start],
            word,
            state.cached_git_branch.as_deref().unwrap_or(""),
            state.cached_git_remote.as_deref().unwrap_or("")
        )
    };

    // A debug-completion query reads the file and must not supply a stale
    // result for a subsequent editor query (or vice versa).
    let cache_key = (history.is_some(), cache_key);
    let cached = COMPLETION_CACHE.with(|cache| cache.borrow_mut().get(&cache_key));

    if let Some(completions) = cached {
        record_source("cache");
        return (word_start, completions);
    }

    // Check user-defined completion specs first
    if !is_cmd_pos {
        if let Some(spec) = state.completion_specs.get(&cmd).cloned() {
            // The whole active command line, which is what a `-F` function
            // is entitled to see.
            let line = &buf[active_command_segment_start(buf)..];
            let completions =
                finalize_completions(apply_completion_spec(&spec, &word, line, state));
            if !completions.is_empty() {
                record_source("programmable completion");
                COMPLETION_CACHE.with(|cache| {
                    cache.borrow_mut().insert(cache_key, completions.clone());
                });
                return (word_start, completions);
            }
        }
    }

    // Detect if we're after a pipe for smart recommendations
    let after_pipe = is_cmd_pos && {
        let before = without_line_continuations(&buf[..word_start]);
        let before = before.trim_end();
        before.ends_with('|') && !before.ends_with("||")
    };

    // A `/` ends the variable name: `$HOME` is still being typed, while
    // `$HOME/pro` is a path whose first segment happens to be a variable.
    let variable_word = word.starts_with('$') && !word.contains('/');

    let completions = if let Some(designator) = word.strip_prefix('!').filter(|rest| {
        record_source("history expansion");
        // `!` only expands history at the start of a word, and `!=` inside a
        // test is not a history reference.
        !rest.starts_with('=') && !rest.contains('/')
    }) {
        with_history(history, |h| complete_history_expansion(designator, h))
    } else if let Some(variable) = word.strip_prefix("${").filter(|_| variable_word) {
        record_source("braced variable");
        complete_variable_braced(variable, state)
    } else if let Some(variable) = word.strip_prefix('$').filter(|_| variable_word) {
        record_source("variable");
        complete_variable(variable, state)
    } else if let Some(descriptors) = redirect_descriptor_completions(typed_before, &word) {
        record_source("redirect descriptor");
        descriptors
    } else if redirect_target {
        record_source("redirect target");
        complete_path(&word, state)
    } else if let Some(kind) = wrapper_value {
        record_source("wrapper option value");
        match kind {
            WrapperValueKind::User => complete_users(&word),
            WrapperValueKind::Group => complete_groups(&word),
        }
    } else if let Some(offset) = assignment_value_start(&word) {
        record_source("assignment value");
        // `VAR=/pa<TAB>` and `export VAR=/pa<TAB>`: complete the value as a
        // path and keep the assignment prefix on the inserted text.
        complete_path(&word[offset..], state)
            .into_iter()
            .map(|mut completion| {
                completion.text = format!("{}{}", &word[..offset], completion.text);
                completion
            })
            .collect()
    } else if is_cmd_pos && after_pipe {
        record_source("pipe target");
        // Smart pipe completion: recommend based on preceding command
        let mut pipe_completions = complete_pipe_targets(buf, &word);
        if pipe_completions.is_empty() {
            complete_command(&word, state, true)
        } else {
            // Also include regular command completions after pipe suggestions
            let mut regular = complete_command(&word, state, true);
            pipe_completions.append(&mut regular);
            pipe_completions
        }
    } else if is_cmd_pos {
        record_source("command name");
        let mut cmd_completions = complete_command(&word, state, in_pipeline);
        if standalone_path_completion && !word.is_empty() && !word.contains('/') {
            // A standalone local file or folder can also start interactive
            // input; quote/escape it with the same machinery as argument paths.
            cmd_completions.extend(complete_path(&word, state));
        }
        // Append project-aware completions for short prefixes
        if word.len() <= 3 {
            let project = complete_project_commands(&word);
            cmd_completions.extend(project);
        }
        cmd_completions
    } else if let Some(fields) = pipeline_field_completions(&cmd, &word, buf, word_start, state) {
        record_source("pipeline field");
        fields
    } else if let Some(subs) = subcommand_completions(&cmd, &word, &expanded_before, state) {
        record_source("command argument");
        subs
    } else if let Some(spec_completions) = complete_from_spec(&cmd, &word, &expanded_before, state)
    {
        record_source("completion spec");
        spec_completions
    } else if cmd == "cd" {
        record_source("cd destination");
        // A plain `cd -` reads OLDPWD, which need not be on the pushd stack.
        let mut results: Vec<Completion> = Vec::new();
        if word.is_empty() || word == "-" {
            if let Some(previous) = state.get_var("OLDPWD").filter(|dir| !dir.is_empty()) {
                results.push(
                    Completion::new("-".to_string(), CompletionKind::Directory)
                        .with_desc(&format!("back to {previous}")),
                );
            }
        }
        results.extend(directory_stack_indices(&word, state));
        if word.starts_with("..") && !word.contains('/') {
            // `..`, `../..`, and so on: each level named by where it lands.
            let cwd = std::env::current_dir().unwrap_or_default();
            let mut ancestors = cwd.ancestors().skip(1);
            let mut path = String::from("..");
            for _ in 0..4 {
                let Some(target) = ancestors.next() else {
                    break;
                };
                if path.starts_with(&word[..]) {
                    results.push(
                        Completion::new(format!("{path}/"), CompletionKind::Directory)
                            .with_desc(&target.display().to_string()),
                    );
                }
                path.push_str("/..");
            }
        }
        // Local directories; when none match, fall back to the frecency
        // database so `cd proj<TAB>` works from anywhere.
        results.extend(complete_directories(&word, state));
        if results.is_empty() {
            z_frecency_completions(&word)
        } else {
            results
        }
    } else if matches!(cmd.as_str(), "pushd" | "popd" | "dirs") {
        record_source("directory stack");
        let mut results = directory_stack_indices(&word, state);
        let flags: &[(&str, &str)] = if cmd == "dirs" {
            &[
                ("-c", "clear the stack"),
                ("-l", "show full paths"),
                ("-p", "show one directory per line"),
                ("-v", "show numbered entries"),
            ]
        } else {
            &[("-n", "update the stack without changing directory")]
        };
        for &(flag, description) in flags {
            if flag.starts_with(word.as_ref()) && (!word.is_empty() || cmd != "pushd") {
                results.push(
                    Completion::new(flag.to_string(), CompletionKind::Flag).with_desc(description),
                );
            }
        }
        if cmd == "pushd" {
            results.extend(complete_directories(&word, state));
        }
        results
    } else if cmd == "mkdir" || cmd == "rmdir" {
        record_source("directory");
        complete_directories(&word, state)
    } else if cmd == "z" {
        record_source("frecency directory");
        // Frequently used directories first, then plain subdirectories.
        let mut results = z_frecency_completions(&word);
        results.extend(complete_directories(&word, state));
        results
    } else {
        // Paths; when none match, fall back to arguments this command has
        // been given before.
        let results = filter_by_file_type(complete_path(&word, state), &cmd);
        if results.is_empty() {
            record_source("history arguments");
            with_history(history, |h| {
                complete_history_arguments(&cmd, &word, state, h)
            })
        } else {
            record_source("path");
            results
        }
    };

    let completions = requote_completions(completions, &word);
    // What was accepted here before leads, among candidates the typed text
    // matches equally well. Never for the command name itself: there the
    // prefix decides and a learned order would fight it.
    let completions = if is_cmd_pos {
        completions
    } else {
        promote_accepted(completions, &cmd)
    };
    let completions = finalize_completions(completions);

    // Store in cache
    COMPLETION_CACHE.with(|cache| {
        cache.borrow_mut().insert(cache_key, completions.clone());
    });

    (word_start, completions)
}

fn valid_completion_text(text: &str) -> bool {
    text.len() <= MAX_COMPLETION_TEXT_BYTES && crate::terminal_text::is_safe_inline(text)
}

/// Central terminal/execution boundary for every completion source. Candidate
/// text is later inserted into the editable command line, so values containing
/// controls or invisible Unicode are dropped rather than displayed as an
/// escaped spelling and executed as something else. Display-only metadata is
/// escaped and byte-bounded.
fn finalize_completions(completions: Vec<Completion>) -> Vec<Completion> {
    let mut seen = std::collections::HashSet::new();
    completions
        .into_iter()
        .filter(|completion| {
            valid_completion_text(&completion.text)
                // Merged sources repeat texts (pipe suggestions and PATH
                // commands, refs and files); the first, higher-priority
                // spelling wins.
                && seen.insert(completion.text.clone())
        })
        .take(MAX_COMPLETION_ITEMS)
        .map(|mut completion| {
            completion.display =
                crate::terminal_text::escape_inline(&completion.display, MAX_COMPLETION_TEXT_BYTES);
            completion.description = completion.description.as_deref().map(|description| {
                crate::terminal_text::escape_inline(description, MAX_COMPLETION_TEXT_BYTES)
            });
            completion
        })
        .collect()
}

/// Compile -X once for the entire result set. An unescaped & denotes the
/// current word, and a leading ! keeps only matches instead of rejecting them.
pub(crate) fn completion_filter(
    filter: &str,
    word: &str,
    state: &ShellState,
) -> impl Fn(&str) -> bool {
    use crate::glob_match::{CompiledPattern, MatchOptions};
    let mut pattern = String::new();
    let mut chars = filter.strip_prefix('!').unwrap_or(filter).chars();
    while let Some(ch) = chars.next() {
        match ch {
            '&' => pattern.push_str(word),
            '\\' => {
                pattern.push(ch);
                if let Some(next) = chars.next() {
                    pattern.push(next);
                }
            }
            _ => pattern.push(ch),
        }
    }
    let matcher = CompiledPattern::new(
        &pattern,
        MatchOptions {
            extglob: state.shell_opts.extglob,
            nocase: crate::expand::nocasematch(state),
        },
    );
    let inverted = filter.starts_with('!');
    move |text| matcher.matches(&matcher.prepare(text)) == inverted
}

fn apply_completion_spec(
    spec: &crate::environment::CompletionSpec,
    prefix: &str,
    line: &str,
    state: &mut ShellState,
) -> Vec<Completion> {
    let mut completions = Vec::new();

    // -A action / the short flags that name one. Each reaches a source this
    // shell already has, which is what makes a bash-completion `complete -A
    // user su` behave here as it does there.
    for action in &spec.actions {
        completions.extend(action_candidates(action, prefix, state));
    }

    // -W word list
    if let Some(ref words) = spec.word_list {
        for w in words {
            if w.starts_with(prefix) {
                completions.push(Completion {
                    text: w.clone(),
                    display: w.clone(),
                    description: None,
                    kind: CompletionKind::Other,
                    is_dir: false,
                });
            }
        }
    }

    // -F function
    if let Some(ref func_name) = spec.function {
        if let Some(func_body) = state.functions.resolve(func_name) {
            // Set completion variables - push a local scope for these variables
            state.push_local_scope();
            // Bash gives the function the whole command line, and the index
            // of the word being completed within it. Passing only the typed
            // prefix made every `-F` function see a one-word command line,
            // so anything that looked at `${COMP_WORDS[1]}` — which is most
            // of bash-completion — decided it was completing a command name.
            let raw_words = quote_aware_words(line);
            // A trailing space inside a quote or escaped word is still part
            // of that word, not an empty next argument. Preserve raw quoting
            // just as Bash's COMP_WORDS does.
            let (_, current_start) = extract_word_at(line);
            let mut words: Vec<String> =
                raw_words.into_iter().map(|word| word.to_string()).collect();
            if current_start == line.len() || words.is_empty() {
                // The word being completed is the empty one after the space.
                words.push(String::new());
            }
            let cword = words.len().saturating_sub(1);
            // The completion variables are the callback's locals: they vanish
            // with its scope and never disturb a global of the same name.
            if let Some(scope) = state.local_vars_stack.last_mut() {
                use crate::variables::{IndexedArray, VarAttrs, VarValue, Variable};
                for (name, value) in [
                    ("COMP_CWORD", cword.to_string()),
                    ("COMP_LINE", line.to_string()),
                    ("COMP_POINT", line.len().to_string()),
                    // What bash passes as $1/$2/$3 to a `-F` function.
                    ("COMP_KEY", "9".to_string()),
                    ("COMP_TYPE", "9".to_string()),
                ] {
                    scope.vars.insert(name.to_string(), Variable::scalar(value));
                }
                for (name, values) in [("COMP_WORDS", words.clone()), ("COMPREPLY", Vec::new())] {
                    scope.vars.insert(
                        name.to_string(),
                        Variable {
                            value: VarValue::Indexed(IndexedArray::from_values(values)),
                            attrs: VarAttrs::ARRAY,
                        },
                    );
                }
            }
            state
                .positional_stack
                .push(std::mem::take(&mut state.positional_params));
            state.positional_params = vec![
                words.first().cloned().unwrap_or_default(),
                prefix.to_string(),
                words
                    .get(cword.saturating_sub(1))
                    .cloned()
                    .unwrap_or_default(),
            ];

            // Completion is an editor query, not the user's next command.
            // Give its callback a real function context (including `return`)
            // without letting status or control flow leak back to the prompt.
            let saved_exit_code = state.last_exit_code;
            let saved_pipestatus = state.pipestatus.clone();
            let saved_return = (
                state.return_requested,
                state.return_value,
                state.return_depth,
            );
            let saved_loop = (state.loop_break, state.loop_continue, state.loop_depth);
            let saved_abort = (
                state.abort_current_program,
                state.abort_fatal,
                state.abort_to_outer_line,
            );
            let saved_errexit = state.errexit_status.take();
            let saved_failure_exempt = std::mem::replace(&mut state.last_failure_exempt, false);
            let saved_expansion_error = state.expansion_error.take();
            let saved_last_error = state.last_error.take();
            let saved_sub_status = state.last_command_sub_status;
            state.return_requested = false;
            state.return_value = 0;
            state.return_depth += 1;
            state.loop_break = false;
            state.loop_continue = false;
            state.loop_depth = 0;
            state.abort_current_program = false;
            state.abort_fatal = false;
            state.abort_to_outer_line = false;

            // Execute the function
            crate::executor::execute_compound(&func_body, state);

            // Read COMPREPLY
            {
                for reply in &state.array_values("COMPREPLY") {
                    if reply.starts_with(prefix) {
                        completions.push(Completion {
                            text: reply.clone(),
                            display: reply.clone(),
                            description: None,
                            kind: CompletionKind::Other,
                            is_dir: false,
                        });
                    }
                }
            }

            // Clean up - pop the local scope
            state.pop_local_scope();
            state.positional_params = state.positional_stack.pop().unwrap_or_default();
            state.last_exit_code = saved_exit_code;
            state.pipestatus = saved_pipestatus;
            (
                state.return_requested,
                state.return_value,
                state.return_depth,
            ) = saved_return;
            (state.loop_break, state.loop_continue, state.loop_depth) = saved_loop;
            (
                state.abort_current_program,
                state.abort_fatal,
                state.abort_to_outer_line,
            ) = saved_abort;
            state.errexit_status = saved_errexit;
            state.last_failure_exempt = saved_failure_exempt;
            state.expansion_error = saved_expansion_error;
            state.last_error = saved_last_error;
            state.last_command_sub_status = saved_sub_status;
        }
    }

    // -d directory
    if spec.directory {
        completions.extend(complete_directories(prefix, state));
    }

    // -f file
    if spec.file {
        completions.extend(complete_path(prefix, state));
    }

    // -X filter pattern
    if let Some(ref pattern) = spec.filter_pattern {
        let keep = completion_filter(pattern, prefix, state);
        completions.retain(|c| keep(&c.text));
    }

    // -P prefix, -S suffix
    if let Some(ref pfx) = spec.prefix {
        for c in &mut completions {
            c.text = format!("{}{}", pfx, c.text);
        }
    }
    if let Some(ref sfx) = spec.suffix {
        for c in &mut completions {
            c.text = format!("{}{}", c.text, sfx);
        }
    }

    completions
}

/// Only a complete, plain variable name is safe to look up during Tab.
/// In particular, never evaluate parameter operators or a subscript.
fn path_variable<'a>(token: &str, state: &'a ShellState) -> Option<&'a str> {
    let token = token.strip_prefix('$')?;
    let name = if let Some(braced) = token.strip_prefix('{') {
        braced.strip_suffix('}')?
    } else {
        token
    };
    if !crate::environment::is_valid_identifier(name) {
        return None;
    }
    state.get_var(name)
}

/// Resolve the leading path segment for directory lookup only. Keep the
/// variable or tilde spelling in the editor and avoid copying oversized values.
fn expand_completion_prefix(lookup_prefix: &str, state: &ShellState) -> Option<String> {
    let (root, rest) = if lookup_prefix == "~" {
        ("~", "")
    } else {
        lookup_prefix.split_once('/')?
    };
    let home;
    let base = match root {
        "~" => state.home_dir.to_str()?,
        "~+" => state.get_var("PWD")?,
        "~-" => state.get_var("OLDPWD")?,
        variable if variable.starts_with('$') => path_variable(variable, state)?,
        user => {
            home = passwd_home_dir(user.strip_prefix('~')?)?;
            &home
        }
    };
    if base.len().saturating_add(rest.len()) >= MAX_COMPLETION_TEXT_BYTES {
        return None;
    }
    Some(format!("{}/{rest}", base.trim_end_matches('/')))
}

/// Unquoted path variables can turn a single candidate into several argv
/// entries. Quote just that token so an expandable directory stays expandable.
fn quote_path_variable(token: &str, state: &ShellState) -> bool {
    let Some(value) = path_variable(token, state) else {
        return false;
    };
    let ifs = state.get_var("IFS").unwrap_or(" \t\n");
    // For an unusually large IFS, quote conservatively instead of a nested scan.
    ifs.len() > 64
        || value.chars().any(|ch| ifs.contains(ch))
        || value.contains(['*', '?', '['])
        || (state.shell_opts.extglob && value.contains('('))
}

/// The home directory recorded for one user, or `None` when the user is not
/// in the database or the entry has no home field.
fn passwd_home_dir(user: &str) -> Option<String> {
    let content =
        crate::io_guard::read_regular_text(Path::new("/etc/passwd"), MAX_USER_DB_BYTES).ok()?;
    content.lines().find_map(|line| {
        let mut fields = line.split(':');
        (fields.next()? == user).then(|| fields.nth(4).map(str::to_string))?
    })
}

/// `~alice<TAB>` — user names spelled as the home directory they stand for,
/// so accepting one continues into that directory.
fn complete_user_homes(prefix: &str) -> Vec<Completion> {
    rank_prefix_then_fuzzy(complete_users(""), prefix)
        .into_iter()
        .map(|mut completion| {
            completion.display = format!("~{}", completion.text);
            completion.text = format!("~{}/", completion.text);
            completion.is_dir = true;
            completion.kind = CompletionKind::Directory;
            completion
        })
        .collect()
}

/// Keep only the candidates a command can actually open, when it is a command
/// whose argument is a specific kind of file. A prefix that already matches
/// nothing of that kind keeps the unfiltered list rather than showing an
/// empty menu: the guess is a convenience, never a restriction.
fn filter_by_file_type(completions: Vec<Completion>, cmd: &str) -> Vec<Completion> {
    let Some(extensions) = command_file_extensions(cmd) else {
        return completions;
    };
    let filtered: Vec<Completion> = completions
        .iter()
        .filter(|completion| {
            completion.is_dir
                || Path::new(completion.display.as_str())
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .is_some_and(|extension| {
                        extensions
                            .iter()
                            .any(|candidate| candidate.eq_ignore_ascii_case(extension))
                    })
        })
        .cloned()
        .collect();
    // Only directories left means the filter found nothing of its own kind.
    if filtered.iter().any(|completion| !completion.is_dir) {
        filtered
    } else {
        completions
    }
}

/// History expansion: `!!`, `!$`, and `!prefix` for the last command that
/// started that way. The candidate is the designator, not what it expands
/// to — expanding it is the shell's job at submit time — but the description
/// shows the command it would reach, which is the part worth checking.
fn complete_history_expansion(designator: &str, history: &History) -> Vec<Completion> {
    let last = history.last();

    let mut completions = Vec::new();
    if designator.is_empty() || designator.starts_with('!') {
        if let Some(last) = last {
            completions
                .push(Completion::new("!!".to_string(), CompletionKind::Other).with_desc(last));
        }
    }
    let words = last
        .map(crate::history::HistoryWords::parse)
        .unwrap_or_default();
    if designator.is_empty() || designator.starts_with('$') {
        if let Some(word) = words.last {
            completions.push(
                Completion::new("!$".to_string(), CompletionKind::Other)
                    .with_desc(&format!("last argument — {word}")),
            );
        }
    }
    if designator.is_empty() || designator.starts_with('^') {
        if let Some(word) = words.first_argument {
            completions.push(
                Completion::new("!^".to_string(), CompletionKind::Other)
                    .with_desc(&format!("first argument — {word}")),
            );
        }
    }

    // `!git` reaches the most recent command starting with `git`.
    if !designator.is_empty() && designator.chars().next().is_some_and(char::is_alphanumeric) {
        let mut seen = std::collections::HashSet::new();
        for entry in history.iter().rev() {
            if !entry.command.starts_with(designator) {
                continue;
            }
            let head = entry.command.split_whitespace().next().unwrap_or("");
            if head.is_empty() || !seen.insert(head.to_string()) {
                continue;
            }
            completions.push(
                Completion::new(format!("!{head}"), CompletionKind::Other)
                    .with_desc(&entry.command),
            );
            if completions.len() >= MAX_HISTORY_ARG_RESULTS {
                break;
            }
        }
    }
    completions
}

/// `2>&<TAB>` and `>&<TAB>` want a file descriptor, not a file. The set is
/// tiny and fixed: the three standard descriptors, plus `-` to close.
fn redirect_descriptor_completions(before: &str, word: &str) -> Option<Vec<Completion>> {
    let trimmed = before.trim_end_matches([' ', '\t']);
    if !trimmed.ends_with(">&") && !trimmed.ends_with("<&") {
        return None;
    }
    let descriptors = [
        ("1", "standard output"),
        ("2", "standard error"),
        ("0", "standard input"),
        ("-", "close the descriptor"),
    ];
    Some(
        descriptors
            .iter()
            .filter(|(descriptor, _)| descriptor.starts_with(word))
            .map(|(descriptor, desc)| {
                Completion::new((*descriptor).to_string(), CompletionKind::Other).with_desc(desc)
            })
            .collect(),
    )
}

/// Re-spell path candidates in the quoting style the word already uses.
/// A file closes the quote, so the next keystroke lands outside it; a
/// directory leaves it open, because the path continues.
fn requote_completions(completions: Vec<Completion>, word: &str) -> Vec<Completion> {
    let Some((quote, _)) = open_quote_context(word) else {
        return completions;
    };
    completions
        .into_iter()
        .map(|mut completion| {
            // Path completion already encoded the basename in the actual
            // directory's quote context. Decoding it again would confuse
            // literal filename data with the user's expandable prefix.
            if completion.text.starts_with(quote) {
                return completion;
            }
            let raw = unescape_shell_word(&completion.text);
            completion.text.clear();
            completion.text.push(quote);
            push_in_quote(&mut completion.text, &raw, quote);
            if !completion.is_dir {
                completion.text.push(quote);
            }
            completion
        })
        .collect()
}

fn subcommand_completions(
    cmd: &str,
    prefix: &str,
    before: &str,
    state: &mut ShellState,
) -> Option<Vec<Completion>> {
    let before = before.trim();
    let mut words: Vec<&str> = command_words(before).collect();
    let global = cmd == "git" && words.get(1).is_some_and(|arg| arg.starts_with('-'));
    let git_dir = if global {
        match git::globals(&mut words, prefix, state) {
            git::Context::Here => None,
            git::Context::In(dir) => Some(dir),
            git::Context::Menu(items) => return Some(items),
        }
    } else {
        None
    };
    let git_dir = git_dir.as_deref();

    if let ["git", subcommand @ ("push" | "pull" | "fetch"), args @ ..] = words.as_slice() {
        if !prefix.starts_with('-') || (*subcommand == "push" && prefix.starts_with("--repo=")) {
            return Some(git_transport_targets(
                subcommand, args, prefix, state, git_dir,
            ));
        }
    }

    if global && prefix.starts_with('-') && !words.contains(&"--") {
        let menu = state
            .spec_registry
            .resolve_context("git", &words)
            .and_then(|ctx| spec_menu(&ctx, prefix));
        return Some(menu.unwrap_or_default());
    }
    if let (Some(dir), ["git", subcmd, args @ ..]) = (git_dir, words.as_slice()) {
        return Some(git::arguments(dir, subcmd, args, prefix, state));
    }

    // `--` ends the options. Everything after it is an operand however much
    // it looks like a flag, so `rm -- -f<TAB>` means the file named `-f`.
    if words.contains(&"--") {
        return None;
    }
    let word_count = words.len();

    let args = words.get(1..).unwrap_or_default();
    let values = tables::value_choices(cmd, args, prefix.starts_with('-'));
    if !values.is_empty()
        && !state.functions.contains_key(cmd)
        && !state.user_typed_fns.contains_key(cmd)
        && crate::builtins::is_enabled_builtin(cmd, state)
    {
        let choices = values
            .iter()
            .filter(|(value, _)| !value.starts_with("--") || !args.contains(value))
            .map(|(value, desc)| {
                let kind = if value.starts_with('-') {
                    CompletionKind::Flag
                } else {
                    CompletionKind::Subcommand
                };
                Completion::new(value.to_string(), kind).with_desc(desc)
            })
            .collect();
        return Some(rank_prefix_then_fuzzy(choices, prefix));
    }

    if cmd == "cargo" {
        // Keep the inline flag in the insertion but rank only its value.
        let (option, value) = match prefix.split_once('=') {
            Some((flag, value)) if flag.starts_with('-') => (flag, value),
            _ if prefix.len() > 2 && (prefix.starts_with("-F") || prefix.starts_with("-p")) => {
                prefix.split_at(2)
            }
            _ if word_count >= 3 && !prefix.starts_with('-') => (words[word_count - 1], prefix),
            _ => ("", prefix),
        };
        let kind = match option {
            "--bin" => Some(CargoArgKind::Bin),
            "--example" => Some(CargoArgKind::Example),
            "--test" => Some(CargoArgKind::Test),
            "--bench" => Some(CargoArgKind::Bench),
            "--package" | "-p" => Some(CargoArgKind::Package),
            "--features" | "-F" => Some(CargoArgKind::Feature),
            _ => None,
        };
        if let Some(kind) = kind {
            let mut results = complete_cargo_argument(value, kind, args);
            // A feature name isn't a path. Don't substitute filenames when
            // all matching features have already been selected.
            if !results.is_empty() || matches!(kind, CargoArgKind::Feature) {
                let flag = &prefix[..prefix.len() - value.len()];
                for result in &mut results {
                    result.text.insert_str(0, flag);
                }
                return Some(results);
            }
        }
    }

    // Project-native dynamic arguments. Keep flags delegated to JSON specs.
    if !prefix.starts_with('-') {
        if node_script_position(cmd, args) {
            let results = rank_project_arguments(complete_npm_scripts(""), prefix);
            if !results.is_empty() {
                return Some(results);
            }
        }
        let node_uninstall = matches!(
            (cmd, words.get(1).copied().unwrap_or("")),
            (
                "npm",
                "uninstall" | "remove" | "rm" | "un" | "update" | "up"
            ) | (
                "pnpm" | "bun",
                "remove" | "rm" | "uninstall" | "update" | "up"
            ) | ("yarn", "remove" | "upgrade")
        );
        if node_uninstall && word_count >= 2 {
            let results = rank_project_arguments(complete_npm_dependencies(""), prefix);
            if !results.is_empty() {
                return Some(results);
            }
        }
        if matches!(cmd, "make" | "gmake") {
            let chosen = make_selected_goals(args, prefix)?;
            let mut targets = complete_make_targets("");
            targets.retain(|target| !chosen.contains(&target.text));
            let results = rank_project_arguments(targets, prefix);
            if !results.is_empty() {
                return Some(results);
            }
        }
    }

    // Remote destinations for the ssh family, from ~/.ssh/config and
    // known_hosts. An option that expects a local value (`ssh -i <key>`)
    // keeps the default path completion.
    if matches!(
        cmd,
        "ssh" | "sftp" | "mosh" | "ssh-copy-id" | "scp" | "rsync"
    ) && !prefix.starts_with('-')
    {
        let prev = words.last().copied().unwrap_or("");
        let prev_takes_value = SSH_VALUE_OPTIONS.contains(&prev);
        let copy_command = matches!(cmd, "scp" | "rsync");
        // For ssh itself only the destination is a host; anything after it is
        // a remote command and keeps path completion.
        let destination_open = copy_command || ssh_positional_count(&words) == 0;
        if !prev_takes_value && destination_open {
            let mut results = complete_ssh_hosts(prefix, copy_command, &state.home_dir);
            if copy_command {
                results.extend(complete_path(prefix, state));
            }
            if !results.is_empty() {
                return Some(results);
            }
        }
    }

    // Shell-state arguments: variable names for the declaration builtins,
    // alias names, command names, and job specs. These are never paths, so a
    // miss returns an empty list rather than falling back to files.
    if matches!(
        cmd,
        "export" | "unset" | "readonly" | "declare" | "typeset" | "local"
    ) && !prefix.starts_with('-')
        && !prefix.contains('=')
    {
        if cmd != "local"
            && args.iter().any(|arg| {
                arg.strip_prefix(['-', '+'])
                    .is_some_and(|flags| flags.contains(['f', 'F']))
            })
        {
            let mut names: Vec<&String> = state.functions.keys().collect();
            names.sort();
            let completions = names
                .into_iter()
                .map(|n| Completion::new(n.clone(), CompletionKind::Function).with_desc("function"))
                .collect();
            return Some(rank_prefix_then_fuzzy(completions, prefix));
        }
        return Some(rank_prefix_then_fuzzy(
            complete_variable_names("", state),
            prefix,
        ));
    }

    if matches!(cmd, "alias" | "unalias") && !prefix.starts_with('-') && !prefix.contains('=') {
        let mut entries: Vec<(&String, &String)> = state.aliases.iter().collect();
        entries.sort_by_key(|(name, _)| name.as_str());
        let completions = entries
            .into_iter()
            .map(|(name, expansion)| {
                Completion::new(name.clone(), CompletionKind::Alias)
                    .with_desc(&format!("alias for {expansion}"))
            })
            .collect();
        return Some(rank_prefix_then_fuzzy(completions, prefix));
    }

    // `man 3 printf` names a section first. Digits would otherwise fuzzy
    // match every command with a digit in it, which is not what was asked.
    let man_section =
        cmd == "man" && !prefix.is_empty() && prefix.chars().all(|ch| ch.is_ascii_digit());
    if matches!(cmd, "which" | "type" | "whereis" | "man")
        && !prefix.starts_with('-')
        && !man_section
    {
        let results = complete_command(prefix, state, false);
        if !results.is_empty() {
            return Some(results);
        }
    }

    if matches!(cmd, "fg" | "bg" | "disown" | "wait") || (cmd == "kill" && !prefix.starts_with('-'))
    {
        let mut results = complete_job_specs(prefix, state);
        if matches!(cmd, "kill" | "wait") {
            for job in &state.jobs.jobs {
                let pid = job.pid.as_raw().to_string();
                if pid.starts_with(prefix) {
                    results.push(
                        Completion::new(pid, CompletionKind::Other)
                            .with_desc(&format!("{} — {}", job.status, job.command)),
                    );
                }
            }
        }
        if cmd == "kill" {
            let known: std::collections::HashSet<String> =
                results.iter().map(|c| c.text.clone()).collect();
            results.extend(
                complete_system_pids(prefix)
                    .into_iter()
                    .filter(|c| !known.contains(&c.text)),
            );
        }
        return Some(results);
    }

    if cmd == "kill" && prefix.starts_with('-') {
        let results: Vec<Completion> = KILL_SIGNALS
            .iter()
            .filter(|(sig, _)| sig.starts_with(prefix))
            .map(|(sig, desc)| {
                Completion::new(sig.to_string(), CompletionKind::Flag).with_desc(desc)
            })
            .collect();
        if !results.is_empty() {
            return Some(results);
        }
    }

    // A `def` function declares what each parameter is. A `path` parameter
    // completes as a path, a `bool` as true/false — the declaration is the
    // only description of these arguments that exists.
    if let Some(signature) = state.user_signatures.get(cmd).cloned() {
        if !prefix.starts_with('-') {
            // Which parameter this word fills: positionals before it, minus
            // the command itself.
            let position = words
                .iter()
                .skip(1)
                .filter(|word| !word.starts_with('-'))
                .count();
            let param = signature
                .params
                .get(position)
                .or_else(|| signature.params.last().filter(|param| param.rest));
            if let Some(param) = param {
                let results = complete_by_type(&param.kind, &param.name, prefix, state);
                if !results.is_empty() {
                    return Some(results);
                }
            }
        }
    }

    // Test operators. `[ -f x ]` and `[[ -z "$v" ]]` are where the single
    // letters are hardest to remember, and they are a closed set.
    if matches!(cmd, "test" | "[" | "[[") && prefix.starts_with('-') {
        let completions = TEST_OPERATORS
            .iter()
            .map(|(operator, desc)| {
                Completion::new((*operator).to_string(), CompletionKind::Flag).with_desc(desc)
            })
            .collect();
        let ranked = rank_prefix_then_fuzzy(completions, prefix);
        if !ranked.is_empty() {
            return Some(ranked);
        }
    }

    // `man 3 printf`: a section number narrows the page, and each section
    // holds a different kind of thing.
    if cmd == "man" && word_count == 1 && prefix.chars().all(|ch| ch.is_ascii_digit()) {
        let sections = [
            ("1", "user commands"),
            ("2", "system calls"),
            ("3", "library functions"),
            ("4", "device files"),
            ("5", "file formats"),
            ("6", "games"),
            ("7", "conventions and miscellany"),
            ("8", "system administration"),
        ];
        let completions = sections
            .iter()
            .map(|(section, desc)| {
                Completion::new((*section).to_string(), CompletionKind::Other).with_desc(desc)
            })
            .collect();
        let ranked = rank_prefix_then_fuzzy(completions, prefix);
        if !ranked.is_empty() {
            return Some(ranked);
        }
    }

    // Symbolic and numeric modes for the permission commands.
    if matches!(cmd, "chmod") && word_count == 1 && !prefix.starts_with('-') {
        let modes: &[(&str, &str)] = &[
            ("644", "rw-r--r-- — a file others may read"),
            ("600", "rw------- — a private file"),
            ("755", "rwxr-xr-x — a program or directory"),
            ("700", "rwx------ — a private directory"),
            ("664", "rw-rw-r-- — group writable"),
            ("777", "rwxrwxrwx — everyone, everything"),
            ("u+x", "let the owner execute it"),
            ("a+r", "let everyone read it"),
            ("go-w", "take write away from group and others"),
            ("+X", "execute on directories only"),
        ];
        let completions = modes
            .iter()
            .map(|(mode, desc)| {
                Completion::new((*mode).to_string(), CompletionKind::Other).with_desc(desc)
            })
            .collect();
        let ranked = rank_prefix_then_fuzzy(completions, prefix);
        if !ranked.is_empty() {
            return Some(ranked);
        }
    }

    // Options whose value is one of a fixed set. Both spellings: `-X POST`
    // and `--pretty=oneline`.
    if !prefix.starts_with('-') {
        if let Some(previous) = words.last().copied().filter(|word| word.starts_with('-')) {
            if let Some(values) = option_value_choices(cmd, previous) {
                let completions = values
                    .iter()
                    .map(|(value, desc)| {
                        Completion::new((*value).to_string(), CompletionKind::Other).with_desc(desc)
                    })
                    .collect();
                let ranked = rank_prefix_then_fuzzy(completions, prefix);
                if !ranked.is_empty() {
                    return Some(ranked);
                }
            }
        }
    }
    if let Some((option, value_prefix)) = prefix.split_once('=') {
        if let Some(values) = option_value_choices(cmd, option) {
            let completions = values
                .iter()
                .map(|(value, desc)| {
                    Completion::new((*value).to_string(), CompletionKind::Other).with_desc(desc)
                })
                .collect();
            let ranked: Vec<Completion> = rank_prefix_then_fuzzy(completions, value_prefix)
                .into_iter()
                .map(|mut completion| {
                    completion.text = format!("{option}={}", completion.text);
                    completion
                })
                .collect();
            if !ranked.is_empty() {
                return Some(ranked);
            }
        }
    }

    // Version managers keep their interpreters in a fixed directory, so the
    // versions installed here can be offered without running anything.
    if matches!(cmd, "nvm" | "pyenv" | "rbenv" | "jenv") && !prefix.starts_with('-') {
        let takes_version = word_count == 1
            || matches!(
                words.get(1).copied().unwrap_or(""),
                "use"
                    | "install"
                    | "uninstall"
                    | "exec"
                    | "global"
                    | "local"
                    | "shell"
                    | "which"
                    | "prefix"
                    | "alias"
                    | "run"
            );
        if takes_version {
            let results = rank_prefix_then_fuzzy(complete_toolchain_versions(cmd, state), prefix);
            if !results.is_empty() {
                return Some(results);
            }
        }
    }

    // `source <TAB>` next to a virtual environment: its activate script is
    // three directories down, and it is almost always what was meant.
    if matches!(cmd, "source" | ".") && !prefix.starts_with('-') {
        let mut results = complete_venv_activators(state);
        results.retain(|completion| completion.text.starts_with(prefix));
        if !results.is_empty() {
            let mut rest = complete_path(prefix, state);
            rest.retain(|candidate| !results.iter().any(|item| item.text == candidate.text));
            results.extend(filter_by_file_type(rest, cmd));
            return Some(results);
        }
    }

    // jsh's own builtins know their arguments exactly; nothing here needs a
    // probe or a spec file.
    if cmd == "shopt" && !prefix.starts_with('-') {
        let completions = crate::builtins::SHOPT_OPTIONS
            .iter()
            .map(|(name, default_on)| {
                Completion::new((*name).to_string(), CompletionKind::Other).with_desc(
                    if *default_on {
                        "on by default"
                    } else {
                        "off by default"
                    },
                )
            })
            .collect();
        return Some(rank_prefix_then_fuzzy(completions, prefix));
    }

    if cmd == "set" && matches!(words.last().copied(), Some("-o" | "+o")) {
        let completions = crate::builtins::SET_OPTIONS
            .iter()
            .map(|(name, flag)| {
                let completion = Completion::new((*name).to_string(), CompletionKind::Other);
                match flag {
                    Some(flag) => completion.with_desc(&format!("same as -{flag}")),
                    None => completion,
                }
            })
            .collect();
        return Some(rank_prefix_then_fuzzy(completions, prefix));
    }

    if cmd == "hook" && word_count >= 2 {
        let hook_sub = words.get(1).copied().unwrap_or("");
        // `hook add <kind> <function>` / `hook remove <kind> <function>`.
        if matches!(hook_sub, "add" | "remove") && word_count == 2 {
            let kinds = [
                ("precmd", "before each prompt"),
                ("preexec", "before each command runs"),
                ("chpwd", "after the directory changes"),
            ];
            let completions = kinds
                .iter()
                .map(|(name, desc)| {
                    Completion::new((*name).to_string(), CompletionKind::Subcommand).with_desc(desc)
                })
                .collect();
            return Some(rank_prefix_then_fuzzy(completions, prefix));
        }
        if matches!(hook_sub, "add" | "remove") && word_count == 3 {
            // Registered hooks for `remove`, every function for `add`.
            let kind = words.get(2).copied().unwrap_or("");
            let registered: &[String] = match kind {
                "precmd" => &state.hooks.precmd,
                "preexec" => &state.hooks.preexec,
                "chpwd" => &state.hooks.chpwd,
                _ => &[],
            };
            let completions: Vec<Completion> = if hook_sub == "remove" {
                registered
                    .iter()
                    .map(|name| {
                        Completion::new(name.clone(), CompletionKind::Function)
                            .with_desc(&format!("registered {kind} hook"))
                    })
                    .collect()
            } else {
                let mut names: Vec<&String> = state.functions.keys().collect();
                names.sort();
                names
                    .into_iter()
                    .map(|name| {
                        Completion::new(name.clone(), CompletionKind::Function)
                            .with_desc("function")
                    })
                    .collect()
            };
            return Some(rank_prefix_then_fuzzy(completions, prefix));
        }
    }

    if matches!(cmd, "workflow" | "wf") && !prefix.starts_with('-') {
        let workflow_names = || {
            state
                .workflow_registry
                .all()
                .into_iter()
                .map(|workflow| {
                    Completion::new(workflow.name.clone(), CompletionKind::Other)
                        .with_desc(&workflow.description)
                })
                .collect::<Vec<_>>()
        };
        let completions: Vec<Completion> = if word_count == 1 {
            let mut commands = vec![
                Completion::new("list".to_string(), CompletionKind::Subcommand)
                    .with_desc("list available workflows"),
                Completion::new("show".to_string(), CompletionKind::Subcommand)
                    .with_desc("inspect a workflow template"),
                Completion::new("render".to_string(), CompletionKind::Subcommand)
                    .with_desc("render a workflow without executing it"),
            ];
            commands.extend(workflow_names());
            commands
        } else if word_count == 2 && matches!(words.get(1), Some(&"show" | &"render")) {
            workflow_names()
        } else if word_count >= 3 && words.get(1) == Some(&"render") {
            words
                .get(2)
                .and_then(|name| state.workflow_registry.get(name))
                .map(|workflow| {
                    workflow
                        .parameters
                        .iter()
                        .map(|parameter| {
                            Completion::new(
                                format!(
                                    "{}={}",
                                    parameter.name,
                                    parameter.default.as_deref().unwrap_or("")
                                ),
                                CompletionKind::Other,
                            )
                            .with_desc(
                                parameter
                                    .description
                                    .as_deref()
                                    .unwrap_or("workflow parameter"),
                            )
                        })
                        .collect()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let ranked = rank_prefix_then_fuzzy(completions, prefix);
        if !ranked.is_empty() {
            return Some(ranked);
        }
    }

    // kubectl names that live in the local kubeconfig. Resource names would
    // need the API server, and a keystroke must not become a network call.
    if matches!(cmd, "kubectl" | "kubectx" | "kubens" | "helm" | "k9s") {
        let namespace_flag = matches!(words.last().copied(), Some("-n" | "--namespace"));
        if namespace_flag && !prefix.starts_with('-') {
            let results =
                rank_prefix_then_fuzzy(complete_kube_names("", KubeName::Namespace, state), prefix);
            if !results.is_empty() {
                return Some(results);
            }
        }
        if matches!(words.last().copied(), Some("--context")) && !prefix.starts_with('-') {
            let results =
                rank_prefix_then_fuzzy(complete_kube_names("", KubeName::Context, state), prefix);
            if !results.is_empty() {
                return Some(results);
            }
        }
        for (flag, kind) in [
            ("--namespace=", KubeName::Namespace),
            ("--context=", KubeName::Context),
            ("--cluster=", KubeName::Cluster),
            ("--user=", KubeName::User),
        ] {
            if let Some(value) = prefix.strip_prefix(flag) {
                let results: Vec<Completion> =
                    rank_prefix_then_fuzzy(complete_kube_names("", kind, state), value)
                        .into_iter()
                        .map(|mut completion| {
                            completion.text = format!("{flag}{}", completion.text);
                            completion
                        })
                        .collect();
                if !results.is_empty() {
                    return Some(results);
                }
            }
        }
    }

    // `kubectl config use-context <TAB>` and the sibling subcommands.
    if cmd == "kubectl" && words.get(1) == Some(&"config") && word_count >= 3 {
        let kind = match words.get(2).copied().unwrap_or("") {
            "use-context" | "delete-context" | "rename-context" => Some(KubeName::Context),
            "delete-cluster" => Some(KubeName::Cluster),
            "delete-user" => Some(KubeName::User),
            _ => None,
        };
        if let Some(kind) = kind {
            let results = rank_prefix_then_fuzzy(complete_kube_names("", kind, state), prefix);
            if !results.is_empty() {
                return Some(results);
            }
        }
    }

    // `kubectx <TAB>` switches contexts; `kubens <TAB>` switches namespaces.
    if matches!(cmd, "kubectx" | "kubens") && word_count == 1 && !prefix.starts_with('-') {
        let kind = if cmd == "kubectx" {
            KubeName::Context
        } else {
            KubeName::Namespace
        };
        let results = rank_prefix_then_fuzzy(complete_kube_names("", kind, state), prefix);
        if !results.is_empty() {
            return Some(results);
        }
    }

    // `trap 'handler' <TAB>`: the arguments after the handler are signals.
    if cmd == "trap" && word_count >= 2 && !prefix.starts_with('-') {
        let completions = TRAP_SIGNALS
            .iter()
            .map(|(signal, desc)| {
                Completion::new(signal.to_string(), CompletionKind::Other).with_desc(desc)
            })
            .collect();
        return Some(rank_prefix_then_fuzzy(completions, prefix));
    }

    // Unit names for systemctl, probed from systemd itself the bounded way.
    if cmd == "systemctl" && word_count >= 2 && !prefix.starts_with('-') {
        let subcmd = words[1..]
            .iter()
            .find(|w| !w.starts_with('-'))
            .copied()
            .unwrap_or("");
        let user_scope = words.contains(&"--user");
        // `start`/`enable`/`mask` operate on unit files, including units
        // systemd has not loaded; the rest act on loaded units.
        let from_unit_files = matches!(subcmd, "start" | "enable" | "mask" | "cat" | "edit");
        let known_unit_subcmd = from_unit_files
            || matches!(
                subcmd,
                "stop"
                    | "restart"
                    | "reload"
                    | "status"
                    | "disable"
                    | "unmask"
                    | "is-active"
                    | "is-enabled"
                    | "is-failed"
                    | "reset-failed"
                    | "show"
            );
        if known_unit_subcmd {
            let results = rank_prefix_then_fuzzy(
                complete_systemctl_units("", user_scope, from_unit_files),
                prefix,
            );
            if !results.is_empty() {
                return Some(results);
            }
        }
    }

    // `journalctl -u <TAB>` and `--unit=<TAB>` name loaded units too.
    if cmd == "journalctl" {
        let unit_flags = ["-u", "--unit", "--user-unit"];
        let prev = words.last().copied().unwrap_or("");
        if unit_flags.contains(&prev) && !prefix.starts_with('-') {
            let results = rank_prefix_then_fuzzy(
                complete_systemctl_units("", prev == "--user-unit", false),
                prefix,
            );
            if !results.is_empty() {
                return Some(results);
            }
        }
        for flag in ["--unit=", "--user-unit="] {
            if let Some(value) = prefix.strip_prefix(flag) {
                let results: Vec<Completion> = rank_prefix_then_fuzzy(
                    complete_systemctl_units("", flag == "--user-unit=", false),
                    value,
                )
                .into_iter()
                .map(|mut completion| {
                    completion.text = format!("{flag}{}", completion.text);
                    completion
                })
                .collect();
                if !results.is_empty() {
                    return Some(results);
                }
            }
        }
    }

    // Owner and group arguments from /etc/passwd and /etc/group.
    if !prefix.starts_with('-') {
        let first_positional = !words[1..].iter().any(|w| !w.starts_with('-'));
        if cmd == "chown" && first_positional {
            // `user:group` completes the group half once the colon is typed.
            if let Some((user, group_prefix)) = prefix.split_once(':') {
                return Some(
                    rank_prefix_then_fuzzy(complete_groups(""), group_prefix)
                        .into_iter()
                        .map(|mut completion| {
                            completion.text = format!("{user}:{}", completion.text);
                            completion
                        })
                        .collect(),
                );
            }
            let results = rank_prefix_then_fuzzy(complete_users(""), prefix);
            if !results.is_empty() {
                return Some(results);
            }
        }
        if cmd == "chgrp" && first_positional {
            let results = rank_prefix_then_fuzzy(complete_groups(""), prefix);
            if !results.is_empty() {
                return Some(results);
            }
        }
        if matches!(cmd, "su" | "passwd" | "id" | "groups") && first_positional {
            let results = rank_prefix_then_fuzzy(complete_users(""), prefix);
            if !results.is_empty() {
                return Some(results);
            }
        }
    }

    // Option completions for common commands
    if prefix.starts_with('-') {
        let options: &[(&str, &str)] = match cmd {
            "ls" => &[
                ("-l", "long format"),
                ("-a", "include hidden"),
                ("-h", "human readable"),
                ("-r", "reverse order"),
                ("-t", "sort by time"),
                ("-S", "sort by size"),
                ("-R", "recursive"),
                ("-d", "list directories"),
            ],
            "grep" => &[
                ("-i", "case insensitive"),
                ("-v", "invert match"),
                ("-n", "show line numbers"),
                ("-r", "recursive"),
                ("-R", "recursive dereference"),
                ("-l", "list filenames"),
                ("-c", "count matches"),
                ("-o", "only matching parts"),
                ("-E", "extended regex"),
                ("-F", "fixed strings"),
            ],
            "find" => &[
                ("-type", "file type"),
                ("-name", "filename pattern"),
                ("-iname", "case insensitive name"),
                ("-path", "path pattern"),
                ("-regex", "regex pattern"),
                ("-size", "file size"),
                ("-mtime", "modification time"),
                ("-atime", "access time"),
                ("-user", "file owner"),
                ("-exec", "execute command"),
            ],
            "tar" => &[
                ("-c", "create archive"),
                ("-x", "extract archive"),
                ("-t", "list contents"),
                ("-v", "verbose"),
                ("-z", "gzip compression"),
                ("-j", "bzip2 compression"),
                ("-f", "archive file"),
                ("-C", "change directory"),
            ],
            "rm" => &[
                ("-r", "recursive"),
                ("-f", "force"),
                ("-i", "interactive"),
                ("-v", "verbose"),
            ],
            "cp" => &[
                ("-r", "recursive"),
                ("-i", "interactive"),
                ("-v", "verbose"),
                ("-a", "preserve all"),
                ("-p", "preserve properties"),
            ],
            "mkdir" => &[("-p", "create parents"), ("-m", "mode"), ("-v", "verbose")],
            "chmod" => &[
                ("-R", "recursive"),
                ("-v", "verbose"),
                ("-c", "report changes only"),
                ("--reference", "copy another file's mode"),
            ],
            _ => COMMON_FLAGS
                .iter()
                .find(|(name, _)| *name == cmd)
                .map(|(_, flags)| *flags)
                .unwrap_or(&[]),
        };

        if !options.is_empty() {
            let completions = options
                .iter()
                .map(|(opt, desc)| {
                    Completion::new((*opt).to_string(), CompletionKind::Flag).with_desc(desc)
                })
                .collect::<Vec<_>>();
            let ranked = rank_prefix_then_fuzzy(completions, prefix);
            if !ranked.is_empty() {
                return Some(ranked);
            }
        }
    }

    // First-level subcommands with descriptions
    if word_count == 1 && !prefix.starts_with('-') {
        let subs: &[(&str, &str)] = match cmd {
            "git" => &[
                ("add", "Stage changes"),
                ("bisect", "Binary search for bugs"),
                ("blame", "Show line annotations"),
                ("branch", "List/create branches"),
                ("checkout", "Switch branches/restore files"),
                ("cherry-pick", "Apply commit changes"),
                ("clone", "Clone a repository"),
                ("commit", "Record changes"),
                ("config", "Get/set configuration"),
                ("diff", "Show changes"),
                ("fetch", "Download objects/refs"),
                ("grep", "Search tracked files"),
                ("init", "Create empty repository"),
                ("log", "Show commit log"),
                ("merge", "Join branches"),
                ("mv", "Move/rename files"),
                ("pull", "Fetch and merge"),
                ("push", "Update remote refs"),
                ("rebase", "Reapply commits"),
                ("remote", "Manage remotes"),
                ("reset", "Reset HEAD"),
                ("restore", "Restore working tree"),
                ("revert", "Revert commits"),
                ("rm", "Remove files"),
                ("show", "Show objects"),
                ("stash", "Stash changes"),
                ("status", "Show working tree status"),
                ("switch", "Switch branches"),
                ("tag", "Manage tags"),
                ("worktree", "Manage worktrees"),
            ],
            "cargo" => &[
                ("add", "Add dependency"),
                ("bench", "Run benchmarks"),
                ("build", "Compile project"),
                ("check", "Check for errors"),
                ("clean", "Remove artifacts"),
                ("clippy", "Run linter"),
                ("doc", "Build documentation"),
                ("fetch", "Fetch dependencies"),
                ("fix", "Auto-fix warnings"),
                ("fmt", "Format code"),
                ("init", "Init in existing dir"),
                ("install", "Install binary"),
                ("new", "Create new project"),
                ("publish", "Publish to crates.io"),
                ("remove", "Remove dependency"),
                ("run", "Run binary"),
                ("search", "Search crates.io"),
                ("test", "Run tests"),
                ("tree", "Show dependency tree"),
                ("uninstall", "Remove binary"),
                ("update", "Update dependencies"),
            ],
            "docker" => &[
                ("build", "Build image"),
                ("compose", "Multi-container apps"),
                ("container", "Manage containers"),
                ("cp", "Copy files"),
                ("create", "Create container"),
                ("exec", "Run in container"),
                ("image", "Manage images"),
                ("images", "List images"),
                ("kill", "Kill container"),
                ("logs", "View logs"),
                ("network", "Manage networks"),
                ("ps", "List containers"),
                ("pull", "Pull image"),
                ("push", "Push image"),
                ("restart", "Restart container"),
                ("rm", "Remove container"),
                ("rmi", "Remove image"),
                ("run", "Create and run"),
                ("start", "Start container"),
                ("stop", "Stop container"),
                ("tag", "Tag image"),
                ("volume", "Manage volumes"),
            ],
            "systemctl" => &[
                ("daemon-reload", "Reload unit files"),
                ("disable", "Disable unit"),
                ("edit", "Edit unit file"),
                ("enable", "Enable unit"),
                ("is-active", "Check if active"),
                ("is-enabled", "Check if enabled"),
                ("list-units", "List loaded units"),
                ("reload", "Reload unit"),
                ("restart", "Restart unit"),
                ("start", "Start unit"),
                ("status", "Show status"),
                ("stop", "Stop unit"),
            ],
            "npm" => &[
                ("audit", "Security audit"),
                ("build", "Build package"),
                ("cache", "Manage cache"),
                ("ci", "Clean install"),
                ("clean", "Clean project"),
                ("config", "Manage config"),
                ("create", "Create package"),
                ("exec", "Run package binary"),
                ("init", "Init package.json"),
                ("install", "Install packages"),
                ("link", "Symlink package"),
                ("list", "List installed"),
                ("outdated", "Check outdated"),
                ("pack", "Create tarball"),
                ("publish", "Publish package"),
                ("rebuild", "Rebuild native"),
                ("remove", "Remove package"),
                ("run", "Run script"),
                ("search", "Search registry"),
                ("start", "Start script"),
                ("test", "Run tests"),
                ("uninstall", "Uninstall package"),
                ("update", "Update packages"),
                ("version", "Bump version"),
            ],
            "hook" => &[
                ("add", "Add hook"),
                ("remove", "Remove hook"),
                ("list", "List hooks"),
            ],
            "bookmark" => &[
                ("add", "Add bookmark"),
                ("go", "Go to bookmark"),
                ("ls", "List bookmarks"),
                ("rm", "Remove bookmark"),
            ],
            "kubectl" => &[
                ("apply", "Apply configuration"),
                ("attach", "Attach to container"),
                ("auth", "Check authorization"),
                ("config", "Modify kubeconfig"),
                ("create", "Create resource"),
                ("delete", "Delete resources"),
                ("describe", "Show resource details"),
                ("diff", "Diff configurations"),
                ("edit", "Edit resource"),
                ("exec", "Execute in container"),
                ("expose", "Expose as service"),
                ("get", "Display resources"),
                ("label", "Update labels"),
                ("logs", "Print container logs"),
                ("patch", "Patch resource"),
                ("port-forward", "Forward ports"),
                ("proxy", "Run API proxy"),
                ("rollout", "Manage rollouts"),
                ("run", "Run pod"),
                ("scale", "Scale replicas"),
                ("set", "Set resource fields"),
                ("top", "Resource usage"),
                ("version", "Print version"),
            ],
            "pip" | "pip3" => &[
                ("install", "Install packages"),
                ("uninstall", "Uninstall packages"),
                ("download", "Download packages"),
                ("freeze", "Output installed"),
                ("list", "List installed"),
                ("show", "Show package info"),
                ("search", "Search PyPI"),
                ("wheel", "Build wheels"),
                ("hash", "Compute hashes"),
                ("check", "Verify packages"),
                ("config", "Manage config"),
                ("cache", "Manage cache"),
            ],
            "go" => &[
                ("build", "Compile packages"),
                ("clean", "Remove objects"),
                ("doc", "Show documentation"),
                ("env", "Print environment"),
                ("fix", "Update packages"),
                ("fmt", "Format source"),
                ("generate", "Run go generate"),
                ("get", "Download modules"),
                ("install", "Compile and install"),
                ("list", "List packages"),
                ("mod", "Module maintenance"),
                ("run", "Compile and run"),
                ("test", "Run tests"),
                ("tool", "Run go tool"),
                ("version", "Print version"),
                ("vet", "Report issues"),
                ("work", "Workspace mode"),
            ],
            // `help <cmd>` reaches every command in the unified catalog,
            // including summary-only and pipeline-context value commands.
            "help" => {
                let mut completions: Vec<Completion> = crate::command_catalog::entries()
                    .iter()
                    .map(|command| Completion {
                        text: command.name.to_string(),
                        display: command.name.to_string(),
                        description: Some(command.summary().to_string()),
                        kind: CompletionKind::Subcommand,
                        is_dir: false,
                    })
                    .collect();
                completions.extend(state.user_signatures.values().map(|signature| {
                    Completion::new(signature.name.clone(), CompletionKind::Function)
                        .with_desc(&signature.desc)
                }));
                return Some(rank_prefix_then_fuzzy(completions, prefix));
            }
            // `error <subcmd>` — currently just `make`.
            "error" => {
                let subs = [("make", "Raise a structured error with a message")];
                let completions: Vec<Completion> = subs
                    .iter()
                    .filter(|(n, _)| n.starts_with(prefix))
                    .map(|(n, d)| Completion {
                        text: n.to_string(),
                        display: n.to_string(),
                        description: Some(d.to_string()),
                        kind: CompletionKind::Subcommand,
                        is_dir: false,
                    })
                    .collect();
                return Some(completions);
            }
            _ => return None,
        };

        let mut completions = subs
            .iter()
            .map(|(name, desc)| Completion {
                text: name.to_string(),
                display: name.to_string(),
                description: Some(desc.to_string()),
                kind: CompletionKind::Subcommand,
                is_dir: false,
            })
            .collect::<Vec<_>>();

        // A Git alias is a subcommand this repository defines, so it belongs
        // in the same list, described by what it stands for.
        if cmd == "git" && git_dir.is_none() {
            for alias in complete_git_aliases("") {
                if !completions.iter().any(|item| item.text == alias.text) {
                    completions.push(alias);
                }
            }
        }

        return Some(rank_prefix_then_fuzzy(completions, prefix));
    }

    // Second-level: git context-aware completions
    // Flags come from the richer JSON command spec below. Dynamic Git argument
    // completion must not swallow inputs such as `git push -` or `git switch -`.
    if cmd == "git" && word_count >= 2 && !prefix.starts_with('-') {
        let subcmd = words.get(1).copied().unwrap_or("");
        match subcmd {
            // Deleting a branch names a branch, never a tag or a remote ref,
            // and never the branch that is checked out — Git would refuse.
            "branch"
                if words
                    .iter()
                    .skip(2)
                    .any(|word| matches!(*word, "-d" | "-D" | "--delete")) =>
            {
                let current = state.cached_git_branch.as_deref();
                let branches = complete_git_local_branches(prefix, current);
                return Some(rank_project_arguments(branches, prefix));
            }
            "checkout" | "switch" | "merge" | "rebase" | "branch" | "diff" | "log" => {
                // All refs, prefix matches first, fuzzy when nothing starts
                // with the typed text (`git checkout rel21` → release-2.1).
                return Some(rank_project_arguments(
                    complete_git_refs(prefix, GitRefMode::Revision),
                    prefix,
                ));
            }
            "config" => {
                // `--get`/`--unset` name a key that exists here; otherwise
                // the well-known keys are what someone is reaching for.
                let existing = words
                    .iter()
                    .skip(2)
                    .any(|word| matches!(*word, "--get" | "--get-all" | "--unset" | "--unset-all"));
                let mut results = if existing {
                    complete_git_config_keys("")
                } else {
                    Vec::new()
                };
                if results.is_empty() {
                    results = complete_git_config_keys("");
                    for (key, description) in GIT_CONFIG_KEYS {
                        if !results.iter().any(|item| item.text == *key) {
                            results.push(
                                Completion::new((*key).to_string(), CompletionKind::Other)
                                    .with_desc(description),
                            );
                        }
                    }
                }
                return Some(rank_prefix_then_fuzzy(results, prefix));
            }
            "worktree" if word_count == 2 => {
                let subs = [
                    ("add", "Create a worktree"),
                    ("list", "List worktrees"),
                    ("lock", "Prevent pruning"),
                    ("move", "Move a worktree"),
                    ("prune", "Remove stale entries"),
                    ("remove", "Remove a worktree"),
                    ("repair", "Repair worktree links"),
                    ("unlock", "Allow pruning"),
                ];
                let completions = subs
                    .iter()
                    .map(|(name, desc)| {
                        Completion::new((*name).to_string(), CompletionKind::Subcommand)
                            .with_desc(desc)
                    })
                    .collect();
                return Some(rank_prefix_then_fuzzy(completions, prefix));
            }
            "worktree" if word_count >= 3 => {
                if matches!(
                    words.get(2).copied().unwrap_or(""),
                    "remove" | "lock" | "unlock" | "move" | "repair"
                ) {
                    let results = rank_prefix_then_fuzzy(complete_git_worktrees(""), prefix);
                    if !results.is_empty() {
                        return Some(results);
                    }
                }
            }
            "tag"
                if words
                    .iter()
                    .skip(2)
                    .any(|word| matches!(*word, "-d" | "--delete" | "-v" | "--verify")) =>
            {
                let results = rank_project_arguments(complete_git_tags(prefix), prefix);
                if !results.is_empty() {
                    return Some(results);
                }
            }
            "add" => {
                return Some(rank_prefix_then_fuzzy(
                    complete_git_dirty_files("", "add"),
                    prefix,
                ));
            }
            "restore" => {
                if matches!(words.last(), Some(&"--source" | &"-s")) {
                    return Some(rank_project_arguments(
                        complete_git_refs(prefix, GitRefMode::Revision),
                        prefix,
                    ));
                }
                let context = if words
                    .iter()
                    .skip(2)
                    .any(|word| *word == "--staged" || *word == "-S")
                {
                    "restore_staged"
                } else {
                    "restore"
                };
                return Some(rank_prefix_then_fuzzy(
                    complete_git_dirty_files("", context),
                    prefix,
                ));
            }
            "reset" => {
                let mut results =
                    rank_project_arguments(complete_git_refs(prefix, GitRefMode::Revision), "");
                results.extend(complete_git_dirty_files("", "reset"));
                return Some(rank_prefix_then_fuzzy(results, prefix));
            }
            "stash" if word_count == 2 => {
                // stash subcommands
                let subs = &[
                    ("push", "Stash changes"),
                    ("pop", "Apply and drop"),
                    ("apply", "Apply stash"),
                    ("drop", "Drop stash"),
                    ("list", "List stashes"),
                    ("show", "Show stash"),
                    ("clear", "Clear all stashes"),
                ];
                let completions = subs
                    .iter()
                    .map(|(name, desc)| Completion {
                        text: name.to_string(),
                        display: name.to_string(),
                        description: Some(desc.to_string()),
                        kind: CompletionKind::Subcommand,
                        is_dir: false,
                    })
                    .collect();
                return Some(rank_prefix_then_fuzzy(completions, prefix));
            }
            "stash" if word_count >= 3 => {
                let stash_sub = words.get(2).copied().unwrap_or("");
                if stash_sub == "pop"
                    || stash_sub == "apply"
                    || stash_sub == "drop"
                    || stash_sub == "show"
                {
                    return Some(complete_git_stashes(prefix));
                }
            }
            "cherry-pick" | "revert" => {
                return Some(complete_git_recent_commits(prefix));
            }
            "remote" if word_count == 2 => {
                let subs = &[
                    ("add", "Add remote"),
                    ("remove", "Remove remote"),
                    ("rename", "Rename remote"),
                    ("show", "Show remote"),
                    ("prune", "Prune stale refs"),
                    ("update", "Fetch updates"),
                ];
                let completions = subs
                    .iter()
                    .map(|(name, desc)| Completion {
                        text: name.to_string(),
                        display: name.to_string(),
                        description: Some(desc.to_string()),
                        kind: CompletionKind::Subcommand,
                        is_dir: false,
                    })
                    .collect();
                return Some(rank_prefix_then_fuzzy(completions, prefix));
            }
            "remote" if word_count >= 3 => {
                return Some(rank_project_arguments(complete_git_remotes(""), prefix));
            }
            _ => {}
        }
    }

    // Second-level: docker compose subcommands
    if cmd == "docker" && word_count == 2 {
        let subcmd = words.get(1).copied().unwrap_or("");
        if subcmd == "compose" {
            let subs = &[
                "build", "config", "create", "down", "events", "exec", "images", "kill", "logs",
                "ls", "pause", "port", "ps", "pull", "push", "restart", "rm", "run", "start",
                "stop", "top", "unpause", "up",
            ];
            let completions = subs
                .iter()
                .map(|s| Completion {
                    text: s.to_string(),
                    display: s.to_string(),
                    description: None,
                    kind: CompletionKind::Subcommand,
                    is_dir: false,
                })
                .collect::<Vec<_>>();
            return Some(rank_prefix_then_fuzzy(completions, prefix));
        }
    }

    // `docker compose <sub> <TAB>` and `docker-compose <sub> <TAB>` name
    // services from the project's own compose file.
    {
        let compose_sub = if cmd == "docker" && words.get(1) == Some(&"compose") {
            words.get(2).copied()
        } else if cmd == "docker-compose" {
            words.get(1).copied()
        } else {
            None
        };
        if let Some(compose_sub) = compose_sub {
            let takes_services = matches!(
                compose_sub,
                "up" | "down"
                    | "start"
                    | "stop"
                    | "restart"
                    | "logs"
                    | "exec"
                    | "run"
                    | "build"
                    | "pull"
                    | "push"
                    | "ps"
                    | "rm"
                    | "kill"
                    | "pause"
                    | "unpause"
                    | "top"
                    | "images"
                    | "port"
                    | "create"
                    | "config"
            );
            // `exec`/`run` take one service, then a command inside it.
            let single_service = matches!(compose_sub, "exec" | "run");
            let service_index = if cmd == "docker" { 3 } else { 2 };
            let service_named = words
                .iter()
                .skip(service_index)
                .any(|word| !word.starts_with('-'));
            if takes_services && !prefix.starts_with('-') && !(single_service && service_named) {
                let results = rank_prefix_then_fuzzy(complete_compose_services(""), prefix);
                if !results.is_empty() {
                    return Some(results);
                }
            }
        }
    }

    // Second-level: docker container and image names from the local daemon,
    // probed the same bounded way Git arguments are.
    if cmd == "docker" && word_count >= 2 && !prefix.starts_with('-') {
        // `docker container stop` and `docker image rm` name the same targets
        // one level deeper.
        let (subcmd, target_index) = match words.get(1).copied().unwrap_or("") {
            "container" | "image" if word_count >= 3 => (words.get(2).copied().unwrap_or(""), 3),
            other => (other, 2),
        };
        let running_only = matches!(
            subcmd,
            "exec"
                | "attach"
                | "stop"
                | "restart"
                | "kill"
                | "pause"
                | "unpause"
                | "top"
                | "port"
                | "stats"
                | "update"
        );
        let any_state = matches!(
            subcmd,
            "start"
                | "rm"
                | "logs"
                | "inspect"
                | "cp"
                | "commit"
                | "wait"
                | "diff"
                | "export"
                | "rename"
        );
        let image_arg = matches!(subcmd, "rmi" | "run" | "push" | "tag" | "history" | "save");
        // `docker exec app bash -c <TAB>`: once the single target is named,
        // the rest belongs to the command inside the container.
        let single_target = matches!(subcmd, "exec" | "attach" | "run");
        let target_named = words
            .iter()
            .skip(target_index)
            .any(|word| !word.starts_with('-'));
        if (running_only || any_state || image_arg) && !(single_target && target_named) {
            let results = if image_arg {
                rank_prefix_then_fuzzy(complete_docker_images(""), prefix)
            } else {
                rank_prefix_then_fuzzy(complete_docker_containers("", any_state), prefix)
            };
            if !results.is_empty() {
                return Some(results);
            }
        }
    }

    // Second-level: bookmark name completion for go/rm
    if cmd == "bookmark" && word_count == 2 {
        let subcmd = words.get(1).copied().unwrap_or("");
        if subcmd == "go" || subcmd == "rm" {
            if let Ok(db) = crate::bookmarks::get_bookmark_db().lock() {
                let completions = db
                    .names()
                    .into_iter()
                    .map(|n| Completion {
                        text: n.clone(),
                        display: n,
                        description: Some("bookmark".to_string()),
                        kind: CompletionKind::Other,
                        is_dir: false,
                    })
                    .collect::<Vec<_>>();
                return Some(rank_prefix_then_fuzzy(completions, prefix));
            }
        }
    }

    None
}

/// Count destination-shaped words after an ssh-family command: everything
/// that is neither an option nor the value an option consumes.
fn ssh_positional_count(words: &[&str]) -> usize {
    let mut count = 0;
    let mut index = 1;
    while index < words.len() {
        let word = words[index];
        if word == "--" {
            count += words.len() - index - 1;
            break;
        }
        if word.starts_with('-') && word.len() > 1 {
            if SSH_VALUE_OPTIONS.contains(&word) {
                index += 1;
            }
        } else {
            count += 1;
        }
        index += 1;
    }
    count
}

fn complete_ssh_hosts(prefix: &str, colon_suffix: bool, home: &Path) -> Vec<Completion> {
    // `host:path` is already a remote path; nothing useful to offer.
    if prefix.contains(':') {
        return Vec::new();
    }
    let (user_prefix, host_prefix) = match prefix.rfind('@') {
        Some(pos) => (&prefix[..=pos], &prefix[pos + 1..]),
        None => ("", prefix),
    };

    let mut candidates: Vec<(String, &'static str)> = Vec::new();
    let mut seen_files = Vec::new();
    for host in ssh_config_hosts(&home.join(".ssh/config"), home, &mut seen_files, 0) {
        candidates.push((host, "ssh config"));
    }
    if let Ok(content) = crate::io_guard::read_regular_text(
        &home.join(".ssh/known_hosts"),
        MAX_COMPLETION_PROJECT_FILE_BYTES,
    ) {
        let mut known = parse_known_hosts(&content);
        known.sort();
        for host in known {
            candidates.push((host, "known host"));
        }
    }

    let mut seen = std::collections::HashSet::new();
    let hosts: Vec<Completion> = candidates
        .into_iter()
        .filter(|(host, _)| seen.insert(host.clone()))
        .take(MAX_COMPLETION_ITEMS)
        .map(|(host, source)| Completion::new(host, CompletionKind::Other).with_desc(source))
        .collect();

    // Rank on the bare host, then restore the user@ and scp colon spelling.
    rank_prefix_then_fuzzy(hosts, host_prefix)
        .into_iter()
        .map(|mut completion| {
            completion.text = if colon_suffix {
                format!("{user_prefix}{}:", completion.text)
            } else {
                format!("{user_prefix}{}", completion.text)
            };
            completion
        })
        .collect()
}

/// `Host` aliases and the argument of every `Include`, in one pass.
fn parse_ssh_config_directives(content: &str) -> (Vec<String>, Vec<String>) {
    let mut hosts = Vec::new();
    let mut includes = Vec::new();
    for line in content.lines() {
        let line = line.trim();
        let Some((keyword, rest)) = line.split_once(|ch: char| ch.is_whitespace() || ch == '=')
        else {
            continue;
        };
        if keyword.eq_ignore_ascii_case("include") {
            includes.extend(rest.split_whitespace().map(str::to_string));
            continue;
        }
        // `Match host foo` describes when a block applies; the word after it
        // is a condition, not an alias someone can type.
        if !keyword.eq_ignore_ascii_case("host") {
            continue;
        }
        for pattern in rest.split_whitespace() {
            if pattern.contains('*') || pattern.contains('?') || pattern.starts_with('!') {
                continue;
            }
            hosts.push(pattern.to_string());
        }
    }
    (hosts, includes)
}

/// How far `Include` chains are followed, and how many files in total. Both
/// bound work done per keystroke; ssh's own limit is 16 levels.
const MAX_SSH_INCLUDE_DEPTH: usize = 8;
const MAX_SSH_CONFIG_FILES: usize = 64;

/// Host aliases from one ssh_config and everything it includes. Relative
/// include paths resolve against `~/.ssh`, as ssh resolves them for a user
/// config, and a file already read is not read again, so an include cycle
/// terminates.
fn ssh_config_hosts(
    path: &Path,
    home: &Path,
    seen: &mut Vec<PathBuf>,
    depth: usize,
) -> Vec<String> {
    if depth > MAX_SSH_INCLUDE_DEPTH || seen.len() >= MAX_SSH_CONFIG_FILES {
        return Vec::new();
    }
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    if seen.contains(&canonical) {
        return Vec::new();
    }
    seen.push(canonical);

    let Ok(content) = crate::io_guard::read_regular_text(path, MAX_COMPLETION_PROJECT_FILE_BYTES)
    else {
        return Vec::new();
    };
    let (mut hosts, includes) = parse_ssh_config_directives(&content);
    for include in includes {
        for included in expand_ssh_include(&include, home) {
            hosts.extend(ssh_config_hosts(&included, home, seen, depth + 1));
        }
    }
    hosts
}

/// Resolve one `Include` argument to the files it names, expanding a trailing
/// glob against the directory it sits in. `~` and a bare relative path both
/// resolve the way ssh resolves them in a user config.
fn expand_ssh_include(pattern: &str, home: &Path) -> Vec<PathBuf> {
    let resolved = if let Some(rest) = pattern.strip_prefix("~/") {
        home.join(rest)
    } else if pattern.starts_with('/') {
        PathBuf::from(pattern)
    } else {
        home.join(".ssh").join(pattern)
    };

    let Some(name) = resolved.file_name().and_then(|name| name.to_str()) else {
        return Vec::new();
    };
    if !name.contains('*') && !name.contains('?') && !name.contains('[') {
        return vec![resolved];
    }
    let Some(parent) = resolved.parent() else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir(parent) else {
        return Vec::new();
    };
    let mut matched: Vec<PathBuf> = entries
        .flatten()
        .filter(|entry| {
            entry
                .file_type()
                .map(|kind| kind.is_file())
                .unwrap_or(false)
                && entry
                    .file_name()
                    .to_str()
                    .is_some_and(|candidate| crate::glob_match::glob_match(name, candidate))
        })
        .map(|entry| entry.path())
        .take(MAX_SSH_CONFIG_FILES)
        .collect();
    matched.sort();
    matched
}

/// Plain host names from a known_hosts document. Hashed entries cannot be
/// completed, and raw IPv6 addresses need brackets ssh syntax elsewhere does
/// not use, so both are skipped.
fn parse_known_hosts(content: &str) -> Vec<String> {
    let mut hosts = Vec::new();
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('|') {
            continue;
        }
        let mut fields = line.split_whitespace();
        let mut field = fields.next().unwrap_or("");
        // `@cert-authority`/`@revoked` markers shift the host field right.
        if field.starts_with('@') {
            field = fields.next().unwrap_or("");
        }
        for host in field.split(',') {
            let host = host
                .strip_prefix('[')
                .and_then(|h| h.split_once("]:"))
                .map(|(h, _)| h)
                .unwrap_or(host);
            if host.is_empty() || host.contains(':') || host.contains('*') || host.contains('?') {
                continue;
            }
            hosts.push(host.to_string());
        }
    }
    hosts
}

/// Bare variable names for `export`/`unset`/`declare`-style builtins.
fn complete_variable_names(prefix: &str, state: &ShellState) -> Vec<Completion> {
    state
        .visible_variables()
        .into_iter()
        .filter(|(name, _, _)| name.starts_with(prefix))
        .map(|(name, slot, var)| {
            Completion::new(name.to_string(), CompletionKind::Variable)
                .with_desc(variable_kind_description(slot, var))
        })
        .collect()
}

fn complete_job_specs(prefix: &str, state: &ShellState) -> Vec<Completion> {
    state
        .jobs
        .jobs
        .iter()
        .filter_map(|job| {
            let spec = format!("%{}", job.id);
            if !spec.starts_with(prefix) {
                return None;
            }
            Some(
                Completion::new(spec, CompletionKind::Other)
                    .with_desc(&format!("{} — {}", job.status, job.command)),
            )
        })
        .collect()
}

/// `${PREFIX` completion: same candidates as `$PREFIX`, spelled with braces
/// and closed so the result is immediately valid.
fn complete_variable_braced(prefix: &str, state: &ShellState) -> Vec<Completion> {
    complete_variable(prefix, state)
        .into_iter()
        .map(|mut completion| {
            if let Some(name) = completion.text.strip_prefix('$') {
                if !name.starts_with('{') {
                    completion.text = format!("${{{name}}}");
                }
            }
            completion
        })
        .collect()
}

fn z_frecency_completions(prefix: &str) -> Vec<Completion> {
    let Ok(db) = crate::zjump::get_z_db().lock() else {
        return Vec::new();
    };
    let entries = db.list();
    z_entry_completions(&entries, prefix)
}

/// Highest-frecency directories whose path contains the typed prefix, the
/// same matching `z` itself applies.
fn z_entry_completions(entries: &[(String, f64)], prefix: &str) -> Vec<Completion> {
    let needle = unescape_shell_word(prefix).to_lowercase();
    entries
        .iter()
        .filter(|(path, _)| needle.is_empty() || path.to_lowercase().contains(&needle))
        .take(8)
        .map(|(path, _)| Completion {
            text: escape_shell_word(path),
            display: path.clone(),
            description: Some("frecent directory".to_string()),
            kind: CompletionKind::Directory,
            is_dir: false,
        })
        .collect()
}

const MAX_DOCKER_COMPLETION_BYTES: usize = 1024 * 1024;
const HELPER_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
const MAX_SYSTEM_PID_RESULTS: usize = 30;

/// Run a trusted helper with bounded output and time, for completion probes.
fn bounded_helper_stdout(helper: &str, args: &[&str], max_bytes: usize) -> Option<String> {
    probe_text_once(&format!("{helper}:{}", args.join(" ")), || {
        let path = crate::io_guard::trusted_helper(helper)?;
        let mut command = std::process::Command::new(path);
        command.args(args);
        let output = crate::io_guard::bounded_command_output(
            &mut command,
            max_bytes,
            64 * 1024,
            HELPER_PROBE_TIMEOUT,
        )
        .ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
    })
}

fn bounded_docker_stdout(args: &[&str]) -> Option<String> {
    bounded_helper_stdout("docker", args, MAX_DOCKER_COMPLETION_BYTES)
}

fn complete_docker_containers(prefix: &str, include_stopped: bool) -> Vec<Completion> {
    let format = "{{.Names}}\t{{.Image}}\t{{.Status}}";
    let args: &[&str] = if include_stopped {
        &["ps", "-a", "--format", format]
    } else {
        &["ps", "--format", format]
    };
    let Some(output) = bounded_docker_stdout(args) else {
        return Vec::new();
    };
    parse_docker_containers(&output, prefix)
}

fn parse_docker_containers(output: &str, prefix: &str) -> Vec<Completion> {
    output
        .lines()
        .filter_map(|line| {
            let mut parts = line.split('\t');
            let name = parts.next()?.trim();
            if name.is_empty() || !name.starts_with(prefix) {
                return None;
            }
            let image = parts.next().unwrap_or("").trim();
            let status = parts.next().unwrap_or("").trim();
            let description = match (image.is_empty(), status.is_empty()) {
                (false, false) => format!("{image} — {status}"),
                (false, true) => image.to_string(),
                _ => status.to_string(),
            };
            Some(Completion::new(name.to_string(), CompletionKind::Other).with_desc(&description))
        })
        .take(MAX_COMPLETION_ITEMS)
        .collect()
}

fn complete_docker_images(prefix: &str) -> Vec<Completion> {
    let Some(output) =
        bounded_docker_stdout(&["images", "--format", "{{.Repository}}:{{.Tag}}\t{{.Size}}"])
    else {
        return Vec::new();
    };
    parse_docker_images(&output, prefix)
}

fn parse_docker_images(output: &str, prefix: &str) -> Vec<Completion> {
    let mut seen = std::collections::HashSet::new();
    output
        .lines()
        .filter_map(|line| {
            let mut parts = line.split('\t');
            let mut reference = parts.next()?.trim();
            // An untagged image shows as `repo:<none>`; the repository alone
            // is still a valid argument. Fully dangling images are skipped.
            if reference.contains("<none>") {
                reference = reference.strip_suffix(":<none>")?;
                if reference.contains("<none>") {
                    return None;
                }
            }
            if !reference.starts_with(prefix) || !seen.insert(reference.to_string()) {
                return None;
            }
            let size = parts.next().unwrap_or("").trim();
            let completion = Completion::new(reference.to_string(), CompletionKind::Other);
            Some(if size.is_empty() {
                completion
            } else {
                completion.with_desc(size)
            })
        })
        .take(MAX_COMPLETION_ITEMS)
        .collect()
}

/// The current user's own processes from /proc, newest first, for `kill`.
/// The shell itself is excluded; killing it from its own completion list is
/// never what was meant.
fn complete_system_pids(prefix: &str) -> Vec<Completion> {
    let own_uid = nix::unistd::geteuid().as_raw();
    let own_pid = std::process::id();
    let Ok(entries) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut processes: Vec<(u32, String)> = entries
        .flatten()
        .filter_map(|entry| {
            let pid: u32 = entry.file_name().to_str()?.parse().ok()?;
            if pid == own_pid {
                return None;
            }
            use std::os::unix::fs::MetadataExt;
            if entry.metadata().ok()?.uid() != own_uid {
                return None;
            }
            let comm = crate::io_guard::read_regular_text(&entry.path().join("comm"), 256).ok()?;
            Some((pid, comm.trim().to_string()))
        })
        .collect();
    processes.sort_by_key(|process| std::cmp::Reverse(process.0));
    processes
        .into_iter()
        .filter(|(pid, _)| pid.to_string().starts_with(prefix))
        .take(MAX_SYSTEM_PID_RESULTS)
        .map(|(pid, comm)| Completion::new(pid.to_string(), CompletionKind::Other).with_desc(&comm))
        .collect()
}

const MAX_SYSTEMCTL_COMPLETION_BYTES: usize = 4 * 1024 * 1024;
const MAX_USER_DB_BYTES: usize = 4 * 1024 * 1024;

fn complete_systemctl_units(prefix: &str, user_scope: bool, unit_files: bool) -> Vec<Completion> {
    let mut args: Vec<&str> = if unit_files {
        vec!["list-unit-files", "--no-legend", "--plain", "--full"]
    } else {
        vec!["list-units", "--all", "--no-legend", "--plain", "--full"]
    };
    if user_scope {
        args.push("--user");
    }
    let Some(output) = bounded_helper_stdout("systemctl", &args, MAX_SYSTEMCTL_COMPLETION_BYTES)
    else {
        return Vec::new();
    };
    if unit_files {
        parse_systemctl_unit_files(&output, prefix)
    } else {
        parse_systemctl_units(&output, prefix)
    }
}

/// `list-units --no-legend --plain` lines: UNIT LOAD ACTIVE SUB DESCRIPTION.
fn parse_systemctl_units(output: &str, prefix: &str) -> Vec<Completion> {
    output
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let unit = parts.next()?;
            if !unit.starts_with(prefix) || unit.contains("@.") {
                return None;
            }
            let _load = parts.next();
            let active = parts.next().unwrap_or("");
            let _sub = parts.next();
            let description = parts.collect::<Vec<_>>().join(" ");
            let label = if description.is_empty() {
                active.to_string()
            } else {
                format!("{active} — {description}")
            };
            Some(Completion::new(unit.to_string(), CompletionKind::Other).with_desc(&label))
        })
        .take(MAX_COMPLETION_ITEMS)
        .collect()
}

/// `list-unit-files --no-legend --plain` lines: UNIT FILE, STATE, PRESET.
/// Template units (`getty@.service`) need an instance and cannot be operated
/// on by their file name alone.
fn parse_systemctl_unit_files(output: &str, prefix: &str) -> Vec<Completion> {
    output
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let unit = parts.next()?;
            if !unit.starts_with(prefix) || unit.contains("@.") {
                return None;
            }
            let state = parts.next().unwrap_or("");
            Some(Completion::new(unit.to_string(), CompletionKind::Other).with_desc(state))
        })
        .take(MAX_COMPLETION_ITEMS)
        .collect()
}

fn complete_users(prefix: &str) -> Vec<Completion> {
    let Ok(content) =
        crate::io_guard::read_regular_text(Path::new("/etc/passwd"), MAX_USER_DB_BYTES)
    else {
        return Vec::new();
    };
    parse_passwd_users(&content, prefix)
}

/// Users from a passwd document, human accounts (uid 0 and >= 1000, short of
/// nobody) ahead of system accounts.
fn parse_passwd_users(content: &str, prefix: &str) -> Vec<Completion> {
    let mut human = Vec::new();
    let mut system = Vec::new();
    for line in content.lines() {
        let mut fields = line.split(':');
        let Some(name) = fields.next() else { continue };
        if name.is_empty() || !name.starts_with(prefix) {
            continue;
        }
        let Some(uid) = fields.nth(1).and_then(|uid| uid.parse::<u32>().ok()) else {
            continue;
        };
        let completion = Completion::new(name.to_string(), CompletionKind::Other)
            .with_desc(&format!("uid {uid}"));
        if uid == 0 || (uid >= 1000 && uid != 65534) {
            human.push(completion);
        } else {
            system.push(completion);
        }
    }
    human.sort_by(|a, b| a.text.cmp(&b.text));
    system.sort_by(|a, b| a.text.cmp(&b.text));
    human.extend(system);
    human
}

fn complete_groups(prefix: &str) -> Vec<Completion> {
    let Ok(content) =
        crate::io_guard::read_regular_text(Path::new("/etc/group"), MAX_USER_DB_BYTES)
    else {
        return Vec::new();
    };
    parse_group_entries(&content, prefix)
}

fn parse_group_entries(content: &str, prefix: &str) -> Vec<Completion> {
    let mut human = Vec::new();
    let mut system = Vec::new();
    for line in content.lines() {
        let mut fields = line.split(':');
        let Some(name) = fields.next() else { continue };
        if name.is_empty() || !name.starts_with(prefix) {
            continue;
        }
        let Some(gid) = fields.nth(1).and_then(|gid| gid.parse::<u32>().ok()) else {
            continue;
        };
        let completion = Completion::new(name.to_string(), CompletionKind::Other)
            .with_desc(&format!("gid {gid}"));
        if gid == 0 || (gid >= 1000 && gid != 65534) {
            human.push(completion);
        } else {
            system.push(completion);
        }
    }
    human.sort_by(|a, b| a.text.cmp(&b.text));
    system.sort_by(|a, b| a.text.cmp(&b.text));
    human.extend(system);
    human
}

/// Contexts, clusters, users and namespaces from the local kubeconfig.
///
/// Deliberately file-only: a resource name would have to come from the API
/// server, and a Tab keystroke must never become a network round trip to a
/// cluster that may be unreachable, slow, or somewhere else entirely. What
/// the file holds is exactly what `kubectl config` edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KubeName {
    Context,
    Cluster,
    User,
    Namespace,
}

/// How a variable is labelled in completion menus.
fn variable_kind_description(
    slot: crate::variables::Slot,
    var: &crate::variables::Variable,
) -> &'static str {
    if var.is_assoc() {
        "assoc array"
    } else if var.is_indexed() {
        "array"
    } else if slot != crate::variables::Slot::Global {
        "local"
    } else if var.attrs.contains(crate::variables::VarAttrs::EXPORT) {
        "environment variable"
    } else {
        "shell variable"
    }
}

/// `KUBECONFIG` is a path list, like PATH, and wins over the default. It is
/// read from this shell's own environment rather than the process's: an
/// `export` typed at this prompt is what the next command will see.
fn kubeconfig_paths(state: &ShellState) -> Vec<PathBuf> {
    if let Some(value) = state.get_var("KUBECONFIG") {
        let paths: Vec<PathBuf> = value
            .split(':')
            .filter(|entry| !entry.is_empty())
            .map(PathBuf::from)
            .take(MAX_SSH_CONFIG_FILES)
            .collect();
        if !paths.is_empty() {
            return paths;
        }
    }
    vec![state.home_dir.join(".kube/config")]
}

fn complete_kube_names(prefix: &str, kind: KubeName, state: &ShellState) -> Vec<Completion> {
    let mut completions = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for path in kubeconfig_paths(state) {
        let Ok(content) =
            crate::io_guard::read_regular_text(&path, MAX_COMPLETION_PROJECT_FILE_BYTES)
        else {
            continue;
        };
        for completion in parse_kubeconfig_names(&content, kind, prefix) {
            if seen.insert(completion.text.clone()) {
                completions.push(completion);
            }
        }
    }
    completions
}

fn parse_kubeconfig_names(content: &str, kind: KubeName, prefix: &str) -> Vec<Completion> {
    let Ok(document) = crate::yaml::from_slice(content.as_bytes()) else {
        return Vec::new();
    };
    let current = document
        .get("current-context")
        .and_then(|value| value.as_str());

    // Namespaces are not a top-level list: each context names the one it
    // defaults to, and those are the namespaces this machine knows about.
    if kind == KubeName::Namespace {
        let Some(contexts) = document.get("contexts").and_then(|value| value.as_array()) else {
            return Vec::new();
        };
        let mut seen = std::collections::HashSet::new();
        return contexts
            .iter()
            .filter_map(|entry| {
                let namespace = entry.get("context")?.get("namespace")?.as_str()?;
                if !namespace.starts_with(prefix) || !seen.insert(namespace.to_string()) {
                    return None;
                }
                let context = entry.get("name").and_then(|value| value.as_str());
                Some(
                    Completion::new(namespace.to_string(), CompletionKind::Other).with_desc(
                        &match context {
                            Some(context) => format!("default for {context}"),
                            None => "kubeconfig namespace".to_string(),
                        },
                    ),
                )
            })
            .take(MAX_COMPLETION_ITEMS)
            .collect();
    }

    let (section, label) = match kind {
        KubeName::Context => ("contexts", "context"),
        KubeName::Cluster => ("clusters", "cluster"),
        KubeName::User => ("users", "user"),
        KubeName::Namespace => unreachable!(),
    };
    let Some(entries) = document.get(section).and_then(|value| value.as_array()) else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|entry| {
            let name = entry.get("name")?.as_str()?;
            if !name.starts_with(prefix) {
                return None;
            }
            let description = if Some(name) == current {
                "current context".to_string()
            } else {
                label.to_string()
            };
            Some(Completion::new(name.to_string(), CompletionKind::Other).with_desc(&description))
        })
        .take(MAX_COMPLETION_ITEMS)
        .collect()
}

/// Service names from the nearest compose file. This reads the project's own
/// file rather than asking the daemon: the services a person is about to
/// `up` are the ones written down, not only the ones already running.
fn complete_compose_services(prefix: &str) -> Vec<Completion> {
    let Some(path) = COMPOSE_FILE_NAMES
        .iter()
        .find_map(|name| find_upwards(name))
    else {
        return Vec::new();
    };
    compose_services_from_path(&path, prefix)
}

fn compose_services_from_path(path: &Path, prefix: &str) -> Vec<Completion> {
    let Ok(content) = crate::io_guard::read_regular_text(path, MAX_COMPLETION_PROJECT_FILE_BYTES)
    else {
        return Vec::new();
    };
    let Ok(document) = crate::yaml::from_slice_string_keys_only(content.as_bytes()) else {
        return Vec::new();
    };
    let Some(services) = document.get("services").and_then(|value| value.as_object()) else {
        return Vec::new();
    };
    services
        .iter()
        .filter_map(|(name, definition)| {
            if !name.starts_with(prefix) {
                return None;
            }
            // The image or the build context says what the service is.
            let description = definition
                .get("image")
                .and_then(|value| value.as_str())
                .map(str::to_string)
                .or_else(|| {
                    let build = definition.get("build")?;
                    build
                        .as_str()
                        .map(|context| format!("build {context}"))
                        .or_else(|| {
                            let context = build.get("context")?.as_str()?;
                            Some(format!("build {context}"))
                        })
                })
                .unwrap_or_else(|| "compose service".to_string());
            Some(Completion::new(name.to_string(), CompletionKind::Other).with_desc(&description))
        })
        .take(MAX_COMPLETION_ITEMS)
        .collect()
}

/// Dependencies from the nearest package.json, for uninstall/update-style
/// package-manager subcommands.
fn complete_npm_dependencies(prefix: &str) -> Vec<Completion> {
    let Some(path) = find_upwards("package.json") else {
        return Vec::new();
    };
    npm_dependencies_from_path(&path, prefix)
}

fn npm_dependencies_from_path(path: &std::path::Path, prefix: &str) -> Vec<Completion> {
    let Ok(content) = crate::io_guard::read_regular_text(path, MAX_COMPLETION_PROJECT_FILE_BYTES)
    else {
        return Vec::new();
    };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&content) else {
        return Vec::new();
    };
    let mut results = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (section, label) in [
        ("dependencies", "dependency"),
        ("devDependencies", "dev dependency"),
    ] {
        let Some(deps) = json.get(section).and_then(serde_json::Value::as_object) else {
            continue;
        };
        for (name, version) in deps {
            if !name.starts_with(prefix)
                || !valid_project_argument(name)
                || !seen.insert(name.clone())
            {
                continue;
            }
            let description = match version.as_str() {
                Some(version) => format!("{label} {version}"),
                None => label.to_string(),
            };
            results
                .push(Completion::new(name.clone(), CompletionKind::Other).with_desc(&description));
        }
    }
    results
}

/// Git permits switches before and after the repository. Only an operand
/// (or push --repo) moves completion on to refspecs. Optional long-option
/// values such as --rebase=merges never consume the following word.
fn git_transport_targets(
    subcommand: &str,
    args: &[&str],
    prefix: &str,
    state: &ShellState,
    dir: Option<&Path>,
) -> Vec<Completion> {
    const VALUE_OPTIONS: &[&str] = &[
        "--depth",
        "--deepen",
        "--shallow-since",
        "--shallow-exclude",
        "--upload-pack",
        "--receive-pack",
        "--exec",
        "--refmap",
        "--filter",
        "--negotiation-tip",
        "--negotiation-include",
        "--negotiation-restrict",
        "--push-option",
        "--server-option",
        "--jobs",
        "--strategy",
        "--strategy-option",
        "--cleanup",
    ];
    let push = subcommand == "push";
    let mut options = true;
    let mut multiple = false;
    let mut all = false;
    let mut repositories = Vec::new();
    let mut words = args.iter().copied();
    while let Some(word) = words.next() {
        if !options || !word.starts_with('-') {
            repositories.push(unescape_shell_word(word));
            continue;
        }
        if let Some(flags) = word.strip_prefix('-').filter(|s| !s.starts_with('-')) {
            // A value-taking switch ends a cluster. In -voNAME the rest
            // of the word is the value, while -vo NAME uses the next word.
            let mut flags = flags.chars();
            while let Some(flag) = flags.next() {
                match flag {
                    'm' if subcommand == "fetch" => multiple = true,
                    'o' | 'j' | 's' | 'X' => {
                        if flags.as_str().is_empty() && words.next().is_none() {
                            return Vec::new();
                        }
                        break;
                    }
                    // Optional attached values may also look like flags.
                    'r' | 'S' if subcommand == "pull" => break,
                    _ => {}
                }
            }
            continue;
        }
        if push {
            if let Some(repo) = word.strip_prefix("--repo=") {
                repositories.push(unescape_shell_word(repo));
                continue;
            }
        }
        match word {
            "--" => options = false,
            "--multiple" if subcommand == "fetch" => multiple = true,
            "--no-multiple" => multiple = false,
            "--all" => all = true,
            "--no-all" => all = false,
            "--mirror" | "--branches" if push => all = true,
            "--no-mirror" | "--no-branches" if push => all = false,
            "--repo" if push => {
                let Some(repo) = words.next() else {
                    break;
                };
                repositories.push(unescape_shell_word(repo));
            }
            // Fetch and pull accept an optional mode with '=', but push
            // requires a mode and accepts it as the following word.
            _ if (VALUE_OPTIONS.contains(&word) || (push && word == "--recurse-submodules"))
                && words.next().is_none() =>
            {
                return Vec::new()
            }
            _ => {}
        }
    }
    if all && (!push || !repositories.is_empty()) {
        return Vec::new();
    }
    let inline = options && push && prefix.starts_with("--repo=");
    let value = if inline {
        &prefix["--repo=".len()..]
    } else {
        prefix
    };
    let needle = unescape_shell_word(value);
    let (mut items, preferred, description) = if inline || multiple || repositories.is_empty() {
        (
            complete_git_remotes_at(dir, &needle),
            state.cached_git_remote.as_deref(),
            "tracking remote",
        )
    } else {
        (
            complete_git_refs_at(dir, value, GitRefMode::Transfer),
            state.cached_git_branch.as_deref(),
            "current branch",
        )
    };
    if let Some(name) = preferred.filter(|_| dir.is_none()) {
        promote_git_context(&mut items, name, &needle, description);
    }
    items.retain(|item| {
        valid_project_argument(&item.text) && (!multiple || !repositories.contains(&item.text))
    });
    let mut items = rank_project_arguments(items, value);
    if inline {
        for item in &mut items {
            item.text.insert_str(0, "--repo=");
        }
    }
    items
}

fn promote_git_context(
    completions: &mut Vec<Completion>,
    value: &str,
    prefix: &str,
    description: &str,
) {
    if !value.starts_with(prefix) {
        return;
    }
    if let Some(index) = completions
        .iter()
        .position(|completion| completion.text == value)
    {
        let mut completion = completions.remove(index);
        completion.description = Some(description.to_string());
        completions.insert(0, completion);
    } else {
        completions.insert(
            0,
            Completion {
                text: value.to_string(),
                display: value.to_string(),
                description: Some(description.to_string()),
                kind: CompletionKind::Other,
                is_dir: false,
            },
        );
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GitRefMode {
    Revision,
    // Keep short names and prefix-only matching for push, pull and fetch.
    Transfer,
}

/// Search the bounded probe output before imposing the menu limit. Keep
/// borrowed names in the set and allocate descriptions only for visible hits.
/// A second pass for fuzzy matches reuses the same probe, even on a miss.
fn git_name_matches<'a, D>(
    names: impl Iterator<Item = (&'a str, D)> + Clone,
    prefix: &str,
    mode: GitRefMode,
    describe: impl Fn(D) -> String,
) -> Vec<Completion> {
    let collect = |fuzzy: bool| {
        let mut seen = HashSet::new();
        names
            .clone()
            .filter(|(name, _)| {
                if fuzzy {
                    matches_subsequence(name, prefix)
                } else {
                    name.starts_with(prefix)
                }
            })
            .filter(|(name, _)| valid_project_argument(name) && seen.insert(*name))
            .take(MAX_COMPLETION_ITEMS)
            .map(|(name, detail)| project_value_completion(name.into(), describe(detail)))
            .collect::<Vec<_>>()
    };
    let hits = collect(false);
    if hits.is_empty() && !prefix.is_empty() && mode == GitRefMode::Revision {
        collect(true)
    } else {
        hits
    }
}

fn complete_git_refs(prefix: &str, mode: GitRefMode) -> Vec<Completion> {
    complete_git_refs_at(None, prefix, mode)
}

fn complete_git_refs_at(dir: Option<&Path>, prefix: &str, mode: GitRefMode) -> Vec<Completion> {
    if let Some(output) = git::probe(
        dir,
        "git:refs",
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/heads",
            "refs/remotes",
            "refs/tags",
        ],
    ) {
        return parse_git_refs(&output, &unescape_shell_word(prefix), mode);
    }
    Vec::new()
}

/// Local branches only, most recently committed first, for the arguments
/// that mean a branch rather than any ref. Strip the namespace explicitly:
/// `refname:short` can yield `heads/x` for a branch named `x` when a tag
/// shares its name. Branch and tag subcommands need the literal name.
fn complete_git_local_branches(prefix: &str, exclude: Option<&str>) -> Vec<Completion> {
    let Some(output) = probe_text_once("git:local-branches", || {
        crate::prompt::bounded_git_stdout(
            Path::new("."),
            &[
                "for-each-ref",
                "--sort=-committerdate",
                "--format=%(refname:strip=2)%09%(contents:subject)",
                "refs/heads",
            ],
            MAX_GIT_COMPLETION_BYTES,
        )
        .map(|output| String::from_utf8_lossy(&output).into_owned())
    }) else {
        return Vec::new();
    };
    let names = output.lines().filter_map(|line| {
        let (branch, subject) = line.split_once('\t').unwrap_or((line, ""));
        let branch = branch.trim();
        (Some(branch) != exclude).then_some((branch, subject))
    });
    git_name_matches(
        names,
        &unescape_shell_word(prefix),
        GitRefMode::Revision,
        |subject| {
            if subject.is_empty() {
                "branch".into()
            } else {
                subject.into()
            }
        },
    )
}

fn complete_git_tags(prefix: &str) -> Vec<Completion> {
    let Some(output) = probe_text_once("git:tags", || {
        crate::prompt::bounded_git_stdout(
            Path::new("."),
            &[
                "for-each-ref",
                "--sort=-creatordate",
                "--format=%(refname:strip=2)",
                "refs/tags",
            ],
            MAX_GIT_COMPLETION_BYTES,
        )
        .map(|output| String::from_utf8_lossy(&output).into_owned())
    }) else {
        return Vec::new();
    };
    git_name_matches(
        output.lines().map(|tag| (tag.trim(), ())),
        &unescape_shell_word(prefix),
        GitRefMode::Revision,
        |()| "tag".into(),
    )
}

/// Worktree paths as `git worktree list --porcelain` reports them.
fn complete_git_worktrees(prefix: &str) -> Vec<Completion> {
    let Some(output) = probe_text_once("git:worktrees", || {
        crate::prompt::bounded_git_stdout(
            Path::new("."),
            &["worktree", "list", "--porcelain"],
            MAX_GIT_COMPLETION_BYTES,
        )
        .map(|output| String::from_utf8_lossy(&output).into_owned())
    }) else {
        return Vec::new();
    };
    parse_git_worktrees(&output, prefix)
}

fn parse_git_worktrees(output: &str, prefix: &str) -> Vec<Completion> {
    let mut completions = Vec::new();
    let mut path: Option<&str> = None;
    for line in output.lines() {
        if let Some(value) = line.strip_prefix("worktree ") {
            path = Some(value.trim());
            continue;
        }
        let Some(current) = path else { continue };
        // The line after the path says which branch is checked out there.
        let description = if let Some(branch) = line.strip_prefix("branch ") {
            branch.trim().trim_start_matches("refs/heads/").to_string()
        } else if line.starts_with("detached") {
            "detached HEAD".to_string()
        } else {
            continue;
        };
        path = None;
        if !current.starts_with(prefix) {
            continue;
        }
        completions.push(
            Completion::new(escape_shell_word(current), CompletionKind::Directory)
                .with_desc(&description),
        );
    }
    completions.truncate(MAX_COMPLETION_ITEMS);
    completions
}

/// Git's own aliases, from the config it would read. `git co` is a command
/// this repository defines, and it completes like any other subcommand.
fn complete_git_aliases(prefix: &str) -> Vec<Completion> {
    let Some(output) = probe_text_once("git:aliases", || {
        crate::prompt::bounded_git_stdout(
            Path::new("."),
            &["config", "--get-regexp", "^alias\\."],
            MAX_GIT_COMPLETION_BYTES,
        )
        .map(|output| String::from_utf8_lossy(&output).into_owned())
    }) else {
        return Vec::new();
    };
    parse_git_aliases(&output, prefix)
}

fn parse_git_aliases(output: &str, prefix: &str) -> Vec<Completion> {
    output
        .lines()
        .filter_map(|line| {
            let (key, expansion) = line.split_once(char::is_whitespace)?;
            let name = key.strip_prefix("alias.")?;
            if name.is_empty() || !name.starts_with(prefix) {
                return None;
            }
            Some(
                Completion::new(name.to_string(), CompletionKind::Alias)
                    .with_desc(expansion.trim()),
            )
        })
        .take(MAX_COMPLETION_ITEMS)
        .collect()
}

/// Keys already set in any scope, with their values, so `git config --get`
/// completes what this repository actually has.
fn complete_git_config_keys(prefix: &str) -> Vec<Completion> {
    let Some(output) = probe_text_once("git:config-keys", || {
        crate::prompt::bounded_git_stdout(
            Path::new("."),
            &["config", "--list", "--name-only"],
            MAX_GIT_COMPLETION_BYTES,
        )
        .map(|output| String::from_utf8_lossy(&output).into_owned())
    }) else {
        return Vec::new();
    };
    let mut seen = std::collections::HashSet::new();
    output
        .lines()
        .map(str::trim)
        .filter(|key| !key.is_empty() && key.starts_with(prefix))
        .filter(|key| seen.insert(key.to_string()))
        .map(|key| Completion::new(key.to_string(), CompletionKind::Other).with_desc("set here"))
        .take(MAX_COMPLETION_ITEMS)
        .collect()
}

fn parse_git_refs(output: &str, prefix: &str, mode: GitRefMode) -> Vec<Completion> {
    enum Kind<'a> {
        Branch,
        Tag,
        Remote(&'a str),
    }
    let names = output.lines().map(str::trim).filter_map(|reference| {
        if let Some(branch) = reference.strip_prefix("refs/heads/") {
            return Some((branch, Kind::Branch));
        }
        if let Some(tag) = reference.strip_prefix("refs/tags/") {
            return Some((tag, Kind::Tag));
        }
        let branch = reference.strip_prefix("refs/remotes/")?;
        let (remote, short) = split_remote_branch(branch)?;
        // Only expand the remote name when explicitly requested. A local
        // main still wins the default menu, but origin/main remains reachable.
        let qualified = mode == GitRefMode::Revision
            && prefix
                .strip_prefix(remote)
                .is_some_and(|rest| rest.starts_with('/'));
        Some((if qualified { branch } else { short }, Kind::Remote(remote)))
    });
    git_name_matches(names, prefix, mode, |kind| match kind {
        Kind::Remote(remote) => format!("remote ({remote})"),
        Kind::Branch => "branch".into(),
        Kind::Tag => "tag".into(),
    })
}

fn git_file_description(status: [u8; 2], context: &str) -> Option<&'static str> {
    let [index, worktree] = status;
    match context {
        "add" => {
            if status == *b"??" {
                return Some("untracked");
            }
            match worktree {
                b'M' => Some("modified"),
                b'D' => Some("deleted"),
                b'R' => Some("renamed"),
                b'U' => Some("unmerged"),
                b'T' => Some("type changed"),
                b' ' => None,
                _ => Some("changed"),
            }
        }
        "restore" => match worktree {
            b'M' => Some("modified"),
            b'D' => Some("deleted"),
            b'R' => Some("renamed"),
            b'U' => Some("unmerged"),
            b'T' => Some("type changed"),
            _ => None,
        },
        "restore_staged" | "reset" => match index {
            b'M' | b'A' | b'D' | b'R' | b'C' | b'T' | b'U' => Some("staged"),
            _ => None,
        },
        _ => None,
    }
}

fn split_remote_branch(branch: &str) -> Option<(&str, &str)> {
    if branch.ends_with("/HEAD") {
        return None;
    }
    let (remote, short) = branch.split_once('/')?;
    (!remote.is_empty() && !short.is_empty()).then_some((remote, short))
}

fn complete_git_dirty_files(prefix: &str, context: &str) -> Vec<Completion> {
    let mut completions = Vec::new();
    if let Some(output) = probe_once("git:status-z", || {
        crate::prompt::bounded_git_stdout(
            Path::new("."),
            &["status", "--porcelain=v1", "-z"],
            MAX_GIT_COMPLETION_BYTES,
        )
    }) {
        let decoded_prefix = unescape_shell_word(prefix);
        for (status, file) in parse_git_status_entries(&output) {
            if completions.len() >= MAX_COMPLETION_ITEMS {
                break;
            }
            if !file.starts_with(&decoded_prefix) {
                continue;
            }
            if let Some(desc) = git_file_description(status, context) {
                completions.push(Completion {
                    text: escape_shell_word(&file),
                    display: file,
                    description: Some(desc.to_string()),
                    kind: CompletionKind::File,
                    is_dir: false,
                });
            }
        }
    }
    completions
}

/// Parse `git status --porcelain=v1 -z`. Rename/copy records contain a second
/// NUL-delimited source path; completion should insert the destination path.
fn parse_git_status_entries(output: &[u8]) -> Vec<([u8; 2], String)> {
    let mut fields = output
        .split(|byte| *byte == 0)
        .filter(|field| !field.is_empty());
    let mut entries = Vec::new();
    while let Some(field) = fields.next() {
        if entries.len() >= MAX_COMPLETION_ITEMS {
            break;
        }
        if field.len() < 4 || field[2] != b' ' {
            continue;
        }
        let status = [field[0], field[1]];
        entries.push((status, String::from_utf8_lossy(&field[3..]).into_owned()));
        if status.iter().any(|code| matches!(code, b'R' | b'C')) {
            let _ = fields.next();
        }
    }
    entries
}

fn complete_git_stashes(prefix: &str) -> Vec<Completion> {
    let mut completions = Vec::new();
    if let Some(output) = crate::prompt::bounded_git_stdout(
        Path::new("."),
        &["stash", "list", "--format=%gd|%gs"],
        MAX_GIT_COMPLETION_BYTES,
    ) {
        let stdout = String::from_utf8_lossy(&output);
        for line in stdout.lines() {
            if completions.len() >= MAX_COMPLETION_ITEMS {
                break;
            }
            let parts: Vec<&str> = line.splitn(2, '|').collect();
            let (ref_name, msg) = if parts.len() == 2 {
                (parts[0], parts[1])
            } else {
                (line, "")
            };
            if ref_name.starts_with(prefix) || prefix.is_empty() {
                completions.push(Completion {
                    text: ref_name.to_string(),
                    display: ref_name.to_string(),
                    description: Some(msg.to_string()),
                    kind: CompletionKind::Other,
                    is_dir: false,
                });
            }
        }
    }
    completions
}

fn complete_git_recent_commits(prefix: &str) -> Vec<Completion> {
    let mut completions = Vec::new();
    if let Some(output) = crate::prompt::bounded_git_stdout(
        Path::new("."),
        &["log", "--oneline", "-20", "--format=%h|%s"],
        MAX_GIT_COMPLETION_BYTES,
    ) {
        let stdout = String::from_utf8_lossy(&output);
        for line in stdout.lines() {
            let parts: Vec<&str> = line.splitn(2, '|').collect();
            let (hash, msg) = if parts.len() == 2 {
                (parts[0], parts[1])
            } else {
                (line, "")
            };
            if hash.starts_with(prefix) || prefix.is_empty() {
                let desc = if msg.len() > 40 {
                    format!("{}…", msg.chars().take(39).collect::<String>())
                } else {
                    msg.to_string()
                };
                completions.push(Completion {
                    text: hash.to_string(),
                    display: hash.to_string(),
                    description: Some(desc),
                    kind: CompletionKind::Other,
                    is_dir: false,
                });
            }
        }
    }
    completions
}

fn complete_git_remotes(prefix: &str) -> Vec<Completion> {
    complete_git_remotes_at(None, prefix)
}

fn complete_git_remotes_at(dir: Option<&Path>, prefix: &str) -> Vec<Completion> {
    let mut completions = Vec::new();
    if let Some(stdout) = git::probe(dir, "git:remotes", &["remote"]) {
        for remote in stdout.lines() {
            if completions.len() >= MAX_COMPLETION_ITEMS {
                break;
            }
            let remote = remote.trim();
            if !remote.is_empty() && remote.starts_with(prefix) {
                completions.push(Completion {
                    text: remote.to_string(),
                    display: remote.to_string(),
                    description: Some("remote".to_string()),
                    kind: CompletionKind::Other,
                    is_dir: false,
                });
            }
        }
    }
    completions
}

fn complete_from_spec(
    cmd: &str,
    prefix: &str,
    segment: &str,
    state: &ShellState,
) -> Option<Vec<Completion>> {
    let words: Vec<&str> = command_words(segment).collect();
    let ctx = state.spec_registry.resolve_context(cmd, &words)?;

    if let Some((option_name, value_prefix)) = prefix.split_once('=') {
        if let Some(option) = ctx
            .options
            .iter()
            .find(|option| option.names.iter().any(|name| name == option_name))
        {
            let results = complete_spec_args(&option.args, value_prefix, state)
                .into_iter()
                .map(|mut completion| {
                    completion.text = format!("{}={}", option_name, completion.text);
                    completion
                })
                .collect::<Vec<_>>();
            if !results.is_empty() {
                return Some(results);
            }
        }
    }

    let current_is_empty = segment.chars().last().is_some_and(char::is_whitespace);
    let previous = if current_is_empty {
        words.last().copied()
    } else {
        words.get(words.len().saturating_sub(2)).copied()
    };
    if let Some(option_name) = previous.filter(|word| word.starts_with('-')) {
        if let Some(option) = ctx
            .options
            .iter()
            .find(|option| option.names.iter().any(|name| name == option_name))
        {
            let results = complete_spec_args(&option.args, prefix, state);
            if !results.is_empty() {
                return Some(results);
            }
        }
    }

    spec_menu(&ctx, prefix)
}

fn spec_menu(
    ctx: &crate::completion_spec::CompletionContext<'_>,
    prefix: &str,
) -> Option<Vec<Completion>> {
    use crate::completion_spec::SpecCompletionKind;
    let results = ctx.complete_prefix(prefix);
    if results.is_empty() {
        return None;
    }

    let completions = results
        .into_iter()
        .map(|(text, desc, kind)| {
            let ck = match kind {
                SpecCompletionKind::Subcommand => CompletionKind::Subcommand,
                SpecCompletionKind::Option => CompletionKind::Flag,
                SpecCompletionKind::Argument => CompletionKind::Other,
            };
            Completion {
                display: text.clone(),
                text,
                description: desc,
                kind: ck,
                is_dir: false,
            }
        })
        .collect();

    Some(completions)
}

fn complete_spec_args(
    args: &[crate::completion_spec::ArgSpec],
    prefix: &str,
    state: &ShellState,
) -> Vec<Completion> {
    use crate::completion_spec::ArgTemplate;

    let mut completions = Vec::new();
    for arg in args {
        completions.extend(
            arg.suggestions
                .iter()
                .filter(|suggestion| suggestion.starts_with(prefix))
                .map(|suggestion| {
                    project_value_completion(
                        suggestion.clone(),
                        arg.description.as_deref().unwrap_or("option value"),
                    )
                }),
        );
        match &arg.template {
            ArgTemplate::FilePath => completions.extend(complete_path(prefix, state)),
            ArgTemplate::FolderPath => completions.extend(complete_directories(prefix, state)),
            ArgTemplate::Generator(name) => {
                completions.extend(complete_from_generator(name, prefix, state))
            }
            ArgTemplate::None => {}
        }
    }
    completions
}

/// `source <TAB>` in a project with a virtual environment: the activate
/// script is what someone is reaching for, and it is three segments deep.
/// Offered ahead of the ordinary listing rather than instead of it.
fn complete_venv_activators(state: &ShellState) -> Vec<Completion> {
    let Ok(cwd) = std::env::current_dir() else {
        return Vec::new();
    };
    venv_activators_in(&cwd, state)
}

fn venv_activators_in(cwd: &Path, state: &ShellState) -> Vec<Completion> {
    let mut completions = Vec::new();
    for name in VENV_DIR_NAMES {
        let activate = cwd.join(name).join("bin/activate");
        if !activate.is_file() {
            continue;
        }
        let python = cwd.join(name).join("bin/python");
        let description = if python.is_file() {
            format!("activate {name}")
        } else {
            "activate a virtual environment".to_string()
        };
        completions.push(
            Completion::new(format!("{name}/bin/activate"), CompletionKind::File)
                .with_desc(&description),
        );
    }
    // A venv named in the environment but living elsewhere still activates.
    if let Some(active) = state.get_var("VIRTUAL_ENV") {
        let activate = Path::new(active).join("bin/activate");
        if activate.is_file() {
            let text = escape_shell_word(&activate.to_string_lossy());
            if !completions.iter().any(|item| item.text == text) {
                completions.push(
                    Completion::new(text, CompletionKind::File).with_desc("the active environment"),
                );
            }
        }
    }
    completions
}

/// Installed interpreter versions, from the version managers that keep them
/// in a fixed directory. Reading the directory is the whole probe: asking
/// `nvm`/`pyenv` itself would mean sourcing a shell function on Tab.
fn complete_toolchain_versions(cmd: &str, state: &ShellState) -> Vec<Completion> {
    let home = &state.home_dir;
    let (roots, label): (Vec<PathBuf>, &str) = match cmd {
        "nvm" | "node" | "npx" => (
            vec![state
                .get_var("NVM_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".nvm"))
                .join("versions/node")],
            "installed node",
        ),
        "pyenv" => (
            vec![state
                .get_var("PYENV_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".pyenv"))
                .join("versions")],
            "installed python",
        ),
        "rbenv" => (vec![home.join(".rbenv/versions")], "installed ruby"),
        "jenv" => (vec![home.join(".jenv/versions")], "installed java"),
        _ => return Vec::new(),
    };

    let mut versions = Vec::new();
    for root in roots {
        let Ok(entries) = fs::read_dir(&root) else {
            continue;
        };
        for entry in entries.flatten().take(MAX_COMPLETION_ITEMS) {
            if !entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            versions.push(Completion::new(name, CompletionKind::Other).with_desc(label));
        }
    }
    // Newest first, as a version directory listing is not sorted usefully.
    versions.sort_by(|a, b| natural_version_order(&b.text, &a.text));
    versions
}

/// Compare version-shaped names by their numeric parts, so `v20.11.0` sorts
/// above `v9.1.0` where a plain string comparison would not.
fn natural_version_order(a: &str, b: &str) -> std::cmp::Ordering {
    let numbers = |text: &str| {
        text.split(|ch: char| !ch.is_ascii_digit())
            .filter(|part| !part.is_empty())
            .filter_map(|part| part.parse::<u64>().ok())
            .take(4)
            .collect::<Vec<_>>()
    };
    numbers(a).cmp(&numbers(b)).then_with(|| a.cmp(b))
}

/// Candidates for one declared parameter type. A type that could be
/// anything (`string`, `int`, `any`) yields nothing rather than a guess, so
/// the caller falls through to the ordinary completions.
fn complete_by_type(
    kind: &crate::signature::Type,
    param_name: &str,
    prefix: &str,
    state: &ShellState,
) -> Vec<Completion> {
    use crate::signature::Type;
    let candidates = match kind {
        Type::Path => {
            return complete_path(prefix, state)
                .into_iter()
                .map(|mut completion| {
                    if completion.description.is_none() {
                        completion.description = Some(param_name.to_string());
                    }
                    completion
                })
                .collect();
        }
        Type::Bool => vec![
            Completion::new("true".to_string(), CompletionKind::Other).with_desc(param_name),
            Completion::new("false".to_string(), CompletionKind::Other).with_desc(param_name),
        ],
        Type::Null => {
            vec![Completion::new("null".to_string(), CompletionKind::Other).with_desc(param_name)]
        }
        // A union offers each member's candidates, so `path|null` still
        // completes paths.
        Type::Union(members) => {
            let mut merged = Vec::new();
            for member in *members {
                merged.extend(complete_by_type(member, param_name, prefix, state));
            }
            return merged;
        }
        _ => return Vec::new(),
    };
    rank_prefix_then_fuzzy(candidates, prefix)
}

/// Preserve quoted and escaped spaces in compgen -W without executing
/// the word list as a command.
pub(crate) fn literal_completion_words<'a>(
    text: &'a str,
    prefix: &str,
) -> impl Iterator<Item = String> + 'a {
    // Word lists compare against the dequoted word. Filesystem fallback
    // must still receive the original spelling.
    // Bash starts in the leading quote's context, so the first quote
    // closes it immediately. Embedded quotes still change how escapes work.
    let prefix = prefix.strip_prefix(['\'', '"']).unwrap_or(prefix);
    let prefix = unescape_shell_word(prefix);
    quote_aware_words(text)
        .into_iter()
        .map(unescape_shell_word)
        .filter(move |s| s.starts_with(&prefix))
}

/// One completion action — `complete -A <action>`, `compgen -A <action>`,
/// and the short flags that stand for one — resolved to the source this
/// shell already has for it.
///
/// Shared so those three cannot disagree about what a user or a service is.
/// Actions bash defines that would mean running something, or that jsh has
/// no notion of, yield nothing rather than something wrong.
pub fn action_candidates(action: &str, prefix: &str, state: &mut ShellState) -> Vec<Completion> {
    let candidates = match action {
        "file" | "filename" => complete_path(prefix, state),
        "directory" => complete_directories(prefix, state),
        "command" => return complete_command(prefix, state, false),
        "builtin" | "disabled" | "enabled" => crate::builtins::builtin_action_names(action, state)
            .map(|name| {
                Completion::new(name.to_string(), CompletionKind::Builtin)
                    .with_desc(crate::command_catalog::summary(name).unwrap_or("builtin"))
            })
            .collect(),
        "keyword" => SHELL_KEYWORDS
            .iter()
            .map(|(keyword, desc)| {
                Completion::new((*keyword).to_string(), CompletionKind::Builtin).with_desc(desc)
            })
            .collect(),
        "alias" => {
            let mut names: Vec<(&String, &String)> = state.aliases.iter().collect();
            names.sort_by_key(|(name, _)| name.as_str());
            names
                .into_iter()
                .map(|(name, expansion)| {
                    Completion::new(name.clone(), CompletionKind::Alias)
                        .with_desc(&format!("alias for {expansion}"))
                })
                .collect()
        }
        "function" => {
            let mut names: Vec<&String> = state.functions.keys().collect();
            names.sort();
            names
                .into_iter()
                .map(|name| {
                    Completion::new(name.clone(), CompletionKind::Function).with_desc("function")
                })
                .collect()
        }
        "variable" | "arrayvar" => complete_variable_names("", state),
        "export" => state
            .exported_vars()
            .into_iter()
            .map(|(name, _)| {
                Completion::new(name, CompletionKind::Variable).with_desc("environment variable")
            })
            .collect(),
        "user" => complete_users(""),
        "group" => complete_groups(""),
        "hostname" => complete_ssh_hosts("", false, &state.home_dir),
        "service" => complete_systemctl_units("", false, false),
        "signal" => KILL_SIGNALS
            .iter()
            .map(|(signal, desc)| {
                Completion::new(
                    format!("SIG{}", signal.trim_start_matches('-')),
                    CompletionKind::Other,
                )
                .with_desc(desc)
            })
            .filter(|completion| !completion.text.contains(|ch: char| ch.is_ascii_digit()))
            .collect(),
        "job" | "running" | "stopped" => state
            .jobs
            .jobs
            .iter()
            .filter(|job| match action {
                "running" => matches!(job.status, crate::job::JobStatus::Running),
                "stopped" => matches!(job.status, crate::job::JobStatus::Stopped),
                _ => true,
            })
            .map(|job| {
                Completion::new(format!("%{}", job.id), CompletionKind::Other)
                    .with_desc(&job.command)
            })
            .collect(),
        "shopt" => crate::builtins::SHOPT_OPTIONS
            .iter()
            .map(|(name, default_on)| {
                Completion::new((*name).to_string(), CompletionKind::Other).with_desc(
                    if *default_on {
                        "on by default"
                    } else {
                        "off by default"
                    },
                )
            })
            .collect(),
        "setopt" => crate::builtins::SET_OPTIONS
            .iter()
            .map(|(name, _)| Completion::new((*name).to_string(), CompletionKind::Other))
            .collect(),
        _ => Vec::new(),
    };
    rank_prefix_then_fuzzy(candidates, prefix)
}

/// The dynamic sources a completion spec may name.
///
/// A generator is a fixed name resolved here, never a command line: a spec
/// file is data, and data that could run a program on Tab would make every
/// downloaded spec an execution vector. An unknown name yields nothing, so a
/// spec written for another shell degrades to no suggestions rather than to
/// something surprising.
fn complete_from_generator(name: &str, prefix: &str, state: &ShellState) -> Vec<Completion> {
    let candidates = match name {
        "git_refs" => complete_git_refs(prefix, GitRefMode::Revision),
        "git_branches" => complete_git_local_branches(prefix, None),
        "git_tags" => complete_git_tags(prefix),
        "git_remotes" => complete_git_remotes(""),
        "git_worktrees" => complete_git_worktrees(""),
        "git_config_keys" => complete_git_config_keys(""),
        "git_modified_files" => complete_git_dirty_files("", "add"),
        "ssh_hosts" => complete_ssh_hosts("", false, &state.home_dir),
        "users" => complete_users(""),
        "groups" => complete_groups(""),
        "processes" => complete_system_pids(""),
        "signals" => KILL_SIGNALS
            .iter()
            .map(|(signal, desc)| {
                Completion::new(
                    signal.trim_start_matches('-').to_string(),
                    CompletionKind::Other,
                )
                .with_desc(desc)
            })
            .collect(),
        "docker_containers" => complete_docker_containers("", true),
        "docker_running_containers" => complete_docker_containers("", false),
        "docker_images" => complete_docker_images(""),
        "compose_services" => complete_compose_services(""),
        "systemd_units" => complete_systemctl_units("", false, false),
        "systemd_unit_files" => complete_systemctl_units("", false, true),
        "kube_contexts" => complete_kube_names("", KubeName::Context, state),
        "kube_namespaces" => complete_kube_names("", KubeName::Namespace, state),
        "npm_scripts" => complete_npm_scripts(""),
        "npm_dependencies" => complete_npm_dependencies(""),
        "make_targets" => complete_make_targets(""),
        "cargo_bins" => complete_cargo_argument("", CargoArgKind::Bin, &[]),
        "cargo_features" => complete_cargo_argument("", CargoArgKind::Feature, &[]),
        "cargo_packages" => complete_cargo_argument("", CargoArgKind::Package, &[]),
        "environment_variables" => complete_variable_names("", state),
        "shell_functions" => {
            let mut names: Vec<&String> = state.functions.keys().collect();
            names.sort();
            names
                .into_iter()
                .map(|name| {
                    Completion::new(name.clone(), CompletionKind::Function).with_desc("function")
                })
                .collect()
        }
        "bookmarks" => match crate::bookmarks::get_bookmark_db().lock() {
            Ok(db) => db
                .names()
                .into_iter()
                .map(|name| Completion::new(name, CompletionKind::Other).with_desc("bookmark"))
                .collect(),
            Err(_) => Vec::new(),
        },
        _ => Vec::new(),
    };
    match name {
        "npm_scripts" | "npm_dependencies" | "make_targets" | "git_refs" | "git_branches"
        | "git_tags" | "git_remotes" => rank_project_arguments(candidates, prefix),
        _ => rank_prefix_then_fuzzy(candidates, prefix),
    }
}

thread_local! {
    /// Every name that can start a command, built once and filtered per
    /// keystroke. Rebuilding it meant allocating a `Completion` for each of
    /// a few thousand PATH entries on every Tab, which dominated the cost of
    /// completing at command position.
    static COMMAND_CANDIDATES: std::cell::RefCell<Option<(u64, std::rc::Rc<Vec<Completion>>)>> =
        const { std::cell::RefCell::new(None) };
}

/// Hash the names and descriptions that contribute to the command list.
/// A rename or a replacement PATH can leave the number of entries unchanged.
/// Use the scan's revision to avoid rehashing thousands of filesystem names.
fn command_candidate_generation(state: &mut ShellState) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hash = DefaultHasher::new();
    state.path_cache_revision().hash(&mut hash);
    state.aliases.len().hash(&mut hash);
    for name in state.aliases.keys() {
        name.hash(&mut hash);
    }
    state.functions.len().hash(&mut hash);
    for name in state.functions.keys() {
        name.hash(&mut hash);
    }
    for (name, signature) in &state.user_signatures {
        name.hash(&mut hash);
        signature.params.hash(&mut hash);
    }
    hash.finish()
}

fn command_candidates(state: &mut ShellState) -> std::rc::Rc<Vec<Completion>> {
    let generation = command_candidate_generation(state);
    if let Some(cached) = COMMAND_CANDIDATES.with(|cell| {
        cell.borrow()
            .as_ref()
            .filter(|(cached, _)| *cached == generation)
            .map(|(_, candidates)| candidates.clone())
    }) {
        return cached;
    }
    let candidates = std::rc::Rc::new(build_command_candidates(state));
    COMMAND_CANDIDATES.with(|cell| {
        *cell.borrow_mut() = Some((generation, candidates.clone()));
    });
    candidates
}

fn complete_command(
    prefix: &str,
    state: &mut ShellState,
    include_context_only: bool,
) -> Vec<Completion> {
    let candidates = command_candidates(state);

    // Path completion is per-prefix and cannot be cached with the rest.
    let mut extra = Vec::new();
    if prefix.contains('/') {
        extra = complete_path(prefix, state);
    }

    top_matches(candidates.iter().chain(&extra), prefix, true, |candidate| {
        include_context_only
            || crate::command_catalog::get(&candidate.text)
                .is_none_or(|command| command.is_builtin())
            || state.command_in_path(&candidate.text)
    })
}

fn buffer_contains_pipeline(buffer: &str) -> bool {
    crate::parser::lexer::tokenize_lenient(buffer)
        .iter()
        .any(|token| {
            matches!(
                token.token,
                crate::parser::lexer::Token::Pipe | crate::parser::lexer::Token::PipeAnd
            )
        })
}

fn build_command_candidates(state: &mut ShellState) -> Vec<Completion> {
    let mut completions = Vec::new();

    for (keyword, description) in SHELL_KEYWORDS {
        completions.push(
            Completion::new((*keyword).to_string(), CompletionKind::Builtin).with_desc(description),
        );
    }

    // One sorted, unique source for classic and value-aware commands.
    for command in crate::command_catalog::entries() {
        let description = match command.signature() {
            Some(signature) => format!(
                "{} → {} — {}",
                signature.input.render(),
                signature.output.render(),
                command.summary()
            ),
            None => command.summary().to_string(),
        };
        // Ordinary invocations of a name like `sort` run the system program
        // (see crate::shadowing), so the description must not claim otherwise.
        let description = match crate::shadowing::get(command.name) {
            Some(shadow) => format!("{description} Otherwise the system {}.", shadow.name),
            None => description,
        };
        completions.push(Completion {
            text: command.name.to_string(),
            display: command.name.to_string(),
            description: Some(description),
            kind: CompletionKind::Builtin,
            is_dir: false,
        });
    }

    // Collect aliases
    for name in state.aliases.keys() {
        completions.push(Completion {
            text: name.clone(),
            display: name.clone(),
            description: Some("alias".to_string()),
            kind: CompletionKind::Alias,
            is_dir: false,
        });
    }

    // Collect functions
    for name in state.functions.keys() {
        completions.push(Completion {
            text: name.clone(),
            display: name.clone(),
            description: Some("function".to_string()),
            kind: CompletionKind::Function,
            is_dir: false,
        });
    }

    // Phase 15c: typed user functions registered via `def`. Description shows
    // the parameter sketch (e.g. "a:int b:string") so completions are useful.
    for (name, sig) in state.user_signatures.iter() {
        let desc = if sig.params.is_empty() {
            "user-defined".to_string()
        } else {
            sig.params
                .iter()
                .map(|p| {
                    format!(
                        "{}{}{}",
                        p.name,
                        if p.optional {
                            "?"
                        } else if p.rest {
                            "..."
                        } else {
                            ""
                        },
                        if matches!(p.kind, crate::signature::Type::Any) {
                            String::new()
                        } else {
                            format!(":{}", p.kind.render())
                        }
                    )
                })
                .collect::<Vec<_>>()
                .join(" ")
        };
        completions.push(Completion {
            text: name.clone(),
            display: name.clone(),
            description: Some(desc),
            kind: CompletionKind::Function,
            is_dir: false,
        });
    }

    // Collect commands in PATH
    for cmd in state.path_cache().iter() {
        completions.push(Completion {
            text: cmd.clone(),
            display: cmd.clone(),
            description: None,
            kind: CompletionKind::Command,
            is_dir: false,
        });
    }

    completions
}

fn path_metadata_desc(entry: &fs::DirEntry, ft: fs::FileType) -> Option<String> {
    if ft.is_symlink() {
        let target = fs::read_link(entry.path()).ok()?;
        return Some(format!("→ {}", target.display()));
    }
    if ft.is_dir() {
        // A menu hint must not enumerate a million-entry build directory
        // before the user gets their prompt back.
        let count = fs::read_dir(entry.path())
            .ok()?
            .take(MAX_DIRECTORY_DESCRIPTION_ITEMS + 1)
            .count();
        return Some(if count > MAX_DIRECTORY_DESCRIPTION_ITEMS {
            format!("{MAX_DIRECTORY_DESCRIPTION_ITEMS}+ items")
        } else {
            format!("{count} items")
        });
    }
    if ft.is_file() {
        let meta = entry.metadata().ok()?;
        let size = meta.len();
        return Some(format_file_size(size));
    }
    None
}

fn format_file_size(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{}B", bytes);
    }
    if bytes < 1024 * 1024 {
        return format!("{:.1}K", bytes as f64 / 1024.0);
    }
    if bytes < 1024 * 1024 * 1024 {
        return format!("{:.1}M", bytes as f64 / (1024.0 * 1024.0));
    }
    format!("{:.1}G", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
}

/// The top (+0) is the working directory. Saved entries are stored oldest
/// first, which is already the order of -0, -1, ... .
fn directory_stack_indices(prefix: &str, state: &ShellState) -> Vec<Completion> {
    let Some(sign @ ('+' | '-')) = prefix.chars().next() else {
        return Vec::new();
    };
    let depth = state.dir_stack.len();
    if depth == 0 || !prefix[1..].bytes().all(|b| b.is_ascii_digit()) {
        return Vec::new();
    }
    (0..=depth)
        .filter_map(|index| {
            let text = format!("{sign}{index}");
            if !text.starts_with(prefix) {
                return None;
            }
            let pos = if sign == '+' { depth - index } else { index };
            let item = Completion::new(text, CompletionKind::Other);
            Some(match state.dir_stack.get(pos) {
                Some(dir) => item.with_desc(&dir.to_string_lossy()),
                None => item.with_desc("current directory"),
            })
        })
        .take(MAX_COMPLETION_ITEMS)
        .collect()
}

fn complete_path(prefix: &str, state: &ShellState) -> Vec<Completion> {
    let mut completions = scan_completion_paths(prefix, state, false, Path::new(""));
    completions.sort_by(|a, b| a.text.cmp(&b.text));
    completions
}

fn complete_directories(prefix: &str, state: &ShellState) -> Vec<Completion> {
    let mut completions = scan_completion_paths(prefix, state, true, Path::new(""));
    completions.sort_by(|a, b| a.text.cmp(&b.text));
    completions
}

/// Unlike std::fs::read_dir this also exposes . and .. in directory order.
pub(crate) fn open_compgen_dir(dir: &str) -> nix::Result<nix::dir::Dir> {
    use nix::fcntl::OFlag;
    use nix::sys::stat::Mode;
    let flags = OFlag::O_RDONLY | OFlag::O_CLOEXEC | OFlag::O_DIRECTORY | OFlag::O_NONBLOCK;
    nix::dir::Dir::open(dir, flags, Mode::empty())
}

/// A compgen word has already been through the shell. Keep the basename
/// literal, including quotes and backslashes. No menu hints, case fallback
/// or hidden-name suppression are needed in the script interface.
pub(crate) fn append_compgen_paths(
    word: &str,
    state: &ShellState,
    mut files: Option<&mut Vec<String>>,
    mut directories: Option<&mut Vec<String>>,
) {
    if word.len() > MAX_COMPLETION_TEXT_BYTES {
        return;
    }
    let (typed_dir, prefix) = word.split_at(word.rfind('/').map_or(0, |i| i + 1));
    let dir = if typed_dir.is_empty() {
        ".".to_owned()
    } else if leading_path_expansion(typed_dir).is_some() {
        let Some(path) = expand_completion_prefix(&unescape_shell_word(typed_dir), state) else {
            return;
        };
        path
    } else {
        unescape_shell_word(typed_dir)
    };
    // -f includes directories. If both actions were requested, collect
    // them in one pass but keep their candidate budgets independent.
    let file_limit = files.as_ref().map_or(0, |v| v.len() + MAX_COMPLETION_ITEMS);
    let dir_limit = directories
        .as_ref()
        .map_or(0, |v| v.len() + MAX_COMPLETION_ITEMS);
    let need_dirs = directories.is_some();
    let dirs_only = files.is_none();
    let mut emit = |name: String, is_dir: bool| {
        if files.is_none() && !is_dir {
            return false;
        }
        let path = if typed_dir.is_empty() {
            name
        } else {
            format!("{typed_dir}{name}")
        };
        let dir_match = directories.as_mut().filter(|_| is_dir);
        if let Some(output) = files.as_mut() {
            if let Some(dirs) = dir_match {
                dirs.push(path.clone());
            }
            output.push(path);
            if output.len() >= file_limit {
                files = None;
            }
        } else if let Some(dirs) = dir_match {
            dirs.push(path);
        }
        if directories.as_ref().is_some_and(|v| v.len() >= dir_limit) {
            directories = None;
        }
        files.is_none() && directories.is_none()
    };

    // std::fs::read_dir removes `.` and `..`. Bash keeps them for an
    // explicit dot prefix, in their actual positions among hidden entries.
    if matches!(prefix, "." | "..") {
        use nix::dir::Type;
        let Ok(entries) = open_compgen_dir(&dir) else {
            return;
        };
        for entry in entries.into_iter().take(MAX_PATH_SCAN_ENTRIES) {
            let Ok(entry) = entry else { break };
            let Ok(name) = entry.file_name().to_str() else {
                continue;
            };
            if !name.starts_with(prefix) {
                continue;
            }
            let is_dir = need_dirs
                && match entry.file_type() {
                    Some(Type::Directory) => true,
                    Some(Type::Symlink) | None => Path::new(&dir).join(name).is_dir(),
                    _ => false,
                };
            if (!dirs_only || is_dir) && emit(name.to_owned(), is_dir) {
                break;
            }
        }
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.take(MAX_PATH_SCAN_ENTRIES) {
        let Ok(entry) = entry else { break };
        let name = entry.file_name();
        if !name.as_encoded_bytes().starts_with(prefix.as_bytes()) {
            continue;
        }
        let is_dir = need_dirs && entry_is_dir(&entry, entry.file_type().ok());
        if dirs_only && !is_dir {
            continue;
        }
        if let Ok(name) = name.into_string() {
            if emit(name, is_dir) {
                break;
            }
        }
    }
}

fn entry_is_dir(entry: &fs::DirEntry, kind: Option<fs::FileType>) -> bool {
    kind.is_some_and(|ft| ft.is_dir() || (ft.is_symlink() && entry.path().is_dir()))
}

fn scan_completion_paths(
    prefix: &str,
    state: &ShellState,
    directories_only: bool,
    base: &Path,
) -> Vec<Completion> {
    if prefix.len() > MAX_COMPLETION_TEXT_BYTES {
        return Vec::new();
    }
    // A bare tilde shortcut scans a directory. The inserted path must
    // retain that directory even though the user hasn't typed the slash.
    let prefix = match prefix {
        "~" => "~/",
        "~+" => "~+/",
        "~-" => "~-/",
        other => other,
    };
    let lookup_prefix = unescape_shell_word(prefix);
    let expansion = leading_path_expansion(prefix);

    // `~alice<TAB>` names a person, not a path: there is nothing to scan
    // until the home directory it stands for is known.
    if let Some(user_prefix) = lookup_prefix
        .strip_prefix('~')
        .filter(|rest| expansion == Some('~') && !rest.contains('/'))
    {
        if !user_prefix.is_empty() {
            return complete_user_homes(user_prefix);
        }
    }

    let resolved;
    let expanded = if expansion.is_some() {
        let Some(path) = expand_completion_prefix(&lookup_prefix, state) else {
            return Vec::new();
        };
        resolved = path;
        &resolved
    } else {
        &lookup_prefix
    };

    let (dir, file_prefix) = if expanded.ends_with('/') {
        (expanded.as_str(), "")
    } else {
        match expanded.rfind('/') {
            Some(pos) => (&expanded[..=pos], &expanded[pos + 1..]),
            None => (".", expanded.as_str()),
        }
    };

    let typed_directory = match prefix.rfind('/') {
        Some(pos) => &prefix[..=pos],
        None => "",
    };
    // Locate the variable in the decoded path: the slash itself can be
    // quoted or escaped, as in `$BASE"/fi` or `$BASE\/fi`. Preserve that
    // syntax and leave already-quoted variables alone.
    let quoted;
    let typed_directory = match lookup_prefix.split_once('/') {
        Some((token, _))
            if typed_directory.starts_with(token) && quote_path_variable(token, state) =>
        {
            let tail = &typed_directory[token.len()..];
            quoted = format!(r#""{token}"{tail}"#);
            &quoted
        }
        _ => typed_directory,
    };
    let directory_quote = trailing_quote_context(typed_directory);
    let quote = directory_quote.or_else(|| trailing_quote_context(prefix));
    let folded_prefix = lowered(file_prefix);

    let mut completions = Vec::new();
    // Keep one tier at a time. Even a full fallback tier must leave the
    // scan open for the first eligible exact-case match.
    let mut exact_found = false;

    if let Ok(entries) = fs::read_dir(base.join(dir)) {
        for entry in entries.flatten().take(MAX_PATH_SCAN_ENTRIES) {
            let name = entry.file_name();
            let bytes = name.as_encoded_bytes();
            if bytes.first() == Some(&b'.') && !file_prefix.starts_with('.') {
                continue;
            }
            // Most entries in a large directory miss a specific prefix.
            // Reject them before validating or folding the entire filename.
            let exact = bytes.starts_with(file_prefix.as_bytes());
            if !exact {
                if exact_found || completions.len() >= MAX_COMPLETION_ITEMS {
                    continue;
                }
                let folded_match = match bytes.get(..folded_prefix.len()) {
                    Some(head) if head.is_ascii() => {
                        head.eq_ignore_ascii_case(folded_prefix.as_bytes())
                    }
                    // Case conversion can change the byte length, e.g. İ.
                    _ => name
                        .to_str()
                        .is_some_and(|s| lowered(s).starts_with(folded_prefix.as_ref())),
                };
                if !folded_match {
                    continue;
                }
            }
            let file_type = entry.file_type().ok();
            let is_dir = entry_is_dir(&entry, file_type);
            // For `cd doc<TAB>`, doc.txt must neither hide Documents/ nor
            // use up a candidate or metadata slot before a directory.
            if directories_only && !is_dir {
                continue;
            }
            // Never offer a lossy spelling or let it suppress a valid fallback.
            let Ok(name) = name.into_string() else {
                continue;
            };
            if exact && !exact_found {
                completions.clear();
                exact_found = true;
            }
            // Escape only the discovered name. Re-escaping the directory
            // would turn `$HOME/` into a literal `\$HOME/`.
            let mut text = String::with_capacity(typed_directory.len() + name.len() + 2);
            text.push_str(typed_directory);
            if let Some(quote) = quote {
                if directory_quote.is_none() {
                    text.push(quote);
                }
                push_in_quote(&mut text, &name, quote);
                text.push(if is_dir { '/' } else { quote });
            } else {
                // A generated leading tilde is a filename, not a request to
                // expand a different user's home directory.
                if typed_directory.is_empty() && name.starts_with('~') {
                    text.push('\\');
                }
                push_shell_word(&mut text, &name);
                if is_dir {
                    text.push('/');
                }
            }

            let description = if completions.len() < MAX_PATH_METADATA_ITEMS {
                file_type.and_then(|ft| path_metadata_desc(&entry, ft))
            } else {
                None
            };

            let completion = Completion {
                text,
                display: if is_dir { format!("{}/", name) } else { name },
                description,
                kind: if is_dir {
                    CompletionKind::Directory
                } else {
                    CompletionKind::File
                },
                is_dir,
            };
            completions.push(completion);
            if exact_found && completions.len() >= MAX_COMPLETION_ITEMS {
                break;
            }
        }
    }

    completions
}

thread_local! {
    /// Variable names, built once per shape of the environment. `echo $J`
    /// rebuilt one `Completion` per environment variable, local, array and
    /// associative array on every keystroke.
    static VARIABLE_CANDIDATES: std::cell::RefCell<Option<(u64, std::rc::Rc<Vec<Completion>>)>> =
        const { std::cell::RefCell::new(None) };
}

fn variable_candidate_generation(state: &ShellState) -> u64 {
    let locals: usize = state.local_vars_stack.iter().map(|s| s.vars.len()).sum();
    let arrays = state.globals.values().filter(|v| v.is_array()).count();
    (state.globals.len() as u64)
        .wrapping_mul(31)
        .wrapping_add(locals as u64)
        .wrapping_mul(31)
        .wrapping_add(arrays as u64)
}

fn complete_variable(prefix: &str, state: &ShellState) -> Vec<Completion> {
    let generation = variable_candidate_generation(state);
    let candidates = VARIABLE_CANDIDATES.with(|cell| {
        if let Some(cached) = cell
            .borrow()
            .as_ref()
            .filter(|(cached, _)| *cached == generation)
            .map(|(_, candidates)| candidates.clone())
        {
            return cached;
        }
        let built = std::rc::Rc::new(build_variable_candidates(state));
        *cell.borrow_mut() = Some((generation, built.clone()));
        built
    });

    top_matches(candidates.iter(), prefix, false, |_| true)
}

fn build_variable_candidates(state: &ShellState) -> Vec<Completion> {
    let mut completions = Vec::new();

    // Add special shell variables first
    let special_vars = vec![
        ("?", "Last exit code"),
        ("!", "Last background PID"),
        ("*", "All positional parameters"),
        ("@", "All positional parameters (quoted)"),
        ("#", "Number of positional parameters"),
        ("0", "Script/shell name"),
        ("-", "Shell options"),
        ("$", "Shell process ID"),
        ("_", "Last command argument"),
    ];

    for (var_name, description) in special_vars {
        {
            completions.push(Completion {
                text: format!("${}", var_name),
                display: var_name.to_string(),
                description: Some(description.to_string()),
                kind: CompletionKind::Variable,
                is_dir: false,
            });
        }
    }

    // Never echo environment values into the completion UI: values commonly
    // contain API keys, access tokens, and other screen-recording-sensitive data.
    for (name, slot, var) in state.visible_variables() {
        // Declared-but-unset names (`declare -x OLDPWD`) expand to nothing,
        // and exported entries that are not identifiers cannot be expanded.
        if !(var.is_set() || var.is_array()) || !crate::environment::is_valid_identifier(name) {
            continue;
        }
        let description = variable_kind_description(slot, var);
        if var.is_array() {
            let len = state.array_length(name);
            completions.push(Completion {
                text: format!("${{{}[@]}}", name),
                display: format!("{} [{}]", name, len),
                description: Some(format!("{} ({} items)", description, len)),
                kind: CompletionKind::Variable,
                is_dir: false,
            });
        } else {
            completions.push(Completion {
                text: format!("${}", name),
                display: name.to_string(),
                description: Some(description.to_string()),
                kind: CompletionKind::Variable,
                is_dir: false,
            });
        }
    }

    // Remove duplicates
    completions.dedup_by(|a, b| a.text == b.text);
    completions
}

/// Remember that a completion was taken, so it leads next time. Called from
/// the editor when a candidate is inserted, not when it is merely shown.
pub fn record_accepted(cmd: &str, candidate: &str) {
    if cmd.is_empty() {
        return;
    }
    if let Ok(mut db) = crate::accepted::get_accepted_db().lock() {
        db.record(cmd, candidate);
    }
}

/// The command whose argument is being completed at `cursor`, if any. The
/// editor needs it to record what was accepted.
pub fn command_at(buffer: &str, cursor: usize, state: &ShellState) -> Option<String> {
    let buf = &buffer[..cursor.min(buffer.len())];
    let (_, word_start) = extract_word_at(buf);
    let typed_before = active_command_segment(&buf[..word_start]);
    if is_command_position(typed_before) {
        return None;
    }
    let expanded = alias_expanded_segment(typed_before, &state.aliases);
    let cmd = command_words(expanded.trim()).next()?.to_string();
    (!cmd.is_empty()).then_some(cmd)
}

/// Clear the completion cache (useful for tests and cache invalidation)
pub fn clear_cache() {
    COMPLETION_CACHE.with(|cache| {
        cache.borrow_mut().clear();
    });
    PROBE_CACHE.with(|cache| {
        cache.borrow_mut().clear();
    });
    FILE_HISTORY.with(|entries| {
        *entries.borrow_mut() = None;
    });
    // The generation check catches an alias or function added between
    // commands; dropping it here also catches one merely redefined.
    COMMAND_CANDIDATES.with(|candidates| {
        *candidates.borrow_mut() = None;
    });
    // A variable's *value* can change without its name appearing or leaving,
    // and array lengths are shown in the list, so this drops between
    // commands rather than only when the generation count moves.
    VARIABLE_CANDIDATES.with(|candidates| {
        *candidates.borrow_mut() = None;
    });
}

const MAX_HISTORY_ARG_RESULTS: usize = 10;

/// Arguments this command has been given before, for the fallback when no
/// path matches. `git checkout release-2<TAB>` finds the branch spelling from
/// history even though nothing in the working tree matches.
fn complete_history_arguments(
    cmd: &str,
    prefix: &str,
    state: &ShellState,
    history: &History,
) -> Vec<Completion> {
    if cmd.is_empty() {
        return Vec::new();
    }
    let cwd = std::env::current_dir().ok();
    history_argument_completions(
        history.iter(),
        cmd,
        &state.aliases,
        prefix,
        cwd.as_deref().and_then(Path::to_str),
    )
}

thread_local! {
    // Callers outside the editor do not have a history ring. Decode their
    // file lazily, at most once per command line.
    static FILE_HISTORY: std::cell::RefCell<Option<History>> =
        const { std::cell::RefCell::new(None) };
}

fn with_history(
    history: Option<&History>,
    complete: impl FnOnce(&History) -> Vec<Completion>,
) -> Vec<Completion> {
    match history {
        Some(active) => complete(active),
        None => FILE_HISTORY.with(|cell| {
            complete(
                cell.borrow_mut()
                    .get_or_insert_with(|| History::new(10_000)),
            )
        }),
    }
}

/// Scan the current directory first, then other directories. Deduplicating
/// before that split lets a more recent remote entry steal the local place.
/// Stop as soon as the menu is full, even in very large histories.
fn history_argument_completions<'a>(
    entries: impl DoubleEndedIterator<Item = &'a crate::history::HistoryEntry> + Clone,
    cmd: &str,
    aliases: &HashMap<String, String>,
    prefix: &str,
    cwd: Option<&str>,
) -> Vec<Completion> {
    let mut seen = std::collections::HashSet::new();
    let mut results = Vec::new();
    // Arguments retain their raw quotes and escapes. A missing literal
    // prefix rules out the entire line without parsing its shell syntax.
    let needle = memchr::memmem::Finder::new(prefix);
    for local in [true, false] {
        if local && cwd.is_none() {
            continue;
        }
        let desc = if local {
            "history (this dir)"
        } else {
            "history"
        };
        for entry in entries.clone().rev() {
            let same_dir = cwd.is_some() && entry.cwd.as_deref() == cwd;
            if same_dir != local || needle.find(entry.command.as_bytes()).is_none() {
                continue;
            }
            for segment in split_command_segments(&entry.command) {
                let words = quote_aware_words(segment);
                let index = effective_command_index(&words);
                let Some(&head) = words.get(index) else {
                    continue;
                };
                if resolve_transparent_alias(head, aliases) != cmd {
                    continue;
                }
                for &arg in &words[index + 1..] {
                    if arg == prefix
                        || !arg.starts_with(prefix)
                        || !valid_completion_text(arg)
                        || !seen.insert(arg)
                    {
                        continue;
                    }
                    results.push(
                        Completion::new(arg.to_string(), CompletionKind::Other).with_desc(desc),
                    );
                    if results.len() == MAX_HISTORY_ARG_RESULTS {
                        return results;
                    }
                }
            }
        }
    }
    results
}

/// Complete history commands based on prefix
/// Returns a list of historical commands sorted by relevance
pub fn complete_from_history(prefix: &str) -> Vec<Completion> {
    let entries = crate::history::History::load_default_entries(10_000);
    complete_history_entries(&entries, prefix)
}

fn complete_history_entries(
    entries: &[crate::history::HistoryEntry],
    prefix: &str,
) -> Vec<Completion> {
    let mut completions = Vec::new();
    let mut seen = std::collections::HashSet::new();

    for entry in entries {
        let cmd = entry.command.split_whitespace().next().unwrap_or("");
        if !cmd.is_empty() && seen.insert(cmd.to_string()) {
            completions.push(Completion {
                text: cmd.to_string(),
                display: cmd.to_string(),
                description: Some("history".to_string()),
                kind: CompletionKind::Command,
                is_dir: false,
            });
        }
    }

    // Reverse to show most recent first, then filter
    completions.reverse();
    filter_completions(completions, prefix)
        .into_iter()
        .take(20)
        .collect()
}

/// Smart pipe completion: recommend pipe targets based on preceding command
pub fn complete_pipe_targets(buf: &str, prefix: &str) -> Vec<Completion> {
    let before_pipe = buf.rsplit_once('|').map(|x| x.0).unwrap_or("").trim();
    let parsed = fields::previous_command(before_pipe);
    let prev_cmd = parsed
        .as_deref()
        .unwrap_or_else(|| before_pipe.split_whitespace().next().unwrap_or(""));
    let prev_cmd_base = prev_cmd.rsplit('/').next().unwrap_or(prev_cmd);

    let suggestions: &[(&str, &str)] = match prev_cmd_base {
        "from-json" | "from-ndjson" | "from-yaml" | "from-csv" | "from-toml" | "from-xml"
        | "open" | "where" | "select" | "reject" | "wrap" | "update" | "upsert" | "insert"
        | "sort-by" | "summarize" | "join-by" | "unique" | "rename" | "enumerate" | "parse" => &[
            ("where", "Filter records"),
            ("select", "Choose columns"),
            ("summarize", "Aggregate by one or more keys"),
            ("join-by", "Match rows against a lookup file"),
            ("sort-by", "Sort records by field"),
            ("get", "Extract a field or cell"),
            ("take", "Keep the first rows"),
            ("to-table", "Render a table"),
            ("to-ndjson", "Write one JSON value per line"),
            ("to-json", "Write a JSON array"),
            ("save", "Save data by file extension"),
        ],
        "range" | "each" | "par-each" | "get" => &[
            ("each", "Map a closure over values"),
            ("where", "Filter values"),
            ("math", "Calculate a numeric result"),
            ("unique", "Keep distinct values"),
            ("wrap", "Name a column"),
            ("take", "Keep the first rows"),
            ("to-ndjson", "Write one JSON value per line"),
        ],
        "cat" | "less" | "head" | "tail" => &[
            ("grep", "Filter lines by pattern"),
            ("wc", "Count lines/words/bytes"),
            ("sort", "Sort lines"),
            ("uniq", "Remove duplicates"),
            ("awk", "Text processing"),
            ("sed", "Stream editing"),
            ("cut", "Extract columns"),
            ("tr", "Translate characters"),
        ],
        "curl" | "wget" => &[
            ("jq", "JSON processor"),
            ("grep", "Filter output"),
            ("python3 -m json.tool", "Pretty-print JSON"),
            ("tee", "Write and pass through"),
        ],
        "find" => &[
            ("xargs", "Execute on results"),
            ("grep", "Filter results"),
            ("sort", "Sort results"),
            ("wc -l", "Count results"),
            ("head", "First N results"),
        ],
        "ps" => &[
            ("grep", "Filter processes"),
            ("awk", "Extract columns"),
            ("sort", "Sort output"),
            ("head", "Top entries"),
        ],
        "ls" | "dir" => &[
            ("grep", "Filter files"),
            ("sort", "Sort output"),
            ("wc -l", "Count entries"),
            ("head", "First entries"),
        ],
        "docker" => &[
            ("grep", "Filter output"),
            ("awk", "Extract fields"),
            ("jq", "JSON processing"),
            ("xargs", "Execute on results"),
        ],
        "echo" | "printf" => &[
            ("tr", "Translate characters"),
            ("sed", "Stream editing"),
            ("base64", "Encode/decode"),
            ("xclip", "Copy to clipboard"),
        ],
        "git" => &[
            ("grep", "Filter output"),
            ("head", "First N lines"),
            ("wc -l", "Count lines"),
            ("sort", "Sort output"),
        ],
        "df" | "du" => &[
            ("sort -h", "Sort by size"),
            ("grep", "Filter output"),
            ("tail", "Last entries"),
            ("awk", "Extract columns"),
        ],
        _ => &[
            ("grep", "Filter by pattern"),
            ("sort", "Sort output"),
            ("head", "First N lines"),
            ("tail", "Last N lines"),
            ("wc", "Count lines/words"),
            ("awk", "Text processing"),
            ("xargs", "Execute on each line"),
            ("tee", "Write and pass through"),
        ],
    };

    let mut completions = Vec::new();
    for &(cmd, desc) in suggestions {
        if prefix.is_empty() || cmd.starts_with(prefix) {
            completions.push(Completion {
                text: cmd.to_string(),
                display: cmd.to_string(),
                description: Some(desc.to_string()),
                kind: CompletionKind::Command,
                is_dir: false,
            });
        }
    }
    completions
}

/// Detect project type and provide context-aware completions
fn find_upwards(name: &str) -> Option<std::path::PathBuf> {
    let cwd = std::env::current_dir().ok()?;
    find_upwards_from(&cwd, name)
}

fn find_upwards_from(start: &std::path::Path, name: &str) -> Option<std::path::PathBuf> {
    start
        .ancestors()
        .map(|dir| dir.join(name))
        .find(|path| path.is_file())
}

fn project_value_completion(text: String, description: impl Into<String>) -> Completion {
    Completion {
        display: text.clone(),
        text,
        description: Some(description.into()),
        kind: CompletionKind::Other,
        is_dir: false,
    }
}

/// Ignore only switches that cannot consume a script name as their value.
/// Once a script is present, its own arguments belong to the script.
fn node_script_position(cmd: &str, args: &[&str]) -> bool {
    if !matches!(cmd, "npm" | "pnpm" | "bun" | "yarn") {
        return false;
    }
    let mut words = args.iter().copied().filter(|word| {
        !matches!(
            *word,
            "--silent" | "-s" | "--if-present" | "--ignore-scripts"
        )
    });
    match words.next() {
        Some("run") => words.next().is_none(),
        Some("run-script") => cmd == "npm" && words.next().is_none(),
        None => cmd == "yarn",
        _ => false,
    }
}

/// Project names are data, even in a suggestion that includes a whole
/// command. Keep ordinary script and scoped package names readable.
fn project_argument(name: &str) -> std::borrow::Cow<'_, str> {
    let literal = |ch: char| ch.is_alphanumeric() || "_./-:@+".contains(ch);
    if name.chars().all(literal) {
        return std::borrow::Cow::Borrowed(name);
    }
    let mut escaped = String::with_capacity(name.len());
    for ch in name.chars() {
        if !literal(ch) {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    std::borrow::Cow::Owned(escaped)
}

fn valid_project_argument(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('-') && valid_completion_text(name)
}

fn rank_project_arguments(candidates: Vec<Completion>, prefix: &str) -> Vec<Completion> {
    // Truncating a manifest before matching loses exact hits late in the file.
    let mut results = rank_prefix_then_fuzzy(candidates, &unescape_shell_word(prefix));
    results.truncate(MAX_COMPLETION_ITEMS);
    for item in &mut results {
        if let std::borrow::Cow::Owned(escaped) = project_argument(&item.text) {
            item.text = escaped;
        }
    }
    results
}

fn complete_npm_scripts(prefix: &str) -> Vec<Completion> {
    let Some(path) = find_upwards("package.json") else {
        return Vec::new();
    };
    npm_scripts_from_path(&path, prefix)
}

fn npm_scripts_from_path(path: &std::path::Path, prefix: &str) -> Vec<Completion> {
    let Ok(content) = crate::io_guard::read_regular_text(path, MAX_COMPLETION_PROJECT_FILE_BYTES)
    else {
        return Vec::new();
    };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&content) else {
        return Vec::new();
    };
    json.get("scripts")
        .and_then(serde_json::Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(name, _)| name.starts_with(prefix) && valid_project_argument(name))
        .filter_map(|(name, command)| {
            Some(project_value_completion(name.clone(), command.as_str()?))
        })
        .collect()
}

fn node_script_runner(package_json: &Path) -> &'static str {
    let root = package_json
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."));
    if root.join("pnpm-lock.yaml").is_file() {
        "pnpm run"
    } else if root.join("yarn.lock").is_file() {
        "yarn"
    } else if root.join("bun.lock").is_file() || root.join("bun.lockb").is_file() {
        "bun run"
    } else {
        "npm run"
    }
}

#[derive(Clone, Copy)]
enum CargoArgKind {
    Package,
    Bin,
    Example,
    Test,
    Bench,
    Feature,
}

fn complete_cargo_argument(prefix: &str, kind: CargoArgKind, args: &[&str]) -> Vec<Completion> {
    // Read literal project files only. Neither Cargo nor a command embedded
    // in a path is executed to discover the active manifest.
    let mut path = None;
    let mut chosen = HashSet::new();
    let mut words = args.iter().copied();
    while let Some(word) = words.next() {
        let features = match word {
            "--manifest-path" => {
                path = words.next();
                continue;
            }
            "--features" | "-F" => words.next(),
            _ => {
                if let Some(value) = word.strip_prefix("--manifest-path=") {
                    path = Some(value);
                    continue;
                }
                word.strip_prefix("--features=").or_else(|| {
                    word.strip_prefix("-F")
                        .map(|s| s.strip_prefix('=').unwrap_or(s))
                })
            }
        };
        if let (CargoArgKind::Feature, Some(list)) = (kind, features) {
            remember_cargo_features(&mut chosen, list);
        }
    }
    let manifest = match path {
        Some(path) => PathBuf::from(unescape_shell_word(path)),
        None => match find_upwards("Cargo.toml") {
            Some(path) => path,
            None => return Vec::new(),
        },
    };
    cargo_matches(&manifest, prefix, kind, chosen)
}

fn remember_cargo_features(chosen: &mut HashSet<String>, list: &str) {
    let names = unescape_shell_word(list);
    chosen.extend(
        names
            .split([',', ' '])
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
    );
}

fn cargo_matches(
    manifest: &Path,
    prefix: &str,
    kind: CargoArgKind,
    mut chosen: HashSet<String>,
) -> Vec<Completion> {
    // Cargo accepts comma- and space-delimited lists. Preserve the user's
    // spelling before the last item, including quotes and escaped spaces.
    let (base, partial) = if matches!(kind, CargoArgKind::Feature) {
        let end = prefix.rfind([',', ' ']).map_or(0, |i| i + 1);
        let (base, partial) = prefix.split_at(end);
        remember_cargo_features(&mut chosen, base);
        (base, partial)
    } else {
        ("", prefix)
    };
    let candidates = cargo_values_from_manifest(manifest, kind)
        .into_iter()
        .filter(|value| valid_project_argument(value) && !chosen.contains(value.as_str()))
        .map(|value| {
            let description = match kind {
                CargoArgKind::Package => "workspace package",
                CargoArgKind::Bin => "binary target",
                CargoArgKind::Example => "example target",
                CargoArgKind::Test => "integration test",
                CargoArgKind::Bench => "benchmark target",
                CargoArgKind::Feature => "Cargo feature",
            };
            project_value_completion(value, description)
        })
        .collect();
    let mut results = rank_prefix_then_fuzzy(candidates, &unescape_shell_word(partial));
    results.truncate(MAX_COMPLETION_ITEMS);
    let existing_quote = trailing_quote_context(base);
    let quote = existing_quote.or_else(|| open_quote_context(partial).map(|(q, _)| q));
    for result in &mut results {
        result.text.clear();
        result.text.push_str(base);
        if let Some(quote) = quote {
            if existing_quote.is_none() {
                result.text.push(quote);
            }
            push_in_quote(&mut result.text, &result.display, quote);
            result.text.push(quote);
        } else {
            push_shell_word(&mut result.text, &result.display);
        }
    }
    results
}

fn cargo_values_from_manifest(manifest_path: &Path, kind: CargoArgKind) -> Vec<String> {
    let Ok(content) =
        crate::io_guard::read_regular_text(manifest_path, MAX_COMPLETION_PROJECT_FILE_BYTES)
    else {
        return Vec::new();
    };
    let Ok(manifest) = toml::from_str::<toml::Value>(&content) else {
        return Vec::new();
    };
    let root = manifest_path
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."));
    let mut values = Vec::new();

    match kind {
        CargoArgKind::Feature => {
            // An optional dependency implicitly defines a feature under its
            // local name unless some feature refers to it using dep:<name>.
            let mut hidden = HashSet::new();
            if let Some(features) = manifest.get("features").and_then(toml::Value::as_table) {
                values.extend(features.keys().cloned());
                hidden.extend(
                    features
                        .values()
                        .filter_map(toml::Value::as_array)
                        .flatten()
                        .filter_map(toml::Value::as_str)
                        .filter_map(|s| s.strip_prefix("dep:")),
                );
            }
            let targets = manifest
                .get("target")
                .and_then(toml::Value::as_table)
                .into_iter()
                .flat_map(|table| table.values());
            for scope in std::iter::once(&manifest).chain(targets) {
                for key in ["dependencies", "build-dependencies"] {
                    if let Some(deps) = scope.get(key).and_then(toml::Value::as_table) {
                        for (name, dep) in deps {
                            if dep.get("optional").and_then(toml::Value::as_bool) == Some(true)
                                && !hidden.contains(name.as_str())
                            {
                                values.push(name.clone());
                            }
                        }
                    }
                }
            }
        }
        CargoArgKind::Bin | CargoArgKind::Example | CargoArgKind::Test | CargoArgKind::Bench => {
            let (table, auto, dir) = match kind {
                CargoArgKind::Bin => ("bin", "autobins", "src/bin"),
                CargoArgKind::Example => ("example", "autoexamples", "examples"),
                CargoArgKind::Test => ("test", "autotests", "tests"),
                CargoArgKind::Bench => ("bench", "autobenches", "benches"),
                _ => unreachable!(),
            };
            if let Some(targets) = manifest.get(table).and_then(toml::Value::as_array) {
                values.extend(targets.iter().filter_map(|target| {
                    target
                        .get("name")
                        .and_then(toml::Value::as_str)
                        .map(str::to_string)
                }));
            }
            if let Some(package) = manifest.get("package") {
                if package.get(auto).and_then(toml::Value::as_bool) != Some(false) {
                    if matches!(kind, CargoArgKind::Bin) && root.join("src/main.rs").is_file() {
                        if let Some(name) = package.get("name").and_then(toml::Value::as_str) {
                            values.push(name.to_string());
                        }
                    }
                    values.extend(rust_target_names(&root.join(dir)));
                }
            }
        }
        CargoArgKind::Package => {
            if let Some(name) = manifest
                .get("package")
                .and_then(|package| package.get("name"))
                .and_then(toml::Value::as_str)
            {
                values.push(name.to_string());
            }
            if let Some(members) = manifest
                .get("workspace")
                .and_then(|workspace| workspace.get("members"))
                .and_then(toml::Value::as_array)
            {
                for member in members.iter().filter_map(toml::Value::as_str) {
                    let pattern = root.join(member).join("Cargo.toml");
                    let Some(pattern) = pattern.to_str() else {
                        continue;
                    };
                    if let Ok(paths) = glob::glob(pattern) {
                        for path in paths.flatten().take(MAX_COMPLETION_ITEMS) {
                            if let Ok(content) = crate::io_guard::read_regular_text(
                                &path,
                                MAX_COMPLETION_PROJECT_FILE_BYTES,
                            ) {
                                if let Ok(value) = toml::from_str::<toml::Value>(&content) {
                                    if let Some(name) = value
                                        .get("package")
                                        .and_then(|package| package.get("name"))
                                        .and_then(toml::Value::as_str)
                                    {
                                        values.push(name.to_string());
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    values.sort();
    values.dedup();
    values
}

fn rust_target_names(dir: &std::path::Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .take(MAX_COMPLETION_ITEMS)
        .filter_map(|entry| {
            let path = entry.path();
            if path.is_file() && path.extension().is_some_and(|ext| ext == "rs") {
                path.file_stem()
                    .map(|name| name.to_string_lossy().into_owned())
            } else if path.is_dir() && path.join("main.rs").is_file() {
                path.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            } else {
                None
            }
        })
        .collect()
}

/// Recognize switches that keep the current Makefile and do not need a
/// path argument. In particular, never guess goals for -C or -f, including
/// when those options occur inside a short-option cluster.
fn make_selected_goals(args: &[&str], prefix: &str) -> Option<std::collections::HashSet<String>> {
    let count = |text: &str| !text.is_empty() && text.bytes().all(|ch| ch.is_ascii_digit());
    let mut chosen = std::collections::HashSet::new();
    let mut optional_jobs = false;
    for raw in args {
        // Quote removal cannot resolve expansions or ANSI-C quoting.
        // They may introduce -C or -f, so defer to ordinary completion.
        if raw.contains(['$', '`']) {
            return None;
        }
        let word = unescape_shell_word(raw);
        let jobs = std::mem::take(&mut optional_jobs);
        if jobs && count(&word) {
            continue;
        }
        if let Some(long) = word.strip_prefix("--") {
            match long {
                "jobs" => optional_jobs = true,
                "always-make"
                | "dry-run"
                | "just-print"
                | "silent"
                | "quiet"
                | "keep-going"
                | "ignore-errors"
                | "no-print-directory"
                | "print-directory"
                | "trace"
                | "no-builtin-rules"
                | "no-builtin-variables"
                | "warn-undefined-variables" => {}
                _ if long.strip_prefix("jobs=").is_some_and(count) => {}
                _ => return None,
            }
        } else if let Some(flags) = word.strip_prefix('-') {
            // -sj4 means -s -j4. A bare -j may consume a separate count.
            let (switches, jobs) = match flags.split_once('j') {
                Some((switches, size)) => (switches, Some(size)),
                None => (flags, None),
            };
            if flags.is_empty() || !switches.chars().all(|ch| "BdeikLnpqrRsStw".contains(ch)) {
                return None;
            }
            match jobs {
                Some("") => optional_jobs = true,
                Some(size) if !count(size) => return None,
                _ => {}
            }
        } else if !word.contains('=') {
            chosen.insert(word);
        }
    }
    // Leave an in-progress job count alone, even if a target starts in digits.
    if optional_jobs && count(&unescape_shell_word(prefix)) {
        return None;
    }
    Some(chosen)
}

/// Prefer the nearest project, then GNU Make's default file order.
fn project_makefile(start: &Path) -> Option<PathBuf> {
    start.ancestors().find_map(|directory| {
        ["GNUmakefile", "makefile", "Makefile"]
            .into_iter()
            .map(|name| directory.join(name))
            .find(|path| path.is_file())
    })
}

fn complete_make_targets(prefix: &str) -> Vec<Completion> {
    let makefile = std::env::current_dir()
        .ok()
        .and_then(|cwd| project_makefile(&cwd));
    let Some(makefile) = makefile else {
        return Vec::new();
    };
    make_targets_from_path(&makefile, prefix)
        .into_iter()
        .map(|target| project_value_completion(target, "Makefile target"))
        .collect()
}

fn make_targets_from_path(path: &std::path::Path, prefix: &str) -> Vec<String> {
    let Ok(content) = crate::io_guard::read_regular_text(path, MAX_COMPLETION_PROJECT_FILE_BYTES)
    else {
        return Vec::new();
    };
    let mut targets = Vec::new();
    for line in content.lines() {
        if targets.len() >= MAX_COMPLETION_ITEMS {
            break;
        }
        if line.chars().next().is_some_and(char::is_whitespace) || line.starts_with('#') {
            continue;
        }
        let Some((names, remainder)) = line.split_once(':') else {
            continue;
        };
        if names.contains(['=', '#']) || remainder.trim_start().starts_with('=') {
            continue;
        }
        // Make treats escaped spaces as part of a goal name. Keep each
        // neighboring goal independent, including on a mixed rule.
        let mut escaped = false;
        for name in names.split(|ch: char| {
            let separator = !escaped && ch.is_whitespace();
            escaped = !escaped && ch == '\\';
            separator
        }) {
            let target = if name.contains('\\') {
                std::borrow::Cow::Owned(name.replace(r"\ ", " "))
            } else {
                std::borrow::Cow::Borrowed(name)
            };
            if target.starts_with(prefix)
                && !target.starts_with('.')
                && !target.contains(['%', '$', '\\'])
                && valid_project_argument(&target)
            {
                targets.push(target.into_owned());
            }
        }
    }
    targets.sort();
    targets.dedup();
    targets
}

pub fn complete_project_commands(prefix: &str) -> Vec<Completion> {
    let mut completions = Vec::new();
    let cwd = match std::env::current_dir() {
        Ok(p) => p,
        Err(_) => return completions,
    };

    // Cargo.toml → Rust project
    if find_upwards_from(&cwd, "Cargo.toml").is_some() {
        let rust_cmds: &[(&str, &str)] = &[
            ("cargo build", "Build the project"),
            ("cargo test", "Run tests"),
            ("cargo run", "Run the project"),
            ("cargo check", "Check for errors"),
            ("cargo clippy", "Run linter"),
            ("cargo fmt", "Format code"),
            ("cargo doc", "Build documentation"),
            ("cargo bench", "Run benchmarks"),
        ];
        for &(cmd, desc) in rust_cmds {
            if prefix.is_empty() || cmd.starts_with(prefix) {
                completions.push(Completion {
                    text: cmd.to_string(),
                    display: cmd.to_string(),
                    description: Some(desc.to_string()),
                    kind: CompletionKind::Command,
                    is_dir: false,
                });
            }
        }
    }

    // package.json → Node project
    if let Some(package_json) = find_upwards_from(&cwd, "package.json") {
        let runner = node_script_runner(&package_json);
        let head = format!("{runner} ");
        if head.starts_with(prefix) || prefix.starts_with(&head) {
            let partial = prefix.strip_prefix(&head).unwrap_or("");
            for script in npm_scripts_from_path(&package_json, partial)
                .into_iter()
                .take(MAX_COMPLETION_ITEMS)
            {
                let cmd = format!("{runner} {}", script.text);
                completions.push(Completion {
                    text: format!("{runner} {}", project_argument(&script.text)),
                    display: cmd,
                    description: script.description,
                    kind: CompletionKind::Command,
                    is_dir: false,
                });
            }
        }
    }

    // Makefile → Make targets
    if let Some(mf_path) = project_makefile(&cwd) {
        for target in make_targets_from_path(&mf_path, "") {
            let cmd = format!("make {}", target);
            if prefix.is_empty() || cmd.starts_with(prefix) {
                completions.push(Completion {
                    text: format!("make {}", project_argument(&target)),
                    display: cmd,
                    description: Some("Makefile target".to_string()),
                    kind: CompletionKind::Command,
                    is_dir: false,
                });
            }
        }
    }

    // pyproject.toml or setup.py → Python project
    if find_upwards_from(&cwd, "pyproject.toml").is_some()
        || find_upwards_from(&cwd, "setup.py").is_some()
    {
        let py_cmds: &[(&str, &str)] = &[
            ("python -m pytest", "Run tests"),
            ("pip install -e .", "Install in dev mode"),
            ("python -m mypy .", "Type check"),
            ("python -m black .", "Format code"),
        ];
        for &(cmd, desc) in py_cmds {
            if prefix.is_empty() || cmd.starts_with(prefix) {
                completions.push(Completion {
                    text: cmd.to_string(),
                    display: cmd.to_string(),
                    description: Some(desc.to_string()),
                    kind: CompletionKind::Command,
                    is_dir: false,
                });
            }
        }
    }

    // go.mod → Go project
    if find_upwards_from(&cwd, "go.mod").is_some() {
        let go_cmds: &[(&str, &str)] = &[
            ("go build ./...", "Build all packages"),
            ("go test ./...", "Run all tests"),
            ("go run .", "Run the project"),
            ("go vet ./...", "Check for issues"),
            ("go mod tidy", "Clean up dependencies"),
        ];
        for &(cmd, desc) in go_cmds {
            if prefix.is_empty() || cmd.starts_with(prefix) {
                completions.push(Completion {
                    text: cmd.to_string(),
                    display: cmd.to_string(),
                    description: Some(desc.to_string()),
                    kind: CompletionKind::Command,
                    is_dir: false,
                });
            }
        }
    }

    completions
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variable_completion_never_displays_environment_values() {
        let mut state = ShellState::new(false);
        state.globals.insert(
            "JSH_TEST_SECRET".to_string(),
            crate::variables::Variable::exported("super-secret-token".to_string()),
        );

        let completions = complete_variable("JSH_TEST_SECRET", &state);
        let secret = completions
            .iter()
            .find(|completion| completion.text == "$JSH_TEST_SECRET")
            .unwrap();
        assert_eq!(secret.description.as_deref(), Some("environment variable"));
        assert!(!format!("{:?}", secret.description).contains("super-secret-token"));
    }

    #[test]
    fn completion_boundary_rejects_hidden_insertions_and_escapes_metadata() {
        let completions = finalize_completions(vec![
            Completion {
                text: "safe".into(),
                display: "safe\x1b]52;c;bad\x07".into(),
                description: Some("left\u{202e}right".into()),
                kind: CompletionKind::Other,
                is_dir: false,
            },
            Completion {
                text: "hidden\u{2066}".into(),
                display: "hidden".into(),
                description: None,
                kind: CompletionKind::Other,
                is_dir: false,
            },
        ]);
        assert_eq!(completions.len(), 1);
        assert_eq!(completions[0].text, "safe");
        assert!(completions[0].display.contains("\\x1b"));
        assert!(completions[0]
            .description
            .as_deref()
            .is_some_and(|value| value.contains("\\u{202e}")));
    }

    #[test]
    fn common_prefix_is_unicode_safe() {
        let cjk = [
            Completion::new("你好".to_string(), CompletionKind::File),
            Completion::new("你们".to_string(), CompletionKind::File),
        ];
        assert_eq!(common_prefix(&cjk), "你");

        let emoji = [
            Completion::new("🦀cargo".to_string(), CompletionKind::Command),
            Completion::new("🦀cache".to_string(), CompletionKind::Command),
        ];
        assert_eq!(common_prefix(&emoji), "🦀ca");
    }

    #[test]
    fn history_completion_consumes_decoded_entries() {
        let entries = vec![crate::history::HistoryEntry {
            command: "git status --short".to_string(),
            timestamp: 1_700_000_000,
            cwd: Some("/workspace".to_string()),
        }];

        let completions = complete_history_entries(&entries, "git");
        assert_eq!(completions.len(), 1);
        assert_eq!(completions[0].text, "git");
        assert!(!completions[0].text.contains("1700000000"));
        assert!(!completions[0].text.contains("/workspace"));
    }

    #[test]
    fn git_dynamic_arguments_do_not_hide_spec_flags() {
        clear_cache();
        let mut state = ShellState::new(false);
        let buffer = "git push -";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "--force"));
        assert!(completions
            .iter()
            .any(|item| item.text == "--force-with-lease"));

        clear_cache();
        let buffer = "git checkout -";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "-b"));
        assert!(completions.iter().any(|item| item.text == "--track"));
    }

    #[test]
    fn git_transfer_options_keep_the_remote_and_ref_positions_distinct() {
        let mut state = ShellState::new(false);
        state.aliases.insert("gp".into(), "git push -u".into());
        state.cached_git_remote = Some("upstream".into());
        state.cached_git_branch = Some("main".into());
        clear_cache();
        probe_text_once("git:remotes", || Some("origin\nupstream\n".into()));
        probe_text_once("git:refs", || {
            Some("refs/heads/dev\nrefs/heads/main\n".into())
        });
        let mut texts = |line: &str| {
            complete(line, line.len(), &mut state)
                .1
                .into_iter()
                .map(|c| c.text)
                .collect::<Vec<_>>()
        };
        for line in [
            "git push -u ",
            "git push -vo ci.skip ",
            "git push --recurse-submodules check ",
            "git push --recurse-submodules=on-demand ",
            "git pull --recurse-submodules ",
            "git fetch --recurse-submodules ",
            "git push --mirror ",
            "git push --branches ",
            "git fetch -pj 4 ",
            "git push --force-with-lease -o ci.skip ",
            "git push --push-option='build fast' --repo ",
            "git pull --rebase -s ort -X theirs ",
            "git fetch --depth 1 --filter=blob:none -j4 ",
            "git fetch --prune -- ",
            "gp ",
        ] {
            assert_eq!(texts(line), ["upstream", "origin"], "{line}");
        }
        for line in [
            "git push -u origin ",
            "git push -- origin ",
            "git fetch -- --depth ",
            "git push --repo origin ",
            "git push --repo=origin --force-with-lease ",
            "git pull --rebase=merges upstream ",
            "git fetch origin --depth 1 ",
            "gp 'origin' ",
        ] {
            assert_eq!(texts(line), ["main", "dev"], "{line}");
        }
        assert_eq!(texts("git push --repo=or"), ["--repo=origin"]);
        assert_eq!(texts("git fetch --multiple 'upstream' "), ["origin"]);
        assert_eq!(texts("git fetch -pm origin "), ["upstream"]);
        for line in [
            "git fetch --depth ",
            "git push -o ",
            "git fetch --all ",
            "git push --all origin ",
            "git push --branches origin ",
            "git push --mirror origin ",
            "git push --recurse-submodules ",
            "git fetch --multiple upstream origin ",
        ] {
            assert!(texts(line).is_empty(), "{line}");
        }
        clear_cache();
    }

    #[test]
    fn git_ref_and_remote_names_keep_their_literal_spelling() {
        let mut state = ShellState::new(false);
        state.cached_git_branch = Some("topic/$work;test".into());
        state.cached_git_remote = Some("team$west".into());
        clear_cache();
        probe_text_once("git:refs", || {
            Some("refs/heads/topic/$work;test\nrefs/heads/fix/it's$done\n".into())
        });
        probe_text_once("git:remotes", || Some("team$west\n".into()));
        for (line, display, text) in [
            ("git switch fix/", "fix/it's$done", r"fix/it\'s\$done"),
            ("git switch 'fix/", "fix/it's$done", r"'fix/it'\''s$done'"),
            (
                r#"git switch "fix/"#,
                "fix/it's$done",
                r#""fix/it's\$done""#,
            ),
            ("git push -u team", "team$west", r"team\$west"),
            ("git push --repo=te", "team$west", r"--repo=team\$west"),
            (
                "git push origin topic/",
                "topic/$work;test",
                r"topic/\$work\;test",
            ),
            (
                r"git checkout topic/\$w",
                "topic/$work;test",
                r"topic/\$work\;test",
            ),
            (
                "git switch 'topic/",
                "topic/$work;test",
                "'topic/$work;test'",
            ),
            (
                "git push origin \"topic/",
                "topic/$work;test",
                r#""topic/\$work;test""#,
            ),
        ] {
            let (_, items) = complete(line, line.len(), &mut state);
            assert_eq!(items.len(), 1, "{line}: {items:?}");
            assert_eq!(items[0].display, display, "{line}");
            assert_eq!(
                unescape_shell_word(
                    items[0]
                        .text
                        .strip_prefix("--repo=")
                        .unwrap_or(&items[0].text)
                ),
                display,
                "{line}"
            );
            assert_eq!(items[0].text, text, "{line}");
        }
        clear_cache();
    }

    #[test]
    fn remote_branch_shortening_supports_any_remote_and_skips_head() {
        assert_eq!(
            split_remote_branch("upstream/feature/smart-completion"),
            Some(("upstream", "feature/smart-completion"))
        );
        assert_eq!(split_remote_branch("origin/HEAD"), None);
    }

    #[test]
    fn shell_word_escaping_round_trips_paths_with_spaces() {
        let path = "docs/release notes (final).md";
        let escaped = escape_shell_word(path);
        assert_eq!(escaped, "docs/release\\ notes\\ \\(final\\).md");
        assert_eq!(unescape_shell_word(&escaped), path);
        assert_eq!(
            unescape_shell_word("'docs/release notes'"),
            "docs/release notes"
        );
        assert_eq!(
            extract_word_at("cat docs/release\\ notes"),
            ("docs/release\\ notes".to_string(), 4)
        );
        assert_eq!(
            extract_word_at("cat \"docs/release notes"),
            ("\"docs/release notes".to_string(), 4)
        );
    }

    #[test]
    fn porcelain_z_parser_keeps_rename_destination_and_spaces() {
        let output = b" M file one.txt\0R  new name.txt\0old name.txt\0?? next file.txt\0";
        let entries = parse_git_status_entries(output);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0], (*b" M", "file one.txt".to_string()));
        assert_eq!(entries[1], (*b"R ", "new name.txt".to_string()));
        assert_eq!(entries[2], (*b"??", "next file.txt".to_string()));
    }

    #[test]
    fn git_ref_parser_combines_refs_and_deduplicates_remote_branches() {
        let refs = "refs/heads/main\nrefs/remotes/origin/HEAD\nrefs/remotes/origin/main\nrefs/remotes/upstream/feature/x\nrefs/tags/v1.0\n";
        let completions = parse_git_refs(refs, "", GitRefMode::Revision);
        assert_eq!(
            completions
                .iter()
                .map(|item| item.text.as_str())
                .collect::<Vec<_>>(),
            vec!["main", "feature/x", "v1.0"]
        );
        assert_eq!(
            completions[1].description.as_deref(),
            Some("remote (upstream)")
        );
    }

    #[test]
    fn git_ref_queries_search_past_the_menu_limit_before_ranking() {
        let mut state = ShellState::new(false);
        state.cached_git_branch = Some("release-current".into());
        clear_cache();
        // All earlier names also match "release-" fuzzily. A later prefix wins.
        let early = (0..MAX_COMPLETION_ITEMS)
            .map(|n| format!("early-release-{n}"))
            .collect::<Vec<_>>();
        probe_text_once("git:refs", || {
            let mut refs = early
                .iter()
                .map(|name| format!("refs/heads/{name}\n"))
                .collect::<String>();
            refs.push_str("refs/tags/release-2.1\n");
            Some(refs)
        });
        probe_text_once("git:local-branches", || {
            Some(format!(
                "{}\nrelease-current\nrelease-dev\tnew feature\n",
                early.join("\n")
            ))
        });
        probe_text_once("git:tags", || {
            Some(format!("{}\nrelease-2.1\n", early.join("\n")))
        });
        for (line, text, desc) in [
            ("git checkout release-", "release-2.1", "tag"),
            ("git switch -d rel.1", "release-2.1", "tag"),
            ("git restore --source rel.1", "release-2.1", "tag"),
            ("git tag -d release-", "release-2.1", "tag"),
            ("git branch -d release-", "release-dev", "new feature"),
        ] {
            let (_, items) = complete(line, line.len(), &mut state);
            assert_eq!(items.len(), 1, "{line}");
            assert_eq!(items[0].text, text, "{line}");
            assert_eq!(items[0].description.as_deref(), Some(desc), "{line}");
        }
        for generator in ["git_refs", "git_tags", "git_branches"] {
            let items = complete_from_generator(generator, "release-", &state);
            assert!(!items.is_empty(), "{generator}");
            assert!(items.iter().all(|item| item.text.starts_with("release-")));
        }
        assert_eq!(
            complete_git_refs("", GitRefMode::Revision).len(),
            MAX_COMPLETION_ITEMS
        );
        assert!(complete_git_refs("rel.1", GitRefMode::Transfer).is_empty());
        clear_cache();
    }

    #[test]
    fn git_explicit_remote_revisions_survive_short_name_collisions_and_quoting() {
        let mut state = ShellState::new(false);
        clear_cache();
        probe_text_once("git:refs", || {
            Some(
                "refs/heads/main\nrefs/remotes/origin/HEAD\nrefs/remotes/origin/main\n\
                 refs/remotes/origin/test/$it's;ok\nrefs/remotes/upstream/main\nrefs/tags/main\n"
                    .into(),
            )
        });
        for (line, text, desc) in [
            ("git checkout ma", "main", "branch"),
            ("git merge origin/m", "origin/main", "remote (origin)"),
            ("git log upstream/m", "upstream/main", "remote (upstream)"),
            (
                r"git diff origin/test/\$i",
                r"origin/test/\$it\'s\;ok",
                "remote (origin)",
            ),
            (
                "git checkout 'origin/test/",
                r"'origin/test/$it'\''s;ok'",
                "remote (origin)",
            ),
        ] {
            let (_, items) = complete(line, line.len(), &mut state);
            assert_eq!(items.len(), 1, "{line}: {items:?}");
            assert_eq!(items[0].text, text, "{line}");
            assert_eq!(items[0].description.as_deref(), Some(desc), "{line}");
            assert_eq!(unescape_shell_word(&items[0].text), items[0].display);
        }
        assert!(complete_git_refs("origin/", GitRefMode::Transfer).is_empty());
        clear_cache();
    }

    #[test]
    fn git_file_completion_respects_index_and_worktree_columns() {
        assert_eq!(git_file_description(*b"M ", "add"), None);
        assert_eq!(git_file_description(*b" M", "add"), Some("modified"));
        assert_eq!(git_file_description(*b"M ", "restore"), None);
        assert_eq!(
            git_file_description(*b"M ", "restore_staged"),
            Some("staged")
        );
        assert_eq!(git_file_description(*b"??", "restore"), None);
    }

    #[test]
    fn project_files_are_discovered_from_nested_directories() {
        let tmp = tempfile::tempdir().unwrap();
        let nested = tmp.path().join("src/deep");
        fs::create_dir_all(&nested).unwrap();
        fs::write(tmp.path().join("package.json"), "{\"scripts\":{}} ").unwrap();
        assert_eq!(
            find_upwards_from(&nested, "package.json"),
            Some(tmp.path().join("package.json"))
        );
    }

    #[test]
    fn npm_scripts_and_make_targets_are_project_native_arguments() {
        let tmp = tempfile::tempdir().unwrap();
        let package = tmp.path().join("package.json");
        fs::write(
            &package,
            r#"{"scripts":{"build":"vite build","test:unit":"vitest"}}"#,
        )
        .unwrap();
        let scripts = npm_scripts_from_path(&package, "test");
        assert_eq!(scripts.len(), 1);
        assert_eq!(scripts[0].text, "test:unit");
        assert_eq!(scripts[0].description.as_deref(), Some("vitest"));

        let makefile = tmp.path().join("Makefile");
        fs::write(
            &makefile,
            "# comment\nMODE := release\nbuild test: deps\n.PHONY: build\npattern-%:\n\t@echo ignored\n",
        )
        .unwrap();
        assert_eq!(
            make_targets_from_path(&makefile, ""),
            vec!["build".to_string(), "test".to_string()]
        );

        fs::write(tmp.path().join("pnpm-lock.yaml"), "lockfileVersion: 9").unwrap();
        assert_eq!(node_script_runner(&package), "pnpm run");
        fs::remove_file(tmp.path().join("pnpm-lock.yaml")).unwrap();
        fs::write(tmp.path().join("yarn.lock"), "").unwrap();
        assert_eq!(node_script_runner(&package), "yarn");
    }

    #[test]
    fn script_name_positions_end_before_script_arguments() {
        for (cmd, args) in [
            ("npm", &["--silent", "run-script"][..]),
            ("pnpm", &["run", "--if-present"]),
            ("yarn", &[]),
            ("bun", &["run"]),
        ] {
            assert!(node_script_position(cmd, args));
        }
        assert!(!node_script_position("npm", &["run", "test"]));
        assert!(!node_script_position("npm", &["--workspace", "run"]));
        assert!(!node_script_position("yarn", &["add"]));
        assert!(!node_script_position("git", &["run"]));
    }

    #[test]
    fn npm_script_limit_applies_after_matching() {
        let tmp = tempfile::tempdir().unwrap();
        let package = tmp.path().join("package.json");
        let mut scripts = serde_json::Map::new();
        for i in 0..MAX_COMPLETION_ITEMS {
            scripts.insert(format!("test:{i}"), serde_json::json!("ok"));
        }
        scripts.insert("test:late".into(), serde_json::json!("ok"));
        fs::write(
            &package,
            serde_json::json!({"scripts": scripts}).to_string(),
        )
        .unwrap();
        let candidates = npm_scripts_from_path(&package, "");
        let matches = rank_project_arguments(candidates.clone(), "test:late");
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].text, "test:late");
        assert_eq!(
            rank_project_arguments(candidates, "test").len(),
            MAX_COMPLETION_ITEMS
        );
    }

    #[test]
    fn common_prefix_stops_before_an_incomplete_shell_escape() {
        let prefix = |names: [&str; 2]| {
            let items = names
                .into_iter()
                .map(|name| project_value_completion(project_argument(name).into_owned(), "script"))
                .collect::<Vec<_>>();
            common_prefix(&items)
        };
        assert_eq!(prefix(["test space", "test;unit"]), "test");
        assert_eq!(prefix(["test one", "test two"]), r"test\ ");
        assert_eq!(prefix([r"test\one", r"test\two"]), r"test\\");
    }

    #[test]
    fn make_switches_keep_goals_and_job_counts_separate() {
        for args in [
            &["-s", "-j", "4", "build", r"docs\ notes"][..],
            &["-sj8", "build", "'docs notes'", "--dry-run"],
            &["--jobs=8", "build", "-k", "docs\\ notes", "MODE=debug"],
            &["build", "docs\\ notes", "-j"],
        ] {
            let selected = make_selected_goals(args, "test").unwrap();
            assert_eq!(selected.len(), 2);
            assert!(selected.contains("build") && selected.contains("docs notes"));
        }
        for prefix in ["4", "\"4", "'4", r"\4"] {
            assert!(make_selected_goals(&["-j"], prefix).is_none(), "{prefix}");
        }
        assert!(make_selected_goals(&["-j4"], "4").is_some());
        for option in [
            "-C",
            "-Csub",
            "-sf",
            "-fother",
            "'-f'",
            "$flags",
            "\"$flags\"",
            "${flags}",
            "$'-C'",
            "$(flags)",
            "`flags`",
            "--directory=sub",
            "--file",
            "--makefile=other",
            "-I",
            "-jfoo",
            "--unknown",
        ] {
            assert!(
                make_selected_goals(&["-s", option, "other"], "").is_none(),
                "{option}"
            );
        }
    }

    #[test]
    fn makefile_lookup_prefers_nearest_project_and_gnu_order() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().join("sub");
        fs::create_dir(&cwd).unwrap();
        fs::write(tmp.path().join("Makefile"), "parent:").unwrap();
        for name in ["makefile", "GNUmakefile"] {
            let file = cwd.join(name);
            fs::write(&file, "local:").unwrap();
            assert_eq!(project_makefile(&cwd), Some(file));
        }
    }

    #[test]
    fn make_rule_keeps_neighbors_of_a_goal_with_escaped_spaces() {
        let tmp = tempfile::tempdir().unwrap();
        let makefile = tmp.path().join("Makefile");
        fs::write(&makefile, r"all docs\ notes clean:").unwrap();
        assert_eq!(
            make_targets_from_path(&makefile, ""),
            ["all", "clean", "docs notes"]
        );
        assert_eq!(project_argument("docs notes"), r"docs\ notes");
    }

    #[test]
    fn project_arguments_keep_names_literal_in_and_out_of_quotes() {
        let tmp = tempfile::tempdir().unwrap();
        let package = tmp.path().join("package.json");
        fs::write(&package, r#"{"scripts":{"test:unit":"ok","test space;$x":"ok","--flag":"skip","":"skip","invalid":42}}"#).unwrap();
        let scripts = npm_scripts_from_path(&package, "");
        assert_eq!(scripts.len(), 2);
        let items = rank_project_arguments(scripts.clone(), r"test\ s");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].text, r"test\ space\;\$x");
        assert_eq!(items[0].display, "test space;$x");
        let quoted = "'test s";
        let items = requote_completions(rank_project_arguments(scripts, quoted), quoted);
        assert_eq!(items[0].text, "'test space;$x'");
        assert_eq!(project_argument("@scope/pkg"), "@scope/pkg");
        assert_eq!(project_argument("test:unit"), "test:unit");
        assert_eq!(project_argument("~"), r"\~");

        let makefile = tmp.path().join("Makefile");
        fs::write(
            &makefile,
            "URL = https://example.org\n$(TARGET):\n-f:\ncheck&lint:\n",
        )
        .unwrap();
        assert_eq!(make_targets_from_path(&makefile, ""), ["check&lint"]);
        assert_eq!(project_argument("check&lint"), r"check\&lint");
    }

    #[test]
    fn cargo_manifest_completes_bins_examples_features_and_packages() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("src/bin")).unwrap();
        fs::create_dir_all(tmp.path().join("examples")).unwrap();
        fs::create_dir_all(tmp.path().join("crates/helper/src")).unwrap();
        fs::write(tmp.path().join("src/main.rs"), "fn main() {}").unwrap();
        fs::write(tmp.path().join("src/bin/admin.rs"), "fn main() {}").unwrap();
        fs::write(tmp.path().join("examples/demo.rs"), "fn main() {}").unwrap();
        fs::write(
            tmp.path().join("Cargo.toml"),
            "[package]\nname='app'\nversion='0.1.0'\n[features]\ndefault=[]\nserde=[]\n[workspace]\nmembers=['crates/*']\n",
        )
        .unwrap();
        fs::write(
            tmp.path().join("crates/helper/Cargo.toml"),
            "[package]\nname='helper'\nversion='0.1.0'\n",
        )
        .unwrap();
        let manifest = tmp.path().join("Cargo.toml");

        assert_eq!(
            cargo_values_from_manifest(&manifest, CargoArgKind::Bin),
            vec!["admin".to_string(), "app".to_string()]
        );
        assert_eq!(
            cargo_values_from_manifest(&manifest, CargoArgKind::Example),
            vec!["demo".to_string()]
        );
        assert_eq!(
            cargo_matches(
                &manifest,
                "default,s",
                CargoArgKind::Feature,
                HashSet::new()
            )
            .into_iter()
            .map(|item| item.text)
            .collect::<Vec<_>>(),
            vec!["default,serde".to_string()]
        );
        assert_eq!(
            cargo_matches(&manifest, "h", CargoArgKind::Package, HashSet::new())
                .into_iter()
                .map(|item| item.text)
                .collect::<Vec<_>>(),
            vec!["helper".to_string()]
        );
    }

    #[test]
    fn cargo_features_include_optional_dependencies_unless_namespaced() {
        let tmp = tempfile::tempdir().unwrap();
        let manifest = tmp.path().join("Cargo.toml");
        fs::write(
            &manifest,
            r#"
            [package]
            name = "project"
            version = "0.1.0"
            edition = "2024"
            [features]
            default = ["show"]
            show = ["dep:hidden"]
            [dependencies]
            alias = { package = "real", version = "1", optional = true }
            hidden = { version = "1", optional = true }
            ordinary = "1"
            [build-dependencies]
            codegen = { version = "1", optional = true }
            [target.'cfg(unix)'.dependencies]
            platform = { version = "1", optional = true }
            "#,
        )
        .unwrap();
        assert_eq!(
            cargo_values_from_manifest(&manifest, CargoArgKind::Feature),
            ["alias", "codegen", "default", "platform", "show"]
        );
    }

    #[test]
    fn cargo_honors_manifest_path_and_prior_feature_lists() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("other project");
        fs::create_dir(&project).unwrap();
        let manifest = project.join("Cargo.toml");
        fs::write(
            &manifest,
            r#"
            [package]
            name = "other"
            version = "0.1.0"
            [[bin]]
            name = "helper"
            [features]
            alpha = []
            beta = []
            gamma = []
            "#,
        )
        .unwrap();
        let mut state = ShellState::new(false);
        let path = format!("'{}'", manifest.display());
        let mut candidates = |args: &str| {
            let line = format!("cargo build --manifest-path{args}");
            clear_cache();
            complete(&line, line.len(), &mut state)
                .1
                .into_iter()
                .map(|item| item.text)
                .collect::<Vec<_>>()
        };
        for (args, expected) in [
            (format!(" {path} --bin he"), "helper"),
            (format!(" {path} --features='al"), "--features='alpha'"),
            (
                format!("={path} --features=alpha,beta,g"),
                "--features=alpha,beta,gamma",
            ),
            (
                format!(" {path} -Falpha --features 'beta g"),
                "'beta gamma'",
            ),
            (
                format!("={path} -F=alpha --features=\"beta,g"),
                "--features=\"beta,gamma\"",
            ),
            (format!(" {path} --features 'alpha beta' -F "), "gamma"),
            (format!(" {path} --features=alpha -Fbeta -Fg"), "-Fgamma"),
            (
                format!(" {path} -F alpha\\ beta\\ g"),
                "alpha\\ beta\\ gamma",
            ),
        ] {
            assert_eq!(candidates(&args), [expected], "{args}");
        }
        assert!(candidates(&format!(" {path} -Falpha,beta,gamma -F ")).is_empty());
        assert!(candidates(&format!(" {path} --features default")).is_empty());
        assert!(candidates("=missing/Cargo.toml --features ").is_empty());
    }

    #[test]
    fn cargo_target_discovery_respects_manifest_overrides() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let manifest = root.join("Cargo.toml");
        fs::write(
            &manifest,
            r#"
            [package]
            name = "app"
            version = "0.1.0"
            edition = "2021"
            autobenches = false
            [[bench]]
            name = "explicit"
            path = "benches/disabled.rs"
            [[test]]
            name = "custom"
            path = "integration.rs"
        "#,
        )
        .unwrap();
        fs::create_dir_all(root.join("tests/nested")).unwrap();
        fs::create_dir_all(root.join("benches")).unwrap();
        for file in [
            "tests/nested/main.rs",
            "tests/simple.rs",
            "tests/data.txt",
            "benches/disabled.rs",
            "integration.rs",
        ] {
            fs::write(root.join(file), "").unwrap();
        }
        assert_eq!(
            cargo_values_from_manifest(&manifest, CargoArgKind::Test),
            ["custom", "nested", "simple"]
        );
        assert_eq!(
            cargo_values_from_manifest(&manifest, CargoArgKind::Bench),
            ["explicit"]
        );
        fs::write(&manifest, "[invalid").unwrap();
        assert!(cargo_matches(&manifest, "a,", CargoArgKind::Feature, HashSet::new()).is_empty());
        assert!(cargo_matches(&manifest, "", CargoArgKind::Test, HashSet::new()).is_empty());
    }

    #[test]
    fn cargo_completes_targets_and_only_the_active_feature() {
        let mut state = ShellState::new(false);
        state.aliases.insert("cbuild".into(), "cargo build".into());
        for (line, expected) in [
            ("cbuild -Fdefault,a", "-Fdefault,ai"),
            ("cargo build -pjsh", "-pjsh"),
            ("cargo build --features=default,a", "--features=default,ai"),
            ("cargo check -F default,a", "default,ai"),
            ("cargo build --features ai,dft", "ai,default"),
            ("cargo test --test builtin_op", "builtin_options_tests"),
            ("cargo bench --bench=bench_co", "--bench=bench_completion"),
        ] {
            clear_cache();
            let (_, items) = complete(line, line.len(), &mut state);
            assert!(
                items.iter().any(|item| item.text == expected),
                "{line}: {items:?}"
            );
            assert!(!items
                .iter()
                .any(|item| item.text.contains("default,default")));
        }
        let line = "cargo build -F ai,";
        let (_, items) = complete(line, line.len(), &mut state);
        assert!(items.iter().any(|item| item.text == "ai,default"));
        assert!(!items.iter().any(|item| item.text == "ai,ai"));
        let line = "cargo build --features=default,ai,ai";
        assert!(complete(line, line.len(), &mut state).1.is_empty());
    }

    #[test]
    fn active_command_segment_handles_connectors_quotes_and_subshells() {
        assert_eq!(
            active_command_segment("echo 'x; y' && git push"),
            "git push"
        );
        assert_eq!(
            active_command_segment("echo $(printf 'a;b') && cargo run"),
            "cargo run"
        );
        assert_eq!(active_command_segment("echo x | grep y"), "grep y");
        assert_eq!(first_command("RUST_LOG=debug cargo test"), "cargo");
    }

    #[test]
    fn completion_routes_to_the_command_after_connectors() {
        clear_cache();
        let mut state = ShellState::new(false);
        let buffer = "echo ok && git pu";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "push"));

        clear_cache();
        let buffer = "echo ok; git push -";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "--force"));

        assert!(is_command_position(active_command_segment("echo ok\n")));

        let word_start = "false || ".len();
        let before = "false || "[..word_start].trim_end();
        assert!(!before.ends_with('|') || before.ends_with("||"));
    }

    #[test]
    fn completion_respects_multiline_word_boundaries() {
        let mut state = ShellState::new(false);
        for (buffer, typed_word, expected) in [
            ("printf hi\nech", "ech", "echo"),
            ("printf hi\nec\\\nh", "ec\\\nh", "echo"),
            ("git \\\npush --for", "--for", "--force"),
            ("gi\\\nt push --fo\\\nr", "--fo\\\nr", "--force"),
        ] {
            clear_cache();
            let (word_start, completions) = complete(buffer, buffer.len(), &mut state);
            assert_eq!(&buffer[word_start..], typed_word, "{buffer:?}");
            assert!(
                completions.iter().any(|item| item.text == expected),
                "{buffer:?}: {completions:?}"
            );
        }

        assert_eq!(
            without_line_continuations("'keep\\\nthis' \"join\\\nthis\" keep\\\\\nthis"),
            "'keep\\\nthis' \"jointhis\" keep\\\\\nthis"
        );

        clear_cache();
        let buffer = "ls | \\\n gr";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert_eq!(last_source(), Some("pipe target"));
        assert!(completions.iter().any(|item| item.text == "grep"));
    }

    #[test]
    fn escaped_connector_arguments_keep_completion_in_the_same_command() {
        let mut state = ShellState::new(false);
        for connector in [';', '|', '(', '{'] {
            clear_cache();
            let buffer = format!("git push target\\{connector} --for");
            let (word_start, completions) = complete(&buffer, buffer.len(), &mut state);
            assert_eq!(&buffer[word_start..], "--for", "{buffer}");
            assert!(
                completions.iter().any(|item| item.text == "--force"),
                "{buffer}: {completions:?}"
            );
        }
    }

    #[test]
    fn spec_option_values_complete_separate_and_inline_forms() {
        clear_cache();
        let mut state = ShellState::new(false);

        let buffer = "npm publish --access p";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "public"));

        clear_cache();
        let buffer = "npm publish --access=p";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions
            .iter()
            .any(|item| item.text == "--access=public"));

        clear_cache();
        let buffer = "cargo build --features=a";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "--features=ai"));

        clear_cache();
        let buffer = "cargo install --path s";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "src/"));
    }

    // Keep command-name tests independent of the host's PATH and the
    // background scan's delivery time on a busy build machine.
    fn cargo_path(state: &mut ShellState) -> tempfile::TempDir {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let cargo = dir.path().join("cargo");
        fs::write(&cargo, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(cargo, fs::Permissions::from_mode(0o700)).unwrap();
        state.replace_path_for_test(dir.path().to_str().unwrap());
        dir
    }

    #[test]
    fn wrappers_assignments_and_simple_aliases_route_to_the_real_command() {
        assert_eq!(first_command("sudo git push"), "git");
        assert_eq!(
            first_command("sudo -u root env RUST_LOG=debug cargo test"),
            "cargo"
        );
        assert_eq!(first_command("time -p command git status"), "git");

        let mut state = ShellState::new(false);
        let _cargo = cargo_path(&mut state);
        state.aliases.insert("g".into(), "git".into());

        clear_cache();
        let buffer = "sudo git pu";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "push"));

        clear_cache();
        let buffer = "RUST_LOG=debug car";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "cargo"));

        clear_cache();
        let buffer = "g pu";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "push"));

        clear_cache();
        let buffer = "sudo git push -";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "--force"));

        clear_cache();
        let buffer = "sudo -u 'example user' git push --for";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "--force"));
    }

    #[test]
    fn ssh_config_parser_keeps_aliases_and_drops_patterns() {
        let config = "# comment\n\
            Host dev prod-*\n\
            \tHostName dev.example.com\n\
            host staging bastion\n\
            Match host other\n\
            Host !deny secret?\n";
        assert_eq!(
            parse_ssh_config_directives(config).0,
            vec!["dev", "staging", "bastion"]
        );
    }

    #[test]
    fn known_hosts_parser_skips_hashed_and_ipv6_and_unwraps_ports() {
        let known = "github.com ssh-ed25519 AAAA\n\
            |1|hash|hash= ssh-rsa AAAA\n\
            @cert-authority *.corp.example ssh-rsa AAAA\n\
            [bastion.example]:2222,10.0.0.5 ecdsa-sha2-nistp256 AAAA\n\
            fe80::1 ssh-ed25519 AAAA\n\
            # comment\n";
        assert_eq!(
            parse_known_hosts(known),
            vec!["github.com", "bastion.example", "10.0.0.5"]
        );
    }

    #[test]
    fn ssh_family_completes_hosts_preserving_user_and_scp_colon() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join(".ssh")).unwrap();
        fs::write(
            tmp.path().join(".ssh/config"),
            "Host devbox\n  HostName dev.example.com\n",
        )
        .unwrap();
        fs::write(
            tmp.path().join(".ssh/known_hosts"),
            "devbox ssh-ed25519 AAAA\nweb.example.com ssh-ed25519 AAAA\n",
        )
        .unwrap();

        let hosts = complete_ssh_hosts("dev", false, tmp.path());
        assert_eq!(hosts.len(), 1, "config and known_hosts entries deduplicate");
        assert_eq!(hosts[0].text, "devbox");
        assert_eq!(hosts[0].description.as_deref(), Some("ssh config"));

        let hosts = complete_ssh_hosts("root@", true, tmp.path());
        let texts: Vec<&str> = hosts.iter().map(|c| c.text.as_str()).collect();
        assert!(texts.contains(&"root@devbox:"));
        assert!(texts.contains(&"root@web.example.com:"));

        assert!(complete_ssh_hosts("devbox:/etc", false, tmp.path()).is_empty());
    }

    #[test]
    fn ssh_offers_hosts_only_until_a_destination_exists() {
        assert_eq!(ssh_positional_count(&["ssh"]), 0);
        assert_eq!(ssh_positional_count(&["ssh", "-p", "2222"]), 0);
        assert_eq!(ssh_positional_count(&["ssh", "-v", "devbox"]), 1);
        assert_eq!(ssh_positional_count(&["ssh", "devbox", "ls"]), 2);
    }

    #[test]
    fn declaration_builtins_complete_bare_names() {
        let mut state = ShellState::new(false);
        state.globals.insert(
            "JSH_COMPLETE_ME".to_string(),
            crate::variables::Variable::exported("value".to_string()),
        );

        clear_cache();
        let buffer = "export JSH_COMPLE";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions
            .iter()
            .any(|item| item.text == "JSH_COMPLETE_ME"));
        assert!(completions.iter().all(|item| !item.text.starts_with('$')));

        state.functions.insert(
            "deploy_widgets".to_string(),
            crate::parser::ast::CompoundCommand::BraceGroup {
                body: Vec::new(),
                redirects: Vec::new(),
            },
        );
        for buffer in [
            "unset -f deploy",
            "export -nf deploy",
            "readonly -f deploy",
            "declare -ft deploy",
            "typeset -F deploy",
        ] {
            clear_cache();
            let (_, completions) = complete(buffer, buffer.len(), &mut state);
            assert!(
                completions.iter().any(|item| item.text == "deploy_widgets"),
                "{buffer}"
            );
        }
    }

    #[test]
    fn unalias_completes_alias_names_with_expansions() {
        let mut state = ShellState::new(false);
        state
            .aliases
            .insert("gs".to_string(), "git status".to_string());

        clear_cache();
        let buffer = "unalias g";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        let alias = completions.iter().find(|item| item.text == "gs").unwrap();
        assert_eq!(alias.description.as_deref(), Some("alias for git status"));
    }

    #[test]
    fn which_and_type_complete_command_names() {
        let mut state = ShellState::new(false);
        clear_cache();
        let buffer = "which ech";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "echo"));
    }

    #[test]
    fn job_control_completes_specs_and_kill_completes_signals() {
        let mut state = ShellState::new(false);
        state
            .jobs
            .add(nix::unistd::Pid::from_raw(4242), "sleep 100".to_string());

        clear_cache();
        let buffer = "fg %";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        let job = completions.iter().find(|item| item.text == "%1").unwrap();
        assert!(job.description.as_deref().unwrap().contains("sleep 100"));

        clear_cache();
        let buffer = "kill 42";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "4242"));

        clear_cache();
        let buffer = "kill -";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "-9"));
        assert!(completions.iter().any(|item| item.text == "-TERM"));
    }

    #[test]
    fn braced_variables_complete_closed() {
        let mut state = ShellState::new(false);
        state.globals.insert(
            "JSH_BRACED_VAR".to_string(),
            crate::variables::Variable::exported("value".to_string()),
        );

        clear_cache();
        let buffer = "echo ${JSH_BRACED";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions
            .iter()
            .any(|item| item.text == "${JSH_BRACED_VAR}"));
    }

    #[test]
    fn assignment_values_complete_as_paths() {
        assert_eq!(assignment_value_start("DEST=sr"), Some(5));
        assert_eq!(assignment_value_start("PATH+=/usr"), Some(6));
        assert_eq!(assignment_value_start("--bin=x"), None);
        assert_eq!(assignment_value_start("no-equals"), None);

        let mut state = ShellState::new(false);
        clear_cache();
        let buffer = "export DEST=sr";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "DEST=src/"));
    }

    #[test]
    fn history_arguments_complete_for_the_same_command_newest_and_here_first() {
        let entry = |command: &str, cwd: Option<&str>| crate::history::HistoryEntry {
            command: command.to_string(),
            timestamp: 0,
            cwd: cwd.map(|s| s.to_string()),
        };
        let entries = [
            entry("git checkout release-2.1", Some("/elsewhere")),
            entry("sudo git checkout hotfix-branch", Some("/elsewhere")),
            entry("cat notes.txt | git checkout feature-x", Some("/here")),
            entry("git checkout main", Some("/here")),
            entry("echo 'git checkout not-a-command'", Some("/here")),
        ];
        let aliases = HashMap::new();

        let completions =
            history_argument_completions(entries.iter(), "git", &aliases, "", Some("/here"));
        let texts: Vec<&str> = completions.iter().map(|c| c.text.as_str()).collect();
        // Same-directory entries lead, newest first; the quoted echo payload
        // is not treated as a git invocation.
        assert_eq!(
            texts,
            vec![
                "checkout",
                "main",
                "feature-x",
                "hotfix-branch",
                "release-2.1"
            ]
        );

        let completions =
            history_argument_completions(entries.iter(), "git", &aliases, "release", None);
        assert_eq!(completions.len(), 1);
        assert_eq!(completions[0].text, "release-2.1");
        assert_eq!(completions[0].description.as_deref(), Some("history"));
    }

    #[test]
    fn history_arguments_resolve_aliases_and_keep_quoted_spellings() {
        let entries = [crate::history::HistoryEntry {
            command: "g commit -m 'fix: handle | in args'".to_string(),
            timestamp: 0,
            cwd: None,
        }];
        let mut aliases = HashMap::new();
        aliases.insert("g".to_string(), "git".to_string());

        let completions = history_argument_completions(entries.iter(), "git", &aliases, "", None);
        let texts: Vec<&str> = completions.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, vec!["commit", "-m", "'fix: handle | in args'"]);
    }

    #[test]
    fn history_arguments_keep_local_duplicates_and_limit_only_insertable_choices() {
        let entry = |command: String, dir: &str| crate::history::HistoryEntry {
            command,
            timestamp: 0,
            cwd: Some(dir.to_string()),
        };
        let mut entries = vec![
            entry("run task-old".into(), "/here"),
            entry("run task-common".into(), "/here"),
            entry("run task-common".into(), "/another"),
            entry("run task-new".into(), "/here"),
            entry(
                format!("run task-{}", "x".repeat(MAX_COMPLETION_TEXT_BYTES)),
                "/here",
            ),
        ];
        for n in 0..12 {
            entries.push(entry(format!("run task-{n}"), "/another"));
        }
        let completions = history_argument_completions(
            entries.iter(),
            "run",
            &HashMap::new(),
            "task-",
            Some("/here"),
        );
        assert_eq!(completions.len(), MAX_HISTORY_ARG_RESULTS);
        let texts: Vec<_> = completions.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(
            &texts[..4],
            &["task-new", "task-common", "task-old", "task-11"]
        );
        assert_eq!(
            completions[1].description.as_deref(),
            Some("history (this dir)")
        );
        assert_eq!(completions[3].description.as_deref(), Some("history"));
    }

    #[test]
    fn history_argument_scan_stops_after_the_last_visible_local_match() {
        let entries: Vec<_> = (0..100)
            .map(|n| crate::history::HistoryEntry {
                command: format!("echo x | sudo g '雪 {n}'"),
                timestamp: 0,
                cwd: Some("/here".into()),
            })
            .collect();
        let visited = std::cell::Cell::new(0);
        let aliases = HashMap::from([("g".into(), "gc".into()), ("gc".into(), "git".into())]);
        let completions = history_argument_completions(
            entries.iter().inspect(|_| visited.set(visited.get() + 1)),
            "git",
            &aliases,
            "'雪",
            Some("/here"),
        );
        assert_eq!(completions.len(), MAX_HISTORY_ARG_RESULTS);
        assert_eq!(completions[0].text, "'雪 99'");
        assert_eq!(visited.get(), MAX_HISTORY_ARG_RESULTS);
    }

    #[test]
    fn command_segment_and_word_splitting_respect_quotes() {
        assert_eq!(
            split_command_segments("git log | grep 'a|b' && make > out.txt"),
            vec!["git log ", " grep 'a|b' ", " make ", " out.txt"]
        );
        assert_eq!(
            quote_aware_words(r#"cp "my file" dest\ dir"#),
            vec!["cp", "\"my file\"", r"dest\ dir"]
        );
    }

    #[test]
    fn cd_still_prefers_local_directories() {
        let mut state = ShellState::new(false);
        clear_cache();
        let buffer = "cd sr";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "src/"));
    }

    #[test]
    fn docker_container_and_image_parsers_build_labelled_completions() {
        let containers = "web\tnginx:1.27\tUp 2 hours\n\
            db\tpostgres:16\tExited (0) 3 days ago\n\
            \t\t\n";
        let results = parse_docker_containers(containers, "");
        let texts: Vec<&str> = results.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, vec!["web", "db"]);
        assert_eq!(
            results[0].description.as_deref(),
            Some("nginx:1.27 — Up 2 hours")
        );
        assert_eq!(parse_docker_containers(containers, "w").len(), 1);

        let images = "nginx:1.27\t68MB\n\
            nginx:latest\t68MB\n\
            myapp:<none>\t120MB\n\
            <none>:<none>\t80MB\n";
        let results = parse_docker_images(images, "");
        let texts: Vec<&str> = results.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, vec!["nginx:1.27", "nginx:latest", "myapp"]);
        assert_eq!(results[0].description.as_deref(), Some("68MB"));
    }

    #[test]
    #[ignore = "requires a running docker daemon"]
    fn docker_probe_lists_live_containers() {
        let results = complete_docker_containers("", false);
        assert!(!results.is_empty());
        for completion in &results {
            assert!(completion.description.is_some());
        }
    }

    #[test]
    fn kill_offers_own_processes_from_proc() {
        let results = complete_system_pids("");
        // The scan sees at least this test process's parent; every entry is a
        // numeric PID that is not this process, labelled with a command name.
        assert!(!results.is_empty());
        let own = std::process::id().to_string();
        for completion in &results {
            assert!(completion.text.parse::<u32>().is_ok());
            assert_ne!(completion.text, own);
            assert!(completion.description.is_some());
        }
    }

    #[test]
    fn package_json_dependencies_complete_for_uninstall() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("package.json");
        fs::write(
            &path,
            r#"{
                "dependencies": {"react": "^19.0.0", "left-pad": "1.3.0"},
                "devDependencies": {"typescript": "~5.9.0"}
            }"#,
        )
        .unwrap();

        let results = npm_dependencies_from_path(&path, "");
        let texts: Vec<&str> = results.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, vec!["react", "left-pad", "typescript"]);
        assert_eq!(
            results[0].description.as_deref(),
            Some("dependency ^19.0.0")
        );
        assert_eq!(
            results[2].description.as_deref(),
            Some("dev dependency ~5.9.0")
        );

        let results = npm_dependencies_from_path(&path, "type");
        assert_eq!(results.len(), 1);
    }

    #[test]
    fn sudo_user_option_value_completes_users_until_the_command_starts() {
        assert_eq!(wrapper_value_kind("sudo -u "), Some(WrapperValueKind::User));
        assert_eq!(
            wrapper_value_kind("RUST_LOG=x sudo --user "),
            Some(WrapperValueKind::User)
        );
        assert_eq!(
            wrapper_value_kind("sudo -g "),
            Some(WrapperValueKind::Group)
        );
        assert_eq!(
            wrapper_value_kind("ls | sudo -n -u "),
            Some(WrapperValueKind::User)
        );
        // The wrapped command's own -u is not sudo's.
        assert_eq!(wrapper_value_kind("sudo git -u "), None);
        assert_eq!(wrapper_value_kind("sudo -u root "), None);
        assert_eq!(wrapper_value_kind("chown "), None);

        let mut state = ShellState::new(false);
        clear_cache();
        let buffer = "sudo -u ro";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "root"));
    }

    #[test]
    fn systemctl_parsers_label_units_and_skip_templates() {
        let units = "ssh.service loaded active running OpenBSD Secure Shell server\n\
            getty@.service loaded inactive dead Getty template\n\
            cron.service loaded active running Regular background program processing daemon\n";
        let results = parse_systemctl_units(units, "");
        let texts: Vec<&str> = results.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, vec!["ssh.service", "cron.service"]);
        assert_eq!(
            results[0].description.as_deref(),
            Some("active — OpenBSD Secure Shell server")
        );
        assert_eq!(parse_systemctl_units(units, "cron").len(), 1);

        let files = "ssh.service enabled enabled\n\
            getty@.service static -\n\
            apport.service disabled disabled\n";
        let results = parse_systemctl_unit_files(files, "");
        let texts: Vec<&str> = results.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, vec!["ssh.service", "apport.service"]);
        assert_eq!(results[0].description.as_deref(), Some("enabled"));
    }

    #[test]
    #[ignore = "requires systemd"]
    fn systemctl_probe_lists_live_units() {
        let results = complete_systemctl_units("", false, false);
        assert!(!results.is_empty());
        let results = complete_systemctl_units("", false, true);
        assert!(!results.is_empty());
    }

    #[test]
    fn user_and_group_completion_orders_human_accounts_first() {
        let passwd = "root:x:0:0:root:/root:/bin/bash\n\
            daemon:x:1:1:daemon:/usr/sbin:/usr/sbin/nologin\n\
            alice:x:1000:1000:Alice:/home/alice:/bin/bash\n\
            nobody:x:65534:65534:nobody:/nonexistent:/usr/sbin/nologin\n";
        let results = parse_passwd_users(passwd, "");
        let texts: Vec<&str> = results.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, vec!["alice", "root", "daemon", "nobody"]);
        assert_eq!(results[0].description.as_deref(), Some("uid 1000"));

        let group = "root:x:0:\n\
            adm:x:4:ubuntu\n\
            alice:x:1000:\n";
        let results = parse_group_entries(group, "a");
        let texts: Vec<&str> = results.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, vec!["alice", "adm"]);

        let mut state = ShellState::new(false);
        clear_cache();
        let buffer = "chown ro";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "root"));

        clear_cache();
        let buffer = "chown root:";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions
            .iter()
            .any(|item| item.text.starts_with("root:")));
    }

    #[test]
    fn trap_completes_signal_and_condition_names() {
        let mut state = ShellState::new(false);
        clear_cache();
        let buffer = "trap 'echo bye' EX";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert_eq!(completions.len(), 1);
        assert_eq!(completions[0].text, "EXIT");
    }

    #[test]
    fn subcommand_typos_fall_back_to_fuzzy_matches() {
        let mut state = ShellState::new(false);
        clear_cache();
        let buffer = "git chk";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "checkout"));

        // Prefix matches keep their curated order and exclude fuzzy noise.
        clear_cache();
        let buffer = "git ch";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        let texts: Vec<&str> = completions.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, vec!["checkout", "cherry-pick"]);
    }

    #[test]
    fn rank_prefix_then_fuzzy_keeps_prefix_tier_order() {
        let items = vec![
            Completion::new("push".to_string(), CompletionKind::Subcommand),
            Completion::new("pull".to_string(), CompletionKind::Subcommand),
            Completion::new("pop".to_string(), CompletionKind::Subcommand),
        ];
        let ranked = rank_prefix_then_fuzzy(items.clone(), "pu");
        let texts: Vec<&str> = ranked.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, vec!["push", "pull"]);

        let ranked = rank_prefix_then_fuzzy(items, "pp");
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].text, "pop");
    }

    #[test]
    fn path_completion_falls_back_to_case_insensitive_matches() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join("Documents")).unwrap();
        fs::write(tmp.path().join("readme"), "").unwrap();
        fs::write(tmp.path().join("README"), "").unwrap();

        let state = ShellState::new(false);
        let prefix = format!("{}/doc", tmp.path().display());
        let results = complete_path(&prefix, &state);
        assert_eq!(results.len(), 1);
        assert!(results[0].text.ends_with("Documents/"));

        // An exact-case match wins outright; the other casing stays hidden.
        let prefix = format!("{}/read", tmp.path().display());
        let results = complete_path(&prefix, &state);
        assert_eq!(results.len(), 1);
        assert!(results[0].text.ends_with("/readme"));
    }

    #[test]
    fn interactive_first_word_completes_local_documents() {
        let file = tempfile::Builder::new()
            .prefix("jsh-desktop-completion-")
            .suffix(" notes.txt")
            .tempfile_in(".")
            .unwrap();
        let name = file.path().file_name().unwrap().to_str().unwrap();
        let prefix = &name[..name.len() - " notes.txt".len()];
        let mut state = ShellState::new(true);
        clear_cache();
        let (_, results) = complete(prefix, prefix.len(), &mut state);
        assert!(results.iter().any(|item| {
            item.kind == CompletionKind::File && unescape_shell_word(&item.text) == name
        }));
        // A wrapper asking for command names must not offer local documents.
        let buffer = format!("command {prefix}");
        let (_, results) = complete(&buffer, buffer.len(), &mut state);
        assert!(!results.iter().any(|item| item.kind == CompletionKind::File));
    }

    #[test]
    fn finalized_lists_deduplicate_by_text_keeping_the_first_source() {
        let completions = vec![
            Completion::new("grep".to_string(), CompletionKind::Command).with_desc("filter lines"),
            Completion::new("grep".to_string(), CompletionKind::Command).with_desc("from PATH"),
            Completion::new("sort".to_string(), CompletionKind::Command),
        ];
        let finalized = finalize_completions(completions);
        assert_eq!(finalized.len(), 2);
        assert_eq!(finalized[0].description.as_deref(), Some("filter lines"));
    }

    #[test]
    fn ssh_hosts_fall_back_to_fuzzy_when_no_prefix_matches() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join(".ssh")).unwrap();
        fs::write(
            tmp.path().join(".ssh/config"),
            "Host prod-server\nHost dev-box\n",
        )
        .unwrap();

        let hosts = complete_ssh_hosts("prd", false, tmp.path());
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].text, "prod-server");
    }

    #[test]
    fn parsed_sources_fall_back_to_fuzzy_matches_too() {
        let mut state = ShellState::new(false);
        state.globals.insert(
            "JSH_COMPLETE_ME".to_string(),
            crate::variables::Variable::exported("value".to_string()),
        );
        state
            .aliases
            .insert("gst".to_string(), "git status".to_string());

        // `export JCM` has no prefix match; the subsequence finds the name.
        clear_cache();
        let buffer = "export JCM";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions
            .iter()
            .any(|item| item.text == "JSH_COMPLETE_ME"));

        clear_cache();
        let buffer = "unalias gt";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "gst"));

        // Exact prefixes still exclude fuzzy noise.
        clear_cache();
        let buffer = "export JSH_C";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions
            .iter()
            .all(|item| item.text.starts_with("JSH_C")));
    }

    #[test]
    fn probes_run_once_per_command_line_including_their_failures() {
        clear_cache();
        let mut runs = 0;
        for _ in 0..3 {
            let value = probe_text_once("test:source", || {
                runs += 1;
                Some("one\ntwo".to_string())
            });
            assert_eq!(value.as_deref(), Some("one\ntwo"));
        }
        assert_eq!(runs, 1, "a growing prefix must not re-fork the probe");

        // A probe that finds nothing is remembered too: a stopped daemon
        // costs one timeout per command line, not one per keystroke.
        let mut misses = 0;
        for _ in 0..3 {
            let value = probe_text_once("test:absent", || {
                misses += 1;
                None
            });
            assert!(value.is_none());
        }
        assert_eq!(misses, 1);

        // The next command line probes afresh.
        clear_cache();
        let value = probe_text_once("test:source", || Some("three".to_string()));
        assert_eq!(value.as_deref(), Some("three"));
    }

    #[test]
    fn probe_cache_preserves_bytes_that_are_not_utf8() {
        clear_cache();
        let raw = vec![0x66, 0x6f, 0xff, 0x00, 0x6f];
        let cached = probe_once("test:bytes", || Some(raw.clone()));
        assert_eq!(cached.as_deref(), Some(raw.as_slice()));
        // Git's -z status output is parsed as bytes; a lossy round trip
        // through String would rewrite a path this shell must keep exact.
        let again = probe_once("test:bytes", || panic!("must not re-probe"));
        assert_eq!(again.as_deref(), Some(raw.as_slice()));
    }

    #[test]
    fn redirection_targets_are_plain_files_whatever_the_command_is() {
        assert!(is_redirect_target("echo hi >"));
        assert!(is_redirect_target("echo hi >> "));
        assert!(is_redirect_target("wc -l <"));
        assert!(is_redirect_target("cmd 2> "));
        // A descriptor duplication takes a number, not a file.
        assert!(!is_redirect_target("cmd 2>&"));
        // Ordinary argument positions, and operators inside quotes.
        assert!(!is_redirect_target("git add "));
        assert!(!is_redirect_target("echo '>' "));
        assert!(!is_redirect_target("echo \\> "));
        assert!(!is_redirect_target("echo hi > out.txt "));

        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join("logs")).unwrap();
        fs::write(tmp.path().join("notes.txt"), "").unwrap();
        let mut state = ShellState::new(false);

        // `cd` normally offers directories only, and `git add` dirty files;
        // after a redirection both must offer the plain file too.
        for command in ["cd", "git add", "echo hi"] {
            clear_cache();
            let buffer = format!("{command} > {}/", tmp.path().display());
            let (_, completions) = complete(&buffer, buffer.len(), &mut state);
            let texts: Vec<&str> = completions.iter().map(|c| c.text.as_str()).collect();
            assert!(
                texts.iter().any(|t| t.ends_with("notes.txt")),
                "{command}: {texts:?}"
            );
        }
    }

    #[test]
    fn completing_inside_quotes_keeps_the_quoting_style() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("my file.txt"), "").unwrap();
        fs::create_dir(tmp.path().join("my dir")).unwrap();

        assert_eq!(open_quote_context("\"my fi"), Some(('"', "my fi")));
        assert_eq!(open_quote_context("'my fi"), Some(('\'', "my fi")));
        // Already-closed quotes are ordinary words again.
        assert_eq!(open_quote_context("\"done\""), None);
        assert_eq!(open_quote_context("plain"), None);

        let mut state = ShellState::new(false);
        clear_cache();
        let buffer = format!("cat \"{}/my fi", tmp.path().display());
        let (_, completions) = complete(&buffer, buffer.len(), &mut state);
        let file = completions
            .iter()
            .find(|c| c.text.ends_with("my file.txt\""))
            .expect("file candidate keeps its quotes closed");
        assert!(file.text.starts_with('"'));
        assert!(
            !file.text.contains('\\'),
            "no backslash escaping inside quotes"
        );

        clear_cache();
        let buffer = format!("cat \"{}/my d", tmp.path().display());
        let (_, completions) = complete(&buffer, buffer.len(), &mut state);
        let dir = completions
            .iter()
            .find(|c| c.text.ends_with("my dir/"))
            .expect("directory candidate");
        // The path continues, so the quote stays open for the next segment.
        assert_eq!(dir.text.matches('"').count(), 1);
    }

    #[test]
    fn clobber_redirection_keeps_the_active_command_context() {
        assert_eq!(active_command_segment("echo >| file"), "echo >| file");
        assert_eq!(active_command_segment(r"echo \>| cat"), "cat");
        assert_eq!(active_command_segment("echo '>'| cat"), "cat");
        assert!(is_redirect_target("echo >| "));
        assert!(!is_redirect_target(r"echo \>| "));
        assert!(!is_redirect_target("echo '>| "));
    }

    #[test]
    fn jsh_builtins_complete_their_own_arguments() {
        let mut state = ShellState::new(false);

        clear_cache();
        let buffer = "shopt -s globs";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "globstar"));

        clear_cache();
        let buffer = "set -o pipe";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        let option = completions
            .iter()
            .find(|item| item.text == "pipefail")
            .unwrap();
        assert!(option.description.is_none() || !option.description.as_ref().unwrap().is_empty());

        clear_cache();
        let buffer = "set -o err";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        let errexit = completions
            .iter()
            .find(|item| item.text == "errexit")
            .unwrap();
        assert_eq!(errexit.description.as_deref(), Some("same as -e"));

        clear_cache();
        let buffer = "hook add ch";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "chpwd"));
    }

    #[test]
    fn hook_remove_offers_only_registered_hooks() {
        let mut state = ShellState::new(false);
        state.hooks.precmd.push("update_title".to_string());
        state.functions.insert(
            "unrelated_function".to_string(),
            crate::parser::ast::CompoundCommand::BraceGroup {
                body: Vec::new(),
                redirects: Vec::new(),
            },
        );

        clear_cache();
        let buffer = "hook remove precmd ";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        let texts: Vec<&str> = completions.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, vec!["update_title"]);

        // `hook add` names any function, since none is registered yet.
        clear_cache();
        let buffer = "hook add precmd ";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions
            .iter()
            .any(|item| item.text == "unrelated_function"));
    }

    #[test]
    fn commands_that_open_one_kind_of_file_offer_that_kind() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("setup.sh"), "").unwrap();
        fs::write(tmp.path().join("notes.txt"), "").unwrap();
        fs::write(tmp.path().join("app.py"), "").unwrap();
        fs::create_dir(tmp.path().join("scripts")).unwrap();
        let mut state = ShellState::new(false);

        clear_cache();
        let buffer = format!("source {}/", tmp.path().display());
        let (_, completions) = complete(&buffer, buffer.len(), &mut state);
        let names: Vec<&str> = completions.iter().map(|c| c.display.as_str()).collect();
        assert!(names.contains(&"setup.sh"));
        assert!(names.contains(&"scripts/"), "directories lead to the file");
        assert!(!names.contains(&"notes.txt"));
        assert!(!names.contains(&"app.py"));

        clear_cache();
        let buffer = format!("python {}/", tmp.path().display());
        let (_, completions) = complete(&buffer, buffer.len(), &mut state);
        let names: Vec<&str> = completions.iter().map(|c| c.display.as_str()).collect();
        assert!(names.contains(&"app.py"));
        assert!(!names.contains(&"setup.sh"));

        // A directory holding nothing of that kind keeps the whole listing
        // rather than showing an empty menu.
        let plain = tempfile::tempdir().unwrap();
        fs::write(plain.path().join("notes.txt"), "").unwrap();
        clear_cache();
        let buffer = format!("source {}/", plain.path().display());
        let (_, completions) = complete(&buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|c| c.display == "notes.txt"));

        // An unlisted command is untouched, and so are compressors, whose
        // argument is whatever file is being compressed.
        clear_cache();
        let buffer = format!("gzip {}/", tmp.path().display());
        let (_, completions) = complete(&buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|c| c.display == "notes.txt"));
    }

    #[test]
    fn ssh_config_includes_are_followed_and_cycles_terminate() {
        let tmp = tempfile::tempdir().unwrap();
        let ssh = tmp.path().join(".ssh");
        fs::create_dir_all(ssh.join("config.d")).unwrap();
        fs::write(
            ssh.join("config"),
            "Include config.d/*.conf\nInclude ~/.ssh/extra\nHost direct\n",
        )
        .unwrap();
        fs::write(ssh.join("config.d/work.conf"), "Host workbox\n").unwrap();
        fs::write(ssh.join("config.d/home.conf"), "Host homelab\n").unwrap();
        // Not matched by the glob, so never read.
        fs::write(ssh.join("config.d/notes.txt"), "Host ignored\n").unwrap();
        // An include cycle must terminate rather than recurse forever.
        fs::write(ssh.join("extra"), "Host extrabox\nInclude config\n").unwrap();

        let hosts = complete_ssh_hosts("", false, tmp.path());
        let texts: Vec<&str> = hosts.iter().map(|c| c.text.as_str()).collect();
        assert!(texts.contains(&"direct"));
        assert!(texts.contains(&"workbox"));
        assert!(texts.contains(&"homelab"));
        assert!(texts.contains(&"extrabox"));
        assert!(!texts.contains(&"ignored"));
    }

    #[test]
    fn ssh_config_match_blocks_are_not_host_aliases() {
        let (hosts, includes) = parse_ssh_config_directives(
            "Match host bastion\n  ProxyJump none\nHost real\nInclude other/*\n",
        );
        assert_eq!(hosts, vec!["real"]);
        assert_eq!(includes, vec!["other/*"]);
    }

    #[test]
    fn compose_services_come_from_the_project_file_not_the_daemon() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("compose.yaml");
        fs::write(
            &path,
            "services:\n\
             \x20 web:\n\
             \x20   image: nginx:1.27\n\
             \x20 worker:\n\
             \x20   build:\n\
             \x20     context: ./worker\n\
             \x20 plain:\n\
             \x20   command: sleep 1\n\
             volumes:\n\
             \x20 data:\n",
        )
        .unwrap();

        let services = compose_services_from_path(&path, "");
        let texts: Vec<&str> = services.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, vec!["web", "worker", "plain"]);
        assert_eq!(services[0].description.as_deref(), Some("nginx:1.27"));
        assert_eq!(services[1].description.as_deref(), Some("build ./worker"));
        assert_eq!(services[2].description.as_deref(), Some("compose service"));

        assert_eq!(compose_services_from_path(&path, "wo").len(), 1);
        // A file without services, and a file that is not YAML at all.
        let empty = tmp.path().join("empty.yaml");
        fs::write(&empty, "version: '3'\n").unwrap();
        assert!(compose_services_from_path(&empty, "").is_empty());
    }

    #[test]
    fn compose_yaml_preserves_order_tags_and_string_names() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("compose.yaml");
        fs::write(
            &path,
            "x-image: &image nginx:1.27\n\
             services: !services\n\
             \x20 on: !service\n\
             \x20   image: *image\n\
             \x20 off:\n\
             \x20   build: !path ./worker\n\
             \x20 7: {}\n\
             \x20 true: {}\n\
             \x20 '7': {}\n\
             \x20 !service tagged: {}\n",
        )
        .unwrap();
        crate::yaml::from_slice_string_keys_only(&fs::read(&path).unwrap())
            .expect("valid Compose YAML must remain readable");

        let services = compose_services_from_path(&path, "");
        let texts: Vec<&str> = services.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, vec!["on", "off", "7", "tagged"]);
        assert_eq!(services[0].description.as_deref(), Some("nginx:1.27"));
        assert_eq!(services[1].description.as_deref(), Some("build ./worker"));

        fs::write(&path, "services:\n  'true': {}\n").unwrap();
        let services = compose_services_from_path(&path, "");
        assert_eq!(services.len(), 1);
        assert_eq!(services[0].text, "true");

        // The parser currently rejects a bool key and its quoted spelling
        // together as duplicates; unsupported YAML must yield no suggestions.
        fs::write(&path, "services:\n  true: {}\n  'true': {}\n").unwrap();
        assert!(compose_services_from_path(&path, "").is_empty());
    }

    #[test]
    fn kubeconfig_names_come_from_the_file_and_mark_the_current_context() {
        let config = "apiVersion: v1\n\
            current-context: prod\n\
            clusters:\n\
            - name: prod-cluster\n\
            - name: dev-cluster\n\
            users:\n\
            - name: admin\n\
            contexts:\n\
            - name: prod\n\
            \x20 context:\n\
            \x20   cluster: prod-cluster\n\
            \x20   namespace: payments\n\
            - name: dev\n\
            \x20 context:\n\
            \x20   cluster: dev-cluster\n\
            \x20   namespace: default\n";

        let contexts = parse_kubeconfig_names(config, KubeName::Context, "");
        let texts: Vec<&str> = contexts.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, vec!["prod", "dev"]);
        assert_eq!(contexts[0].description.as_deref(), Some("current context"));
        assert_eq!(contexts[1].description.as_deref(), Some("context"));

        let namespaces = parse_kubeconfig_names(config, KubeName::Namespace, "");
        let texts: Vec<&str> = namespaces.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, vec!["payments", "default"]);
        assert_eq!(
            namespaces[0].description.as_deref(),
            Some("default for prod")
        );

        assert_eq!(
            parse_kubeconfig_names(config, KubeName::Cluster, "dev")
                .first()
                .map(|c| c.text.as_str()),
            Some("dev-cluster")
        );
        assert_eq!(parse_kubeconfig_names(config, KubeName::User, "").len(), 1);
        assert!(parse_kubeconfig_names("not: [valid", KubeName::Context, "").is_empty());
    }

    #[test]
    fn kubeconfig_yaml_preserves_tags_string_names_and_namespace_deduplication() {
        let config = "!kube\n\
            current-context: !context on\n\
            contexts:\n\
            - name: !context on\n\
            \x20 context: {namespace: !namespace off}\n\
            - name: later\n\
            \x20 context: {namespace: off}\n\
            - name: 42\n\
            \x20 context: {namespace: 7}\n\
            - name: !!str true\n\
            \x20 context: {namespace: 'null'}\n";

        let contexts = parse_kubeconfig_names(config, KubeName::Context, "");
        let texts: Vec<&str> = contexts.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, vec!["on", "later", "true"]);
        assert_eq!(contexts[0].description.as_deref(), Some("current context"));

        let namespaces = parse_kubeconfig_names(config, KubeName::Namespace, "");
        let texts: Vec<&str> = namespaces.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, vec!["off", "null"]);
        assert_eq!(namespaces[0].description.as_deref(), Some("default for on"));
    }

    #[test]
    fn kubectl_completes_contexts_and_namespaces_from_the_home_kubeconfig() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join(".kube")).unwrap();
        fs::write(
            tmp.path().join(".kube/config"),
            "current-context: prod\n\
             contexts:\n\
             - name: prod\n\
             \x20 context:\n\
             \x20   namespace: payments\n",
        )
        .unwrap();

        let mut state = ShellState::new(false);
        state.home_dir = tmp.path().to_path_buf();

        clear_cache();
        let buffer = "kubectl -n pay";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "payments"));

        clear_cache();
        let buffer = "kubectl config use-context pr";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "prod"));

        // The inline flag form keeps its prefix on the inserted text.
        clear_cache();
        let buffer = "kubectl get pods --context=pr";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "--context=prod"));

        // KUBECONFIG in this shell's own environment wins over ~/.kube.
        let other = tempfile::tempdir().unwrap();
        let elsewhere = other.path().join("other.yaml");
        fs::write(&elsewhere, "contexts:\n- name: staging\n").unwrap();
        state.globals.insert(
            "KUBECONFIG".to_string(),
            crate::variables::Variable::exported(elsewhere.display().to_string()),
        );

        clear_cache();
        let buffer = "kubectx sta";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        let texts: Vec<&str> = completions.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, vec!["staging"]);
    }

    #[test]
    fn tilde_user_and_variable_prefixes_resolve_for_the_scan_only() {
        let mut state = ShellState::new(false);
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join("projects")).unwrap();
        fs::write(tmp.path().join("notes.txt"), "").unwrap();
        state.globals.insert(
            "JSH_BASE".to_string(),
            crate::variables::Variable::exported(tmp.path().display().to_string()),
        );

        // `$VAR/` scans the value but the candidate keeps the variable.
        clear_cache();
        let buffer = "ls $JSH_BASE/pro";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions
            .iter()
            .any(|item| item.text == "$JSH_BASE/projects/"));

        // The braced spelling resolves the same way.
        clear_cache();
        let buffer = "ls ${JSH_BASE}/not";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions
            .iter()
            .any(|item| item.text == "${JSH_BASE}/notes.txt"));

        // A trailing slash is required: `$JSH_BAS` is still a variable name
        // being typed, and completes as one.
        assert_eq!(
            expand_completion_prefix("$JSH_BASE", &state),
            None,
            "a bare variable is not a directory to scan"
        );
        assert_eq!(expand_completion_prefix("$UNSET_VARIABLE/x", &state), None);

        // `~` keeps working, and `~user/` resolves through the user database.
        state.home_dir = tmp.path().to_path_buf();
        assert_eq!(
            expand_completion_prefix("~/pro", &state).as_deref(),
            Some(format!("{}/pro", tmp.path().display()).as_str())
        );
        let root_home = passwd_home_dir("root");
        assert!(root_home.is_some(), "root is in the user database");
        assert_eq!(
            expand_completion_prefix("~root/", &state),
            root_home.map(|home| format!("{}/", home.trim_end_matches('/')))
        );
        assert_eq!(expand_completion_prefix("~nosuchuser/x", &state), None);
    }

    #[test]
    fn tilde_completes_user_names_as_home_directories() {
        let homes = complete_user_homes("roo");
        let root = homes
            .iter()
            .find(|completion| completion.text == "~root/")
            .expect("root completes as a home directory");
        assert_eq!(root.display, "~root");
        assert!(root.is_dir, "accepting it continues into the directory");

        let mut state = ShellState::new(false);
        clear_cache();
        let buffer = "ls ~roo";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "~root/"));
    }

    #[test]
    fn path_lookup_declines_large_and_computed_variables() {
        let mut state = ShellState::new(false);
        state.set_var("JSH_BIG_ROOT", &"/".repeat(MAX_COMPLETION_TEXT_BYTES + 1));
        for prefix in [
            "$JSH_BIG_ROOT/file",
            "${HOME:-other}/file",
            "${array[0]}/file",
        ] {
            assert!(
                expand_completion_prefix(prefix, &state).is_none(),
                "{prefix}"
            );
        }
    }

    #[test]
    fn worktree_listing_pairs_paths_with_what_is_checked_out() {
        let output = "worktree /home/u/proj\n\
            HEAD abc123\n\
            branch refs/heads/master\n\
            \n\
            worktree /home/u/proj-fix\n\
            HEAD def456\n\
            detached\n\
            \n\
            worktree /home/u/other\n\
            HEAD 000\n\
            branch refs/heads/feature\n";
        let results = parse_git_worktrees(output, "");
        let texts: Vec<&str> = results.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(
            texts,
            vec!["/home/u/proj", "/home/u/proj-fix", "/home/u/other"]
        );
        assert_eq!(results[0].description.as_deref(), Some("master"));
        assert_eq!(results[1].description.as_deref(), Some("detached HEAD"));

        assert_eq!(parse_git_worktrees(output, "/home/u/proj-").len(), 1);
    }

    #[test]
    fn deleting_a_branch_never_offers_the_one_checked_out() {
        // Runs in this repository, so the probe has real branches. Whatever
        // the current branch is, it must not be offered for deletion.
        let mut state = ShellState::new(false);
        state.cached_git_branch = crate::prompt::probe_git_context().branch;
        let Some(current) = state.cached_git_branch.clone() else {
            return; // Not in a repository; nothing to assert.
        };

        clear_cache();
        let buffer = "git branch -d ";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(
            completions.iter().all(|item| item.text != current),
            "the checked-out branch cannot be deleted"
        );
        // Tags and remotes are not branches either.
        assert!(completions
            .iter()
            .all(|item| !item.text.contains("origin/")));
    }

    #[test]
    fn git_config_offers_well_known_keys_beside_the_ones_already_set() {
        let mut state = ShellState::new(false);
        clear_cache();
        let buffer = "git config user.";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        let texts: Vec<&str> = completions.iter().map(|c| c.text.as_str()).collect();
        assert!(texts.contains(&"user.email"), "{texts:?}");
        assert!(texts.contains(&"user.name"), "{texts:?}");

        clear_cache();
        let buffer = "git config init.def";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        let key = completions
            .iter()
            .find(|item| item.text == "init.defaultBranch")
            .unwrap();
        assert!(key.description.is_some());
    }

    #[test]
    fn everyday_commands_explain_their_flags() {
        let mut state = ShellState::new(false);

        clear_cache();
        let buffer = "curl -";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        let follow = completions.iter().find(|item| item.text == "-L").unwrap();
        assert_eq!(follow.description.as_deref(), Some("follow redirects"));

        clear_cache();
        let buffer = "tail -f";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert_eq!(
            completions
                .iter()
                .find(|item| item.text == "-f")
                .and_then(|item| item.description.as_deref()),
            Some("follow as it grows")
        );

        // Long options are offered too, and every table entry is a flag.
        clear_cache();
        let buffer = "rsync --del";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "--delete"));
        assert!(completions
            .iter()
            .all(|item| item.kind == CompletionKind::Flag));

        // A command with no table still falls through to whatever else the
        // completer knows, rather than answering nothing.
        clear_cache();
        let buffer = "git -";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(!completions.is_empty());
    }

    #[test]
    fn flag_tables_are_well_formed() {
        for (command, flags) in COMMON_FLAGS {
            assert!(!flags.is_empty(), "{command} has no flags");
            let mut seen = std::collections::HashSet::new();
            for (flag, description) in *flags {
                assert!(seen.insert(*flag), "{command} lists {flag} twice");
                assert!(!description.is_empty(), "{command} {flag} has no help");
                // `ps aux` is the one bare-word idiom people type as a flag.
                assert!(
                    flag.starts_with('-') || (*command == "ps" && *flag == "aux"),
                    "{command} {flag} is not a flag"
                );
            }
        }
    }

    #[test]
    fn spec_generators_resolve_to_builtin_sources_and_never_to_commands() {
        let mut state = ShellState::new(false);
        state.globals.insert(
            "JSH_GENERATOR_VAR".to_string(),
            crate::variables::Variable::exported("x".to_string()),
        );

        // A generator name reaches the same dynamic source the built-in
        // branches use.
        let results = complete_from_generator("environment_variables", "JSH_GENER", &state);
        assert!(results.iter().any(|item| item.text == "JSH_GENERATOR_VAR"));

        let signals = complete_from_generator("signals", "TE", &state);
        assert!(signals.iter().any(|item| item.text == "TERM"));

        // An unknown name yields nothing rather than anything surprising,
        // and a name that looks like a command is just an unknown name.
        assert!(complete_from_generator("not_a_generator", "", &state).is_empty());
        assert!(complete_from_generator("bash -c 'echo pwned'", "", &state).is_empty());
        assert!(complete_from_generator("$(id)", "", &state).is_empty());
    }

    #[test]
    fn generator_names_in_shipped_specs_all_resolve() {
        // A generator in a shipped spec that no longer exists would silently
        // complete nothing; every name must still be one this build knows.
        let state = ShellState::new(false);
        let known = [
            "git_refs",
            "git_branches",
            "git_tags",
            "git_remotes",
            "git_worktrees",
            "git_config_keys",
            "git_modified_files",
            "ssh_hosts",
            "users",
            "groups",
            "processes",
            "signals",
            "docker_containers",
            "docker_running_containers",
            "docker_images",
            "compose_services",
            "systemd_units",
            "systemd_unit_files",
            "kube_contexts",
            "kube_namespaces",
            "npm_scripts",
            "npm_dependencies",
            "make_targets",
            "cargo_bins",
            "cargo_features",
            "cargo_packages",
            "environment_variables",
            "shell_functions",
            "bookmarks",
        ];
        // Each documented name is routed: an unrouted one would fall to the
        // catch-all, which is what `not_a_generator` proves returns nothing.
        for name in known {
            let _ = complete_from_generator(name, "\u{1}unmatchable", &state);
        }

        let registry = crate::completion_spec::SpecRegistry::new();
        let spec = registry.get("git").expect("git spec ships with the shell");
        let generators: Vec<String> = spec
            .subcommands
            .iter()
            .flat_map(|sub| sub.args.iter())
            .filter_map(|arg| match &arg.template {
                crate::completion_spec::ArgTemplate::Generator(name) => Some(name.clone()),
                _ => None,
            })
            .collect();
        assert!(
            !generators.is_empty(),
            "the git spec uses generators for its ref arguments"
        );
        for generator in generators {
            assert!(
                known.contains(&generator.as_str()),
                "{generator} is not a generator this build resolves"
            );
        }
    }

    #[test]
    fn version_managers_offer_what_is_installed_newest_first() {
        let tmp = tempfile::tempdir().unwrap();
        let versions = tmp.path().join(".nvm/versions/node");
        for version in ["v9.1.0", "v20.11.0", "v18.19.1"] {
            fs::create_dir_all(versions.join(version)).unwrap();
        }
        // A stray file among the version directories is not a version.
        fs::write(versions.join("README"), "").unwrap();

        let mut state = ShellState::new(false);
        state.home_dir = tmp.path().to_path_buf();
        // The machine running the tests may have its own nvm; this asserts
        // about the one in the temporary home.
        state.globals.remove("NVM_DIR");

        let results = complete_toolchain_versions("nvm", &state);
        let texts: Vec<&str> = results.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, vec!["v20.11.0", "v18.19.1", "v9.1.0"]);
        assert_eq!(results[0].description.as_deref(), Some("installed node"));

        clear_cache();
        let buffer = "nvm use v18";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "v18.19.1"));

        // NVM_DIR from this shell's environment relocates the search.
        let other = tempfile::tempdir().unwrap();
        fs::create_dir_all(other.path().join("versions/node/v22.0.0")).unwrap();
        state.globals.insert(
            "NVM_DIR".to_string(),
            crate::variables::Variable::exported(other.path().display().to_string()),
        );
        let results = complete_toolchain_versions("nvm", &state);
        let texts: Vec<&str> = results.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, vec!["v22.0.0"]);

        assert_eq!(
            natural_version_order("v20.11.0", "v9.1.0"),
            std::cmp::Ordering::Greater
        );
    }

    #[test]
    fn source_finds_the_virtual_environment_activate_script() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join(".venv/bin")).unwrap();
        fs::write(tmp.path().join(".venv/bin/activate"), "").unwrap();
        fs::write(tmp.path().join(".venv/bin/python"), "").unwrap();

        let mut state = ShellState::new(false);
        state.globals.remove("VIRTUAL_ENV");
        let found = venv_activators_in(tmp.path(), &state);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].text, ".venv/bin/activate");
        assert_eq!(found[0].description.as_deref(), Some("activate .venv"));

        // A directory with no environment offers nothing of its own.
        let bare = tempfile::tempdir().unwrap();
        assert!(venv_activators_in(bare.path(), &state).is_empty());

        // An environment named in this shell's own variables is offered by
        // its full path, wherever it lives.
        let elsewhere = tempfile::tempdir().unwrap();
        fs::create_dir_all(elsewhere.path().join("bin")).unwrap();
        fs::write(elsewhere.path().join("bin/activate"), "").unwrap();
        state.globals.insert(
            "VIRTUAL_ENV".to_string(),
            crate::variables::Variable::exported(elsewhere.path().display().to_string()),
        );
        let found = venv_activators_in(bare.path(), &state);
        assert_eq!(found.len(), 1);
        assert_eq!(
            found[0].description.as_deref(),
            Some("the active environment")
        );
        assert!(found[0].text.ends_with("/bin/activate"));
    }

    #[test]
    fn commands_are_recognised_after_keywords_and_inside_substitutions() {
        let mut state = ShellState::new(false);

        // A command follows `do`, `then` and the rest, not an argument.
        for buffer in [
            "while read line; do ec",
            "if true; then ec",
            "if true; then :; else ec",
            "for f in *; do ec",
            "if ec",
            "! ec",
        ] {
            clear_cache();
            let (_, completions) = complete(buffer, buffer.len(), &mut state);
            assert!(
                completions.iter().any(|item| item.text == "echo"),
                "{buffer}"
            );
        }

        // Backtick substitution starts a command, like `$(` already did.
        clear_cache();
        let buffer = "echo `git pu";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "push"));

        clear_cache();
        let buffer = "echo $(git pu";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "push"));

        // The keyword itself is still a command name while being typed.
        clear_cache();
        let buffer = "whil";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "while"));
    }

    #[test]
    fn completion_uses_the_text_before_the_cursor_not_the_whole_line() {
        let mut state = ShellState::new(false);
        let _cargo = cargo_path(&mut state);
        // The cursor sits after `pu`, with an old argument still to its
        // right: the completion is for the word being edited.
        let buffer = "git pu --force";
        let cursor = "git pu".len();
        clear_cache();
        let (word_start, completions) = complete(buffer, cursor, &mut state);
        assert_eq!(word_start, 4);
        assert!(completions.iter().any(|item| item.text == "push"));

        // A cursor inside an earlier command of a pipeline completes that
        // command, not the one after the pipe.
        let buffer = "car | grep x";
        let cursor = "car".len();
        clear_cache();
        let (word_start, completions) = complete(buffer, cursor, &mut state);
        assert_eq!(word_start, 0);
        assert!(completions.iter().any(|item| item.text == "cargo"));
    }

    #[test]
    fn multi_word_aliases_complete_as_the_command_they_stand_for() {
        let mut state = ShellState::new(false);
        state
            .aliases
            .insert("gs".to_string(), "git status".to_string());
        state
            .aliases
            .insert("gco".to_string(), "git checkout".to_string());
        state
            .aliases
            .insert("dc".to_string(), "docker compose".to_string());

        // `gc --am` is a `git commit` flag position, from the git spec.
        state
            .aliases
            .insert("gc".to_string(), "git commit".to_string());
        clear_cache();
        let buffer = "gc --am";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(
            completions.iter().any(|item| item.text == "--amend"),
            "expected git commit flags"
        );

        // And its arguments: `gco ` reaches ref completion.
        clear_cache();
        let buffer = "gco ";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(
            completions
                .iter()
                .any(|item| item.kind == CompletionKind::Other),
            "expected git checkout refs"
        );

        // `dc ` reaches the compose subcommands, two words in.
        clear_cache();
        let buffer = "dc lo";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "logs"));

        // The expansion is only the head word: an argument already typed
        // still counts, so `gco` reaches ref completion rather than the
        // subcommand list.
        assert_eq!(
            alias_expanded_segment("gco ", &state.aliases),
            "git checkout "
        );
        assert_eq!(
            alias_expanded_segment("sudo gs ", &state.aliases),
            "sudo git status "
        );
    }

    #[test]
    fn alias_expansion_terminates_on_self_reference_and_cycles() {
        let mut aliases = HashMap::new();
        // The idiomatic self-referential alias must expand exactly once.
        aliases.insert("ls".to_string(), "ls --color=auto".to_string());
        assert_eq!(alias_expanded_segment("ls ", &aliases), "ls --color=auto ");

        // A cycle between two aliases must not spin.
        aliases.insert("a".to_string(), "b x".to_string());
        aliases.insert("b".to_string(), "a y".to_string());
        let expanded = alias_expanded_segment("a ", &aliases);
        assert!(expanded.contains('x') || expanded.contains('y'));

        // An unknown head word is left alone.
        assert_eq!(alias_expanded_segment("git st ", &aliases), "git st ");
    }

    #[test]
    fn options_with_a_fixed_set_of_values_offer_them() {
        let mut state = ShellState::new(false);

        // Separate form.
        clear_cache();
        let buffer = "curl -X PO";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        let post = completions.iter().find(|item| item.text == "POST").unwrap();
        assert_eq!(post.description.as_deref(), Some("create or submit"));

        // Inline form keeps the option on the inserted text.
        clear_cache();
        let buffer = "git log --pretty=one";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions
            .iter()
            .any(|item| item.text == "--pretty=oneline"));

        clear_cache();
        let buffer = "find . -type ";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        let texts: Vec<&str> = completions.iter().map(|c| c.text.as_str()).collect();
        assert!(texts.contains(&"d"), "{texts:?}");
        assert!(texts.contains(&"f"), "{texts:?}");

        clear_cache();
        let buffer = "journalctl -p err";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "err"));

        // An option with no fixed set is untouched: `-o` for curl is a file.
        assert!(option_value_choices("curl", "-o").is_none());
        assert!(option_value_choices("unknown", "-X").is_none());
    }

    #[test]
    fn option_value_tables_are_well_formed() {
        // Every documented pair must be reachable and described.
        for (cmd, option) in [
            ("curl", "-X"),
            ("git", "--pretty"),
            ("systemctl", "--state"),
            ("journalctl", "-o"),
            ("kubectl", "-o"),
            ("find", "-type"),
            ("ps", "-o"),
            ("docker", "--restart"),
        ] {
            let values = option_value_choices(cmd, option)
                .unwrap_or_else(|| panic!("{cmd} {option} has no values"));
            let mut seen = std::collections::HashSet::new();
            for (value, description) in values {
                assert!(seen.insert(*value), "{cmd} {option} repeats {value}");
                assert!(
                    !description.is_empty(),
                    "{cmd} {option} {value} has no help"
                );
                assert!(!value.is_empty());
            }
        }
    }

    #[test]
    fn structured_fields_are_read_from_each_format_with_their_types() {
        let json = r#"[{"id": 1, "name": "ada", "score": 9.5, "tags": ["x"], "ok": true}]"#;
        let fields = structured_fields(json, "json").unwrap();
        assert_eq!(
            fields,
            vec![
                ("id".to_string(), "int".to_string()),
                ("name".to_string(), "string".to_string()),
                ("score".to_string(), "float".to_string()),
                ("tags".to_string(), "list".to_string()),
                ("ok".to_string(), "bool".to_string()),
            ]
        );

        // A bare record, not only a list of them.
        let fields = structured_fields(r#"{"host": "a"}"#, "json").unwrap();
        assert_eq!(fields, vec![("host".to_string(), "string".to_string())]);

        // NDJSON is typed from its first line.
        let fields = structured_fields("\n{\"a\": 1}\n{\"b\": 2}\n", "ndjson").unwrap();
        assert_eq!(fields, vec![("a".to_string(), "int".to_string())]);

        // CSV names fields in the header and types them from the first row.
        let fields = structured_fields("name,count,ratio\nada,3,0.5\n", "csv").unwrap();
        assert_eq!(
            fields,
            vec![
                ("name".to_string(), "string".to_string()),
                ("count".to_string(), "int".to_string()),
                ("ratio".to_string(), "float".to_string()),
            ]
        );
        // A header with no data row still names the fields.
        let fields = structured_fields("name,count\n", "csv").unwrap();
        assert_eq!(fields[0], ("name".to_string(), "column".to_string()));

        let fields = structured_fields("host: a\nport: 8080\n", "yaml").unwrap();
        assert_eq!(
            fields,
            vec![
                ("host".to_string(), "string".to_string()),
                ("port".to_string(), "int".to_string()),
            ]
        );

        let fields = structured_fields("name = \"jsh\"\nedition = 2021\n", "toml").unwrap();
        assert!(fields.contains(&("name".to_string(), "string".to_string())));

        // Malformed input and unknown formats yield nothing at all.
        assert!(structured_fields("{not json", "json").is_none());
        assert!(structured_fields("anything", "xlsx").is_none());
    }

    #[test]
    fn structured_csv_fields_read_only_the_first_logical_data_record() {
        let csv = "\"long\nheader\",n\r\n\r\nfirst,1\r\nextra,cell,ignored\r\n";
        let fields = structured_fields(csv, "csv").unwrap();
        assert_eq!(
            fields,
            [
                ("long\nheader".to_owned(), "string".to_owned()),
                ("n".to_owned(), "int".to_owned())
            ]
        );
        assert!(structured_fields("a,a\n1,2\n", "csv").is_none());
    }

    #[test]
    fn structured_yaml_fields_follow_runtime_key_and_tag_conversion() {
        let content = concat!(
            "zeta: !label example\non: off\n42: [1, 2]\ntruth: true\n",
            "limit: .inf\nmissing: null\nwide: 18446744073709551615\n",
        );
        let fields = structured_fields(content, "yaml").unwrap();
        assert_eq!(
            fields,
            vec![
                ("zeta".to_string(), "string".to_string()),
                ("on".to_string(), "string".to_string()),
                ("42".to_string(), "list".to_string()),
                ("truth".to_string(), "bool".to_string()),
                ("limit".to_string(), "float".to_string()),
                ("missing".to_string(), "null".to_string()),
                ("wide".to_string(), "float".to_string()),
            ]
        );
    }

    #[test]
    fn structured_json_field_types_follow_the_signed_integer_range() {
        let content = r#"{"signed":9223372036854775807,"wide":18446744073709551615}"#;
        for format in ["json", "ndjson"] {
            assert_eq!(
                structured_fields(content, format).unwrap(),
                [
                    ("signed".to_owned(), "int".to_owned()),
                    ("wide".to_owned(), "float".to_owned())
                ]
            );
        }
    }

    #[test]
    fn value_builtins_complete_field_names_from_the_pipeline_source() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("orders.json");
        fs::write(
            &path,
            r#"[{"order_id": 7, "customer": "ada", "total": 12.5}]"#,
        )
        .unwrap();
        let mut state = ShellState::new(false);

        clear_cache();
        let buffer = format!("from-json {} | where cust", path.display());
        let (_, completions) = complete(&buffer, buffer.len(), &mut state);
        let field = completions
            .iter()
            .find(|item| item.text == "customer")
            .expect("field from the source file");
        assert_eq!(field.description.as_deref(), Some("string"));

        // Every field-taking builtin sees them, and only its first argument.
        clear_cache();
        let buffer = format!("from-json {} | sort-by tot", path.display());
        let (_, completions) = complete(&buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "total"));

        clear_cache();
        let buffer = format!("from-json {} | where total > cust", path.display());
        let (_, completions) = complete(&buffer, buffer.len(), &mut state);
        assert!(
            !completions.iter().any(|item| item.text == "customer"),
            "only the first argument names a field"
        );

        // A pipeline with no structured source falls through to the usual
        // completions rather than inventing fields.
        clear_cache();
        let buffer = "ps aux | where cust";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(!completions.iter().any(|item| item.text == "customer"));
    }

    #[test]
    fn same_size_path_and_alias_replacements_reach_both_command_caches() {
        let mut state = ShellState::new(false);
        let dir = tempfile::tempdir().unwrap();
        clear_cache();
        let buffer = "jsh_command_swap";
        for (old, new) in [("", "one"), ("one", "two")] {
            if !old.is_empty() {
                state.aliases.remove(&format!("{buffer}_{old}"));
                fs::remove_file(dir.path().join(format!("{buffer}_bin_{old}"))).unwrap();
            }
            fs::write(dir.path().join(format!("{buffer}_bin_{new}")), "").unwrap();
            state.replace_path_for_test(dir.path().to_str().unwrap());
            state
                .aliases
                .insert(format!("{buffer}_{new}"), "echo".into());
            let results = complete(buffer, buffer.len(), &mut state).1;
            assert!(results.iter().any(|c| c.text == format!("{buffer}_{new}")));
            assert!(results
                .iter()
                .any(|c| c.text == format!("{buffer}_bin_{new}")));
            assert!(!results.iter().any(|c| c.text == format!("{buffer}_{old}")));
            assert!(!results
                .iter()
                .any(|c| c.text == format!("{buffer}_bin_{old}")));
        }
        state.aliases.remove(&format!("{buffer}_two"));
        state
            .aliases
            .insert(format!("{buffer}_three"), "echo".into());
        let results = complete(buffer, buffer.len(), &mut state).1;
        assert!(results.iter().any(|c| c.text == format!("{buffer}_three")));
    }

    #[test]
    fn the_command_candidate_cache_notices_new_names() {
        let mut state = ShellState::new(false);
        clear_cache();
        let before = command_candidates(&mut state);
        assert!(!before
            .iter()
            .any(|item| item.text == "jsh_cached_alias_probe"));

        // A name defined without an intervening command still shows up: the
        // generation check, not only `clear_cache`, has to catch it.
        state
            .aliases
            .insert("jsh_cached_alias_probe".to_string(), "echo hi".to_string());
        let after = command_candidates(&mut state);
        assert!(
            after
                .iter()
                .any(|item| item.text == "jsh_cached_alias_probe"),
            "a new alias invalidates the candidate cache"
        );

        // Functions are counted separately, so they invalidate it too.
        state.functions.insert(
            "jsh_cached_fn_probe".to_string(),
            crate::parser::ast::CompoundCommand::BraceGroup {
                body: Vec::new(),
                redirects: Vec::new(),
            },
        );
        let after = command_candidates(&mut state);
        assert!(after.iter().any(|item| item.text == "jsh_cached_fn_probe"));

        // An unchanged shell hands back the very same list, not a rebuild.
        let again = command_candidates(&mut state);
        assert!(std::rc::Rc::ptr_eq(&after, &again));
    }

    #[test]
    fn command_completion_still_ranks_and_deduplicates() {
        let mut state = ShellState::new(false);
        clear_cache();
        let buffer = "ech";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert_eq!(
            completions.first().map(|item| item.text.as_str()),
            Some("echo"),
            "the exact prefix match ranks first"
        );
        let mut seen = std::collections::HashSet::new();
        for completion in &completions {
            assert!(
                seen.insert(completion.text.clone()),
                "{} appears twice",
                completion.text
            );
        }
        assert!(completions.len() <= 50, "the list stays bounded");
    }

    #[test]
    fn context_only_commands_are_offered_only_for_multi_stage_pipelines() {
        let mut state = ShellState::new(false);
        state.replace_path_for_test("");

        clear_cache();
        let (_, bare) = complete("l", 1, &mut state);
        assert!(
            !bare.iter().any(|item| item.text == "ls"),
            "bare completion must not promise the pipeline-only ls route"
        );

        let line = "l | where name == x";
        let (_, pipeline) = complete(line, 1, &mut state);
        assert!(
            pipeline.iter().any(|item| item.text == "ls"),
            "the first stage of a value pipeline may use structured ls"
        );

        let line = "echo x | l";
        let (_, pipeline) = complete(line, line.len(), &mut state);
        assert!(pipeline.iter().any(|item| item.text == "ls"));

        let (_, bare_again) = complete("l", 1, &mut state);
        assert!(
            !bare_again.iter().any(|item| item.text == "ls"),
            "pipeline candidates must not leak through the completion cache"
        );
    }

    #[test]
    fn accepted_candidates_lead_without_changing_the_list() {
        let items = |texts: &[&str]| -> Vec<Completion> {
            texts
                .iter()
                .map(|text| Completion::new((*text).to_string(), CompletionKind::Other))
                .collect()
        };

        // With nothing recorded the order is exactly the source's order.
        let original = items(&["alpha", "beta", "gamma"]);
        let ranked = promote_accepted(original.clone(), "jsh-test-unused-command");
        assert_eq!(
            ranked.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(),
            vec!["alpha", "beta", "gamma"]
        );

        // A single candidate is never reordered, and neither is a command
        // name position (the caller passes an empty command for that).
        assert_eq!(promote_accepted(items(&["only"]), "git").len(), 1);
        assert_eq!(
            promote_accepted(items(&["a", "b"]), "")
                .iter()
                .map(|c| c.text.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "b"]
        );
    }

    #[test]
    fn the_command_being_completed_is_identified_for_recording() {
        let mut state = ShellState::new(false);
        state
            .aliases
            .insert("gco".to_string(), "git checkout".to_string());

        // Argument positions name their command, alias expanded.
        let buffer = "git checkout ma";
        assert_eq!(
            command_at(buffer, buffer.len(), &state).as_deref(),
            Some("git")
        );
        let buffer = "gco ma";
        assert_eq!(
            command_at(buffer, buffer.len(), &state).as_deref(),
            Some("git")
        );
        let buffer = "ls | grep fo";
        assert_eq!(
            command_at(buffer, buffer.len(), &state).as_deref(),
            Some("grep")
        );
        let buffer = "sudo systemctl restart ng";
        assert_eq!(
            command_at(buffer, buffer.len(), &state).as_deref(),
            Some("systemctl")
        );

        // A command position has no command to attribute the choice to.
        assert_eq!(command_at("gi", 2, &state), None);
        assert_eq!(command_at("ls | gr", 7, &state), None);
    }

    #[test]
    fn test_operators_modes_and_man_sections_complete() {
        let mut state = ShellState::new(false);

        clear_cache();
        let buffer = "[[ -z";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        let empty = completions.iter().find(|item| item.text == "-z").unwrap();
        assert_eq!(empty.description.as_deref(), Some("the string is empty"));

        clear_cache();
        let buffer = "if [ -d";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "-d"));

        clear_cache();
        let buffer = "test -n";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "-ne"));

        clear_cache();
        let buffer = "chmod 7";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        let mode = completions.iter().find(|item| item.text == "755").unwrap();
        assert!(mode.description.as_deref().unwrap().contains("rwxr-xr-x"));

        clear_cache();
        let buffer = "man 3";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert_eq!(
            completions
                .iter()
                .find(|item| item.text == "3")
                .and_then(|item| item.description.as_deref()),
            Some("library functions")
        );

        // `man ls` is still a command name, not a section.
        clear_cache();
        let buffer = "man ec";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "echo"));
    }

    #[test]
    fn complete_actions_reach_this_shells_own_sources() {
        let mut state = ShellState::new(false);
        state
            .aliases
            .insert("jsh_action_alias".to_string(), "echo".to_string());

        let alias = action_candidates("alias", "jsh_action", &mut state);
        assert!(alias.iter().any(|item| item.text == "jsh_action_alias"));

        let builtins = action_candidates("builtin", "expo", &mut state);
        assert!(builtins.iter().any(|item| item.text == "export"));

        let keywords = action_candidates("keyword", "wh", &mut state);
        assert!(keywords.iter().any(|item| item.text == "while"));

        let users = action_candidates("user", "roo", &mut state);
        assert!(users.iter().any(|item| item.text == "root"));

        let signals = action_candidates("signal", "SIGT", &mut state);
        assert!(signals.iter().any(|item| item.text == "SIGTERM"));

        // An action naming something this shell will not do yields nothing
        // rather than something wrong.
        assert!(action_candidates("helptopic", "", &mut state).is_empty());
        assert!(action_candidates("binding", "", &mut state).is_empty());
    }

    #[test]
    fn builtin_actions_follow_enable_and_leave_double_brackets_to_keywords() {
        let mut state = ShellState::new(false);
        let has = |state: &mut ShellState, action: &str, name: &str| {
            action_candidates(action, name, state)
                .iter()
                .any(|item| item.text == name)
        };
        assert!(has(&mut state, "builtin", "["));
        assert!(!has(&mut state, "builtin", "[["));
        assert!(has(&mut state, "keyword", "[["));
        assert!(has(&mut state, "enabled", "reverse"));
        let args = ["-n".into(), "reverse".into()];
        assert_eq!(crate::builtins::run_builtin("enable", &args, &mut state), 0);
        assert!(has(&mut state, "builtin", "reverse"));
        assert!(has(&mut state, "disabled", "reverse"));
        assert!(!has(&mut state, "enabled", "reverse"));
    }

    #[test]
    fn a_registered_action_spec_answers_the_completion() {
        let mut state = ShellState::new(false);
        state.completion_specs.insert(
            "jshtestcmd".to_string(),
            crate::environment::CompletionSpec {
                command: "jshtestcmd".to_string(),
                word_list: None,
                function: None,
                directory: false,
                file: false,
                actions: vec!["user".to_string()],
                glob_pattern: None,
                filter_pattern: None,
                prefix: None,
                suffix: None,
            },
        );

        clear_cache();
        let buffer = "jshtestcmd roo";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "root"));
        assert_eq!(last_source(), Some("programmable completion"));
        complete(buffer, buffer.len(), &mut state);
        assert_eq!(last_source(), Some("cache"));
    }

    #[test]
    fn completion_functions_see_the_whole_command_line() {
        // `-F` functions read COMP_WORDS to decide what is being completed;
        // giving them only the typed prefix made every one of them think it
        // was completing a command name.
        let mut state = ShellState::new(false);
        let body = crate::parser::parse(
            "COMPREPLY=( \"words:${#COMP_WORDS[@]}\" \"cword:$COMP_CWORD\" \"prev:$3\" )",
        )
        .expect("test completion function parses");
        state.functions.insert(
            "_jsh_probe".to_string(),
            crate::parser::ast::CompoundCommand::BraceGroup {
                body,
                redirects: Vec::new(),
            },
        );
        state.completion_specs.insert(
            "deploy".to_string(),
            crate::environment::CompletionSpec {
                command: "deploy".to_string(),
                word_list: None,
                function: Some("_jsh_probe".to_string()),
                directory: false,
                file: false,
                actions: Vec::new(),
                glob_pattern: None,
                filter_pattern: None,
                prefix: None,
                suffix: None,
            },
        );

        clear_cache();
        let buffer = "deploy staging ";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        let texts: Vec<&str> = completions.iter().map(|c| c.text.as_str()).collect();
        // "deploy", "staging" and the empty word being completed.
        assert!(texts.contains(&"words:3"), "{texts:?}");
        assert!(texts.contains(&"cword:2"), "{texts:?}");
        // $3 is the word before the one being completed.
        assert!(texts.contains(&"prev:staging"), "{texts:?}");
    }

    #[test]
    fn typed_function_parameters_complete_by_their_declared_type() {
        use crate::signature::{RuntimeParam, RuntimeSignature, Type};
        let mut state = ShellState::new(false);
        state.user_signatures.insert(
            "deploy".to_string(),
            RuntimeSignature {
                name: "deploy".to_string(),
                params: vec![
                    RuntimeParam {
                        name: "manifest".to_string(),
                        kind: Type::Path,
                        optional: false,
                        rest: false,
                    },
                    RuntimeParam {
                        name: "dry_run".to_string(),
                        kind: Type::Bool,
                        optional: true,
                        rest: false,
                    },
                    RuntimeParam {
                        name: "note".to_string(),
                        kind: Type::String,
                        optional: true,
                        rest: false,
                    },
                ],
                desc: "deploy a manifest".to_string(),
            },
        );

        // The first parameter is a path.
        clear_cache();
        let buffer = "deploy src/comp";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions
            .iter()
            .any(|item| item.text.starts_with("src/completer")));

        // The second is a bool, and says which parameter it is filling.
        clear_cache();
        let buffer = "deploy manifest.yaml tr";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        let value = completions.iter().find(|item| item.text == "true").unwrap();
        assert_eq!(value.description.as_deref(), Some("dry_run"));

        // A string parameter could be anything, so the ordinary completions
        // take over rather than a list being invented.
        clear_cache();
        let buffer = "deploy manifest.yaml true src/comp";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions
            .iter()
            .all(|item| item.text != "true" && item.text != "false"));
    }

    #[test]
    fn declared_types_map_to_candidates_or_to_nothing() {
        use crate::signature::Type;
        let state = ShellState::new(false);

        let bools = complete_by_type(&Type::Bool, "flag", "", &state);
        assert_eq!(bools.len(), 2);

        // A union offers each member: a nullable path still completes paths.
        const NULLABLE_PATH: &[Type] = &[Type::Path, Type::Null];
        let union = complete_by_type(&Type::Union(NULLABLE_PATH), "target", "", &state);
        assert!(union.iter().any(|item| item.text == "null"));
        assert!(union
            .iter()
            .any(|item| item.is_dir || !item.text.is_empty()));

        // Types with no closed set of values invent nothing.
        for kind in [Type::String, Type::Int, Type::Any, Type::Record] {
            assert!(
                complete_by_type(&kind, "value", "", &state).is_empty(),
                "{kind:?} must not invent candidates"
            );
        }
    }

    #[test]
    fn cd_offers_the_destinations_that_are_not_paths() {
        let mut state = ShellState::new(false);
        state.dir_stack.push("/home/user/stack".into());
        state.globals.insert(
            "OLDPWD".into(),
            crate::variables::Variable::exported("/home/user/elsewhere"),
        );

        clear_cache();
        let buffer = "cd -";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        let back = completions.iter().find(|item| item.text == "-").unwrap();
        assert!(back
            .description
            .as_deref()
            .unwrap()
            .contains("/home/user/elsewhere"));

        // `..` completes upward, each level saying where it lands.
        clear_cache();
        let buffer = "cd ..";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "../"));
        assert!(completions.iter().any(|item| item.text == "../../"));
        let up = completions.iter().find(|item| item.text == "../").unwrap();
        assert!(up.description.is_some(), "says which directory that is");

        // With no previous directory there is nothing to go back to.
        state.globals.remove("OLDPWD");
        clear_cache();
        let (_, completions) = complete("cd -", 4, &mut state);
        assert!(completions.iter().all(|item| item.text != "-"));
    }

    #[test]
    fn match_positions_explain_why_a_candidate_matched() {
        // A prefix match underlines its prefix.
        assert_eq!(match_positions("checkout", "che"), vec![0, 1, 2]);
        // A subsequence underlines exactly the characters that matched:
        // c-h-e-c-k, so the k of `chk` is the fifth character.
        assert_eq!(match_positions("checkout", "chk"), vec![0, 1, 4]);
        // Case folds, and the offsets still index the original text.
        assert_eq!(match_positions("Documents", "doc"), vec![0, 1, 2]);

        // No match at all yields nothing rather than a partial run.
        assert!(match_positions("checkout", "xyz").is_empty());
        assert!(match_positions("checkout", "cx").is_empty());
        assert!(match_positions("anything", "").is_empty());

        // Offsets remain valid byte boundaries for multi-byte text.
        let text = "日本語file";
        for offset in match_positions(text, "語f") {
            assert!(text.is_char_boundary(offset));
        }
        assert_eq!(match_positions(text, "語f").len(), 2);
    }

    /// A deterministic stand-in for randomness: tests must not depend on a
    /// seed that changes between runs, and a failure must be reproducible.
    fn pseudo_random_sequence(seed: u64, count: usize) -> Vec<u64> {
        let mut state = seed | 1;
        (0..count)
            .map(|_| {
                // xorshift64: small, deterministic, good enough to shuffle.
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state
            })
            .collect()
    }

    #[test]
    fn completion_survives_arbitrary_buffers_at_every_cursor() {
        // Every slice in the completer is a byte offset into the buffer, and
        // several are computed rather than found. This walks a corpus of
        // awkward lines at every character boundary — the operation the
        // editor performs on each keystroke — and asserts only that nothing
        // panics and that the returned offset is usable.
        let pieces = [
            "git checkout ",
            "日本語 ",
            "echo \"unclosed ",
            "cat 'quoted arg' ",
            "ls | grep -e ",
            "$HOME/",
            "${VAR}/x ",
            "~root/",
            "a=1 b=2 sudo -u ",
            "cmd > out.txt 2>&1 ",
            "for f in *; do ",
            "$(git rev-parse ",
            "`whoami` ",
            "\\ escaped ",
            "emoji🎉 ",
            "--flag=value ",
            "trailing\\",
            "\"",
            "'",
            "|",
        ];
        let mut state = ShellState::new(false);

        for seed in pseudo_random_sequence(0x5eed_1234, 25) {
            // Build a line from three pieces chosen by the sequence.
            let buffer: String = (0..3)
                .map(|index| pieces[((seed >> (index * 8)) as usize) % pieces.len()])
                .collect();

            for cursor in 0..=buffer.len() {
                if !buffer.is_char_boundary(cursor) {
                    continue;
                }
                clear_cache();
                let (word_start, completions) = complete(&buffer, cursor, &mut state);

                assert!(
                    word_start <= cursor,
                    "word start {word_start} past cursor {cursor} in {buffer:?}"
                );
                assert!(
                    buffer.is_char_boundary(word_start),
                    "word start {word_start} splits a character in {buffer:?}"
                );
                // The editor replaces buffer[word_start..cursor] with the
                // candidate text, so that range must be a valid slice.
                let _ = &buffer[word_start..cursor];
                for completion in &completions {
                    assert!(
                        crate::terminal_text::is_safe_inline(&completion.text),
                        "unsafe candidate {:?} from {buffer:?}",
                        completion.text
                    );
                }
            }
        }
    }

    #[test]
    fn suggestion_and_helper_functions_survive_the_same_corpus() {
        // The parsing helpers are reached with the same arbitrary text, and
        // several index by byte offset.
        let inputs = [
            "",
            " ",
            "\\",
            "\"",
            "'",
            "$",
            "${",
            "~",
            "日本語",
            "a=",
            "=b",
            "|||",
            ">>",
            "2>&",
            "$()",
            "``",
            "cd ..",
            "-",
            "--",
            "  spaced  out  ",
        ];
        let mut aliases = HashMap::new();
        aliases.insert("x".to_string(), "y z".to_string());
        aliases.insert("y".to_string(), "x".to_string());

        for input in inputs {
            let _ = extract_word_at(input);
            let _ = active_command_segment(input);
            let _ = active_command_segment_start(input);
            let _ = first_command(input);
            let _ = is_redirect_target(input);
            let _ = open_quote_context(input);
            let _ = assignment_value_start(input);
            let _ = alias_expanded_segment(input, &aliases);
            let _ = unescape_shell_word(input);
            let _ = escape_shell_word(input);
            let _ = split_command_segments(input);
            let _ = quote_aware_words(input);
            let _ = wrapper_value_kind(input);
            for pattern in ["", "a", "日", "\\"] {
                let _ = fuzzy_match_score(input, pattern);
                for offset in match_positions(input, pattern) {
                    assert!(input.is_char_boundary(offset));
                }
            }
        }
    }

    #[test]
    fn redirecting_a_descriptor_offers_descriptors_not_files() {
        let mut state = ShellState::new(false);

        clear_cache();
        let buffer = "make 2>&";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        let texts: Vec<&str> = completions.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, vec!["1", "2", "0", "-"]);
        assert_eq!(
            completions[0].description.as_deref(),
            Some("standard output")
        );

        clear_cache();
        let buffer = "make 2>&1";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert_eq!(
            completions
                .iter()
                .map(|c| c.text.as_str())
                .collect::<Vec<_>>(),
            vec!["1"]
        );

        // A plain redirection still means a file.
        clear_cache();
        let buffer = "make > src/comp";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions
            .iter()
            .any(|item| item.text.starts_with("src/completer")));
    }

    #[test]
    fn input_descriptors_keep_the_command_and_do_not_pollute_command_name_results() {
        let mut state = ShellState::new(false);
        clear_cache();
        let line = "echo 雪 && make 0<&";
        assert_eq!(active_command_segment(line), "make 0<&");
        let (_, descriptors) = complete(line, line.len(), &mut state);
        assert_eq!(
            descriptors
                .iter()
                .map(|c| c.text.as_str())
                .collect::<Vec<_>>(),
            ["1", "2", "0", "-"]
        );
        let (_, commands) = complete("", 0, &mut state);
        assert!(commands
            .iter()
            .any(|c| matches!(c.kind, CompletionKind::Builtin | CompletionKind::Command)));
        for line in [r"echo \>&", r"echo \<&"] {
            assert_eq!(active_command_segment(line), "");
            let (_, commands) = complete(line, line.len(), &mut state);
            assert!(commands
                .iter()
                .any(|c| matches!(c.kind, CompletionKind::Builtin | CompletionKind::Command)));
        }
        assert_eq!(
            active_command_segment("start; echo $(cat <&2 | cat) &>log"),
            "echo $(cat <&2 | cat) &>log"
        );
        assert_eq!(
            active_command_segment("start; echo $(cat <&2 | sed "),
            "sed "
        );
        assert_eq!(active_command_segment("start; echo $(cat <&2"), "cat <&2");
        clear_cache();
    }

    #[test]
    fn editor_history_matches_submission_even_after_a_peer_appends_to_disk() {
        clear_cache();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history");
        let mut active = History::new_for_test(10, path.clone());
        active.add("jsh-test-tool jsh-arg-local");
        let mut peer = History::new_for_test(10, path);
        peer.add("jsh-test-tool jsh-arg-peer");
        FILE_HISTORY.with(|cell| *cell.borrow_mut() = Some(peer));
        let mut state = ShellState::new(false);
        let (_, file_results) = complete("!!", 2, &mut state);
        assert_eq!(
            file_results[0].description.as_deref(),
            Some("jsh-test-tool jsh-arg-peer")
        );
        for trigger in ["!!", "!^", "!$"] {
            let (_, results) =
                complete_with_history(trigger, trigger.len(), &mut state, Some(&active));
            let expected = active.expand(trigger).unwrap();
            assert_eq!(results[0].text, trigger);
            assert!(results[0]
                .description
                .as_deref()
                .unwrap()
                .ends_with(&expected));
        }
        clear_cache();
        let buffer = "jsh-test-tool jsh-arg-";
        let (_, results) = complete_with_history(buffer, buffer.len(), &mut state, Some(&active));
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].text, "jsh-arg-local");
        FILE_HISTORY.with(|cell| assert!(cell.borrow().is_none()));
        clear_cache();
    }

    #[test]
    fn history_expansion_designators_show_what_they_reach() {
        let dir = tempfile::tempdir().unwrap();
        let mut history = History::new_for_test(10, dir.path().join("history"));
        history.add("git commit -m fix");
        history.add("cargo test --lib completer");

        let all = complete_history_expansion("", &history);
        let texts: Vec<&str> = all.iter().map(|c| c.text.as_str()).collect();
        assert!(texts.contains(&"!!"));
        assert!(texts.contains(&"!$"));
        assert_eq!(
            all.iter()
                .find(|c| c.text == "!!")
                .unwrap()
                .description
                .as_deref(),
            Some("cargo test --lib completer")
        );
        assert!(all
            .iter()
            .find(|c| c.text == "!$")
            .unwrap()
            .description
            .as_deref()
            .unwrap()
            .contains("completer"));

        // A prefix reaches the most recent command that started with it.
        let git = complete_history_expansion("git", &history);
        assert_eq!(git.len(), 1);
        assert_eq!(git[0].text, "!git");
        assert_eq!(git[0].description.as_deref(), Some("git commit -m fix"));

        assert!(complete_history_expansion("nothingmatches", &history).is_empty());
    }

    #[test]
    fn git_aliases_are_subcommands_this_repository_defines() {
        let output = "alias.co checkout\n\
            alias.st status -sb\n\
            alias.lg log --oneline --graph\n\
            not-an-alias value\n";
        let aliases = parse_git_aliases(output, "");
        let texts: Vec<&str> = aliases.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, vec!["co", "st", "lg"]);
        assert_eq!(aliases[0].description.as_deref(), Some("checkout"));
        assert_eq!(aliases[1].description.as_deref(), Some("status -sb"));

        assert_eq!(parse_git_aliases(output, "l").len(), 1);
        assert!(parse_git_aliases("", "").is_empty());
    }

    #[test]
    fn a_double_dash_ends_the_options() {
        let mut state = ShellState::new(false);

        // Before `--`, a leading dash means a flag.
        clear_cache();
        let buffer = "ls -l";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(completions.iter().any(|item| item.text == "-l"));

        // After it, the same word is an operand: a file that happens to
        // start with a dash, not an option.
        clear_cache();
        let buffer = "ls -- -l";
        let (_, completions) = complete(buffer, buffer.len(), &mut state);
        assert!(
            completions
                .iter()
                .all(|item| item.kind != CompletionKind::Flag),
            "no flags after --"
        );
    }

    #[test]
    fn the_answering_source_is_recorded_for_diagnosis() {
        let mut state = ShellState::new(false);

        for (buffer, expected) in [
            ("git che", "command argument"),
            ("echo $HO", "variable"),
            ("ec", "command name"),
            ("make 2>&", "redirect descriptor"),
            ("echo hi > fi", "redirect target"),
            ("sudo -u ro", "wrapper option value"),
            ("cd sr", "cd destination"),
        ] {
            clear_cache();
            let _ = complete(buffer, buffer.len(), &mut state);
            assert_eq!(
                last_source(),
                Some(expected),
                "{buffer:?} was answered by the wrong source"
            );
        }

        // A second identical Tab within one command line is answered from
        // the cache, and says so rather than naming a source that did not
        // run — which is exactly what one needs to know when a stale answer
        // is the thing being diagnosed.
        clear_cache();
        let buffer = "git che";
        let _ = complete(buffer, buffer.len(), &mut state);
        assert_eq!(last_source(), Some("command argument"));
        let _ = complete(buffer, buffer.len(), &mut state);
        assert_eq!(last_source(), Some("cache"));
    }

    #[test]
    fn z_completes_frecent_directories_by_substring() {
        let entries = vec![
            ("/home/user/projects/jsh".to_string(), 9.0),
            ("/var/log".to_string(), 3.0),
        ];
        let completions = z_entry_completions(&entries, "jsh");
        assert_eq!(completions.len(), 1);
        assert_eq!(completions[0].text, "/home/user/projects/jsh");

        assert_eq!(z_entry_completions(&entries, "").len(), 2);
        assert!(z_entry_completions(&entries, "nothing").is_empty());
    }
}
