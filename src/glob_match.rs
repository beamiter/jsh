//! Shared glob pattern matching using an iterative algorithm.
//! Replaces the three duplicate recursive implementations.

/// Match a value against a glob pattern supporting `*`, `?`, and `[...]`.
pub fn glob_match(pattern: &str, value: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    if pattern == value && !pattern.contains('[') {
        return true;
    }
    let p: Vec<char> = pattern.chars().collect();
    let v: Vec<char> = value.chars().collect();
    glob_match_iter(&p, &v, false, false)
}

/// How [`pattern_match_with`] matches.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MatchOptions {
    /// Recognise `?(...)`, `*(...)`, `+(...)`, `@(...)` and `!(...)`.
    pub extglob: bool,
    /// Ignore letter case (`shopt -s nocasematch` / `nocaseglob`).
    pub nocase: bool,
}

/// Match `value` against a shell pattern in which a backslash makes the next
/// character literal.
///
/// That is the form word expansion produces for patterns (see
/// `crate::expand::expand_pattern_word`): quoted characters arrive
/// backslash-escaped, so `case $x in "*")` matches only a literal star, as
/// in bash. [`glob_match`] and [`pattern_match`] keep treating a backslash as
/// an ordinary character for their existing callers.
pub fn pattern_match_with(pattern: &str, value: &str, options: MatchOptions) -> bool {
    let pattern = CompiledPattern::new(pattern, options);
    pattern.matches(&pattern.prepare(value))
}

/// A pattern prepared once for matching against many candidate substrings, as
/// `${v//pat/rep}` and `${v#pat}` do: the characters are decoded a single time
/// and, when the pattern can only match a fixed number of characters (no `*`
/// and no extended-glob group), callers need try one length per position.
pub struct CompiledPattern {
    chars: Vec<char>,
    options: MatchOptions,
    extglob: bool,
    /// The exact length in characters of every string the pattern matches,
    /// when there is one.
    pub fixed_len: Option<usize>,
}

impl CompiledPattern {
    /// `pattern` is in the backslash-escaped form of [`pattern_match_with`].
    pub fn new(pattern: &str, options: MatchOptions) -> Self {
        let extglob = options.extglob && contains_extglob(pattern);
        let chars: Vec<char> = pattern.chars().collect();
        let fixed_len = if extglob {
            None
        } else {
            fixed_match_len(&chars)
        };
        CompiledPattern {
            chars,
            options,
            extglob,
            fixed_len,
        }
    }

    /// Preserve one position per input character. Unicode lowercasing can
    /// change that count (İ → i plus combining dot). Substitutions must use
    /// positions in the original string, and named classes need its case.
    pub fn prepare(&self, value: &str) -> Vec<char> {
        value.chars().collect()
    }

    /// The literal character every match starts with, if the pattern
    /// begins with one; lets a caller skip positions that cannot match.
    pub fn first_literal(&self) -> Option<char> {
        let first = match self.chars.first()? {
            '\\' => self.chars.get(1).copied(),
            '*' | '?' | '[' => None,
            c if self.extglob && matches!(c, '+' | '@' | '!') => None,
            c => Some(*c),
        };
        first.filter(|c| !self.options.nocase || !c.is_alphabetic())
    }

    /// A leading wildcard can absorb any prefix before a suffix match.
    /// An extended `*(...)` repetition does not have this property.
    pub(crate) fn starts_with_star(&self) -> bool {
        self.chars.first() == Some(&'*') && !(self.extglob && self.chars.get(1) == Some(&'('))
    }

    /// Does the pattern match all of `value` (from [`Self::prepare`])?
    pub fn matches(&self, value: &[char]) -> bool {
        if self.extglob {
            match_from(
                &self.chars,
                0,
                value,
                0,
                MatchMode::new(self.options.nocase, false),
            )
        } else {
            glob_match_iter(&self.chars, value, true, self.options.nocase)
        }
    }

