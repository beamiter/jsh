//! Evaluate [[ ]] directly from shell words. A skipped branch is parsed
//! without reading a variable, running a substitution or touching a file.
use super::{binary_file_test, compare_integers, unary_test, ShellState};
use crate::parser::ast::{Word, WordPart};
use std::borrow::Cow;

pub(crate) fn run_words(words: &[Word], state: &mut ShellState) -> i32 {
    evaluate(words, state)
}

// The builtin API may already have expanded its arguments.
pub(super) fn run_args(args: &[String], state: &mut ShellState) -> i32 {
    evaluate(args, state)
}

trait Operand {
    fn literal(&self) -> Option<&str>;
    fn quoted_reference(&self) -> bool {
        false
    }
    fn expand(&self, op: Option<&str>, state: &mut ShellState) -> Cow<'_, str>;
}

impl Operand for Word {
    fn quoted_reference(&self) -> bool {
        matches!(self.as_slice(), [WordPart::SingleQuoted(_)])
    }

    fn literal(&self) -> Option<&str> {
        match self.as_slice() {
            [WordPart::Literal(op)] => Some(op),
            _ => None,
        }
    }

    fn expand(&self, op: Option<&str>, state: &mut ShellState) -> Cow<'_, str> {
        if let Some(text) = self.literal() {
            return Cow::Borrowed(text);
        }
        Cow::Owned(crate::expand::expand_conditional_operand(self, op, state))
    }
}

impl Operand for String {
    fn literal(&self) -> Option<&str> {
        Some(self)
    }

    fn expand(&self, _: Option<&str>, _: &mut ShellState) -> Cow<'_, str> {
        Cow::Borrowed(self)
    }
}

/// A group is a disjunction of conjunctions. A failed test skips to the
/// next ||. A successful alternative disables the rest of the group.
struct Group {
    active: bool,
    status: i32,
}

impl Group {
    fn new(active: bool) -> Self {
        Self { active, status: 0 }
    }

    fn selected(&self) -> bool {
        self.active && self.status == 0
    }

    fn finish_test(&mut self, status: i32, negate: bool) {
        if self.selected() {
            self.status = if negate {
                i32::from(status == 0)
            } else {
                status
            };
        }
    }

    fn alternative(&mut self) {
        self.active &= self.status != 0;
        self.status = 0;
    }
}

fn syntax_error() -> i32 {
    eprintln!("jsh: [[: invalid conditional expression");
    2
}

fn evaluate<T: Operand>(args: &[T], state: &mut ShellState) -> i32 {
    let args = match args.split_last() {
        Some((last, body)) if last.literal() == Some("]]") => body,
        _ => args,
    };
    let token = |i| args.get(i).and_then(Operand::literal);
    let mut groups = Vec::new();
    let mut group = Group::new(true);
    let mut i = 0;
    loop {
        let mut negate = false;
        while token(i) == Some("!") {
            negate = !negate;
            i += 1;
        }
        // An explicit stack keeps both nesting and repeated ! off the Rust
        // call stack. Negating a group applies to its final status.
        match token(i) {
            Some("(") => {
                let active = group.selected();
                groups.push((group, negate));
                group = Group::new(active);
                i += 1;
                continue;
            }
            Some(")" | "&&" | "||") => return syntax_error(),
            _ if i == args.len() => return syntax_error(),
            _ => {}
        }

        // Operators are syntax. A quoted or expanded "-n", "!" or "("
        // remains an operand, including at the beginning of a test.
        // After a unary test the next word is data, even in [[ -n -eq ]].
        let unary = token(i).filter(|s| is_unary_test_op(s));
        let op = token(i + 1).filter(|s| unary.is_none() && is_cond_binary_op(s));
        let width = if op.is_some() {
            3
        } else if unary.is_some() {
            2
        } else {
            1
        };
        if i + width > args.len() {
            return syntax_error();
        }
        if group.selected() {
            let status = if let Some(op) = op {
                let left = args[i].expand(None, state);
                if state.expansion_error.is_some() {
                    return 1;
                }
                let right = args[i + 2].expand(Some(op), state);
                if state.expansion_error.is_some() {
                    return 1;
                }
                trace(state, negate, &[&left, op, &right]);
                binary(&left, op, &right, state)
            } else {
                let operand = args[i + width - 1].expand(None, state);
                if state.expansion_error.is_some() {
                    return 1;
                }
                let op = unary.unwrap_or("-n");
                trace(state, negate, &[op, &operand]);
                let quoted = args[i + width - 1].quoted_reference();
                i32::from(!unary_test(op, &operand, quoted, state).unwrap_or(false))
            };
            if state.expansion_error.is_some() {
                return 1;
            }
            group.finish_test(status, negate);
        }
        i += width;
        while token(i) == Some(")") {
            let Some((mut outer, negate)) = groups.pop() else {
                return syntax_error();
            };
            outer.finish_test(group.status, negate);
            group = outer;
            i += 1;
        }
        match token(i) {
            Some("||") => group.alternative(),
            Some("&&") => {}
            _ if i == args.len() && groups.is_empty() => return group.status,
            _ => return syntax_error(),
        }
        i += 1;
    }
}

