//! The builtins that create, inspect and remove variables: `declare` (and its
//! synonym `typeset`), `local`, `export`, `readonly` and `unset`.
//!
//! They share one argument model. Options come first, `-x` turning an
//! attribute on and `+x` turning it off; every other argument is `name`,
//! `name=value`, `name+=value`, `name[sub]=value` or a compound assignment
//! `name=(...)`. A compound assignment the parser saw unquoted arrives as its
//! source text together with its index (see `SimpleCommand::compound_args`)
//! and is bound while expanding the command words. A quoted operand
//! (`declare -a 'xs=(1 2)'`) is only treated as compound for an array.

use std::borrow::Cow;
use std::io::{self, Write};

use crate::environment::{is_valid_identifier, AbortKind, ShellState};
use crate::io_guard::diagnostic;
use crate::variables::{
    declare_line, split_subscripted, CompoundElement, Slot, VarAttrs, VarValue, Variable,
};

/// Which builtin is running; they differ in scope and defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeclKind {
    /// `declare` / `typeset`: local inside a function unless `-g`.
    Declare,
    /// `local`: only inside a function.
    Local,
    /// `export`: the visible variable, exported.
    Export,
    /// `readonly`: the visible variable, made readonly.
    Readonly,
}

impl DeclKind {
    fn name(self) -> &'static str {
        match self {
            DeclKind::Declare => "declare",
            DeclKind::Local => "local",
            DeclKind::Export => "export",
            DeclKind::Readonly => "readonly",
        }
    }
}

/// Parsed options of a declaration builtin.
#[derive(Debug, Default)]
struct DeclOptions {
    on: VarAttrs,
    off: VarAttrs,
    print: bool,
    global: bool,
    functions: bool,
    function_names: bool,
    plus_function: bool,
    /// `local -I` / `declare -I`: a new local inherits the shadowed
    /// variable's value and attributes.
    inherit: bool,
    /// The builtin will see the name again after word expansion.
    preparing_compound: bool,
}

/// Run `declare`, `typeset`, `local`, `export` or `readonly` with already
/// expanded `args`. `compound` identifies syntactic compound operands,
/// including names already bound while expanding the command words.
pub fn run_declaration(
    name: &str,
    args: &[String],
    compound: &[usize],
    state: &mut ShellState,
) -> i32 {
    match name {
        "declare" | "typeset" => declaration(DeclKind::Declare, args, compound, state),
        "local" => declaration(DeclKind::Local, args, compound, state),
        "export" => declaration(DeclKind::Export, args, compound, state),
        "readonly" => declaration(DeclKind::Readonly, args, compound, state),
        "unset" => unset(args, state),
        _ => crate::builtins::run_builtin(name, args, state),
    }
}

pub fn declare(args: &[String], state: &mut ShellState) -> i32 {
    declaration(DeclKind::Declare, args, &[], state)
}

pub fn local(args: &[String], state: &mut ShellState) -> i32 {
    declaration(DeclKind::Local, args, &[], state)
}

pub fn export(args: &[String], state: &mut ShellState) -> i32 {
    declaration(DeclKind::Export, args, &[], state)
}

pub fn readonly(args: &[String], state: &mut ShellState) -> i32 {
    declaration(DeclKind::Readonly, args, &[], state)
}

fn usage_error(kind: DeclKind, option: &str) -> i32 {
    diagnostic(format_args!(
        "jsh: {}: {}: invalid option",
        kind.name(),
        option
    ));
    let usage = match kind {
        DeclKind::Declare => "declare [-aAfFgiIlnrtux] [-p] [name[=value] ...]",
        DeclKind::Local => "local [option] name[=value] ...",
        DeclKind::Export => "export [-fn] [name[=value] ...] or export -p",
        DeclKind::Readonly => "readonly [-aAf] [name[=value] ...] or readonly -p",
    };
    diagnostic(format_args!("{}: usage: {}", kind.name(), usage));
    2
}

/// Parse leading options; returns the options and the index of the first
/// operand, or the invalid option for the builtin to diagnose.
fn parse_options(kind: DeclKind, args: &[String]) -> Result<(DeclOptions, usize), String> {
    let mut opts = DeclOptions::default();
    let allowed = match kind {
        DeclKind::Declare | DeclKind::Local => "aAfFgiIlnrtuxcp",
        DeclKind::Export => "fnp",
        DeclKind::Readonly => "aAfp",
    };
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--" {
            i += 1;
            break;
        }
        // A lone `-` is an operand. In particular, `local -p -` queries
        // the option snapshot without taking one.
        let (turn_on, letters) = match arg.as_bytes().first() {
            Some(b'-') if arg.len() > 1 => (true, &arg[1..]),
            // Only declare/typeset and local accept plus options. Export
            // and readonly diagnose +p as a name and continue with the rest.
            Some(b'+') if arg.len() > 1 && matches!(kind, DeclKind::Declare | DeclKind::Local) => {
                (false, &arg[1..])
            }
            _ => break,
        };
        let mut case_on = 0;
        for letter in letters.chars() {
            if !allowed.contains(letter) {
                return Err(format!("{}{}", &arg[..1], letter));
            }
            match (kind, letter) {
                (_, 'p') => opts.print = true,
                (_, 'g') => opts.global = turn_on,
                // Like -g, -I controls scope rather than a stored attribute.
                // Bash requests inheritance for both -I and +I.
                (_, 'I') => opts.inherit = true,
                (_, 'F') => {
                    opts.functions = true;
                    opts.function_names = true;
                }
                (_, 'f') => {
                    opts.functions = true;
                    opts.plus_function = !turn_on;
                }
                // `export -n` removes the export attribute.
                (DeclKind::Export, 'n') => opts.off.insert(VarAttrs::EXPORT),
                (_, letter) => {
                    let attr = VarAttrs::from_letter(letter).expect("letter is allowed");
                    if turn_on {
                        if attr.intersects(VarAttrs::CASE) {
                            case_on += 1;
                        }
                        opts.on.insert(attr);
                        opts.off.remove(attr);
                    } else {
                        opts.off.insert(attr);
                        opts.on.remove(attr);
                    }
                }
            }
        }
        // Bash keeps at most one case attribute; asking for two of them at
        // once (`declare -lu`) leaves the variable with neither.
        if case_on > 1 {
            opts.on.remove(VarAttrs::CASE);
        }
        i += 1;
    }
    match kind {
        DeclKind::Export => opts.on.insert(VarAttrs::EXPORT),
        DeclKind::Readonly => opts.on.insert(VarAttrs::READONLY),
        _ => {}
    }
    // With no operands `export -n` still lists only exported names.
    if opts.off.contains(VarAttrs::EXPORT) && i < args.len() {
        opts.on.remove(VarAttrs::EXPORT);
    }
    Ok((opts, i))
}

/// In `declare -a a=(one) b="$a"` Bash binds `a` while expanding that
/// word. The builtin receives its name and applies the remaining attributes
/// only after redirections succeed.
pub(crate) fn expand_compound_argument(
    expanded: &[String],
    raw: &str,
    state: &mut ShellState,
) -> String {
    let kind = match expanded[0].as_str() {
        "declare" | "typeset" => DeclKind::Declare,
        "local" => DeclKind::Local,
        "export" => DeclKind::Export,
        "readonly" => DeclKind::Readonly,
        _ => unreachable!("compound argument of a declaration builtin"),
    };
    let (mut opts, _) = parse_options(kind, &expanded[1..]).unwrap_or_default();
    opts.preparing_compound = true;
    let deferred = VarAttrs::READONLY
        .union(VarAttrs::EXPORT)
        .union(VarAttrs::TRACE)
        .union(VarAttrs::NAMEREF);
    opts.on.remove(deferred);
    opts.off
        .remove(deferred.union(VarAttrs::ARRAY).union(VarAttrs::ASSOC));
    // An ordinary refusal (e.g. a readonly outer variable) does not stop
    // later words. The builtin will still see this name and report failure.
    // True expansion errors remain in state for the word loop to stop on.
    let _ = declare_one(kind, &opts, raw, true, state, &mut Vec::new());
    split_operand(raw).name.to_string()
}

