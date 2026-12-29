/// Recursive descent parser for bash-compatible shell grammar.
///
/// Grammar (simplified):
///   program         = complete_command*
///   complete_command = and_or_list ((';' | '&' | '&!') and_or_list)* [';' | '&' | '&!']
///   and_or_list     = pipeline (('&&' | '||') pipeline)*
///   pipeline        = ['!'] command ('|' command)*
///   command         = simple_command | compound_command | function_def
///   simple_command  = (assignment)* word+ (redirect)*
use super::ast::*;
use super::lexer::{
    matching_expanded_subscript_end, matching_subscript_end, Lexer, RedirectOp, SpannedToken, Token,
};

#[derive(Debug)]
pub enum ParseError {
    Unexpected(String),
    Incomplete,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ParseError::Unexpected(msg) => write!(f, "syntax error: {}", msg),
            ParseError::Incomplete => write!(f, "incomplete input"),
        }
    }
}

fn copy_balanced(chars: &mut std::iter::Peekable<std::str::Chars>, out: &mut String, close: char) {
    let open = match close {
        ')' => '(',
        ']' => '[',
        _ => '{',
    };
    let mut depth = 0usize;
    for c in chars.by_ref() {
        out.push(c);
        if c == open {
            depth += 1;
        } else if c == close {
            depth -= 1;
            if depth == 0 {
                return;
            }
        }
    }
}

/// Protect the regex metacharacters that word expansion would otherwise claim.
///
/// The `=~` operand still goes through expansion (bash expands `$re` there), but
/// it must not go through pathname or brace expansion: `[0-9]` would glob
/// against the cwd, `a{1,2}` would split into two words, and `\.` would lose its
/// backslash. Quoted stretches and `$(...)`/`${...}`/backticks are copied
/// verbatim, so they keep their own rules.
fn protect_regex_operand(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 8);
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                out.push(c);
                for c2 in chars.by_ref() {
                    out.push(c2);
                    if c2 == '\'' {
                        break;
                    }
                }
            }
            '"' => {
                out.push(c);
                while let Some(c2) = chars.next() {
                    out.push(c2);
                    if c2 == '\\' {
                        if let Some(c3) = chars.next() {
                            out.push(c3);
                        }
                        continue;
                    }
                    if c2 == '"' {
                        break;
                    }
                }
            }
            '`' => {
                out.push(c);
                for c2 in chars.by_ref() {
                    out.push(c2);
                    if c2 == '`' {
                        break;
                    }
                }
            }
            '$' => {
                out.push(c);
                match chars.peek() {
                    Some(&'(') => copy_balanced(&mut chars, &mut out, ')'),
                    Some(&'{') => copy_balanced(&mut chars, &mut out, '}'),
                    Some(&'[') => copy_balanced(&mut chars, &mut out, ']'),
                    _ => {}
                }
            }
            '\\' | '*' | '?' | '[' | ']' | '{' | '}' | '~' | '<' | '>' => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

/// Split a C-style for header into its `init ; condition ; update` sections on
/// top-level semicolons (those not nested inside parentheses).
fn split_for_header(s: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut depth = 0i32;
    for c in s.chars() {
        match c {
            '(' => {
                depth += 1;
                cur.push(c);
            }
            ')' => {
                depth -= 1;
                cur.push(c);
            }
            ';' if depth == 0 => {
                parts.push(cur.trim().to_string());
                cur.clear();
            }
            _ => cur.push(c),
        }
    }
    parts.push(cur.trim().to_string());
    parts
}

/// How the source text after an opening `((` ends.
#[derive(Debug, PartialEq, Eq)]
enum DoubleParenEnd {
    /// The expression is the first `len` bytes, and `))` follows it.
    Arithmetic(usize),
    /// The inner `(` closes without a `)` right behind it, so bash reads the
    /// `((` as two nested subshells: `((cd /tmp && ls) | wc -l)`.
    Subshells,
    /// The input ends inside the expression.
    Incomplete,
}

/// Find the end of the text after `((` the way bash's `parse_arith_cmd` does:
/// follow parenthesis depth to the `)` that closes the inner `(`, then require
/// a second `)` immediately after it. Quotes, backquotes and backslash escapes
/// hide parentheses; `$(...)` and `$((...))` simply nest.
fn scan_double_paren(src: &str) -> DoubleParenEnd {
    let bytes = src.as_bytes();
    let mut depth = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 1,
            quote @ (b'\'' | b'`') => match bytes[i + 1..].iter().position(|&b| b == quote) {
                Some(offset) => i += offset + 1,
                None => return DoubleParenEnd::Incomplete,
            },
            b'"' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b'"' {
                    if bytes[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                if i >= bytes.len() {
                    return DoubleParenEnd::Incomplete;
                }
            }
            b'(' => depth += 1,
            b')' if depth > 0 => depth -= 1,
            b')' => {
                return if bytes.get(i + 1) == Some(&b')') {
                    DoubleParenEnd::Arithmetic(i)
                } else {
                    DoubleParenEnd::Subshells
                };
            }
            _ => {}
        }
        i += 1;
    }
    DoubleParenEnd::Incomplete
}

/// Keep the unconsumed source available via `Chars::as_str` so a word
/// parser can delegate to the lexer without copying the rest of the word.
trait PeekChar {
    fn peek_char(&self) -> Option<char>;
}

impl PeekChar for std::str::Chars<'_> {
    fn peek_char(&self) -> Option<char> {
        self.clone().next()
    }
}

