//! Hand-written lexer with byte spans and line/column tracking.

use crate::error::JsError;

/// Half-open byte range in the source text with its one-based start position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Span {
    /// Byte offset of the first byte.
    pub start: usize,
    /// Byte offset one past the last byte.
    pub end: usize,
    /// One-based line of the first byte.
    pub line: usize,
    /// One-based column of the first byte.
    pub column: usize,
}

impl Span {
    pub fn new(start: usize, end: usize) -> Self {
        Self {
            start,
            end,
            line: 0,
            column: 0,
        }
    }

    pub fn positioned(start: usize, end: usize, line: usize, column: usize) -> Self {
        Self {
            start,
            end,
            line,
            column,
        }
    }
}

/// Reserved words recognised by the lexer.
///
/// Keywords that are not part of the supported subset are still tokenised so
/// the parser can report a precise "unsupported syntax" diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keyword {
    Var,
    Let,
    Const,
    Function,
    Return,
    If,
    Else,
    While,
    For,
    Break,
    Continue,
    New,
    TypeOf,
    True,
    False,
    Null,
    This,
    Throw,
    Try,
    Catch,
    Finally,
    Do,
    Switch,
    Case,
    Default,
    Class,
    Import,
    Export,
    In,
    InstanceOf,
    Delete,
    Void,
    Extends,
    Super,
    Yield,
    Await,
    Static,
    Debugger,
    With,
    Enum,
    Of,
}

impl Keyword {
    /// Source spelling of the keyword.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Var => "var",
            Self::Let => "let",
            Self::Const => "const",
            Self::Function => "function",
            Self::Return => "return",
            Self::If => "if",
            Self::Else => "else",
            Self::While => "while",
            Self::For => "for",
            Self::Break => "break",
            Self::Continue => "continue",
            Self::New => "new",
            Self::TypeOf => "typeof",
            Self::True => "true",
            Self::False => "false",
            Self::Null => "null",
            Self::This => "this",
            Self::Throw => "throw",
            Self::Try => "try",
            Self::Catch => "catch",
            Self::Finally => "finally",
            Self::Do => "do",
            Self::Switch => "switch",
            Self::Case => "case",
            Self::Default => "default",
            Self::Class => "class",
            Self::Import => "import",
            Self::Export => "export",
            Self::In => "in",
            Self::InstanceOf => "instanceof",
            Self::Delete => "delete",
            Self::Void => "void",
            Self::Extends => "extends",
            Self::Super => "super",
            Self::Yield => "yield",
            Self::Await => "await",
            Self::Static => "static",
            Self::Debugger => "debugger",
            Self::With => "with",
            Self::Enum => "enum",
            Self::Of => "of",
        }
    }

    fn from_str(s: &str) -> Option<Self> {
        let kw = match s {
            "var" => Self::Var,
            "let" => Self::Let,
            "const" => Self::Const,
            "function" => Self::Function,
            "return" => Self::Return,
            "if" => Self::If,
            "else" => Self::Else,
            "while" => Self::While,
            "for" => Self::For,
            "break" => Self::Break,
            "continue" => Self::Continue,
            "new" => Self::New,
            "typeof" => Self::TypeOf,
            "true" => Self::True,
            "false" => Self::False,
            "null" => Self::Null,
            "this" => Self::This,
            "throw" => Self::Throw,
            "try" => Self::Try,
            "catch" => Self::Catch,
            "finally" => Self::Finally,
            "do" => Self::Do,
            "switch" => Self::Switch,
            "case" => Self::Case,
            "default" => Self::Default,
            "class" => Self::Class,
            "import" => Self::Import,
            "export" => Self::Export,
            "in" => Self::In,
            "instanceof" => Self::InstanceOf,
            "delete" => Self::Delete,
            "void" => Self::Void,
            "extends" => Self::Extends,
            "super" => Self::Super,
            "yield" => Self::Yield,
            "await" => Self::Await,
            "static" => Self::Static,
            "debugger" => Self::Debugger,
            "with" => Self::With,
            "enum" => Self::Enum,
            "of" => Self::Of,
            _ => return None,
        };
        Some(kw)
    }
}