fn trace(state: &ShellState, negate: bool, words: &[&str]) {
    if !state.shell_opts.xtrace {
        return;
    }
    let mut line = crate::executor::xtrace_prefix(state);
    line.push_str("[[ ");
    if negate {
        line.push_str("! ");
    }
    for word in words {
        line.push_str(if word.is_empty() { "''" } else { word });
        line.push(' ');
    }
    line.push_str("]]");
    crate::executor::write_xtrace(line);
}

fn binary(left: &str, op: &str, right: &str, state: &mut ShellState) -> i32 {
    let status = |value: bool| i32::from(!value);
    match op {
        "==" | "=" => status(cond_pattern_match(right, left, state)),
        "!=" => status(!cond_pattern_match(right, left, state)),
        "<" => status(left < right),
        ">" => status(left > right),
        "=~" => eval_regex_match(left, right, state),
        "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge" => {
            let Some(a) = arithmetic(left, state) else {
                return 1;
            };
            let Some(b) = arithmetic(right, state) else {
                return 1;
            };
            status(compare_integers(op, a, b))
        }
        _ => status(binary_file_test(op, left, right).unwrap_or(false)),
    }
}

// Operands have already undergone word expansion. A malformed arithmetic
// expression makes the test false. A nounset violation remains fatal.
fn arithmetic(expr: &str, state: &mut ShellState) -> Option<i64> {
    match crate::expand::evaluate_arithmetic_text(expr, state) {
        Ok(value) => Some(value),
        Err(message) => {
            if state.expansion_error.is_none() {
                eprintln!("jsh: [[: {message}");
            }
            None
        }
    }
}

fn is_unary_test_op(op: &str) -> bool {
    matches!(
        op,
        "-n" | "-z"
            | "-a"
            | "-e"
            | "-f"
            | "-d"
            | "-b"
            | "-c"
            | "-p"
            | "-S"
            | "-h"
            | "-L"
            | "-s"
            | "-g"
            | "-u"
            | "-k"
            | "-r"
            | "-w"
            | "-x"
            | "-O"
            | "-G"
            | "-N"
            | "-t"
            | "-o"
            | "-v"
            | "-R"
    )
}

fn is_cond_binary_op(op: &str) -> bool {
    matches!(
        op,
        "==" | "="
            | "!="
            | "<"
            | ">"
            | "-eq"
            | "-ne"
            | "-lt"
            | "-le"
            | "-gt"
            | "-ge"
            | "=~"
            | "-nt"
            | "-ot"
            | "-ef"
    )
}

/// `[[ left =~ right ]]`. Quoted parts of the operand were already escaped by
/// the expander, so `right` is always a regex here.
///
/// BASH_REMATCH is populated with the whole match followed by the capture
/// groups; `=~` is close to useless without it.
fn eval_regex_match(left: &str, right: &str, state: &mut ShellState) -> i32 {
    let built = regex::RegexBuilder::new(right)
        .case_insensitive(crate::expand::nocasematch(state))
        .build();
    match built {
        Ok(re) => {
            if let Some(captures) = re.captures(left) {
                let mut rematch = Vec::new();
                for i in 0..captures.len() {
                    rematch.push(
                        captures
                            .get(i)
                            .map(|m| m.as_str().to_string())
                            .unwrap_or_default(),
                    );
                }
                state.set_array("BASH_REMATCH", rematch);
                0
            } else {
                state.set_array("BASH_REMATCH", Vec::new());
                1
            }
        }
        // A malformed regular expression yields status 2. Like other
        // nonzero tests it can be negated or followed by an alternative.
        Err(_) => 2,
    }
}

/// Bash enables extended patterns inside `[[ ]]` independently of the
/// shell option. Keep the original characters for [:upper:] and [:lower:].
fn cond_pattern_match(pattern: &str, text: &str, state: &ShellState) -> bool {
    let nocase = crate::expand::nocasematch(state);
    if !nocase && !pattern.contains(['*', '?', '[', '(', '\\']) {
        return pattern == text;
    }
    crate::glob_match::pattern_match_with(
        pattern,
        text,
        crate::glob_match::MatchOptions {
            extglob: true,
            nocase,
        },
    )
}