/// Split the body of an array literal (`arr=(...)`) into element words. Quoting
/// is honored, so `("a b" c)` is two elements and not three, and `#` starting a
/// word begins a comment as it does in bash. Return `None` for unclosed syntax
/// when the body came from an expanded declaration operand.
fn split_array_elements(s: &str) -> Option<Vec<String>> {
    let mut elems = Vec::new();
    let mut cur = String::new();
    // Whitespace does not separate elements inside quotes or substitutions.
    // Constructs may nest, so `"$(echo "1 2")"` is one element.
    let mut open: Vec<char> = Vec::new();
    let mut chars = s.chars();

    while let Some(c) = chars.next() {
        let top = open.last().copied();
        match c {
            '\\' => {
                cur.push(c);
                cur.push(chars.next()?);
            }
            // In $'...' a backslash can protect the closing quote. Both forms
            // are literal text inside double quotes.
            '\'' | '$' if top != Some('"') && (c == '\'' || chars.peek_char() == Some('\'')) => {
                let ansi_c = c == '$';
                cur.push(c);
                if ansi_c {
                    cur.push(chars.next()?);
                }
                copy_single_quote_body(&mut chars, &mut cur, ansi_c)?;
            }
            '"' | '`' => {
                cur.push(c);
                if top == Some(c) {
                    open.pop();
                } else {
                    open.push(c);
                }
            }
            '$' | '<' | '>' if (c == '$' || top != Some('"')) && chars.peek_char() == Some('(') => {
                cur.push(c);
                cur.push(chars.next().expect("peeked"));
                if !read_parenthesized_substitution(&mut chars, &mut cur) {
                    return None;
                }
                cur.push(')');
            }
            '$' if chars.peek_char() == Some('{') => {
                cur.push(c);
                cur.push(chars.next().expect("peeked"));
                open.push('}');
            }
            '}' if top == Some(c) => {
                open.pop();
                cur.push(c);
            }
            '#' if open.is_empty() && cur.is_empty() => {
                while let Some(c2) = chars.peek_char() {
                    if c2 == '\n' {
                        break;
                    }
                    chars.next();
                }
            }
            ' ' | '\t' | '\n' | '\r' if open.is_empty() => {
                if !cur.is_empty() {
                    elems.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(c),
        }
    }

    if !cur.is_empty() {
        elems.push(cur);
    }
    open.is_empty().then_some(elems)
}

/// Copy a single-quoted body and its closing quote without decoding escapes.
fn copy_single_quote_body(
    chars: &mut impl Iterator<Item = char>,
    word: &mut String,
    ansi_c: bool,
) -> Option<()> {
    loop {
        let c = chars.next()?;
        word.push(c);
        match c {
            '\'' => return Some(()),
            '\\' if ansi_c => word.push(chars.next()?),
            _ => {}
        }
    }
}

pub struct Parser<'a> {
    lexer: Lexer<'a>,
    current: SpannedToken,
    peeked: Option<SpannedToken>,
    input: &'a str,
    // End of the bodies queued for the next unquoted newline. Multiple
    // here-documents on one line consume successive regions of the input.
    heredoc_resume: Option<usize>,
    /// Line of the last queried byte. A forward parse never needs an index
    /// of every newline, even when lookahead jumps across a here-document.
    line_offset: usize,
    line_number: usize,
    /// Syntax checks can discard finished commands and execution metadata.
    checking: bool,
    /// Span of the token `advance` consumed most recently.
    prev_span: (usize, usize),
    recording: Option<CommandText>,
}

/// Render `BASH_COMMAND` as the parser consumes each token. Redirects such
/// as `2>&1`, `<<EOF` and `{fd}>` can suppress the next separator.
#[derive(Default)]
struct CommandText {
    text: String,
    glue_next: bool,
}

/// Unlike parentheses, braces are reserved words only in certain grammar
/// positions. Preserve their lexer tokens for highlighting and editor callers.
fn next_parser_token(lexer: &mut Lexer<'_>) -> SpannedToken {
    let mut next = lexer.next_token();
    let brace = match next.token {
        Token::LBrace => "{",
        Token::RBrace => "}",
        _ => return next,
    };
    next.token = Token::Word(brace.to_string());
    next
}

impl<'a> Parser<'a> {
    pub fn new(input: &'a str) -> Self {
        let mut lexer = Lexer::new(input);
        let current = next_parser_token(&mut lexer);
        Parser {
            lexer,
            current,
            peeked: None,
            input,
            heredoc_resume: None,
            line_offset: 0,
            line_number: 1,
            checking: false,
            prev_span: (0, 0),
            recording: None,
        }
    }

    /// A complete, unadorned command name can be dispatched without
    /// allocating the list, pipeline and command nodes. Use strict lexer
    /// tokens and keep the lookahead for parse_program on any fallback.
    pub(crate) fn single_command_name(&mut self) -> Option<&str> {
        let Token::Word(name) = &self.current.token else {
            return None;
        };
        if !is_plain_word(name)
            || name.contains('=')
            || is_reserved_word(name)
            || is_compound_keyword(name)
            || name == "time"
            // Only a single terminal separator is harmless. Its byte
            // span must reach EOF, even when the next character is UTF-8.
            || !matches!(self.peek(), Token::Eof | Token::Newline | Token::Semi)
            || self.peek_span().1 != self.input.len()
            || self.lexer.has_incomplete_construct()
        {
            return None;
        }
        match &self.current.token {
            Token::Word(name) => Some(name),
            _ => None,
        }
    }

    /// 1-based line of byte `offset`.
    fn line_at(&mut self, offset: usize) -> usize {
        if self.checking {
            return 0;
        }
        let bytes = self.input.as_bytes();
        if offset >= self.line_offset {
            self.line_number +=
                memchr::memchr_iter(b'\n', &bytes[self.line_offset..offset]).count();
        } else {
            // A lookahead can ask for a later token before the current one.
            self.line_number -=
                memchr::memchr_iter(b'\n', &bytes[offset..self.line_offset]).count();
        }
        self.line_offset = offset;
        self.line_number
    }

    /// Line holding the last character of a token. A token that spans lines
    /// (a quoted newline, a line continuation before it) reports its last
    /// line, which is where bash's lexer is when it has read the token.
    fn end_line(&mut self, span: (usize, usize)) -> usize {
        self.line_at(span.1.saturating_sub(1).max(span.0))
    }

    fn peek_span(&mut self) -> (usize, usize) {
        self.peek();
        self.peeked
            .as_ref()
            .map_or(self.current.span, |token| token.span)
    }

    /// Start collecting the tokens of a command's text, returning any outer
    /// collection so it can be resumed afterwards.
    fn begin_recording(&mut self) -> Option<CommandText> {
        if self.checking {
            return None;
        }
        self.recording.replace(CommandText::default())
    }

    fn finish_recording(&mut self, outer: Option<CommandText>) -> String {
        std::mem::replace(&mut self.recording, outer)
            .unwrap_or_default()
            .text
    }

    fn glue_recorded_token(&mut self) {
        if let Some(record) = self.recording.as_mut() {
            record.glue_next = true;
        }
    }

    fn advance(&mut self) {
        self.apply_heredoc_skip();
        self.prev_span = self.current.span;
        if let Some(record) = self.recording.as_mut() {
            // Line breaks inside a header (`for x\nin ...`) are not part of
            // the command's printed form.
            if self.current.token != Token::Newline {
                if !record.text.is_empty() && !record.glue_next {
                    record.text.push(' ');
                }
                let (start, end) = self.current.span;
                record
                    .text
                    .push_str(self.input.get(start..end).unwrap_or_default());
                record.glue_next = matches!(
                    self.current.token,
                    Token::DupFd
                        | Token::HereDoc
                        | Token::HereDocStrip
                        | Token::RedirectFd(
                            _,
                            RedirectOp::DupOutput
                                | RedirectOp::DupInput
                                | RedirectOp::HereDoc
                                | RedirectOp::HereDocStrip
                        )
                );
            }
        }
        if let Some(t) = self.peeked.take() {
            self.current = t;
        } else {
            self.current = next_parser_token(&mut self.lexer);
        }
    }

    /// Skip when we are about to read *past* the newline. By then the
    /// delimiter immediately before it has also registered its body.
    fn apply_heredoc_skip(&mut self) {
        if self.current.token == Token::Newline {
            if let Some(resume) = self.heredoc_resume.take() {
                self.lexer.set_pos(resume);
                self.peeked = None;
            }
        }
    }

    fn peek(&mut self) -> &Token {
        self.apply_heredoc_skip();
        if self.peeked.is_none() {
            self.peeked = Some(next_parser_token(&mut self.lexer));
        }
        &self.peeked.as_ref().unwrap().token
    }

    fn expect_word(&mut self) -> Result<String, ParseError> {
        match &mut self.current.token {
            Token::Word(w) => {
                let w = std::mem::take(w);
                self.advance();
                Ok(w)
            }
            Token::Eof => Err(ParseError::Incomplete),
            other => Err(ParseError::Unexpected(format!(
                "expected word, got {:?}",
                other
            ))),
        }
    }

    /// A pipeline, continued header or quoted newline can follow the
    /// delimiter. Find the first newline token, once per header.
    fn collect_here_doc_content(
        &mut self,
        delimiter: &str,
        strip_tabs: bool,
        expand: bool,
    ) -> Result<String, ParseError> {
        let body_start = if let Some(resume) = self.heredoc_resume {
            resume
        } else if self.current.token == Token::Newline {
            self.current.span.1
        } else {
            let mut probe = Lexer::new(self.input);
            probe.set_pos(self.current.span.1);
            loop {
                match probe.next_token().token {
                    Token::Newline => break probe.pos(),
                    Token::Eof => return Err(ParseError::Incomplete),
                    _ => {}
                }
            }
        };
        let (content, length) =
            here_doc_body(&self.input[body_start..], delimiter, strip_tabs, expand)
                .ok_or(ParseError::Incomplete)?;
        self.heredoc_resume = Some(body_start + length);
        Ok(content)
    }

    fn skip_newlines(&mut self) {
        while self.current.token == Token::Newline {
            self.advance();
        }
    }

    fn is_keyword(&self, kw: &str) -> bool {
        matches!(&self.current.token, Token::Word(w) if w == kw)
    }

    fn expect_keyword(&mut self, kw: &str) -> Result<(), ParseError> {
        if self.is_keyword(kw) {
            self.advance();
            Ok(())
        } else if self.current.token == Token::Eof {
            Err(ParseError::Incomplete)
        } else {
            Err(ParseError::Unexpected(format!(
                "expected '{}', got {:?}",
                kw, self.current.token
            )))
        }
    }

    fn is_redirect(&self) -> bool {
        token_is_redirect(&self.current.token)
    }

    /// `{name}` immediately followed by a redirection operator: the shell
    /// allocates the descriptor and stores its number in `name`.
    fn fd_variable_prefix(&mut self) -> Option<String> {
        let Token::Word(word) = &self.current.token else {
            return None;
        };
        let name = word.strip_prefix('{')?.strip_suffix('}')?;
        if !is_fd_variable_name(name) {
            return None;
        }
        let name = name.to_string();
        let end = self.current.span.1;
        let next = self.peek_span();
        let adjacent = next.0 == end;
        // `{x}2>file` is a word followed by an ordinary redirection.
        let numbered = self
            .input
            .as_bytes()
            .get(next.0)
            .is_some_and(u8::is_ascii_digit);
        let redirect = !numbered
            && self.peeked.as_ref().is_some_and(|t| {
                token_is_redirect(&t.token)
                    && !matches!(
                        t.token,
                        // Here-documents and `&>` have no single descriptor.
                        Token::HereDoc
                            | Token::HereDocStrip
                            | Token::HereString
                            | Token::RedirectAllOut
                            | Token::RedirectAllAppend
                    )
            });
        (adjacent && redirect).then_some(name)
    }

    fn parse_redirect(&mut self) -> Result<Redirect, ParseError> {
        let strip_tabs = matches!(
            self.current.token,
            Token::HereDocStrip | Token::RedirectFd(_, RedirectOp::HereDocStrip)
        );
        let (fd, kind) = match &self.current.token {
            Token::RedirectOut => (None, RedirectKind::Output),
            Token::RedirectClobber => (None, RedirectKind::Clobber),
            Token::RedirectAppend => (None, RedirectKind::Append),
            Token::RedirectIn => (None, RedirectKind::Input),
            Token::HereString => (None, RedirectKind::HereString),
            Token::HereDoc | Token::HereDocStrip => (None, RedirectKind::HereDoc),
            Token::DupFd => (None, RedirectKind::DupOutput),
            Token::RedirectAllOut => (None, RedirectKind::OutputAll),
            Token::RedirectAllAppend => (None, RedirectKind::AppendAll),
            Token::RedirectFd(n, op) => {
                let kind = match op {
                    RedirectOp::Output => RedirectKind::Output,
                    RedirectOp::Clobber => RedirectKind::Clobber,
                    RedirectOp::Append => RedirectKind::Append,
                    RedirectOp::Input => RedirectKind::Input,
                    RedirectOp::DupOutput => RedirectKind::DupOutput,
                    RedirectOp::DupInput => RedirectKind::DupInput,
                    RedirectOp::HereDoc | RedirectOp::HereDocStrip => RedirectKind::HereDoc,
                    RedirectOp::HereString => RedirectKind::HereString,
                };
                (Some(*n), kind)
            }
            _ => return Err(ParseError::Unexpected("expected redirect".into())),
        };
        self.advance();
        let raw = self.expect_word()?;
        let (target, here_doc) = if kind == RedirectKind::HereDoc {
            // The delimiter receives quote removal only. In particular,
            // `<<$name` has a literal '$' even under `set -u`.
            let (delimiter, quoted) = here_doc_delimiter(&raw);
            let content = self.collect_here_doc_content(&delimiter, strip_tabs, !quoted)?;
            let options = HereDocOptions {
                delimiter: raw,
                content,
                strip_tabs,
                expand_vars: !quoted,
            };
            (vec![WordPart::Literal(delimiter)], Some(options))
        } else {
            let target = parse_word_parts(&raw);
            let options = (kind == RedirectKind::HereString).then(|| HereDocOptions {
                content: format!("{raw}\n"),
                delimiter: raw,
                strip_tabs: false,
                expand_vars: true,
            });
            (target, options)
        };
        Ok(Redirect {
            fd,
            kind,
            target,
            here_doc,
            fd_var: None,
        })
    }

    fn is_command_start(&mut self) -> bool {
        let is_do = matches!(&self.current.token, Token::Word(w) if w == "do");
        if is_do {
            let is_closure = matches!(self.peek(), Token::Word(nw) if nw.starts_with("{|"));
            if is_closure {
                return true;
            }
        }
        match &self.current.token {
            Token::Word(w) => !is_list_terminator(w),
            Token::LParen => true,
            _ => self.is_redirect(),
        }
    }

    fn parse_simple_command(&mut self) -> Result<Command, ParseError> {
        let mut assignments = Vec::new();
        let mut words: Vec<Word> = Vec::new();
        let mut redirects = Vec::new();

        // Bash records a simple command's line when its grammar reduces the
        // first element. After a plain word that needs one token of look-ahead
        // (the word could still start `name()`), so `echo "a<newline>b"`
        // reports the line the string ends on; an assignment or redirection
        // is reduced on its own last token.
        let first_is_word = matches!(&self.current.token, Token::Word(w) if !is_assignment(w));
        let mut line = if first_is_word {
            let span = self.peek_span();
            self.end_line(span)
        } else {
            0
        };
        let outer_recording = self.begin_recording();

        let mut compound_args = Vec::new();
        let result = self.parse_simple_command_rest(
            &mut assignments,
            &mut words,
            &mut redirects,
            &mut compound_args,
            &mut line,
        );
        let text = self.finish_recording(outer_recording);
        result?;

        if words.is_empty() && assignments.is_empty() && redirects.is_empty() {
            if self.current.token == Token::Eof {
                return Err(ParseError::Incomplete);
            }
            return Err(ParseError::Unexpected(format!(
                "expected command, got {:?}",
                self.current.token
            )));
        }

        Ok(Command::Simple(SimpleCommand {
            assignments,
            words,
            redirects,
            line,
            text,
            compound_args,
        }))
    }

    /// Redirects can occur between assignments. Only the first ordinary
    /// command word ends the prefix, so `>log X=y cmd` still binds X.
    fn parse_simple_command_rest(
        &mut self,
        assignments: &mut Vec<Assignment>,
        words: &mut Vec<Word>,
        redirects: &mut Vec<Redirect>,
        compound_args: &mut Vec<(usize, String)>,
        line: &mut usize,
    ) -> Result<(), ParseError> {
        let mut closed_conditional = false;
        loop {
            if let Some(name) = self.fd_variable_prefix() {
                self.advance();
                self.glue_recorded_token();
                let mut redirect = self.parse_redirect()?;
                redirect.fd_var = Some(name);
                redirects.push(redirect);
            } else if self.is_redirect() {
                redirects.push(self.parse_redirect()?);
                if *line == 0 {
                    *line = self.end_line(self.prev_span);
                }
            } else if closed_conditional {
                return self.require_command_boundary();
            } else if let Token::Word(w) = &mut self.current.token {
                if words.is_empty() && is_assignment(w) {
                    let text = std::mem::take(w);
                    assignments.push(parse_assignment(&text, self)?);
                    if *line == 0 {
                        *line = self.end_line(self.prev_span);
                    }
                    continue;
                }
                let conditional = words.is_empty() && w == "[[";
                if is_declaration_command(words) && split_compound_assignment(w).is_some() {
                    compound_args.push((words.len(), w.clone()));
                }
                words.push(take_word_parts(w));
                self.advance();
                // `[[` opens a conditional expression: everything up to the
                // matching `]]` belongs to it, including operator characters.
                if conditional {
                    self.parse_conditional_words(words)?;
                    closed_conditional = true;
                }
            } else {
                return Ok(());
            }
        }
    }

    /// Collect the body of a `[[ ... ]]` conditional, stopping after the closing
    /// `]]`. Inside a conditional, `&&`, `||`, `(`, `)`, `<` and `>` are part of
    /// the expression rather than list operators or redirections, so the
    /// operator tokens the lexer produced are turned back into plain words for
    /// the `[[` builtin to evaluate.
    fn parse_conditional_words(&mut self, words: &mut Vec<Word>) -> Result<(), ParseError> {
        loop {
            let op = match &self.current.token {
                Token::Word(w) => {
                    let w = w.clone();
                    if w == "]]" {
                        words.push(vec![WordPart::Literal(w)]);
                        self.advance();
                        return Ok(());
                    }
                    // Even an escaped ordinary character can distinguish
                    // an operand from syntax here, e.g. \-n and \&\&.
                    words.push(parse_word_parts_with_escapes(&w, true));
                    self.advance();
                    // The right operand of `=~` is a regex, not an expression:
                    // it has to survive as ONE word. `(a|z)bc` reaches us as
                    // LParen/Word/Pipe/Word/RParen/Word, and pushing those
                    // separately handed `Regex::new("(")` a broken pattern (and
                    // `|` fell out of the conditional entirely).
                    if w == "=~" {
                        self.parse_regex_operand(words)?;
                    }
                    continue;
                }
                Token::And => "&&",
                Token::Or => "||",
                Token::LParen => "(",
                Token::RParen => ")",
                Token::RedirectIn => "<",
                Token::RedirectOut => ">",
                // A conditional may be continued across lines until its `]]`.
                Token::Newline => {
                    self.advance();
                    continue;
                }
                Token::Eof => return Err(ParseError::Incomplete),
                token => {
                    return Err(ParseError::Unexpected(format!(
                        "unexpected token {token:?} before ']]'"
                    )))
                }
            };
            words.push(vec![WordPart::Literal(op.to_string())]);
            self.advance();
        }
    }

    /// Take the right operand of `[[ ... =~ ... ]]` as a single word, straight
    /// from the source text: the lexer's token boundaries are meaningless inside
    /// a regex, so adjacent tokens (no whitespace between their spans) are one
    /// operand.
    fn parse_regex_operand(&mut self, words: &mut Vec<Word>) -> Result<(), ParseError> {
        match &self.current.token {
            Token::Eof => return Err(ParseError::Incomplete),
            // `[[ x =~ ]]` is malformed; let the normal path report it.
            Token::Newline => return Ok(()),
            Token::Word(w) if w == "]]" => return Ok(()),
            _ => {}
        }
        let start = self.current.span.0;
        let mut end = self.current.span.1;
        self.advance();
        loop {
            match &self.current.token {
                Token::Eof | Token::Newline => break,
                // A gap between spans is whitespace: the operand ended.
                _ if self.current.span.0 != end => break,
                _ => {
                    end = self.current.span.1;
                    self.advance();
                }
            }
        }
        let raw = &self.input[start..end];
        // Quoted parts survive as quoted word parts; the conditional expander
        // makes their text literal within the regex.
        words.push(parse_word_parts(&protect_regex_operand(raw)));
        Ok(())
    }

    fn parse_compound_command(&mut self) -> Result<Command, ParseError> {
        match &self.current.token {
            Token::LParen => {
                // Only touching parentheses open an arithmetic command, as in
                // bash: `( (cmd) )` is two subshells.
                if self.at_double_paren() {
                    self.parse_arithmetic_command()
                } else {
                    self.parse_subshell()
                }
            }
            Token::Word(w) => {
                match w.as_str() {
                    "{" => self.parse_brace_group(),
                    "if" => self.parse_if(),
                    "for" => self.parse_for(),
                    "while" | "until" => self.parse_conditional_loop(),
                    "case" => self.parse_case(),
                    "select" => {
                        // Phase 5a: `select` is also a value-aware projection
                        // builtin (nushell-style). Only treat it as the bash
                        // compound `select var in ...; do ...; done` when the
                        // very next token is a Word that doesn't look like a
                        // pipe argument and is followed by `in`/`do`.
                        if self.looks_like_select_compound() {
                            self.parse_select()
                        } else {
                            self.parse_simple_command()
                        }
                    }
                    _ => self.parse_simple_command(),
                }
            }
            _ => self.parse_simple_command(),
        }
    }

    fn parse_subshell(&mut self) -> Result<Command, ParseError> {
        self.advance(); // consume (
        self.skip_newlines();
        let body = self.parse_nonempty_list()?;
        if self.current.token != Token::RParen {
            return Err(if self.current.token == Token::Eof {
                ParseError::Incomplete
            } else {
                ParseError::Unexpected(format!("expected ')', got {:?}", self.current.token))
            });
        }
        self.advance();
        let redirects = self.parse_optional_redirects()?;
        Ok(Command::Compound(CompoundCommand::Subshell {
            body,
            redirects,
        }))
    }

    fn parse_brace_group(&mut self) -> Result<Command, ParseError> {
        self.advance(); // consume {
        self.skip_newlines();
        let body = self.parse_nonempty_list()?;
        self.expect_keyword("}")?;
        let redirects = self.parse_optional_redirects()?;
        Ok(Command::Compound(CompoundCommand::BraceGroup {
            body,
            redirects,
        }))
    }

    fn parse_if(&mut self) -> Result<Command, ParseError> {
        self.advance(); // consume "if"
        self.skip_newlines();
        let mut conditions = Vec::new();
        let condition = self.parse_nonempty_list()?;
        self.expect_keyword("then")?;
        self.skip_newlines();
        let body = self.parse_nonempty_list()?;
        conditions.push((condition, body));

        let mut else_branch = None;
        loop {
            if self.is_keyword("elif") {
                self.advance();
                self.skip_newlines();
                let cond = self.parse_nonempty_list()?;
                self.expect_keyword("then")?;
                self.skip_newlines();
                let body = self.parse_nonempty_list()?;
                conditions.push((cond, body));
            } else if self.is_keyword("else") {
                self.advance();
                self.skip_newlines();
                else_branch = Some(self.parse_nonempty_list()?);
                break;
            } else {
                break;
            }
        }
        self.expect_keyword("fi")?;
        let redirects = self.parse_optional_redirects()?;
        Ok(Command::Compound(CompoundCommand::If {
            conditions,
            else_branch,
            redirects,
        }))
    }

    fn parse_for(&mut self) -> Result<Command, ParseError> {
        let line = self.end_line(self.current.span);
        let outer_recording = self.begin_recording();
        self.advance(); // consume "for"

        if self.at_double_paren() {
            self.finish_recording(outer_recording);
            return self.parse_c_style_for(line);
        }

        let header = self.parse_loop_header();
        let text = self.finish_recording(outer_recording);
        let (var, words) = header?;

        self.skip_newlines();
        self.expect_keyword("do")?;
        self.skip_newlines();
        let body = self.parse_nonempty_list()?;
        self.expect_keyword("done")?;
        let redirects = self.parse_optional_redirects()?;
        Ok(Command::Compound(CompoundCommand::For {
            var,
            words,
            body,
            redirects,
            line,
            text,
        }))
    }

    /// `NAME [in WORD...]` of a `for` or `select`, stopping before the
    /// separator so the header text excludes it; the separator is consumed
    /// afterwards.
    fn parse_loop_header(&mut self) -> Result<(String, Option<Vec<Word>>), ParseError> {
        let var = self.expect_word()?;
        if matches!(var.as_str(), "{" | "}") {
            return Err(ParseError::Unexpected(format!(
                "invalid loop variable {var}"
            )));
        }
        self.skip_newlines();

        let words = if self.is_keyword("in") {
            self.advance();
            let mut ws = Vec::new();
            while let Token::Word(w) = &mut self.current.token {
                ws.push(take_word_parts(w));
                self.advance();
            }
            Some(ws)
        } else {
            None
        };
        let outer = self.recording.take();
        // consume separator
        if self.current.token == Token::Semi || self.current.token == Token::Newline {
            self.advance();
        }
        self.recording = outer;
        Ok((var, words))
    }

    fn parse_c_style_for(&mut self, line: usize) -> Result<Command, ParseError> {
        // The header is read from the source text, so `;;` in `for ((;;))` and
        // operators such as `<=` never pass through the shell lexer.
        let Some(raw) = self.read_double_paren_body()? else {
            return Err(ParseError::Unexpected(
                "expected `))' to close the arithmetic for header".into(),
            ));
        };
        let parts = split_for_header(raw);
        let init = parts.first().cloned().unwrap_or_default();
        let condition = parts.get(1).cloned().unwrap_or_default();
        let update = parts.get(2).cloned().unwrap_or_default();

        // Optional separator (`;` or newline) between )) and `do`.
        if self.current.token == Token::Semi {
            self.advance();
        }
        self.skip_newlines();
        self.expect_keyword("do")?;
        self.skip_newlines();
        let body = self.parse_nonempty_list()?;
        self.expect_keyword("done")?;
        let redirects = self.parse_optional_redirects()?;

        Ok(Command::Compound(CompoundCommand::CStyleFor {
            line,
            init: init.trim().to_string(),
            condition: condition.trim().to_string(),
            update: update.trim().to_string(),
            body,
            redirects,
        }))
    }

    fn parse_conditional_loop(&mut self) -> Result<Command, ParseError> {
        let until = self.is_keyword("until");
        self.advance();
        self.skip_newlines();
        let condition = self.parse_nonempty_list()?;
        self.expect_keyword("do")?;
        self.skip_newlines();
        let body = self.parse_nonempty_list()?;
        self.expect_keyword("done")?;
        let redirects = self.parse_optional_redirects()?;
        Ok(Command::Compound(if until {
            CompoundCommand::Until {
                condition,
                body,
                redirects,
            }
        } else {
            CompoundCommand::While {
                condition,
                body,
                redirects,
            }
        }))
    }

    fn parse_case(&mut self) -> Result<Command, ParseError> {
        let line = self.end_line(self.current.span);
        let outer_recording = self.begin_recording();
        let header = (|| {
            self.advance(); // consume "case"
            let word_str = self.expect_word()?;
            self.skip_newlines();
            self.expect_keyword("in")?;
            Ok(word_str)
        })();
        // Bash prints the header with the space that would separate it from
        // the first clause.
        let text = self.finish_recording(outer_recording) + " ";
        let word = parse_word_parts(&header?);
        self.skip_newlines();

        let mut arms = Vec::new();
        while !self.is_keyword("esac") && self.current.token != Token::Eof {
            // optional (
            if self.current.token == Token::LParen {
                self.advance();
            }
            let mut patterns = Vec::new();
            let p = self.expect_word()?;
            patterns.push(parse_word_parts(&p));
            while let Token::Pipe = &self.current.token {
                self.advance();
                let p = self.expect_word()?;
                patterns.push(parse_word_parts(&p));
            }
            if self.current.token != Token::RParen {
                return Err(ParseError::Unexpected(format!(
                    "expected ')' in case, got {:?}",
                    self.current.token
                )));
            }
            self.advance();
            self.skip_newlines();
            let body = self.parse_command_list()?;
            let terminator = match self.current.token {
                Token::DoubleSemi => {
                    self.advance();
                    CaseTerminator::Break
                }
                Token::SemiAmp => {
                    self.advance();
                    CaseTerminator::FallThrough
                }
                Token::DoubleSemiAmp => {
                    self.advance();
                    CaseTerminator::ContinueMatch
                }
                _ => CaseTerminator::Break, // last arm: directly before esac
            };
            self.skip_newlines();
            arms.push(CaseArm {
                patterns,
                body,
                terminator,
            });
        }
        self.expect_keyword("esac")?;
        let redirects = self.parse_optional_redirects()?;
        Ok(Command::Compound(CompoundCommand::Case {
            word,
            arms,
            redirects,
            line,
            text,
        }))
    }

    /// Heuristic: is the current `select` token followed by `var in ...; do`?
    /// If not, the user means our value-aware projection builtin.
    fn looks_like_select_compound(&self) -> bool {
        // Probe independently. Speculatively advancing the real parser
        // would consume the pending here-doc region in "cat <<END | select k"
        // and expose its contents as commands when we rewind.
        let mut probe = Lexer::new(self.input);
        probe.set_pos(self.current.span.1);
        let Token::Word(name) = next_parser_token(&mut probe).token else {
            return false;
        };
        if !name.starts_with(|c: char| c.is_alphabetic() || c == '_')
            || !name.chars().all(|c| c.is_alphanumeric() || c == '_')
        {
            return false;
        }
        let mut resume = self.heredoc_resume;
        loop {
            match next_parser_token(&mut probe).token {
                Token::Newline => {
                    if let Some(pos) = resume.take() {
                        probe.set_pos(pos);
                    }
                }
                Token::Semi => {}
                Token::Word(keyword) => return keyword == "in" || keyword == "do",
                _ => return false,
            }
        }
    }

    fn parse_select(&mut self) -> Result<Command, ParseError> {
        let line = self.end_line(self.current.span);
        let outer_recording = self.begin_recording();
        self.advance(); // consume "select"
        let header = self.parse_loop_header();
        let text = self.finish_recording(outer_recording);
        let (var, words) = header?;

        self.skip_newlines();
        self.expect_keyword("do")?;
        self.skip_newlines();
        let body = self.parse_nonempty_list()?;
        self.expect_keyword("done")?;
        let redirects = self.parse_optional_redirects()?;
        Ok(Command::Compound(CompoundCommand::Select {
            var,
            words,
            body,
            redirects,
            line,
            text,
        }))
    }

    fn parse_arithmetic_command(&mut self) -> Result<Command, ParseError> {
        let line = self.end_line(self.current.span);
        let Some(expr) = self.read_double_paren_body()? else {
            return self.parse_subshell();
        };
        let redirects = self.parse_optional_redirects()?;
        Ok(Command::Compound(CompoundCommand::Arithmetic {
            line,
            expr: if self.checking {
                String::new()
            } else {
                expr.to_owned()
            },
            redirects,
        }))
    }

    /// Is the current `(` immediately followed by another `(`?
    fn at_double_paren(&self) -> bool {
        self.current.token == Token::LParen
            && self.input.as_bytes().get(self.current.span.1) == Some(&b'(')
    }

    /// With `((` at the current position, take the text up to the matching
    /// `))` verbatim from the source and resume lexing after it. The
    /// shell lexer must never see that text: it would turn `<=`, `>=`, `<<=`
    /// and `>>=` into redirections or a here-doc. `None` (nothing consumed)
    /// means the parentheses close as nested subshells instead.
    fn read_double_paren_body(&mut self) -> Result<Option<&'a str>, ParseError> {
        debug_assert!(self.at_double_paren());
        let start = self.current.span.1 + 1;
        match scan_double_paren(&self.input[start..]) {
            DoubleParenEnd::Arithmetic(len) => {
                let body = &self.input[start..start + len];
                self.peeked = None;
                self.lexer.set_pos(start + len + 2);
                self.advance();
                Ok(Some(body))
            }
            DoubleParenEnd::Subshells => Ok(None),
            DoubleParenEnd::Incomplete => Err(ParseError::Incomplete),
        }
    }

    fn parse_optional_redirects(&mut self) -> Result<Vec<Redirect>, ParseError> {
        let mut redirects = Vec::new();
        while self.is_redirect() {
            redirects.push(self.parse_redirect()?);
        }
        Ok(redirects)
    }

    /// A conditional or function definition may end just before a list
    /// terminator, but a new command needs a separator after the body.
    fn require_command_boundary(&self) -> Result<(), ParseError> {
        match &self.current.token {
            Token::Word(w) if is_list_terminator(w) => Ok(()),
            Token::Word(_) | Token::LParen => Err(ParseError::Unexpected(format!(
                "expected command separator, got {:?}",
                self.current.token
            ))),
            _ => Ok(()),
        }
    }

    fn parse_function_body(&mut self, name: String, line: usize) -> Result<Command, ParseError> {
        self.skip_newlines();
        // Bash treats [[ ... ]] as a compound command. Jsh represents the
        // conditional as a simple command, so give it a group for the
        // function body without consuming a following &&, || or pipeline.
        let conditional = self.is_keyword("[[");
        let body = match self.parse_compound_command()? {
            Command::Compound(body) => body,
            command if conditional => CompoundCommand::BraceGroup {
                body: vec![CompleteCommand {
                    list: AndOrList {
                        first: Pipeline {
                            commands: vec![command],
                            negated: false,
                            timed: None,
                        },
                        rest: Vec::new(),
                    },
                    background: false,
                    disown: false,
                    ends_line: true,
                }],
                redirects: Vec::new(),
            },
            _ => {
                return Err(ParseError::Unexpected(
                    "expected compound command after function name".into(),
                ))
            }
        };
        self.require_command_boundary()?;
        Ok(Command::FunctionDef {
            name,
            line,
            body: Box::new(body),
        })
    }

    fn parse_command(&mut self) -> Result<Command, ParseError> {
        // An unquoted '(' in this position starts a function header.
        // Restoring just the name after consuming a malformed body would
        // silently skip tokens and turn a definition into an invocation.
        if matches!(&self.current.token, Token::Word(name) if !is_reserved_word(name))
            && matches!(self.peek(), Token::LParen)
        {
            let line = self.end_line(self.current.span);
            let name = self.expect_word()?;
            self.advance(); // consume (
            match &self.current.token {
                Token::RParen => self.advance(),
                Token::Eof => return Err(ParseError::Incomplete),
                token => {
                    return Err(ParseError::Unexpected(format!(
                        "expected ')' after function name, got {token:?}"
                    )))
                }
            }
            return self.parse_function_body(name, line);
        }

        // Check for compound commands
        match &self.current.token {
            Token::LParen => self.parse_compound_command(),
            Token::Word(w) if is_compound_keyword(w) => self.parse_compound_command(),
            Token::Word(w) if w == "}" => Err(ParseError::Unexpected("unexpected '}'".into())),
            Token::Word(w) if w == "coproc" => {
                self.advance(); // consume "coproc"
                                // `coproc NAME compound` names the coprocess; a simple command
                                // cannot be named, so its first word is always the command.
                let mut name = None;
                if !self.at_compound_start() {
                    if let Token::Word(word) = &self.current.token {
                        let word = word.clone();
                        let next_is_compound = match self.peek() {
                            Token::LParen => true,
                            Token::Word(next) => is_compound_keyword(next),
                            _ => false,
                        };
                        if next_is_compound && is_fd_variable_name(&word) && !word.contains('[') {
                            name = Some(word);
                            self.advance();
                        }
                    }
                }
                let command = if name.is_some() || self.at_compound_start() {
                    self.parse_compound_command()?
                } else {
                    self.parse_simple_command()?
                };
                Ok(Command::Compound(CompoundCommand::Coproc {
                    name,
                    command: Box::new(command),
                    redirects: Vec::new(),
                }))
            }
            Token::Word(w) if w == "function" => {
                let line = self.end_line(self.current.span);
                self.advance(); // consume "function"
                let name = self.expect_word()?;
                // Only an empty pair belongs to the header. In
                // `function f (cmd)` and `function f ((i++))` the opening
                // parenthesis belongs to the body.
                if self.current.token == Token::LParen && self.peek() == &Token::RParen {
                    self.advance();
                    self.advance();
                }
                self.parse_function_body(name, line)
            }
            _ => self.parse_simple_command(),
        }
    }

    /// True when the current token opens a compound command.
    fn at_compound_start(&self) -> bool {
        match &self.current.token {
            Token::LParen => true,
            Token::Word(w) => is_compound_keyword(w),
            _ => false,
        }
    }

    fn parse_pipeline(&mut self) -> Result<Pipeline, ParseError> {
        // Each unquoted `!` toggles the entire pipeline. Even pairs also
        // cancel the exemption from errexit and ERR, as in Bash.
        let mut negated = false;
        let mut timed = None;
        loop {
            if self.is_keyword("!") {
                self.advance();
                negated = !negated;
            } else if self.is_keyword("time") {
                self.advance();
                timed.get_or_insert(TimeFormat::Shell);
                if self.is_keyword("-p") {
                    self.advance();
                    timed = Some(TimeFormat::Posix);
                }
                if self.is_keyword("--") {
                    self.advance();
                    timed = Some(TimeFormat::Posix);
                }
            } else {
                break;
            }

            // A bare prefix times or negates an empty command. An unescaped
            // newline ends it, unlike a newline after `|` or `&&`.
            if matches!(
                self.current.token,
                Token::Semi | Token::Newline | Token::Eof
            ) {
                return Ok(Pipeline {
                    negated,
                    commands: Vec::new(),
                    timed,
                });
            }
            if !self.is_command_start() {
                return Err(ParseError::Unexpected(format!(
                    "expected command, got {:?}",
                    self.current.token
                )));
            }
        }

        // Most pipelines hold just one command. Avoid reserving the
        // default growth capacity for every statement in a script.
        let mut commands = Vec::with_capacity(usize::from(!self.checking));
        loop {
            let command = self.parse_command()?;
            if !self.checking {
                commands.push(command);
            }
            if !matches!(self.current.token, Token::Pipe | Token::PipeAnd) {
                break;
            }
            self.advance();
            self.skip_newlines();
            if self.is_keyword("!") {
                return Err(ParseError::Unexpected("unexpected '!' after pipe".into()));
            }
        }

        Ok(Pipeline {
            negated,
            commands,
            timed,
        })
    }

    fn parse_and_or(&mut self) -> Result<AndOrList, ParseError> {
        let first = self.parse_pipeline()?;
        let mut rest = Vec::new();

        loop {
            let conn = match &self.current.token {
                Token::And => Connector::And,
                Token::Or => Connector::Or,
                _ => break,
            };
            self.advance();
            self.skip_newlines();
            let pipeline = self.parse_pipeline()?;
            if !self.checking {
                rest.push((conn, pipeline));
            }
        }

        Ok(AndOrList { first, rest })
    }

    fn parse_complete_command(&mut self) -> Result<CompleteCommand, ParseError> {
        let list = self.parse_and_or()?;
        let (background, disown) = match &self.current.token {
            Token::Amp => {
                self.advance();
                (true, false)
            }
            Token::AmpBang => {
                self.advance();
                (true, true)
            }
            _ => (false, false),
        };
        Ok(CompleteCommand {
            list,
            background,
            disown,
            ends_line: false,
        })
    }

    /// A compound command's condition or body. Bash's grammar requires at
    /// least one command there: `while do done` and `{ }` are syntax errors,
    /// not an always-true condition and an empty group. At the end of the
    /// input more lines may still follow, so that case stays incomplete.
    fn parse_nonempty_list(&mut self) -> Result<Vec<CompleteCommand>, ParseError> {
        // Check the grammar before discarding commands in syntax-only mode.
        self.skip_newlines();
        if !self.is_command_start() {
            if self.current.token == Token::Eof || self.lexer.has_incomplete_construct() {
                return Err(ParseError::Incomplete);
            }
            return Err(ParseError::Unexpected(format!(
                "unexpected token {:?}",
                self.current.token
            )));
        }
        self.parse_command_list()
    }

    fn parse_command_list(&mut self) -> Result<Vec<CompleteCommand>, ParseError> {
        let mut commands = Vec::new();
        self.skip_newlines();

        while self.is_command_start() {
            let mut command = self.parse_complete_command()?;
            // A semicolon may precede line breaks. After a newline it
            // would start an empty command, even after a bare `!` or `time`.
            if self.current.token == Token::Semi {
                self.advance();
            }
            command.ends_line = matches!(self.current.token, Token::Newline | Token::Eof);
            self.skip_newlines();
            if !self.checking {
                commands.push(command);
            }
        }

        Ok(commands)
    }

    /// Follow the same grammar and EOF diagnostics as execution. Consume
    /// the parser so a discarded command list can never be used to execute.
    pub(crate) fn check_program(mut self) -> Result<(), ParseError> {
        self.checking = true;
        self.parse_program().map(drop)
    }

    pub fn parse_program(&mut self) -> Result<Vec<CompleteCommand>, ParseError> {
        let parsed = self.parse_command_list();
        if self.lexer.nesting_limit_exceeded() {
            return Err(ParseError::Unexpected(
                "maximum substitution nesting exceeded".into(),
            ));
        }
        // A strict lexer preserves word tokens for downstream parsing, but records
        // any construct that reached EOF without its delimiter. Check that state
        // even when the recursive-descent parser produced another error first.
        if self.lexer.has_incomplete_construct() {
            return Err(ParseError::Incomplete);
        }
        let cmds = parsed?;
        if self.current.token != Token::Eof {
            return Err(ParseError::Unexpected(format!(
                "unexpected token {:?}",
                self.current.token
            )));
        }
        Ok(cmds)
    }
}