    /// Match one pathname component, applying the leading-dot rule only
    /// when dotglob is disabled.
    pub(crate) fn matches_filename(&self, value: &[char], dotglob: bool) -> bool {
        if dotglob || value.first() != Some(&'.') {
            self.matches(value)
        } else if self.extglob {
            match_from(
                &self.chars,
                0,
                value,
                0,
                MatchMode::new(self.options.nocase, true),
            )
        } else {
            self.first_literal() == Some('.') && self.matches(value)
        }
    }
}

/// The number of characters every match of a plain (escaped) pattern has,
/// or `None` when a `*` makes it variable.
fn fixed_match_len(pattern: &[char]) -> Option<usize> {
    let mut len = 0;
    let mut i = 0;
    while i < pattern.len() {
        match pattern[i] {
            '*' => return None,
            '\\' if i + 1 < pattern.len() => i += 2,
            '[' => i += bracket_match(&pattern[i..], '\0', true, false).map_or(1, |(len, _)| len),
            _ => i += 1,
        }
        len += 1;
    }
    Some(len)
}

/// Escape every character a shell pattern would treat specially, so that the
/// text matches only itself under [`pattern_match_with`].
pub fn escape_pattern(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        push_pattern_literal(&mut out, c);
    }
    out
}

pub(crate) fn push_pattern_literal(out: &mut String, c: char) {
    // Quoted text can appear inside an active bracket expression, where
    // '^' can negate a class and '-' can turn two members into a range.
    if matches!(
        c,
        '*' | '?' | '[' | ']' | '\\' | '(' | ')' | '|' | '!' | '@' | '+' | '^' | '-'
    ) {
        out.push('\\');
    }
    out.push(c);
}

/// Bash compares characters one at a time under nocasematch. In particular
/// the simple lowercase mapping for dotted capital I is a single i.
fn folded(c: char, nocase: bool) -> char {
    if !nocase {
        c
    } else if c.is_ascii() {
        c.to_ascii_lowercase()
    } else {
        c.to_lowercase().next().unwrap_or(c)
    }
}

/// Match a POSIX named class. As elsewhere in jsh these are Unicode
/// character properties independent of the host's locale. Bash also
/// accepts `word` and `ascii`.
fn named_class(name: &[char], c: char) -> bool {
    match name {
        ['a', 'l', 'n', 'u', 'm'] => c.is_alphanumeric(),
        ['a', 'l', 'p', 'h', 'a'] => c.is_alphabetic(),
        ['a', 's', 'c', 'i', 'i'] => c.is_ascii(),
        ['b', 'l', 'a', 'n', 'k'] => matches!(c, ' ' | '\t'),
        ['c', 'n', 't', 'r', 'l'] => c.is_control(),
        ['d', 'i', 'g', 'i', 't'] => c.is_ascii_digit(),
        ['g', 'r', 'a', 'p', 'h'] => !c.is_control() && !c.is_whitespace(),
        ['l', 'o', 'w', 'e', 'r'] => c.is_lowercase(),
        ['p', 'r', 'i', 'n', 't'] => !c.is_control(),
        ['p', 'u', 'n', 'c', 't'] => !c.is_alphanumeric() && !c.is_control() && !c.is_whitespace(),
        ['s', 'p', 'a', 'c', 'e'] => c.is_whitespace(),
        ['u', 'p', 'p', 'e', 'r'] => c.is_uppercase(),
        ['w', 'o', 'r', 'd'] => c.is_alphanumeric() || c == '_',
        ['x', 'd', 'i', 'g', 'i', 't'] => c.is_ascii_hexdigit(),
        _ => false,
    }
}

