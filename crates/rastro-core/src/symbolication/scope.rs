//! Innermost function around a position of an original JavaScript source, for frames that V8
//! prints as `<anonymous>`: a minifier can turn a named function into an anonymous expression
//! (terser inlines a single-use `function renderLine(…)` as `function(e,r){…}`), so the minified
//! code has no name there, but the original source still does.
//!
//! A light forward scan, not a parser: it skips comments, strings, template literals and regular
//! expression literals (told apart from a division by the token before them), tracks `(`, `[`,
//! `{` and template substitutions, and recognizes a function body by what comes before its `{`:
//! `function name(…)`, a method `name(…)`, or `=>`. An arrow without braces lasts until a `,` or
//! `;` at its level or the end of the bracket around it. The name is the one V8 reports: the
//! declared name, the method name, or the variable or property the function is assigned to;
//! a function passed as an argument has none.

use crate::sourcemap::text;

/// Tokens kept before an opening parenthesis and in the recent history.
const SNAPSHOT: usize = 5;

/// Words that put a block, not a function body, after their parenthesized part.
const CONTROL_WORDS: &[&str] = &[
    "if", "for", "while", "switch", "catch", "with", "await", "return",
];

/// Words after which a `/` starts a regular expression, not a division.
const REGEX_AFTER_WORDS: &[&str] = &[
    "return",
    "typeof",
    "instanceof",
    "in",
    "of",
    "new",
    "delete",
    "void",
    "throw",
    "case",
    "do",
    "else",
    "yield",
    "await",
];

/// Punctuators, longest first so the scan takes the longest match.
const PUNCTUATORS: &[&str] = &[
    ">>>=", "...", "===", "!==", "**=", "<<=", ">>=", ">>>", "&&=", "||=", "??=", "=>", "==", "!=",
    "<=", ">=", "&&", "||", "??", "?.", "++", "--", "+=", "-=", "*=", "%=", "&=", "|=", "^=", "**",
    "<<", ">>", "=", "<", ">", "+", "-", "*", "%", "&", "|", "^", "!", "~", "?", ":", ";", ",",
    ".", "@",
];

