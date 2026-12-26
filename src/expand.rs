/// Variable, tilde, glob, command substitution, arithmetic, array, and process
/// substitution expansion.
use crate::environment::{is_valid_identifier, AbortKind, ShellState};
use crate::parser::ast::{InterpPart, PathSeg, ProcessSubKind, Word, WordPart};
use crate::parser::lexer::matching_subscript_end;
use crate::value::Value;
use crate::variables::{IndexedArray, VarAttrs, VarValue};

mod byte_args;
pub(crate) use byte_args::{expand_argv, ByteArgs, EMPTY_BYTE_ARGS};
mod param;
pub(crate) use param::nocasematch;

use param::ParamResult;
use std::borrow::Cow;

/// Expand a Word (`Vec<WordPart>`) into a list of strings.
/// Word splitting and globbing may produce multiple strings from one Word.
pub fn expand_word(word: &Word, state: &mut ShellState) -> Vec<String> {
    let mut out = Vec::new();
    expand_word_into(word, state, &mut out);
    out
}

/// The indexed values of a standalone quoted array expansion. Both normal
/// argument expansion and read-only consumers must resolve the same namerefs.
pub(crate) fn quoted_indexed_array<'a>(
    body: &str,
    state: &'a ShellState,
) -> Option<&'a IndexedArray> {
    let name = body
        .strip_suffix("[@]")
        .filter(|n| is_valid_identifier(n))?;
    match &state.resolved_variable(name)?.value {
        VarValue::Indexed(array) => Some(array),
        _ => None,
    }
}

fn expand_word_into(word: &Word, state: &mut ShellState, out: &mut Vec<String>) {
    // A protected scalar is already one argument, including when empty.
    // A standalone quoted @ list also has known argument boundaries.
    match word.as_slice() {
        [WordPart::Literal(text)] if !state.shell_opts.extglob || !text.contains('(') => {
            if !text.is_empty() {
                out.push(text.clone());
            }
            return;
        }
        [WordPart::SingleQuoted(text)] => {
            out.push(text.clone());
            return;
        }
        [WordPart::Escaped(ch)] => {
            out.push(ch.to_string());
            return;
        }
        [WordPart::DoubleQuoted(parts)]
            if parts.iter().all(|part| match part {
                WordPart::Literal(_)
                | WordPart::SingleQuoted(_)
                | WordPart::Escaped(_)
                | WordPart::Glob(_) => true,
                WordPart::Variable(name) => param::is_simple_parameter(name),
                _ => false,
            }) =>
        {
            out.push(expand_word_to_string(parts, state));
            return;
        }
        [WordPart::DoubleQuoted(parts)] => {
            // Quoted elements keep empty strings and literal glob characters.
            // Skip the per-byte masks and the additional list of subscripts.
            // Prefixes, suffixes and parameter operators still use FieldBuilder.
            if let [WordPart::Variable(body)] = parts.as_slice() {
                if body == "@" {
                    out.extend_from_slice(&state.positional_params);
                    return;
                }
                if let Some(array) = quoted_indexed_array(body, state) {
                    out.extend(array.string_values().map(str::to_owned));
                    return;
                }
            }
        }
        [WordPart::Variable(name)] if param::is_simple_parameter(name) => {
            let Some(value) = simple_value(name, state) else {
                return unbound_parameter(name, state);
            };
            if value.is_empty() {
                return;
            }
            let ifs = state.get_var("IFS").unwrap_or(" \t\n");
            let split = !ifs.is_empty() && value.contains(|c| ifs.contains(c));
            if !split && !may_glob(&value, state) {
                out.push(value.into_owned());
            } else {
                // Reuse the evaluated value even for dynamic variables.
                let mut builder = FieldBuilder::default();
                builder.push(&value, true, true, false);
                glob_fields(split_fields(builder, state), state, out);
            }
            return;
        }
        _ => {}
    }

    // Check for brace expansion/range that produces multiple words.
    //
    // Brace expansion runs before pathname expansion, and each alternative keeps
    // the quoting it was written with: `{*,zz}` globs while `{'*',zz}` does not.
    // Splicing an alternative's *parts* back into the word preserves that;
    // substituting its expanded text would flatten `'*'` and `*` to the same
    // thing. Ranges are generated text, so they become plain literals.
    for (i, part) in word.iter().enumerate() {
        let alternatives: Option<Vec<Word>> = match part {
            WordPart::BraceExpansion(items) => Some(items.clone()),
            WordPart::BraceRange { start, end, step } => Some(
                expand_brace_range(start, end, step.as_deref())
                    .into_iter()
                    .map(|item| vec![WordPart::Literal(item)])
                    .collect(),
            ),
            _ => None,
        };
        if let Some(alternatives) = alternatives {
            for alternative in &alternatives {
                let mut new_word: Word = Vec::new();
                for (j, p) in word.iter().enumerate() {
                    if j == i {
                        new_word.extend(alternative.iter().cloned());
                    } else {
                        new_word.push(p.clone());
                    }
                }
                expand_word_into(&new_word, state, out);
                if state.expansion_error.is_some() {
                    break;
                }
            }
            return;
        }
    }

    // Expand the parts into fields, tracking per byte which bytes came from
    // unquoted expansions (candidates for IFS word splitting) and which may
    // act as glob metacharacters; `"$@"`-style lists already separate fields.
    let mut builder = FieldBuilder::default();
    builder.push_parts(word, state, FieldContext::Unquoted);
    if state.expansion_error.is_some() {
        return;
    }

    // Globbing applies per resulting field, after word splitting.
    glob_fields(split_fields(builder, state), state, out);
}

fn split_fields(builder: FieldBuilder, state: &ShellState) -> Vec<Field> {
    let mut fields = Vec::new();
    let contains_at = builder.contains_at;
    let ifs = state.get_var("IFS").unwrap_or(" \t\n");
    for pending in builder.finish() {
        ifs_split(pending, contains_at, ifs, &mut fields);
    }

    fields
}

/// Preview words whose argv is determined by stored scalars, quoting and IFS.
/// Decline computed parameters and filesystem-dependent expansion.
pub(crate) fn preview_word(word: &Word, state: &ShellState) -> Option<Vec<String>> {
    fn push_parts(
        builder: &mut FieldBuilder,
        parts: &[WordPart],
        state: &ShellState,
        context: FieldContext,
    ) -> Option<()> {
        let quoted = context == FieldContext::Quoted;
        for part in parts {
            match part {
                WordPart::Literal(text) => builder.push_literal(text, state, context),
                WordPart::SingleQuoted(text) => builder.push(text, false, false, true),
                WordPart::Escaped(ch) => {
                    builder.push(ch.encode_utf8(&mut [0; 4]), false, false, true)
                }
                WordPart::Glob(pattern) => builder.push(pattern, !quoted, false, true),
                WordPart::DoubleQuoted(parts) => {
                    if parts.is_empty() {
                        builder.push("", false, false, true);
                    } else {
                        push_parts(builder, parts, state, FieldContext::Quoted)?;
                    }
                }
                WordPart::Variable(name) => {
                    if !is_valid_identifier(name)
                        || state.is_dynamic_var(name)
                        || state.call_stack.dynamic_var(name).is_some()
                        || state.let_vars.contains_key(name)
                    {
                        return None;
                    }
                    let variable = state.find_variable(name)?;
                    let VarValue::Scalar(value) = &variable.value else {
                        return None;
                    };
                    if variable.attrs.contains(VarAttrs::NAMEREF) {
                        return None;
                    }
                    builder.push(value, !quoted, !quoted, quoted);
                }
                _ => return None,
            }
        }
        Some(())
    }

    let mut builder = FieldBuilder::default();
    push_parts(&mut builder, word, state, FieldContext::Unquoted)?;
    let fields = split_fields(builder, state);
    if !state.shell_opts.noglob
        && fields.iter().any(|field| {
            field_contains_glob(field)
                || (state.shell_opts.extglob && extglob_file_start(field).is_some())
        })
    {
        return None;
    }
    Some(fields.into_iter().map(|field| field.text).collect())
}

/// One field of an expanded word, carrying per-byte glob eligibility alongside
/// its text.
///
/// Quoting **cannot** be recovered from expanded text: the parser has already
/// consumed the quote characters, so any `'` or `"` still present arrived as
/// *data*. Re-deriving it by scanning (which this module used to do) was wrong
/// in both directions — `echo '*'` globbed, and a filename containing an
/// apostrophe silently disabled globbing for its whole field.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Field {
    text: String,
    /// `globbable[i]` is true when byte `i` of `text` may act as a glob
    /// metacharacter. Always the same length as `text`.
    globbable: Vec<bool>,
}

impl Field {
    fn new() -> Self {
        Self::default()
    }

    /// Append `text`, marking every one of its bytes with the same eligibility.
    fn push_str(&mut self, text: &str, globbable: bool) {
        self.text.push_str(text);
        self.globbable.resize(self.text.len(), globbable);
    }

    /// Append one character, marking each of its UTF-8 bytes.
    fn push_char(&mut self, c: char, globbable: bool) {
        self.text.push(c);
        self.globbable.resize(self.text.len(), globbable);
    }

    fn is_empty(&self) -> bool {
        self.text.is_empty()
    }
}

/// Split only at IFS characters from unquoted expansions. IFS whitespace
/// runs delimit one field. Each other IFS delimiter, together with adjacent
/// IFS whitespace, can also produce an empty field.
fn ifs_split(pending: PendingField, contains_at: bool, ifs: &str, fields: &mut Vec<Field>) {
    let PendingField {
        field: input,
        splittable: mask,
        quoted_empty,
    } = pending;
    let s = input.text.as_str();
    if s.is_empty() {
        if !quoted_empty.is_empty() {
            fields.push(input);
        }
        return;
    }
    if ifs.is_empty() || !mask.contains(&true) {
        fields.push(input);
        return;
    }
    let is_ws =
        |c: Option<char>| c.is_some_and(|c| matches!(c, ' ' | '\t' | '\n') && ifs.contains(c));
    let is_ifs = |c: char| ifs.contains(c);

    // Treat an explicit quoted empty as a zero-width field character. Its
    // position matters when it follows a splittable IFS delimiter.
    let mut chars = Vec::new();
    let mut quote_offsets = quoted_empty.iter().copied().peekable();
    for (offset, c) in s.char_indices() {
        if quote_offsets.next_if_eq(&offset).is_some() {
            chars.push((offset, None));
        }
        chars.push((offset, Some(c)));
    }
    chars.extend(quote_offsets.map(|offset| (offset, None)));
    let n = chars.len();
    let split_at = |i: usize| -> bool {
        let bp = chars[i].0;
        mask.get(bp).copied().unwrap_or(false) && chars[i].1.is_some_and(is_ifs)
    };

    let mut field = Field::new();
    let mut field_pending = false;
    let mut i = 0;

    // With an @ expansion Bash treats initial IFS whitespace followed
    // by a non-space IFS character as one leading delimiter. A scalar
    // instead trims just the whitespace, leaving an empty first field.
    while i < n && split_at(i) && is_ws(chars[i].1) {
        i += 1;
    }
    if contains_at && i > 0 && i < n && split_at(i) {
        i += 1;
        while i < n && split_at(i) && is_ws(chars[i].1) {
            i += 1;
        }
    }

    while i < n {
        if split_at(i) {
            let c = chars[i].1;
            if is_ws(c) {
                // Consume the whitespace run, then optionally one non-ws
                // delimiter plus its trailing whitespace.
                let mut j = i;
                while j < n && split_at(j) && is_ws(chars[j].1) {
                    j += 1;
                }
                let mut took_nonws = false;
                if j < n && split_at(j) && !is_ws(chars[j].1) {
                    j += 1;
                    took_nonws = true;
                    while j < n && split_at(j) && is_ws(chars[j].1) {
                        j += 1;
                    }
                }
                if j < n || took_nonws {
                    fields.push(std::mem::take(&mut field));
                    field_pending = false;
                }
                // else: trailing whitespace — ignore.
                i = j;
            } else {
                // Non-whitespace IFS delimiter.
                fields.push(std::mem::take(&mut field));
                field_pending = false;
                i += 1;
                while i < n && split_at(i) && is_ws(chars[i].1) {
                    i += 1;
                }
            }
        } else {
            let (byte_pos, c) = chars[i];
            if let Some(c) = c {
                let globbable = input.globbable.get(byte_pos).copied().unwrap_or(false);
                field.push_char(c, globbable);
            }
            field_pending = true;
            i += 1;
        }
    }

    if field_pending || !field.is_empty() {
        fields.push(field);
    }
}

fn may_glob(text: &str, state: &ShellState) -> bool {
    !state.shell_opts.noglob
        && (text.contains(['*', '?', '[']) || (state.shell_opts.extglob && text.contains('(')))
}

/// Apply glob expansion to every field of a split word, in order.
fn glob_fields(fields: Vec<Field>, state: &mut ShellState, out: &mut Vec<String>) {
    for field in fields {
        if may_glob(&field.text, state) {
            out.extend(glob_field(&field, state));
        } else {
            out.push(field.text);
        }
    }
}

/// Turn a field into a glob pattern, neutralising every metacharacter that
/// quoting protected so the matcher sees it as literal text.
///
/// Escaping is delegated to the `glob` crate so it always agrees with the
/// matcher that consumes the result (it wraps a metacharacter in a one-element
/// character class: `*` → `[*]`).
fn glob_pattern_for(text: &str, globbable: &[bool], globstar: bool) -> Option<String> {
    if !text
        .char_indices()
        .any(|(i, c)| matches!(c, '*' | '?' | '[') && globbable[i])
    {
        return None;
    }
    let mut pattern = String::with_capacity(text.len());
    let mut offset = 0;
    let mut has_glob = false;
    for (index, component) in text.split('/').enumerate() {
        if index != 0 {
            pattern.push('/');
        }
        let active = &globbable[offset..offset + component.len()];
        offset += component.len() + 1;
        // Bound the search so runs of unmatched `[` only scan the component
        // once. A completed class consumes its internal opening brackets.
        let last_close = component
            .as_bytes()
            .iter()
            .enumerate()
            .rposition(|(i, &b)| b == b']' && active[i]);
        let mut class = None;
        for (i, c) in component.char_indices() {
            if !active[i] {
                pattern.push_str(&glob::Pattern::escape(&c.to_string()));
                continue;
            }
            if let Some((open, _)) = class.filter(|&(_, end)| i <= end) {
                // Bash accepts either negator at the start of a bracket
                // class. The pathname matcher recognizes only `!`.
                pattern.push(if i == open + 1 && c == '^' { '!' } else { c });
            } else if c == '[' {
                class = last_close
                    .and_then(|last| glob_class_end(component, active, i, last))
                    .map(|end| (i, end));
                if class.is_some() {
                    has_glob = true;
                    pattern.push(c);
                } else {
                    // A missing `]` leaves the opener literal. Bash still
                    // searches for a literal degenerate class such as `[]`.
                    has_glob |= last_close.is_some_and(|end| end > i);
                    pattern.push_str("[[]");
                }
            } else {
                has_glob |= matches!(c, '*' | '?');
                pattern.push(c);
            }
        }
    }
    has_glob.then(|| normalize_glob_stars(pattern, globstar))
}

fn glob_class_end(component: &str, active: &[bool], open: usize, last: usize) -> Option<usize> {
    let mut first = open + 1;
    if active.get(first) == Some(&true) && matches!(component.as_bytes()[first], b'!' | b'^') {
        first += 1;
    }
    // A closing bracket in the first member position is itself a member.
    let after_first = first + component[first..].chars().next()?.len_utf8();
    if after_first > last {
        return None;
    }
    (after_first..=last).find(|&i| component.as_bytes()[i] == b']' && active[i])
}

