//! `${...}` parameter expansion: the parameter forms (`name`, `name[sub]`,
//! positional and special parameters, `${#...}`, `${!...}`) and every
//! operator bash applies to them, element by element for `@`/`*` lists.

use crate::environment::{AbortKind, ShellState};
use crate::glob_match::{CompiledPattern, MatchOptions};
use crate::parser::ast::{Word, WordPart};
use crate::parser::lexer::matching_subscript_end;
use crate::variables::{
    array_assignment_body, double_quote_value, quote_assoc_key, single_quote_value, VarValue,
    Variable,
};

use super::{
    expand_arithmetic, expand_pattern_word, expand_subscript_text, expand_word_to_string,
    ifs_first, parameter_value, FieldContext,
};

/// What a `${...}` expansion produced.
pub(super) enum ParamResult {
    /// An unset parameter: no text at all.
    Unset,
    Scalar(String),
    /// One value per element: `$@`, `${a[@]}`, `${!a[@]}`, `${@/x/y}`, ...
    /// `star` marks the `*` forms, which a quoted context joins with the
    /// first character of IFS.
    List {
        items: Vec<String>,
        star: bool,
    },
    /// The source of a `${x:-word}`-style operand. The caller's quoting
    /// context determines whether its unquoted characters can be split.
    Word(String),
}

impl ParamResult {
    /// The single string the expansion yields where words are not split
    /// (assignments, `[[ ]]`, here-documents).
    pub(super) fn into_string(self, state: &mut ShellState) -> String {
        match self {
            ParamResult::Unset => String::new(),
            ParamResult::Scalar(s) => s,
            ParamResult::List { items, star } => {
                let sep = if star {
                    ifs_first(state)
                } else {
                    " ".to_string()
                };
                items.join(&sep)
            }
            ParamResult::Word(word) => {
                expand_word_to_string(&crate::parser::parse_word_parts(&word), state)
            }
        }
    }
}

/// The parameter a `${...}` body names, before any operator.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Form<'a> {
    /// `${name...}`
    Plain,
    /// `${#name}`: length.
    Length,
    /// `${!name...}`: the value of `name` names the parameter to expand.
    Indirect,
    /// `${!name[@]}` / `${!name[*]}`: the array's subscripts.
    Keys,
    /// `${!prefix@}` / `${!prefix*}`: names of variables starting with prefix.
    Names { prefix: &'a str },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Spec<'a> {
    form: Form<'a>,
    name: &'a str,
    subscript: Option<&'a str>,
    /// Everything after the parameter: the operator and its operand.
    op: &'a str,
}

/// Split `name[subscript]rest` / `digits rest` / `special rest`.
fn split_param(body: &str) -> Option<(&str, Option<&str>, &str)> {
    let b = body.as_bytes();
    let first = *b.first()?;
    let end = match first {
        b'_' | b'A'..=b'Z' | b'a'..=b'z' => b
            .iter()
            .take_while(|c| **c == b'_' || c.is_ascii_alphanumeric())
            .count(),
        b'0'..=b'9' => b.iter().take_while(|c| c.is_ascii_digit()).count(),
        b'@' | b'*' | b'#' | b'?' | b'-' | b'$' | b'!' => 1,
        _ => return None,
    };
    let name = &body[..end];
    let identifier = first == b'_' || first.is_ascii_alphabetic();
    if identifier && b.get(end) == Some(&b'[') {
        let close = end + matching_subscript_end(&body[end..])?;
        return Some((name, Some(&body[end + 1..close]), &body[close + 1..]));
    }
    Some((name, None, &body[end..]))
}

fn parse_spec(body: &str) -> Option<Spec<'_>> {
    if body.len() > 1 {
        if let Some(rest) = body.strip_prefix('#') {
            if let Some((name, subscript, "")) = split_param(rest) {
                return Some(Spec {
                    form: Form::Length,
                    name,
                    subscript,
                    op: "",
                });
            }
            // Otherwise `#` is the parameter itself: `${#:-0}`.
        }
        if let Some(rest) = body.strip_prefix('!') {
            if let Some(prefix) = rest.strip_suffix('@').or_else(|| rest.strip_suffix('*')) {
                if crate::environment::is_valid_identifier(prefix) {
                    return Some(Spec {
                        form: Form::Names { prefix },
                        name: "",
                        subscript: None,
                        op: &rest[rest.len() - 1..],
                    });
                }
            }
            let (name, subscript, op) = split_param(rest)?;
            let form = if matches!(subscript, Some("@" | "*")) && op.is_empty() {
                Form::Keys
            } else {
                Form::Indirect
            };
            return Some(Spec {
                form,
                name,
                subscript,
                op,
            });
        }
    }
    let (name, subscript, op) = split_param(body)?;
    Some(Spec {
        form: Form::Plain,
        name,
        subscript,
        op,
    })
}

/// A list-valued parameter and where its elements came from.
#[derive(Debug, Clone)]
struct List {
    items: Vec<String>,
    star: bool,
    /// The subscript of each element of an indexed array (slicing is by
    /// index there); `None` for other lists.
    indices: Option<Vec<i64>>,
    /// `$@`/`$*`, whose slices count `$0` as element 0.
    positional: bool,
    /// `${name[@]}` on a scalar still uses character offsets for a slice.
    scalar: bool,
}

/// A parameter's value before its operator is applied.
#[derive(Debug, Clone)]
enum Base {
    Unset,
    Scalar(String),
    List(List),
}

impl Base {
    fn is_set(&self) -> bool {
        match self {
            Base::Unset => false,
            Base::Scalar(_) => true,
            Base::List(list) => !list.items.is_empty(),
        }
    }

    /// A quoted star (or one in a string context) joins elements before
    /// testing for null, so an empty IFS can collapse several empty items.
    fn is_null(&self, context: FieldContext, state: &ShellState) -> bool {
        match self {
            Base::Unset => true,
            Base::Scalar(s) => s.is_empty(),
            Base::List(list) => {
                let ifs = state.get_var("IFS").unwrap_or(" ");
                match list.items.as_slice() {
                    [] => true,
                    [item] => item.is_empty() && (list.star || !context.protects_at(ifs)),
                    items => {
                        list.star
                            && context == FieldContext::Quoted
                            && ifs.is_empty()
                            && items.iter().all(String::is_empty)
                    }
                }
            }
        }
    }

    fn into_result(self) -> ParamResult {
        match self {
            Base::Unset => ParamResult::Unset,
            Base::Scalar(s) => ParamResult::Scalar(s),
            Base::List(list) => ParamResult::List {
                items: list.items,
                star: list.star,
            },
        }
    }