fn declaration(kind: DeclKind, args: &[String], compound: &[usize], state: &mut ShellState) -> i32 {
    let (opts, first) = match parse_options(kind, args) {
        Ok(parsed) => parsed,
        Err(option) => return usage_error(kind, &option),
    };
    let operands = &args[first..];

    if kind == DeclKind::Local {
        let Some(scope) = state.function_scope() else {
            diagnostic(format_args!("jsh: local: can only be used in a function"));
            return 1;
        };
        if operands.is_empty() || (opts.print && !opts.functions) {
            return print_locals(scope, operands, &opts, state);
        }
    }

    if opts.functions {
        return declare_functions(kind, &opts, operands, state);
    }

    if operands.is_empty() {
        return list_variables(kind, &opts, state);
    }

    // With operands, export and readonly apply attributes even with -p.
    if kind == DeclKind::Declare && opts.print {
        return print_variables(operands, state);
    }

    let mut status = 0;
    // Bash 5.2 defers merging prefixes reached through local namerefs.
    let mut merge = Vec::new();
    for (offset, operand) in operands.iter().enumerate() {
        if kind == DeclKind::Local && operand == "-" {
            if !state.save_options_for_function() {
                status = 1;
            }
            continue;
        }
        let is_compound = compound.contains(&(first + offset));
        if declare_one(kind, &opts, operand, is_compound, state, &mut merge).is_err() {
            if let Some(code) = crate::executor::report_expansion_error(state) {
                return code;
            }
            status = 1;
        }
    }
    if !merge.is_empty() {
        state.merge_command_prefixes(merge, kind == DeclKind::Readonly);
        if let Some(code) = crate::executor::report_expansion_error(state) {
            return code;
        }
    }
    status
}

pub(crate) const FUNCTION_ATTRIBUTES: VarAttrs = VarAttrs::READONLY
    .union(VarAttrs::TRACE)
    .union(VarAttrs::EXPORT);

impl ShellState {
    pub(crate) fn function_attributes(&self, name: &str) -> VarAttrs {
        self.function_attrs.get(name).copied().unwrap_or_default()
    }

    /// The environment is an outbound format only. Never parse inherited
    /// environment entries as shell programs during initialization.
    pub(crate) fn refresh_function_export(&self, name: &str) {
        if self.function_attributes(name).contains(VarAttrs::EXPORT) {
            if let Some(body) = self.functions.get(name) {
                let value = crate::parser::unparse::exported_function(body);
                crate::environment::set_env_checked(&format!("BASH_FUNC_{name}%%"), &value);
            }
        }
    }

    pub(crate) fn set_function_attributes(&mut self, name: &str, attrs: VarAttrs) {
        let was_exported = self.function_attributes(name).contains(VarAttrs::EXPORT);
        if attrs.is_empty() {
            self.function_attrs.remove(name);
        } else {
            self.function_attrs.insert(name.to_owned(), attrs);
        }
        if was_exported && !attrs.contains(VarAttrs::EXPORT) {
            crate::environment::remove_env_checked(&format!("BASH_FUNC_{name}%%"));
        } else if !was_exported {
            self.refresh_function_export(name);
        }
    }

    fn unset_function(&mut self, name: &str) -> bool {
        if self.function_attributes(name).contains(VarAttrs::READONLY) {
            diagnostic(format_args!(
                "jsh: unset: {name}: cannot unset: readonly function"
            ));
            return false;
        }
        self.set_function_attributes(name, VarAttrs::NONE);
        self.functions.remove(name);
        self.call_stack.forget_function(name);
        true
    }
}

/// Use a buffer private to the builtin so a failed redirect cannot replay
/// output after fd 1 has been restored. Bash diagnoses all write errors, but
/// some unqualified listings return success even after a failed write.
fn declaration_output(
    kind: DeclKind,
    fail_on_write: bool,
    write: impl FnOnce(&mut io::BufWriter<crate::builtins::StdoutFd>) -> io::Result<i32>,
) -> i32 {
    let _ = io::stdout().flush();
    let mut output = io::BufWriter::new(crate::builtins::StdoutFd);
    let result = write(&mut output).and_then(|status| output.flush().map(|()| status));
    let _ = output.into_parts();
    match result {
        Ok(status) => status,
        Err(error) => {
            diagnostic(format_args!("jsh: {}: write error: {error}", kind.name()));
            i32::from(fail_on_write)
        }
    }
}

fn print_function(
    output: &mut impl Write,
    state: &ShellState,
    name: &str,
    names_only: bool,
    show_attrs: bool,
) -> io::Result<()> {
    if !names_only {
        writeln!(
            output,
            "{}",
            crate::parser::unparse::format_function(name, &state.functions[name])
        )?;
    }
    let attrs = state.function_attributes(name);
    if names_only && !show_attrs {
        if state.shell_opts.shopt_opts.get("extdebug") == Some(&true) {
            if let Some((line, source)) = state.call_stack.function_location(name) {
                return writeln!(output, "{name} {line} {source}");
            }
        }
        writeln!(output, "{name}")?;
    } else if show_attrs && (names_only || !attrs.is_empty()) {
        writeln!(output, "declare -f{} {name}", attrs.letters())?;
    }
    Ok(())
}

/// A listing with no operands selects functions by attribute. With operands
/// an attribute flag changes that function, unless declare -p was requested.
fn declare_functions(
    kind: DeclKind,
    opts: &DeclOptions,
    operands: &[String],
    state: &mut ShellState,
) -> i32 {
    let changes = opts.on.union(opts.off);
    if !FUNCTION_ATTRIBUTES.contains(changes) {
        diagnostic(format_args!(
            "jsh: {}: invalid function attributes",
            kind.name()
        ));
        return 1;
    }
    let declares = matches!(kind, DeclKind::Declare | DeclKind::Local);
    if operands.is_empty() {
        return declaration_output(kind, !declares, |output| {
            let mut names: Vec<_> = state.functions.keys().collect();
            names.sort_unstable();
            for name in names {
                if opts.on.is_empty() || state.function_attributes(name).intersects(opts.on) {
                    print_function(output, state, name, opts.function_names, true)?;
                }
            }
            Ok(0)
        });
    }
    if declares && (opts.print || changes.is_empty()) {
        return declaration_output(kind, true, |output| {
            let mut status = 0;
            for name in operands {
                if !state.functions.contains_key(name) {
                    if opts.print {
                        output.flush()?;
                        diagnostic(format_args!("jsh: {}: {name}: not found", kind.name()));
                    }
                    status = 1;
                } else if !opts.plus_function {
                    print_function(output, state, name, opts.function_names, opts.print)?;
                }
            }
            Ok(status)
        });
    }
    let mut status = 0;
    for name in operands {
        if !state.functions.contains_key(name) {
            if !declares {
                diagnostic(format_args!("jsh: {}: {name}: not a function", kind.name()));
            }
            status = 1;
            continue;
        }
        let mut attrs = state.function_attributes(name);
        if attrs.contains(VarAttrs::READONLY) && opts.off.contains(VarAttrs::READONLY) {
            diagnostic(format_args!(
                "jsh: {}: {name}: readonly function",
                kind.name()
            ));
            status = 1;
            continue;
        }
        if opts.on.contains(VarAttrs::EXPORT) && name.contains(['/', '=', '\0']) {
            diagnostic(format_args!("jsh: {}: {name}: cannot export", kind.name()));
            status = 1;
            continue;
        }
        attrs.remove(opts.off);
        attrs.insert(opts.on);
        state.set_function_attributes(name, attrs);
    }
    status
}