/// Adjacent stars form one wildcard unless they are the recursive `**`
/// component. The glob crate rejects other runs, so normalize them before
/// passing it the pattern. Quoted stars have already become bracket members.
fn normalize_glob_stars(pattern: String, globstar: bool) -> String {
    if !pattern.contains("**") {
        return pattern;
    }
    let mut normalized = String::with_capacity(pattern.len());
    let mut rest = pattern.as_str();
    while let Some(offset) = rest.find(['[', '*']) {
        normalized.push_str(&rest[..offset]);
        rest = &rest[offset..];
        if let Some(members) = rest.strip_prefix('[') {
            let members = members.strip_prefix('!').unwrap_or(members);
            // The first member can be a literal `]`, as in the crate's
            // escape for a quoted closing bracket.
            let Some((close, _)) = members.char_indices().skip(1).find(|(_, c)| *c == ']') else {
                return pattern;
            };
            let end = rest.len() - members.len() + close + 1;
            normalized.push_str(&rest[..end]);
            rest = &rest[end..];
        } else {
            let count = rest.bytes().take_while(|&byte| byte == b'*').count();
            rest = &rest[count..];
            let recursive = globstar
                && count == 2
                && (normalized.is_empty() || normalized.ends_with('/'))
                && (rest.is_empty() || rest.starts_with('/'));
            normalized.push_str(if recursive { "**" } else { "*" });
        }
    }
    normalized.push_str(rest);
    normalized
}

fn without_current_dir_prefix(mut path: &str) -> &str {
    while let Some(rest) = path.strip_prefix("./") {
        path = rest.trim_start_matches('/');
    }
    path
}

fn glob_path_components(path: &str) -> impl Iterator<Item = &str> + Clone {
    without_current_dir_prefix(path)
        .split('/')
        .filter(|component| !component.is_empty())
}

/// The filesystem walker may traverse hidden directories. Apply the shell's
/// leading-dot rule to every matched path component before returning it.
struct GlobDotFilter<'a> {
    components: Vec<&'a str>,
    recursive_patterns: Option<Vec<glob::Pattern>>,
    dotglob: bool,
    globskipdots: bool,
}

impl<'a> GlobDotFilter<'a> {
    fn new(pattern: &'a str, state: &ShellState) -> Self {
        let components: Vec<_> = glob_path_components(pattern).collect();
        let recursive_patterns = if components.contains(&"**") {
            components
                .iter()
                .map(|part| glob::Pattern::new(part))
                .collect::<Result<_, _>>()
                .ok()
        } else {
            None
        };
        Self {
            components,
            recursive_patterns,
            dotglob: state.shell_opts.dotglob,
            globskipdots: state
                .shell_opts
                .shopt_opts
                .get("globskipdots")
                .copied()
                .unwrap_or(true),
        }
    }

    fn allows_component(&self, pattern: &str, name: &str) -> bool {
        match name {
            "." | ".." => pattern == name || (!self.globskipdots && pattern.starts_with('.')),
            _ => self.dotglob || !name.starts_with('.') || pattern.starts_with('.'),
        }
    }

    fn allows(&self, path: &str, options: glob::MatchOptions) -> bool {
        let mut names = glob_path_components(path);
        let Some(patterns) = &self.recursive_patterns else {
            // A synthetic match for `.` can disappear from the filesystem
            // walker's returned path. Require a name for every component.
            return self.components.iter().all(|part| {
                names
                    .next()
                    .is_some_and(|name| self.allows_component(part, name))
            }) && names.next().is_none();
        };

        if !names.clone().any(|part| part.starts_with('.'))
            && !self.components.iter().any(|part| part.starts_with('.'))
        {
            return true;
        }
        let names: Vec<_> = names.collect();

        // A `**` can consume several path components. Track which prefixes
        // still match after each pattern component, without backtracking.
        let mut matches = vec![false; names.len() + 1];
        matches[0] = true;
        for (part, pattern) in self.components.iter().zip(patterns) {
            if *part == "**" {
                for (i, name) in names.iter().enumerate() {
                    matches[i + 1] |= matches[i] && self.allows_component(part, name);
                }
            } else {
                for (i, name) in names.iter().enumerate().rev() {
                    matches[i + 1] = matches[i]
                        && self.allows_component(part, name)
                        && pattern.matches_with(name, options);
                }
                matches[0] = false;
            }
        }
        matches[names.len()]
    }
}

enum PathnameComponentKind {
    Literal,
    Wildcard(glob::Pattern),
    Extended(crate::glob_match::CompiledPattern),
    Recursive,
}

struct PathnamePrefixComponent<'a> {
    text: &'a str,
    separator: &'a str,
    kind: PathnameComponentKind,
}

enum GlobstarOrigin {
    KeepSeparator,
    WildcardPrefix,
    CollapsedGlobstar,
}

fn pathname_entries(path: &str) -> impl Iterator<Item = std::fs::DirEntry> {
    std::fs::read_dir(if path.is_empty() { "." } else { path })
        .into_iter()
        .flatten()
        .flatten()
}

fn pathname_component_kind(
    text: &str,
    globbable: &[bool],
    extended: bool,
    state: &ShellState,
) -> Option<PathnameComponentKind> {
    Some(
        if state.shell_opts.globstar && text == "**" && globbable == [true, true] {
            PathnameComponentKind::Recursive
        } else if extended || has_named_class(text, globbable) {
            PathnameComponentKind::Extended(shell_pattern_for(text, globbable, state))
        } else if let Some(pattern) = glob_pattern_for(text, globbable, state.shell_opts.globstar) {
            PathnameComponentKind::Wildcard(glob::Pattern::new(&pattern).ok()?)
        } else {
            PathnameComponentKind::Literal
        },
    )
}

fn matched_path_names<'a>(
    prefix: &str,
    kind: &'a PathnameComponentKind,
    dot_filter: &'a GlobDotFilter<'_>,
    options: glob::MatchOptions,
    directories_only: bool,
) -> impl Iterator<Item = String> + 'a {
    pathname_entries(prefix)
        .filter(move |entry| !directories_only || entry.path().is_dir())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .chain([".", ".."].into_iter().map(str::to_owned))
        .filter(move |name| match kind {
            PathnameComponentKind::Wildcard(pattern) => {
                dot_filter.allows_component(pattern.as_str(), name)
                    && pattern.matches_with(name, options)
            }
            PathnameComponentKind::Extended(pattern) => {
                let special = matches!(name.as_str(), "." | "..");
                (!special || !dot_filter.globskipdots)
                    && pattern
                        .matches_filename(&pattern.prepare(name), !special && dot_filter.dotglob)
            }
            _ => false,
        })
}

/// Resolve the directory components before the final pathname component. Literal and
/// wildcard components may select a symlink as a root. Recursive components
/// only walk real directories.
fn pathname_prefixes(
    field: &Field,
    written: &str,
    state: &ShellState,
    options: glob::MatchOptions,
    terminal_globstar: bool,
) -> Option<(Vec<String>, GlobstarOrigin)> {
    let start = written.bytes().take_while(|&byte| byte == b'/').count();
    let mut offset = start;
    let mut components: Vec<PathnamePrefixComponent<'_>> = Vec::new();
    while offset < written.len() {
        let (end, extended) = if state.shell_opts.extglob {
            extglob_component_end(field, offset)
        } else {
            (offset + written[offset..].find('/')?, false)
        };
        if end >= written.len() {
            // An open extended group can own the slash that looks like the
            // separator before the last `**`.
            return None;
        }
        let separator_len = written[end..]
            .bytes()
            .take_while(|&byte| byte == b'/')
            .count();
        let text = &written[offset..end];
        let kind = pathname_component_kind(text, &field.globbable[offset..end], extended, state)?;
        if matches!(&kind, PathnameComponentKind::Recursive)
            && components.last().is_some_and(|part| {
                matches!(&part.kind, PathnameComponentKind::Recursive) && part.separator == "/"
            })
        {
            components.pop();
        }
        components.push(PathnamePrefixComponent {
            text,
            separator: &written[end..end + separator_len],
            kind,
        });
        offset = end + separator_len;
    }
    let origin = if terminal_globstar
        && components.last().is_some_and(|part| {
            matches!(&part.kind, PathnameComponentKind::Recursive) && part.separator == "/"
        }) {
        components.pop();
        if components.last().is_some_and(|part| {
            matches!(&part.kind, PathnameComponentKind::Extended(_)) && part.separator.len() > 1
        }) {
            GlobstarOrigin::KeepSeparator
        } else {
            GlobstarOrigin::CollapsedGlobstar
        }
    } else if components
        .iter()
        .any(|part| !matches!(&part.kind, PathnameComponentKind::Literal))
    {
        GlobstarOrigin::WildcardPrefix
    } else {
        GlobstarOrigin::KeepSeparator
    };

    let dot_filter = GlobDotFilter::new("", state);
    let first_pattern = components
        .iter()
        .position(|part| !matches!(&part.kind, PathnameComponentKind::Literal));
    let mut pending = vec![(0, written[..start].to_owned())];
    let mut roots = Vec::new();
    while let Some((index, prefix)) = pending.pop() {
        let Some(component) = components.get(index) else {
            roots.push(prefix);
            continue;
        };
        let separator = if matches!(&component.kind, PathnameComponentKind::Extended(_))
            || (!terminal_globstar && first_pattern.is_some_and(|first| index >= first))
        {
            "/"
        } else {
            component.separator
        };
        match &component.kind {
            PathnameComponentKind::Literal => {
                let path = format!("{prefix}{}{separator}", component.text);
                if std::path::Path::new(&path).is_dir() {
                    pending.push((index + 1, path));
                }
            }
            PathnameComponentKind::Wildcard(_) | PathnameComponentKind::Extended(_) => {
                for name in matched_path_names(&prefix, &component.kind, &dot_filter, options, true)
                {
                    pending.push((index + 1, format!("{prefix}{name}{separator}")));
                }
            }
            PathnameComponentKind::Recursive => {
                for name in pathname_entries(&prefix)
                    .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                    .filter_map(|entry| entry.file_name().into_string().ok())
                    .filter(|name| dot_filter.allows_component("**", name))
                {
                    pending.push((index, format!("{prefix}{name}/")));
                }
                pending.push((index + 1, prefix));
            }
        }
    }
    Some((roots, origin))
}

