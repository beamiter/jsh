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
    eprintln!("jsh: {}: {}: invalid option", kind.name(), option);
    let usage = match kind {
        DeclKind::Declare => "declare [-aAfFgiIlnrtux] [-p] [name[=value] ...]",
        DeclKind::Local => "local [option] name[=value] ...",
        DeclKind::Export => "export [-fn] [name[=value] ...] or export -p",
        DeclKind::Readonly => "readonly [-aAf] [name[=value] ...] or readonly -p",
    };
    eprintln!("{}: usage: {}", kind.name(), usage);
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
    // `export -n` wins over the implied `-x`.
    if opts.off.contains(VarAttrs::EXPORT) {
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
    let _ = declare_one(kind, &opts, raw, true, state);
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
            crate::io_guard::diagnostic(format_args!("jsh: local: can only be used in a function"));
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

    if opts.print {
        return print_variables(kind, operands, state);
    }

    let mut status = 0;
    for (offset, operand) in operands.iter().enumerate() {
        if kind == DeclKind::Local && operand == "-" {
            if !state.save_options_for_function() {
                status = 1;
            }
            continue;
        }
        let is_compound = compound.contains(&(first + offset));
        if declare_one(kind, &opts, operand, is_compound, state).is_err() {
            if let Some(code) = crate::executor::report_expansion_error(state) {
                return code;
            }
            status = 1;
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
            eprintln!("jsh: unset: {name}: cannot unset: readonly function");
            return false;
        }
        self.set_function_attributes(name, VarAttrs::NONE);
        self.functions.remove(name);
        self.call_stack.forget_function(name);
        true
    }
}

fn print_function(state: &ShellState, name: &str, names_only: bool, show_attrs: bool) {
    if !names_only {
        println!(
            "{}",
            crate::parser::unparse::format_function(name, &state.functions[name])
        );
    }
    let attrs = state.function_attributes(name);
    if names_only && !show_attrs {
        println!("{name}");
    } else if show_attrs && (names_only || !attrs.is_empty()) {
        println!("declare -f{} {name}", attrs.letters());
    }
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
        eprintln!("jsh: {}: invalid function attributes", kind.name());
        return 1;
    }
    if operands.is_empty() {
        let mut names: Vec<_> = state.functions.keys().collect();
        names.sort_unstable();
        for name in names {
            if opts.on.is_empty() || state.function_attributes(name).intersects(opts.on) {
                print_function(state, name, opts.function_names, true);
            }
        }
        return 0;
    }
    let mut status = 0;
    for name in operands {
        if !state.functions.contains_key(name) {
            if matches!(kind, DeclKind::Readonly | DeclKind::Export) {
                eprintln!("jsh: {}: {name}: not a function", kind.name());
            }
            status = 1;
            continue;
        }
        if matches!(kind, DeclKind::Declare | DeclKind::Local) && (opts.print || changes.is_empty())
        {
            if !opts.plus_function {
                print_function(state, name, opts.function_names, opts.print);
            }
            continue;
        }
        let mut attrs = state.function_attributes(name);
        if attrs.contains(VarAttrs::READONLY) && opts.off.contains(VarAttrs::READONLY) {
            eprintln!("jsh: {}: {name}: readonly function", kind.name());
            status = 1;
            continue;
        }
        if opts.on.contains(VarAttrs::EXPORT) && name.contains(['/', '=', '\0']) {
            eprintln!("jsh: {}: {name}: cannot export", kind.name());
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
    let mut attrs = var.attrs;
    match var.value {
        VarValue::Indexed(_) => attrs.insert(VarAttrs::ARRAY),
        VarValue::Assoc(_) => attrs.insert(VarAttrs::ASSOC),
        _ => {}
    }
    attrs.contains(on)
}

/// List the current function's declarations, including unset ones. Bare
/// `local` and `local -p` sort only this scope, independent of the size of
/// the environment. Named queries preserve operand order and duplicates.
fn print_locals(scope: usize, names: &[String], opts: &DeclOptions, state: &ShellState) -> i32 {
    let locals = &state.local_vars_stack[scope].vars;
    let _ = io::stdout().flush();
    let mut output = io::BufWriter::new(crate::builtins::StdoutFd);
    let mut status = 0;
    let result = (|| -> io::Result<()> {
        if names.is_empty() {
            if state.has_saved_options(true) {
                writeln!(output, "local -")?;
            }
            let mut entries: Vec<_> = locals.iter().collect();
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
                } else if let Some(var) = locals
                    .get(name)
                    .filter(|_| state.slot_of(name) == Some(Slot::Local(scope)))
                {
                    writeln!(output, "{}", declare_line(name, var))?;
                } else {
                    crate::io_guard::diagnostic(format_args!("jsh: local: {name}: not found"));
                    status = 1;
                }
            }
        }
        output.flush()
    })();
    // Never retry a failed write after the redirection has been restored.
    let _ = output.into_parts();
    if let Err(error) = result {
        crate::io_guard::diagnostic(format_args!("jsh: local: write error: {error}"));
        // Bash diagnoses a failed listing but only a named query fails.
        return i32::from(!names.is_empty());
    }
    status
}