/// Name of the innermost function around (`line`, `column`) of `source`, base 0 with the column
/// in UTF-16 code units. `None` when that function is anonymous, when the position is outside
/// every function, or when the position is not in `source`.
pub fn enclosing_function_name(source: &str, line: u32, column: u32) -> Option<String> {
    let &(start, end) = text::line_spans(source).get(usize::try_from(line).ok()?)?;
    let stop = start + text::utf16_to_byte(&source[start..end], column)?;
    let mut scanner = Scanner::new(source);
    scanner.run(stop);
    scanner.finish();
    scanner.scopes.last().and_then(|scope| scope.name.clone())
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    /// Identifiers and keywords.
    Word(String),
    Punct(&'static str),
    /// Numbers, strings, template literals and regular expressions.
    Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Open {
    Paren,
    Bracket,
    Brace,
    Template,
    Substitution,
}

#[derive(Debug)]
struct Frame {
    open: Open,
    /// Tokens before the opener, most recent first.
    before: Vec<Token>,
}

#[derive(Debug)]
struct Scope {
    /// Bracket depth of the function's body.
    depth: usize,
    name: Option<String>,
    /// A `{…}` body; otherwise an arrow's expression body.
    braced: bool,
}

struct Scanner<'a> {
    src: &'a str,
    at: usize,
    stack: Vec<Frame>,
    scopes: Vec<Scope>,
    /// Significant tokens, most recent last.
    recent: Vec<Token>,
    /// Tokens before the `(` that the last `)` closed, most recent first.
    paren_before: Vec<Token>,
    /// Name of an arrow whose `=>` was the last token.
    pending_arrow: Option<Option<String>>,
}

impl<'a> Scanner<'a> {
    fn new(src: &'a str) -> Self {
        Scanner {
            src,
            at: 0,
            stack: Vec::new(),
            scopes: Vec::new(),
            recent: Vec::new(),
            paren_before: Vec::new(),
            pending_arrow: None,
        }
    }

    fn peek(&self) -> Option<char> {
        self.src[self.at..].chars().next()
    }

    fn rest(&self) -> &'a str {
        &self.src[self.at..]
    }

    fn bump(&mut self) {
        if let Some(c) = self.peek() {
            self.at += c.len_utf8();
        }
    }

    fn run(&mut self, stop: usize) {
        while self.at < stop {
            if matches!(
                self.stack.last(),
                Some(Frame {
                    open: Open::Template,
                    ..
                })
            ) {
                self.template(stop);
                continue;
            }
            let Some(c) = self.peek() else {
                break;
            };
            if c.is_whitespace() {
                self.bump();
            } else if self.rest().starts_with("//") {
                self.skip_line();
            } else if self.rest().starts_with("/*") {
                self.at = self.rest()[2..]
                    .find("*/")
                    .map_or(self.src.len(), |end| self.at + 2 + end + 2);
            } else if c == '`' {
                self.begin_token(false);
                self.bump();
                self.stack.push(Frame {
                    open: Open::Template,
                    before: Vec::new(),
                });
            } else {
                let token = self.lex(c);
                self.accept(token);
            }
        }
    }

    /// An arrow whose `=>` came right before the position: the position is in its body.
    fn finish(&mut self) {
        let rest = self.rest().trim_start();
        let opens_brace = rest.starts_with('{');
        if let Some(name) = self.begin_token(opens_brace) {
            self.scopes.push(Scope {
                depth: self.stack.len() + 1,
                name,
                braced: true,
            });
        }
    }

    fn skip_line(&mut self) {
        while let Some(c) = self.peek() {
            if is_line_terminator(c) {
                break;
            }
            self.bump();
        }
    }

    /// Text of a template literal up to its end or its next `${`.
    fn template(&mut self, stop: usize) {
        while self.at < stop {
            let Some(c) = self.peek() else {
                return;
            };
            if c == '\\' {
                self.bump();
                self.bump();
            } else if c == '`' {
                self.bump();
                self.stack.pop();
                self.remember(Token::Value);
                return;
            } else if self.rest().starts_with("${") {
                self.at += 2;
                self.stack.push(Frame {
                    open: Open::Substitution,
                    before: Vec::new(),
                });
                return;
            } else {
                self.bump();
            }
        }
    }

    /// Reads the token that starts with `c`.
    fn lex(&mut self, c: char) -> Token {
        if c == '"' || c == '\'' {
            self.skip_string(c);
            return Token::Value;
        }
        if is_identifier_start(c) {
            let start = self.at;
            while self.peek().is_some_and(is_identifier_part) {
                self.bump();
            }
            return Token::Word(self.src[start..self.at].to_owned());
        }
        if c.is_ascii_digit() {
            while self
                .peek()
                .is_some_and(|c| c.is_alphanumeric() || c == '.' || c == '_')
            {
                self.bump();
            }
            return Token::Value;
        }
        if c == '/' {
            if self.regex_allowed() {
                self.skip_regex();
                return Token::Value;
            }
            self.bump();
            if self.peek() == Some('=') {
                self.bump();
                return Token::Punct("/=");
            }
            return Token::Punct("/");
        }
        for bracket in ["(", ")", "[", "]", "{", "}"] {
            if self.rest().starts_with(bracket) {
                self.bump();
                return Token::Punct(bracket);
            }
        }
        if let Some(punct) = PUNCTUATORS.iter().find(|p| self.rest().starts_with(**p)) {
            self.at += punct.len();
            return Token::Punct(punct);
        }
        self.bump();
        Token::Value
    }

    fn skip_string(&mut self, quote: char) {
        self.bump();
        while let Some(c) = self.peek() {
            if c == '\\' {
                self.bump();
                self.bump();
            } else if c == quote {
                self.bump();
                return;
            } else if is_line_terminator(c) {
                return;
            } else {
                self.bump();
            }
        }
    }

    fn skip_regex(&mut self) {
        self.bump();
        let mut in_class = false;
        while let Some(c) = self.peek() {
            if is_line_terminator(c) {
                return;
            }
            self.bump();
            match c {
                '\\' => self.bump(),
                '[' => in_class = true,
                ']' => in_class = false,
                '/' if !in_class => break,
                _ => {}
            }
        }
        while self.peek().is_some_and(is_identifier_part) {
            self.bump();
        }
    }

    fn regex_allowed(&self) -> bool {
        match self.recent.last() {
            None => true,
            Some(Token::Value) => false,
            Some(Token::Punct(p)) => !matches!(*p, ")" | "]" | "++" | "--"),
            Some(Token::Word(word)) => REGEX_AFTER_WORDS.contains(&word.as_str()),
        }
    }

    /// Settles an arrow waiting for its body: `{` makes it a braced body (its name is returned
    /// for the caller to open), anything else an expression body at the current depth.
    fn begin_token(&mut self, opens_brace: bool) -> Option<Option<String>> {
        let name = self.pending_arrow.take()?;
        if opens_brace {
            return Some(name);
        }
        self.scopes.push(Scope {
            depth: self.stack.len(),
            name,
            braced: false,
        });
        None
    }

    fn accept(&mut self, token: Token) {
        let arrow_body = self.begin_token(token == Token::Punct("{"));
        match &token {
            Token::Punct("(") => self.push(Open::Paren),
            Token::Punct("[") => self.push(Open::Bracket),
            Token::Punct("{") => {
                let function = arrow_body.or_else(|| {
                    (self.recent.last() == Some(&Token::Punct(")")))
                        .then(|| body_after_params(&self.paren_before))
                        .flatten()
                });
                self.push(Open::Brace);
                if let Some(name) = function {
                    self.scopes.push(Scope {
                        depth: self.stack.len(),
                        name,
                        braced: true,
                    });
                }
            }
            Token::Punct(")" | "]" | "}") => {
                let closed = self.stack.pop();
                self.paren_before = match closed {
                    Some(Frame {
                        open: Open::Paren,
                        before,
                    }) => before,
                    _ => Vec::new(),
                };
                while self
                    .scopes
                    .last()
                    .is_some_and(|scope| scope.depth > self.stack.len())
                {
                    self.scopes.pop();
                }
            }
            Token::Punct("," | ";") => {
                while self
                    .scopes
                    .last()
                    .is_some_and(|scope| !scope.braced && scope.depth >= self.stack.len())
                {
                    self.scopes.pop();
                }
            }
            Token::Punct("=>") => {
                let params_before = match self.recent.last() {
                    Some(Token::Punct(")")) => self.paren_before.clone(),
                    Some(Token::Word(_)) => self.before(1),
                    _ => Vec::new(),
                };
                self.pending_arrow = Some(assigned_name(&params_before));
            }
            _ => {}
        }
        self.remember(token);
    }

    fn push(&mut self, open: Open) {
        let before = self.before(0);
        self.stack.push(Frame { open, before });
    }

    /// Recent tokens, most recent first, skipping the `skip` most recent.
    fn before(&self, skip: usize) -> Vec<Token> {
        self.recent
            .iter()
            .rev()
            .skip(skip)
            .take(SNAPSHOT)
            .cloned()
            .collect()
    }

    fn remember(&mut self, token: Token) {
        if self.recent.len() == SNAPSHOT + 1 {
            self.recent.remove(0);
        }
        self.recent.push(token);
    }
}