fn terminal_globstar_paths(
    field: &Field,
    state: &ShellState,
    options: glob::MatchOptions,
) -> Option<Vec<String>> {
    if !state.shell_opts.globstar {
        return None;
    }
    let trimmed = field.text.trim_end_matches('/');
    let written = trimmed.strip_suffix("**")?;
    if (!written.is_empty() && !written.ends_with('/'))
        || field.globbable[written.len()..trimmed.len()] != [true, true]
    {
        return None;
    }
    let directories_only = trimmed.len() != field.text.len();
    let (mut pending, origin) = pathname_prefixes(field, written, state, options, true)?;
    let mut paths = Vec::new();
    for root in &mut pending {
        if root.is_empty() {
            continue;
        }
        let display = match origin {
            GlobstarOrigin::CollapsedGlobstar if !directories_only => root
                .strip_suffix('/')
                .filter(|bare| !bare.is_empty())
                .unwrap_or(root.as_str()),
            GlobstarOrigin::WildcardPrefix if !directories_only && !written.ends_with("//") => {
                let bare = root.trim_end_matches('/');
                if bare.is_empty() {
                    root.as_str()
                } else {
                    bare
                }
            }
            _ => root.as_str(),
        };
        paths.push(display.to_owned());
        if matches!(origin, GlobstarOrigin::CollapsedGlobstar) && display.ends_with('/') {
            let len = display.len();
            root.truncate(len);
        }
    }
    // Separate prefix matches can overlap. Their walks must each
    // contribute results, even when the same pathname occurs twice.
    while let Some(parent) = pending.pop() {
        for entry in pathname_entries(&parent) {
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if !state.shell_opts.dotglob && name.starts_with('.') {
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = format!("{parent}{name}");
            if kind.is_dir() {
                pending.push(format!("{path}/"));
            }
            if !directories_only {
                paths.push(path);
            } else if kind.is_dir() || (kind.is_symlink() && entry.path().is_dir()) {
                paths.push(format!("{path}/"));
            }
        }
    }
    Some(paths)
}

/// Apply glob/extglob expansion to a single already-split field.
fn glob_field(field: &Field, state: &mut ShellState) -> Vec<String> {
    let expanded = field.text.as_str();
    let options = glob::MatchOptions {
        case_sensitive: !state.shell_opts.nocaseglob,
        ..glob::MatchOptions::new()
    };
    let terminal = terminal_globstar_paths(field, state, options);
    if terminal.is_none() {
        let extended = state
            .shell_opts
            .extglob
            .then(|| extglob_file_start(field))
            .flatten();
        let file_start = extended.or_else(|| {
            has_named_class(expanded, &field.globbable).then(|| {
                expanded
                    .trim_end_matches('/')
                    .rfind('/')
                    .map_or(0, |i| i + 1)
            })
        });
        if let Some(file_start) = file_start {
            let matches = shell_glob_paths(field, file_start, state, options).unwrap_or_default();
            return finish_pathname_matches(matches, state, expanded);
        }
    }

    if field_contains_glob(field) {
        let matches = terminal.map(Ok).unwrap_or_else(|| {
            let Some(pattern) =
                glob_pattern_for(expanded, &field.globbable, state.shell_opts.globstar)
            else {
                return Ok(vec![expanded.to_owned()]);
            };
            // glob_with can normalize or miss leading `./` components. Traverse
            // from the current directory, then restore the explicit prefix.
            let traversal = without_current_dir_prefix(&pattern);
            let prefix = &pattern[..pattern.len() - traversal.len()];
            glob::glob_with(traversal, options).map(|paths| {
                let dot_filter = GlobDotFilter::new(traversal, state);
                paths
                    .filter_map(|p| p.ok())
                    .filter_map(|p| {
                        let path = p.to_string_lossy();
                        if !dot_filter.allows(&path, options) {
                            None
                        } else if prefix.is_empty() && !matches!(path.as_ref(), "./." | "./..") {
                            Some(path.into_owned())
                        } else {
                            Some(format!("{prefix}{}", without_current_dir_prefix(&path)))
                        }
                    })
                    .collect()
            })
        });
        match matches {
            Ok(results) => finish_pathname_matches(results, state, expanded),
            Err(_) if state.shell_opts.failglob => {
                state.expansion_error = Some(format!("no match: {}", expanded));
                vec![]
            }
            Err(_) => vec![expanded.to_string()],
        }
    } else {
        vec![expanded.to_string()]
    }
}

fn finish_pathname_matches(
    mut matches: Vec<String>,
    state: &mut ShellState,
    written: &str,
) -> Vec<String> {
    if !matches.is_empty() {
        matches.sort();
        matches
    } else if state.shell_opts.failglob {
        state.expansion_error = Some(format!("no match: {written}"));
        vec![]
    } else if state.shell_opts.nullglob {
        vec![]
    } else {
        vec![written.to_string()]
    }
}

/// Does bash reject this `${...}` body outright as a bad substitution? An array
/// subscript that is never closed (`${a[}`, `${a[0}`) or is empty (`${a[]}`) is
/// a fatal error with status 1, not a silently empty expansion — and the
/// unclosed forms are exactly the ones that used to panic the process.
fn subscript_is_malformed(body: &str) -> bool {
    let b = body.as_bytes();
    // `#` (length) and `!` (indirection/keys) are prefixes, not part of the
    // name; the subscript behind them is validated the same way.
    let mut i = match b.first() {
        Some(b'#') | Some(b'!') => 1,
        _ => 0,
    };
    // Only a plain name can carry a subscript. Anything else — `$1`, `$@`, or a
    // pattern operator such as `${v#[a-z]}` — is none of this check's business.
    if !matches!(b.get(i), Some(b'_') | Some(b'A'..=b'Z') | Some(b'a'..=b'z')) {
        return false;
    }
    while i < b.len() && (b[i] == b'_' || b[i].is_ascii_alphanumeric()) {
        i += 1;
    }
    if b.get(i) != Some(&b'[') {
        return false;
    }
    matches!(matching_subscript_end(&body[i..]), None | Some(1))
}

/// First character of IFS (used to join "$*"). Default is a space; an empty IFS
/// joins with no separator.
fn ifs_first(state: &ShellState) -> String {
    match state.get_var("IFS") {
        Some(s) => s.chars().next().map(|c| c.to_string()).unwrap_or_default(),
        None => " ".to_string(),
    }
}

/// A field of a word under construction.
#[derive(Debug, Default)]
struct PendingField {
    field: Field,
    /// `splittable[i]` is true when byte `i` came from an unquoted expansion
    /// and so is subject to IFS word splitting.
    splittable: Vec<bool>,
    /// Byte offsets where explicit quoted empties keep a field alive.
    quoted_empty: Vec<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FieldContext {
    Unquoted,
    Quoted,
    /// Unquoted text selected by a `${parameter:-word}`-style expansion.
    ParameterOperand,
}

impl FieldContext {
    /// In an unquoted default operand like `${u:-$@}`, Bash protects the
    /// elements and inserts splittable spaces when IFS starts with a
    /// character other than a space. This also preserves null elements.
    fn protects_at(self, ifs: &str) -> bool {
        self == Self::ParameterOperand && !ifs.is_empty() && !ifs.starts_with(' ')
    }
}

/// Builds the fields of one word. Most parts append to the current field;
/// list expansions (`"$@"`, `"${a[@]}"`) start a new field per element, and a
/// quoted empty list contributes no field at all.
#[derive(Default)]
struct FieldBuilder {
    done: Vec<PendingField>,
    current: Option<PendingField>,
    contains_at: bool,
}

impl FieldBuilder {
    fn push(&mut self, text: &str, globbable: bool, splittable: bool, keep_empty: bool) {
        let current = self.current.get_or_insert_with(PendingField::default);
        let offset = current.field.text.len();
        if keep_empty && text.is_empty() && current.quoted_empty.last() != Some(&offset) {
            current.quoted_empty.push(offset);
        }
        current.field.push_str(text, globbable);
        current
            .splittable
            .resize(current.field.text.len(), splittable);
    }

    fn break_field(&mut self) {
        if let Some(current) = self.current.take() {
            self.done.push(current);
        }
    }

    fn push_literal(&mut self, text: &str, state: &ShellState, context: FieldContext) {
        // An empty unquoted literal, such as the operand of `${u-}`, does
        // not keep an empty field alive. Quoted empties do.
        let quoted = context == FieldContext::Quoted;
        if text.is_empty() && !quoted {
            return;
        }
        let split = context == FieldContext::ParameterOperand;
        self.push(text, false, split, !split);
        if !quoted && state.shell_opts.extglob {
            // Older ASTs use Literal for extglob punctuation.
            let field = &mut self.current.as_mut().unwrap().field;
            let start = field.text.len() - text.len();
            for (offset, c) in text.char_indices() {
                if matches!(c, '@' | '!' | '+' | '(' | ')' | '|') {
                    field.globbable[start + offset] = true;
                }
            }
        }
    }

    fn push_list(
        &mut self,
        positional_star: bool,
        items: &[String],
        star: bool,
        context: FieldContext,
        state: &ShellState,
    ) {
        let quoted = context == FieldContext::Quoted;
        if quoted && star {
            // "$*" and "${a[*]}" are one field, joined with IFS's first char.
            self.push(&items.join(&ifs_first(state)), false, false, true);
            return;
        }
        // With a non-whitespace IFS delimiter, an unquoted list behaves
        // as one expansion separated by the first IFS character. Splitting
        // each element independently loses empty fields and fails to merge
        // adjacent IFS whitespace. Keep hard boundaries for quoted @, empty
        // IFS, and the common whitespace-only case where they are equivalent.
        let ifs = state.get_var("IFS").unwrap_or(" ");
        let operand_at = !star && context.protects_at(ifs);
        let separator = if operand_at {
            Some(" ")
        } else if !quoted && ifs.contains(|c| !matches!(c, ' ' | '\t' | '\n')) {
            ifs.chars().next().map(|first| &ifs[..first.len_utf8()])
        } else {
            None
        };
        // With an empty IFS a selected ${u:-$*} discards null positional
        // parameters before any prefix or suffix attaches to the list.
        let drop_empty =
            context == FieldContext::ParameterOperand && positional_star && ifs.is_empty();
        let protected = quoted || operand_at;
        let items = items.iter().filter(|item| !drop_empty || !item.is_empty());
        for (i, item) in items.enumerate() {
            if i > 0 {
                if let Some(separator) = separator {
                    self.push(separator, false, true, false);
                } else {
                    self.break_field();
                }
            }
            self.push(item, !protected, !protected, protected);
        }
    }

    /// Expand `parts` into the fields. Returns whether they contributed
    /// anything that makes an enclosing pair of double quotes produce a
    /// field: everything but a list that expanded to no elements.
    fn push_parts(
        &mut self,
        parts: &[WordPart],
        state: &mut ShellState,
        context: FieldContext,
    ) -> bool {
        let mut content = false;
        for part in parts {
            content |= self.push_part(part, state, context);
            if state.expansion_error.is_some() {
                break;
            }
        }
        content
    }

    /// Expand one part. Which bytes may glob follows POSIX: metacharacters
    /// the parser saw unquoted (in `WordPart::Glob` and extglob punctuation
    /// in `WordPart::Literal`) and the results of unquoted expansions
    /// (`x='*'; echo $x` does glob). Quoted text, backslash escapes, tilde
    /// expansion and process substitution paths are protected. Only unquoted
    /// expansions are split.
    fn push_part(
        &mut self,
        part: &WordPart,
        state: &mut ShellState,
        context: FieldContext,
    ) -> bool {
        let quoted = context == FieldContext::Quoted;
        match part {
            WordPart::Literal(s) => self.push_literal(s, state, context),
            WordPart::SingleQuoted(s) => self.push(s, false, false, true),
            WordPart::Escaped(c) => self.push(c.encode_utf8(&mut [0; 4]), false, false, true),
            WordPart::Glob(pattern) => {
                let split = context == FieldContext::ParameterOperand;
                self.push(pattern, !quoted, split, !split);
            }
            WordPart::DoubleQuoted(inner) => {
                if inner.is_empty() {
                    self.push("", false, false, true);
                } else {
                    let had_at = self.contains_at;
                    let produced = self.push_parts(inner, state, FieldContext::Quoted);
                    // An empty "$@" quoted inside an unquoted default
                    // operand does not change how the surrounding word splits.
                    if context == FieldContext::ParameterOperand && !produced {
                        self.contains_at = had_at;
                    }
                    return produced;
                }
            }
            WordPart::BracedStar => {
                self.push_list(true, &state.positional_params, true, context, state);
                return quoted || !state.positional_params.is_empty();
            }
            WordPart::Variable(body) if param::is_simple_parameter(body) => {
                if let Some(value) = simple_value(body, state) {
                    self.push(&value, !quoted, !quoted, quoted);
                } else {
                    unbound_parameter(body, state);
                }
            }
            WordPart::Variable(body) => {
                if body.is_empty() || subscript_is_malformed(body) {
                    state.expansion_error = Some(format!("${{{}}}: bad substitution", body));
                    return true;
                }
                match param::expand_param(body, state, context) {
                    ParamResult::Unset => {
                        if quoted {
                            self.push("", false, false, true);
                        }
                    }
                    ParamResult::Scalar(value) => self.push(&value, !quoted, !quoted, quoted),
                    ParamResult::List { items, star } => {
                        let produced = !items.is_empty() || (quoted && star);
                        // Direct unquoted $* and array lists split like $@.
                        // The braced positional star uses ordinary splitting.
                        let positional_star = body.starts_with('*');
                        self.contains_at |= !star
                            || (context == FieldContext::Unquoted
                                && (!positional_star || body == "*"));
                        self.push_list(positional_star, &items, star, context, state);
                        return produced;
                    }
                    ParamResult::Word(operand) => {
                        let (word, operand_context) = if quoted {
                            (
                                crate::parser::parse_word_parts(&operand),
                                FieldContext::Quoted,
                            )
                        } else {
                            (
                                crate::parser::parse::parse_parameter_operand(&operand),
                                FieldContext::ParameterOperand,
                            )
                        };
                        let produced = self.push_parts(&word, state, operand_context);
                        // Unlike "$@", a quoted default with an empty
                        // positional list still contributes one empty field.
                        if quoted && !produced {
                            self.push("", false, false, true);
                            return true;
                        }
                        return produced;
                    }
                }
            }
            WordPart::CommandSub(_) | WordPart::Arithmetic(_) => {
                let value = expand_part(part, state);
                self.push(&value, !quoted, !quoted, quoted);
            }
            WordPart::VariablePath { .. } => {
                let value = expand_part(part, state);
                self.push(&value, !quoted, false, true);
            }
            _ => {
                // Tilde, process substitution, interpolation, closures: their
                // results are never split or globbed.
                let value = expand_part(part, state);
                self.push(&value, false, false, true);
            }
        }
        true
    }

    fn finish(mut self) -> Vec<PendingField> {
        self.break_field();
        self.done
    }
}

/// Expand a Word into a single string (no word splitting/globbing).
pub fn expand_word_to_string(word: &[WordPart], state: &mut ShellState) -> String {
    if let [part] = word {
        return expand_part(part, state);
    }
    let mut result = String::new();
    append_parts(&mut result, word, state);
    result
}

/// Expand only the substitutions in an unquoted here-document. Check
/// nounset in order: `${x:=value} $x` can set a later reference in the same
/// body. Do not start further commands once a substitution has failed.
pub(crate) fn expand_here_doc(input: &str, state: &mut ShellState) -> String {
    if !input.contains(['$', '`', '\\']) {
        return input.to_owned();
    }
    let parts = match crate::parser::parse::parse_here_doc_parts(input) {
        Ok(parts) => parts,
        Err(message) => {
            state.expansion_error = Some(format!("here-document: {message}"));
            return String::new();
        }
    };
    let mut result = String::with_capacity(input.len());
    append_parts(&mut result, &parts, state);
    result
}

fn append_parts(out: &mut String, word: &[WordPart], state: &mut ShellState) {
    for part in word {
        match part {
            WordPart::Literal(s) | WordPart::SingleQuoted(s) | WordPart::Glob(s) => out.push_str(s),
            WordPart::Escaped(ch) => out.push(*ch),
            WordPart::DoubleQuoted(parts) => append_parts(out, parts, state),
            WordPart::Variable(name) if param::is_simple_parameter(name) => {
                if let Some(value) = simple_value(name, state) {
                    out.push_str(&value);
                } else {
                    unbound_parameter(name, state);
                }
            }
            _ => out.push_str(&expand_part(part, state)),
        }
        if state.expansion_error.is_some() {
            break;
        }
    }
}

fn expand_part(part: &WordPart, state: &mut ShellState) -> String {
    match part {
        WordPart::Literal(s) => s.clone(),
        WordPart::Escaped(c) => c.to_string(),
        WordPart::SingleQuoted(s) => s.clone(),
        WordPart::DoubleQuoted(parts) => expand_word_to_string(parts, state),
        WordPart::BracedStar => expand_variable("*", state),
        WordPart::Variable(name) => expand_variable(name, state),
        WordPart::Tilde(user) => expand_tilde(user, state),
        WordPart::Glob(pattern) => pattern.clone(), // returned as-is; expanded at Word level
        WordPart::CommandSub(cmd) => expand_command_sub(cmd, state),
        WordPart::Arithmetic(expr) => expand_arithmetic(expr, state),
        WordPart::BraceExpansion(items) => expand_brace_items(items, state).join(" "),
        WordPart::BraceRange { start, end, step } => {
            expand_brace_range(start, end, step.as_deref()).join(" ")
        }
        WordPart::ProcessSub(cmd, kind) => expand_process_sub(cmd, kind, state),
        WordPart::VariablePath { name, path } => expand_variable_path(name, path, state),
        WordPart::Interpolated(parts) => expand_interpolated(parts, state),
        WordPart::Closure { params, body_src } => {
            // Stash a fresh ClosureData (snapshotting let_vars) and return a
            // sentinel string. Closure-aware builtins (each/where) look the
            // closure back up via `state.inline_closures`.
            use crate::value::ClosureData;
            use std::sync::Arc;
            let data = Arc::new(ClosureData {
                params: params.clone(),
                body_src: body_src.clone(),
                captured: state.let_vars.clone(),
            });
            state.inline_closures.push(data);
            format!("\x01jsh-closure:{}\x02", state.inline_closures.len() - 1)
        }
    }
}

/// Render `.field[3].other` etc. as a literal string — used when no typed
/// Value backs the variable (preserves bash `$name.txt` behavior).
fn render_path_as_literal(path: &[PathSeg]) -> String {
    let mut out = String::new();
    for seg in path {
        match seg {
            PathSeg::Field(f) => {
                out.push('.');
                out.push_str(f);
            }
            PathSeg::Index(i) => {
                out.push('[');
                out.push_str(&i.to_string());
                out.push(']');
            }
        }
    }
    out
}

fn path_index(index: i64, len: usize) -> Option<usize> {
    let index = if index < 0 { len as i64 + index } else { index };
    usize::try_from(index).ok()
}

pub(crate) fn list_item(items: &[Value], index: i64) -> Option<&Value> {
    items.get(path_index(index, items.len())?)
}

/// Variable paths allow numeric record access in insertion order.
pub fn resolve_path<'a>(v: &'a Value, path: &[PathSeg]) -> Option<&'a Value> {
    walk_path(v, path, true)
}

/// `get` and `format` only interpret numeric segments as list indices.
pub(crate) fn resolve_cell_path<'a>(v: &'a Value, path: &[PathSeg]) -> Option<&'a Value> {
    walk_path(v, path, false)
}

fn walk_path<'a>(mut value: &'a Value, path: &[PathSeg], index_records: bool) -> Option<&'a Value> {
    for seg in path {
        value = match (value, seg) {
            (Value::Record(r), PathSeg::Field(name)) => r.get(name)?,
            (Value::List(items), PathSeg::Index(i)) => list_item(items, *i)?,
            (Value::Record(r), PathSeg::Index(i)) if index_records => {
                r.get_index(path_index(*i, r.len())?)?.1
            }
            _ => return None,
        };
    }
    Some(value)
}

fn expand_variable_path(name: &str, path: &[PathSeg], state: &mut ShellState) -> String {
    if let Some(v) = state.let_vars.get(name) {
        if let Some(found) = resolve_path(v, path) {
            return found.to_display_string();
        }
        // Path didn't resolve into the typed value — fall through to literal
        // rendering so the user sees something useful rather than an empty string.
    }
    let mut s = expand_variable(name, state);
    s.push_str(&render_path_as_literal(path));
    s
}

fn expand_interpolated(parts: &[InterpPart], state: &mut ShellState) -> String {
    let mut out = String::new();
    for p in parts {
        match p {
            InterpPart::Lit(s) => out.push_str(s),
            InterpPart::Expr(w) => out.push_str(&expand_word_to_string(w, state)),
        }
        if state.expansion_error.is_some() {
            break;
        }
    }
    out
}

fn parameter_value(name: &str, state: &ShellState) -> Option<String> {
    parameter_text(name, state).map(Cow::into_owned)
}