/// Punctuators and operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Punct {
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Semicolon,
    Comma,
    Dot,
    Ellipsis,
    Colon,
    Question,
    QuestionDot,
    QuestionQuestion,
    Arrow,
    Plus,
    Minus,
    Star,
    StarStar,
    Slash,
    Percent,
    Amp,
    Pipe,
    Caret,
    Tilde,
    Bang,
    Shl,
    Shr,
    Ushr,
    Assign,
    PlusAssign,
    MinusAssign,
    StarAssign,
    StarStarAssign,
    SlashAssign,
    PercentAssign,
    AmpAssign,
    PipeAssign,
    CaretAssign,
    ShlAssign,
    ShrAssign,
    UshrAssign,
    EqEq,
    NotEq,
    EqEqEq,
    NotEqEq,
    Lt,
    Le,
    Gt,
    Ge,
    AndAnd,
    OrOr,
    PlusPlus,
    MinusMinus,
}

impl Punct {
    /// Source spelling of the punctuator.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LParen => "(",
            Self::RParen => ")",
            Self::LBrace => "{",
            Self::RBrace => "}",
            Self::LBracket => "[",
            Self::RBracket => "]",
            Self::Semicolon => ";",
            Self::Comma => ",",
            Self::Dot => ".",
            Self::Ellipsis => "...",
            Self::Colon => ":",
            Self::Question => "?",
            Self::QuestionDot => "?.",
            Self::QuestionQuestion => "??",
            Self::Arrow => "=>",
            Self::Plus => "+",
            Self::Minus => "-",
            Self::Star => "*",
            Self::StarStar => "**",
            Self::Slash => "/",
            Self::Percent => "%",
            Self::Amp => "&",
            Self::Pipe => "|",
            Self::Caret => "^",
            Self::Tilde => "~",
            Self::Bang => "!",
            Self::Shl => "<<",
            Self::Shr => ">>",
            Self::Ushr => ">>>",
            Self::Assign => "=",
            Self::PlusAssign => "+=",
            Self::MinusAssign => "-=",
            Self::StarAssign => "*=",
            Self::StarStarAssign => "**=",
            Self::SlashAssign => "/=",
            Self::PercentAssign => "%=",
            Self::AmpAssign => "&=",
            Self::PipeAssign => "|=",
            Self::CaretAssign => "^=",
            Self::ShlAssign => "<<=",
            Self::ShrAssign => ">>=",
            Self::UshrAssign => ">>>=",
            Self::EqEq => "==",
            Self::NotEq => "!=",
            Self::EqEqEq => "===",
            Self::NotEqEq => "!==",
            Self::Lt => "<",
            Self::Le => "<=",
            Self::Gt => ">",
            Self::Ge => ">=",
            Self::AndAnd => "&&",
            Self::OrOr => "||",
            Self::PlusPlus => "++",
            Self::MinusMinus => "--",
        }
    }
}

/// Expression embedded in a template literal, with its starting position.
#[derive(Debug, Clone, PartialEq)]
pub struct TemplateExprSource {
    pub source: String,
    pub line: usize,
    pub column: usize,
}

/// Token kind.
#[derive(Debug, Clone, PartialEq)]
pub enum TokenKind {
    Number(f64),
    BigInt(i128),
    String(String),
    Template {
        quasis: Vec<String>,
        raws: Vec<String>,
        exprs: Vec<TemplateExprSource>,
    },
    RegExp {
        pattern: String,
        flags: String,
    },
    Ident(String),
    PrivateName(String),
    Keyword(Keyword),
    Punct(Punct),
    Eof,
}

/// A token with its source span and one-based start position.
#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
    pub line: usize,
    pub column: usize,
}