/// Does `var` pass the attribute filter of `declare -x` / `readonly -p` style
/// listings?
fn matches_filter(var: &Variable, on: VarAttrs) -> bool {
    // -a and -A restrict the array kind. Other flags match any of the
    // requested attributes: -rx lists readonly or exported variables.
    if (on.contains(VarAttrs::ARRAY) && !var.is_indexed())
        || (on.contains(VarAttrs::ASSOC) && !var.is_assoc())
    {
        return false;
    }
    let mut attrs = on;
    attrs.remove(VarAttrs::ARRAY.union(VarAttrs::ASSOC));
    attrs.is_empty() || var.attrs.intersects(attrs)
}

/// List the current function's declarations, including unset ones. Bare
/// `local` and `local -p` sort only this scope, independent of the size of
/// the environment. Named queries preserve operand order and duplicates.
fn print_locals(scope: usize, names: &[String], opts: &DeclOptions, state: &ShellState) -> i32 {
    let locals = &state.local_vars_stack[scope].vars;
    declaration_output(DeclKind::Local, !names.is_empty(), |output| {
        let mut status = 0;
        if names.is_empty() {
            if state.has_saved_options(true) {
                writeln!(output, "local -")?;
            }
            let mut entries: Vec<_> = locals
                .iter()
                .filter(|(_, v)| !v.attrs.contains(VarAttrs::TEMP_TARGET))
                .collect();
            entries.sort_unstable_by_key(|(name, _)| *name);
            for (name, var) in entries {
                if opts.function_names && !var.is_array() {
                    let declaration = Variable {
                        attrs: var.attrs,
                        value: VarValue::Unset,
                    };
                    writeln!(output, "{}", declare_line(name, &declaration))?;
                } else {
                    writeln!(output, "{}", declare_line(name, var))?;
                }
            }
        } else {
            for name in names {
                if name == "-" && state.has_saved_options(true) {
                    if state.get_var("JSH_EXEC_COMPAT") == Some("5.2") {
                        writeln!(output, "declare -- -")?;
                    } else {
                        writeln!(output, "local -")?;
                    }
                } else if let Some(var) = locals.get(name).filter(|v| {
                    !v.attrs.contains(VarAttrs::TEMP_TARGET)
                        && state.slot_of(name) == Some(Slot::Local(scope))
                }) {
                    writeln!(output, "{}", declare_line(name, var))?;
                } else {
                    output.flush()?;
                    diagnostic(format_args!("jsh: local: {name}: not found"));
                    status = 1;
                }
            }
        }
        Ok(status)
    })
}

/// `declare`, `declare -p`, `export`, `readonly` and friends with no names.
fn list_variables(kind: DeclKind, opts: &DeclOptions, state: &ShellState) -> i32 {
    // Bare `declare`/`typeset` print `name=value` lines like `set`.
    let set_style = !opts.print && opts.on.is_empty() && kind == DeclKind::Declare;
    declaration_output(kind, set_style || kind != DeclKind::Declare, |output| {
        if opts.print
            && opts.on.is_empty()
            && kind == DeclKind::Declare
            && state.has_saved_options(false)
        {
            writeln!(output, "local -")?;
        }
        for (name, _, var) in state.visible_variables() {
            // Environment entries whose names are not identifiers (exported
            // functions, `BASH_FUNC_f%%`) are passed through, never listed.
            if !is_valid_identifier(name) || !matches_filter(var, opts.on) {
                continue;
            }
            if set_style {
                if let Some(line) = set_style_line(name, var) {
                    writeln!(output, "{line}")?;
                }
            } else {
                writeln!(output, "{}", declare_line(name, var))?;
            }
        }
        Ok(0)
    })
}

/// One line of `set` / bare `declare` output: `name=value` with the value
/// quoted the way bash's `set` quotes it, `name=(...)` for arrays.
pub fn set_style_line(name: &str, var: &Variable) -> Option<String> {
    match &var.value {
        VarValue::Unset => None,
        VarValue::Scalar(s) | VarValue::ByteScalar { text: s, .. } => {
            Some(format!("{}={}", name, quote_for_set(s)))
        }
        array => Some(format!(
            "{}={}",
            name,
            crate::variables::array_assignment_body(array)
        )),
    }
}

/// Bash's `set` output quoting: bare when nothing needs protecting, `'...'`
/// otherwise, `$'...'` for control characters.
fn quote_for_set(value: &str) -> String {
    let plain = !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_alphanumeric() || "_-./:,+%@=".contains(c));
    if plain {
        value.to_string()
    } else {
        crate::variables::single_quote_value(value)
    }
}

/// `declare -p NAME...` inspects each name regardless of its attributes.
fn print_variables(names: &[String], state: &ShellState) -> i32 {
    declaration_output(DeclKind::Declare, true, |output| {
        let mut status = 0;
        for name in names {
            if name == "-" && state.has_saved_options(false) {
                writeln!(output, "declare -- -")?;
            } else if let Some(var) = state.find_variable(name) {
                writeln!(output, "{}", declare_line(name, var))?;
            } else {
                output.flush()?;
                diagnostic(format_args!("jsh: declare: {name}: not found"));
                status = 1;
            }
        }
        Ok(status)
    })
}

/// The parts of one operand.
struct Operand<'a> {
    name: &'a str,
    subscript: Option<&'a str>,
    append: bool,
    value: Option<&'a str>,
}

fn split_operand(text: &str) -> Operand<'_> {
    match crate::parser::parse::split_expanded_assignment_word(text) {
        Some((lhs, append, value)) => {
            let (name, subscript) = match split_subscripted(lhs) {
                Some((name, sub)) => (name, Some(sub)),
                None => (lhs, None),
            };
            Operand {
                name,
                subscript,
                append,
                value: Some(value),
            }
        }
        None => Operand {
            name: text,
            subscript: None,
            append: false,
            value: None,
        },
    }
}

/// Report an error for one operand; the builtin's status becomes 1.
fn fail(kind: DeclKind, message: String) -> Result<(), ()> {
    diagnostic(format_args!("jsh: {}: {}", kind.name(), message));
    Err(())
}

/// Find (or create) the variable a declaration operates on.
fn declaration_slot(
    kind: DeclKind,
    opts: &DeclOptions,
    name: &str,
    state: &mut ShellState,
) -> Result<Slot, String> {
    if opts.global {
        return Ok(state.declare_global(name));
    }
    if declaration_function_scope(kind, state).is_some() {
        return state.declare_local_with_inheritance(name, opts.inherit);
    }
    Ok(match state.slot_of(name) {
        Some(slot) => slot,
        None => state.declare_global(name),
    })
}

fn declaration_function_scope(kind: DeclKind, state: &ShellState) -> Option<usize> {
    if matches!(kind, DeclKind::Declare | DeclKind::Local) {
        return state.function_scope();
    }
    None
}

fn declaration_prior_variable<'a>(
    kind: DeclKind,
    opts: &DeclOptions,
    name: &str,
    state: &'a ShellState,
) -> Option<&'a Variable> {
    if opts.global {
        state.var_at(Slot::Global, name)
    } else if let Some(scope) = declaration_function_scope(kind, state) {
        state.var_at(Slot::Local(scope), name).or_else(|| {
            if opts.inherit || state.localvar_inherit() {
                state.find_variable(name)
            } else {
                None
            }
        })
    } else {
        state.find_variable(name)
    }
}

fn validate_attribute_operand(
    kind: DeclKind,
    opts: &DeclOptions,
    operand: &Operand<'_>,
    state: &mut ShellState,
) -> Result<(), ()> {
    let name = operand.name;
    if let Some(value) = operand.value {
        if let Some(reference) = state
            .find_variable(name)
            .filter(|var| var.attrs.contains(VarAttrs::NAMEREF))
        {
            // A direct assignment can initialize a bare nameref. An
            // assignment through another reference cannot supply its name.
            if reference.scalar_value().is_none() {
                if !(is_valid_identifier(value) || split_subscripted(value).is_some()) {
                    return fail(kind, format!("`{value}': not a valid identifier"));
                }
            } else if state.resolve_nameref(name).is_ok_and(|target| {
                target.subscript.is_none()
                    && state.find_variable(&target.name).is_some_and(|var| {
                        var.attrs.contains(VarAttrs::NAMEREF) && var.scalar_value().is_none()
                    })
            }) {
                if opts.off.contains(VarAttrs::EXPORT) {
                    return Err(());
                }
                return fail(kind, "`': not a valid identifier".to_string());
            }
        }
    }
    Ok(())
}