/// Parse a bracket expression in place, returning its width and whether
/// it matches. The closing bracket in a named class such as [:digit:]
/// belongs to the member. An unclosed outer bracket is a literal '['.
fn bracket_match(p: &[char], c: char, escapes: bool, nocase: bool) -> Option<(usize, bool)> {
    let negated = matches!(p.get(1), Some('!' | '^'));
    let first = 1 + usize::from(negated);
    let mut i = first;
    let mut found = false;
    let literal = |i: &mut usize| {
        if escapes && p[*i] == '\\' && *i + 1 < p.len() {
            *i += 1;
        }
        *i += 1;
        folded(p[*i - 1], nocase)
    };
    let target = folded(c, nocase);
    while i < p.len() {
        if p[i] == ']' && i != first {
            return Some((i + 1, found != negated));
        }
        if p[i..].starts_with(&['[', ':']) {
            let start = i + 2;
            let end = start
                + p[start..]
                    .iter()
                    .take_while(|c| c.is_ascii_alphabetic())
                    .count();
            if p[end..].starts_with(&[':', ']']) {
                found |= named_class(&p[start..end], c);
                i = end + 2;
                continue;
            }
        }
        let lo = literal(&mut i);
        if i + 1 < p.len() && p[i] == '-' && p[i + 1] != ']' {
            i += 1;
            let hi = literal(&mut i);
            found |= (lo..=hi).contains(&target);
        } else {
            found |= lo == target;
        }
    }
    None
}

/// Match one character and return the number of pattern characters it
/// consumed. Stars and extended groups are handled by the caller.
fn match_one(p: &[char], c: char, escapes: bool, nocase: bool) -> Option<usize> {
    match p {
        ['?', ..] => Some(1),
        ['\\', next, ..] if escapes => (folded(*next, nocase) == folded(c, nocase)).then_some(2),
        ['[', ..] => match bracket_match(p, c, escapes, nocase) {
            Some((width, matches)) => matches.then_some(width),
            None => (c == '[').then_some(1),
        },
        [literal, ..] => (folded(*literal, nocase) == folded(c, nocase)).then_some(1),
        [] => None,
    }
}

/// Iterative two-pointer glob matching. Always interpret an active star
/// before comparing characters, even when the input itself contains '*'.
fn glob_match_iter(pattern: &[char], value: &[char], escapes: bool, nocase: bool) -> bool {
    let (mut pi, mut vi) = (0, 0);
    let mut star = None;
    while vi < value.len() {
        if pattern.get(pi) == Some(&'*') {
            pi += 1;
            star = Some((pi, vi));
        } else if let Some(length) = match_one(&pattern[pi..], value[vi], escapes, nocase) {
            pi += length;
            vi += 1;
        } else if let Some((after_star, start)) = &mut star {
            *start += 1;
            pi = *after_star;
            vi = *start;
        } else {
            return false;
        }
    }
    pattern[pi..].iter().all(|&c| c == '*')
}

// ============================================================
// Extended glob (extglob) pattern matching
// Supports: !(pat), ?(pat), *(pat), +(pat), @(pat)
// ============================================================

/// Check if a pattern contains extglob syntax
pub fn contains_extglob(pattern: &str) -> bool {
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            chars.next();
        } else if matches!(c, '!' | '?' | '*' | '+' | '@') && chars.peek() == Some(&'(') {
            return true;
        }
    }
    false
}

/// Match `value` against a shell pattern the way `case` and
/// `${var#pat}` do: `@(a|b)` and friends are patterns only while
/// `shopt -s extglob` is on, and plain glob syntax otherwise.
pub fn pattern_match(pattern: &str, value: &str, extglob: bool) -> bool {
    if extglob && contains_extglob(pattern) {
        extglob_match(pattern, value)
    } else {
        glob_match(pattern, value)
    }
}

/// Match `value` against an extended-glob `pattern`, anchored at both ends.
///
/// The extended forms are `?(a|b)` (zero or one), `*(a|b)` (zero or more),
/// `+(a|b)` (one or more), `@(a|b)` (exactly one) and `!(a|b)` (anything that
/// is not one of them). Every one of them can be followed by more pattern, so
/// matching has to backtrack over how much of the value the group consumed:
/// `!(no-*)dir*` matches `nodir` only if `!(no-*)` settles on `no` and leaves
/// `dir` for the rest of the pattern.
pub fn extglob_match(pattern: &str, value: &str) -> bool {
    // A pattern with no group is a plain glob; the iterative matcher answers it
    // without the recursion this one needs.
    if !contains_extglob(pattern) {
        return glob_match(pattern, value);
    }
    let p: Vec<char> = pattern.chars().collect();
    let v: Vec<char> = value.chars().collect();
    match_from(&p, 0, &v, 0, MatchMode::default())
}