impl Token {
    /// Short description used in parser diagnostics.
    pub fn describe(&self) -> String {
        match &self.kind {
            TokenKind::Number(n) => format!("number `{n}`"),
            TokenKind::BigInt(n) => format!("bigint `{n}n`"),
            TokenKind::String(_) => "string literal".to_string(),
            TokenKind::Template { .. } => "template literal".to_string(),
            TokenKind::RegExp { .. } => "regular expression literal".to_string(),
            TokenKind::Ident(name) => format!("identifier `{name}`"),
            TokenKind::PrivateName(name) => format!("private name `#{name}`"),
            TokenKind::Keyword(kw) => format!("keyword `{}`", kw.as_str()),
            TokenKind::Punct(p) => format!("`{}`", p.as_str()),
            TokenKind::Eof => "end of input".to_string(),
        }
    }
}

struct Lexer<'a> {
    source: &'a str,
    filename: &'a str,
    pos: usize,
    line: usize,
    column: usize,
}

impl<'a> Lexer<'a> {
    fn new(source: &'a str, filename: &'a str) -> Self {
        Self {
            source,
            filename,
            pos: 0,
            line: 1,
            column: 1,
        }
    }

    fn peek(&self) -> Option<char> {
        self.source[self.pos..].chars().next()
    }

    fn peek_second(&self) -> Option<char> {
        let mut chars = self.source[self.pos..].chars();
        chars.next()?;
        chars.next()
    }

    fn peek_at(&self, offset: usize) -> Option<char> {
        self.source.get(self.pos + offset..)?.chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        if ch == '\n' {
            self.line += 1;
            self.column = 1;
        } else {
            self.column += 1;
        }
        Some(ch)
    }

    fn error(&self, message: impl Into<String>) -> JsError {
        JsError::syntax(message, self.filename, self.line, self.column)
    }

    fn error_at(&self, line: usize, column: usize, message: impl Into<String>) -> JsError {
        JsError::syntax(message, self.filename, line, column)
    }

    fn skip_whitespace_and_comments(&mut self) -> Result<(), JsError> {
        loop {
            match self.peek() {
                Some(ch) if ch.is_whitespace() => {
                    self.bump();
                }
                Some('/') if self.peek_second() == Some('/') => {
                    while let Some(ch) = self.peek() {
                        if ch == '\n' {
                            break;
                        }
                        self.bump();
                    }
                }
                Some('/') if self.peek_second() == Some('*') => {
                    let start_line = self.line;
                    let start_col = self.column;
                    self.bump();
                    self.bump();
                    let mut closed = false;
                    while let Some(ch) = self.bump() {
                        if ch == '*' && self.peek() == Some('/') {
                            self.bump();
                            closed = true;
                            break;
                        }
                    }
                    if !closed {
                        return Err(self.error_at(
                            start_line,
                            start_col,
                            "unterminated block comment",
                        ));
                    }
                }
                _ => break,
            }
        }
        Ok(())
    }

    fn tokenize(mut self) -> Result<Vec<Token>, JsError> {
        let mut tokens = Vec::new();
        let mut regex_allowed = true;
        loop {
            self.skip_whitespace_and_comments()?;
            let start = self.pos;
            let line = self.line;
            let column = self.column;
            let Some(ch) = self.peek() else {
                tokens.push(Token {
                    kind: TokenKind::Eof,
                    span: Span::positioned(start, start, line, column),
                    line,
                    column,
                });
                break;
            };
            let kind = if ch.is_ascii_digit()
                || (ch == '.' && self.peek_second().is_some_and(|c| c.is_ascii_digit()))
            {
                self.lex_number()?
            } else if ch == '\'' || ch == '"' {
                self.lex_string()?
            } else if ch == '`' {
                self.lex_template()?
            } else if ch == '/' && regex_allowed {
                self.lex_regex()?
            } else if ch == '#' {
                self.bump();
                let name_start = self.pos;
                while self.peek().is_some_and(is_ident_continue) {
                    self.bump();
                }
                if self.pos == name_start {
                    return Err(self.error("invalid private name"));
                }
                TokenKind::PrivateName(self.source[name_start..self.pos].to_string())
            } else if is_ident_start(ch) {
                self.lex_ident_or_keyword()
            } else {
                self.lex_punct()?
            };
            regex_allowed = regex_allowed_after(&kind);
            tokens.push(Token {
                kind,
                span: Span::positioned(start, self.pos, line, column),
                line,
                column,
            });
        }
        Ok(tokens)
    }