fn parameter_text<'a>(name: &str, state: &'a ShellState) -> Option<Cow<'a, str>> {
    match name {
        "?" => Some(Cow::Owned(state.last_exit_code.to_string())),
        // The shell's pid, also inside subshells (`$BASHPID` is the current one).
        "$" => Some(Cow::Owned(state.shell_pid.to_string())),
        "!" => Some(Cow::Owned(
            state.last_bg_pid.map_or(String::new(), |p| p.to_string()),
        )),
        "#" => Some(Cow::Owned(state.positional_params.len().to_string())),
        "@" => Some(Cow::Owned(state.positional_params.join(" "))),
        "*" => Some(Cow::Owned(state.positional_params.join(&ifs_first(state)))),
        "-" => Some(Cow::Owned(state.option_flags())),
        // The word parser decides where an unbraced parameter ends (`$10`
        // is `$1` followed by `0`). A braced index may use every digit.
        _ if name.as_bytes().first().is_some_and(u8::is_ascii_digit) => {
            let value = match name.parse::<usize>().ok()? {
                0 => &state.arg0,
                idx => state.positional_params.get(idx - 1)?,
            };
            Some(Cow::Borrowed(value))
        }
        // Variables, including the computed ones (`RANDOM`, `SECONDS`, ...).
        _ => state.var_value(name),
    }
}

/// Check `set -u` at the point of use. Earlier expansions, even in the same
/// word, can set this variable. Read dynamic parameters such as RANDOM once.
fn simple_value<'a>(name: &str, state: &'a ShellState) -> Option<Cow<'a, str>> {
    if let Some(value) = parameter_text(name, state) {
        return Some(value);
    }
    if let Some(value) = state.let_vars.get(name) {
        return Some(Cow::Owned(value.to_display_string()));
    }
    (!state.shell_opts.nounset || state.is_array(name)).then_some(Cow::Borrowed(""))
}

#[cold]
fn unbound_parameter(name: &str, state: &mut ShellState) {
    let dollar = if name.as_bytes()[0].is_ascii_digit() {
        "$"
    } else {
        ""
    };
    state.raise_expansion_error(
        format!("{dollar}{name}: unbound variable"),
        AbortKind::Unbound,
    );
}

fn expand_variable(name: &str, state: &mut ShellState) -> String {
    if param::is_simple_parameter(name) {
        if let Some(value) = simple_value(name, state) {
            return value.into_owned();
        }
        unbound_parameter(name, state);
        return String::new();
    }
    // `${}` and a malformed array subscript are hard errors in bash ("bad
    // substitution", status 1), not silently empty expansions. Rejecting them
    // here also means nothing downstream ever slices a body like `a[`.
    if name.is_empty() || subscript_is_malformed(name) {
        state.expansion_error = Some(format!("${{{}}}: bad substitution", name));
        return String::new();
    }
    match name {
        "@" => state.positional_params.join(" "),
        "*" => state.positional_params.join(&ifs_first(state)),
        _ => expand_parameter(name, state),
    }
}

/// `${...}` in a context that wants one string (see `param` for the forms).
fn expand_parameter(name: &str, state: &mut ShellState) -> String {
    match param::expand_param(name, state, FieldContext::Quoted) {
        // Phase 5a: an unset name falls back to typed let-bindings.
        ParamResult::Unset => state
            .let_vars
            .get(name)
            .map(|v| v.to_display_string())
            .unwrap_or_default(),
        other => other.into_string(state),
    }
}

/// Expand an array subscript or other `[...]` text: parameter, command and
/// arithmetic substitution with quote removal, no splitting or globbing.
/// An indexed array then evaluates the result arithmetically.
pub(crate) fn expand_subscript_text(raw: &str, state: &mut ShellState) -> String {
    if !raw.contains(['$', '`', '\'', '"', '\\']) {
        return raw.to_string();
    }
    expand_word_to_string(&crate::parser::parse_word_parts(raw), state)
}

/// In a command prefix, Bash exports `name=(...)` as a parenthesized
/// scalar. Expand its parts once, without field splitting or globbing.
pub(crate) fn expand_array_prefix(words: &[Word], state: &mut ShellState) -> String {
    fn append(value: &mut String, word: &Word, state: &mut ShellState) {
        for part in word {
            match part {
                // In the parenthesized scalar these are literal punctuation.
                WordPart::Tilde(user) => {
                    value.push('~');
                    value.push_str(user);
                }
                WordPart::BraceRange { start, end, step } => {
                    value.push_str(&format!("{{{start}..{end}"));
                    if let Some(step) = step {
                        value.push_str("..");
                        value.push_str(step);
                    }
                    value.push('}');
                }
                WordPart::BraceExpansion(items) => {
                    value.push('{');
                    for (i, item) in items.iter().enumerate() {
                        if i != 0 {
                            value.push(',');
                        }
                        append(value, item, state);
                        if state.expansion_error.is_some() {
                            return;
                        }
                    }
                    value.push('}');
                }
                // The parser preserves the unexpanded text of [key].
                WordPart::Glob(raw) if raw.starts_with('[') && raw.ends_with(']') => {
                    value.push('[');
                    value.push_str(&expand_subscript_text(&raw[1..raw.len() - 1], state));
                    value.push(']');
                }
                _ => value.push_str(&expand_part(part, state)),
            }
            if state.expansion_error.is_some() {
                return;
            }
        }
    }
    let mut value = String::from("(");
    for (index, word) in words.iter().enumerate() {
        if index != 0 {
            value.push(' ');
        }
        append(&mut value, word, state);
        if state.expansion_error.is_some() {
            break;
        }
    }
    value.push(')');
    value
}

/// Expand the elements of a compound assignment `name=(...)`. A `[key]=value`
/// element is expanded like an assignment (no splitting or globbing); any
/// other element is an ordinary word and may become several elements.
fn expand_indexed_compound_elements(
    words: &[Word],
    state: &mut ShellState,
) -> Vec<crate::variables::CompoundElement> {
    use crate::variables::CompoundElement;
    let mut elements = Vec::new();
    for word in words {
        if let Some((key, append, value)) = param::keyed_element(word) {
            let key = expand_subscript_text(&key, state);
            if state.expansion_error.is_some() {
                break;
            }
            let value = expand_word_to_string(&value, state);
            elements.push(CompoundElement {
                key: Some(key),
                value,
                append,
            });
        } else {
            for value in expand_word(word, state) {
                elements.push(CompoundElement {
                    key: None,
                    value,
                    append: false,
                });
            }
        }
        if state.expansion_error.is_some() {
            break;
        }
    }
    elements
}

/// The first word chooses keyed syntax or alternating key/value words.
pub(crate) fn compound_has_keys(words: &[Word]) -> bool {
    words.first().and_then(param::keyed_element).is_some()
}

pub(crate) fn expand_compound_before_binding(
    name: &str,
    words: &[Word],
    assoc: bool,
    state: &mut ShellState,
) -> Result<Vec<crate::variables::CompoundElement>, (String, AbortKind)> {
    if !assoc {
        let elements = expand_indexed_compound_elements(words, state);
        return state.take_expansion_failure().map_or(Ok(elements), Err);
    }
    let keyed = compound_has_keys(words);
    let mut elements = Vec::new();
    for words in words.chunks(if keyed { 1 } else { 2 }) {
        elements.extend(expand_assoc_compound_element(
            name, words, keyed, true, state,
        )?);
    }
    Ok(elements)
}

pub(crate) fn expand_assoc_compound_element(
    name: &str,
    words: &[Word],
    keyed: bool,
    declaration: bool,
    state: &mut ShellState,
) -> Result<Option<crate::variables::CompoundElement>, (String, AbortKind)> {
    use crate::variables::CompoundElement;
    let (key, value, append) = if keyed {
        let Some((key, append, value)) = param::keyed_element(&words[0]) else {
            let word = crate::parser::unparse::unquoted_word(&words[0], false);
            eprintln!("jsh: {name}: {word}: must use subscript when assigning associative array");
            return Ok(None);
        };
        (
            expand_subscript_text(&key, state),
            Some(std::borrow::Cow::Owned(value)),
            append,
        )
    } else {
        (
            expand_word_to_string(&words[0], state),
            words.get(1).map(std::borrow::Cow::Borrowed),
            false,
        )
    };
    if let Some(failure) = state.take_expansion_failure() {
        return Err(failure);
    }
    if key.is_empty() && !declaration {
        eprintln!("jsh: {name}[]: bad array subscript");
        return Ok(None);
    }
    let value = value
        .as_deref()
        .map(|word| expand_word_to_string(word, state))
        .unwrap_or_default();
    if let Some(failure) = state.take_expansion_failure() {
        return Err(failure);
    }
    Ok(Some(CompoundElement {
        key: Some(key),
        value,
        append,
    }))
}

/// Expand the words of a declaration builtin (`declare`, `local`, ...).
///
/// Scalar assignment arguments keep whitespace and suppress globbing.
/// Syntactic compound assignments bind as their word is expanded, before
/// the next operand and before opening any redirection.
pub(crate) fn expand_declaration_words(
    words: &[Word],
    compound: &[(usize, String)],
    state: &mut ShellState,
) -> (Vec<String>, Vec<usize>) {
    state.expansion_error = None;
    let mut result = Vec::with_capacity(words.len());
    let mut compound_indices = Vec::new();
    for (i, word) in words.iter().enumerate() {
        if let Some((_, raw)) = compound.iter().find(|(index, _)| *index == i) {
            let name = crate::var_builtins::expand_compound_argument(&result, raw, state);
            compound_indices.push(result.len() - 1);
            result.push(name);
        } else if let Some(prefix_len) = assignment_prefix(word).filter(|_| i > 0) {
            let word = with_assignment_tilde(word, prefix_len);
            result.push(expand_word_to_string(&word, state));
        } else {
            expand_word_into(word, state, &mut result);
        }
        if state.expansion_error.is_some() {
            break;
        }
    }
    (result, compound_indices)
}

/// The `name=` / `name+=` / `name[sub]=` prefix of a word whose first part
/// is literal text, if it has one.
fn assignment_prefix(word: &Word) -> Option<usize> {
    let Some(WordPart::Literal(text)) = word.first() else {
        return None;
    };
    let (lhs, append, _) = crate::parser::parse::split_expanded_assignment_word(text)?;
    Some(lhs.len() + if append { 2 } else { 1 })
}

/// `declare x=~/dir`: bash expands a tilde right after the `=` of an
/// assignment argument, and after every unquoted `:` in its value. The
/// parser only recognises a tilde at the start of a word, so split the
/// literal `name=` prefix off and look for tildes in what follows it.
fn with_assignment_tilde(word: &Word, prefix_len: usize) -> Cow<'_, Word> {
    let Some(WordPart::Literal(text)) = word.first() else {
        return std::borrow::Cow::Borrowed(word);
    };
    let value = &text[prefix_len..];
    if !value.contains('~') && !word[1..].iter().any(literal_has_colon_tilde) {
        return std::borrow::Cow::Borrowed(word);
    }
    let mut rebuilt: Word = vec![WordPart::Literal(text[..prefix_len].to_string())];
    rebuilt.extend(split_tilde_prefixes(value, true));
    rebuilt.extend(assignment_value_word(&word[1..]).into_owned());
    std::borrow::Cow::Owned(rebuilt)
}

fn literal_has_colon_tilde(part: &WordPart) -> bool {
    matches!(part, WordPart::Literal(text) if text.contains(":~"))
}

/// The value of an assignment with bash's extra tilde expansion: a `~` that
/// follows an unquoted `:` (`PATH=~/bin:~/.local/bin`) is expanded too. A
/// leading `~` already became a `Tilde` part when the value was parsed.
pub(crate) fn assignment_value_word(word: &[WordPart]) -> std::borrow::Cow<'_, [WordPart]> {
    if !word.iter().any(literal_has_colon_tilde) {
        return std::borrow::Cow::Borrowed(word);
    }
    let mut rebuilt = Vec::with_capacity(word.len() + 2);
    for part in word {
        match part {
            WordPart::Literal(text) if text.contains(":~") => {
                rebuilt.extend(split_tilde_prefixes(text, false));
            }
            other => rebuilt.push(other.clone()),
        }
    }
    std::borrow::Cow::Owned(rebuilt)
}

/// Split literal text into literal and `Tilde` parts at each tilde prefix:
/// a `~` at the start (when `at_start`) or right after a `:`, up to the next
/// `/` or `:`.
fn split_tilde_prefixes(text: &str, at_start: bool) -> Vec<WordPart> {
    let mut parts = Vec::new();
    let mut literal = String::new();
    let mut rest = text;
    let mut boundary = at_start;
    while !rest.is_empty() {
        if boundary && rest.starts_with('~') {
            let end = rest[1..].find(['/', ':']).map_or(rest.len(), |i| i + 1);
            if !literal.is_empty() {
                parts.push(WordPart::Literal(std::mem::take(&mut literal)));
            }
            parts.push(WordPart::Tilde(rest[1..end].to_string()));
            rest = &rest[end..];
            boundary = false;
            continue;
        }
        let c = rest.chars().next().expect("rest is not empty");
        literal.push(c);
        boundary = c == ':';
        rest = &rest[c.len_utf8()..];
    }
    if !literal.is_empty() {
        parts.push(WordPart::Literal(literal));
    }
    parts
}

/// Expand a word for use as a pattern (`case` arms, `${v#pat}`, `[[ x == pat ]]`).
///
/// Quoted characters and the results of quoted expansions come back
/// backslash-escaped, so they match only themselves; unquoted text and
/// unquoted expansions keep their pattern meaning. Match the result with
/// [`pattern_matches`] or `glob_match::pattern_match_with`.
pub fn expand_pattern_word(word: &Word, state: &mut ShellState) -> String {
    let mut out = String::new();
    for part in word {
        push_pattern_part(part, state, false, &mut out);
        if state.expansion_error.is_some() {
            break;
        }
    }
    out
}

fn push_pattern_part(part: &WordPart, state: &mut ShellState, quoted: bool, out: &mut String) {
    use crate::glob_match::escape_pattern;
    match part {
        WordPart::Glob(pattern) if !quoted => out.push_str(pattern),
        // Unquoted literal text never holds `*`, `?` or `[` as pattern
        // characters (the parser makes those `Glob` parts; these came from
        // backslash escapes), but extended-glob syntax such as `!(...)`
        // arrives here and must keep its meaning.
        WordPart::Literal(text) if !quoted => {
            for c in text.chars() {
                if matches!(c, '*' | '?' | '[' | ']' | '\\') {
                    out.push('\\');
                }
                out.push(c);
            }
        }
        WordPart::DoubleQuoted(inner) => {
            for p in inner {
                push_pattern_part(p, state, true, out);
                if state.expansion_error.is_some() {
                    break;
                }
            }
        }
        WordPart::Variable(_)
        | WordPart::BracedStar
        | WordPart::CommandSub(_)
        | WordPart::Arithmetic(_)
        | WordPart::VariablePath { .. }
            if !quoted =>
        {
            out.push_str(&expand_part(part, state));
        }
        _ => out.push_str(&escape_pattern(&expand_part(part, state))),
    }
}

/// A literal case label needs neither an expanded string nor character
/// buffers for the glob matcher. A bare literal can still carry an extglob
/// group, while a quoted label always matches literally.
pub(crate) fn case_pattern_matches(word: &Word, value: &str, state: &mut ShellState) -> bool {
    let literal = match word.as_slice() {
        [WordPart::Literal(text)] if !state.shell_opts.extglob || !text.contains('(') => Some(text),
        [WordPart::SingleQuoted(text)] => Some(text),
        _ => None,
    };
    if let Some(text) = literal {
        if !nocasematch(state) {
            return state.expansion_error.is_none() && text == value;
        }
        if text.is_ascii() && value.is_ascii() {
            return state.expansion_error.is_none() && text.eq_ignore_ascii_case(value);
        }
    }
    let pattern = expand_pattern_word(word, state);
    state.expansion_error.is_none() && pattern_matches(&pattern, value, state)
}

/// Match `value` against a pattern from [`expand_pattern_word`], honouring
/// `shopt -s extglob` and `shopt -s nocasematch` the way `case` and `[[ == ]]`
/// do in bash.
pub fn pattern_matches(pattern: &str, value: &str, state: &ShellState) -> bool {
    crate::glob_match::pattern_match_with(
        pattern,
        value,
        crate::glob_match::MatchOptions {
            extglob: state.shell_opts.extglob,
            nocase: param::nocasematch(state),
        },
    )
}