/// Whether a `{` after `(…)` opens a function body, given the tokens before the `(` (most
/// recent first), and the function's name.
fn body_after_params(before: &[Token]) -> Option<Option<String>> {
    let word = |token: Option<&Token>, expected: &str| matches!(token, Some(Token::Word(w)) if w == expected);
    match before {
        [Token::Word(f), rest @ ..] if f == "function" => Some(assigned_name(rest)),
        [Token::Punct("*"), rest @ ..] if word(rest.first(), "function") => {
            Some(assigned_name(&rest[1..]))
        }
        [Token::Word(name), rest @ ..]
            if word(rest.first(), "function")
                || (rest.first() == Some(&Token::Punct("*")) && word(rest.get(1), "function")) =>
        {
            Some(Some(name.clone()))
        }
        [Token::Word(w), ..] if CONTROL_WORDS.contains(&w.as_str()) => None,
        // A method: `name(…) {`, also after `get`, `set`, `static`, `async` or `*`.
        [Token::Word(name), ..] => Some(Some(name.clone())),
        // A computed method name: `[key](…) {`.
        [Token::Punct("]"), ..] => Some(None),
        _ => None,
    }
}

/// The variable or property an anonymous function is assigned to, from the tokens before it
/// (most recent first): `name = …` or `name: …`, with an optional `async`.
fn assigned_name(before: &[Token]) -> Option<String> {
    let before = match before {
        [Token::Word(w), rest @ ..] if w == "async" => rest,
        _ => before,
    };
    match before {
        [Token::Punct("=" | ":"), Token::Word(name), ..] => Some(name.clone()),
        _ => None,
    }
}