/// Check if input is syntactically incomplete (for multiline editing).
pub fn is_incomplete(input: &str) -> bool {
    // Use the real parser/lexer state so comment and here-doc text is not
    // mistaken for active shell syntax.
    matches!(
        Parser::new(input).check_program(),
        Err(ParseError::Incomplete)
    )
}

pub fn parse(input: &str) -> Result<Vec<CompleteCommand>, ParseError> {
    if input.len() > super::cache::MAX_CACHED_INPUT_BYTES {
        return Parser::new(input).parse_program();
    }
    parse_shared(input).map(std::sync::Arc::unwrap_or_clone)
}

/// Parse for execution. No cache borrow survives a parse or a nested command.
pub(crate) fn parse_shared(input: &str) -> Result<super::cache::SharedProgram, ParseError> {
    use super::cache::{cache_get_shared, cache_insert_shared, MAX_CACHED_INPUT_BYTES};
    use std::sync::Arc;

    let cacheable = input.len() <= MAX_CACHED_INPUT_BYTES;
    if cacheable {
        if let Some(cached) = cache_get_shared(input) {
            return Ok(cached);
        }
    }
    let program = Arc::new(Parser::new(input).parse_program()?);
    if cacheable {
        cache_insert_shared(input.to_owned(), Arc::clone(&program));
    }
    Ok(program)
}