#[derive(Clone, Copy, Default)]
struct MatchMode {
    nocase: bool,
    literal_dot: bool,
}

impl MatchMode {
    fn new(nocase: bool, literal_dot: bool) -> Self {
        Self {
            nocase,
            literal_dot,
        }
    }

    fn following(self) -> Self {
        Self {
            literal_dot: false,
            ..self
        }
    }
}

/// Match the remaining pattern at the current position. When matching a
/// hidden filename only its first character needs a literal dot.
fn match_from(p: &[char], mut pi: usize, v: &[char], mut vi: usize, mut mode: MatchMode) -> bool {
    while pi < p.len() {
        if let Some((kind, alts, end)) = parse_extglob_group(p, pi) {
            return match_group(kind, &alts, p, end, v, vi, mode);
        }
        if mode.literal_dot && !matches!(&p[pi..], ['.', ..] | ['\\', '.', ..]) {
            return false;
        }
        if p[pi] == '*' {
            return (vi..=v.len()).any(|k| match_from(p, pi + 1, v, k, mode));
        }
        let Some(len) = v
            .get(vi)
            .and_then(|&c| match_one(&p[pi..], c, true, mode.nocase))
        else {
            return false;
        };
        pi += len;
        vi += 1;
        mode = mode.following();
    }
    !mode.literal_dot && vi == v.len()
}

/// The five group operators, by their leading character.
#[derive(Clone, Copy, PartialEq, Eq)]
enum GroupKind {
    ZeroOrOne,  // ?(...)
    ZeroOrMore, // *(...)
    OneOrMore,  // +(...)
    ExactlyOne, // @(...)
    Not,        // !(...)
}

/// Match one group at `v[vi..]`, then `p[end..]` against what is left.
fn match_group(
    kind: GroupKind,
    alts: &[Vec<char>],
    p: &[char],
    end: usize,
    v: &[char],
    vi: usize,
    mode: MatchMode,
) -> bool {
    let once = || {
        (vi..=v.len()).any(|k| {
            alts_match(alts, &v[vi..k], mode) && match_from(p, end, v, k, mode.following())
        })
    };
    match kind {
        GroupKind::Not => {
            !mode.literal_dot
                && (vi..=v.len()).any(|k| {
                    !alts_match(alts, &v[vi..k], mode.following())
                        && match_from(p, end, v, k, mode.following())
                })
        }
        GroupKind::ExactlyOne => once(),
        GroupKind::ZeroOrOne => match_from(p, end, v, vi, mode) || once(),
        GroupKind::ZeroOrMore => match_repeat(alts, p, end, v, vi, true, mode),
        GroupKind::OneOrMore => match_repeat(alts, p, end, v, vi, false, mode),
    }
}

/// Visit each reachable repetition boundary once. A recursive call per
/// character overflows the stack on long +([[:digit:]]) inputs and tries
/// exponentially many equivalent splits for patterns like +(a|aa)b.
fn match_repeat(
    alts: &[Vec<char>],
    p: &[char],
    end: usize,
    v: &[char],
    vi: usize,
    allow_empty: bool,
    mode: MatchMode,
) -> bool {
    if (allow_empty || alts_match(alts, &[], mode)) && match_from(p, end, v, vi, mode) {
        return true;
    }
    // Plain alternatives without a star have a single possible length.
    let lengths: Vec<_> = alts
        .iter()
        .map(|alt| {
            if alt.contains(&'(') {
                None
            } else {
                fixed_match_len(alt)
            }
        })
        .collect();
    let mut reachable = vec![false; v.len() - vi + 1];
    reachable[0] = true;
    for start in vi..v.len() {
        if !reachable[start - vi] {
            continue;
        }
        let current = if start == vi { mode } else { mode.following() };
        for (alt, &length) in alts.iter().zip(&lengths) {
            let remaining = v.len() - start;
            // An empty match cannot reach a new boundary.
            let lengths = match length {
                Some(len) => len.max(1)..=len.min(remaining),
                None => 1..=remaining,
            };
            for len in lengths {
                let next = start + len;
                if !reachable[next - vi] && match_from(alt, 0, &v[start..next], 0, current) {
                    if match_from(p, end, v, next, mode.following()) {
                        return true;
                    }
                    reachable[next - vi] = true;
                }
            }
        }
    }
    false
}