fn assign_attribute_value(
    state: &mut ShellState,
    name: &str,
    value: &str,
    append: bool,
) -> Result<(), ()> {
    let result = state.try_assign_scalar(name, value, append);
    attribute_result(state, result)
}

fn assign_prefix_value(
    state: &mut ShellState,
    name: &str,
    prefix: &mut Variable,
    append: bool,
) -> Result<(), ()> {
    let slot = state.slot_of(name).unwrap_or(Slot::Global);
    let result = state.try_assign_prefix_value_at(slot, name, prefix, append);
    attribute_result(state, result)
}

fn attribute_result(
    state: &mut ShellState,
    result: Result<(), (String, AbortKind)>,
) -> Result<(), ()> {
    if let Err((message, kind)) = result {
        if kind == AbortKind::Line {
            state.report_assignment_error(&message);
        } else {
            state.raise_expansion_error(message, kind);
        }
        return Err(());
    }
    Ok(())
}

/// Find the assignment slot below the command's exported scalar.
fn prefix_caller_slot(state: &ShellState, name: &str) -> Option<Slot> {
    state.command_prefix_variable(name)?;
    let scopes = &state.local_vars_stack;
    Some(
        scopes[..scopes.len() - 1]
            .iter()
            .rposition(|s| s.vars.contains_key(name))
            .map_or(Slot::Global, Slot::Local),
    )
}

/// Initializing a local nameref leaves the raw prefix on the reference
/// itself. Its second write goes to the named variable. For a self-reference
/// Bash looks outside the declaring function for that variable.
fn promote_local_referent(
    state: &mut ShellState,
    name: &str,
    value: &str,
    attrs: VarAttrs,
    explicit: bool,
) -> Result<(), ()> {
    let Some(Slot::Local(scope)) = state.slot_of(name) else {
        return Ok(());
    };
    if state.find_variable(name).and_then(Variable::scalar_value) != Some(name) {
        // A prefix on the new target supplies arithmetic reads during
        // this write. Assignment and attributes belong to its caller.
        if let Ok(target) = state.resolve_nameref(name) {
            if let Some(slot) =
                prefix_caller_slot(state, &target.name).filter(|_| target.subscript.is_none())
            {
                let previous = state.var_at(slot, &target.name);
                if !previous.is_some_and(|v| v.attrs.contains(VarAttrs::NAMEREF)) {
                    if !explicit && previous.is_some_and(|v| v.attrs.contains(VarAttrs::READONLY)) {
                        diagnostic(format_args!("jsh: {}: readonly variable", target.name));
                    } else {
                        let result = state.try_assign_scalar_at(slot, &target.name, value, false);
                        attribute_result(state, result)?;
                    }
                    state
                        .var_at_mut(slot, &target.name)
                        .ok_or(())?
                        .attrs
                        .insert(attrs);
                    return Ok(());
                }
            }
        }
        if !explicit
            && state
                .resolved_variable(name)
                .is_some_and(|v| v.attrs.contains(VarAttrs::READONLY))
        {
            diagnostic(format_args!("jsh: {name}: readonly variable"));
            state.set_attrs(name, attrs, VarAttrs::NONE);
            return Ok(());
        }
        return promote_reference_target(state, name, value, attrs);
    }
    let slot = state.local_vars_stack[..scope]
        .iter()
        .rposition(|s| s.vars.contains_key(name))
        .map_or(Slot::Global, Slot::Local);
    if let Some(outer) = state.var_at(slot, name) {
        if outer.attrs.contains(VarAttrs::NAMEREF) {
            if let Some(target) = outer
                .scalar_value()
                .filter(|s| is_valid_identifier(s))
                .map(str::to_owned)
            {
                if !explicit
                    && state
                        .resolved_variable(&target)
                        .is_some_and(|v| v.attrs.contains(VarAttrs::READONLY))
                {
                    diagnostic(format_args!("jsh: {target}: readonly variable"));
                } else {
                    assign_attribute_value(state, &target, value, false)?;
                }
                state.set_attrs(&target, attrs, VarAttrs::NONE);
            }
            return Ok(());
        }
        if !explicit && outer.attrs.contains(VarAttrs::READONLY) {
            diagnostic(format_args!("jsh: {name}: readonly variable"));
            return Ok(());
        }
    }
    let mut prefix = Variable::exported(value);
    let assigned = state.try_assign_prefix_value_at(slot, name, &mut prefix, false);
    attribute_result(state, assigned)?;
    state.var_at_mut(slot, name).ok_or(())?.attrs.insert(attrs);
    Ok(())
}

/// Export and readonly assign an explicit operand in the caller first.
/// Setting an attribute then promotes the raw temporary value as a new
/// assignment, even for +=. With -n only the explicit write survives.
fn promote_prefix(
    kind: DeclKind,
    opts: &DeclOptions,
    operand: &Operand<'_>,
    state: &mut ShellState,
    prefix: &mut Variable,
) -> Result<(), ()> {
    let name = operand.name;
    if matches!(state.slot_of(name), Some(Slot::Local(_)))
        && state
            .find_variable(name)
            .is_some_and(|v| v.attrs.contains(VarAttrs::NAMEREF) && v.scalar_value().is_some())
    {
        if opts.off.contains(VarAttrs::EXPORT) {
            return operand.value.map_or(Ok(()), |value| {
                if let Ok(target) = state.resolve_nameref(name) {
                    if let Some(result) = state.with_exposed_prefix(&target.name, |state, _| {
                        assign_attribute_value(state, name, value, operand.append)
                    }) {
                        return result;
                    }
                }
                assign_attribute_value(state, name, value, operand.append)
            });
        }
        if kind == DeclKind::Readonly {
            prefix.attrs.insert(VarAttrs::READONLY);
        }
        if let Some(value) = operand.value {
            prefix.value = VarValue::Scalar(value.to_owned());
        }
        let value = prefix.scalar_value().unwrap_or_default();
        return promote_local_referent(state, name, value, prefix.attrs, operand.value.is_some());
    }
    if state
        .find_variable(name)
        .is_some_and(|v| v.attrs.contains(VarAttrs::READONLY))
    {
        // A previous operand (or typed global declaration) already set
        // readonly. Bash warns on the repeated promotion but still exports.
        diagnostic(format_args!("jsh: {name}: readonly variable"));
        if operand.value.is_some() {
            return Err(());
        }
        let slot = state.slot_of(name).ok_or(())?;
        state
            .var_at_mut(slot, name)
            .ok_or(())?
            .attrs
            .insert(VarAttrs::EXPORT);
        state.sync_env(name);
        return Ok(());
    }
    let bound_reference = |state: &ShellState| {
        state
            .find_variable(name)
            .is_some_and(|v| v.attrs.contains(VarAttrs::NAMEREF) && v.scalar_value().is_some())
    };
    if bound_reference(state) {
        if prefix.attrs.contains(VarAttrs::READONLY) && operand.value.is_some() {
            return fail(kind, format!("{name}: readonly variable"));
        }
        return Ok(());
    }
    if let Some(value) = operand.value {
        validate_attribute_operand(kind, opts, operand, state)?;
        prefix.value = VarValue::Scalar(value.to_owned());
        assign_prefix_value(state, name, prefix, operand.append)?;
        if kind == DeclKind::Readonly {
            prefix.attrs.insert(VarAttrs::READONLY);
        }
        // The explicit write may have initialized a bare reference. Its
        // new referent has no corresponding temporary binding to promote.
        if bound_reference(state) {
            if !opts.off.contains(VarAttrs::EXPORT) {
                return promote_local_referent(state, name, value, prefix.attrs, false);
            }
            return Ok(());
        }
    }
    if opts.off.contains(VarAttrs::EXPORT) {
        return Ok(());
    }
    let value = prefix.scalar_value().unwrap_or_default();
    let replacement = Operand {
        value: Some(value),
        append: false,
        ..*operand
    };
    if validate_attribute_operand(kind, opts, &replacement, state).is_err() {
        // A bad target supplied only by the prefix is diagnosed without
        // failing the attribute-only operand.
        return Ok(());
    }
    assign_prefix_value(state, name, prefix, false)?;
    let slot = state.slot_of(name).ok_or(())?;
    let var = state.var_at_mut(slot, name).ok_or(())?;
    var.attrs.insert(VarAttrs::EXPORT);
    if kind == DeclKind::Readonly {
        var.attrs.insert(VarAttrs::READONLY);
    }
    state.sync_env(name);
    Ok(())
}