    /// Apply `f` to the value, or to every element of a list.
    fn map(self, mut f: impl FnMut(&str) -> String) -> Base {
        match self {
            Base::Unset => Base::Unset,
            Base::Scalar(s) => Base::Scalar(f(&s)),
            Base::List(mut list) => {
                list.items = list.items.into_iter().map(|s| f(&s)).collect();
                Base::List(list)
            }
        }
    }
}

fn bad_substitution(body: &str, state: &mut ShellState) -> ParamResult {
    state.expansion_error = Some(format!("${{{}}}: bad substitution", body));
    ParamResult::Unset
}

/// Expand the body of `${...}` (or of `$name`).
pub(super) fn expand_param(
    body: &str,
    state: &mut ShellState,
    context: FieldContext,
) -> ParamResult {
    let Some(spec) = parse_spec(body) else {
        return bad_substitution(body, state);
    };
    let base = match &spec.form {
        Form::Names { prefix } => {
            let star = spec.op == "*";
            let mut names: Vec<String> = state
                .visible_variables()
                .into_iter()
                .filter(|(name, _, var)| {
                    name.starts_with(prefix)
                        && crate::environment::is_valid_identifier(name)
                        && (var.is_set() || var.is_array())
                })
                .map(|(name, _, _)| name.to_string())
                .collect();
            for dynamic in [
                "RANDOM",
                "SRANDOM",
                "SECONDS",
                "EPOCHSECONDS",
                "EPOCHREALTIME",
                "BASHPID",
            ] {
                if dynamic.starts_with(prefix) && state.is_dynamic_var(dynamic) {
                    names.push(dynamic.to_string());
                }
            }
            names.sort();
            names.dedup();
            return ParamResult::List { items: names, star };
        }
        Form::Keys => {
            let target = resolved_name(spec.name, state);
            let items = match state.find_variable(&target).map(|v| &v.value) {
                Some(VarValue::Indexed(a)) => a.indices().map(|i| i.to_string()).collect(),
                Some(VarValue::Assoc(m)) => m.keys(),
                Some(VarValue::Scalar(_) | VarValue::ByteScalar { .. }) => vec!["0".to_string()],
                _ => Vec::new(),
            };
            return ParamResult::List {
                items,
                star: spec.subscript == Some("*"),
            };
        }
        Form::Indirect => match indirect_base(&spec, state) {
            Ok(base) => base,
            Err(message) => {
                state.expansion_error = Some(message);
                return ParamResult::Unset;
            }
        },
        // `${#a[@]}` is asked in loop conditions; count without copying.
        Form::Length if matches!(spec.subscript, Some("@" | "*")) => {
            let target = resolved_name(spec.name, state);
            let count = match state.find_variable(&target).map(|v| &v.value) {
                Some(VarValue::Indexed(a)) => a.len(),
                Some(VarValue::Assoc(m)) => m.len(),
                Some(VarValue::Scalar(_) | VarValue::ByteScalar { .. }) => 1,
                _ => 0,
            };
            return ParamResult::Scalar(count.to_string());
        }
        Form::Plain | Form::Length => match base_value(spec.name, spec.subscript, state) {
            Ok(base) => base,
            Err(message) => {
                state.expansion_error = Some(message);
                return ParamResult::Unset;
            }
        },
    };

    if state.expansion_error.is_some() {
        return ParamResult::Unset;
    }
    if state.shell_opts.nounset && matches!(base, Base::Unset) && !is_default_operator(spec.op) {
        // Plain parameters go through simple_value. Check array subscripts,
        // lengths and other operators here, after resolving the base.
        if !state.let_vars.contains_key(spec.name) {
            let what = match spec.subscript {
                Some(sub) => format!("{}[{}]", spec.name, sub),
                None if spec.name.as_bytes()[0].is_ascii_digit() => format!("${}", spec.name),
                None => spec.name.to_string(),
            };
            state.raise_expansion_error(format!("{what}: unbound variable"), AbortKind::Unbound);
            return ParamResult::Unset;
        }
    }

    if spec.form == Form::Length {
        return ParamResult::Scalar(match base {
            Base::Unset => "0".to_string(),
            Base::Scalar(s) => s.chars().count().to_string(),
            Base::List(list) => list.items.len().to_string(),
        });
    }

    apply_operator(body, &spec, base, state, context)
}

/// Is `op` one of `-`, `=`, `?`, `+` (with or without a colon), which are
/// defined for unset parameters?
fn is_default_operator(op: &str) -> bool {
    op.strip_prefix(':')
        .unwrap_or(op)
        .starts_with(['-', '=', '?', '+'])
}

/// Follow a nameref for an array reference; element namerefs keep their name.
fn resolved_name(name: &str, state: &ShellState) -> String {
    match state.resolve_nameref(name) {
        Ok(target) if target.subscript.is_none() => target.name,
        _ => name.to_string(),
    }
}

fn positional_list(star: bool, state: &ShellState) -> Base {
    Base::List(List {
        items: state.positional_params.clone(),
        star,
        indices: None,
        positional: true,
        scalar: false,
    })
}

/// The value of parameter `name` (with an optional subscript).
fn base_value(name: &str, subscript: Option<&str>, state: &mut ShellState) -> Result<Base, String> {
    let Some(subscript) = subscript else {
        return Ok(match name {
            "@" | "*" => positional_list(name == "*", state),
            _ => match parameter_value(name, state) {
                Some(value) => Base::Scalar(value),
                None => Base::Unset,
            },
        });
    };
    let target = state
        .resolve_nameref(name)
        .map_err(|message| message.to_string())?;
    let name = target.name;
    if subscript == "@" || subscript == "*" {
        let star = subscript == "*";
        let var = state.find_variable(&name);
        let (items, indices, scalar) = match var.map(|v| &v.value) {
            Some(VarValue::Indexed(a)) => (
                a.string_values().map(str::to_owned).collect(),
                Some(a.indices().collect()),
                false,
            ),
            Some(VarValue::Assoc(m)) => (m.values(), None, false),
            Some(VarValue::Scalar(s) | VarValue::ByteScalar { text: s, .. }) => {
                (vec![s.clone()], None, true)
            }
            _ => (Vec::new(), Some(Vec::new()), false),
        };
        return Ok(Base::List(List {
            items,
            star,
            indices,
            positional: false,
            scalar,
        }));
    }
    element_value(&name, subscript, state)
}