/// True when one alternative matches the whole of `value`.
fn alts_match(alts: &[Vec<char>], value: &[char], mode: MatchMode) -> bool {
    alts.iter().any(|alt| match_from(alt, 0, value, 0, mode))
}

/// Parse the extended-glob group starting at `pattern[start]`, if there is one.
/// Returns its kind, its `|`-separated alternatives and the index just past the
/// closing paren. Alternatives keep their own metacharacters — including nested
/// groups — because they are matched by the same function that parsed them.
fn parse_extglob_group(
    pattern: &[char],
    start: usize,
) -> Option<(GroupKind, Vec<Vec<char>>, usize)> {
    let kind = match pattern.get(start)? {
        '?' => GroupKind::ZeroOrOne,
        '*' => GroupKind::ZeroOrMore,
        '+' => GroupKind::OneOrMore,
        '@' => GroupKind::ExactlyOne,
        '!' => GroupKind::Not,
        _ => return None,
    };
    if pattern.get(start + 1) != Some(&'(') {
        return None;
    }

    let mut alts = Vec::new();
    let mut current = Vec::new();
    let mut depth = 1usize;
    let mut i = start + 2;
    while i < pattern.len() {
        let c = pattern[i];
        match c {
            '\\' if i + 1 < pattern.len() => {
                current.push(c);
                current.push(pattern[i + 1]);
                i += 1;
            }
            '(' => {
                depth += 1;
                current.push(c);
            }
            ')' => {
                depth -= 1;
                if depth == 0 {
                    alts.push(current);
                    return Some((kind, alts, i + 1));
                }
                current.push(c);
            }
            '|' if depth == 1 => {
                alts.push(std::mem::take(&mut current));
            }
            _ => current.push(c),
        }
        i += 1;
    }

    None // Unclosed group: not an extended glob after all.
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escaped_patterns_match_quoted_characters_literally() {
        let plain = MatchOptions::default();
        assert!(pattern_match_with("a\\*", "a*", plain));
        assert!(!pattern_match_with("a\\*", "abc", plain));
        assert!(pattern_match_with("a*", "abc", plain));
        assert!(pattern_match_with(&escape_pattern("[x]?"), "[x]?", plain));
        let nocase = MatchOptions {
            nocase: true,
            ..MatchOptions::default()
        };
        assert!(pattern_match_with("[a-c]BC", "Abc", nocase));
        assert!(!pattern_match_with("[a-c]BC", "Abc", plain));
    }

    #[test]
    fn compiled_patterns_know_their_fixed_length() {
        let options = MatchOptions::default();
        assert_eq!(
            CompiledPattern::new("a?[xyz]\\*", options).fixed_len,
            Some(4)
        );
        assert_eq!(CompiledPattern::new("a*", options).fixed_len, None);
        let compiled = CompiledPattern::new("[ab]c", options);
        assert!(compiled.matches(&compiled.prepare("bc")));
        assert_eq!(compiled.first_literal(), None);
        assert_eq!(
            CompiledPattern::new("\\*x", options).first_literal(),
            Some('*')
        );
    }

    #[test]
    fn test_exact() {
        assert!(glob_match("hello", "hello"));
        assert!(!glob_match("hello", "world"));
    }

    #[test]
    fn test_star() {
        assert!(glob_match("*", "anything"));
        assert!(glob_match("he*", "hello"));
        assert!(glob_match("*lo", "hello"));
        assert!(glob_match("h*l*o", "hello"));
        assert!(!glob_match("h*x", "hello"));
    }

    #[test]
    fn test_question() {
        assert!(glob_match("h?llo", "hello"));
        assert!(!glob_match("h?llo", "hllo"));
    }

    #[test]
    fn test_empty() {
        assert!(glob_match("", ""));
        assert!(glob_match("*", ""));
        assert!(!glob_match("?", ""));
    }

    #[test]
    fn test_many_stars_no_exponential() {
        // This would blow up with naive recursion
        let pat = "a*a*a*a*a*a*a*a*b";
        let val = "aaaaaaaaaaaaaaaa";
        assert!(!glob_match(pat, val));
    }

    // Character class tests
    #[test]
    fn test_char_class_basic() {
        assert!(glob_match("[abc]", "a"));
        assert!(glob_match("[abc]", "b"));
        assert!(glob_match("[abc]", "c"));
        assert!(!glob_match("[abc]", "d"));
        assert!(!glob_match("[abc]", ""));
    }

    #[test]
    fn test_char_class_range() {
        assert!(glob_match("[a-z]", "a"));
        assert!(glob_match("[a-z]", "m"));
        assert!(glob_match("[a-z]", "z"));
        assert!(!glob_match("[a-z]", "A"));
        assert!(!glob_match("[a-z]", "0"));
    }

    #[test]
    fn test_char_class_negation() {
        assert!(!glob_match("[!abc]", "a"));
        assert!(glob_match("[!abc]", "d"));
        assert!(!glob_match("[^abc]", "b"));
        assert!(glob_match("[^abc]", "x"));
    }

    #[test]
    fn test_char_class_negated_range() {
        assert!(!glob_match("[!a-z]", "m"));
        assert!(glob_match("[!a-z]", "M"));
        assert!(glob_match("[!a-z]", "5"));
    }

    #[test]
    fn test_char_class_with_wildcards() {
        assert!(glob_match("*.[ch]", "foo.c"));
        assert!(glob_match("*.[ch]", "bar.h"));
        assert!(!glob_match("*.[ch]", "baz.o"));
        assert!(glob_match("[abc]*", "alpha"));
        assert!(!glob_match("[abc]*", "delta"));
        assert!(glob_match("?[0-9]?", "a5b"));
        assert!(!glob_match("?[0-9]?", "abc"));
    }

    #[test]
    fn test_char_class_unclosed_bracket() {
        // Unclosed '[' should be treated as a literal
        assert!(glob_match("[", "["));
        assert!(!glob_match("[", "a"));
        assert!(glob_match("[abc", "[abc"));
    }

    #[test]
    fn test_char_class_bracket_as_member() {
        // ']' right after '[' is treated as literal member
        assert!(glob_match("[]abc]", "]"));
        assert!(glob_match("[]abc]", "a"));
    }

    #[test]
    fn test_char_class_multiple_ranges() {
        assert!(glob_match("[a-zA-Z0-9]", "g"));
        assert!(glob_match("[a-zA-Z0-9]", "G"));
        assert!(glob_match("[a-zA-Z0-9]", "5"));
        assert!(!glob_match("[a-zA-Z0-9]", "!"));
    }

    #[test]
    fn test_char_class_in_complex_pattern() {
        assert!(glob_match("file[0-9].txt", "file3.txt"));
        assert!(!glob_match("file[0-9].txt", "fileA.txt"));
        assert!(glob_match("*[!.]*", "hello"));
        assert!(glob_match("[a-z][a-z][a-z]", "abc"));
        assert!(!glob_match("[a-z][a-z][a-z]", "ab1"));
    }

    #[test]
    fn test_extglob_basic() {
        // Test contains_extglob detection
        assert!(contains_extglob("!(pattern)"));
        assert!(contains_extglob("?(pattern)"));
        assert!(contains_extglob("*(pattern)"));
        assert!(contains_extglob("+(pattern)"));
        assert!(contains_extglob("@(pattern)"));
        assert!(!contains_extglob("*pattern"));
        assert!(!contains_extglob("?pattern"));
        assert!(!contains_extglob("[pattern]"));
    }

    #[test]
    fn test_extglob_negation() {
        // !(pat): match anything NOT matching pat
        assert!(extglob_match("!(test)", "hello"));
        assert!(extglob_match("!(test)", "foo"));
        assert!(!extglob_match("!(test)", "test"));
        assert!(extglob_match("!(*.txt)", "file.rs"));
        assert!(!extglob_match("!(*.txt)", "file.txt"));
    }

    #[test]
    fn repeated_patterns_keep_stack_usage_independent_of_input_length() {
        assert!(extglob_match("+([[:digit:]])", &"1".repeat(50_000)));
        assert!(!extglob_match("+(a|aa)b", &"a".repeat(50_000)));
        assert!(extglob_match("+(a|)x", "x"));
    }

    #[test]
    fn test_extglob_optional() {
        // ?(pat): match 0 or 1 occurrence
        assert!(extglob_match("?(test)", ""));
        assert!(extglob_match("?(test)", "test"));
        assert!(!extglob_match("?(test)", "testtest"));
    }

    #[test]
    fn test_extglob_zero_or_more() {
        // *(pat): match 0 or more occurrences
        assert!(extglob_match("*(test)", ""));
        assert!(extglob_match("*(test)", "test"));
        assert!(extglob_match("*(test)", "testtest"));
        assert!(extglob_match("*(test)", "testtesttest"));
    }

    #[test]
    fn test_extglob_one_or_more() {
        // +(pat): match 1 or more occurrences
        assert!(!extglob_match("+(test)", ""));
        assert!(extglob_match("+(test)", "test"));
        assert!(extglob_match("+(test)", "testtest"));
        assert!(extglob_match("+(test)", "testtesttest"));
    }

    #[test]
    fn test_extglob_exactly_one() {
        // @(pat): match exactly one pattern
        assert!(!extglob_match("@(foo|bar)", "foobar"));
        assert!(extglob_match("@(foo|bar)", "foo"));
        assert!(extglob_match("@(foo|bar)", "bar"));
        assert!(!extglob_match("@(foo|bar)", "baz"));
    }

    /// A group is rarely the whole pattern. Matching it used to consume nothing
    /// (`!(...)`) or the first alternative that fit (`@(...)`), so anything
    /// after the group could not match — the shape bash-completion is built on.
    #[test]
    fn test_extglob_group_followed_by_more_pattern() {
        assert!(extglob_match("!(x)bc", "abc"));
        assert!(extglob_match("!(no-*)dir*", "nodir"));
        assert!(extglob_match("--!(no-*)dir*", "--nodir"));
        assert!(!extglob_match("--!(no-*)dir*", "--no-fdir"));
        assert!(extglob_match("@(a|ab)c", "abc"));
        assert!(extglob_match("+(a|b)c", "aabc"));
        assert!(extglob_match("?(a)bc", "bc"));
        assert!(extglob_match("*(ab)c", "ababc"));
        assert!(!extglob_match("*(ab)c", "abax"));
        // Groups nest, and the value after them still has to line up.
        assert!(extglob_match("@(a|!(b))z", "cz"));
        assert!(extglob_match("-?(\\[)+([a-zA-Z0-9?])", "-abc"));
        assert!(extglob_match("-?(\\[)+([a-zA-Z0-9?])", "-[a"));
    }

    #[test]
    fn test_extglob_alternatives_carry_glob_syntax() {
        assert!(extglob_match("@(Linux|GNU/*)", "Linux"));
        assert!(extglob_match("@(Linux|GNU/*)", "GNU/kFreeBSD"));
        assert!(!extglob_match("@(Linux|GNU/*)", "Darwin"));
        assert!(extglob_match("*@(solaris|aix)*", "solaris2.11"));
        assert!(!extglob_match("*@(solaris|aix)*", "linux-gnu"));
        assert!(extglob_match("!(*.txt)", "file.rs"));
        assert!(!extglob_match("!(*.txt)", "file.txt"));
    }

    /// `pattern_match` is the gate `shopt -s extglob` controls: with the option
    /// off, `@(a|b)` is not a group at all.
    #[test]
    fn test_pattern_match_honours_extglob_option() {
        assert!(pattern_match("@(foo|bar)", "foo", true));
        assert!(!pattern_match("@(foo|bar)", "foo", false));
        assert!(pattern_match("@(foo|bar)", "@(foo|bar)", false));
        // Plain globs behave the same either way.
        assert!(pattern_match("*.txt", "a.txt", true));
        assert!(pattern_match("*.txt", "a.txt", false));
    }
}
