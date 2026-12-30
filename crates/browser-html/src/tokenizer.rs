//! Scratch HTML5 tokenizer state machine.
//!
//! States: Data, TagOpen, EndTagOpen, TagName, BeforeAttributeName,
//! AttributeName, AfterAttributeName, BeforeAttributeValue,
//! AttributeValueDoubleQuoted/SingleQuoted/Unquoted, SelfClosingStartTag,
//! MarkupDeclarationOpen, Comment (including `--!>` and bogus comments),
//! Doctype, RawText, RCDATA, ScriptData, PlainText (plus CDATA in foreign
//! content). Tokens are emitted lazily so the tree builder can switch the
//! tokenizer into raw-text / RCDATA / script-data modes when it inserts the
//! corresponding elements.

use crate::entities::decode_into;

/// A tokenizer token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Token {
    Doctype {
        name: String,
        public_id: Option<String>,
        system_id: Option<String>,
        force_quirks: bool,
    },
    StartTag {
        name: String,
        attrs: Vec<(String, String)>,
        self_closing: bool,
    },
    EndTag {
        name: String,
    },
    Comment(String),
    Characters(String),
}

/// Raw-content modes the tree builder can switch the tokenizer into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RawKind {
    RawText,
    RcData,
    ScriptData,
    PlainText,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Data,
    RawText { end_tag: &'static str, rcdata: bool },
    ScriptData { end_tag: &'static str },
    PlainText,
}

fn static_raw_end_tag(end_tag: &str) -> &'static str {
    if end_tag.eq_ignore_ascii_case("script") {
        "script"
    } else if end_tag.eq_ignore_ascii_case("style") {
        "style"
    } else if end_tag.eq_ignore_ascii_case("title") {
        "title"
    } else if end_tag.eq_ignore_ascii_case("textarea") {
        "textarea"
    } else if end_tag.eq_ignore_ascii_case("xmp") {
        "xmp"
    } else if end_tag.eq_ignore_ascii_case("iframe") {
        "iframe"
    } else if end_tag.eq_ignore_ascii_case("noembed") {
        "noembed"
    } else if end_tag.eq_ignore_ascii_case("noframes") {
        "noframes"
    } else if end_tag.eq_ignore_ascii_case("noscript") {
        "noscript"
    } else if end_tag.eq_ignore_ascii_case("plaintext") {
        "plaintext"
    } else {
        "script"
    }
}

/// Streaming HTML tokenizer over a `&str`.
pub(crate) struct Tokenizer<'a> {
    input: &'a str,
    pos: usize,
    state: State,
    foreign: bool,
}

impl<'a> Tokenizer<'a> {
    /// Creates a tokenizer in the Data state.
    pub(crate) fn new(input: &'a str) -> Self {
        Self {
            input,
            pos: 0,
            state: State::Data,
            foreign: false,
        }
    }

    /// Switches the tokenizer into a raw-content state for the next tokens.
    pub(crate) fn set_raw_text(&mut self, end_tag: &str, kind: RawKind) {
        let tag = static_raw_end_tag(end_tag);
        self.state = match kind {
            RawKind::RawText => State::RawText {
                end_tag: tag,
                rcdata: false,
            },
            RawKind::RcData => State::RawText {
                end_tag: tag,
                rcdata: true,
            },
            RawKind::ScriptData => State::ScriptData { end_tag: tag },
            RawKind::PlainText => State::PlainText,
        };
    }

    /// Informs the tokenizer whether the parser is currently in foreign
    /// (SVG/MathML) content, enabling CDATA sections.
    pub(crate) fn set_foreign(&mut self, foreign: bool) {
        self.foreign = foreign;
    }