/// `${name[subscript]}`.
fn element_value(name: &str, subscript: &str, state: &mut ShellState) -> Result<Base, String> {
    let assoc = state.find_variable(name).is_some_and(Variable::is_assoc);
    let key = expand_subscript_text(subscript, state);
    if state.expansion_error.is_some() {
        return Ok(Base::Unset);
    }
    if assoc {
        if key.is_empty() {
            eprintln!("jsh: {name}: bad array subscript");
            return Ok(Base::Unset);
        }
        return Ok(match state.get_array_element(name, &key) {
            Some(value) => Base::Scalar(value),
            None => Base::Unset,
        });
    }
    // The subscript is an arithmetic expression. A malformed one is an
    // expansion error, fatal for the command as in bash.
    let index = match super::constant_index(&key) {
        Some(n) => n,
        None => {
            let Some(text) = crate::expand::expand_arithmetic_text(&key, state) else {
                return Ok(Base::Unset);
            };
            match crate::expand::evaluate_arithmetic_text(&text, state) {
                Ok(index) => index,
                Err(message) => {
                    if state.expansion_error.is_none() {
                        state.raise_expansion_error(message, AbortKind::AssignmentArithmetic);
                    }
                    return Ok(Base::Unset);
                }
            }
        }
    };
    let value = match state.find_variable(name).map(|v| &v.value) {
        Some(VarValue::Indexed(a)) => match a.resolve(index) {
            Some(i) => a.get(i).map(str::to_string),
            None => {
                // Bash reports a negative subscript before the start, but
                // the expansion carries on, empty.
                eprintln!("jsh: {name}: bad array subscript");
                None
            }
        },
        Some(VarValue::Scalar(s) | VarValue::ByteScalar { text: s, .. })
            if index == 0 || index == -1 =>
        {
            Some(s.clone())
        }
        Some(VarValue::Unset) | None if index == 0 => {
            // `${RANDOM[0]}` and friends: a dynamic scalar is element 0.
            state.var_value(name).map(|v| v.into_owned())
        }
        _ => None,
    };
    Ok(match value {
        Some(value) => Base::Scalar(value),
        None => Base::Unset,
    })
}

/// `${!name...}`: expand the parameter whose name is the value of `name`.
/// A nameref yields the name it refers to instead.
fn indirect_base(spec: &Spec<'_>, state: &mut ShellState) -> Result<Base, String> {
    if spec.subscript.is_none() {
        if let Some(var) = state.find_variable(spec.name) {
            if var.attrs.contains(crate::variables::VarAttrs::NAMEREF) {
                return Ok(match &var.value {
                    VarValue::Scalar(target) | VarValue::ByteScalar { text: target, .. } => {
                        Base::Scalar(target.clone())
                    }
                    _ => Base::Unset,
                });
            }
        }
    }
    let reference = match base_value(spec.name, spec.subscript, state)? {
        Base::Scalar(s) => s,
        Base::Unset => return Ok(Base::Unset),
        Base::List(list) => list.items.join(" "),
    };
    match split_param(&reference) {
        Some((name, subscript, "")) => base_value(name, subscript, state),
        _ => Err(format!("{reference}: invalid variable name")),
    }
}

/// Apply the operator in `spec.op` to `base`.
fn apply_operator(
    body: &str,
    spec: &Spec<'_>,
    base: Base,
    state: &mut ShellState,
    context: FieldContext,
) -> ParamResult {
    let op = spec.op;
    if op.is_empty() {
        return base.into_result();
    }

    // Default-value family: `-`, `=`, `?`, `+`, each with an optional colon.
    let (colon, rest) = match op.strip_prefix(':') {
        Some(rest) if rest.starts_with(['-', '=', '?', '+']) => (true, rest),
        _ => (false, op),
    };
    if let Some(kind) = rest
        .chars()
        .next()
        .filter(|c| matches!(c, '-' | '=' | '?' | '+'))
    {
        let operand = &rest[1..];
        let missing = if colon {
            base.is_null(context, state)
        } else {
            !base.is_set()
        };
        return match kind {
            '-' => {
                if missing {
                    ParamResult::Word(operand.to_string())
                } else {
                    base.into_result()
                }
            }
            '+' => {
                if missing {
                    // Quoted @ distinguishes an absent list (no fields)
                    // from a list containing one null item (one empty field).
                    base.into_result()
                } else {
                    ParamResult::Word(operand.to_string())
                }
            }
            '=' => {
                if !missing {
                    return base.into_result();
                }
                assign_default(spec, operand, state)
            }
            _ => {
                if !missing {
                    return base.into_result();
                }
                let message =
                    expand_word_to_string(&crate::parser::parse_word_parts(operand), state);
                if state.expansion_error.is_some() {
                    return ParamResult::Unset;
                }
                let what = match spec.subscript {
                    Some(sub) => format!("{}[{}]", spec.name, sub),
                    None => spec.name.to_string(),
                };
                let message = if message.is_empty() {
                    if colon {
                        format!("{what}: parameter null or not set")
                    } else {
                        format!("{what}: parameter not set")
                    }
                } else {
                    format!("{what}: {message}")
                };
                state.raise_expansion_error(message, AbortKind::Unbound);
                ParamResult::Unset
            }
        };
    }

    let first = op.as_bytes()[0];
    match first {
        b'#' | b'%' | b'/' | b'^' | b',' | b'~' if !base.is_set() => base.into_result(),
        // Trimming an empty scalar also leaves the pattern unevaluated.
        b'#' | b'%' if matches!(&base, Base::Scalar(value) if value.is_empty()) => {
            base.into_result()
        }
        b'#' | b'%' => {
            let longest = op.len() > 1 && op.as_bytes()[1] == first;
            let pattern = &op[if longest { 2 } else { 1 }..];
            let pattern = expand_pattern_text(pattern, state);
            let pattern = ParamPattern::new(&pattern, match_options(state, false));
            let prefix = first == b'#';
            base.map(|value| strip_pattern(value, &pattern, prefix, longest))
                .into_result()
        }
        b'/' => {
            let Some(replace) = Replacement::parse(&op[1..], state) else {
                return ParamResult::Unset;
            };
            base.map(|value| replace.apply(value)).into_result()
        }
        b'^' | b',' | b'~' => {
            let all = op.len() > 1 && op.as_bytes()[1] == first;
            let pattern = &op[if all { 2 } else { 1 }..];
            let pattern = if pattern.is_empty() {
                None
            } else {
                Some(expand_pattern_text(pattern, state))
            };
            let pattern = pattern.map(|p| CompiledPattern::new(&p, match_options(state, false)));
            base.map(|value| convert_case(value, first, all, pattern.as_ref()))
                .into_result()
        }
        b':' => substring(spec.name, &op[1..], base, state),
        b'@' if op.len() == 2 => transform(spec, op.as_bytes()[1], base, state),
        _ => bad_substitution(body, state),
    }
}