/// Export and readonly perform ordinary assignments before setting attributes.
/// The attribute step is independent: even a refused write to a readonly
/// value can change whether that value reaches the child environment.
fn set_variable_attribute(
    kind: DeclKind,
    opts: &DeclOptions,
    operand: &Operand<'_>,
    state: &mut ShellState,
) -> Result<(), ()> {
    let name = operand.name;
    if let Some(result) = state.with_exposed_prefix(name, |state, prefix| {
        promote_prefix(kind, opts, operand, state, prefix)
    }) {
        return result;
    }
    validate_attribute_operand(kind, opts, operand, state)?;
    let assigned = operand.value.map_or(Ok(()), |value| {
        assign_attribute_value(state, name, value, operand.append)
    });
    // A readonly refusal still permits changing the export flag. An
    // expansion failure aborts the entire command before changing flags.
    if state.expansion_error.is_some() {
        return Err(());
    }
    let target = match state.resolve_nameref(name) {
        Ok(target) => target,
        Err(message) => {
            // A circular reference has no target to mark. Bash warns
            // but preserves the result of any preceding assignment.
            diagnostic(format_args!("jsh: warning: {message}"));
            return assigned;
        }
    };
    let unexport = opts.off.contains(VarAttrs::EXPORT);
    // An element can receive a value, but cannot itself have attributes.
    // Resolving its spelling here must not evaluate the subscript again.
    if let Some(index) = target.subscript {
        if !unexport {
            diagnostic(format_args!(
                "jsh: {}: `{}[{index}]': not a valid identifier",
                kind.name(),
                target.name
            ));
        }
        return assigned;
    }
    let name = target.name;
    let slot = match state.slot_of(&name) {
        Some(slot) => slot,
        None if unexport => return assigned,
        None => state.declare_global(&name),
    };
    let var = state
        .var_at_mut(slot, &name)
        .expect("attribute slot exists");
    if var.attrs.contains(VarAttrs::NAMEREF) {
        if !unexport {
            diagnostic(format_args!(
                "jsh: {}: `': not a valid identifier",
                kind.name()
            ));
        }
        return assigned;
    }
    if unexport {
        var.attrs.remove(VarAttrs::EXPORT);
    } else if kind == DeclKind::Export {
        var.attrs.insert(VarAttrs::EXPORT);
    } else {
        var.attrs.insert(VarAttrs::READONLY);
    }
    state.sync_env(&name);
    assigned
}

/// A local nameref writes through a prefix on its target. Its attributes
/// affect the temporary binding only. Bash 5.2 also merges that binding
/// after the last operand, including when it was referenced by another name.
fn local_reference_prefix(
    opts: &DeclOptions,
    operand: &Operand<'_>,
    state: &mut ShellState,
    merge: &mut Vec<String>,
) -> Option<Result<(), ()>> {
    if opts.on.intersects(VarAttrs::ARRAY.union(VarAttrs::ASSOC)) {
        return None;
    }
    let owner = state.slot_of(operand.name)?;
    let var = state.var_at(owner, operand.name)?;
    if !var.attrs.contains(VarAttrs::NAMEREF) {
        return None;
    }
    // The prefix was installed on the final target, even if more than
    // one reference separates it from the operand. Element references
    // keep their own spelling and must not evaluate the index here.
    let target = state.resolve_nameref(operand.name).ok()?;
    if target.subscript.is_some() {
        return None;
    }
    let target = target.name;
    // Keep the prefix visible to arithmetic, but write to the caller.
    let slot = prefix_caller_slot(state, &target)?;
    if state
        .var_at(slot, &target)
        .is_some_and(|v| v.attrs.contains(VarAttrs::NAMEREF))
    {
        return None;
    }
    if !opts.off.contains(VarAttrs::EXPORT)
        && state.get_var("JSH_EXEC_COMPAT") == Some("5.2")
        && state.function_scope().is_some()
        && !merge.contains(&target)
    {
        merge.push(target.clone());
    }
    // A global reference writes to the temporary binding itself.
    if owner == Slot::Global {
        return None;
    }
    Some(operand.value.map_or(Ok(()), |value| {
        let assigned = state.try_assign_scalar_at(slot, &target, value, operand.append);
        attribute_result(state, assigned)
    }))
}

fn declare_one(
    kind: DeclKind,
    opts: &DeclOptions,
    text: &str,
    is_compound: bool,
    state: &mut ShellState,
    merge: &mut Vec<String>,
) -> Result<(), ()> {
    let operand = split_operand(text);
    if !is_valid_identifier(operand.name) {
        return fail(kind, format!("`{text}': not a valid identifier"));
    }
    if matches!(kind, DeclKind::Export | DeclKind::Readonly) {
        if let Some(subscript) = operand.subscript {
            return fail(
                kind,
                format!("`{}[{subscript}]': not a valid identifier", operand.name),
            );
        }
        if state.has_command_prefix && !is_compound {
            if let Some(result) = local_reference_prefix(opts, &operand, state, merge) {
                return result;
            }
        }
        // Only typed or syntactic array initializers need the full
        // declaration machinery. Quoted scalar values stay literal.
        if operand.value.is_none()
            || (!is_compound && !opts.on.intersects(VarAttrs::ARRAY.union(VarAttrs::ASSOC)))
        {
            return set_variable_attribute(kind, opts, &operand, state);
        }
        if !is_compound {
            // With a typed assignment, readonly first makes a global
            // declaration (-gra or -grA), then marks the visible name.
            // Even a refused array conversion still runs the second step.
            let global = DeclOptions {
                global: true,
                on: opts.on,
                ..DeclOptions::default()
            };
            let declare = |state: &mut ShellState| {
                declare_binding(kind, &global, &operand, text, false, state)
            };
            let result = state
                .with_exposed_prefix(operand.name, |state, _| declare(state))
                .unwrap_or_else(|| declare(state));
            if state.expansion_error.is_some() {
                return result;
            }
            let bare = Operand {
                value: None,
                ..operand
            };
            return result.and(set_variable_attribute(kind, opts, &bare, state));
        }
    }
    declare_binding(kind, opts, &operand, text, is_compound, state)
}