fn expand_brace_items(items: &[Vec<WordPart>], state: &mut ShellState) -> Vec<String> {
    let mut expanded = Vec::with_capacity(items.len());
    for parts in items {
        expanded.push(expand_word_to_string(parts, state));
        if state.expansion_error.is_some() {
            break;
        }
    }
    expanded
}

fn expand_brace_range(start: &str, end: &str, step: Option<&str>) -> Vec<String> {
    // Try integer range
    if let (Ok(s), Ok(e)) = (start.parse::<i64>(), end.parse::<i64>()) {
        // `saturating_abs`: `{1..9..-9223372036854775808}` would panic on a
        // plain `abs()`, and a brace range must never be able to kill the shell.
        // Bash reads a zero step as 1.
        let step_abs = step
            .and_then(|s| s.parse::<i64>().ok().map(|v| v.saturating_abs()))
            .unwrap_or(1)
            .max(1);
        let step_val = if s <= e { step_abs } else { -step_abs };

        // An end written with a leading zero (`08`, `-05`) pads every term to
        // the wider end's length, sign included: `{-05..3}` is `-05 ... 003`.
        let pad_width = start.len().max(end.len());
        let zero_padded = |text: &str| {
            let digits = text.strip_prefix('-').unwrap_or(text);
            digits.len() > 1 && digits.starts_with('0')
        };
        let needs_pad = zero_padded(start) || zero_padded(end);

        let mut results = Vec::new();
        let mut i = s;
        loop {
            if step_val > 0 {
                if i > e {
                    break;
                }
            } else if i < e {
                break;
            }
            if needs_pad {
                results.push(format!("{:0width$}", i, width = pad_width));
            } else {
                results.push(i.to_string());
            }
            // `{9223372036854775806..9223372036854775807}` walked off the end of
            // i64 and panicked with "attempt to add with overflow"; the last
            // element is simply the last one there is.
            match i.checked_add(step_val) {
                Some(next) => i = next,
                None => break,
            }
        }
        return results;
    }

    // Try character range
    if start.len() == 1 && end.len() == 1 {
        let s = start.chars().next().unwrap();
        let e = end.chars().next().unwrap();
        // `saturating_abs`/`checked_add`: `{a..z..-2147483648}` panicked on
        // `abs()` and a huge positive step panicked on the `i += step_val` below.
        let step_abs = step
            .and_then(|s| s.parse::<i32>().ok().map(|v| v.saturating_abs()))
            .unwrap_or(1)
            .max(1);
        let step_val = if s <= e { step_abs } else { -step_abs };

        let mut results = Vec::new();
        let mut i = s as i32;
        let end_i = e as i32;
        loop {
            if step_val > 0 {
                if i > end_i {
                    break;
                }
            } else if i < end_i {
                break;
            }
            if let Some(c) = char::from_u32(i as u32) {
                results.push(c.to_string());
            }
            match i.checked_add(step_val) {
                Some(next) => i = next,
                None => break,
            }
        }
        return results;
    }

    vec![]
}

fn expand_tilde(user: &str, state: &mut ShellState) -> String {
    if user.is_empty() {
        state.home_dir.to_string_lossy().to_string()
    } else if user == "+" || user == "-" {
        // `~+` is `$PWD`, `~-` is `$OLDPWD`; bash leaves the tilde alone when
        // the variable is unset.
        let name = if user == "+" { "PWD" } else { "OLDPWD" };
        match state.get_var(name) {
            Some(dir) => dir.to_string(),
            None => format!("~{}", user),
        }
    } else {
        let c_user = std::ffi::CString::new(user).unwrap_or_default();
        let pw = unsafe { nix::libc::getpwnam(c_user.as_ptr()) };
        if pw.is_null() {
            format!("~{}", user)
        } else {
            let dir = unsafe { std::ffi::CStr::from_ptr((*pw).pw_dir) };
            dir.to_string_lossy().to_string()
        }
    }
}

/// Apply Bash's command-substitution inheritance rules to the forked copy.
///
/// Command substitutions clear `errexit` unless `inherit_errexit` is enabled,
/// and reset an inherited ERR trap unless `errtrace`/`-E` is enabled. This
/// happens before executing the body, so a trap explicitly installed by the body
/// remains authoritative.
fn prepare_command_substitution_child(state: &mut ShellState) {
    state.interactive = false;
    state.substitution_depth += 1;
    if !state.shell_opts.inherit_errexit {
        state.shell_opts.errexit = false;
    }
    // Signal traps, EXIT, and (without errtrace/functrace) ERR, DEBUG and
    // RETURN are reset as in any subshell.
    crate::traps::enter_subshell(state);
    // The body's first line is the line of the command it is part of.
    state.call_stack.line_offset = state.call_stack.nested_line_offset();
}

/// Bash reads the file itself for a lone input redirection on stdin. Check
/// the parsed command: another redirect, an assignment, or a pipeline makes
/// this an ordinary command substitution, even if its text starts with '<'.
fn substitution_input(program: &[crate::parser::ast::CompleteCommand]) -> Option<&Word> {
    use crate::parser::ast::{Command, RedirectKind};

    let [only] = program else { return None };
    let pipeline = &only.list.first;
    if only.background || !only.list.rest.is_empty() || pipeline.timed.is_some() {
        return None;
    }
    let [Command::Simple(simple)] = pipeline.commands.as_slice() else {
        return None;
    };
    let [redir] = simple.redirects.as_slice() else {
        return None;
    };
    (simple.words.is_empty()
        && simple.assignments.is_empty()
        && redir.kind == RedirectKind::Input
        && redir.fd.unwrap_or(0) == 0
        && redir.fd_var.is_none())
    .then_some(&redir.target)
}

/// A FIFO may block in open(2) before there is a writer. File::open retries
/// every EINTR, including the shell's request to terminate.
fn open_substitution_input(path: &str, state: &mut ShellState) -> Option<std::os::fd::OwnedFd> {
    use nix::fcntl::{open, OFlag};
    use nix::sys::stat::Mode;

    // A trap queued by a previous part of the word does not mean this
    // open was interrupted. After EINTR always recheck the caught signals.
    let mut check_traps = !crate::signal::trap_pending();
    let traps = ["INT", "HUP", "TERM"]
        .iter()
        .any(|name| {
            state
                .traps
                .get(*name)
                .is_some_and(|action| !action.is_empty())
        })
        .then(crate::signal::interruptible_open_traps);
    while crate::signal::pending_status().is_none() {
        // Check before blocking and again on EINTR. The executor runs the
        // trap after this command, with the failed open's status.
        if check_traps && traps.as_ref().is_some_and(|guard| guard.trap_pending()) {
            crate::executor::redirect_error(path, nix::errno::Errno::EINTR.into(), state);
            return None;
        }
        match open(path, OFlag::O_RDONLY | OFlag::O_CLOEXEC, Mode::empty()) {
            Ok(file) => return Some(file),
            Err(nix::errno::Errno::EINTR) => check_traps = true,
            Err(error) => {
                crate::executor::redirect_error(path, error.into(), state);
                return None;
            }
        }
    }
    None
}

/// Both file and pipe substitutions discard NULs and trailing line feeds.
/// Preserve carriage returns, embedded newlines and the allocation when the
/// captured bytes are already UTF-8.
fn read_substitution_output(input: impl std::os::fd::AsFd) -> String {
    use std::io::Write;

    let mut output = Vec::new();
    let mut buf = [0u8; 8192];
    while crate::signal::pending_status().is_none() {
        match nix::unistd::read(&input, &mut buf) {
            Ok(0) => break,
            Ok(n) => output.extend_from_slice(&buf[..n]),
            // An unrelated signal is not EOF. A terminating signal belongs
            // to the shell's ordinary cancellation path.
            Err(nix::errno::Errno::EINTR) => continue,
            Err(_) => break,
        }
    }
    if memchr::memchr(0, &output).is_some() {
        let _ = writeln!(
            std::io::stderr(),
            "jsh: warning: command substitution: ignored null byte in input"
        );
        output.retain(|&b| b != 0);
    }
    while output.last() == Some(&b'\n') {
        output.pop();
    }
    String::from_utf8(output).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// Connect a forked substitution to its pipe even when a closed standard
/// descriptor was reused by pipe(2).
fn install_substitution_pipe(pipe: std::os::fd::OwnedFd, target: i32) {
    use std::os::fd::{AsRawFd, IntoRawFd};
    if pipe.as_raw_fd() == target {
        let _ = pipe.into_raw_fd();
        return;
    }
    let installed = match target {
        0 => nix::unistd::dup2_stdin(pipe),
        1 => nix::unistd::dup2_stdout(pipe),
        _ => unreachable!("a substitution only connects stdin or stdout"),
    };
    if installed.is_err() {
        std::process::exit(1);
    }
}

fn expand_command_sub(cmd: &str, state: &mut ShellState) -> String {
    let output = capture_command_sub(cmd, state);
    if let Some(status) = crate::signal::pending_status() {
        // Never install partial output in an assignment or run the command
        // (including its redirects) after cancellation. The executor owns
        // the signal and its exit status.
        state.last_command_sub_status = Some(status);
        state.expansion_error = Some("command substitution interrupted".into());
        return String::new();
    }
    output
}

fn capture_command_sub(cmd: &str, state: &mut ShellState) -> String {
    use nix::errno::Errno;
    use nix::sys::wait::WaitStatus;
    use nix::unistd::{fork, pipe, ForkResult};

    let Ok(program) = crate::parser::parse_shared(cmd) else {
        state.last_command_sub_status = Some(2);
        return String::new();
    };
    if let Some(target) = substitution_input(&program) {
        // The filename expands in the caller: e.g. ${path:=default} and an
        // increment in an array subscript are visible after the substitution.
        let path = state
            .without_pending_prefix(|state| crate::executor::expand_redirect_path(target, state));
        let _signals = state
            .interactive
            .then(crate::signal::interruptible_substitution);
        let file = path.and_then(|path| open_substitution_input(&path, state));
        state.last_command_sub_status = Some(i32::from(file.is_none()));
        return file.map(read_substitution_output).unwrap_or_default();
    }

    let (r, w) = match pipe() {
        Ok(fds) => fds,
        Err(_) => {
            state.last_command_sub_status = Some(1);
            return String::new();
        }
    };

    // Let the substitution shell inherit interruptible reads too, including
    // when it is itself evaluating a nested substitution.
    let _signals = state
        .interactive
        .then(crate::signal::interruptible_substitution);
    match unsafe { fork() } {
        Ok(ForkResult::Child) => {
            drop(r);
            install_substitution_pipe(w, 1);

            prepare_command_substitution_child(state);
            // Bash numbers the body from its first non-blank line.
            let leading_blank_lines = cmd
                .lines()
                .take_while(|line| line.trim().is_empty())
                .count();
            state.call_stack.line_offset = state
                .call_stack
                .line_offset
                .saturating_sub(leading_blank_lines);
            // A substitution is a complete non-interactive program, with
            // its own exit/control-flow/errexit gates and EXIT trap.
            let status = crate::executor::execute_program(&program, state);
            crate::executor::exit_subshell(state, status)
        }
        Ok(ForkResult::Parent { child }) => {
            drop(w);
            let output = read_substitution_output(r);
            let mut forwarded = None;
            let status = loop {
                // This child runs the shell's substitution body, not a
                // registered foreground job. A signal addressed to us can
                // interrupt either the pipe read or the subsequent wait. Let
                // the child cancel its own foreground job before we reap it.
                if let Some(status) = crate::signal::pending_status() {
                    if forwarded != Some(status) {
                        if let Ok(signal) = nix::sys::signal::Signal::try_from(status - 128) {
                            let _ = nix::sys::signal::kill(child, signal);
                        }
                        forwarded = Some(status);
                    }
                }
                match nix::sys::wait::waitpid(child, None) {
                    Ok(WaitStatus::Exited(_, code)) => break code,
                    Ok(WaitStatus::Signaled(_, signal, _)) => break 128 + signal as i32,
                    // No status-changing flags were requested, but keep
                    // waiting if a platform reports an intermediate state.
                    Ok(_) => continue,
                    Err(Errno::EINTR) => continue,
                    Err(_) => break 1,
                }
            };
            // An assignment-only simple command has the status of its last
            // command substitution. Record this after reaping so multiple
            // substitutions naturally leave the rightmost one's status.
            state.last_command_sub_status = Some(status);
            output
        }
        Err(_) => {
            state.last_command_sub_status = Some(1);
            String::new()
        }
    }
}

fn expand_process_sub(cmd: &str, kind: &ProcessSubKind, state: &mut ShellState) -> String {
    spawn_process_sub(cmd, kind, state).unwrap_or_else(|error| {
        state.expansion_error = Some(format!("process substitution: {error}"));
        String::new()
    })
}

fn spawn_process_sub(
    cmd: &str,
    kind: &ProcessSubKind,
    state: &mut ShellState,
) -> std::io::Result<String> {
    use nix::unistd::{pipe, ForkResult};
    use std::os::fd::AsRawFd;

    let (r, w) = pipe()?;
    match unsafe { crate::signal::fork_for_reset() }? {
        ForkResult::Child => {
            match kind {
                ProcessSubKind::Input => {
                    drop(r);
                    install_substitution_pipe(w, 1);
                }
                ProcessSubKind::Output => {
                    drop(w);
                    install_substitution_pipe(r, 0);
                }
            }
            crate::signal::reset_stage_signals(false, state);
            prepare_command_substitution_child(state);
            match crate::parser::parse_shared(cmd) {
                Ok(cmds) => {
                    let status = crate::executor::execute_program(&cmds, state);
                    crate::executor::exit_subshell(state, status)
                }
                Err(_) => std::process::exit(2),
            }
        }
        ForkResult::Parent { child } => {
            state.procsub_pids.push(child.as_raw());
            state.last_bg_pid = Some(child.as_raw() as u32);
            let endpoint = match kind {
                ProcessSubKind::Input => {
                    drop(w);
                    r
                }
                ProcessSubKind::Output => {
                    drop(r);
                    w
                }
            };
            let fd = crate::executor::process_pipe_fd(endpoint)?;
            let path = format!("/dev/fd/{}", fd.as_raw_fd());
            state.procsub_fds.push(Some(fd));
            Ok(path)
        }
    }
}

/// Evaluate `$((...))` to its decimal text. On failure the diagnostic is left
/// in `state.expansion_error`, as for any other expansion error, and `"0"`
/// stands in for the value.
pub fn expand_arithmetic(expr: &str, state: &mut ShellState) -> String {
    match eval_arithmetic(expr, state) {
        Ok(value) => value.to_string(),
        Err(ArithFailure::Expansion) => "0".into(),
        Err(ArithFailure::Eval(message)) => {
            // An unbound name during evaluation has already raised a
            // fatal expansion error. Keep its original recovery mode.
            if state.expansion_error.is_none() {
                state.raise_expansion_error(message, AbortKind::Arithmetic);
            }
            "0".into()
        }
    }
}

/// Why an arithmetic evaluation produced no value.
#[derive(Debug)]
enum ArithFailure {
    /// Expanding the text before evaluation failed (`${x:?}`, a failing
    /// nested `$((...))`). The diagnostic is left in `state.expansion_error`
    /// so the caller reports it like any other expansion error — which bash
    /// treats as fatal even inside `((...))`.
    Expansion,
    /// The expression is malformed or failed while evaluating. The message
    /// names the offending text the way bash does (`1/0: division by 0`).
    Eval(String),
}

/// Expand and evaluate arithmetic text the way `$((...))`, `((...))` and
/// `for ((...))` do: [`expand_arithmetic_text`], then
/// [`evaluate_arithmetic_text`].
fn eval_arithmetic(expr: &str, state: &mut ShellState) -> Result<i64, ArithFailure> {
    let text = expand_arithmetic_text(expr, state).ok_or(ArithFailure::Expansion)?;
    evaluate_arithmetic_text(&text, state).map_err(ArithFailure::Eval)
}

/// Evaluate text that has already been through word expansion, such as the
/// arguments of `let`. Integers are 64-bit and wrap on overflow; `&&`, `||`
/// and `?:` evaluate only the operands they select.
///
/// Bash makes one failure fatal rather than a mere failed expression: an
/// unbound variable under `set -u`. Its diagnostic is also left in
/// `state.expansion_error`, so callers can stop the way they do for any
/// expansion error.
pub fn evaluate_arithmetic_text(text: &str, state: &mut ShellState) -> Result<i64, String> {
    ArithmeticTokens::parse(text).evaluate(state)
}

/// Only the syntax is reusable. Variables, indexed subscripts, assignments
/// and short-circuit decisions must be evaluated against the current shell.
pub(crate) struct ArithmeticTokens<'a> {
    text: &'a str,
    tokens: Vec<ArithToken<'a>>,
}