/// `${name=word}` / `${name:=word}`: assign the expanded word, then expand
/// to the variable's (attribute-processed) value.
fn assign_default(spec: &Spec<'_>, operand: &str, state: &mut ShellState) -> ParamResult {
    if state.expansion_error.is_some() {
        return ParamResult::Unset;
    }
    let value = expand_word_to_string(&crate::parser::parse_word_parts(operand), state);
    if state.expansion_error.is_some() {
        return ParamResult::Unset;
    }
    let assignable = spec.form == Form::Plain && crate::environment::is_valid_identifier(spec.name);
    if !assignable || matches!(spec.subscript, Some("@" | "*")) {
        state.expansion_error = Some(format!("${}: cannot assign in this way", spec.name));
        return ParamResult::Unset;
    }
    let assigned = match spec.subscript {
        Some(subscript) => {
            let key = expand_subscript_text(subscript, state);
            if state.expansion_error.is_some() {
                return ParamResult::Unset;
            }
            state.assign_element_value(spec.name, subscript, &key, &value)
        }
        None => state.assign_expansion_scalar(spec.name, &value, str::to_owned),
    };
    match assigned {
        Ok(stored) => ParamResult::Scalar(stored),
        Err((message, kind)) => {
            let kind = match kind {
                AbortKind::Line => AbortKind::AssignmentExpansion,
                other => other,
            };
            state.raise_expansion_error(message, kind);
            ParamResult::Unset
        }
    }
}

fn match_options(state: &ShellState, honor_nocasematch: bool) -> MatchOptions {
    MatchOptions {
        extglob: state.shell_opts.extglob,
        nocase: honor_nocasematch && nocasematch(state),
    }
}

/// Is `shopt -s nocasematch` on?
pub(crate) fn nocasematch(state: &ShellState) -> bool {
    state
        .shell_opts
        .shopt_opts
        .get("nocasematch")
        .copied()
        .unwrap_or(false)
}

/// The pattern operand of `#`, `%`, `/` and the case operators, with quoted
/// characters escaped so they match literally.
fn expand_pattern_text(raw: &str, state: &mut ShellState) -> String {
    expand_pattern_word(&crate::parser::parse_word_parts(raw), state)
}

/// Prepare once per expansion, even for an array or the entire argument list.
enum ParamPattern {
    Literal(String),
    Stars(StarPattern),
    Glob(CompiledPattern),
}

impl ParamPattern {
    fn new(pattern: &str, options: MatchOptions) -> Self {
        let glob = || Self::Glob(CompiledPattern::new(pattern, options));
        if options.nocase && !pattern.bytes().all(|b| b == b'*') {
            return glob();
        }
        let mut text = String::with_capacity(pattern.len());
        let mut stars = Vec::new();
        let mut chars = pattern.chars();
        while let Some(c) = chars.next() {
            match c {
                '\\' => match chars.next() {
                    Some(escaped) => text.push(escaped),
                    None => return glob(),
                },
                '*' => {
                    if stars.last() != Some(&text.len()) {
                        stars.push(text.len());
                    }
                }
                '?' | '[' => return glob(),
                '(' if options.extglob => return glob(),
                _ => text.push(c),
            }
        }
        if stars.is_empty() {
            Self::Literal(text)
        } else {
            Self::Stars(StarPattern { text, stars })
        }
    }
}

/// Literal runs separated by one or more unquoted stars. Store byte
/// offsets in the unescaped text, never character offsets in the input.
struct StarPattern {
    text: String,
    stars: Vec<usize>,
}

impl StarPattern {
    /// Each inner run can take its first occurrence in the direction of
    /// the scan. That leaves the most room for the remaining runs. Only
    /// the final search needs to know which length was requested.
    fn find(&self, value: &str, anchor: Anchor, longest: bool) -> Option<std::ops::Range<usize>> {
        let head = &self.text[..*self.stars.first()?];
        let tail = &self.text[*self.stars.last()?..];
        let inner = self.stars.windows(2).map(|w| &self.text[w[0]..w[1]]);
        if anchor == Anchor::End {
            let mut rest = value.strip_suffix(tail)?;
            for part in inner.rev() {
                rest = rest.rsplit_once(part)?.0;
            }
            let start = if longest {
                rest.find(head)
            } else {
                rest.rfind(head)
            }?;
            return Some(start..value.len());
        }
        let start = if anchor == Anchor::Start {
            0
        } else {
            value.find(head)?
        };
        let mut rest = value[start..].strip_prefix(head)?;
        for part in inner {
            rest = rest.split_once(part)?.1;
        }
        let offset = if longest {
            rest.rfind(tail)
        } else {
            rest.find(tail)
        }?;
        Some(start..value.len() - rest.len() + offset + tail.len())
    }
}

/// `${v#pat}`, `${v##pat}`, `${v%pat}`, `${v%%pat}`.
fn strip_pattern(value: &str, pattern: &ParamPattern, prefix: bool, longest: bool) -> String {
    let compiled = match pattern {
        ParamPattern::Literal(literal) => {
            let stripped = if prefix {
                value.strip_prefix(literal)
            } else {
                value.strip_suffix(literal)
            };
            return stripped.unwrap_or(value).to_string();
        }
        ParamPattern::Stars(stars) => {
            let anchor = if prefix { Anchor::Start } else { Anchor::End };
            return match stars.find(value, anchor, longest) {
                Some(range) if prefix => value[range.end..].to_string(),
                Some(range) => value[..range.start].to_string(),
                None => value.to_string(),
            };
        }
        ParamPattern::Glob(compiled) => compiled,
    };
    let chars = compiled.prepare(value);
    let bounds = char_bounds(value);
    let n = chars.len();
    // Iterate the requested lengths directly. A fixed-width pattern
    // needs only one comparison, even when the value is very large.
    let lengths = match compiled.fixed_len {
        Some(len) => len..=len.min(n),
        None => 0..=n,
    };
    for length in lengths {
        let length = if longest && compiled.fixed_len.is_none() {
            n - length
        } else {
            length
        };
        let cut = if prefix { length } else { n - length };
        let candidate = if prefix { &chars[..cut] } else { &chars[cut..] };
        if compiled.matches(candidate) {
            return if prefix {
                value[bounds[cut]..].to_string()
            } else {
                value[..bounds[cut]].to_string()
            };
        }
    }
    value.to_string()
}

/// Byte offset of every character boundary of `value`, end included.
fn char_bounds(value: &str) -> Vec<usize> {
    value
        .char_indices()
        .map(|(i, _)| i)
        .chain(std::iter::once(value.len()))
        .collect()
}