fn declare_binding(
    kind: DeclKind,
    opts: &DeclOptions,
    operand: &Operand<'_>,
    text: &str,
    is_compound: bool,
    state: &mut ShellState,
) -> Result<(), ()> {
    let mut name = Cow::Borrowed(operand.name);
    let mut element_target = None;
    let typed_readonly =
        kind == DeclKind::Readonly && opts.on.intersects(VarAttrs::ARRAY.union(VarAttrs::ASSOC));
    let mut readonly_subscript = None;

    // A new local shadows an outer nameref. Only a reference in the
    // declaration's own scope can redirect a local or global declaration.
    let changes_nameref = opts.on.union(opts.off).contains(VarAttrs::NAMEREF);
    if !changes_nameref {
        let current = if opts.global {
            state.var_at(Slot::Global, &name)
        } else {
            state.find_variable(&name)
        };
        // A fresh, unadorned local scalar needs just one insertion.
        // Keep shadowing, inheritance and attribute handling below.
        if current.is_none()
            && !is_compound
            && !opts.global
            && opts.on == VarAttrs::NONE
            && opts.off == VarAttrs::NONE
            && operand.subscript.is_none()
            && !operand.append
        {
            if let (Some(value), Some(scope)) =
                (operand.value, declaration_function_scope(kind, state))
            {
                state.bind_new_local(scope, &name, value);
                return Ok(());
            }
        }
        let in_reach = current.is_some_and(|v| v.attrs.contains(VarAttrs::NAMEREF))
            && (opts.global
                || declaration_function_scope(kind, state)
                    .is_none_or(|i| state.var_at(Slot::Local(i), &name).is_some()));
        if in_reach {
            let resolved = if opts.global {
                state.resolve_global_nameref(&name)
            } else {
                state.resolve_nameref(&name)
            };
            match resolved {
                Ok(target) if target.subscript.is_none() => {
                    // An explicitly typed array replaces the original name
                    // when its reference chain ends at an unset nameref.
                    let replace_reference = typed_readonly
                        && declaration_prior_variable(kind, opts, &target.name, state).is_some_and(
                            |var| {
                                var.attrs.contains(VarAttrs::NAMEREF)
                                    && var.scalar_value().is_none()
                            },
                        );
                    if !replace_reference {
                        name = Cow::Owned(target.name);
                    }
                }
                Ok(target) if is_compound => element_target = Some(target),
                Ok(target) if typed_readonly => {
                    name = Cow::Owned(target.name);
                    readonly_subscript = target.subscript;
                }
                Ok(_) => {}
                Err(message)
                    if typed_readonly
                        || (is_compound
                            && matches!(kind, DeclKind::Export | DeclKind::Readonly)) =>
                {
                    diagnostic(format_args!("jsh: warning: {message}"));
                }
                Err(message) => return fail(kind, message),
            }
        }
    }

    // Syntactic compound operands are expanded before a declaration installs
    // a local or changes the target's attributes.
    // A bare name here has already been bound during word expansion.
    let expanded_elements = if is_compound && operand.value.is_some() {
        let Some(parsed) = crate::parser::parse::split_compound_assignment(text) else {
            return fail(kind, format!("{name}: bad compound assignment"));
        };
        let assoc = opts.on.contains(VarAttrs::ASSOC)
            || (!opts.on.contains(VarAttrs::ARRAY)
                && declaration_prior_variable(kind, opts, &name, state)
                    .is_some_and(Variable::is_assoc));
        match expand_compound_operand(&name, &parsed.elements, assoc, state) {
            Ok(elements) => Some(elements),
            Err(()) => return Err(()),
        }
    } else {
        None
    };
    if let Some(target) = element_target {
        if declaration_function_scope(kind, state).is_some()
            && matches!(state.slot_of(operand.name), Some(Slot::Local(_)))
        {
            return Ok(());
        }
        let index = target.subscript.expect("nameref element");
        state.raise_expansion_error(
            format!("`{}[{index}]': not a valid identifier", target.name),
            AbortKind::Arithmetic,
        );
        return Err(());
    }

    let new_typed_array = typed_readonly
        && opts.global
        && state
            .var_at(Slot::Global, &name)
            .is_none_or(|var| var.attrs.contains(VarAttrs::NAMEREF));
    let slot = match declaration_slot(kind, opts, &name, state) {
        Ok(slot) => slot,
        Err(message) => {
            // `local` outside a function was rejected up front; this is a
            // readonly global the function tried to shadow.
            return fail(kind, message);
        }
    };
    if new_typed_array {
        // An unresolved reference is replaced with a fresh declaration.
        *state
            .var_at_mut(slot, &name)
            .expect("declaration slot exists") = Variable::default();
    }
    let current = state
        .var_at(slot, &name)
        .expect("declaration_slot created it");

    // Bash 5.3 also rejects changing a readonly variable's value type,
    // even when the request repeats the existing type without a value.
    let type_flags = VarAttrs::INTEGER
        .union(VarAttrs::CASE)
        .union(VarAttrs::ARRAY)
        .union(VarAttrs::ASSOC);
    let readonly_conflict = current.attrs.contains(VarAttrs::READONLY)
        && (operand.value.is_some()
            || opts.off.contains(VarAttrs::READONLY)
            || (matches!(kind, DeclKind::Declare | DeclKind::Local)
                && opts.on.union(opts.off).intersects(type_flags)
                && state.get_var("JSH_EXEC_COMPAT") != Some("5.2")));
    let array_conflict = if opts.on.contains(VarAttrs::ARRAY) && current.is_assoc() {
        Some("cannot convert associative to indexed array")
    } else if opts.on.contains(VarAttrs::ASSOC) && current.is_indexed() {
        Some("cannot convert indexed to associative array")
    } else {
        None
    };
    // Bash checks the compound initializer's kind before binding it. Ordinary
    // declarations of readonly names report the readonly error first.
    if let Some(reason) = array_conflict.filter(|_| is_compound || !readonly_conflict) {
        let message = format!("{name}: {reason}");
        if is_compound && declaration_function_scope(kind, state).is_none() {
            state.raise_expansion_error(message, AbortKind::Arithmetic);
            return Err(());
        }
        if opts.preparing_compound {
            // A local type conflict is diagnosed once, by the builtin.
            return Err(());
        }
        return fail(kind, message);
    }

    // A readonly variable keeps its value and its readonly attribute; bash
    // still lets `declare -x` or a repeated `readonly` through.
    if readonly_conflict {
        if is_compound {
            state.raise_expansion_error(format!("{name}: readonly variable"), AbortKind::Line);
            return Err(());
        }
        return fail(kind, format!("{name}: readonly variable"));
    }

    if (opts.off.contains(VarAttrs::ARRAY) && current.is_indexed())
        || (opts.off.contains(VarAttrs::ASSOC) && current.is_assoc())
    {
        return fail(
            kind,
            format!("{name}: cannot destroy array variables in this way"),
        );
    }

    // A nameref names a variable: validate the reference.
    if opts.on.contains(VarAttrs::NAMEREF) {
        if current.is_array() {
            return fail(
                kind,
                format!("{name}: reference variable cannot be an array"),
            );
        }
        // A bare -n may convert a previously assigned or inherited scalar.
        // Validate its current spelling before changing any attributes.
        if let Some(target) = operand.value.or_else(|| current.scalar_value()) {
            let valid = is_valid_identifier(target) || split_subscripted(target).is_some();
            if !valid {
                return fail(
                    kind,
                    format!("`{target}': invalid variable name for name reference"),
                );
            }
            if operand.value.is_some() && target == name {
                return fail(
                    kind,
                    format!("{name}: nameref variable self references not allowed"),
                );
            }
        }
    }

    // Attributes first, so that `declare -i n=1+1` evaluates its value.
    {
        // A local declaration that converts a scalar into an array starts
        // empty unless localvar_inherit is set. This is distinct from an
        // ordinary x+=(...) assignment, which keeps the old element zero.
        let fresh_array = matches!(slot, Slot::Local(_))
            && matches!(kind, DeclKind::Local | DeclKind::Declare)
            && matches!(
                current.value,
                VarValue::Scalar(_) | VarValue::ByteScalar { .. }
            )
            && (expanded_elements.is_some()
                || operand.subscript.is_some()
                || opts.on.intersects(VarAttrs::ARRAY.union(VarAttrs::ASSOC)))
            && !state.localvar_inherit();
        let var = state
            .var_at_mut(slot, &name)
            .expect("declaration_slot created it");
        // An unbound or circular reference has no value to retain at
        // index zero, even for +=. Check writability before replacing it.
        if expanded_elements.is_some()
            && matches!(kind, DeclKind::Export | DeclKind::Readonly)
            && var.attrs.contains(VarAttrs::NAMEREF)
        {
            if !opts.on.intersects(VarAttrs::ARRAY.union(VarAttrs::ASSOC)) {
                diagnostic(format_args!(
                    "jsh: warning: {name}: removing nameref attribute"
                ));
            }
            var.attrs.remove(VarAttrs::NAMEREF);
            var.value = VarValue::Unset;
        }
        let mut on = opts.on;
        let off = opts.off;
        // READONLY is applied after the value is in place.
        on.remove(VarAttrs::READONLY);
        if on.contains(VarAttrs::NAMEREF) {
            // An existing scalar's conversions do not apply to a new
            // reference name. Preserve independent flags such as export.
            var.attrs.remove(VarAttrs::INTEGER.union(VarAttrs::CASE));
        }
        if on.intersects(VarAttrs::CASE) {
            var.attrs.remove(VarAttrs::CASE);
        }
        var.attrs.insert(on);
        var.attrs.remove(off);
        // In all other scalar conversions -a makes element 0 and -A key "0".
        match (
            &mut var.value,
            on.contains(VarAttrs::ARRAY),
            on.contains(VarAttrs::ASSOC),
        ) {
            (_, _, assoc) if fresh_array || new_typed_array => {
                var.value = if assoc {
                    VarValue::Assoc(crate::variables::AssocArray::new())
                } else {
                    VarValue::Indexed(crate::variables::IndexedArray::new())
                };
            }
            (VarValue::Scalar(value) | VarValue::ByteScalar { text: value, .. }, true, _) => {
                var.value = VarValue::Indexed(crate::variables::IndexedArray::from_values(vec![
                    std::mem::take(value),
                ]));
            }
            (VarValue::Scalar(value) | VarValue::ByteScalar { text: value, .. }, _, true) => {
                let mut m = crate::variables::AssocArray::new();
                m.insert("0".to_string(), std::mem::take(value));
                var.value = VarValue::Assoc(m);
            }
            _ => {}
        }
    }

    // A quoted compound assignment binds the whole array. An ordinary
    // element assignment sees the newly installed readonly attribute.
    let element = readonly_subscript.as_deref().filter(|_| {
        !operand
            .value
            .is_some_and(|v| v.starts_with('(') && v.ends_with(')'))
    });
    let assigned = if let Some(index) = element {
        state
            .var_at_mut(slot, &name)
            .expect("declaration slot exists")
            .attrs
            .insert(VarAttrs::READONLY);
        readonly_element(&name, slot, index, operand, state)
    } else {
        // For an existing indexed target, Bash uses the original spelling
        // for the element write. New arrays and temporary bindings use
        // the resolved name, so the temporary element can be discarded.
        let index_name =
            if typed_readonly && !new_typed_array && state.command_prefix_variable(&name).is_none()
            {
                operand.name
            } else {
                &name
            };
        assign_operand(
            kind,
            opts,
            &name,
            index_name,
            slot,
            operand,
            text,
            expanded_elements,
            state,
        )
    };

    if opts.on.contains(VarAttrs::READONLY) && state.expansion_error.is_none() {
        if let Some(var) = state.var_at_mut(slot, &name) {
            var.attrs.insert(VarAttrs::READONLY);
        }
    }
    state.sync_env(&name);
    if state.has_command_prefix
        && assigned.is_ok()
        && kind == DeclKind::Declare
        && !opts.global
        && state.function_scope().is_none()
        && opts
            .on
            .intersects(VarAttrs::EXPORT.union(VarAttrs::READONLY))
        && !opts.on.intersects(
            VarAttrs::ARRAY
                .union(VarAttrs::ASSOC)
                .union(VarAttrs::NAMEREF),
        )
        && operand.subscript.is_none()
        && !is_compound
    {
        if let Some(result) = state.with_exposed_prefix(&name, |state, prefix| {
            promote_declared_scalar(state, &name, prefix)
        }) {
            return result;
        }
    }
    assigned
}