// --- Helper functions ---

/// Remove shell quoting from a here-doc delimiter without evaluating it.
/// A quoted fragment anywhere in the word suppresses expansion of the
/// body. Quotes inside a literal `$(...)` or `${...}` stay in that spelling.
pub(super) fn here_doc_delimiter(raw: &str) -> (String, bool) {
    let mut chars = raw.chars();
    let mut out = String::with_capacity(raw.len());
    let mut quoted = false;
    let mut double = false;
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                quoted = true;
                if let Some(next) = chars.next() {
                    if double && !matches!(next, '$' | '`' | '"' | '\\' | '\n') {
                        out.push('\\');
                    }
                    if next != '\n' {
                        out.push(next);
                    }
                }
            }
            '"' => {
                quoted = true;
                double = !double;
            }
            '\'' if !double => {
                quoted = true;
                out.extend(chars.by_ref().take_while(|&ch| ch != '\''));
            }
            '$' if !double && chars.peek_char() == Some('\'') => {
                quoted = true;
                chars.next();
                let mut body = String::new();
                if copy_single_quote_body(&mut chars, &mut body, true).is_some() {
                    body.pop();
                }
                out.push_str(&decode_ansi_c(&body));
            }
            '$' if !double && chars.peek_char() == Some('"') => {
                // The following double quote starts a quoted fragment.
            }
            '$' if chars.peek_char() == Some('(') => {
                chars.next();
                out.push_str("$(");
                if read_parenthesized_substitution(&mut chars, &mut out) {
                    out.push(')');
                }
            }
            '$' if matches!(chars.peek_char(), Some('{' | '[')) => {
                let open = chars.next().expect("peeked");
                let close = if open == '{' { '}' } else { ']' };
                out.push('$');
                out.push(open);
                if read_expansion_body(&mut chars, &mut out, close) {
                    out.push(close);
                }
            }
            '`' => {
                copy_backtick_substitution(&mut chars, &mut out);
            }
            _ => out.push(c),
        }
    }
    (out, quoted)
}

/// Read through the terminating delimiter, returning the logical body and
/// the number of source bytes consumed. Unquoted bodies fold escaped
/// newlines *before* checking for the delimiter or stripping leading tabs.
fn here_doc_body(
    input: &str,
    delimiter: &str,
    strip_tabs: bool,
    expand: bool,
) -> Option<(String, usize)> {
    let mut body = String::new();
    let mut consumed = 0;
    let mut joined = String::new();
    for segment in input.split_inclusive('\n') {
        consumed += segment.len();
        let line = segment.strip_suffix('\n').unwrap_or(segment);
        if expand
            && segment.ends_with('\n')
            && line.bytes().rev().take_while(|&b| b == b'\\').count() % 2 == 1
        {
            joined.push_str(&line[..line.len() - 1]);
            continue;
        }
        let line = if joined.is_empty() {
            line
        } else {
            joined.push_str(line);
            joined.as_str()
        };
        let stripped = if strip_tabs {
            line.trim_start_matches('\t')
        } else {
            line
        };
        // A quoted delimiter may itself start with a tab.
        if stripped == delimiter || (strip_tabs && line == delimiter) {
            return Some((body, consumed));
        }
        body.push_str(stripped);
        body.push('\n');
        joined.clear();
    }
    None
}

/// A `case` pattern may have a closing parenthesis without an opening one,
/// and a here-document may contain arbitrary text. For substitutions with
/// either construct, follow shell tokens to find the outer closing paren.
/// Nested substitutions are words here, so no inner program is expanded.
pub(super) fn substitution_end(lexer: &mut Lexer<'_>) -> Option<usize> {
    let mut pending: Vec<(String, bool)> = Vec::new();
    let mut groups = 0usize;
    let mut cases = 0usize;
    let mut pattern = false;
    let mut command_start = true;
    loop {
        let token = next_parser_token(lexer);
        command_start = match token.token {
            Token::Eof => return None,
            Token::Newline => {
                for (raw, strip_tabs) in pending.drain(..) {
                    let (delimiter, quoted) = here_doc_delimiter(&raw);
                    let (_, length) =
                        here_doc_body(lexer.remaining_input(), &delimiter, strip_tabs, !quoted)?;
                    lexer.set_pos(lexer.pos() + length);
                }
                true
            }
            Token::HereDoc
            | Token::HereDocStrip
            | Token::RedirectFd(_, RedirectOp::HereDoc | RedirectOp::HereDocStrip) => {
                let strip_tabs = matches!(
                    token.token,
                    Token::HereDocStrip | Token::RedirectFd(_, RedirectOp::HereDocStrip)
                );
                let Token::Word(delimiter) = next_parser_token(lexer).token else {
                    return None;
                };
                pending.push((delimiter, strip_tabs));
                false
            }
            Token::Word(word) if !pattern && command_start && word == "case" => {
                // Skip the subject (which itself can be called 'case' or
                // 'esac') and the `in` keyword before parsing patterns.
                if !matches!(next_parser_token(lexer).token, Token::Word(_)) {
                    return None;
                }
                loop {
                    match next_parser_token(lexer).token {
                        Token::Newline => continue,
                        Token::Word(keyword) if keyword == "in" => break,
                        _ => return None,
                    }
                }
                cases += 1;
                pattern = true;
                true
            }
            Token::Word(word) if command_start && cases > 0 && word == "esac" => {
                cases -= 1;
                pattern = false;
                false
            }
            Token::DoubleSemi | Token::SemiAmp | Token::DoubleSemiAmp if cases > 0 => {
                pattern = true;
                true
            }
            Token::LParen if pattern => false,
            Token::RParen if pattern => {
                pattern = false;
                true
            }
            Token::LParen => {
                // Keep bit shifts in `((...))` out of the here-doc queue.
                if let Some(expr) = lexer.remaining_input().strip_prefix('(') {
                    if let DoubleParenEnd::Arithmetic(length) = scan_double_paren(expr) {
                        lexer.set_pos(lexer.pos() + 1 + length + 2);
                        command_start = false;
                        continue;
                    }
                }
                groups += 1;
                true
            }
            Token::RParen if groups == 0 => return pending.is_empty().then_some(lexer.pos()),
            Token::RParen => {
                groups -= 1;
                // A function header `name()` can be followed by a group.
                true
            }
            Token::Word(word) if command_start && word == "function" => {
                if !matches!(next_parser_token(lexer).token, Token::Word(_)) {
                    return None;
                }
                true
            }
            Token::Semi
            | Token::Amp
            | Token::AmpBang
            | Token::And
            | Token::Or
            | Token::Pipe
            | Token::PipeAnd => !pattern,
            Token::Word(word) => {
                command_start
                    && matches!(
                        word.as_str(),
                        "{" | "!"
                            | "if"
                            | "then"
                            | "else"
                            | "elif"
                            | "while"
                            | "until"
                            | "do"
                            | "time"
                    )
            }
            _ => false,
        };
    }
}

fn token_is_redirect(token: &Token) -> bool {
    matches!(
        token,
        Token::RedirectOut
            | Token::RedirectClobber
            | Token::RedirectAppend
            | Token::RedirectIn
            | Token::HereDoc
            | Token::HereDocStrip
            | Token::HereString
            | Token::DupFd
            | Token::RedirectAllOut
            | Token::RedirectAllAppend
            | Token::RedirectFd(_, _)
    )
}