impl<'a> ArithmeticTokens<'a> {
    pub(crate) fn parse(text: &'a str) -> Self {
        Self {
            text,
            tokens: tokenize_arith(text),
        }
    }

    pub(crate) fn evaluate(&self, state: &mut ShellState) -> Result<i64, String> {
        eval_arith_tokens(self.text, &self.tokens, state).map_err(|error| {
            let message = error.to_string();
            if error.0.fatal {
                state.raise_expansion_error(message.clone(), AbortKind::Unbound);
            }
            message
        })
    }
}

/// How deeply arithmetic evaluation may nest. Parenthesised groups, chains of
/// unary operators, `?:`, assignment chains, `**`, variables whose values are
/// expressions in their own right, and `$((...))` inside the text all count.
/// Bash stops recursive variable evaluation at 1024 levels with "expression
/// recursion level exceeded" (`x=x; $((x))`); the same budget, shared by every
/// form of nesting, keeps hostile input from overflowing the stack.
const MAX_ARITH_DEPTH: usize = 1024;

thread_local! {
    /// Current nesting depth of arithmetic evaluation on this thread. It lives
    /// outside the evaluator because nesting crosses word expansion: an inner
    /// `$((...))` is evaluated by a fresh call from `expand_arithmetic_text`.
    static ARITH_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// One level of arithmetic nesting, released when dropped.
struct ArithDepth;

impl ArithDepth {
    fn enter() -> Result<Self, ArithError> {
        ARITH_DEPTH.with(|depth| {
            if depth.get() >= MAX_ARITH_DEPTH {
                return Err(ArithError::from("expression recursion level exceeded"));
            }
            depth.set(depth.get() + 1);
            Ok(ArithDepth)
        })
    }
}

impl Drop for ArithDepth {
    fn drop(&mut self) {
        ARITH_DEPTH.with(|depth| depth.set(depth.get() - 1));
    }
}

/// Bash's expansion of arithmetic text before evaluating it.
///
/// Parameters, command substitutions and nested `$((...))` expand as inside
/// double quotes, and unquoted double quotes are removed (`$(( "1" + 2 ))` is
/// 3). So `$x` splices text (`x='1+2'; $(($x*2))` is 5) while a bare `x` is
/// later evaluated as a sub-expression of its own (`$((x*2))` is 6). `None`
/// means an expansion failed and left its diagnostic in
/// `state.expansion_error`; bash treats that as fatal even inside `((...))`.
pub fn expand_arithmetic_text<'a>(
    expr: &'a str,
    state: &mut ShellState,
) -> Option<std::borrow::Cow<'a, str>> {
    // Nearly all arithmetic is plain text (`i<10`, `n++`); skip the parse.
    if !expr.contains(['$', '`', '"', '\\']) {
        return Some(std::borrow::Cow::Borrowed(expr));
    }
    let _depth = match ArithDepth::enter() {
        Ok(depth) => depth,
        Err(error) => {
            state.expansion_error = Some(error.within(expr).to_string());
            return None;
        }
    };
    let mut text = String::with_capacity(expr.len());
    for part in crate::parser::parse::parse_arithmetic_parts(expr) {
        let piece = expand_part(&part, state);
        if state.expansion_error.is_some() {
            return None;
        }
        text.push_str(&piece);
    }
    Some(std::borrow::Cow::Owned(text))
}

/// A failed evaluation: the message, and the text bash names in front of it.
/// That is the innermost text being evaluated when evaluation failed — a
/// variable's value that is itself an expression reports against the value
/// (`x=08; $((x))` fails with `08: value too great for base`).
///
/// Boxed so every `Result` handed up the recursive evaluator is one word: in
/// debug builds those slots make up much of the stack each nesting level
/// costs, and nesting is allowed to reach `MAX_ARITH_DEPTH`.
#[derive(Debug)]
struct ArithError(Box<ArithErrorDetail>);

#[derive(Debug)]
struct ArithErrorDetail {
    expression: Option<String>,
    message: String,
    /// Set for an unbound variable under `set -u`, which bash treats as a
    /// fatal expansion error instead of a failed expression.
    fatal: bool,
}

type ArithResult<T = i64> = Result<T, ArithError>;

impl ArithError {
    /// `message`, reported against the text `expression`.
    fn at(expression: &str, message: impl Into<String>) -> Self {
        ArithError(Box::new(ArithErrorDetail {
            expression: Some(expression.trim().to_string()),
            message: message.into(),
            fatal: false,
        }))
    }

    /// `set -u` rejecting a reference to the unset variable `name`.
    fn unbound(name: &str) -> Self {
        let mut error = ArithError::at(name, "unbound variable");
        error.0.fatal = true;
        error
    }

    /// Report against `expression` unless an inner evaluation already named
    /// its own text.
    fn within(mut self, expression: &str) -> Self {
        if self.0.expression.is_none() {
            self.0.expression = Some(expression.trim().to_string());
        }
        self
    }
}

impl From<&str> for ArithError {
    fn from(message: &str) -> Self {
        ArithError::from(message.to_string())
    }
}

impl From<String> for ArithError {
    fn from(message: String) -> Self {
        ArithError(Box::new(ArithErrorDetail {
            expression: None,
            message,
            fatal: false,
        }))
    }
}

impl std::fmt::Display for ArithError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0.expression {
            Some(expression) => write!(f, "{expression}: {}", self.0.message),
            None => f.write_str(&self.0.message),
        }
    }
}

/// Parse and evaluate expanded arithmetic text.
fn eval_arith_text(text: &str, state: &mut ShellState) -> ArithResult {
    eval_arith_tokens(text, &tokenize_arith(text), state)
}

fn eval_arith_tokens(text: &str, tokens: &[ArithToken<'_>], state: &mut ShellState) -> ArithResult {
    // `$(( ))`, `(( ))` and an empty or blank variable all count as 0.
    if tokens.is_empty() {
        return Ok(0);
    }
    let mut parser = ArithParser {
        tokens,
        pos: 0,
        state,
    };
    let result = parser.comma(true).and_then(|value| {
        if parser.pos < tokens.len() {
            Err(parser.trailing_error())
        } else {
            Ok(value)
        }
    });
    result.map_err(|error| error.within(text))
}

/// Parse an integer constant: decimal, `0x` hexadecimal, leading-zero octal,
/// or bash's `base#digits` for bases 2 through 64. Digits run 0-9, a-z, A-Z,
/// `@`, `_`; up to base 36 letters are case-insensitive. Values wrap at 64
/// bits like the operators do. This follows bash's `strlong`, error messages
/// included.
fn parse_arith_literal(text: &str) -> Result<i64, String> {
    let bytes = text.as_bytes();
    let mut base = 10u64;
    let mut explicit_base = false;
    let mut i = 0;
    if bytes.first() == Some(&b'0') {
        if bytes.len() == 1 {
            return Ok(0);
        }
        if matches!(bytes[1], b'x' | b'X') {
            base = 16;
            i = 2;
        } else {
            base = 8;
            i = 1;
        }
        explicit_base = true;
    }
    let mut value = 0u64;
    while i < bytes.len() {
        let c = bytes[i];
        i += 1;
        if c == b'#' {
            if explicit_base {
                return Err("invalid number".into());
            }
            if !(2..=64).contains(&value) {
                return Err("invalid arithmetic base".into());
            }
            base = value;
            value = 0;
            explicit_base = true;
            if !bytes.get(i).copied().is_some_and(is_arith_digit) {
                return Err("invalid integer constant".into());
            }
            continue;
        }
        let digit = match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'z' => c - b'a' + 10,
            b'A'..=b'Z' if base <= 36 => c - b'A' + 10,
            b'A'..=b'Z' => c - b'A' + 36,
            b'@' => 62,
            b'_' => 63,
            _ => return Err("invalid number".into()),
        };
        if u64::from(digit) >= base {
            return Err("value too great for base".into());
        }
        value = value.wrapping_mul(base).wrapping_add(u64::from(digit));
    }
    Ok(value as i64)
}

/// Characters that may follow `base#` in an integer constant.
fn is_arith_digit(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'@' || c == b'_'
}

/// Array indices follow the same radix and wrapping rules as arithmetic
/// expressions. Leave invalid constants to the full evaluator for diagnostics.
pub(crate) fn constant_index(text: &str) -> Option<i64> {
    plain_integer_value(text)?.ok()
}

/// The integer a variable's text holds when it is a plain constant with an
/// optional sign and surrounding blanks — the common case, decided without
/// building an expression. `None` means the text has to be evaluated as an
/// expression of its own.
fn plain_integer_value(text: &str) -> Option<ArithResult> {
    // Arithmetic writes back canonical decimal strings. Read them in one
    // pass, keeping leading-zero literals and base#digits on the general path.
    match text.as_bytes() {
        b"0" => return Some(Ok(0)),
        [b'1'..=b'9', ..] => {
            if let Some(value) = text.bytes().try_fold(0i64, |value, byte| {
                byte.is_ascii_digit()
                    .then(|| value.wrapping_mul(10).wrapping_add(i64::from(byte - b'0')))
            }) {
                return Some(Ok(value));
            }
        }
        _ => {}
    }
    let trimmed = text.trim_matches([' ', '\t', '\n']);
    let (negative, digits) = match trimmed.as_bytes().first() {
        None => return Some(Ok(0)),
        Some(b'-') => (true, &trimmed[1..]),
        Some(b'+') => (false, &trimmed[1..]),
        Some(_) => (false, trimmed),
    };
    let bytes = digits.as_bytes();
    if !bytes.first().is_some_and(u8::is_ascii_digit)
        || !bytes.iter().all(|&c| is_arith_digit(c) || c == b'#')
    {
        return None;
    }
    Some(
        parse_arith_literal(digits)
            .map(|value| {
                if negative {
                    value.wrapping_neg()
                } else {
                    value
                }
            })
            .map_err(|message| ArithError::at(trimmed, message)),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BinaryOp {
    Power,
    Mul,
    Div,
    Rem,
    Add,
    Sub,
    Shl,
    Shr,
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
    BitAnd,
    BitXor,
    BitOr,
    LogicalAnd,
    LogicalOr,
}

impl BinaryOp {
    /// Binding strength from bash's precedence table; higher binds tighter.
    fn precedence(self) -> u8 {
        match self {
            BinaryOp::LogicalOr => 1,
            BinaryOp::LogicalAnd => 2,
            BinaryOp::BitOr => 3,
            BinaryOp::BitXor => 4,
            BinaryOp::BitAnd => 5,
            BinaryOp::Eq | BinaryOp::Ne => 6,
            BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => 7,
            BinaryOp::Shl | BinaryOp::Shr => 8,
            BinaryOp::Add | BinaryOp::Sub => 9,
            BinaryOp::Mul | BinaryOp::Div | BinaryOp::Rem => 10,
            BinaryOp::Power => 11,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ArithToken<'a> {
    Num(i64),
    /// A malformed integer constant or subscript: its text and the problem.
    /// Like bash, the error is raised when the parser reaches it, even inside
    /// a skipped branch.
    BadLiteral {
        text: &'a str,
        message: String,
    },
    /// A character that is no part of arithmetic syntax (`@`, `'`, `$`).
    BadChar,
    /// A variable or array element: the name and the unevaluated subscript.
    Var(&'a str, Option<&'a str>),
    /// A binary operator; `+` and `-` double as the unary operators.
    Binary(BinaryOp),
    /// `=` (`None`) or a compound assignment such as `+=` or `<<=`.
    Assign(Option<BinaryOp>),
    /// `++` (1) or `--` (-1) before an operand.
    Prefix(i64),
    /// `++` (1) or `--` (-1) after an operand.
    Postfix(i64),
    Not,
    BitNot,
    Question,
    Colon,
    Comma,
    LParen,
    RParen,
}

fn tokenize_arith(text: &str) -> Vec<ArithToken<'_>> {
    let bytes = text.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        let next = bytes.get(i + 1).copied();
        let (token, width) = match c {
            b' ' | b'\t' | b'\n' => {
                i += 1;
                continue;
            }
            b'\\' if next == Some(b'\n') => {
                i += 2;
                continue;
            }
            b'0'..=b'9' => {
                // Bash reads the longest run of constant characters and only
                // then validates it, so `12abc` is one bad constant.
                let len = bytes[i..]
                    .iter()
                    .take_while(|&&b| is_arith_digit(b) || b == b'#')
                    .count();
                let token = match parse_arith_literal(&text[i..i + len]) {
                    Ok(value) => ArithToken::Num(value),
                    Err(message) => ArithToken::BadLiteral {
                        text: &text[i..i + len],
                        message,
                    },
                };
                (token, len)
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                let name_len = bytes[i..]
                    .iter()
                    .take_while(|b| b.is_ascii_alphanumeric() || **b == b'_')
                    .count();
                let name = &text[i..i + name_len];
                if bytes.get(i + name_len) != Some(&b'[') {
                    (ArithToken::Var(name, None), name_len)
                } else {
                    let open = i + name_len;
                    match closing_bracket(&bytes[open..]) {
                        Some(close) => (
                            ArithToken::Var(name, Some(&text[open + 1..open + close])),
                            name_len + close + 1,
                        ),
                        None => (
                            ArithToken::BadLiteral {
                                text: text[i..].trim_end(),
                                message: "bad array subscript".into(),
                            },
                            bytes.len() - i,
                        ),
                    }
                }
            }
            b'+' | b'-' => {
                let (op, delta) = if c == b'+' {
                    (BinaryOp::Add, 1)
                } else {
                    (BinaryOp::Sub, -1)
                };
                if next == Some(c) {
                    // Bash's reading of a doubled sign: after a variable it is
                    // a postfix step; before a name a prefix step; otherwise
                    // two signs, so `--5` is 5 and `1--1` is 2.
                    if matches!(tokens.last(), Some(ArithToken::Var(..))) {
                        (ArithToken::Postfix(delta), 2)
                    } else if starts_with_name(&bytes[i + 2..]) {
                        (ArithToken::Prefix(delta), 2)
                    } else {
                        (ArithToken::Binary(op), 1)
                    }
                } else if next == Some(b'=') {
                    (ArithToken::Assign(Some(op)), 2)
                } else {
                    (ArithToken::Binary(op), 1)
                }
            }
            b'*' => match next {
                Some(b'*') => (ArithToken::Binary(BinaryOp::Power), 2),
                Some(b'=') => (ArithToken::Assign(Some(BinaryOp::Mul)), 2),
                _ => (ArithToken::Binary(BinaryOp::Mul), 1),
            },
            b'/' | b'%' | b'&' | b'^' | b'|' => {
                let op = match c {
                    b'/' => BinaryOp::Div,
                    b'%' => BinaryOp::Rem,
                    b'&' => BinaryOp::BitAnd,
                    b'^' => BinaryOp::BitXor,
                    _ => BinaryOp::BitOr,
                };
                match next {
                    Some(b'&') if c == b'&' => (ArithToken::Binary(BinaryOp::LogicalAnd), 2),
                    Some(b'|') if c == b'|' => (ArithToken::Binary(BinaryOp::LogicalOr), 2),
                    Some(b'=') => (ArithToken::Assign(Some(op)), 2),
                    _ => (ArithToken::Binary(op), 1),
                }
            }
            b'<' | b'>' => {
                let (shift, strict, or_equal) = if c == b'<' {
                    (BinaryOp::Shl, BinaryOp::Lt, BinaryOp::Le)
                } else {
                    (BinaryOp::Shr, BinaryOp::Gt, BinaryOp::Ge)
                };
                match next {
                    Some(n) if n == c => {
                        if bytes.get(i + 2) == Some(&b'=') {
                            (ArithToken::Assign(Some(shift)), 3)
                        } else {
                            (ArithToken::Binary(shift), 2)
                        }
                    }
                    Some(b'=') => (ArithToken::Binary(or_equal), 2),
                    _ => (ArithToken::Binary(strict), 1),
                }
            }
            b'=' => match next {
                Some(b'=') => (ArithToken::Binary(BinaryOp::Eq), 2),
                _ => (ArithToken::Assign(None), 1),
            },
            b'!' => match next {
                Some(b'=') => (ArithToken::Binary(BinaryOp::Ne), 2),
                _ => (ArithToken::Not, 1),
            },
            b'~' => (ArithToken::BitNot, 1),
            b'?' => (ArithToken::Question, 1),
            b':' => (ArithToken::Colon, 1),
            b',' => (ArithToken::Comma, 1),
            b'(' => (ArithToken::LParen, 1),
            b')' => (ArithToken::RParen, 1),
            _ => {
                let width = text[i..].chars().next().map_or(1, char::len_utf8);
                (ArithToken::BadChar, width)
            }
        };
        tokens.push(token);
        i += width;
    }
    tokens
}

/// Offset of the `]` closing the `[` at the start of `bytes`, counting nested
/// brackets (`a[b[1]]`).
fn closing_bracket(bytes: &[u8]) -> Option<usize> {
    let mut depth = 0usize;
    for (offset, &b) in bytes.iter().enumerate() {
        match b {
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(offset);
                }
            }
            _ => {}
        }
    }
    None
}