    fn lex_number(&mut self) -> Result<TokenKind, JsError> {
        let start = self.pos;
        if self.peek() == Some('0')
            && let Some(prefix) = self.peek_second()
        {
            let radix = match prefix {
                'x' | 'X' => Some(16),
                'b' | 'B' => Some(2),
                'o' | 'O' => Some(8),
                _ => None,
            };
            if let Some(radix) = radix {
                self.bump();
                self.bump();
                let digits_start = self.pos;
                let mut value = 0.0_f64;
                let mut bigint_value: Option<i128> = Some(0);
                while let Some(ch) = self.peek() {
                    if let Some(d) = ch.to_digit(radix) {
                        value = value * f64::from(radix) + f64::from(d);
                        if let Some(current) = bigint_value {
                            bigint_value = current
                                .checked_mul(i128::from(radix))
                                .and_then(|v| v.checked_add(i128::from(d)));
                        }
                        self.bump();
                    } else {
                        break;
                    }
                }
                if self.pos == digits_start {
                    return Err(self.error("invalid numeric literal: expected digits after prefix"));
                }
                if self.peek() == Some('n') {
                    self.bump();
                    if self.peek().is_some_and(is_ident_start) {
                        return Err(self.error("invalid numeric literal"));
                    }
                    let Some(value) = bigint_value else {
                        return Err(self.error("BigInt literal is too large"));
                    };
                    return Ok(TokenKind::BigInt(value));
                }
                if self.peek().is_some_and(is_ident_start) {
                    return Err(self.error("invalid numeric literal"));
                }
                return Ok(TokenKind::Number(value));
            }
        }
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.bump();
        }
        if self.peek() == Some('n') {
            self.bump();
            if self.peek().is_some_and(is_ident_start) {
                return Err(self.error("invalid numeric literal"));
            }
            let text = &self.source[start..self.pos - 1];
            let value = text
                .parse::<i128>()
                .map_err(|_| self.error("BigInt literal is too large"))?;
            return Ok(TokenKind::BigInt(value));
        }
        if self.peek() == Some('.') {
            self.bump();
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.bump();
            }
        }
        if matches!(self.peek(), Some('e') | Some('E')) {
            self.bump();
            if matches!(self.peek(), Some('+') | Some('-')) {
                self.bump();
            }
            let exp_start = self.pos;
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.bump();
            }
            if self.pos == exp_start {
                return Err(self.error("invalid numeric literal: expected exponent digits"));
            }
        }
        if self.peek().is_some_and(is_ident_start) {
            return Err(self.error("invalid numeric literal"));
        }
        let text = &self.source[start..self.pos];
        match text.parse::<f64>() {
            Ok(n) => Ok(TokenKind::Number(n)),
            Err(_) => Err(self.error("invalid numeric literal")),
        }
    }

    fn lex_escape_into(
        &mut self,
        out: &mut String,
        start_line: usize,
        start_col: usize,
    ) -> Result<(), JsError> {
        let Some(esc) = self.bump() else {
            return Err(self.error_at(start_line, start_col, "unterminated escape sequence"));
        };
        match esc {
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'b' => out.push('\u{0008}'),
            'f' => out.push('\u{000C}'),
            'v' => out.push('\u{000B}'),
            '0' => out.push('\0'),
            '\\' => out.push('\\'),
            '\'' => out.push('\''),
            '"' => out.push('"'),
            '`' => out.push('`'),
            '$' => out.push('$'),
            '\n' => {}
            '\r' => {
                if self.peek() == Some('\n') {
                    self.bump();
                }
            }
            'x' => {
                let value = self.lex_hex_digits(2)?;
                out.push(char::from_u32(value).unwrap_or('\u{FFFD}'));
            }
            'u' => {
                let first = self.lex_hex_digits(4)?;
                if (0xD800..=0xDBFF).contains(&first) {
                    if self.peek() == Some('\\') && self.peek_second() == Some('u') {
                        self.bump();
                        self.bump();
                        let second = self.lex_hex_digits(4)?;
                        if (0xDC00..=0xDFFF).contains(&second) {
                            let combined = 0x10000 + ((first - 0xD800) << 10) + (second - 0xDC00);
                            out.push(char::from_u32(combined).unwrap_or('\u{FFFD}'));
                        } else {
                            out.push('\u{FFFD}');
                        }
                    } else {
                        out.push('\u{FFFD}');
                    }
                } else {
                    out.push(char::from_u32(first).unwrap_or('\u{FFFD}'));
                }
            }
            other => out.push(other),
        }
        Ok(())
    }

    fn lex_string(&mut self) -> Result<TokenKind, JsError> {
        let start_line = self.line;
        let start_col = self.column;
        let quote = self.bump().unwrap_or('"');
        let mut out = String::new();
        loop {
            let Some(ch) = self.bump() else {
                return Err(self.error_at(start_line, start_col, "unterminated string literal"));
            };
            if ch == quote {
                return Ok(TokenKind::String(out));
            }
            if ch == '\n' || ch == '\r' {
                return Err(self.error_at(start_line, start_col, "unterminated string literal"));
            }
            if ch == '\\' {
                self.lex_escape_into(&mut out, start_line, start_col)?;
            } else {
                out.push(ch);
            }
        }
    }

    fn lex_template(&mut self) -> Result<TokenKind, JsError> {
        let start_line = self.line;
        let start_col = self.column;
        self.bump(); // opening backtick
        let mut quasis = Vec::new();
        let mut raws = Vec::new();
        let mut exprs = Vec::new();
        let mut current = String::new();
        let mut current_raw = String::new();
        loop {
            let char_start = self.pos;
            let Some(ch) = self.bump() else {
                return Err(self.error_at(start_line, start_col, "unterminated template literal"));
            };
            match ch {
                '`' => {
                    quasis.push(current);
                    raws.push(current_raw);
                    return Ok(TokenKind::Template {
                        quasis,
                        raws,
                        exprs,
                    });
                }
                '\\' => {
                    self.lex_escape_into(&mut current, start_line, start_col)?;
                    current_raw.push_str(&self.source[char_start..self.pos]);
                }
                '$' if self.peek() == Some('{') => {
                    self.bump();
                    quasis.push(std::mem::take(&mut current));
                    raws.push(std::mem::take(&mut current_raw));
                    let expr_line = self.line;
                    let expr_column = self.column;
                    let expr_start = self.pos;
                    self.scan_template_expression(start_line, start_col)?;
                    let expr_end = self.pos.saturating_sub(1);
                    exprs.push(TemplateExprSource {
                        source: self.source[expr_start..expr_end].to_string(),
                        line: expr_line,
                        column: expr_column,
                    });
                }
                other => {
                    current.push(other);
                    current_raw.push(other);
                }
            }
        }
    }

    /// Consumes characters up to and including the closing `}` of a `${...}`.
    fn scan_template_expression(
        &mut self,
        template_line: usize,
        template_col: usize,
    ) -> Result<(), JsError> {
        let mut depth = 0usize;
        loop {
            let Some(ch) = self.bump() else {
                return Err(self.error_at(
                    template_line,
                    template_col,
                    "unterminated template expression",
                ));
            };
            match ch {
                '{' => depth += 1,
                '}' => {
                    if depth == 0 {
                        return Ok(());
                    }
                    depth -= 1;
                }
                '\'' | '"' => {
                    let quote = ch;
                    loop {
                        let Some(inner) = self.bump() else {
                            return Err(self.error_at(
                                template_line,
                                template_col,
                                "unterminated string in template expression",
                            ));
                        };
                        if inner == '\\' {
                            self.bump();
                        } else if inner == quote {
                            break;
                        }
                    }
                }
                '`' => {
                    self.skip_nested_template(template_line, template_col)?;
                }
                '/' if self.peek() == Some('/') => {
                    while let Some(c) = self.peek() {
                        if c == '\n' {
                            break;
                        }
                        self.bump();
                    }
                }
                '/' if self.peek() == Some('*') => {
                    self.bump();
                    let mut closed = false;
                    while let Some(c) = self.bump() {
                        if c == '*' && self.peek() == Some('/') {
                            self.bump();
                            closed = true;
                            break;
                        }
                    }
                    if !closed {
                        return Err(self.error_at(
                            template_line,
                            template_col,
                            "unterminated comment in template expression",
                        ));
                    }
                }
                _ => {}
            }
        }
    }

    fn skip_nested_template(
        &mut self,
        template_line: usize,
        template_col: usize,
    ) -> Result<(), JsError> {
        loop {
            let Some(ch) = self.bump() else {
                return Err(self.error_at(
                    template_line,
                    template_col,
                    "unterminated nested template literal",
                ));
            };
            match ch {
                '\\' => {
                    self.bump();
                }
                '`' => return Ok(()),
                '$' if self.peek() == Some('{') => {
                    self.bump();
                    self.scan_template_expression(template_line, template_col)?;
                }
                _ => {}
            }
        }
    }

    fn lex_regex(&mut self) -> Result<TokenKind, JsError> {
        let start_line = self.line;
        let start_col = self.column;
        self.bump(); // opening slash
        let mut pattern = String::new();
        let mut in_class = false;
        loop {
            let Some(ch) = self.bump() else {
                return Err(self.error_at(
                    start_line,
                    start_col,
                    "unterminated regular expression literal",
                ));
            };
            match ch {
                '\n' | '\r' => {
                    return Err(self.error_at(
                        start_line,
                        start_col,
                        "unterminated regular expression literal",
                    ));
                }
                '\\' => {
                    let Some(next) = self.bump() else {
                        return Err(self.error_at(
                            start_line,
                            start_col,
                            "unterminated regular expression literal",
                        ));
                    };
                    if next == '\n' || next == '\r' {
                        return Err(self.error_at(
                            start_line,
                            start_col,
                            "unterminated regular expression literal",
                        ));
                    }
                    pattern.push('\\');
                    pattern.push(next);
                }
                '[' => {
                    in_class = true;
                    pattern.push(ch);
                }
                ']' => {
                    in_class = false;
                    pattern.push(ch);
                }
                '/' if !in_class => break,
                other => pattern.push(other),
            }
        }
        let mut flags = String::new();
        while let Some(ch) = self.peek() {
            if is_ident_continue(ch) {
                flags.push(ch);
                self.bump();
            } else {
                break;
            }
        }
        Ok(TokenKind::RegExp { pattern, flags })
    }

    fn lex_hex_digits(&mut self, count: usize) -> Result<u32, JsError> {
        let mut value = 0u32;
        for _ in 0..count {
            let Some(ch) = self.peek() else {
                return Err(self.error("invalid escape sequence: expected hexadecimal digits"));
            };
            let Some(digit) = ch.to_digit(16) else {
                return Err(self.error("invalid escape sequence: expected hexadecimal digits"));
            };
            self.bump();
            value = value * 16 + digit;
        }
        Ok(value)
    }

    fn lex_ident_or_keyword(&mut self) -> TokenKind {
        let start = self.pos;
        while let Some(ch) = self.peek() {
            if is_ident_continue(ch) {
                self.bump();
            } else {
                break;
            }
        }
        let text = &self.source[start..self.pos];
        match Keyword::from_str(text) {
            Some(kw) => TokenKind::Keyword(kw),
            None => TokenKind::Ident(text.to_string()),
        }
    }

    fn lex_punct(&mut self) -> Result<TokenKind, JsError> {
        let ch = self.peek().unwrap_or('\0');
        let next = self.peek_second();
        let third = self.peek_at(2);
        let (punct, len) = match (ch, next, third) {
            ('>', Some('>'), Some('>')) => {
                if self.source[self.pos + 3..].starts_with('=') {
                    (Punct::UshrAssign, 4)
                } else {
                    (Punct::Ushr, 3)
                }
            }
            ('>', Some('>'), Some('=')) => (Punct::ShrAssign, 3),
            ('<', Some('<'), Some('=')) => (Punct::ShlAssign, 3),
            ('*', Some('*'), Some('=')) => (Punct::StarStarAssign, 3),
            ('=', Some('='), Some('=')) => (Punct::EqEqEq, 3),
            ('!', Some('='), Some('=')) => (Punct::NotEqEq, 3),
            ('>', Some('>'), _) => (Punct::Shr, 2),
            ('<', Some('<'), _) => (Punct::Shl, 2),
            ('*', Some('*'), _) => (Punct::StarStar, 2),
            ('.', Some('.'), Some('.')) => (Punct::Ellipsis, 3),
            ('=', Some('>'), _) => (Punct::Arrow, 2),
            ('=', Some('='), _) => (Punct::EqEq, 2),
            ('!', Some('='), _) => (Punct::NotEq, 2),
            ('+', Some('+'), _) => (Punct::PlusPlus, 2),
            ('-', Some('-'), _) => (Punct::MinusMinus, 2),
            ('+', Some('='), _) => (Punct::PlusAssign, 2),
            ('-', Some('='), _) => (Punct::MinusAssign, 2),
            ('*', Some('='), _) => (Punct::StarAssign, 2),
            ('/', Some('='), _) => (Punct::SlashAssign, 2),
            ('%', Some('='), _) => (Punct::PercentAssign, 2),
            ('&', Some('='), _) => (Punct::AmpAssign, 2),
            ('|', Some('='), _) => (Punct::PipeAssign, 2),
            ('^', Some('='), _) => (Punct::CaretAssign, 2),
            ('<', Some('='), _) => (Punct::Le, 2),
            ('>', Some('='), _) => (Punct::Ge, 2),
            ('&', Some('&'), _) => (Punct::AndAnd, 2),
            ('|', Some('|'), _) => (Punct::OrOr, 2),
            ('?', Some('?'), _) => (Punct::QuestionQuestion, 2),
            ('?', Some('.'), Some(c)) if !c.is_ascii_digit() => (Punct::QuestionDot, 2),
            _ => {
                let single = match ch {
                    '(' => Punct::LParen,
                    ')' => Punct::RParen,
                    '{' => Punct::LBrace,
                    '}' => Punct::RBrace,
                    '[' => Punct::LBracket,
                    ']' => Punct::RBracket,
                    ';' => Punct::Semicolon,
                    ',' => Punct::Comma,
                    '.' => Punct::Dot,
                    ':' => Punct::Colon,
                    '?' => Punct::Question,
                    '+' => Punct::Plus,
                    '-' => Punct::Minus,
                    '*' => Punct::Star,
                    '/' => Punct::Slash,
                    '%' => Punct::Percent,
                    '&' => Punct::Amp,
                    '|' => Punct::Pipe,
                    '^' => Punct::Caret,
                    '~' => Punct::Tilde,
                    '=' => Punct::Assign,
                    '<' => Punct::Lt,
                    '>' => Punct::Gt,
                    '!' => Punct::Bang,
                    other => {
                        return Err(self.error(format!("unexpected character `{other}`")));
                    }
                };
                (single, 1)
            }
        };
        for _ in 0..len {
            self.bump();
        }
        Ok(TokenKind::Punct(punct))
    }
}

fn regex_allowed_after(kind: &TokenKind) -> bool {
    !matches!(
        kind,
        TokenKind::Number(_)
            | TokenKind::BigInt(_)
            | TokenKind::String(_)
            | TokenKind::Template { .. }
            | TokenKind::RegExp { .. }
            | TokenKind::Ident(_)
            | TokenKind::PrivateName(_)
            | TokenKind::Keyword(
                Keyword::True | Keyword::False | Keyword::Null | Keyword::This | Keyword::Super
            )
            | TokenKind::Punct(
                Punct::RParen
                    | Punct::RBracket
                    | Punct::RBrace
                    | Punct::PlusPlus
                    | Punct::MinusMinus
            )
    )
}

fn is_ident_start(ch: char) -> bool {
    ch == '_' || ch == '$' || ch.is_alphabetic()
}

fn is_ident_continue(ch: char) -> bool {
    ch == '_' || ch == '$' || ch.is_alphanumeric()
}

/// Tokenises `source`, returning tokens ending with [`TokenKind::Eof`].
pub fn tokenize(source: &str, filename: &str) -> Result<Vec<Token>, JsError> {
    Lexer::new(source, filename).tokenize()
}