/// The `name` of a `{name}>file` redirection: an identifier, optionally
/// with one array subscript (`{COPROC[1]}>&-`).
fn is_fd_variable_name(name: &str) -> bool {
    let (base, subscript) = match name.find('[') {
        Some(open) => match name[open + 1..].strip_suffix(']') {
            Some(subscript) if !subscript.is_empty() => (&name[..open], Some(subscript)),
            _ => return false,
        },
        None => (name, None),
    };
    let mut chars = base.chars();
    chars
        .next()
        .is_some_and(|c| c == '_' || c.is_ascii_alphabetic())
        && chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
        && subscript.is_none_or(|s| !s.contains(['[', ']']))
}

fn is_reserved_word(w: &str) -> bool {
    matches!(
        w,
        "if" | "then"
            | "else"
            | "elif"
            | "fi"
            | "for"
            | "in"
            | "do"
            | "done"
            | "while"
            | "until"
            | "case"
            | "esac"
            | "function"
            | "coproc"
            | "!"
            | "{"
            | "}"
            // `[[ ( a ) ]]` is a conditional, not a function named `[[`.
            | "[["
    )
}

fn is_compound_keyword(w: &str) -> bool {
    matches!(
        w,
        "{" | "if" | "for" | "while" | "until" | "case" | "select"
    )
}

/// Keywords that terminate a command list (not valid as the start of a new command).
fn is_list_terminator(w: &str) -> bool {
    matches!(
        w,
        "then" | "else" | "elif" | "fi" | "do" | "done" | "esac" | "}" | ")"
    )
}

fn is_assignment(w: &str) -> bool {
    split_assignment_word(w).is_some()
}

/// Split an assignment word at its operator: the first `=` or `+=` after the
/// name and its optional `[subscript]`, as `(lhs, append, value)`.
///
/// The operator has to be found from the left, past the name. Searching the
/// whole word for `+=` misread `x=a+=b` (whose value is `a+=b`) and every
/// compound assignment with a `[k]+=v` element.
pub fn split_assignment_word(w: &str) -> Option<(&str, bool, &str)> {
    split_assignment(w, matching_subscript_end)
}

/// Split a declaration operand after word expansion. Its quotes and escapes
/// are argument data and cannot affect where the subscript ends.
pub(crate) fn split_expanded_assignment_word(w: &str) -> Option<(&str, bool, &str)> {
    split_assignment(w, matching_expanded_subscript_end)
}

fn split_assignment(
    w: &str,
    subscript_end: impl FnOnce(&str) -> Option<usize>,
) -> Option<(&str, bool, &str)> {
    let bytes = w.as_bytes();
    let mut i = 0;
    while i < bytes.len() && (bytes[i] == b'_' || bytes[i].is_ascii_alphanumeric()) {
        i += 1;
    }
    if i == 0 || bytes[0].is_ascii_digit() {
        return None;
    }
    if bytes.get(i) == Some(&b'[') {
        i += subscript_end(&w[i..])? + 1;
    }
    match (bytes.get(i), bytes.get(i + 1)) {
        (Some(b'='), _) => Some((&w[..i], false, &w[i + 1..])),
        (Some(b'+'), Some(b'=')) => Some((&w[..i], true, &w[i + 2..])),
        _ => None,
    }
}

/// The parts of a compound assignment written as one word, `name=(...)` or
/// `name+=(...)`.
#[derive(Debug, Clone, PartialEq)]
pub struct CompoundAssignmentText<'a> {
    pub name: &'a str,
    pub append: bool,
    /// The element words, parsed but not yet expanded.
    pub elements: Vec<Word>,
}

/// Parse `name=(a "b c" [k]=v)` (or `name+=(...)`) into its name and element
/// words; `None` when the word is not a compound assignment to a plain name.
pub fn split_compound_assignment(text: &str) -> Option<CompoundAssignmentText<'_>> {
    let (lhs, append, value) = split_assignment_word(text)?;
    if !lhs.bytes().all(|b| b == b'_' || b.is_ascii_alphanumeric()) {
        return None;
    }
    let inner = value.strip_prefix('(')?.strip_suffix(')')?;
    Some(CompoundAssignmentText {
        name: lhs,
        append,
        elements: split_array_elements(inner)?
            .iter()
            .map(|element| parse_array_element(element))
            .collect(),
    })
}

fn parse_array_element(element: &str) -> Word {
    if let Some(close) = matching_subscript_end(element) {
        let suffix = &element[close + 1..];
        if suffix.starts_with('=') || suffix.starts_with("+=") {
            // Preserve the raw key for expansion as one subscript. The usual
            // glob parser stops at the first `]`, including a quoted one.
            let mut word = parse_word_parts(suffix);
            word.insert(0, WordPart::Glob(element[..=close].to_string()));
            return word;
        }
    }
    parse_word_parts(element)
}

/// Is this the command word of a declaration builtin, whose arguments bash
/// parses as assignments (`local -a xs=(1 2)` declares an array)?
fn is_declaration_command(words: &[Word]) -> bool {
    matches!(
        words.first().map(Vec::as_slice),
        Some([WordPart::Literal(name)])
            if matches!(name.as_str(), "declare" | "typeset" | "local" | "export" | "readonly")
    )
}

fn parse_assignment(w: &str, parser: &mut Parser) -> Result<Assignment, ParseError> {
    // is_assignment() accepted the word, so it has an operator.
    let (before_eq, append, value_str) =
        split_assignment_word(w).ok_or_else(|| ParseError::Unexpected(w.to_string()))?;

    // Extract name and optional index from lhs
    let (name, index) = if let Some(bracket) = before_eq.find('[') {
        let idx = &before_eq[bracket + 1..before_eq.len() - 1]; // strip [ ]
        (&before_eq[..bracket], Some(idx.to_string()))
    } else {
        (before_eq, None)
    };

    // Check for array literal: name=(a b c)
    if value_str == "(" || (value_str.starts_with('(') && !value_str.ends_with(')')) {
        // Collect words until )
        let mut array_words = Vec::new();
        // If value_str is just "(", we need to read from parser
        let inner = if value_str == "(" {
            String::new()
        } else {
            value_str[1..].to_string()
        };

        // Parse any words already in the token
        if !inner.is_empty() {
            for part in split_array_elements(&inner).ok_or(ParseError::Incomplete)? {
                array_words.push(parse_array_element(&part));
            }
        }

        parser.advance(); // consume the assignment token

        // Read more words until )
        loop {
            match &parser.current.token {
                Token::RParen => {
                    parser.advance();
                    break;
                }
                Token::Word(w) => {
                    let w = w.clone();
                    // Check if word ends with )
                    if w.ends_with(')') {
                        let inner = &w[..w.len() - 1];
                        if !inner.is_empty() {
                            array_words.push(parse_array_element(inner));
                        }
                        parser.advance();
                        break;
                    }
                    array_words.push(parse_array_element(&w));
                    parser.advance();
                }
                Token::Eof => return Err(ParseError::Incomplete),
                _ => {
                    parser.advance();
                    break;
                }
            }
        }

        return Ok(Assignment {
            name: name.to_string(),
            value: vec![WordPart::Literal(String::new())],
            index: None,
            append,
            array_value: Some(array_words),
        });
    }

    // Check for complete array literal: name=(a b c) all in one token
    if value_str.starts_with('(') && value_str.ends_with(')') {
        let inner = &value_str[1..value_str.len() - 1];
        let array_words: Vec<Word> = split_array_elements(inner)
            .ok_or(ParseError::Incomplete)?
            .iter()
            .map(|s| parse_array_element(s))
            .collect();
        parser.advance();
        return Ok(Assignment {
            name: name.to_string(),
            value: vec![WordPart::Literal(String::new())],
            index: None,
            append,
            array_value: Some(array_words),
        });
    }

    parser.advance();
    Ok(Assignment {
        name: name.to_string(),
        value: parse_word_parts(value_str),
        index,
        append,
        array_value: None,
    })
}

/// Brace groups nested deeper than this are left as literal text. Expanding
/// nested alternatives recurses once per level, and a group that does not
/// expand is rescanned from its inner `{`; the bound keeps a hostile word from
/// exhausting the stack or taking quadratic time. Real words nest a few levels.
const MAX_BRACE_NESTING: usize = 64;

/// The text of a `{...}` word segment, up to its matching `}`.
struct BraceBody {
    /// Text between the braces.
    content: String,
    /// The deepest nesting of brace groups, counting this one as 1.
    max_depth: usize,
    /// Byte offsets in `content` of the commas that separate alternatives:
    /// those outside quotes, escapes, `${...}`, `$(...)` and nested braces.
    commas: Vec<usize>,
    /// Whether `content` has a `:` at that same level. Brace alternatives
    /// never need one there, but a JSON object such as `{"name":"bob"}` does,
    /// and jsh keeps those words intact for its structured commands.
    top_level_colon: bool,
}

/// Scan a brace body the way bash's `brace_gobbler` does, starting just after
/// the `{`. Returns `None` when nothing closes it.
fn scan_brace_body(mut chars: std::str::Chars<'_>) -> Option<BraceBody> {
    let mut body = BraceBody {
        content: String::new(),
        max_depth: 1,
        commas: Vec::new(),
        top_level_colon: false,
    };
    let mut depth = 1usize;
    while let Some(c) = chars.next() {
        let content = &mut body.content;
        match c {
            '\\' => {
                content.push(c);
                content.push(chars.next()?);
            }
            '\'' | '`' => {
                content.push(c);
                loop {
                    let c2 = chars.next()?;
                    content.push(c2);
                    if c2 == c {
                        break;
                    }
                }
            }
            '"' => {
                content.push(c);
                loop {
                    let c2 = chars.next()?;
                    content.push(c2);
                    if c2 == '\\' {
                        content.push(chars.next()?);
                    } else if c2 == '"' {
                        break;
                    }
                }
            }
            '$' if matches!(chars.peek_char(), Some('{' | '(' | '[')) => {
                // `${x:-a,b}` and `$(echo a,b)` are single alternatives.
                let open = chars.next()?;
                let close = match open {
                    '{' => '}',
                    '[' => ']',
                    _ => ')',
                };
                content.push(c);
                content.push(open);
                let mut nesting = 1usize;
                while nesting > 0 {
                    let c2 = chars.next()?;
                    content.push(c2);
                    if c2 == open {
                        nesting += 1;
                    } else if c2 == close {
                        nesting -= 1;
                    }
                }
            }
            '{' => {
                depth += 1;
                body.max_depth = body.max_depth.max(depth);
                content.push(c);
            }
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(body);
                }
                content.push(c);
            }
            ',' if depth == 1 => {
                body.commas.push(content.len());
                content.push(c);
            }
            ':' if depth == 1 => {
                body.top_level_colon = true;
                content.push(c);
            }
            _ => content.push(c),
        }
    }
    None
}

/// The alternatives of a comma brace expansion, each parsed as a word of its
/// own so it keeps its quoting and can nest further braces: `{a,'b,c'}`,
/// `x{a,b{1,2},c}y`, `a{,b}`.
fn brace_alternatives(brace: &BraceBody) -> Vec<Word> {
    // An empty alternative has no parts at all, so a word left with nothing
    // else disappears like any empty unquoted word (`{,}` is no words, as in
    // bash) while `a{,b}` still yields `a`.
    let alternative = |text: &str| {
        if text.is_empty() {
            Vec::new()
        } else {
            parse_word_parts(text)
        }
    };
    let mut alternatives = Vec::with_capacity(brace.commas.len() + 1);
    let mut start = 0;
    for &comma in &brace.commas {
        alternatives.push(alternative(&brace.content[start..comma]));
        start = comma + 1;
    }
    alternatives.push(alternative(&brace.content[start..]));
    alternatives
}

/// Detect `{|p1 p2 ...| body}` and split into (params, body_src).
/// Returns None if `raw` is not a closure literal.
fn try_parse_closure(raw: &str) -> Option<WordPart> {
    let bytes = raw.as_bytes();
    if bytes.len() < 4 || !raw.starts_with("{|") || !raw.ends_with('}') {
        return None;
    }
    let inner = &raw[2..raw.len() - 1]; // strip {| and }
                                        // Find the closing `|` for the params section. It's the first `|` at depth 0
                                        // (we already consumed the opening one), respecting nested quotes/braces.
    let mut depth: i32 = 0;
    let mut in_single = false;
    let mut in_double = false;
    let mut split: Option<usize> = None;
    let mut prev_escape = false;
    for (i, c) in inner.char_indices() {
        if prev_escape {
            prev_escape = false;
            continue;
        }
        if c == '\\' {
            prev_escape = true;
            continue;
        }
        if !in_double && c == '\'' {
            in_single = !in_single;
            continue;
        }
        if !in_single && c == '"' {
            in_double = !in_double;
            continue;
        }
        if in_single || in_double {
            continue;
        }
        match c {
            '{' => depth += 1,
            '}' => depth -= 1,
            '|' if depth == 0 => {
                split = Some(i);
                break;
            }
            _ => {}
        }
    }
    let split = split?;
    let params_str = &inner[..split];
    let body_src = inner[split + 1..].trim().to_string();
    let params: Vec<String> = params_str
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .map(|s| s.trim_start_matches('$').to_string())
        .collect();
    Some(WordPart::Closure { params, body_src })
}

/// Copy a backtick substitution through its first unescaped closing backtick.
/// Its escapes and quotes are source text for the later word-part stage.
fn copy_backtick_substitution(chars: &mut std::str::Chars<'_>, body: &mut String) -> bool {
    body.push('`');
    while let Some(c) = chars.next() {
        body.push(c);
        match c {
            '`' => return true,
            '\\' => {
                if let Some(next) = chars.next() {
                    body.push(next);
                }
            }
            _ => {}
        }
    }
    false
}

/// Remove the outer layer of escaping in a backquoted command. Other
/// backslashes belong to the program being captured (e.g. printf 'a\n').
fn read_backtick_command(chars: &mut std::str::Chars<'_>, double_quoted: bool) -> (String, bool) {
    let mut cmd = String::new();
    while let Some(c) = chars.next() {
        match c {
            '`' => return (cmd, true),
            '\\' => match chars.next() {
                Some('\n') => {}
                Some(next @ ('$' | '`' | '\\')) => cmd.push(next),
                Some('"') if double_quoted => cmd.push('"'),
                Some(next) => {
                    cmd.push('\\');
                    cmd.push(next);
                }
                None => break,
            },
            _ => cmd.push(c),
        }
    }
    (cmd, false)
}