/// Does a variable name start here, after optional blanks?
fn starts_with_name(bytes: &[u8]) -> bool {
    bytes
        .iter()
        .find(|b| !matches!(b, b' ' | b'\t' | b'\n'))
        .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
}

/// Apply a binary operator with bash's 64-bit wrapping semantics. `evaluate`
/// is false inside a skipped branch, where division by zero is not an error.
fn apply_binary(op: BinaryOp, left: i64, right: i64, evaluate: bool) -> ArithResult {
    Ok(match op {
        BinaryOp::Power => {
            // Bash rejects a negative exponent even in a skipped branch.
            if right < 0 {
                return Err("exponent less than 0".into());
            }
            wrapping_pow(left, right as u64)
        }
        BinaryOp::Mul => left.wrapping_mul(right),
        BinaryOp::Div | BinaryOp::Rem if right == 0 => {
            if evaluate {
                return Err("division by 0".into());
            }
            0
        }
        BinaryOp::Div => left.wrapping_div(right),
        BinaryOp::Rem => left.wrapping_rem(right),
        BinaryOp::Add => left.wrapping_add(right),
        BinaryOp::Sub => left.wrapping_sub(right),
        // The count is masked to the operand width, as bash does on x86-64.
        BinaryOp::Shl => left.wrapping_shl(right as u32),
        BinaryOp::Shr => left.wrapping_shr(right as u32),
        BinaryOp::Lt => i64::from(left < right),
        BinaryOp::Le => i64::from(left <= right),
        BinaryOp::Gt => i64::from(left > right),
        BinaryOp::Ge => i64::from(left >= right),
        BinaryOp::Eq => i64::from(left == right),
        BinaryOp::Ne => i64::from(left != right),
        BinaryOp::BitAnd => left & right,
        BinaryOp::BitXor => left ^ right,
        BinaryOp::BitOr => left | right,
        BinaryOp::LogicalAnd => i64::from(left != 0 && right != 0),
        BinaryOp::LogicalOr => i64::from(left != 0 || right != 0),
    })
}

/// Exponentiation by squaring with wrapping multiplication; at most 64 rounds
/// whatever the exponent.
fn wrapping_pow(mut base: i64, mut exponent: u64) -> i64 {
    let mut result = 1i64;
    while exponent != 0 {
        if exponent & 1 == 1 {
            result = result.wrapping_mul(base);
        }
        exponent >>= 1;
        base = base.wrapping_mul(base);
    }
    result
}

/// A variable or array element an expression reads or assigns, with its
/// subscript already resolved to the key it addresses.
struct ArithTarget<'t> {
    name: &'t str,
    key: Option<String>,
}

/// What a variable holds, as far as arithmetic is concerned.
enum ArithValue {
    Number(i64),
    /// Text that has to be evaluated as an expression of its own.
    Expression(String),
}

impl ArithValue {
    fn from_text(text: Cow<'_, str>) -> ArithResult<Self> {
        match plain_integer_value(&text) {
            Some(result) => result.map(Self::Number),
            None => Ok(Self::Expression(text.into_owned())),
        }
    }
}

/// Recursive-descent evaluator over arithmetic tokens. Evaluation happens
/// during parsing; `evaluate` is false inside a branch that `&&`, `||` or `?:`
/// skip, so the branch is still parsed (and syntax errors still surface) but
/// reads, assignments and division checks do not happen.
///
/// Every path that can recurse without bound takes an `ArithDepth`, and work
/// that does not recurse lives in helpers off the recursive path, keeping the
/// stack each nesting level costs small.
struct ArithParser<'t, 's> {
    tokens: &'t [ArithToken<'t>],
    pos: usize,
    state: &'s mut ShellState,
}

impl<'t> ArithParser<'t, '_> {
    fn eat(&mut self, token: &ArithToken<'_>) -> bool {
        if self.tokens.get(self.pos) == Some(token) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    /// `expr, expr, ...` — the value of the last.
    fn comma(&mut self, evaluate: bool) -> ArithResult {
        let mut value = self.assignment(evaluate)?;
        while self.eat(&ArithToken::Comma) {
            value = self.assignment(evaluate)?;
        }
        Ok(value)
    }

    /// `lvalue = expr` and `lvalue op= expr` (right-associative), or a
    /// conditional expression.
    fn assignment(&mut self, evaluate: bool) -> ArithResult {
        let tokens = self.tokens;
        let (Some(ArithToken::Var(name, subscript)), Some(&ArithToken::Assign(op))) =
            (tokens.get(self.pos), tokens.get(self.pos + 1))
        else {
            return self.ternary(evaluate);
        };
        self.pos += 2;
        let _depth = ArithDepth::enter()?;
        // Bash resolves the target and reads its old value before the right
        // side runs: `x=1; ((x += x++))` leaves 2.
        let target = self.target(name, *subscript, evaluate)?;
        let current = match op {
            Some(_) if evaluate => self.read(&target)?,
            _ => 0,
        };
        let right = self.assignment(evaluate)?;
        let value = match op {
            Some(op) => apply_binary(op, current, right, evaluate)?,
            None => right,
        };
        if evaluate {
            self.write(&target, value)?;
        }
        Ok(value)
    }

    /// `cond ? expr : cond-expr`; only the selected branch is evaluated.
    fn ternary(&mut self, evaluate: bool) -> ArithResult {
        let condition = self.binary(1, evaluate)?;
        if !self.eat(&ArithToken::Question) {
            return Ok(condition);
        }
        let _depth = ArithDepth::enter()?;
        let when_true = self.comma(evaluate && condition != 0)?;
        if !self.eat(&ArithToken::Colon) {
            return Err("`:' expected for conditional expression".into());
        }
        let when_false = self.ternary(evaluate && condition == 0)?;
        Ok(if condition != 0 {
            when_true
        } else {
            when_false
        })
    }

    /// Binary operators by precedence climbing. Every operator is
    /// left-associative except `**`; `&&` and `||` short-circuit.
    fn binary(&mut self, min_precedence: u8, evaluate: bool) -> ArithResult {
        let mut left = self.unary(evaluate)?;
        while let Some(&ArithToken::Binary(op)) = self.tokens.get(self.pos) {
            let precedence = op.precedence();
            if precedence < min_precedence {
                break;
            }
            self.pos += 1;
            let (right_precedence, right_evaluates) = match op {
                BinaryOp::Power => (precedence, evaluate),
                BinaryOp::LogicalAnd => (precedence + 1, evaluate && left != 0),
                BinaryOp::LogicalOr => (precedence + 1, evaluate && left == 0),
                _ => (precedence + 1, evaluate),
            };
            let right = {
                let _depth = ArithDepth::enter()?;
                self.binary(right_precedence, right_evaluates)?
            };
            left = apply_binary(op, left, right, evaluate)?;
        }
        Ok(left)
    }

    /// Prefix operators. They bind tighter than `**`, so `-2**2` is 4.
    fn unary(&mut self, evaluate: bool) -> ArithResult {
        let apply: fn(i64) -> i64 = match self.tokens.get(self.pos) {
            Some(ArithToken::Binary(BinaryOp::Sub)) => i64::wrapping_neg,
            Some(ArithToken::Binary(BinaryOp::Add)) => |value| value,
            Some(ArithToken::Not) => |value| i64::from(value == 0),
            Some(ArithToken::BitNot) => |value| !value,
            Some(&ArithToken::Prefix(delta)) => return self.prefix_step(delta, evaluate),
            _ => return self.operand(evaluate),
        };
        self.pos += 1;
        let _depth = ArithDepth::enter()?;
        Ok(apply(self.unary(evaluate)?))
    }

    /// A constant, a parenthesised expression, or a variable.
    fn operand(&mut self, evaluate: bool) -> ArithResult {
        match self.tokens.get(self.pos) {
            Some(&ArithToken::Num(value)) => {
                self.pos += 1;
                Ok(value)
            }
            Some(ArithToken::LParen) => {
                self.pos += 1;
                let _depth = ArithDepth::enter()?;
                let value = self.comma(evaluate)?;
                if self.eat(&ArithToken::RParen) {
                    Ok(value)
                } else if self.pos < self.tokens.len() {
                    Err(self.trailing_error())
                } else {
                    Err("missing `)'".into())
                }
            }
            Some(ArithToken::Var(..)) => self.variable(evaluate),
            _ => Err(self.operand_error()),
        }
    }

    /// `++name` / `--name`: step the variable, yielding the new value.
    fn prefix_step(&mut self, delta: i64, evaluate: bool) -> ArithResult {
        self.pos += 1;
        let tokens = self.tokens;
        let Some(ArithToken::Var(name, subscript)) = tokens.get(self.pos) else {
            return Err(self.operand_error());
        };
        self.pos += 1;
        let target = self.target(name, *subscript, evaluate)?;
        if !evaluate {
            return Ok(0);
        }
        let value = self.read(&target)?.wrapping_add(delta);
        self.write(&target, value)?;
        Ok(value)
    }

    /// A variable operand, with an optional postfix `++`/`--` that yields the
    /// old value.
    fn variable(&mut self, evaluate: bool) -> ArithResult {
        let tokens = self.tokens;
        let Some(ArithToken::Var(name, subscript)) = tokens.get(self.pos) else {
            return Err(self.operand_error());
        };
        self.pos += 1;
        let target = self.target(name, *subscript, evaluate)?;
        let step = match tokens.get(self.pos) {
            Some(&ArithToken::Postfix(delta)) => {
                self.pos += 1;
                Some(delta)
            }
            _ => None,
        };
        if !evaluate {
            return Ok(0);
        }
        let value = self.read(&target)?;
        if let Some(delta) = step {
            self.write(&target, value.wrapping_add(delta))?;
        }
        Ok(value)
    }

    /// The error for a token found where an operand belongs.
    fn operand_error(&self) -> ArithError {
        match self.tokens.get(self.pos) {
            Some(ArithToken::BadLiteral { text, message }) => ArithError::at(text, message.clone()),
            _ => "syntax error: operand expected".into(),
        }
    }

    /// The error for a token left over where an operator or the end belongs.
    fn trailing_error(&self) -> ArithError {
        match self.tokens.get(self.pos) {
            Some(ArithToken::BadChar) => "syntax error: invalid arithmetic operator".into(),
            _ => "syntax error in expression".into(),
        }
    }

    /// Resolve `name` or `name[subscript]`. An indexed subscript is itself an
    /// arithmetic expression; an associative one is the key text. Inside a
    /// skipped branch the subscript is not evaluated at all, as in bash
    /// (`0 && a[i++]` leaves `i` alone).
    fn target(
        &mut self,
        name: &'t str,
        subscript: Option<&'t str>,
        evaluate: bool,
    ) -> ArithResult<ArithTarget<'t>> {
        let key = match subscript {
            Some(subscript) if evaluate => {
                if subscript.is_empty() || subscript == "@" || subscript == "*" {
                    let reference = format!("{name}[{subscript}]");
                    return Err(ArithError::at(&reference, "bad array subscript"));
                }
                if self.state.is_assoc(name) {
                    Some(subscript.to_string())
                } else {
                    let _depth = ArithDepth::enter()?;
                    Some(eval_arith_text(subscript, self.state)?.to_string())
                }
            }
            _ => None,
        };
        Ok(ArithTarget { name, key })
    }

    /// The numeric value of a variable or element. Unset and empty count as 0;
    /// text that is not a plain integer is evaluated as an expression in its
    /// own right, so `a=b; b=3; $((a+1))` is 4 and `a='b=5'; $((a))` assigns.
    fn read(&mut self, target: &ArithTarget<'_>) -> ArithResult {
        match self.lookup(target)? {
            ArithValue::Number(value) => Ok(value),
            ArithValue::Expression(text) => {
                let _depth = ArithDepth::enter().map_err(|error| error.within(target.name))?;
                eval_arith_text(&text, self.state)
            }
        }
    }

    fn lookup(&self, target: &ArithTarget<'_>) -> ArithResult<ArithValue> {
        let state = &*self.state;
        let name = target.name;
        let text = if let Some(key) = &target.key {
            state
                .get_array_element(name, key)
                .map(Cow::Owned)
                .or_else(|| {
                    // A scalar is a one-element array: `x=5; $((x[0]))` is 5.
                    (key == "0" && !state.is_array(name))
                        .then(|| state.get_var(name).map(Cow::Borrowed))
                        .flatten()
                })
        } else {
            // Look up an ordinary binding once. Bare arrays use element zero
            // even for a nameref. A missing element remains zero under
            // nounset, unlike an unset scalar.
            let binding = state.find_variable(name);
            let reference = binding.is_some_and(|v| v.attrs.contains(VarAttrs::NAMEREF));
            let resolved = if reference {
                state.resolved_variable(name)
            } else {
                binding
            };
            if let Some(array) = resolved.filter(|v| v.is_array()) {
                array.scalar_value().map(Cow::Borrowed)
            } else {
                // Keep subscripted references and computed shell parameters
                // on the ordinary expansion path.
                let value = if reference || state.is_dynamic_var(name) {
                    state.var_value(name)
                } else {
                    state
                        .call_stack
                        .dynamic_var(name)
                        .or_else(|| binding.and_then(|v| v.scalar_value()))
                        .map(Cow::Borrowed)
                };
                if value.is_none() && state.shell_opts.nounset {
                    return Err(ArithError::unbound(name));
                }
                value
            }
        };
        text.map_or(Ok(ArithValue::Number(0)), ArithValue::from_text)
    }

    fn write(&mut self, target: &ArithTarget<'_>, value: i64) -> ArithResult<()> {
        if target.key.is_none() && self.state.try_store_arithmetic_scalar(target.name, value) {
            return Ok(());
        }
        self.state
            .assign_arithmetic(target.name, target.key.as_deref(), &value.to_string())
            .map_err(|(message, kind)| {
                let mut error = match message.split_once(": ") {
                    Some((name, detail)) => ArithError::at(name, detail),
                    None => ArithError::from(message),
                };
                error.0.fatal = kind == AbortKind::Unbound;
                error
            })
    }
}