    fn bytes(&self) -> &'a [u8] {
        self.input.as_bytes()
    }

    fn peek_char(&self) -> Option<char> {
        self.input.get(self.pos..)?.chars().next()
    }

    fn peek_byte(&self) -> Option<u8> {
        self.bytes().get(self.pos).copied()
    }

    fn skip_whitespace(&mut self) {
        while let Some(c) = self.peek_char() {
            if c.is_ascii_whitespace() {
                self.pos += c.len_utf8();
            } else {
                break;
            }
        }
    }

    fn starts_with(&self, pat: &str) -> bool {
        self.input
            .get(self.pos..)
            .is_some_and(|rest| rest.starts_with(pat))
    }

    fn starts_with_ci(&self, pat: &str) -> bool {
        let Some(rest) = self.bytes().get(self.pos..self.pos + pat.len()) else {
            return false;
        };
        rest.eq_ignore_ascii_case(pat.as_bytes())
    }

    /// Returns the next token, or `None` at end of input.
    pub(crate) fn next_token(&mut self) -> Option<Token> {
        loop {
            match self.state {
                State::Data => match self.next_data_token() {
                    Some(tok) => return Some(tok),
                    None => {
                        if self.pos >= self.input.len() {
                            return None;
                        }
                    }
                },
                State::RawText { end_tag, rcdata } => {
                    return self.next_raw_token(end_tag, rcdata);
                }
                State::ScriptData { end_tag } => {
                    return self.next_raw_token(end_tag, false);
                }
                State::PlainText => {
                    if self.pos >= self.input.len() {
                        return None;
                    }
                    let out = self.collect_text(self.pos, self.input.len(), false);
                    self.pos = self.input.len();
                    return Some(Token::Characters(out));
                }
            }
        }
    }

    fn next_data_token(&mut self) -> Option<Token> {
        let mut text = String::new();
        loop {
            let start = self.pos;
            let bytes = self.bytes();
            while self.pos < bytes.len() {
                let b = bytes[self.pos];
                if b == b'<' || b == b'&' || b == b'\r' {
                    break;
                }
                if b < 0x80 {
                    self.pos += 1;
                } else {
                    let ch = self.input[self.pos..].chars().next()?;
                    self.pos += ch.len_utf8();
                }
            }
            if self.pos > start {
                text.push_str(&self.input[start..self.pos]);
            }
            let Some(&b) = self.bytes().get(self.pos) else {
                if text.is_empty() {
                    return None;
                }
                return Some(Token::Characters(text));
            };
            match b {
                b'<' => {
                    if !text.is_empty() {
                        return Some(Token::Characters(text));
                    }
                    match self.consume_less_than() {
                        Some(tok) => return Some(tok),
                        None => continue,
                    }
                }
                b'&' => {
                    let amp = self.pos;
                    let consumed = decode_into(self.input, amp, false, &mut text);
                    if consumed > 0 {
                        self.pos = amp + consumed;
                    } else {
                        text.push('&');
                        self.pos += 1;
                    }
                }
                b'\r' => {
                    self.pos += 1;
                    if self.bytes().get(self.pos) == Some(&b'\n') {
                        self.pos += 1;
                    }
                    text.push('\n');
                }
                other => {
                    // Non-ASCII or unexpected byte at a char boundary.
                    let mut buf = [0u8; 4];
                    let s = (other as char).encode_utf8(&mut buf);
                    let _ = s;
                    let ch = self.input[self.pos..].chars().next()?;
                    text.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }
    }

    /// Handles input starting at `<`, which has already been consumed.
    fn consume_less_than(&mut self) -> Option<Token> {
        self.pos += 1;
        let c = match self.peek_char() {
            Some(c) => c,
            None => return Some(Token::Characters("<".to_string())),
        };
        match c {
            '!' => {
                self.pos += 1;
                self.markup_declaration_open()
            }
            '/' => {
                self.pos += 1;
                self.end_tag_open()
            }
            c if c.is_ascii_alphabetic() => Some(self.parse_tag(false)),
            '?' => Some(self.bogus_comment()),
            _ => Some(Token::Characters("<".to_string())),
        }
    }

    fn end_tag_open(&mut self) -> Option<Token> {
        let Some(c) = self.peek_char() else {
            return Some(Token::Characters("</".to_string()));
        };
        if c.is_ascii_alphabetic() {
            Some(self.parse_tag(true))
        } else if c == '>' {
            self.pos += 1;
            None
        } else {
            Some(self.bogus_comment())
        }
    }

    fn bogus_comment(&mut self) -> Token {
        let start = self.pos;
        while let Some(b) = self.peek_byte() {
            if b == b'>' {
                break;
            }
            if let Some(ch) = self.peek_char() {
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
        let text = self.input.get(start..self.pos).unwrap_or("").to_string();
        if self.peek_byte() == Some(b'>') {
            self.pos += 1;
        }
        Token::Comment(text)
    }

    fn markup_declaration_open(&mut self) -> Option<Token> {
        if self.starts_with("--") {
            self.pos += 2;
            return Some(self.comment());
        }
        if self.starts_with_ci("DOCTYPE") {
            self.pos += 7;
            return Some(self.doctype());
        }
        if self.starts_with("[CDATA[") {
            if self.foreign {
                self.pos += 7;
                return Some(self.cdata());
            }
            return Some(self.bogus_comment());
        }
        if self.pos >= self.input.len() {
            return Some(Token::Comment(String::new()));
        }
        Some(self.bogus_comment())
    }

    fn cdata(&mut self) -> Token {
        let start = self.pos;
        if let Some(rel) = self.input[start..].find("]]>") {
            let end = start + rel;
            let text = self.input[start..end].to_string();
            self.pos = end + 3;
            Token::Characters(text)
        } else {
            let text = self.input[start..].to_string();
            self.pos = self.input.len();
            Token::Characters(text)
        }
    }

    fn comment(&mut self) -> Token {
        if self.starts_with(">") {
            self.pos += 1;
            return Token::Comment(String::new());
        }
        if self.starts_with("->") {
            self.pos += 2;
            return Token::Comment(String::new());
        }
        let start = self.pos;
        let rest = &self.input[start..];
        let end_plain = rest.find("-->").map(|i| (i, 3usize));
        let end_bang = rest.find("--!>").map(|i| (i, 4usize));
        let terminator = match (end_plain, end_bang) {
            (Some(a), Some(b)) => {
                if b.0 < a.0 {
                    Some(b)
                } else {
                    Some(a)
                }
            }
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        match terminator {
            Some((idx, len)) => {
                let text = self.input[start..start + idx].to_string();
                self.pos = start + idx + len;
                Token::Comment(text)
            }
            None => {
                let text = self.input[start..].to_string();
                self.pos = self.input.len();
                Token::Comment(text)
            }
        }
    }

    fn doctype(&mut self) -> Token {
        self.skip_whitespace();
        let mut name = String::new();
        let mut public_id = None;
        let mut system_id = None;
        let mut force_quirks = false;

        if self.pos >= self.input.len() {
            return Token::Doctype {
                name,
                public_id,
                system_id,
                force_quirks: true,
            };
        }
        if self.peek_byte() == Some(b'>') {
            self.pos += 1;
            return Token::Doctype {
                name,
                public_id,
                system_id,
                force_quirks: true,
            };
        }
        while let Some(c) = self.peek_char() {
            if c.is_ascii_whitespace() || c == '>' {
                break;
            }
            name.push(c.to_ascii_lowercase());
            self.pos += c.len_utf8();
        }
        self.skip_whitespace();

        match self.peek_byte() {
            None => {
                force_quirks = true;
            }
            Some(b'>') => {
                self.pos += 1;
            }
            Some(_) => {
                if self.starts_with_ci("PUBLIC") {
                    self.pos += 6;
                    self.skip_whitespace();
                    match self.parse_quoted() {
                        Some(pid) => public_id = Some(pid),
                        None => {
                            force_quirks = true;
                            self.skip_to_doctype_end();
                            return Token::Doctype {
                                name,
                                public_id,
                                system_id,
                                force_quirks,
                            };
                        }
                    }
                    self.skip_whitespace();
                    if matches!(self.peek_byte(), Some(b'"' | b'\'')) {
                        match self.parse_quoted() {
                            Some(sid) => system_id = Some(sid),
                            None => force_quirks = true,
                        }
                    } else if self.peek_byte() != Some(b'>') && self.peek_byte().is_some() {
                        force_quirks = true;
                    }
                    self.skip_whitespace();
                    if self.peek_byte() == Some(b'>') {
                        self.pos += 1;
                    } else if self.peek_byte().is_some() {
                        force_quirks = true;
                        self.skip_to_doctype_end();
                    }
                } else if self.starts_with_ci("SYSTEM") {
                    self.pos += 6;
                    self.skip_whitespace();
                    match self.parse_quoted() {
                        Some(sid) => system_id = Some(sid),
                        None => force_quirks = true,
                    }
                    self.skip_whitespace();
                    if self.peek_byte() == Some(b'>') {
                        self.pos += 1;
                    } else if self.peek_byte().is_some() {
                        force_quirks = true;
                        self.skip_to_doctype_end();
                    }
                } else {
                    force_quirks = true;
                    self.skip_to_doctype_end();
                }
            }
        }

        Token::Doctype {
            name,
            public_id,
            system_id,
            force_quirks,
        }
    }

    fn skip_to_doctype_end(&mut self) {
        while let Some(b) = self.peek_byte() {
            self.pos += 1;
            if b == b'>' {
                break;
            }
        }
    }

    fn parse_quoted(&mut self) -> Option<String> {
        let quote = match self.peek_byte() {
            Some(b'"') => b'"',
            Some(b'\'') => b'\'',
            _ => return None,
        };
        self.pos += 1;
        let mut out = String::new();
        while let Some(b) = self.peek_byte() {
            if b == quote {
                self.pos += 1;
                return Some(out);
            }
            let ch = self.peek_char()?;
            if ch == '\r' {
                self.pos += 1;
                if self.peek_byte() == Some(b'\n') {
                    self.pos += 1;
                }
                out.push('\n');
            } else {
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        Some(out)
    }

    fn parse_tag(&mut self, is_end: bool) -> Token {
        let mut name = String::new();
        while let Some(c) = self.peek_char() {
            if c.is_ascii_whitespace() || c == '/' || c == '>' {
                break;
            }
            name.push(c.to_ascii_lowercase());
            self.pos += c.len_utf8();
        }
        let mut attrs: Vec<(String, String)> = Vec::new();
        let mut self_closing = false;

        'attrs: loop {
            self.skip_whitespace();
            let Some(c) = self.peek_char() else {
                break;
            };
            if c == '>' {
                self.pos += 1;
                break;
            }
            if c == '/' {
                self.pos += 1;
                if self.peek_byte() == Some(b'>') {
                    self.pos += 1;
                    self_closing = true;
                    break;
                }
                continue 'attrs;
            }
            // AttributeName
            let mut attr_name = String::new();
            while let Some(ch) = self.peek_char() {
                if ch.is_ascii_whitespace() || ch == '=' || ch == '/' || ch == '>' {
                    break;
                }
                attr_name.push(ch.to_ascii_lowercase());
                self.pos += ch.len_utf8();
            }
            if attr_name.is_empty() {
                if let Some(ch) = self.peek_char() {
                    self.pos += ch.len_utf8();
                    continue 'attrs;
                }
                break;
            }
            // AfterAttributeName
            self.skip_whitespace();
            let mut value = String::new();
            let mut has_value = false;
            if self.peek_byte() == Some(b'=') {
                has_value = true;
                self.pos += 1;
                self.skip_whitespace();
                match self.peek_byte() {
                    Some(b'"') => {
                        self.pos += 1;
                        self.parse_quoted_attr_value(b'"', &mut value);
                    }
                    Some(b'\'') => {
                        self.pos += 1;
                        self.parse_quoted_attr_value(b'\'', &mut value);
                    }
                    Some(b'>') | None => {}
                    Some(_) => {
                        self.parse_unquoted_attr_value(&mut value);
                    }
                }
            }
            if !attrs.iter().any(|(n, _)| *n == attr_name) {
                attrs.push((attr_name, if has_value { value } else { String::new() }));
            }
        }

        if is_end {
            Token::EndTag { name }
        } else {
            Token::StartTag {
                name,
                attrs,
                self_closing,
            }
        }
    }

    fn parse_quoted_attr_value(&mut self, quote: u8, out: &mut String) {
        while let Some(b) = self.peek_byte() {
            if b == quote {
                self.pos += 1;
                return;
            }
            if b == b'&' {
                let amp = self.pos;
                let consumed = decode_into(self.input, amp, true, out);
                if consumed > 0 {
                    self.pos = amp + consumed;
                    continue;
                }
                out.push('&');
                self.pos += 1;
                continue;
            }
            if b == b'\r' {
                self.pos += 1;
                if self.peek_byte() == Some(b'\n') {
                    self.pos += 1;
                }
                out.push('\n');
                continue;
            }
            let Some(ch) = self.peek_char() else {
                break;
            };
            out.push(ch);
            self.pos += ch.len_utf8();
        }
    }

    fn parse_unquoted_attr_value(&mut self, out: &mut String) {
        while let Some(b) = self.peek_byte() {
            if b == b'>' || b.is_ascii_whitespace() {
                break;
            }
            if b == b'&' {
                let amp = self.pos;
                let consumed = decode_into(self.input, amp, true, out);
                if consumed > 0 {
                    self.pos = amp + consumed;
                    continue;
                }
                out.push('&');
                self.pos += 1;
                continue;
            }
            if b == b'\r' {
                self.pos += 1;
                if self.peek_byte() == Some(b'\n') {
                    self.pos += 1;
                }
                out.push('\n');
                continue;
            }
            let Some(ch) = self.peek_char() else {
                break;
            };
            out.push(ch);
            self.pos += ch.len_utf8();
        }
    }

    fn next_raw_token(&mut self, end_tag: &str, rcdata: bool) -> Option<Token> {
        let start = self.pos;
        if start >= self.input.len() {
            return None;
        }
        let bytes = self.bytes();
        let end_tag_bytes = end_tag.as_bytes();
        let mut search = start;
        let mut found: Option<usize> = None;
        while search < self.input.len() {
            let Some(rel) = self.input[search..].find("</") else {
                break;
            };
            let idx = search + rel;
            let after = idx + 2;
            let name_end = after + end_tag_bytes.len();
            if name_end <= self.input.len()
                && bytes
                    .get(after..name_end)
                    .is_some_and(|candidate| candidate.eq_ignore_ascii_case(end_tag_bytes))
            {
                let next_ok = match bytes.get(name_end) {
                    None => true,
                    Some(&b) => b == b'>' || b == b'/' || b.is_ascii_whitespace(),
                };
                if next_ok {
                    found = Some(idx);
                    break;
                }
            }
            search = idx + 2;
        }

        match found {
            Some(idx) => {
                if idx > start {
                    let out = self.collect_text(start, idx, rcdata);
                    self.pos = idx;
                    Some(Token::Characters(out))
                } else {
                    self.pos = idx;
                    self.state = State::Data;
                    self.next_token()
                }
            }
            None => {
                let out = self.collect_text(start, self.input.len(), rcdata);
                self.pos = self.input.len();
                if out.is_empty() {
                    None
                } else {
                    Some(Token::Characters(out))
                }
            }
        }
    }

    fn collect_text(&self, start: usize, end: usize, rcdata: bool) -> String {
        let Some(slice) = self.input.get(start..end) else {
            return String::new();
        };
        if !slice.bytes().any(|b| b == b'\r' || (rcdata && b == b'&')) {
            return slice.to_owned();
        }
        let mut out = String::with_capacity(slice.len());
        let mut i = start;
        while i < end {
            let Some(ch) = self.input[i..].chars().next() else {
                break;
            };
            if rcdata && ch == '&' {
                let consumed = decode_into(self.input, i, false, &mut out);
                if consumed > 0 {
                    i += consumed;
                    continue;
                }
                out.push('&');
                i += 1;
                continue;
            }
            if ch == '\r' {
                i += 1;
                if self.input.as_bytes().get(i) == Some(&b'\n') {
                    i += 1;
                }
                if i <= end {
                    out.push('\n');
                }
                continue;
            }
            out.push(ch);
            i += ch.len_utf8();
        }
        out
    }
}