/// A parsed `/pattern/replacement` operand.
struct Replacement {
    pattern: ParamPattern,
    anywhere: Option<CompiledPattern>,
    /// The replacement split at each unquoted `&`, which (with bash's
    /// default `patsub_replacement`) stands for the matched text.
    pieces: Vec<String>,
    global: bool,
    anchor: Anchor,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Anchor {
    None,
    Start,
    End,
}

impl Replacement {
    fn parse(spec: &str, state: &mut ShellState) -> Option<Replacement> {
        let (global, spec) = match spec.strip_prefix('/') {
            Some(rest) => (true, rest),
            None => (false, spec),
        };
        // Only the single-slash operator admits an anchor. In
        // `${v//#x/y}` the '#' is part of the pattern.
        let (anchor, spec) = if global {
            (Anchor::None, spec)
        } else if let Some(rest) = spec.strip_prefix('#') {
            (Anchor::Start, rest)
        } else if let Some(rest) = spec.strip_prefix('%') {
            (Anchor::End, rest)
        } else {
            (Anchor::None, spec)
        };
        let (pattern, replacement) = replacement_words(spec);
        let pattern = expand_pattern_word(&pattern, state);
        if state.expansion_error.is_some() {
            return None;
        }
        let pieces = replacement_pieces(&replacement, state);
        if state.expansion_error.is_some() {
            return None;
        }
        let options = match_options(state, true);
        // In substitutions Bash checks a leading wildcard and a final
        // star against the whole value, even if the final star is quoted.
        // The leading wildcard can consume any prefix. Trims do not use
        // this rule, and an extglob group is not a leading wildcard.
        let anchor = if pattern.starts_with('*')
            && pattern.ends_with(r"\*")
            && !(options.extglob && pattern.starts_with("*("))
        {
            Anchor::End
        } else {
            anchor
        };
        let compiled = ParamPattern::new(&pattern, options);
        let anywhere = match &compiled {
            ParamPattern::Glob(glob) if anchor == Anchor::None && glob.fixed_len != Some(1) => {
                Some(CompiledPattern::new(&format!("*{pattern}*"), options))
            }
            _ => None,
        };
        Some(Replacement {
            pattern: compiled,
            anywhere,
            pieces,
            global,
            anchor,
        })
    }

    fn render(&self, matched: &str) -> String {
        self.pieces.join(matched)
    }

    /// [`Self::apply`] for a pattern that matches only `literal`.
    fn apply_literal(&self, value: &str, literal: &str) -> String {
        let replacement = self.render(literal);
        match self.anchor {
            Anchor::Start => match value.strip_prefix(literal) {
                Some(rest) => format!("{replacement}{rest}"),
                None => value.to_string(),
            },
            Anchor::End => match value.strip_suffix(literal) {
                Some(rest) => format!("{rest}{replacement}"),
                None => value.to_string(),
            },
            Anchor::None if self.global => value.replace(literal, &replacement),
            Anchor::None => value.replacen(literal, &replacement, 1),
        }
    }