/// Read `$((...))` after its two opening parentheses. Ordinary nested
/// parentheses each have their own depth; only `))` at depth zero closes the
/// substitution. Pair-counting loses inner parentheses or includes the outer
/// terminator in the expression when arithmetic is nested or quoted.
fn read_arithmetic_sub(chars: &mut std::str::Chars<'_>) -> String {
    let mut expression = String::new();
    read_arithmetic_body(chars, &mut expression);
    expression
}

fn read_arithmetic_body(chars: &mut std::str::Chars<'_>, expression: &mut String) -> bool {
    let mut depth = 0usize;
    while let Some(ch) = chars.next() {
        match ch {
            '(' => depth += 1,
            ')' if depth == 0 && chars.peek_char() == Some(')') => {
                chars.next();
                return true;
            }
            ')' => depth = depth.saturating_sub(1),
            _ => {}
        }
        expression.push(ch);
    }
    false
}

fn read_command_sub(chars: &mut std::str::Chars<'_>) -> String {
    let mut cmd = String::new();
    read_parenthesized_substitution(chars, &mut cmd);
    cmd
}

/// Use the same scanner for lexer tokens, arithmetic, array elements and
/// quoted words. The lexer consumes the closing parenthesis too.
fn read_parenthesized_substitution(chars: &mut std::str::Chars<'_>, cmd: &mut String) -> bool {
    let mut lexer = Lexer::new(chars.as_str());
    let closed = lexer.read_command_substitution(cmd);
    *chars = lexer.remaining_input().chars();
    if closed {
        cmd.pop();
    }
    closed
}

fn read_parameter_expansion(chars: &mut std::str::Chars<'_>) -> WordPart {
    let mut inner = String::new();
    read_parameter_expansion_body(chars, &mut inner);
    parameter_part(inner)
}

fn parameter_part(inner: String) -> WordPart {
    if inner == "*" {
        WordPart::BracedStar
    } else {
        WordPart::Variable(inner)
    }
}

fn read_parameter_expansion_body(chars: &mut std::str::Chars<'_>, inner: &mut String) -> bool {
    read_expansion_body(chars, inner, '}')
}

fn read_bracket_arithmetic(chars: &mut std::str::Chars<'_>) -> WordPart {
    chars.next(); // [
    let mut expression = String::new();
    read_expansion_body(chars, &mut expression, ']');
    WordPart::Arithmetic(expression)
}

/// The lexer has already checked the closing delimiter. Keep quotes,
/// nested substitutions and subscripts intact for the arithmetic parser.
fn read_expansion_body(chars: &mut std::str::Chars<'_>, inner: &mut String, close: char) -> bool {
    let mut depth = 1;
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                inner.push(c);
                if let Some(next) = chars.next() {
                    inner.push(next);
                }
            }
            '\'' | '$' if c == '\'' || chars.peek_char() == Some('\'') => {
                let ansi_c = c == '$';
                inner.push(c);
                if ansi_c {
                    inner.push(chars.next().expect("peeked"));
                }
                if copy_single_quote_body(chars, inner, ansi_c).is_none() {
                    return false;
                }
            }
            '"' => {
                inner.push(c);
                if !read_double_quote_body(chars, inner) {
                    return false;
                }
                inner.push(c);
            }
            '`' => {
                if !copy_backtick_substitution(chars, inner) {
                    return false;
                }
            }
            // Only `${` opens a nested expansion. A bare `{` is an ordinary
            // pattern character, and counting it as an opener stole the closing
            // brace of expansions such as `${opt%%[<{().[]*}`, leaving the
            // pattern with a trailing `}` that matched nothing.
            '$' if chars.peek_char() == Some('{') => {
                inner.push(c);
                inner.push(chars.next().unwrap());
                if close == '}' {
                    depth += 1;
                } else {
                    if !read_parameter_expansion_body(chars, inner) {
                        return false;
                    }
                    inner.push('}');
                }
            }
            '[' if close == ']' => {
                depth += 1;
                inner.push(c);
            }
            '$' if chars.peek_char() == Some('(') => {
                inner.push(c);
                inner.push(chars.next().unwrap());
                if !read_parenthesized_substitution(chars, inner) {
                    return false;
                }
                inner.push(')');
            }
            c if c == close => {
                depth -= 1;
                if depth == 0 {
                    return true;
                }
                inner.push(c);
            }
            _ => inner.push(c),
        }
    }

    false
}

fn read_double_quoted(chars: &mut std::str::Chars<'_>) -> String {
    let mut inner = String::new();
    read_double_quote_body(chars, &mut inner);
    inner
}

fn read_double_quote_body(chars: &mut std::str::Chars<'_>, inner: &mut String) -> bool {
    while let Some(c) = chars.next() {
        match c {
            '"' => return true,
            '\\' => {
                inner.push('\\');
                if let Some(next) = chars.next() {
                    inner.push(next);
                }
            }
            '$' if chars.peek_char() == Some('(') => {
                inner.push('$');
                inner.push(chars.next().unwrap());
                if !read_parenthesized_substitution(chars, inner) {
                    return false;
                }
                inner.push(')');
            }
            '$' if chars.peek_char() == Some('[') => {
                inner.push(c);
                inner.push(chars.next().expect("peeked"));
                if !read_expansion_body(chars, inner, ']') {
                    return false;
                }
                inner.push(']');
            }
            '$' if chars.peek_char() == Some('{') => {
                inner.push('$');
                inner.push(chars.next().unwrap());
                if !read_parameter_expansion_body(chars, inner) {
                    return false;
                }
                inner.push('}');
            }
            '`' => {
                if !copy_backtick_substitution(chars, inner) {
                    return false;
                }
            }
            _ => inner.push(c),
        }
    }

    false
}

/// After a `$name`, try to consume a chain of `.field` / `[N]` segments
/// (nushell-style path access). Returns the empty vec if nothing matches.
/// Only consumes characters that look like a path: `.` must be followed by
/// an alphanumeric or `_`; `[` must contain digits (optionally `-`) and `]`.
/// Otherwise we leave the chars alone so bash-style `$name.txt` keeps working.
fn try_read_path(chars: &mut std::str::Chars<'_>) -> Vec<PathSeg> {
    let mut path = Vec::new();
    loop {
        match chars.peek_char() {
            Some('.') => {
                let mut probe = chars.clone();
                probe.next();
                let ok = matches!(probe.peek_char(), Some(c) if c.is_alphanumeric() || c == '_');
                if !ok {
                    break;
                }
                chars.next();
                let mut field = String::new();
                while let Some(c) = chars.peek_char() {
                    if c.is_alphanumeric() || c == '_' {
                        field.push(c);
                        chars.next();
                    } else {
                        break;
                    }
                }
                if !field.is_empty() && field.chars().all(|c| c.is_ascii_digit()) {
                    if let Ok(n) = field.parse::<i64>() {
                        path.push(PathSeg::Index(n));
                        continue;
                    }
                }
                path.push(PathSeg::Field(field));
            }
            Some('[') => {
                let mut probe = chars.clone();
                probe.next();
                let neg = probe.peek_char() == Some('-');
                if neg {
                    probe.next();
                }
                let mut idx = String::new();
                let mut closed = false;
                while let Some(c) = probe.peek_char() {
                    if c == ']' {
                        closed = true;
                        break;
                    }
                    if c.is_ascii_digit() {
                        idx.push(c);
                        probe.next();
                    } else {
                        break;
                    }
                }
                if !closed || idx.is_empty() {
                    break;
                }
                chars.next();
                if neg {
                    chars.next();
                }
                for _ in 0..idx.len() {
                    chars.next();
                }
                chars.next();
                let n: i64 = idx.parse().unwrap_or(0);
                path.push(PathSeg::Index(if neg { -n } else { n }));
            }
            _ => break,
        }
    }
    path
}

/// Read body of a `$"...($expr)..."` interpolated string. Caller has already
/// consumed the opening `$"`. Stops at the closing `"`.
fn read_interpolated(chars: &mut std::str::Chars<'_>) -> Vec<InterpPart> {
    let mut parts = Vec::new();
    let mut lit = String::new();
    while let Some(c) = chars.peek_char() {
        match c {
            '"' => {
                chars.next();
                break;
            }
            '\\' => {
                chars.next();
                match chars.next() {
                    Some(c2 @ ('\\' | '"' | '(' | '$')) => lit.push(c2),
                    Some('n') => lit.push('\n'),
                    Some('t') => lit.push('\t'),
                    Some('r') => lit.push('\r'),
                    Some(other) => {
                        lit.push('\\');
                        lit.push(other);
                    }
                    None => lit.push('\\'),
                }
            }
            '(' => {
                if !lit.is_empty() {
                    parts.push(InterpPart::Lit(std::mem::take(&mut lit)));
                }
                chars.next();
                let mut body = String::new();
                let mut depth = 1;
                while let Some(c2) = chars.peek_char() {
                    chars.next();
                    if c2 == '(' {
                        depth += 1;
                        body.push(c2);
                        continue;
                    }
                    if c2 == ')' {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                        body.push(c2);
                        continue;
                    }
                    body.push(c2);
                }
                parts.push(InterpPart::Expr(parse_word_parts(&body)));
            }
            _ => {
                lit.push(c);
                chars.next();
            }
        }
    }
    if !lit.is_empty() {
        parts.push(InterpPart::Lit(lit));
    }
    parts
}

/// Most command names, paths and flags are already a single literal.
pub(crate) fn is_plain_word(raw: &str) -> bool {
    raw.bytes().all(|byte| {
        byte.is_ascii_alphanumeric()
            || matches!(byte, b'_' | b'-' | b'.' | b'/' | b':' | b'=' | b'+')
    })
}

fn take_word_parts(raw: &mut String) -> Word {
    if is_plain_word(raw) {
        vec![WordPart::Literal(std::mem::take(raw))]
    } else {
        parse_word_parts(raw)
    }
}

pub fn parse_word_parts(raw: &str) -> Word {
    parse_word_parts_with_escapes(raw, false)
}

/// Parse a parameter operand whose unquoted text may undergo IFS splitting.
/// Escaped characters must stay distinguishable from that literal text.
pub(crate) fn parse_parameter_operand(raw: &str) -> Word {
    parse_word_parts_with_escapes(raw, true)
}