/// `declare`, `declare -p`, `export`, `readonly` and friends with no names.
fn list_variables(kind: DeclKind, opts: &DeclOptions, state: &ShellState) -> i32 {
    // Bare `declare`/`typeset` print `name=value` lines like `set`.
    let set_style = !opts.print && opts.on.is_empty() && kind == DeclKind::Declare;
    if opts.print
        && opts.on.is_empty()
        && kind == DeclKind::Declare
        && state.has_saved_options(false)
    {
        println!("local -");
    }
    for (name, _, var) in state.visible_variables() {
        // Environment entries whose names are not identifiers (exported
        // functions, `BASH_FUNC_f%%`) are passed through, never listed.
        if !is_valid_identifier(name) {
            continue;
        }
        if !matches_filter(var, opts.on) {
            continue;
        }
        if set_style {
            if let Some(line) = set_style_line(name, var) {
                println!("{line}");
            }
        } else {
            println!("{}", declare_line(name, var));
        }
    }
    0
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

/// `declare -p NAME...` (and `export -p NAME`, `readonly -p NAME`).
fn print_variables(kind: DeclKind, names: &[String], state: &ShellState) -> i32 {
    let mut status = 0;
    for name in names {
        if kind == DeclKind::Declare && name == "-" && state.has_saved_options(false) {
            println!("declare -- -");
            continue;
        }
        let found = state.find_variable(name).filter(|var| {
            // `export -p NAME` only shows NAME if it is exported, and so on.
            kind == DeclKind::Declare || matches_filter(var, opts_filter(kind))
        });
        match found {
            Some(var) => println!("{}", declare_line(name, var)),
            None => {
                if kind == DeclKind::Declare {
                    eprintln!("jsh: {}: {}: not found", kind.name(), name);
                    status = 1;
                }
            }
        }
    }
    status
}

fn opts_filter(kind: DeclKind) -> VarAttrs {
    match kind {
        DeclKind::Export => VarAttrs::EXPORT,
        DeclKind::Readonly => VarAttrs::READONLY,
        _ => VarAttrs::NONE,
    }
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
    eprintln!("jsh: {}: {}", kind.name(), message);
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

fn declare_one(
    kind: DeclKind,
    opts: &DeclOptions,
    text: &str,
    is_compound: bool,
    state: &mut ShellState,
) -> Result<(), ()> {
    let operand = split_operand(text);
    if !is_valid_identifier(operand.name) {
        return fail(kind, format!("`{text}': not a valid identifier"));
    }
    let mut name = Cow::Borrowed(operand.name);
    let mut element_target = None;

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
                Ok(target) if target.subscript.is_none() => name = Cow::Owned(target.name),
                Ok(target) if is_compound => element_target = Some(target),
                Ok(_) => {}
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

    let slot = match declaration_slot(kind, opts, &name, state) {
        Ok(slot) => slot,
        Err(message) => {
            // `local` outside a function was rejected up front; this is a
            // readonly global the function tried to shadow.
            return fail(kind, message);
        }
    };
    let current = state
        .var_at(slot, &name)
        .expect("declaration_slot created it");

    let readonly_conflict = current.attrs.contains(VarAttrs::READONLY)
        && (operand.value.is_some() || opts.off.contains(VarAttrs::READONLY));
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
            (_, _, assoc) if fresh_array => {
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

    let assigned = assign_operand(
        kind,
        opts,
        &name,
        slot,
        &operand,
        text,
        expanded_elements,
        state,
    );

    if opts.on.contains(VarAttrs::READONLY) && state.expansion_error.is_none() {
        if let Some(var) = state.var_at_mut(slot, &name) {
            var.attrs.insert(VarAttrs::READONLY);
        }
    }
    state.sync_env(&name);
    assigned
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

    let separate_attributes = matches!(kind, DeclKind::Export | DeclKind::Readonly);
    // Bash treats a scalar assignment to an indexed global as x[0]=... .
    // -g selects the declaration's attributes, but the element write uses
    // normal dynamic lookup, just like an explicit x[index] assignment.
    let subscript = operand.subscript.or_else(|| {
        (opts.global && var.is_indexed() && matches!(state.slot_of(name), Some(Slot::Local(_))))
            .then_some("0")
    });
    let assigned = if let Some(subscript) = subscript {
        let key = crate::expand::expand_subscript_text(subscript, state);
        if separate_attributes || opts.on.contains(VarAttrs::READONLY) {
            return state
                .assign_element(name, &key, value, operand.append)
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
        if separate_attributes {
            return state
                .assign_scalar_at(slot, name, value, operand.append)
                .then_some(())
                .ok_or(());
        }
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
                    eprintln!("jsh: unset: -{letter}: invalid option");
                    eprintln!("unset: usage: unset [-f] [-v] [-n] [name ...]");
                    return 2;
                }
            }
        }
        i += 1;
    }

    if functions && variables {
        eprintln!("jsh: unset: cannot simultaneously unset a function and a variable");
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
                eprintln!("jsh: unset: `{name}': not a valid identifier");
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
            eprintln!("jsh: unset: {message}");
            status = 1;
            // A fatal subscript error also stops processing later names.
            if state.abort_current_program {
                break;
            }
        }
    }
    status
}
