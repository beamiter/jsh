//! A printf assignment can end between UTF-8 code units. Preserve the
//! original bytes of direct scalar arguments alongside the text view used
//! by the shell. Never guess which replacement characters came from bytes.
use super::*;

/// Index from the end so stripping builtin names, options and a format
/// leaves the argument positions intact. No storage for ordinary words.
#[derive(Default)]
pub(crate) struct ByteArgs(Vec<(usize, Vec<u8>)>);

pub(crate) static EMPTY_BYTE_ARGS: ByteArgs = ByteArgs(Vec::new());

impl ByteArgs {
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn bytes<'a>(&'a self, remaining: usize, text: &'a str) -> &'a [u8] {
        if !self.0.is_empty() {
            if let Ok(i) = self.0.binary_search_by_key(&remaining, |(n, _)| *n) {
                return &self.0[i].1;
            }
        }
        text.as_bytes()
    }
}

/// Expand simple quoted operands once. In particular, never read RANDOM
/// twice or re-evaluate an expression to reconstruct an argument.
fn quoted(parts: &[WordPart], state: &mut ShellState) -> Option<(String, Vec<u8>)> {
    let mut has_bytes = false;
    for outer in parts {
        match outer {
            WordPart::Literal(s) if !state.shell_opts.extglob || !s.contains('(') => (),
            WordPart::SingleQuoted(_) | WordPart::Escaped(_) => (),
            WordPart::DoubleQuoted(inner) => {
                for part in inner {
                    match part {
                        WordPart::Literal(_)
                        | WordPart::SingleQuoted(_)
                        | WordPart::Escaped(_)
                        | WordPart::Glob(_) => (),
                        WordPart::Variable(name) if param::is_simple_parameter(name) => {
                            has_bytes |= state.raw_scalar_bytes(name).is_some();
                        }
                        _ => return None,
                    }
                }
            }
            _ => return None,
        }
    }
    if !has_bytes {
        return None;
    }
    let mut text = String::new();
    let mut bytes = Vec::new();
    for part in parts.iter().flat_map(|outer| match outer {
        WordPart::DoubleQuoted(inner) => inner.as_slice(),
        other => std::slice::from_ref(other),
    }) {
        let start = text.len();
        append_parts(&mut text, std::slice::from_ref(part), state);
        if state.expansion_error.is_some() {
            break;
        }
        if let WordPart::Variable(name) = part {
            if let Some(raw) = state.raw_scalar_bytes(name) {
                bytes.extend_from_slice(raw);
                continue;
            }
        }
        bytes.extend_from_slice(&text.as_bytes()[start..]);
    }
    Some((text, bytes))
}

pub(crate) fn expand_argv(
    words: &[Word],
    state: &mut ShellState,
    raw: &mut ByteArgs,
) -> Vec<String> {
    if !state.builtin_state.has_byte_scalars {
        return expand_words(words, state);
    }
    state.expansion_error = None;
    let mut out = Vec::with_capacity(words.len());
    for word in words {
        let first = out.len();
        if let Some((text, bytes)) = quoted(word, state) {
            if state.expansion_error.is_some() {
                break;
            }
            out.push(text);
            raw.0.push((first, bytes));
            continue;
        }
        expand_word_into(word, state, &mut out);
        if state.expansion_error.is_some() {
            break;
        }
        if let [WordPart::Variable(name)] = word.as_slice() {
            // Unquoted values may split into several fields or expand a glob.
            if out.len() == first + 1 && param::is_simple_parameter(name) {
                if let Some(bytes) = state.raw_scalar_bytes(name) {
                    if state.get_var(name) == Some(out[first].as_str()) {
                        raw.0.push((first, bytes.to_vec()));
                    }
                }
            }
        }
    }
    for (position, _) in &mut raw.0 {
        *position = out.len() - *position;
    }
    raw.0.reverse();
    out
}