fn parse_word_parts_with_escapes(raw: &str, preserve_escapes: bool) -> Word {
    // Closure literal `{|p1 p2| body}` — lexer hands us the entire thing as one
    // word. Decompose into params + body_src.
    if let Some(closure) = try_parse_closure(raw) {
        return vec![closure];
    }
    let mut parts = Vec::new();
    let mut chars = raw.chars();
    let mut literal = String::new();

    while let Some(c) = chars.peek_char() {
        match c {
            '\'' => {
                if !literal.is_empty() {
                    parts.push(WordPart::Literal(std::mem::take(&mut literal)));
                }
                chars.next();
                let mut s = String::new();
                while let Some(c2) = chars.peek_char() {
                    if c2 == '\'' {
                        chars.next();
                        break;
                    }
                    s.push(c2);
                    chars.next();
                }
                parts.push(WordPart::SingleQuoted(s));
            }
            '"' => {
                if !literal.is_empty() {
                    parts.push(WordPart::Literal(std::mem::take(&mut literal)));
                }
                chars.next();
                let inner = read_double_quoted(&mut chars);
                parts.push(WordPart::DoubleQuoted(parse_word_parts_inner(&inner)));
            }
            '$' => {
                if !literal.is_empty() {
                    parts.push(WordPart::Literal(std::mem::take(&mut literal)));
                }
                chars.next();
                match chars.peek_char() {
                    Some('\'') => {
                        // ANSI-C quoting $'...' -- decode escapes, no further expansion.
                        chars.next();
                        let mut raw = String::new();
                        while let Some(c2) = chars.peek_char() {
                            if c2 == '\\' {
                                raw.push('\\');
                                chars.next();
                                if let Some(c3) = chars.peek_char() {
                                    raw.push(c3);
                                    chars.next();
                                }
                                continue;
                            }
                            if c2 == '\'' {
                                chars.next();
                                break;
                            }
                            raw.push(c2);
                            chars.next();
                        }
                        parts.push(WordPart::SingleQuoted(decode_ansi_c(&raw)));
                    }
                    Some('[') => parts.push(read_bracket_arithmetic(&mut chars)),
                    Some('(') => {
                        chars.next();
                        if chars.peek_char() == Some('(') {
                            // Arithmetic $((...))
                            chars.next();
                            let expr = read_arithmetic_sub(&mut chars);
                            parts.push(WordPart::Arithmetic(expr));
                        } else {
                            // Command substitution $(...)
                            let cmd = read_command_sub(&mut chars);
                            parts.push(WordPart::CommandSub(cmd));
                        }
                    }
                    Some('{') => {
                        chars.next();
                        // Stopping at the first `}` cut `${x:-${y}}` short and
                        // left the extra brace in the word.
                        parts.push(read_parameter_expansion(&mut chars));
                    }
                    Some('"') => {
                        chars.next();
                        let interp = read_interpolated(&mut chars);
                        parts.push(WordPart::Interpolated(interp));
                    }
                    Some(c2)
                        if c2.is_alphanumeric()
                            || c2 == '_'
                            || c2 == '?'
                            || c2 == '$'
                            || c2 == '!'
                            || c2 == '#'
                            || c2 == '@'
                            || c2 == '-'
                            || c2 == '*' =>
                    {
                        let mut var = String::new();
                        // `$10` is `${1}0`: an unbraced positional parameter
                        // is a single digit.
                        if "?$!#@*-".contains(c2) || c2.is_ascii_digit() {
                            var.push(c2);
                            chars.next();
                        } else {
                            while let Some(c3) = chars.peek_char() {
                                if c3.is_alphanumeric() || c3 == '_' {
                                    var.push(c3);
                                    chars.next();
                                } else {
                                    break;
                                }
                            }
                        }
                        let path = try_read_path(&mut chars);
                        if path.is_empty() {
                            parts.push(WordPart::Variable(var));
                        } else {
                            parts.push(WordPart::VariablePath { name: var, path });
                        }
                    }
                    _ => {
                        literal.push('$');
                    }
                }
            }
            '`' => {
                if !literal.is_empty() {
                    parts.push(WordPart::Literal(std::mem::take(&mut literal)));
                }
                chars.next();
                let (cmd, _) = read_backtick_command(&mut chars, false);
                parts.push(WordPart::CommandSub(cmd));
            }
            '~' if literal.is_empty() && parts.is_empty() => {
                chars.next();
                // Only an unquoted login name is eligible for expansion.
                // Let the regular word parser handle quotes and substitutions
                // before the first slash, including in alias ~name='value'.
                let rest = chars.as_str();
                let end = rest.find(['/', ':']).unwrap_or(rest.len());
                if rest[..end].contains(['\'', '"', '\\', '$', '`']) {
                    literal.push('~');
                } else {
                    parts.push(WordPart::Tilde(rest[..end].to_string()));
                    chars = rest[end..].chars();
                }
            }
            '<' | '>' if chars.clone().nth(1) == Some('(') => {
                // Process substitution: <(cmd) or >(cmd)
                if !literal.is_empty() {
                    parts.push(WordPart::Literal(std::mem::take(&mut literal)));
                }
                let kind = if c == '<' {
                    ProcessSubKind::Input
                } else {
                    ProcessSubKind::Output
                };
                chars.next(); // consume < or >
                chars.next(); // consume (
                parts.push(WordPart::ProcessSub(read_command_sub(&mut chars), kind));
            }
            '*' | '?' | '[' | ']' if c != ']' || preserve_escapes => {
                if !literal.is_empty() {
                    parts.push(WordPart::Literal(std::mem::take(&mut literal)));
                }
                let mut glob = String::new();
                glob.push(c);
                chars.next();
                // A parameter operand still needs quote removal and field
                // splitting inside bracket expressions.
                if c == '[' && !preserve_escapes {
                    while let Some(c2) = chars.peek_char() {
                        glob.push(c2);
                        chars.next();
                        if c2 == ']' {
                            // In [[:alpha:]_] the inner ']' terminates a
                            // class name. In []a] it is a literal member.
                            // An unclosed class must not swallow later
                            // expansions, e.g. the $x in []$x.
                            let member = matches!(glob.as_str(), "[]" | "[!]" | "[^]")
                                || glob.strip_suffix(":]").is_some_and(|prefix| {
                                    prefix[1..].rsplit_once("[:").is_some_and(|(_, name)| {
                                        name.bytes().all(|b| b.is_ascii_alphabetic())
                                    })
                                });
                            if member && chars.clone().any(|c| c == ']') {
                                continue;
                            }
                            break;
                        }
                    }
                }
                parts.push(WordPart::Glob(glob));
            }
            '\\' => {
                chars.next();
                if let Some(c2) = chars.next() {
                    if preserve_escapes && c2 == '\n' {
                        continue;
                    }
                    if preserve_escapes || matches!(c2, '@' | '!' | '+' | '(' | ')' | '|') {
                        // Earlier saved functions store active extglob punctuation
                        // in Literal parts. Keep the escaped form distinguishable.
                        if !literal.is_empty() {
                            parts.push(WordPart::Literal(std::mem::take(&mut literal)));
                        }
                        parts.push(WordPart::Escaped(c2));
                    } else {
                        literal.push(c2);
                    }
                }
            }
            '{' => {
                // Brace expansion: `{a,b,c}` or a sequence such as `{1..10}`.
                // Any other `{` is literal text and parsing carries on inside
                // it, so `{a{b,c}}` still expands its inner pair and `{$x}`
                // still expands `$x`, as in bash.
                chars.next(); // consume '{'
                let Some(brace) = scan_brace_body(chars.clone()) else {
                    literal.push('{');
                    continue;
                };
                let part = if let Some(range) = parse_brace_range(&brace.content) {
                    range
                } else if brace.top_level_colon || brace.max_depth > MAX_BRACE_NESTING {
                    // A JSON object (`let u = {"name":"bob"}`) stays opaque,
                    // and so does a group nested beyond the expansion bound.
                    literal.push('{');
                    literal.push_str(&brace.content);
                    literal.push('}');
                    chars.nth(brace.content.chars().count());
                    continue;
                } else if !brace.commas.is_empty() {
                    WordPart::BraceExpansion(brace_alternatives(&brace))
                } else {
                    literal.push('{');
                    continue;
                };
                if !literal.is_empty() {
                    parts.push(WordPart::Literal(std::mem::take(&mut literal)));
                }
                parts.push(part);
                chars.nth(brace.content.chars().count()); // the body and its `}`
            }
            _ => {
                literal.push(c);
                chars.next();
            }
        }
    }

    if !literal.is_empty() {
        parts.push(WordPart::Literal(literal));
    }

    if parts.is_empty() {
        parts.push(WordPart::Literal(String::new()));
    }

    parts
}

fn parse_word_parts_inner(input: &str) -> Vec<WordPart> {
    parse_double_quoted_body(input, QuoteMode::Double).unwrap_or_default()
}

/// Parse arithmetic text (`$((...))`, `((...))`, a `for ((...))` clause or an
/// array subscript) for the expansion bash performs before evaluating it:
/// the text expands as if inside double quotes, except that unescaped double
/// quotes are dropped rather than kept, so `$(( "1" + 2 ))` is 3.
pub fn parse_arithmetic_parts(expr: &str) -> Vec<WordPart> {
    parse_double_quoted_body(expr, QuoteMode::Arithmetic).unwrap_or_default()
}

/// Here-documents expand variables, arithmetic and commands. Quotes are
/// ordinary text and a backslash before a quote is preserved. The lexer
/// skipped the body, so unclosed substitutions need checking here.
pub(crate) fn parse_here_doc_parts(input: &str) -> Result<Word, &'static str> {
    parse_double_quoted_body(input, QuoteMode::HereDoc)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum QuoteMode {
    Double,
    Arithmetic,
    HereDoc,
}

fn parse_double_quoted_body(input: &str, mode: QuoteMode) -> Result<Word, &'static str> {
    let mut parts = Vec::new();
    let mut chars = input.chars();
    let mut literal = String::new();

    while let Some(c) = chars.peek_char() {
        if c == '\\' {
            // Inside double quotes, backslash only escapes $ ` " \ (and newline).
            chars.next();
            match chars.peek_char() {
                Some(c2 @ ('$' | '`' | '"' | '\\')) if c2 != '"' || mode != QuoteMode::HereDoc => {
                    literal.push(c2);
                    chars.next();
                }
                Some('\n') => {
                    chars.next();
                } // line continuation
                _ => literal.push('\\'),
            }
        } else if c == '`' {
            if !literal.is_empty() {
                parts.push(WordPart::Literal(std::mem::take(&mut literal)));
            }
            chars.next();
            let (cmd, closed) = read_backtick_command(&mut chars, mode == QuoteMode::Double);
            if !closed && mode == QuoteMode::HereDoc {
                return Err("unclosed backtick substitution");
            }
            parts.push(WordPart::CommandSub(cmd));
        } else if c == '$' {
            if !literal.is_empty() {
                parts.push(WordPart::Literal(std::mem::take(&mut literal)));
            }
            chars.next();
            match chars.peek_char() {
                Some(c2)
                    if c2.is_alphanumeric()
                        || c2 == '_'
                        || c2 == '?'
                        || c2 == '$'
                        || c2 == '!'
                        || c2 == '#'
                        || c2 == '@'
                        || c2 == '-'
                        || c2 == '*' =>
                {
                    let mut var = String::new();
                    // `$10` is `${1}0`, as at the top level of a word.
                    if "?$!#@*-".contains(c2) || c2.is_ascii_digit() {
                        var.push(c2);
                        chars.next();
                    } else {
                        while let Some(c3) = chars.peek_char() {
                            if c3.is_alphanumeric() || c3 == '_' {
                                var.push(c3);
                                chars.next();
                            } else {
                                break;
                            }
                        }
                    }
                    let path = try_read_path(&mut chars);
                    if path.is_empty() {
                        parts.push(WordPart::Variable(var));
                    } else {
                        parts.push(WordPart::VariablePath { name: var, path });
                    }
                }
                Some(open @ ('{' | '[')) if mode == QuoteMode::HereDoc => {
                    let mut lexer = Lexer::new(chars.as_str());
                    let body = lexer.read_here_doc_expansion()?.to_owned();
                    chars = lexer.remaining_input().chars();
                    parts.push(if open == '{' {
                        parameter_part(body)
                    } else {
                        WordPart::Arithmetic(body)
                    });
                }
                Some('{') => {
                    chars.next();
                    parts.push(read_parameter_expansion(&mut chars));
                }
                Some('[') => parts.push(read_bracket_arithmetic(&mut chars)),
                Some('(') => {
                    chars.next();
                    if chars.peek_char() == Some('(') {
                        // Arithmetic $((...))
                        chars.next();
                        let mut expr = String::new();
                        if !read_arithmetic_body(&mut chars, &mut expr)
                            && mode == QuoteMode::HereDoc
                        {
                            return Err("unclosed arithmetic expansion");
                        }
                        parts.push(WordPart::Arithmetic(expr));
                    } else {
                        // Command substitution $(...)
                        let mut cmd = String::new();
                        if !read_parenthesized_substitution(&mut chars, &mut cmd)
                            && mode == QuoteMode::HereDoc
                        {
                            return Err("unclosed command substitution");
                        }
                        parts.push(WordPart::CommandSub(cmd));
                    }
                }
                _ => literal.push('$'),
            }
        } else if mode == QuoteMode::Arithmetic && c == '"' {
            chars.next();
        } else {
            literal.push(c);
            chars.next();
        }
    }

    if !literal.is_empty() {
        parts.push(WordPart::Literal(literal));
    }
    Ok(parts)
}