/// A top-level declare -x/-r first edits the temporary string (so +=
/// includes that string), then binds it in the caller. Bash binds again
/// as the temporary environment is merged. Both writes are observable
/// for integer expressions with side effects and newly bound references.
fn promote_declared_scalar(
    state: &mut ShellState,
    name: &str,
    prefix: &mut Variable,
) -> Result<(), ()> {
    if state
        .find_variable(name)
        .is_some_and(|v| v.attrs.contains(VarAttrs::READONLY))
    {
        diagnostic(format_args!("jsh: {name}: readonly variable"));
        return Ok(());
    }
    let value = prefix.scalar_value().unwrap_or_default();
    let valid_target = |s: &str| is_valid_identifier(s) || split_subscripted(s).is_some();
    let reference = state
        .find_variable(name)
        .filter(|v| v.attrs.contains(VarAttrs::NAMEREF));
    if reference
        .and_then(Variable::scalar_value)
        .is_some_and(valid_target)
    {
        // An existing element reference already identifies the destination.
        // Neither mark the reference itself nor evaluate its index twice.
        return promote_reference_target(state, name, value, prefix.attrs);
    }
    let is_reference = reference.is_some();
    let first = state.slot_of(name).unwrap_or(Slot::Global);
    if is_reference {
        // An empty or invalid reference can receive a new target directly.
        state.var_at_mut(first, name).ok_or(())?.value = prefix.value.clone();
    } else {
        assign_prefix_value(state, name, prefix, false)?;
    }
    let value = prefix.scalar_value().unwrap_or_default();
    let var = state.var_at_mut(first, name).ok_or(())?;
    var.attrs.insert(prefix.attrs);
    if is_reference {
        state.sync_env(name);
        if !valid_target(value) {
            diagnostic(format_args!(
                "jsh: declare: `{value}': not a valid identifier"
            ));
            return Ok(());
        }
        return promote_reference_target(state, name, value, prefix.attrs);
    }
    var.attrs.remove(VarAttrs::READONLY);
    let result = assign_attribute_value(state, name, value, false);
    state
        .var_at_mut(first, name)
        .ok_or(())?
        .attrs
        .insert(prefix.attrs);
    state.sync_env(name);
    result
}

fn promote_reference_target(
    state: &mut ShellState,
    name: &str,
    value: &str,
    attrs: VarAttrs,
) -> Result<(), ()> {
    let Ok(target) = state.resolve_nameref(name) else {
        diagnostic(format_args!(
            "jsh: warning: {name}: circular name reference"
        ));
        return Ok(());
    };
    let write = |state: &mut ShellState| {
        assign_attribute_value(state, name, value, false)?;
        let slot = state.slot_of(&target.name).ok_or(())?;
        state
            .var_at_mut(slot, &target.name)
            .ok_or(())?
            .attrs
            .insert(attrs);
        state.sync_env(&target.name);
        Ok(())
    };
    state
        .with_exposed_prefix(&target.name, |state, _| write(state))
        .unwrap_or_else(|| write(state))
}