    fn apply(&self, value: &str) -> String {
        let compiled = match &self.pattern {
            // An empty pattern matches only where it is anchored.
            ParamPattern::Literal(literal) if literal.is_empty() && self.anchor == Anchor::None => {
                return value.to_owned();
            }
            ParamPattern::Literal(literal) => return self.apply_literal(value, literal),
            ParamPattern::Stars(stars) => {
                // The leftmost longest match ends at the last possible
                // tail, so even a global substitution can match only once.
                let Some(range) = stars.find(value, self.anchor, true) else {
                    return value.to_owned();
                };
                let replacement = self.render(&value[range.clone()]);
                return format!(
                    "{}{}{}",
                    &value[..range.start],
                    replacement,
                    &value[range.end..]
                );
            }
            ParamPattern::Glob(compiled) => compiled,
        };
        // A one-character class, wildcard or case-insensitive literal
        // can scan the original UTF-8 string without offset tables.
        if self.anchor == Anchor::None && compiled.fixed_len == Some(1) {
            let mut out = String::with_capacity(value.len());
            let mut start = 0;
            for (i, c) in value.char_indices() {
                if compiled.matches(&[c]) {
                    out.push_str(&value[start..i]);
                    out.push_str(&self.pieces[0]);
                    for piece in &self.pieces[1..] {
                        out.push(c);
                        out.push_str(piece);
                    }
                    start = i + c.len_utf8();
                    if !self.global {
                        break;
                    }
                }
            }
            out.push_str(&value[start..]);
            return out;
        }
        let chars = compiled.prepare(value);
        // A wildcard at the front makes the longest suffix either the
        // entire value or no match. Do not retry a failed scan at every cut.
        if self.anchor == Anchor::End && compiled.starts_with_star() {
            return if compiled.matches(&chars) {
                self.render(value)
            } else {
                value.to_owned()
            };
        }
        let bounds = char_bounds(value);
        let n = chars.len();
        // Longest first. Avoid allocating a vector of every candidate
        // end offset at each position in a global replacement.
        let lengths = |remaining: usize| {
            match compiled.fixed_len {
                Some(len) => len..=len.min(remaining),
                None => 0..=remaining,
            }
            .rev()
        };
        match self.anchor {
            Anchor::Start | Anchor::End => {
                for len in lengths(n) {
                    let start = if self.anchor == Anchor::Start {
                        0
                    } else {
                        n - len
                    };
                    let end = start + len;
                    if compiled.matches(&chars[start..end]) {
                        let (left, tail) = value.split_at(bounds[start]);
                        let (matched, right) = tail.split_at(bounds[end] - bounds[start]);
                        return format!("{left}{}{right}", self.render(matched));
                    }
                }
                value.to_string()
            }
            Anchor::None => {
                // Most values contain no match at all; settle that with one
                // scan before trying every start and end.
                if self.anywhere.as_ref().is_some_and(|p| !p.matches(&chars)) {
                    return value.to_string();
                }
                let first = compiled.first_literal();
                let mut out = String::new();
                let mut i = 0;
                let mut replaced = false;
                while i < n {
                    let found =
                        if (replaced && !self.global) || first.is_some_and(|c| chars[i] != c) {
                            None
                        } else {
                            // The longest non-empty match starting here.
                            lengths(n - i)
                                .filter(|&len| len > 0)
                                .map(|len| i + len)
                                .find(|end| compiled.matches(&chars[i..*end]))
                        };
                    match found {
                        Some(end) => {
                            out.push_str(&self.render(&value[bounds[i]..bounds[end]]));
                            i = end;
                            replaced = true;
                        }
                        None => {
                            out.push_str(&value[bounds[i]..bounds[i + 1]]);
                            i += 1;
                        }
                    }
                }
                out
            }
        }
    }
}

/// Split only on a top-level, unquoted slash. Parsing the word first
/// keeps slashes inside `${...}`, `$(...)` and arithmetic intact, without
/// evaluating the pattern or the replacement during the search.
fn replacement_words(spec: &str) -> (Word, Word) {
    let mut parts = crate::parser::parse::parse_parameter_operand(spec).into_iter();
    let mut pattern = Word::new();
    while let Some(part) = parts.next() {
        if let WordPart::Literal(text) = &part {
            if let Some((left, right)) = text.split_once('/') {
                if !left.is_empty() {
                    pattern.push(WordPart::Literal(left.to_owned()));
                }
                // Only a leading tilde prefix can expand here. A colon
                // terminates that prefix but does not start another as it
                // would in an assignment. A following glob, quote or
                // variable part does not terminate the prefix.
                let mut replacement = Word::new();
                let mut tail = right;
                if let Some(user) = right.strip_prefix('~') {
                    let end = user.find(['/', ':']).unwrap_or(user.len());
                    if end < user.len() || parts.len() == 0 {
                        replacement.push(WordPart::Tilde(user[..end].to_owned()));
                        tail = &user[end..];
                    }
                }
                if !tail.is_empty() {
                    replacement.push(WordPart::Literal(tail.to_owned()));
                }
                replacement.extend(parts);
                return (pattern, replacement);
            }
        }
        pattern.push(part);
    }
    (pattern, Word::new())
}

/// Bash 5.2 expands the replacement once before interpreting its `&`s.
/// Preserve quoting across word parts by escaping only the two special
/// characters in quoted text. An unquoted variable can supply either one.
fn expand_replacement(parts: &[WordPart], state: &mut ShellState, out: &mut String) {
    for part in parts {
        if state.expansion_error.is_some() {
            break;
        }
        if let WordPart::Variable(body) = part {
            // A selected default operand can itself mix quotes and active
            // markers, e.g. `${v/x/${missing:-"&"&}}`. Keep its parts until
            // this step rather than flattening or re-parsing its value.
            if !super::subscript_is_malformed(body)
                && parse_spec(body).is_some_and(|spec| is_default_operator(spec.op))
            {
                match expand_param(body, state, FieldContext::Quoted) {
                    ParamResult::Word(operand) => expand_replacement(
                        &crate::parser::parse::parse_parameter_operand(&operand),
                        state,
                        out,
                    ),
                    result => out.push_str(&result.into_string(state)),
                }
                continue;
            }
        }
        let text = super::expand_part(part, state);
        if matches!(
            part,
            WordPart::Escaped(_)
                | WordPart::SingleQuoted(_)
                | WordPart::DoubleQuoted(_)
                | WordPart::Interpolated(_)
        ) {
            for c in text.chars() {
                if matches!(c, '\\' | '&') {
                    out.push('\\');
                }
                out.push(c);
            }
        } else {
            out.push_str(&text);
        }
    }
}

fn replacement_pieces(parts: &[WordPart], state: &mut ShellState) -> Vec<String> {
    if state.shell_opts.shopt_opts.get("patsub_replacement") == Some(&false) {
        return vec![expand_word_to_string(parts, state)];
    }
    let mut text = String::new();
    expand_replacement(parts, state, &mut text);
    if !text.contains(['&', '\\']) {
        return vec![text];
    }
    let mut pieces = Vec::new();
    let mut piece = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '&' => pieces.push(std::mem::take(&mut piece)),
            '\\' if matches!(chars.peek(), Some('\\' | '&')) => {
                piece.push(chars.next().expect("peeked"));
            }
            _ => piece.push(c),
        }
    }
    pieces.push(piece);
    pieces
}

/// `${v^pat}`, `${v^^pat}`, `${v,pat}`, `${v,,pat}`, `${v~pat}`, `${v~~pat}`.
/// The pattern is matched against each character; bash defaults it to `?`.
fn convert_case(value: &str, op: u8, all: bool, pattern: Option<&CompiledPattern>) -> String {
    let mut out = String::with_capacity(value.len());
    for (idx, c) in value.chars().enumerate() {
        let eligible = (all || idx == 0) && pattern.is_none_or(|p| p.matches(&[c]));
        if !eligible {
            out.push(c);
            continue;
        }
        match op {
            b'^' => out.extend(c.to_uppercase()),
            b',' => out.extend(c.to_lowercase()),
            _ => {
                if c.is_uppercase() {
                    out.extend(c.to_lowercase());
                } else {
                    out.extend(c.to_uppercase());
                }
            }
        }
    }
    out
}

/// Split `offset:length` at the colon that is not part of a `?:` ternary.
fn split_offset_length(text: &str) -> (&str, Option<&str>) {
    let mut ternary = 0usize;
    let mut depth = 0usize;
    for (i, c) in text.char_indices() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            '?' if depth == 0 => ternary += 1,
            ':' if depth == 0 => {
                if ternary > 0 {
                    ternary -= 1;
                } else {
                    return (&text[..i], Some(&text[i + 1..]));
                }
            }
            _ => {}
        }
    }
    (text, None)
}

/// Expand and evaluate an offset or length; `None` after an error.
fn eval_arith_operand(text: &str, state: &mut ShellState) -> Option<i64> {
    let expanded = expand_subscript_text(text, state);
    if expanded.trim().is_empty() {
        return Some(0);
    }
    let value = expand_arithmetic(&expanded, state);
    if state.expansion_error.is_some() {
        return None;
    }
    Some(value.trim().parse().unwrap_or(0))
}

/// Locate only the requested UTF-8 boundary, counting negative indices
/// from the end. The boundary just past the last character is valid.
fn character_offset(value: &str, index: i64) -> Option<usize> {
    if index == 0 {
        return Some(0);
    }
    let skip = usize::try_from(index.unsigned_abs() - 1).ok()?;
    if skip >= value.len() {
        return None;
    }
    if index < 0 {
        value.char_indices().nth_back(skip).map(|(i, _)| i)
    } else {
        value
            .char_indices()
            .nth(skip)
            .map(|(i, c)| i + c.len_utf8())
    }
}

