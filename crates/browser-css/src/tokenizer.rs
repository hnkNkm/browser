//! CSS Syntax Level 3-style tokenizer.
//!
//! Produces a flat stream of tokens; comments are discarded and malformed
//! constructs are handled with spec-like recovery (bad strings become empty
//! strings, unclosed comments consume to EOF). The tokenizer never panics.

/// Maximum accepted input size in bytes; input beyond this is ignored.
pub const MAX_INPUT_BYTES: usize = 10 * 1024 * 1024;

/// A CSS token.
#[derive(Clone, Debug, PartialEq)]
pub enum Token {
    Ident(String),
    Function(String),
    AtKeyword(String),
    Hash(String),
    String(String),
    Url(String),
    Number(f32),
    Percentage(f32),
    Dimension(f32, String),
    Delim(char),
    Whitespace,
    Colon,
    Semicolon,
    Comma,
    LBracket,
    RBracket,
    LParen,
    RParen,
    LBrace,
    RBrace,
    Cdo,
    Cdc,
    Eof,
}

impl Token {
    /// Whether this is a CSS whitespace token.
    pub fn is_whitespace(&self) -> bool {
        matches!(self, Token::Whitespace)
    }

    /// If this token is an identifier, returns its text.
    pub fn as_ident(&self) -> Option<&str> {
        match self {
            Token::Ident(s) => Some(s.as_str()),
            _ => None,
        }
    }
}

/// Tokenize `input` into a token stream terminated by [`Token::Eof`].
///
/// Input beyond [`MAX_INPUT_BYTES`] is truncated.
pub fn tokenize(input: &str) -> Vec<Token> {
    let bytes = input.as_bytes();
    let end = bytes.len().min(MAX_INPUT_BYTES);
    // Truncate at a UTF-8 char boundary.
    let mut end = end;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    Tokenizer {
        input: &input[..end],
        pos: 0,
    }
    .run()
}

struct Tokenizer<'a> {
    input: &'a str,
    pos: usize,
}

fn is_ident_start_char(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || !c.is_ascii() || c == '\0'
}

fn is_ident_char(c: char) -> bool {
    is_ident_start_char(c) || c.is_ascii_digit() || c == '-'
}

fn is_hex(c: char) -> bool {
    c.is_ascii_hexdigit()
}

fn is_whitespace_byte(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0c)
}