/// An explicit index is evaluated before rejecting a readonly write.
/// Bash reports that refusal but only an invalid index fails the
/// declaration. A visible local can still receive a global element write.
fn readonly_element(
    name: &str,
    slot: Slot,
    subscript: &str,
    operand: &Operand<'_>,
    state: &mut ShellState,
) -> Result<(), ()> {
    let key = crate::expand::expand_subscript_text(subscript, state);
    if state.expansion_error.is_some() {
        return Err(());
    }
    let assoc = state.is_assoc(name);
    if subscript.is_empty() || (!assoc && matches!(subscript, "@" | "*")) {
        state.report_assignment_error(&format!("{name}[{subscript}]: bad array subscript"));
        return Err(());
    }
    if state.slot_of(name) != Some(slot) {
        return state
            .try_assign_element(
                name,
                subscript,
                &key,
                operand.value.unwrap_or_default(),
                operand.append,
            )
            .map_err(|(message, kind)| state.raise_expansion_error(message, kind));
    }
    let invalid = if assoc {
        key.is_empty()
    } else {
        let index = state
            .eval_assignment_index(&key)
            .map_err(|(message, kind)| state.raise_expansion_error(message, kind))?;
        index < 0
            && !matches!(
                state.var_at(slot, name).map(|var| &var.value),
                Some(VarValue::Indexed(array)) if array.resolve(index).is_some()
            )
    };
    if invalid {
        state.report_assignment_error(&format!("{name}[{subscript}]: bad array subscript"));
        return Err(());
    }
    diagnostic(format_args!("jsh: {name}: readonly variable"));
    Ok(())
}

fn expand_compound_operand(
    name: &str,
    words: &[crate::parser::ast::Word],
    assoc: bool,
    state: &mut ShellState,
) -> Result<Vec<CompoundElement>, ()> {
    crate::expand::expand_compound_before_binding(name, words, assoc, state)
        .map_err(|(message, kind)| state.raise_expansion_error(message, kind))
}

/// Assign the operand's value (if any) to the declared variable.
#[allow(clippy::too_many_arguments)]
fn assign_operand(
    kind: DeclKind,
    opts: &DeclOptions,
    name: &str,
    index_name: &str,
    slot: Slot,
    operand: &Operand<'_>,
    text: &str,
    expanded_elements: Option<Vec<CompoundElement>>,
    state: &mut ShellState,
) -> Result<(), ()> {
    let Some(value) = operand.value else {
        return Ok(());
    };
    let var = state.var_at(slot, name).expect("declaration slot exists");

    // A nameref's own value is the name it refers to.
    if var.attrs.contains(VarAttrs::NAMEREF) && operand.subscript.is_none() {
        if let Some(var) = state.var_at_mut(slot, name) {
            var.value = VarValue::Scalar(value.to_string());
        }
        return Ok(());
    }

    let compound_syntax = value.starts_with('(') && value.ends_with(')');
    let as_compound = operand.subscript.is_none()
        && (expanded_elements.is_some()
            || (compound_syntax
                && (var.is_array() || opts.on.intersects(VarAttrs::ARRAY.union(VarAttrs::ASSOC)))));

    if as_compound {
        let elements = match expanded_elements {
            Some(elements) => elements,
            None => {
                let Some(parsed) = crate::parser::parse::split_compound_assignment(text) else {
                    return fail(kind, format!("{name}: bad compound assignment"));
                };
                expand_compound_operand(name, &parsed.elements, var.is_assoc(), state)?
            }
        };
        return match state.assign_declared_array_elements(name, slot, elements, operand.append) {
            Ok(()) => Ok(()),
            Err((message, kind)) => {
                state.raise_expansion_error(message, kind);
                Err(())
            }
        };
    }

    // Bash treats a scalar assignment to an indexed global as x[0]=... .
    // -g selects the declaration's attributes, but the element write uses
    // normal dynamic lookup, just like an explicit x[index] assignment.
    let subscript = operand.subscript.or_else(|| {
        (opts.global
            && var.is_indexed()
            && matches!(state.slot_of(index_name), Some(Slot::Local(_))))
        .then_some("0")
    });
    let assigned = if let Some(subscript) = subscript {
        let key = crate::expand::expand_subscript_text(subscript, state);
        if opts.on.contains(VarAttrs::READONLY) {
            if kind == DeclKind::Readonly
                && state.resolve_nameref(index_name).is_ok_and(|target| {
                    target.subscript.is_some()
                        || state
                            .find_variable(&target.name)
                            .is_some_and(|var| var.attrs.contains(VarAttrs::NAMEREF))
                })
            {
                // A bare or element reference is not a valid array name.
                // The attribute step will report the invalid target.
                return Ok(());
            }
            return state
                .assign_element(index_name, &key, value, operand.append)
                .then_some(())
                .ok_or(());
        }
        if state.expansion_error.is_some() {
            return Err(());
        }
        if subscript.is_empty() || (!state.is_assoc(name) && matches!(subscript, "@" | "*")) {
            state.report_assignment_error(&format!("{name}[{subscript}]: bad array subscript"));
            return Err(());
        }
        state.try_assign_element(name, subscript, &key, value, operand.append)
    } else {
        state.try_assign_scalar_at(slot, name, value, operand.append)
    };

    assigned.map_err(|(message, error_kind)| {
        if error_kind == AbortKind::Line {
            state.report_assignment_error(&message);
            return;
        }
        // Explicit `declare -r` retains the scalar attribute after a failed
        // integer evaluation, even though the previous value remains.
        if opts.on.contains(VarAttrs::READONLY) {
            if let Some(var) = state.var_at_mut(slot, name) {
                var.attrs.insert(VarAttrs::READONLY);
            }
        }
        state.raise_expansion_error(message, error_kind);
    })
}

/// `unset [-fvn] name...`.
pub fn unset(args: &[String], state: &mut ShellState) -> i32 {
    let mut functions = false;
    let mut variables = false;
    let mut nameref = false;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--" {
            i += 1;
            break;
        }
        if !arg.starts_with('-') || arg.len() < 2 {
            break;
        }
        for letter in arg[1..].chars() {
            match letter {
                'f' => functions = true,
                'v' => variables = true,
                'n' => nameref = true,
                _ => {
                    diagnostic(format_args!("jsh: unset: -{letter}: invalid option"));
                    diagnostic(format_args!(
                        "unset: usage: unset [-f] [-v] [-n] [name ...]"
                    ));
                    return 2;
                }
            }
        }
        i += 1;
    }

    if functions && variables {
        diagnostic(format_args!(
            "jsh: unset: cannot simultaneously unset a function and a variable"
        ));
        return 1;
    }
    let mut status = 0;
    for name in &args[i..] {
        if functions {
            if !state.unset_function(name) {
                status = 1;
            }
            continue;
        }
        // With -n, the operand names a reference itself. A subscript is
        // not part of a valid reference name and must not be evaluated.
        let (base, subscript) = match split_subscripted(name).filter(|_| !nameref) {
            Some((base, sub)) => (base, Some(sub)),
            None => (name.as_str(), None),
        };
        if !is_valid_identifier(base) {
            // Bash only complains when the kind was pinned with `-v`/`-f`; a
            // bare `unset a=b` is a silent no-op.
            if variables {
                diagnostic(format_args!("jsh: unset: `{name}': not a valid identifier"));
                status = 1;
            }
            continue;
        }
        let result = match subscript {
            Some(sub) => {
                // `unset 'a[$i]'` expands the subscript itself, as bash does.
                let key = crate::expand::expand_subscript_text(sub, state);
                let target = state
                    .resolve_nameref(base)
                    .map(|t| t.name)
                    .unwrap_or_else(|_| base.to_string());
                state.unset_element(&target, &key)
            }
            None => {
                let binding = state.find_variable(base);
                if nameref {
                    // Readonly checks still apply to an ordinary variable,
                    // but -n never removes it or a function of this name.
                    if !binding.is_some_and(|v| {
                        v.attrs
                            .intersects(VarAttrs::NAMEREF.union(VarAttrs::READONLY))
                    }) {
                        continue;
                    }
                    state.unset_exact(base)
                } else if binding.is_none() && !variables && state.functions.contains_key(base) {
                    // With neither -v nor -f, a name that is no variable
                    // unsets the function of that name.
                    if !state.unset_function(base) {
                        status = 1;
                    }
                    continue;
                } else {
                    state.unset_variable(base)
                }
            }
        };
        if let Err(message) = result {
            diagnostic(format_args!("jsh: unset: {message}"));
            status = 1;
            // A fatal subscript error also stops processing later names.
            if state.abort_current_program {
                break;
            }
        }
    }
    status
}