/// `${v:offset}` / `${v:offset:length}`: substring of a scalar, slice of a
/// list. Offset and length are arithmetic expressions.
fn substring(name: &str, spec: &str, base: Base, state: &mut ShellState) -> ParamResult {
    let (base, scalar_list_star) = match base {
        Base::List(List {
            items,
            star,
            scalar: true,
            ..
        }) => (
            Base::Scalar(items.into_iter().next().unwrap_or_default()),
            Some(star),
        ),
        other => (other, None),
    };
    // No arithmetic is needed for an unset scalar or an empty array.
    match &base {
        Base::Unset => return ParamResult::Unset,
        Base::List(list) if !list.positional && list.items.is_empty() => return base.into_result(),
        _ => {}
    }
    let (offset_text, length_text) = split_offset_length(spec);
    let operand = |text: &str, state: &mut ShellState| {
        let value = eval_arith_operand(text, state);
        // Bash names the variable: `x: 1/0: division by 0`.
        if let Some((message, kind)) = state.take_expansion_failure() {
            state.raise_expansion_error(format!("{name}: {message}"), kind);
        }
        value
    };
    let Some(offset) = operand(offset_text, state) else {
        return ParamResult::Unset;
    };
    let evaluate_length = |state: &mut ShellState| {
        length_text
            .map(|text| operand(text, state).ok_or(()))
            .transpose()
    };
    match base {
        Base::Unset => ParamResult::Unset,
        Base::Scalar(value) => {
            let Some(start) = character_offset(&value, offset) else {
                if let Some(star) = scalar_list_star {
                    return ParamResult::List {
                        items: Vec::new(),
                        star,
                    };
                }
                return ParamResult::Scalar(String::new());
            };
            let Ok(length) = evaluate_length(state) else {
                return ParamResult::Unset;
            };
            let rest = &value[start..];
            let end = match length {
                None => rest.len(),
                Some(n) if n < 0 => {
                    let Some(end) = character_offset(rest, n) else {
                        state.expansion_error = Some(format!(
                            "{}: substring expression < 0",
                            length_text.unwrap_or("").trim()
                        ));
                        return ParamResult::Unset;
                    };
                    end
                }
                Some(n) => character_offset(rest, n).unwrap_or(rest.len()),
            };
            ParamResult::Scalar(rest[..end].to_string())
        }
        Base::List(list) => {
            let star = list.star;
            let Some(start) = list_substring_start(&list, offset) else {
                return ParamResult::List {
                    items: Vec::new(),
                    star,
                };
            };
            let Ok(length) = evaluate_length(state) else {
                return ParamResult::Unset;
            };
            if length.is_some_and(|n| n < 0) {
                state.expansion_error = Some(format!(
                    "{}: substring expression < 0",
                    length_text.unwrap_or("").trim()
                ));
                return ParamResult::Unset;
            }
            let length = if !list.positional && list.indices.is_none() && length == Some(0) {
                // A zero-length associative slice still includes its first entry.
                Some(1)
            } else {
                length
            };
            let items = slice_list(list, start, length, state);
            ParamResult::List { items, star }
        }
    }
}

fn list_substring_start(list: &List, offset: i64) -> Option<i64> {
    if let Some(indices) = &list.indices {
        // Indexed offsets refer to subscripts, including gaps, and a
        // negative offset counts from one past the last subscript.
        let last = *indices.last()?;
        let start = if offset < 0 {
            last.saturating_add(offset + 1)
        } else {
            offset
        };
        return (0..=last).contains(&start).then_some(start);
    }
    let len = list.items.len() as i64;
    let start = if offset < 0 {
        len.saturating_add(offset + 1)
    } else {
        offset
    };
    if list.positional {
        // Positional slices include `$0` and allow one past the last argument.
        (0..=len + 1).contains(&start).then_some(start)
    } else {
        // Associative positions are one-based, with 0 also selecting the first entry.
        (0..=len).contains(&start).then(|| (start - 1).max(0))
    }
}

fn slice_list(list: List, start: i64, length: Option<i64>, state: &ShellState) -> Vec<String> {
    let mut items: Vec<_> = if list.positional {
        std::iter::once(state.arg0.clone())
            .chain(list.items)
            .skip(start as usize)
            .collect()
    } else if let Some(indices) = list.indices {
        indices
            .into_iter()
            .zip(list.items)
            .filter(|(index, _)| *index >= start)
            .map(|(_, value)| value)
            .collect()
    } else {
        list.items.into_iter().skip(start as usize).collect()
    };
    if let Some(n) = length {
        items.truncate(usize::try_from(n).unwrap_or(usize::MAX));
    }
    items
}

/// `${v@op}`.
fn transform(spec: &Spec<'_>, op: u8, base: Base, state: &mut ShellState) -> ParamResult {
    match op {
        b'U' => base.map(|v| v.to_uppercase()).into_result(),
        b'L' => base.map(|v| v.to_lowercase()).into_result(),
        b'u' => base
            .map(|v| {
                let mut chars = v.chars();
                match chars.next() {
                    Some(first) => first.to_uppercase().chain(chars).collect(),
                    None => String::new(),
                }
            })
            .into_result(),
        b'Q' => match base {
            Base::Unset => ParamResult::Unset,
            other => other.map(single_quote_value).into_result(),
        },
        b'E' => base.map(crate::parser::parse::decode_ansi_c).into_result(),
        b'P' => base.map(|v| expand_prompt(v, state)).into_result(),
        b'a' => {
            let letters = attribute_letters(spec, state);
            match base {
                Base::List(list) => ParamResult::List {
                    items: vec![letters; list.items.len()],
                    star: list.star,
                },
                _ if letters.is_empty() && !state.is_var_set(spec.name) => ParamResult::Unset,
                _ => ParamResult::Scalar(letters),
            }
        }
        b'A' => assignment_form(spec, base, state),
        b'K' | b'k' => key_value_form(spec, op == b'K', base, state),
        _ => bad_substitution(&format!("{}@{}", spec.name, op as char), state),
    }
}

/// The variable a transformation describes (namerefs followed).
fn described_variable(spec: &Spec<'_>, state: &ShellState) -> Option<(String, Variable)> {
    if matches!(spec.name, "@" | "*" | "#" | "?" | "-" | "$" | "!")
        || spec.name.as_bytes()[0].is_ascii_digit()
    {
        return None;
    }
    let name = resolved_name(spec.name, state);
    let var = state.find_variable(&name)?.clone();
    Some((name, var))
}

fn attribute_letters(spec: &Spec<'_>, state: &ShellState) -> String {
    described_variable(spec, state)
        .map(|(_, var)| var.attr_letters())
        .unwrap_or_default()
}