impl<'a> Tokenizer<'a> {
    fn rest(&self) -> &'a str {
        &self.input[self.pos..]
    }

    fn peek_char(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn bump_char(&mut self) -> Option<char> {
        let c = self.peek_char()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    fn starts_with(&self, s: &str) -> bool {
        self.rest().starts_with(s)
    }

    fn run(mut self) -> Vec<Token> {
        let mut out = Vec::new();
        loop {
            let tok = self.next_token();
            let is_eof = matches!(tok, Token::Eof);
            out.push(tok);
            if is_eof {
                break;
            }
        }
        out
    }

    fn next_token(&mut self) -> Token {
        self.skip_comments();
        let Some(c) = self.peek_char() else {
            return Token::Eof;
        };
        match c {
            ' ' | '\t' | '\n' | '\r' | '\x0c' => {
                while let Some(c) = self.peek_char() {
                    if is_whitespace_byte(c as u8) && c.is_ascii() {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                Token::Whitespace
            }
            '"' | '\'' => {
                self.bump_char();
                let s = self.consume_string(c);
                Token::String(s)
            }
            '#' => {
                self.bump_char();
                if self.starts_hash_name() {
                    let hash = self.consume_ident_sequence();
                    Token::Hash(hash)
                } else {
                    Token::Delim('#')
                }
            }
            '(' => {
                self.pos += 1;
                Token::LParen
            }
            ')' => {
                self.pos += 1;
                Token::RParen
            }
            '[' => {
                self.pos += 1;
                Token::LBracket
            }
            ']' => {
                self.pos += 1;
                Token::RBracket
            }
            '{' => {
                self.pos += 1;
                Token::LBrace
            }
            '}' => {
                self.pos += 1;
                Token::RBrace
            }
            ',' => {
                self.pos += 1;
                Token::Comma
            }
            ':' => {
                self.pos += 1;
                Token::Colon
            }
            ';' => {
                self.pos += 1;
                Token::Semicolon
            }
            '+' | '.' => {
                if self.starts_number() {
                    self.consume_numeric()
                } else {
                    self.bump_char();
                    Token::Delim(c)
                }
            }
            '-' => {
                if self.starts_number() {
                    self.consume_numeric()
                } else if self.starts_with("-->") {
                    self.pos += 3;
                    Token::Cdc
                } else if self.starts_ident_sequence() {
                    self.consume_ident_like()
                } else {
                    self.bump_char();
                    Token::Delim('-')
                }
            }
            '<' => {
                if self.starts_with("<!--") {
                    self.pos += 4;
                    Token::Cdo
                } else {
                    self.bump_char();
                    Token::Delim('<')
                }
            }
            '@' => {
                self.pos += 1;
                if self.starts_ident_sequence() {
                    Token::AtKeyword(self.consume_ident_sequence())
                } else {
                    Token::Delim('@')
                }
            }
            '\\' => {
                if self.starts_valid_escape() {
                    self.consume_ident_like()
                } else {
                    self.bump_char();
                    Token::Delim('\\')
                }
            }
            c if c.is_ascii_digit() => self.consume_numeric(),
            c if is_ident_start_char(c) => self.consume_ident_like(),
            c => {
                self.bump_char();
                Token::Delim(c)
            }
        }
    }

    fn skip_comments(&mut self) {
        loop {
            if self.starts_with("/*") {
                self.pos += 2;
                match self.input[self.pos..].find("*/") {
                    Some(rel) => self.pos += rel + 2,
                    None => self.pos = self.input.len(),
                }
            } else {
                break;
            }
        }
    }

    fn consume_string(&mut self, quote: char) -> String {
        let mut out = String::new();
        while let Some(c) = self.peek_char() {
            if c == quote {
                self.pos += c.len_utf8();
                break;
            }
            if c == '\\' {
                self.pos += 1;
                match self.peek_char() {
                    None => break,
                    Some('\n') | Some('\r') | Some('\x0c') => {
                        // Escaped newline: line continuation.
                        if c == '\r' && self.starts_with("\r\n") {
                            self.pos += 1;
                        }
                        self.bump_char();
                    }
                    Some(_) => {
                        if let Some(esc) = self.consume_escape() {
                            out.push(esc);
                        }
                    }
                }
                continue;
            }
            if c == '\n' || c == '\r' || c == '\x0c' {
                // Bad string: stop before newline.
                break;
            }
            self.bump_char();
            out.push(c);
        }
        out
    }

    /// Consume an escape after the backslash has been consumed.
    fn consume_escape(&mut self) -> Option<char> {
        let c = self.peek_char()?;
        if is_hex(c) {
            let mut value: u32 = 0;
            let mut count = 0;
            while count < 6 {
                let Some(c) = self.peek_char() else { break };
                if !is_hex(c) {
                    break;
                }
                self.pos += 1;
                let d = c.to_digit(16).unwrap_or(0);
                value = value.saturating_mul(16).saturating_add(d);
                count += 1;
            }
            // Optional single whitespace after hex escape.
            if let Some(c) = self.peek_char() {
                if c == '\r' && self.starts_with("\r\n") {
                    self.pos += 2;
                } else if is_whitespace_byte(c as u8) && c.is_ascii() {
                    self.pos += 1;
                }
            }
            let ch = char::from_u32(value)
                .filter(|c| *c != '\0')
                .unwrap_or('\u{FFFD}');
            Some(ch)
        } else {
            self.bump_char()
        }
    }

    fn starts_valid_escape(&self) -> bool {
        let rest = self.rest();
        let Some(rest) = rest.strip_prefix('\\') else {
            return false;
        };
        match rest.chars().next() {
            None | Some('\n') | Some('\r') | Some('\x0c') => false,
            Some(_) => true,
        }
    }

    /// Hash tokens accept any name code point (including digits).
    fn starts_hash_name(&self) -> bool {
        match self.peek_char() {
            None => false,
            Some('\\') => self.starts_valid_escape(),
            Some(c) => is_ident_char(c),
        }
    }

    fn starts_ident_sequence(&self) -> bool {
        let rest = self.rest();
        let mut chars = rest.chars();
        match chars.next() {
            None => false,
            Some('-') => match chars.next() {
                Some(c) if is_ident_start_char(c) || c == '-' => true,
                Some('\\') => self.starts_valid_escape_at(1),
                _ => false,
            },
            Some('\\') => self.starts_valid_escape(),
            Some(c) if is_ident_start_char(c) => true,
            _ => false,
        }
    }

    fn starts_valid_escape_at(&self, offset: usize) -> bool {
        let mut chars = self.rest().chars().skip(offset);
        matches!(chars.next(), Some('\\'))
            && matches!(chars.next(), Some(c) if !matches!(c, '\n' | '\r' | '\x0c'))
    }

    fn consume_ident_sequence(&mut self) -> String {
        let mut out = String::new();
        while let Some(c) = self.peek_char() {
            if is_ident_char(c) {
                self.bump_char();
                out.push(c);
            } else if c == '\\' {
                if self.starts_valid_escape() {
                    self.pos += 1;
                    if let Some(esc) = self.consume_escape() {
                        out.push(esc);
                    }
                } else {
                    break;
                }
            } else {
                break;
            }
        }
        out
    }

    fn consume_ident_like(&mut self) -> Token {
        let name = self.consume_ident_sequence();
        if self.peek_char() == Some('(') {
            self.pos += 1;
            if name.eq_ignore_ascii_case("url") {
                // Check for unquoted URL.
                self.skip_whitespace_raw();
                match self.peek_char() {
                    Some('"') | Some('\'') => Token::Function(name),
                    _ => self.consume_url(),
                }
            } else {
                Token::Function(name)
            }
        } else {
            Token::Ident(name)
        }
    }

    fn skip_whitespace_raw(&mut self) {
        while let Some(c) = self.peek_char() {
            if c.is_ascii() && is_whitespace_byte(c as u8) {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn consume_url(&mut self) -> Token {
        let mut out = String::new();
        self.skip_whitespace_raw();
        loop {
            let Some(c) = self.peek_char() else {
                return Token::Url(out);
            };
            if c == ')' {
                self.pos += 1;
                return Token::Url(out);
            }
            if c.is_ascii() && is_whitespace_byte(c as u8) {
                self.skip_whitespace_raw();
                if self.peek_char() == Some(')') {
                    self.pos += 1;
                }
                return Token::Url(out);
            }
            if c == '\\' {
                if self.starts_valid_escape() {
                    self.pos += 1;
                    if let Some(esc) = self.consume_escape() {
                        out.push(esc);
                    }
                    continue;
                }
                self.pos += 1;
                continue;
            }
            if matches!(c, '"' | '\'' | '(') || (!c.is_ascii() && c.is_control()) {
                // Bad URL: consume remnant to ')'.
                while let Some(c) = self.peek_char() {
                    self.pos += c.len_utf8();
                    if c == ')' {
                        break;
                    }
                }
                return Token::Url(out);
            }
            self.bump_char();
            out.push(c);
        }
    }

    fn starts_number(&self) -> bool {
        let rest = self.rest();
        let mut chars = rest.chars().peekable();
        match chars.next() {
            Some('+') | Some('-') => match chars.peek().copied() {
                Some(c) if c.is_ascii_digit() => true,
                Some('.') => {
                    let mut c2 = chars.clone();
                    c2.next();
                    matches!(c2.next(), Some(d) if d.is_ascii_digit())
                }
                _ => false,
            },
            Some('.') => matches!(chars.peek().copied(), Some(d) if d.is_ascii_digit()),
            Some(c) if c.is_ascii_digit() => true,
            _ => false,
        }
    }

    fn consume_numeric(&mut self) -> Token {
        let start = self.pos;
        if matches!(self.peek_char(), Some('+') | Some('-')) {
            self.pos += 1;
        }
        while matches!(self.peek_char(), Some(c) if c.is_ascii_digit()) {
            self.pos += 1;
        }
        if self.peek_char() == Some('.') {
            self.pos += 1;
            while matches!(self.peek_char(), Some(c) if c.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        // Exponent.
        let before_exp = self.pos;
        if matches!(self.peek_char(), Some('e') | Some('E')) {
            self.pos += 1;
            if matches!(self.peek_char(), Some('+') | Some('-')) {
                self.pos += 1;
            }
            let digits_start = self.pos;
            while matches!(self.peek_char(), Some(c) if c.is_ascii_digit()) {
                self.pos += 1;
            }
            if self.pos == digits_start {
                self.pos = before_exp;
            }
        }
        let num: f32 = self.input[start..self.pos].parse().unwrap_or(0.0);
        if self.starts_ident_sequence() {
            let unit = self.consume_ident_sequence();
            Token::Dimension(num, unit)
        } else if self.peek_char() == Some('%') {
            self.pos += 1;
            Token::Percentage(num)
        } else {
            Token::Number(num)
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn kinds(css: &str) -> Vec<Token> {
        tokenize(css)
    }

    #[test]
    fn basic_tokens() {
        let t = kinds("div.foo #bar { color: red; }");
        assert_eq!(t[0], Token::Ident("div".into()));
        assert_eq!(t[1], Token::Delim('.'));
        assert_eq!(t[2], Token::Ident("foo".into()));
        assert_eq!(t[3], Token::Whitespace);
        assert!(matches!(t[4], Token::Hash(ref s) if s == "bar"));
        assert!(t.contains(&Token::LBrace));
        assert!(t.contains(&Token::Colon));
        assert!(t.contains(&Token::Semicolon));
        assert!(t.contains(&Token::RBrace));
        assert_eq!(*t.last().unwrap(), Token::Eof);
    }

    #[test]
    fn comments_and_strings() {
        let t = kinds("/* c */\"a\\\"b\" 'x\\41 y'");
        assert_eq!(t[0], Token::String("a\"b".into()));
        assert_eq!(t[1], Token::Whitespace);
        assert_eq!(t[2], Token::String("xAy".into()));
    }

    #[test]
    fn unclosed_comment_and_string() {
        let t = kinds("a /* never closed");
        assert_eq!(t[0], Token::Ident("a".into()));
        assert_eq!(*t.last().unwrap(), Token::Eof);
        let t = kinds("\"unterminated\nnext");
        assert_eq!(t[0], Token::String("unterminated".into()));
        assert_eq!(t[1], Token::Whitespace);
        assert_eq!(t[2], Token::Ident("next".into()));
    }

    #[test]
    fn numbers_percentages_dimensions() {
        let t = kinds("12 3.5 -2 +.5 50% 10px 1.5em -0.5rem 2e3");
        assert_eq!(t[0], Token::Number(12.0));
        assert_eq!(t[2], Token::Number(3.5));
        assert_eq!(t[4], Token::Number(-2.0));
        assert_eq!(t[6], Token::Number(0.5));
        assert_eq!(t[8], Token::Percentage(50.0));
        assert_eq!(t[10], Token::Dimension(10.0, "px".into()));
        assert_eq!(t[12], Token::Dimension(1.5, "em".into()));
        assert_eq!(t[14], Token::Dimension(-0.5, "rem".into()));
        assert_eq!(t[16], Token::Number(2000.0));
    }

    #[test]
    fn functions_urls_at_keywords() {
        let t = kinds("@media url(https://x/y.png) rgb(1,2,3) var(--x)");
        assert_eq!(t[0], Token::AtKeyword("media".into()));
        assert_eq!(t[2], Token::Url("https://x/y.png".into()));
        assert_eq!(t[4], Token::Function("rgb".into()));
        assert_eq!(t[5], Token::Number(1.0));
        assert!(matches!(&t[12], Token::Function(s) if s == "var"));
        let t = kinds("url(\"quoted.png\")");
        assert_eq!(t[0], Token::Function("url".into()));
        assert_eq!(t[1], Token::String("quoted.png".into()));
        assert_eq!(t[2], Token::RParen);
    }

    #[test]
    fn custom_ident_and_escapes() {
        let t = kinds("--my-var -webkit-foo \\31 23");
        assert_eq!(t[0], Token::Ident("--my-var".into()));
        assert_eq!(t[2], Token::Ident("-webkit-foo".into()));
        assert_eq!(t[4], Token::Ident("123".into()));
    }

    #[test]
    fn recovery_no_panic_on_garbage() {
        let garbage = "}{)(][;;::##@@..\\\\\"'url((((\0\u{fffd}";
        let t = tokenize(garbage);
        assert_eq!(*t.last().unwrap(), Token::Eof);
        // Input over the cap is truncated.
        let huge = "a".repeat(MAX_INPUT_BYTES + 100);
        let t = tokenize(&huge);
        assert_eq!(*t.last().unwrap(), Token::Eof);
    }

    #[test]
    fn cdo_cdc() {
        let t = kinds("<!-- -->");
        assert_eq!(t[0], Token::Cdo);
        assert_eq!(t[2], Token::Cdc);
    }
}