fn is_line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

fn is_identifier_start(c: char) -> bool {
    c == '$' || c == '_' || c.is_alphabetic()
}

fn is_identifier_part(c: char) -> bool {
    c == '$' || c == '_' || c == '\u{200C}' || c == '\u{200D}' || c.is_alphanumeric()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Name of the function around the first occurrence of `marker` in `source`.
    fn around(source: &str, marker: &str) -> Option<String> {
        let at = source.find(marker).expect("marker in source");
        let line = text::line_spans(source)
            .iter()
            .position(|&(start, end)| start <= at && at <= end)
            .expect("line");
        let start = text::line_spans(source)[line].0;
        let column = text::byte_to_utf16(&source[start..], at - start).expect("column");
        enclosing_function_name(source, line as u32, column)
    }

    const MARKDOWN: &str = r#""use strict";

const LINK_PATTERN = /\[([^\]]+)\]\(([^)]+)\)/g;

const renderInline = (text) => text.replace(LINK_PATTERN, (_match, label, target) => link(label, target));

function renderLine(line, lineNo) {
  const heading = /^(#+)\s+(.*)$/.exec(line);
  if (heading) {
    const level = heading[1].length; // a { in a comment
    if (level > 6) {
      throw new RangeError(`heading level ${level} at line ${lineNo} }`);
    }
    return `<h${level}>${renderInline(heading[2])}</h${level}>`;
  }
  return "{";
}

function render(text) {
  return text
    .split("\n")
    .map((line, index) => renderLine(line, index + 1))
    .join("\n");
}
"#;

    #[test]
    fn declared_functions_and_anonymous_callbacks() {
        assert_eq!(
            around(MARKDOWN, "throw new RangeError"),
            Some("renderLine".into())
        );
        assert_eq!(around(MARKDOWN, "return \"{\""), Some("renderLine".into()));
        // The callback passed to `map` has no name, even inside `render`.
        assert_eq!(around(MARKDOWN, "renderLine(line, index"), None);
        assert_eq!(around(MARKDOWN, ".split("), Some("render".into()));
        // The arrow assigned to `renderInline`, and the one passed to `replace` inside it.
        assert_eq!(
            around(MARKDOWN, "text.replace"),
            Some("renderInline".into())
        );
        assert_eq!(around(MARKDOWN, "link(label"), None);
        assert_eq!(around(MARKDOWN, "\"use strict\""), None);
    }

    #[test]
    fn methods_assignments_and_expression_arrows() {
        let source = "class Store {\n  get(id) {\n    return this.items.find((n) => n.id === id);\n  }\n}\n\
            const cases = [{\n  run(param) {\n    return quote(param);\n  },\n}];\n\
            const enqueue = async (change) => {\n  push(change);\n};\n\
            const size = function () { return count(); };\n\
            const drain = () => splice(0), after = keep();\n\
            if (ready) {\n  start();\n}\n";
        assert_eq!(around(source, "return this.items"), Some("get".into()));
        assert_eq!(around(source, "n.id ==="), None);
        assert_eq!(around(source, "quote(param)"), Some("run".into()));
        assert_eq!(around(source, "push(change)"), Some("enqueue".into()));
        assert_eq!(around(source, "count()"), Some("size".into()));
        assert_eq!(around(source, "splice(0)"), Some("drain".into()));
        // The `,` ends the expression body of `drain`.
        assert_eq!(around(source, "keep()"), None);
        assert_eq!(around(source, "start()"), None);
    }

    #[test]
    fn division_is_not_a_regular_expression() {
        let source = "function rate(a, b) {\n  const r = a / b / 2;\n  return r;\n}\nfunction next() {\n  go();\n}\n";
        assert_eq!(around(source, "return r"), Some("rate".into()));
        assert_eq!(around(source, "go()"), Some("next".into()));
    }

    #[test]
    fn positions_outside_the_source() {
        assert_eq!(enclosing_function_name("f();", 3, 0), None);
        assert_eq!(enclosing_function_name("f();", 0, 99), None);
    }
}