/// Does this field contain a glob metacharacter that quoting left eligible?
///
/// This replaced a predicate that re-scanned the *expanded* text for `'`, `"`
/// and `\` to guess which metacharacters had been quoted. That guess is not
/// recoverable — the parser consumed the real quotes long before — so it was
/// wrong in both directions: `echo '*'` globbed, while a filename holding an
/// apostrophe (`$x*` where `x="it's"`) stopped globbing altogether.
fn field_contains_glob(field: &Field) -> bool {
    field.text.char_indices().any(|(byte_pos, c)| {
        matches!(c, '*' | '?' | '[') && field.globbable.get(byte_pos).copied().unwrap_or(false)
    })
}

/// The glob crate only understands plain bracket ranges. Use jsh's
/// component matcher when a nested [:name:] can be active.
fn has_named_class(text: &str, globbable: &[bool]) -> bool {
    text.match_indices("[:")
        .any(|(i, _)| globbable[i] && text[..i].match_indices('[').any(|(j, _)| globbable[j]))
}

fn shell_pattern_for(
    text: &str,
    globbable: &[bool],
    state: &ShellState,
) -> crate::glob_match::CompiledPattern {
    use crate::glob_match::{push_pattern_literal, CompiledPattern, MatchOptions};

    let mut pattern = String::with_capacity(text.len());
    for (offset, c) in text.char_indices() {
        if globbable[offset] {
            pattern.push(c);
        } else {
            push_pattern_literal(&mut pattern, c);
        }
    }
    CompiledPattern::new(
        &pattern,
        MatchOptions {
            extglob: state.shell_opts.extglob,
            nocase: state.shell_opts.nocaseglob,
        },
    )
}

/// Resolve a shell pathname pattern, then match its final component.
fn shell_glob_paths(
    field: &Field,
    file_start: usize,
    state: &ShellState,
    options: glob::MatchOptions,
) -> Option<Vec<String>> {
    let (end, extended) = if state.shell_opts.extglob {
        extglob_component_end(field, file_start)
    } else {
        (field.text.trim_end_matches('/').len(), false)
    };
    let text = &field.text[file_start..end];
    let kind = pathname_component_kind(text, &field.globbable[file_start..end], extended, state)?;
    let (prefixes, _) = pathname_prefixes(field, &field.text[..file_start], state, options, false)?;
    let directories_only = end != field.text.len();
    let separator = if directories_only { "/" } else { "" };
    let dot_filter = GlobDotFilter::new("", state);
    let mut results = Vec::new();
    for prefix in prefixes {
        if matches!(kind, PathnameComponentKind::Literal) {
            let path = format!("{prefix}{text}{separator}");
            let exists = if directories_only {
                std::path::Path::new(&path).is_dir()
            } else {
                std::fs::symlink_metadata(&path).is_ok()
            };
            if exists {
                results.push(path);
            }
        } else {
            results.extend(
                matched_path_names(&prefix, &kind, &dot_filter, options, directories_only)
                    .map(|name| format!("{prefix}{name}{separator}")),
            );
        }
    }
    Some(results)
}

/// Find the last nonempty pathname component of an extended glob.
fn extglob_file_start(field: &Field) -> Option<usize> {
    let mut found_group = false;
    let mut start = 0;
    let mut file_start = 0;
    loop {
        let (end, component_group) = extglob_component_end(field, start);
        found_group |= component_group;
        if end != start {
            file_start = start;
        }
        if end == field.text.len() {
            return found_group.then_some(file_start);
        }
        start = end + 1;
    }
}

/// Scan one pathname component, skipping separators inside an active group.
fn extglob_component_end(field: &Field, start: usize) -> (usize, bool) {
    let mut found_group = false;
    let mut depth = 0;
    let mut previous = None;
    for (offset, c) in field.text[start..].char_indices() {
        let offset = start + offset;
        if c == '/' && depth == 0 {
            return (offset, found_group);
        }
        let active = field.globbable[offset] && previous != Some('\\');
        if active {
            match c {
                '(' if depth > 0 || matches!(previous, Some('!' | '?' | '*' | '+' | '@')) => {
                    found_group = true;
                    depth += 1;
                }
                ')' if depth > 0 => depth -= 1,
                _ => {}
            }
        }
        previous = active.then_some(c);
    }
    (field.text.len(), found_group)
}

/// Expand all words in a command, performing word splitting on the results.
pub fn expand_words(words: &[Word], state: &mut ShellState) -> Vec<String> {
    state.expansion_error = None;
    let mut result = Vec::with_capacity(words.len());
    for word in words {
        expand_word_into(word, state, &mut result);
        if state.expansion_error.is_some() {
            break;
        }
    }
    result
}

/// Expand the words of a `[[ ]]` conditional: one operand per word, always.
///
/// Bash performs neither word splitting nor pathname expansion inside `[[ ]]`,
/// and that is not a nicety. Splitting made `[[ $v == x ]]` read `$v`'s second
/// field as the operator; globbing replaced the pattern in `[[ $f == *.rs ]]`
/// with whatever the directory happened to hold; and dropping the empty field
/// of an unset parameter turned `[[ -n ${ZSH_VERSION-} ]]` into the one-operand
/// test `[[ -n ]]`, which is true — so every bash script that branches on
/// "am I zsh?" took the zsh branch.
///
/// The right operand of `==`, `=`, `!=` and `=~` is a pattern, and in a pattern
/// quoting matters after expansion: `[[ $x == "a*" ]]` compares literally while
/// `[[ $x == a* ]]` globs, and a quoted `=~` operand (or quoted part of one) is
/// a literal string inside the regex. Quote characters are gone by the time the
/// evaluator sees the operands, so the quoted characters are made literal here,
/// where the parts are still known: glob metacharacters are escaped as in
/// `case` and regex text goes through
/// `regex::escape`. The evaluator therefore always treats these operands as
/// patterns.
pub fn expand_conditional_words(words: &[Word], state: &mut ShellState) -> Vec<String> {
    state.expansion_error = None;
    let mut result = Vec::new();
    for (index, word) in words.iter().enumerate() {
        // words[0] is `[[`, so an operator needs index 2 or later to have a
        // left operand.
        let operator =
            index
                .checked_sub(1)
                .filter(|&i| i > 1)
                .and_then(|i| match words[i].as_slice() {
                    [WordPart::Literal(op)] => Some(op.as_str()),
                    _ => None,
                });
        result.push(expand_conditional_operand(word, operator, state));
        if state.expansion_error.is_some() {
            break;
        }
    }
    result
}

/// Expand one selected operand. An operator must be literal shell syntax.
/// Only the right side of a pattern comparison needs quote-aware escaping.
pub(crate) fn expand_conditional_operand(
    word: &Word,
    operator: Option<&str>,
    state: &mut ShellState,
) -> String {
    let regex = match operator {
        Some("==" | "=" | "!=") => false,
        Some("=~") => true,
        _ => return expand_word_to_string(word, state),
    };
    let mut pattern = String::new();
    for part in word {
        if matches!(
            part,
            WordPart::Escaped(_)
                | WordPart::SingleQuoted(_)
                | WordPart::DoubleQuoted(_)
                | WordPart::Interpolated(_)
        ) {
            let text = expand_part(part, state);
            if regex {
                pattern.push_str(&regex::escape(&text));
            } else {
                // Bash quotes every character in a quoted portion of
                // the pattern, including ordinary letters in xtrace.
                for c in text.chars() {
                    pattern.push('\\');
                    pattern.push(c);
                }
            }
        } else if regex {
            pattern.push_str(&expand_part(part, state));
        } else {
            push_pattern_part(part, state, false, &mut pattern);
        }
        if state.expansion_error.is_some() {
            break;
        }
    }
    pattern
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extglob_directory_offsets_follow_utf8_boundaries() {
        for (prefix, pattern) in [("中文/", "@(a|b)"), ("中文/子目录/", "@(a/b|c)")] {
            let mut field = Field::new();
            field.push_str(prefix, false);
            field.push_str(pattern, true);
            assert_eq!(extglob_file_start(&field), Some(prefix.len()));
        }
    }

    #[test]
    fn malformed_subscripts_are_bad_substitutions() {
        for body in ["a[", "a[}", "a[0", "a[]", "#a[", "!a[", "arr[0"] {
            assert!(subscript_is_malformed(body), "should be rejected: {body}");
        }
        // Well-formed bodies, and bodies where `[` opens a glob bracket
        // expression inside a pattern operator rather than a subscript.
        for body in [
            "a",
            "a[0]",
            "a[@]",
            "a[*]",
            "#a[@]",
            "!a[@]",
            "v#[a-z]",
            "v%[0-9]",
            "v/[abc]/x",
            "#",
            "!",
            "?",
            "@",
            "*",
            "1",
            "a[@]:1:2",
            "a[i+1]",
        ] {
            assert!(!subscript_is_malformed(body), "should be accepted: {body}");
        }
    }

    #[test]
    fn plain_parameter_names() {
        use crate::environment::is_valid_identifier;
        assert!(is_valid_identifier("a"));
        assert!(is_valid_identifier("_x9"));
        for name in ["", "9a", "v#", "a-b"] {
            assert!(!is_valid_identifier(name));
        }
    }

    /// `{9223372036854775806..9223372036854775807}` used to abort the shell with
    /// "attempt to add with overflow", and an `i64::MIN`/`i32::MIN` step used to
    /// abort it inside `abs()`.
    #[test]
    fn brace_ranges_saturate_instead_of_overflowing() {
        assert_eq!(
            expand_brace_range("9223372036854775806", "9223372036854775807", None),
            vec!["9223372036854775806", "9223372036854775807"]
        );
        assert_eq!(
            expand_brace_range("-9223372036854775807", "-9223372036854775808", None),
            vec!["-9223372036854775807", "-9223372036854775808"]
        );
        assert_eq!(
            expand_brace_range("1", "3", Some("9223372036854775807")),
            vec!["1"]
        );
        assert_eq!(
            expand_brace_range("1", "9", Some("-9223372036854775808")),
            vec!["1"]
        );
        assert_eq!(expand_brace_range("a", "z", Some("-2147483648")), vec!["a"]);
        // The ordinary cases still behave.
        assert_eq!(
            expand_brace_range("1", "5", None),
            vec!["1", "2", "3", "4", "5"]
        );
        assert_eq!(
            expand_brace_range("5", "1", None),
            vec!["5", "4", "3", "2", "1"]
        );
        assert_eq!(
            expand_brace_range("1", "10", Some("3")),
            vec!["1", "4", "7", "10"]
        );
        assert_eq!(
            expand_brace_range("a", "e", None),
            vec!["a", "b", "c", "d", "e"]
        );
        assert_eq!(
            expand_brace_range("e", "a", None),
            vec!["e", "d", "c", "b", "a"]
        );
        // Bash reads a zero step as 1: `{1..3..0}` is `1 2 3`.
        assert_eq!(expand_brace_range("1", "3", Some("0")), vec!["1", "2", "3"]);
        assert_eq!(expand_brace_range("a", "c", Some("0")), vec!["a", "b", "c"]);
    }

    /// Zero-padded ends pad every term to the wider end, sign included.
    #[test]
    fn brace_ranges_pad_like_bash() {
        assert_eq!(
            expand_brace_range("08", "11", None),
            vec!["08", "09", "10", "11"]
        );
        assert_eq!(
            expand_brace_range("-05", "1", None),
            vec!["-05", "-04", "-03", "-02", "-01", "000", "001"]
        );
        assert_eq!(
            expand_brace_range("-1", "02", None),
            vec!["-1", "00", "01", "02"]
        );
        assert_eq!(expand_brace_range("-2", "0", None), vec!["-2", "-1", "0"]);
    }

    #[test]
    fn arithmetic_constants_follow_bash() {
        for (text, value) in [
            ("0", 0),
            ("017", 15),
            ("0x1F", 31),
            ("0X1f", 31),
            ("0x", 0),
            ("2#101", 5),
            ("36#z", 35),
            ("36#Z", 35),
            ("64#z", 35),
            ("64#Z", 61),
            ("64#@", 62),
            ("64#_", 63),
            ("10#010", 10),
            ("9223372036854775808", i64::MIN),
            ("0xffffffffffffffff", -1),
        ] {
            assert_eq!(parse_arith_literal(text), Ok(value), "{text}");
        }
        for (text, message) in [
            ("08", "value too great for base"),
            ("1e3", "value too great for base"),
            ("2#102", "value too great for base"),
            ("0x1G", "value too great for base"),
            ("65#1", "invalid arithmetic base"),
            ("1#1", "invalid arithmetic base"),
            ("16#", "invalid integer constant"),
            ("2##1", "invalid integer constant"),
            ("0#5", "invalid number"),
            ("2#1#1", "invalid number"),
        ] {
            assert_eq!(parse_arith_literal(text), Err(message.into()), "{text}");
        }
    }

    /// A doubled sign is a postfix step after a variable, a prefix step before
    /// a name, and otherwise two signs: bash reads `--5` as 5 and `1--1` as 2.
    #[test]
    fn doubled_signs_tokenize_like_bash() {
        use ArithToken::{Assign, Binary, Num, Postfix, Prefix, Var};
        let var = |name: &'static str| Var(name, None);
        assert_eq!(tokenize_arith("x++"), [var("x"), Postfix(1)]);
        assert_eq!(tokenize_arith("x ++"), [var("x"), Postfix(1)]);
        assert_eq!(tokenize_arith("-- x"), [Prefix(-1), var("x")]);
        assert_eq!(
            tokenize_arith("--5"),
            [Binary(BinaryOp::Sub), Binary(BinaryOp::Sub), Num(5)]
        );
        assert_eq!(
            tokenize_arith("1--1"),
            [Num(1), Binary(BinaryOp::Sub), Binary(BinaryOp::Sub), Num(1)]
        );
        assert_eq!(
            tokenize_arith("a+++b"),
            [var("a"), Postfix(1), Binary(BinaryOp::Add), var("b")]
        );
        assert_eq!(
            tokenize_arith("a[i+1]--"),
            [Var("a", Some("i+1")), Postfix(-1)]
        );
        assert_eq!(
            tokenize_arith("x<<=2**3"),
            [
                var("x"),
                Assign(Some(BinaryOp::Shl)),
                Num(2),
                Binary(BinaryOp::Power),
                Num(3)
            ]
        );
    }

    #[test]
    fn malformed_tokens_are_kept_for_the_parser_to_report() {
        assert_eq!(
            tokenize_arith("a[1 + 2"),
            [ArithToken::BadLiteral {
                text: "a[1 + 2",
                message: "bad array subscript".into(),
            }]
        );
        assert_eq!(
            tokenize_arith("1 @ é"),
            [ArithToken::Num(1), ArithToken::BadChar, ArithToken::BadChar]
        );
    }

    #[test]
    fn plain_integer_values_skip_expression_evaluation() {
        let value = |text: &str| plain_integer_value(text).map(|result| result.ok());
        assert_eq!(value(""), Some(Some(0)));
        assert_eq!(value(" 42 "), Some(Some(42)));
        assert_eq!(value("-010"), Some(Some(-8)));
        assert_eq!(value("+0x10"), Some(Some(16)));
        assert_eq!(value("08"), Some(None));
        assert_eq!(value("1+2"), None);
        assert_eq!(value("b"), None);
        assert_eq!(value("- 3"), None);
    }

    #[test]
    fn wrapping_pow_wraps_like_repeated_multiplication() {
        assert_eq!(wrapping_pow(2, 10), 1024);
        assert_eq!(wrapping_pow(2, 63), i64::MIN);
        assert_eq!(wrapping_pow(2, 64), 0);
        assert_eq!(wrapping_pow(3, 40), 3i64.wrapping_pow(40));
        assert_eq!(wrapping_pow(-1, u64::MAX), -1);
        assert_eq!(wrapping_pow(0, 0), 1);
    }
}