/// `${v@A}`: an assignment (or `declare`) statement that recreates `v`.
fn assignment_form(spec: &Spec<'_>, base: Base, state: &mut ShellState) -> ParamResult {
    let Some((name, var)) = described_variable(spec, state) else {
        return match base {
            // `${@@A}` describes the positional parameters as a `set` command.
            Base::List(list) if list.positional => {
                let mut items = vec!["set".to_string(), "--".to_string()];
                items.extend(list.items.iter().map(|v| single_quote_value(v)));
                ParamResult::List {
                    items,
                    star: list.star,
                }
            }
            _ => ParamResult::Unset,
        };
    };
    let letters = var.attr_letters();
    let flags = if letters.is_empty() {
        String::new()
    } else {
        format!("declare -{letters} ")
    };
    match base {
        Base::List(list) => {
            // `${arr[@]@A}` is the `declare` command for the whole array, as
            // three words.
            let assignment = if var.is_set() {
                format!("{name}={}", array_assignment_body(&var.value))
            } else {
                name.clone()
            };
            let flag_word = if letters.is_empty() {
                "--".to_string()
            } else {
                format!("-{letters}")
            };
            ParamResult::List {
                items: vec!["declare".to_string(), flag_word, assignment],
                star: list.star,
            }
        }
        Base::Scalar(value) => {
            ParamResult::Scalar(format!("{flags}{name}={}", single_quote_value(&value)))
        }
        Base::Unset => {
            if letters.is_empty() {
                ParamResult::Unset
            } else {
                ParamResult::Scalar(format!("declare -{letters} {name}"))
            }
        }
    }
}

/// `${a[@]@K}` (one word of `key "value"` pairs) and `${a[@]@k}` (keys and
/// values as separate words). On a scalar both quote the value like `@Q`.
fn key_value_form(
    spec: &Spec<'_>,
    quoted_pairs: bool,
    base: Base,
    state: &mut ShellState,
) -> ParamResult {
    let Base::List(list) = base else {
        return match base {
            Base::Unset => ParamResult::Unset,
            other => other.map(single_quote_value).into_result(),
        };
    };
    let pairs: Vec<(String, String)> = match described_variable(spec, state).map(|(_, v)| v.value) {
        Some(VarValue::Indexed(a)) => a
            .str_entries()
            .map(|(i, v)| (i.to_string(), v.to_owned()))
            .collect(),
        Some(VarValue::Assoc(m)) => m
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        _ => list
            .items
            .iter()
            .enumerate()
            .map(|(i, v)| ((i + 1).to_string(), v.clone()))
            .collect(),
    };
    let assoc = state.is_assoc(spec.name);
    if quoted_pairs {
        let text = if assoc {
            pairs
                .iter()
                .map(|(k, v)| format!("{} {} ", quote_assoc_key(k), double_quote_value(v)))
                .collect::<String>()
        } else {
            pairs
                .iter()
                .map(|(k, v)| format!("{} {}", k, double_quote_value(v)))
                .collect::<Vec<_>>()
                .join(" ")
        };
        return ParamResult::Scalar(text);
    }
    ParamResult::List {
        items: pairs.into_iter().flat_map(|(k, v)| [k, v]).collect(),
        star: list.star,
    }
}

/// `${v@P}`: expand the prompt escapes bash's `PS1` understands.
fn expand_prompt(text: &str, state: &ShellState) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let Some(code) = chars.next() else {
            out.push('\\');
            break;
        };
        match code {
            'u' => out.push_str(&std::env::var("USER").unwrap_or_else(|_| {
                nix::unistd::User::from_uid(nix::unistd::getuid())
                    .ok()
                    .flatten()
                    .map(|u| u.name)
                    .unwrap_or_default()
            })),
            'h' => out.push_str(state.hostname.split('.').next().unwrap_or("")),
            'H' => out.push_str(&state.hostname),
            'w' | 'W' => {
                let cwd = std::env::current_dir()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let home = state.get_var("HOME").unwrap_or("").to_string();
                let shown = if code == 'W' {
                    if cwd == home {
                        "~".to_string()
                    } else {
                        cwd.rsplit('/')
                            .next()
                            .filter(|s| !s.is_empty())
                            .unwrap_or("/")
                            .to_string()
                    }
                } else if !home.is_empty() && (cwd == home || cwd.starts_with(&format!("{home}/")))
                {
                    format!("~{}", &cwd[home.len()..])
                } else {
                    cwd
                };
                out.push_str(&shown);
            }
            '$' => out.push(if nix::unistd::geteuid().is_root() {
                '#'
            } else {
                '$'
            }),
            's' => out.push_str(
                std::path::Path::new(&state.arg0)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("jsh"),
            ),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            'a' => out.push('\x07'),
            'e' => out.push('\x1b'),
            '\\' => out.push('\\'),
            '[' | ']' => {}
            other => {
                out.push('\\');
                out.push(other);
            }
        }
    }
    out
}

/// Is this `${...}` body a plain parameter that [`super::expand_variable`]
/// already answers (`name`, `1`, `?`), rather than a form this module owns?
pub(super) fn is_simple_parameter(body: &str) -> bool {
    match split_param(body) {
        Some((name, None, "")) => name != "@" && name != "*",
        _ => false,
    }
}

/// Does `word` start with a `[key]=` subscript, as an element of a compound
/// assignment can? Returns the raw key, whether it is `+=`, and the value's
/// parts.
pub(super) fn keyed_element(word: &Word) -> Option<(String, bool, Word)> {
    let (WordPart::Glob(head), rest) = word.split_first()? else {
        return None;
    };
    let key = head.strip_prefix('[')?.strip_suffix(']')?;
    let (first_rest, tail) = rest.split_first()?;
    let WordPart::Literal(text) = first_rest else {
        return None;
    };
    let (append, value_start) = if let Some(v) = text.strip_prefix("+=") {
        (true, v)
    } else {
        (false, text.strip_prefix('=')?)
    };
    let mut value: Word = Vec::with_capacity(tail.len() + 1);
    if !value_start.is_empty() {
        // Literal text is final: its escapes were already resolved.
        value.push(WordPart::Literal(value_start.to_string()));
    }
    value.extend(tail.iter().cloned());
    Some((key.to_string(), append, value))
}

#[cfg(test)]
mod tests {
    use super::split_param;

    // An unclosed subscript used to panic on a reversed byte range.
    #[test]
    fn split_param_handles_nested_and_unclosed_subscripts() {
        for key in ["0", "@", "", "${b[0]}"] {
            let body = format!("a[{key}]");
            assert_eq!(split_param(&body), Some(("a", Some(key), "")));
        }
        for body in ["a[", "a[}", "a[0}", "[", "[]", ""] {
            assert_eq!(split_param(body), None, "{body}");
        }
        assert_eq!(split_param("plain"), Some(("plain", None, "")));
    }
}