/// Decode ANSI-C escape sequences for $'...' quoting.
pub(crate) fn decode_ansi_c(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('a') => out.push('\u{07}'),
            Some('b') => out.push('\u{08}'),
            Some('e') | Some('E') => out.push('\u{1b}'),
            Some('f') => out.push('\u{0c}'),
            Some('v') => out.push('\u{0b}'),
            Some('\\') => out.push('\\'),
            Some('\'') => out.push('\''),
            Some('"') => out.push('"'),
            Some('?') => out.push('?'),
            Some('x') => {
                let mut hex = String::new();
                while hex.len() < 2 {
                    match chars.peek() {
                        Some(&h) if h.is_ascii_hexdigit() => {
                            hex.push(h);
                            chars.next();
                        }
                        _ => break,
                    }
                }
                if let Ok(n) = u32::from_str_radix(&hex, 16) {
                    if let Some(ch) = char::from_u32(n) {
                        out.push(ch);
                    }
                } else {
                    out.push('\\');
                    out.push('x');
                    out.push_str(&hex);
                }
            }
            Some('u') => {
                let mut hex = String::new();
                while hex.len() < 4 {
                    match chars.peek() {
                        Some(&h) if h.is_ascii_hexdigit() => {
                            hex.push(h);
                            chars.next();
                        }
                        _ => break,
                    }
                }
                if let Ok(n) = u32::from_str_radix(&hex, 16) {
                    if let Some(ch) = char::from_u32(n) {
                        out.push(ch);
                    }
                }
            }
            Some(c @ '0'..='7') => {
                let mut oct = String::new();
                oct.push(c);
                while oct.len() < 3 {
                    match chars.peek() {
                        Some(&o) if ('0'..='7').contains(&o) => {
                            oct.push(o);
                            chars.next();
                        }
                        _ => break,
                    }
                }
                if let Ok(n) = u32::from_str_radix(&oct, 8) {
                    if let Some(ch) = char::from_u32(n) {
                        out.push(ch);
                    }
                }
            }
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// A sequence expression `{x..y}` or `{x..y..step}`. Both ends must be
/// integers or both single letters, and a step must be an integer; anything
/// else is no sequence, and bash leaves it as literal text (`{1..x}`).
fn parse_brace_range(content: &str) -> Option<WordPart> {
    let parts: Vec<&str> = content.split("..").collect();
    let (start, end, step) = match parts.as_slice() {
        [start, end] => (*start, *end, None),
        [start, end, step] => (*start, *end, Some(*step)),
        _ => return None,
    };
    let is_integer = |text: &str| text.parse::<i64>().is_ok();
    let is_letter = |text: &str| text.len() == 1 && text.as_bytes()[0].is_ascii_alphabetic();
    let ends_match = (is_integer(start) && is_integer(end)) || (is_letter(start) && is_letter(end));
    if !ends_match || step.is_some_and(|step| !is_integer(step)) {
        return None;
    }
    Some(WordPart::BraceRange {
        start: start.to_string(),
        end: end.to_string(),
        step: step.map(str::to_string),
    })
}

#[cfg(test)]
mod tests {
    use super::{
        parse, parse_arithmetic_parts, parse_word_parts, scan_double_paren, Command,
        CompoundCommand, DoubleParenEnd, WordPart,
    };

    #[test]
    fn syntax_check_preserves_nested_and_late_diagnostics() {
        let prefix = "f() {\n".to_owned() + &"echo 你好 | cat && : || false\n".repeat(128);
        for tail in [
            "}\nf",
            "if true; then :; fi\n}",
            "case x in x) ;; *) : ;; esac\n}",
            "while true; do done\n}",
            "cat <<A <<B\n$(\nA\n'\nB\n}",
            "cat <<END\ntext\n}",
            "}\n((n += 2)) |",
            "}\necho ok ||\n!",
            "}\necho ok &&\n)",
            "}\nfor ((i=0; i<2; i++)); do :; done",
            "}\nf() echo bad",
            "}\n[[ x =~ (a|b) ]] && echo 'open",
        ] {
            let source = format!("{prefix}{tail}");
            let expected = super::Parser::new(&source).parse_program().map(drop);
            let checked = super::Parser::new(&source).check_program();
            assert_eq!(
                checked.map_err(|e| e.to_string()),
                expected.map_err(|e| e.to_string()),
                "{tail:?}"
            );
        }
    }

    #[test]
    fn syntax_check_releases_commands_without_collecting_execution_metadata() {
        let source = "echo ok | cat && :\n".repeat(1024);
        let mut parser = super::Parser::new(&source);
        parser.checking = true;
        assert!(parser.parse_program().unwrap().is_empty());
        assert_eq!(parser.line_offset, 0);
        assert!(parser.recording.is_none());
    }

    #[test]
    fn one_word_lookahead_retains_the_full_parse_on_fallback() {
        for (source, name) in [
            ("  true   # comment", Some("true")),
            ("bin/task", Some("bin/task")),
            (":", Some(":")),
            ("true\n", Some("true")),
            ("false;", Some("false")),
            ("echo # 中\n", Some("echo")),
            ("true\n\n", None),
            ("true;\n", None),
            ("true;;", None),
            ("true;&", None),
            ("true; ", None),
            ("true; false", None),
            ("true;中", None),
            ("echo\né", None),
            ("true; if", None),
            ("true\n'open", None),
            ("echo >", None),
            ("echo; >", None),
            ("echo\n2>", None),
            ("echo 'unterminated", None),
            ("true \\", None),
            ("echo $(printf hidden)", None),
            ("echo hi > out", None),
            ("true() { false; }", None),
            ("x=1", None),
            ("time", None),
            ("if", None),
            ("'false'", None),
            ("cat <<EOF\ntext\nEOF\n", None),
        ] {
            let mut parser = super::Parser::new(source);
            assert_eq!(parser.single_command_name(), name, "{source:?}");
            let regular = super::Parser::new(source).parse_program();
            assert_eq!(
                parser.parse_program().map_err(|e| e.to_string()),
                regular.map_err(|e| e.to_string()),
                "{source:?}"
            );
        }
    }

    /// The single command of a one-command program.
    fn only_command(src: &str) -> Command {
        let mut program = parse(src).unwrap_or_else(|e| panic!("{src}: {e}"));
        assert_eq!(program.len(), 1, "{src}");
        let list = program.remove(0).list;
        assert!(list.rest.is_empty(), "{src}");
        let mut commands = list.first.commands;
        assert_eq!(commands.len(), 1, "{src}");
        commands.remove(0)
    }

    #[test]
    fn here_doc_parameter_nesting_matches_word_limit() {
        for (start, end) in [("${x:-", "}"), ("${x:-\"", "\"}")] {
            let nested = |n| format!("{}z{}", start.repeat(n), end.repeat(n));
            assert!(super::parse_here_doc_parts(&nested(128)).is_ok());
            assert_eq!(
                super::parse_here_doc_parts(&nested(129)).unwrap_err(),
                "maximum substitution nesting exceeded"
            );
        }
    }

    #[test]
    fn double_paren_scan_finds_the_matching_close() {
        assert_eq!(
            scan_double_paren("x<=3)) && y"),
            DoubleParenEnd::Arithmetic(4)
        );
        assert_eq!(
            scan_double_paren(" (1+2) * 3 ))"),
            DoubleParenEnd::Arithmetic(11)
        );
        assert_eq!(
            scan_double_paren("$((1)) + $(echo ')')))"),
            DoubleParenEnd::Arithmetic(20)
        );
        assert_eq!(
            scan_double_paren("echo hi) | cat)"),
            DoubleParenEnd::Subshells
        );
        assert_eq!(scan_double_paren("x ) )"), DoubleParenEnd::Subshells);
        assert_eq!(scan_double_paren("x = (1"), DoubleParenEnd::Incomplete);
        assert_eq!(scan_double_paren("\"))"), DoubleParenEnd::Incomplete);
    }

    #[test]
    fn arithmetic_command_text_bypasses_the_shell_lexer() {
        for (src, expr) in [
            ("((i>=3))", "i>=3"),
            ("((x<<=2, y>>=1))", "x<<=2, y>>=1"),
            ("(( $1 <= 1 ))", " $1 <= 1 "),
            ("((\n  x = 1\n))", "\n  x = 1\n"),
        ] {
            match only_command(src) {
                Command::Compound(CompoundCommand::Arithmetic { expr: got, .. }) => {
                    assert_eq!(got, expr, "{src}")
                }
                other => panic!("{src}: {other:?}"),
            }
        }
    }

    #[test]
    fn double_parens_that_do_not_close_together_are_subshells() {
        for src in ["((echo hi) | cat)", "( (echo hi) )", "( (1+2) )"] {
            match only_command(src) {
                Command::Compound(CompoundCommand::Subshell { .. }) => {}
                other => panic!("{src}: {other:?}"),
            }
        }
    }

    #[test]
    fn arithmetic_for_header_keeps_operators() {
        match only_command("for ((i=1; i<=64; i<<=1)); do :; done") {
            Command::Compound(CompoundCommand::CStyleFor {
                init,
                condition,
                update,
                ..
            }) => assert_eq!(
                (init, condition, update),
                ("i=1".into(), "i<=64".into(), "i<<=1".into())
            ),
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            parse("for ((i=0; i<3; i++) ); do :; done"),
            Err(super::ParseError::Unexpected(_))
        ));
        assert!(super::is_incomplete("for ((i=0;\n"));
        assert!(super::is_incomplete("((x = 1 +\n"));
    }

    #[test]
    fn arithmetic_text_drops_bare_double_quotes_only() {
        assert_eq!(
            parse_arithmetic_parts(r#""1" + $x"#),
            vec![
                WordPart::Literal("1 + ".into()),
                WordPart::Variable("x".into())
            ]
        );
        assert_eq!(
            parse_arithmetic_parts(r#"\"1\" + '2'"#),
            vec![WordPart::Literal(r#""1" + '2'"#.into())]
        );
    }

    #[test]
    fn brace_alternatives_split_on_top_level_commas() {
        let literal = |s: &str| vec![WordPart::Literal(s.into())];
        assert_eq!(
            parse_word_parts("{a,{b,c}}"),
            vec![WordPart::BraceExpansion(vec![
                literal("a"),
                vec![WordPart::BraceExpansion(vec![literal("b"), literal("c")])],
            ])]
        );
        assert_eq!(
            parse_word_parts("{a,'b,c'}"),
            vec![WordPart::BraceExpansion(vec![
                literal("a"),
                vec![WordPart::SingleQuoted("b,c".into())],
            ])]
        );
        assert_eq!(
            parse_word_parts("a{,b}"),
            vec![
                WordPart::Literal("a".into()),
                WordPart::BraceExpansion(vec![vec![], literal("b")]),
            ]
        );
        // Only the inner pair expands; the outer braces are text.
        assert_eq!(
            parse_word_parts("{a{b,c}}"),
            vec![
                WordPart::Literal("{a".into()),
                WordPart::BraceExpansion(vec![literal("b"), literal("c")]),
                WordPart::Literal("}".into()),
            ]
        );
        // JSON objects stay opaque, quotes and all.
        assert_eq!(
            parse_word_parts(r#"{"a":1,"b":2}"#),
            literal(r#"{"a":1,"b":2}"#)
        );
    }

    /// Groups nested past `MAX_BRACE_NESTING` stay text instead of recursing.
    #[test]
    fn brace_nesting_is_bounded() {
        let nested = |depth: usize| format!("{}b{}", "{a,".repeat(depth), "}".repeat(depth));
        assert!(matches!(
            parse_word_parts(&nested(super::MAX_BRACE_NESTING)).as_slice(),
            [WordPart::BraceExpansion(_)]
        ));
        let deep = nested(super::MAX_BRACE_NESTING + 1);
        assert_eq!(
            parse_word_parts(&deep),
            vec![WordPart::Literal(deep.clone())]
        );
    }

    #[test]
    fn invalid_sequences_stay_literal() {
        for word in [
            "{1..x}",
            "{a..5}",
            "{1..3..x}",
            "{..3}",
            "{1...3}",
            "{1..2..3..4}",
        ] {
            assert_eq!(
                parse_word_parts(word),
                vec![WordPart::Literal(word.into())],
                "{word}"
            );
        }
        assert!(matches!(
            parse_word_parts("{-2..2}").as_slice(),
            [WordPart::BraceRange { .. }]
        ));
        assert!(matches!(
            parse_word_parts("{a..j..3}").as_slice(),
            [WordPart::BraceRange { .. }]
        ));
    }

    #[test]
    fn assignment_operator_is_found_after_the_name() {
        use super::split_assignment_word;
        assert_eq!(split_assignment_word("x=a+=b"), Some(("x", false, "a+=b")));
        assert_eq!(split_assignment_word("x+=1"), Some(("x", true, "1")));
        assert_eq!(
            split_assignment_word("a[i+=1]=v"),
            Some(("a[i+=1]", false, "v"))
        );
        assert_eq!(
            split_assignment_word("m=([k]+=v)"),
            Some(("m", false, "([k]+=v)"))
        );
        assert_eq!(split_assignment_word("1x=2"), None);
        assert_eq!(split_assignment_word("=x"), None);
    }

    #[test]
    fn compound_assignment_elements_keep_quoting_and_substitutions() {
        use super::split_compound_assignment;
        let parsed = split_compound_assignment(r#"a=("x y" $(echo "1 2") [k]=v)"#).unwrap();
        assert_eq!(parsed.name, "a");
        assert!(!parsed.append);
        assert_eq!(parsed.elements.len(), 3);
        assert!(split_compound_assignment(r#"a=("unterminated)"#).is_none());
        assert!(split_compound_assignment(r"a=($'escaped\' but unterminated)").is_none());
        assert!(split_compound_assignment("a=scalar").is_none());
    }

    #[test]
    fn declaration_builtins_record_compound_arguments() {
        use crate::parser::ast::Command;
        let cmds = parse(r#"local -a xs=(a "b c") y=1"#).unwrap();
        let Command::Simple(simple) = &cmds[0].list.first.commands[0] else {
            panic!("expected a simple command");
        };
        assert_eq!(
            simple.compound_args,
            vec![(2, r#"xs=(a "b c")"#.to_string())]
        );
        // Anything else keeps an empty table.
        let cmds = parse(r#"echo xs=(a)"#);
        if let Ok(cmds) = cmds {
            if let Command::Simple(simple) = &cmds[0].list.first.commands[0] {
                assert!(simple.compound_args.is_empty());
            }
        }
    }

    #[test]
    fn command_substitution_keeps_nested_quoted_subshells() {
        let parts = parse_word_parts(r#"$(dirname "$(dirname "$CONDA_EXE")")"#);
        assert_eq!(
            parts,
            vec![WordPart::CommandSub(
                r#"dirname "$(dirname "$CONDA_EXE")""#.to_string()
            )]
        );
    }

    #[test]
    fn double_quoted_command_substitution_keeps_inner_quotes() {
        let parts = parse_word_parts(r#""$(dirname "$CONDA_EXE")""#);
        assert_eq!(
            parts,
            vec![WordPart::DoubleQuoted(vec![WordPart::CommandSub(
                r#"dirname "$CONDA_EXE""#.to_string()
            )])]
        );
    }

    #[test]
    fn if_body_with_nested_command_sub_and_parameter_expansion_parses() {
        let src = "if true; then\n\
                    PATH=\"$(\\dirname \"$(\\dirname \"$D\")\")/condabin${PATH:+\":${PATH}\"}\"\n\
                    echo done\n\
                   fi\n";
        assert!(parse(src).is_ok(), "{:?}", parse(src));
    }

    fn simple_commands(src: &str) -> Vec<crate::parser::ast::SimpleCommand> {
        use crate::parser::ast::{Command, CompoundCommand};
        fn walk(
            commands: &[crate::parser::ast::CompleteCommand],
            out: &mut Vec<crate::parser::ast::SimpleCommand>,
        ) {
            for complete in commands {
                let pipelines = std::iter::once(&complete.list.first)
                    .chain(complete.list.rest.iter().map(|(_, p)| p));
                for pipeline in pipelines {
                    for command in &pipeline.commands {
                        match command {
                            Command::Simple(simple) => out.push(simple.clone()),
                            Command::FunctionDef { body, .. } => {
                                if let CompoundCommand::BraceGroup { body, .. } = body.as_ref() {
                                    walk(body, out);
                                }
                            }
                            Command::Compound(CompoundCommand::BraceGroup { body, .. }) => {
                                walk(body, out)
                            }
                            Command::Compound(_) => {}
                        }
                    }
                }
            }
        }
        let mut out = Vec::new();
        walk(&parse(src).expect("parse"), &mut out);
        out
    }

    /// Lines follow bash: a plain first word is reported on the line where
    /// the token after it ends; an assignment or redirection on its own.
    #[test]
    fn simple_commands_carry_bash_line_numbers() {
        let src =
            "echo a \\\n  b\nx=1 \\\n  y=2\necho \"m\nl\"\nf() {\n  g\n}\ncat <<E\nbody\nE\nlast";
        let lines: Vec<usize> = simple_commands(src).iter().map(|c| c.line).collect();
        assert_eq!(lines, [1, 3, 6, 8, 10, 13]);
    }

    /// `BASH_COMMAND` text: tokens as written, one space apart, with
    /// descriptor duplications and here-document operators kept whole.
    #[test]
    fn simple_commands_carry_their_text() {
        let texts: Vec<String> =
            simple_commands("echo   \"a  b\"  2>&1 >/dev/null <<E\nx\nE\nexec {fd}>out")
                .into_iter()
                .map(|c| c.text)
                .collect();
        assert_eq!(
            texts,
            ["echo \"a  b\" 2>&1 > /dev/null <<E", "exec {fd}> out"]
        );
    }

    #[test]
    fn descriptor_variables_and_coproc_and_time_parse() {
        use crate::parser::ast::{Command, CompoundCommand, TimeFormat};
        let program = parse(
            "exec {fd}>&- {arr[1]}<in; x {y}2>z; coproc NAME { cat; }; coproc cat; time -p true",
        )
        .expect("parse");
        let Command::Simple(exec) = &program[0].list.first.commands[0] else {
            panic!("exec is a simple command");
        };
        let names: Vec<_> = exec.redirects.iter().map(|r| r.fd_var.clone()).collect();
        assert_eq!(names, [Some("fd".to_string()), Some("arr[1]".to_string())]);
        // `{y}2>z` is an argument followed by an ordinary `2>` redirection.
        let Command::Simple(plain) = &program[1].list.first.commands[0] else {
            panic!("simple command");
        };
        assert_eq!(plain.words.len(), 2);
        assert_eq!(plain.redirects[0].fd_var, None);
        for (index, expected) in [(2, Some("NAME")), (3, None)] {
            let Command::Compound(CompoundCommand::Coproc { name, .. }) =
                &program[index].list.first.commands[0]
            else {
                panic!("coproc");
            };
            assert_eq!(name.as_deref(), expected);
        }
        assert_eq!(program[4].list.first.timed, Some(TimeFormat::Posix));
    }
}
