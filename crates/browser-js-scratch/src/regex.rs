//! Backtracking regular-expression engine.
//!
//! Supported syntax: literals, `.`, `^`, `$`, character classes (`[...]`,
//! ranges, negation, `\d \D \w \W \s \S`), escapes (`\n`, `\r`, `\t`, `\xHH`,
//! `\uHHHH`, `\u{...}`), capturing, named capturing `(?<name>...)`,
//! non-capturing groups, alternation `|`, backreferences (`\1`, `\k<name>`),
//! lookahead/lookbehind (`(?=)`, `(?! )`, `(?<=)`, `(?<! )`), and greedy/lazy
//! quantifiers (`* + ? {m} {m,} {m,n}`). Flags: `g`, `i`, `m`, `s`, `u`, `y`,
//! `d`. Unicode property escapes (`\p{...}`) are rejected at compile time.

use std::rc::Rc;

/// Result of a successful match; all indices are Unicode scalar indices.
type NamedCapture = (Rc<str>, Option<(usize, usize)>);

#[derive(Debug, Clone)]
pub(crate) struct RegexMatch {
    pub start: usize,
    pub end: usize,
    pub captures: Vec<Option<(usize, usize)>>,
    pub named: Vec<NamedCapture>,
}

#[derive(Debug, Clone)]
pub(crate) struct Regex {
    root: Node,
    ignore_case: bool,
    multiline: bool,
    pub dot_all: bool,
    pub unicode: bool,
    pub sticky: bool,
    pub has_indices: bool,
    group_count: usize,
    group_names: Vec<Option<Rc<str>>>,
}

#[derive(Debug, Clone)]
enum Node {
    Empty,
    Char(char),
    Any,
    Class(CharClass),
    Start,
    End,
    WordBoundary(bool),
    Seq(Vec<Node>),
    Alt(Vec<Node>),
    Group {
        index: Option<usize>,
        body: Box<Node>,
    },
    Backref(usize),
    NamedBackref(Rc<str>),
    Lookahead {
        positive: bool,
        body: Box<Node>,
    },
    Lookbehind {
        positive: bool,
        body: Box<Node>,
    },
    Repeat {
        node: Box<Node>,
        min: usize,
        max: Option<usize>,
        greedy: bool,
    },
}

#[derive(Debug, Clone)]
struct CharClass {
    negated: bool,
    items: Vec<ClassItem>,
}

#[derive(Debug, Clone)]
enum ClassItem {
    Char(char),
    Range(char, char),
    Digit,
    NotDigit,
    Word,
    NotWord,
    Space,
    NotSpace,
}

impl CharClass {
    fn matches(&self, ch: char, ignore_case: bool) -> bool {
        let matched = self.items.iter().any(|item| match item {
            ClassItem::Char(c) => chars_equal(*c, ch, ignore_case),
            ClassItem::Range(a, b) => {
                if ignore_case {
                    let lower = ch.to_lowercase().next().unwrap_or(ch);
                    let a_lower = a.to_lowercase().next().unwrap_or(*a);
                    let b_lower = b.to_lowercase().next().unwrap_or(*b);
                    lower >= a_lower && lower <= b_lower
                } else {
                    ch >= *a && ch <= *b
                }
            }
            ClassItem::Digit => ch.is_ascii_digit(),
            ClassItem::NotDigit => !ch.is_ascii_digit(),
            ClassItem::Word => is_word_char(ch),
            ClassItem::NotWord => !is_word_char(ch),
            ClassItem::Space => ch.is_whitespace(),
            ClassItem::NotSpace => !ch.is_whitespace(),
        });
        if self.negated { !matched } else { matched }
    }
}

fn is_word_char(ch: char) -> bool {
    ch == '_' || ch.is_alphanumeric()
}

fn chars_equal(a: char, b: char, ignore_case: bool) -> bool {
    if a == b {
        return true;
    }
    if !ignore_case {
        return false;
    }
    a.to_lowercase().eq(b.to_lowercase())
}

struct Parser {
    chars: Vec<char>,
    pos: usize,
    groups: usize,
    group_names: Vec<Option<Rc<str>>>,
    unicode: bool,
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += 1;
        Some(ch)
    }

    fn parse_alternation(&mut self) -> Result<Node, String> {
        let mut branches = vec![self.parse_sequence()?];
        while self.peek() == Some('|') {
            self.bump();
            branches.push(self.parse_sequence()?);
        }
        if branches.len() == 1 {
            Ok(branches.remove(0))
        } else {
            Ok(Node::Alt(branches))
        }
    }

    fn parse_sequence(&mut self) -> Result<Node, String> {
        let mut items = Vec::new();
        while let Some(ch) = self.peek() {
            if ch == '|' || ch == ')' {
                break;
            }
            items.push(self.parse_term()?);
        }
        if items.is_empty() {
            Ok(Node::Empty)
        } else if items.len() == 1 {
            Ok(items.remove(0))
        } else {
            Ok(Node::Seq(items))
        }
    }

    fn parse_term(&mut self) -> Result<Node, String> {
        let atom = self.parse_atom()?;
        let Some(ch) = self.peek() else {
            return Ok(atom);
        };
        let (min, max) = match ch {
            '*' => {
                self.bump();
                (0, None)
            }
            '+' => {
                self.bump();
                (1, None)
            }
            '?' => {
                self.bump();
                (0, Some(1))
            }
            '{' => match self.try_parse_braced_quantifier()? {
                Some(bounds) => bounds,
                None => return Ok(atom),
            },
            _ => return Ok(atom),
        };
        let greedy = if self.peek() == Some('?') {
            self.bump();
            false
        } else {
            true
        };
        Ok(Node::Repeat {
            node: Box::new(atom),
            min,
            max,
            greedy,
        })
    }

    fn try_parse_braced_quantifier(&mut self) -> Result<Option<(usize, Option<usize>)>, String> {
        let saved = self.pos;
        self.bump(); // '{'
        let mut min_text = String::new();
        while let Some(ch) = self.peek() {
            if ch.is_ascii_digit() {
                min_text.push(ch);
                self.bump();
            } else {
                break;
            }
        }
        if min_text.is_empty() {
            self.pos = saved;
            return Ok(None);
        }
        let min: usize = min_text
            .parse()
            .map_err(|_| "invalid quantifier".to_string())?;
        let max = match self.peek() {
            Some('}') => {
                self.bump();
                Some(min)
            }
            Some(',') => {
                self.bump();
                let mut max_text = String::new();
                while let Some(ch) = self.peek() {
                    if ch.is_ascii_digit() {
                        max_text.push(ch);
                        self.bump();
                    } else {
                        break;
                    }
                }
                if self.peek() != Some('}') {
                    self.pos = saved;
                    return Ok(None);
                }
                self.bump();
                if max_text.is_empty() {
                    None
                } else {
                    let value: usize = max_text
                        .parse()
                        .map_err(|_| "invalid quantifier".to_string())?;
                    if value < min {
                        return Err("numbers out of order in {} quantifier".to_string());
                    }
                    Some(value)
                }
            }
            _ => {
                self.pos = saved;
                return Ok(None);
            }
        };
        Ok(Some((min, max)))
    }

    fn parse_atom(&mut self) -> Result<Node, String> {
        let Some(ch) = self.bump() else {
            return Ok(Node::Empty);
        };
        match ch {
            '.' => Ok(Node::Any),
            '^' => Ok(Node::Start),
            '$' => Ok(Node::End),
            '(' => {
                if self.peek() == Some('?') {
                    self.bump();
                    match self.peek() {
                        Some(':') => {
                            self.bump();
                            let body = self.parse_alternation()?;
                            if self.bump() != Some(')') {
                                return Err("unterminated group".to_string());
                            }
                            Ok(Node::Group {
                                index: None,
                                body: Box::new(body),
                            })
                        }
                        Some('=') => {
                            self.bump();
                            let body = self.parse_alternation()?;
                            if self.bump() != Some(')') {
                                return Err("unterminated lookahead".to_string());
                            }
                            Ok(Node::Lookahead {
                                positive: true,
                                body: Box::new(body),
                            })
                        }
                        Some('!') => {
                            self.bump();
                            let body = self.parse_alternation()?;
                            if self.bump() != Some(')') {
                                return Err("unterminated lookahead".to_string());
                            }
                            Ok(Node::Lookahead {
                                positive: false,
                                body: Box::new(body),
                            })
                        }
                        Some('<') => {
                            self.bump();
                            match self.peek() {
                                Some('=') => {
                                    self.bump();
                                    let body = self.parse_alternation()?;
                                    if self.bump() != Some(')') {
                                        return Err("unterminated lookbehind".to_string());
                                    }
                                    Ok(Node::Lookbehind {
                                        positive: true,
                                        body: Box::new(body),
                                    })
                                }
                                Some('!') => {
                                    self.bump();
                                    let body = self.parse_alternation()?;
                                    if self.bump() != Some(')') {
                                        return Err("unterminated lookbehind".to_string());
                                    }
                                    Ok(Node::Lookbehind {
                                        positive: false,
                                        body: Box::new(body),
                                    })
                                }
                                _ => {
                                    let mut name = String::new();
                                    loop {
                                        match self.bump() {
                                            Some('>') => break,
                                            Some(c) if c != ')' => name.push(c),
                                            _ => return Err("unterminated group name".to_string()),
                                        }
                                    }
                                    if name.is_empty() {
                                        return Err("invalid group name".to_string());
                                    }
                                    self.groups += 1;
                                    let index = self.groups;
                                    if self.group_names.len() <= index {
                                        self.group_names.resize(index + 1, None);
                                    }
                                    self.group_names[index] = Some(Rc::from(name.as_str()));
                                    let body = self.parse_alternation()?;
                                    if self.bump() != Some(')') {
                                        return Err("unterminated group".to_string());
                                    }
                                    Ok(Node::Group {
                                        index: Some(index),
                                        body: Box::new(body),
                                    })
                                }
                            }
                        }
                        _ => Err("unsupported regex group construct".to_string()),
                    }
                } else {
                    self.groups += 1;
                    let index = self.groups;
                    if self.group_names.len() <= index {
                        self.group_names.resize(index + 1, None);
                    }
                    let body = self.parse_alternation()?;
                    if self.bump() != Some(')') {
                        return Err("unterminated group".to_string());
                    }
                    Ok(Node::Group {
                        index: Some(index),
                        body: Box::new(body),
                    })
                }
            }
            '[' => self.parse_class(),
            '\\' => self.parse_escape(),
            '*' | '+' | '?' => Err("nothing to repeat".to_string()),
            ')' => Err("unmatched ')'".to_string()),
            other => Ok(Node::Char(other)),
        }
    }

    fn parse_hex_digits(&mut self, count: usize) -> Result<char, String> {
        let mut value = 0u32;
        for _ in 0..count {
            let Some(ch) = self.bump() else {
                return Err("invalid hexadecimal escape".to_string());
            };
            let Some(digit) = ch.to_digit(16) else {
                return Err("invalid hexadecimal escape".to_string());
            };
            value = value * 16 + digit;
        }
        char::from_u32(value).ok_or_else(|| "invalid Unicode escape".to_string())
    }

    fn parse_unicode_escape(&mut self) -> Result<char, String> {
        if self.unicode && self.peek() == Some('{') {
            self.bump();
            let mut value = 0u32;
            let mut digits = 0usize;
            loop {
                match self.bump() {
                    Some('}') => break,
                    Some(ch) => {
                        let Some(digit) = ch.to_digit(16) else {
                            return Err("invalid Unicode escape".to_string());
                        };
                        value = value
                            .checked_mul(16)
                            .and_then(|v| v.checked_add(digit))
                            .ok_or_else(|| "Unicode escape out of range".to_string())?;
                        digits += 1;
                    }
                    None => return Err("unterminated Unicode escape".to_string()),
                }
            }
            if digits == 0 {
                return Err("invalid Unicode escape".to_string());
            }
            return char::from_u32(value).ok_or_else(|| "Unicode escape out of range".to_string());
        }
        self.parse_hex_digits(4)
    }

    fn parse_escape(&mut self) -> Result<Node, String> {
        let Some(ch) = self.bump() else {
            return Err("trailing backslash in regular expression".to_string());
        };
        match ch {
            'd' => Ok(Node::Class(CharClass {
                negated: false,
                items: vec![ClassItem::Digit],
            })),
            'D' => Ok(Node::Class(CharClass {
                negated: false,
                items: vec![ClassItem::NotDigit],
            })),
            'w' => Ok(Node::Class(CharClass {
                negated: false,
                items: vec![ClassItem::Word],
            })),
            'W' => Ok(Node::Class(CharClass {
                negated: false,
                items: vec![ClassItem::NotWord],
            })),
            's' => Ok(Node::Class(CharClass {
                negated: false,
                items: vec![ClassItem::Space],
            })),
            'S' => Ok(Node::Class(CharClass {
                negated: false,
                items: vec![ClassItem::NotSpace],
            })),
            'b' => Ok(Node::WordBoundary(true)),
            'B' => Ok(Node::WordBoundary(false)),
            'n' => Ok(Node::Char('\n')),
            'r' => Ok(Node::Char('\r')),
            't' => Ok(Node::Char('\t')),
            'f' => Ok(Node::Char('\u{000C}')),
            'v' => Ok(Node::Char('\u{000B}')),
            '0' => Ok(Node::Char('\0')),
            'x' => Ok(Node::Char(self.parse_hex_digits(2)?)),
            'u' => Ok(Node::Char(self.parse_unicode_escape()?)),
            'p' | 'P' => Err("Unicode property escapes are not supported".to_string()),
            'k' => {
                if self.peek() != Some('<') {
                    return Err("invalid named backreference".to_string());
                }
                self.bump();
                let mut name = String::new();
                loop {
                    match self.bump() {
                        Some('>') => break,
                        Some(c) => name.push(c),
                        None => return Err("unterminated named backreference".to_string()),
                    }
                }
                if name.is_empty() {
                    return Err("invalid named backreference".to_string());
                }
                Ok(Node::NamedBackref(Rc::from(name.as_str())))
            }
            '1'..='9' => {
                let mut number = ch.to_digit(10).unwrap_or(0) as usize;
                while let Some(next) = self.peek() {
                    if let Some(digit) = next.to_digit(10) {
                        number = number.saturating_mul(10).saturating_add(digit as usize);
                        self.bump();
                    } else {
                        break;
                    }
                }
                Ok(Node::Backref(number))
            }
            other => Ok(Node::Char(other)),
        }
    }

    fn parse_class(&mut self) -> Result<Node, String> {
        let negated = if self.peek() == Some('^') {
            self.bump();
            true
        } else {
            false
        };
        let mut items = Vec::new();
        let mut first = true;
        loop {
            let Some(ch) = self.peek() else {
                return Err("unterminated character class".to_string());
            };
            if ch == ']' && !first {
                self.bump();
                break;
            }
            first = false;
            let item = self.parse_class_atom()?;
            if let ClassItem::Char(start) = item {
                if self.peek() == Some('-') {
                    let saved = self.pos;
                    self.bump();
                    if self.peek() == Some(']') {
                        self.pos = saved;
                        items.push(ClassItem::Char(start));
                    } else {
                        let end_item = self.parse_class_atom()?;
                        match end_item {
                            ClassItem::Char(end) => {
                                if end < start {
                                    return Err("range out of order in character class".to_string());
                                }
                                items.push(ClassItem::Range(start, end));
                            }
                            other => {
                                items.push(ClassItem::Char(start));
                                items.push(ClassItem::Char('-'));
                                items.push(other);
                            }
                        }
                    }
                } else {
                    items.push(ClassItem::Char(start));
                }
            } else {
                items.push(item);
            }
        }
        Ok(Node::Class(CharClass { negated, items }))
    }

    fn parse_class_atom(&mut self) -> Result<ClassItem, String> {
        let Some(ch) = self.bump() else {
            return Err("unterminated character class".to_string());
        };
        if ch != '\\' {
            return Ok(ClassItem::Char(ch));
        }
        let Some(esc) = self.bump() else {
            return Err("trailing backslash in character class".to_string());
        };
        Ok(match esc {
            'd' => ClassItem::Digit,
            'D' => ClassItem::NotDigit,
            'w' => ClassItem::Word,
            'W' => ClassItem::NotWord,
            's' => ClassItem::Space,
            'S' => ClassItem::NotSpace,
            'n' => ClassItem::Char('\n'),
            'r' => ClassItem::Char('\r'),
            't' => ClassItem::Char('\t'),
            'f' => ClassItem::Char('\u{000C}'),
            'v' => ClassItem::Char('\u{000B}'),
            'b' => ClassItem::Char('\u{0008}'),
            '0' => ClassItem::Char('\0'),
            'x' => ClassItem::Char(self.parse_hex_digits(2)?),
            'u' => ClassItem::Char(self.parse_unicode_escape()?),
            'p' | 'P' => return Err("Unicode property escapes are not supported".to_string()),
            other => ClassItem::Char(other),
        })
    }
}

#[derive(Clone)]
struct State {
    pos: usize,
    caps: Vec<Option<(usize, usize)>>,
}

struct Matcher<'a> {
    input: &'a [char],
    ignore_case: bool,
    multiline: bool,
    dot_all: bool,
    group_names: &'a [Option<Rc<str>>],
    steps: usize,
    limit: usize,
}

impl Matcher<'_> {
    fn eval(&mut self, node: &Node, state: State, out: &mut Vec<State>) -> bool {
        self.steps += 1;
        if self.steps > self.limit {
            return false;
        }
        match node {
            Node::Empty => out.push(state),
            Node::Char(expected) => {
                if let Some(&ch) = self.input.get(state.pos)
                    && chars_equal(*expected, ch, self.ignore_case)
                {
                    out.push(State {
                        pos: state.pos + 1,
                        caps: state.caps,
                    });
                }
            }
            Node::Any => {
                if let Some(&ch) = self.input.get(state.pos)
                    && (self.dot_all || (ch != '\n' && ch != '\r'))
                {
                    out.push(State {
                        pos: state.pos + 1,
                        caps: state.caps,
                    });
                }
            }
            Node::Class(class) => {
                if let Some(&ch) = self.input.get(state.pos)
                    && class.matches(ch, self.ignore_case)
                {
                    out.push(State {
                        pos: state.pos + 1,
                        caps: state.caps,
                    });
                }
            }
            Node::Start => {
                let at_start = state.pos == 0
                    || (self.multiline
                        && state
                            .pos
                            .checked_sub(1)
                            .and_then(|i| self.input.get(i))
                            .is_some_and(|&c| c == '\n'));
                if at_start {
                    out.push(state);
                }
            }
            Node::End => {
                let at_end = state.pos == self.input.len()
                    || (self.multiline && self.input.get(state.pos) == Some(&'\n'));
                if at_end {
                    out.push(state);
                }
            }
            Node::WordBoundary(want_boundary) => {
                let before = state
                    .pos
                    .checked_sub(1)
                    .and_then(|i| self.input.get(i))
                    .is_some_and(|&c| is_word_char(c));
                let after = self.input.get(state.pos).is_some_and(|&c| is_word_char(c));
                if (before != after) == *want_boundary {
                    out.push(state);
                }
            }
            Node::Seq(items) => {
                let mut states = vec![state];
                for item in items {
                    let mut next = Vec::new();
                    for st in states {
                        if !self.eval(item, st, &mut next) {
                            return false;
                        }
                    }
                    states = next;
                    if states.is_empty() {
                        break;
                    }
                }
                out.extend(states);
            }
            Node::Alt(branches) => {
                for branch in branches {
                    if !self.eval(branch, state.clone(), out) {
                        return false;
                    }
                }
            }
            Node::Group { index, body } => {
                let start = state.pos;
                let mut inner = Vec::new();
                if !self.eval(body, state, &mut inner) {
                    return false;
                }
                for mut st in inner {
                    if let Some(index) = index
                        && let Some(slot) = st.caps.get_mut(*index)
                    {
                        *slot = Some((start, st.pos));
                    }
                    out.push(st);
                }
            }
            Node::Backref(index) => {
                let capture = state.caps.get(*index).copied().flatten();
                self.match_backref(capture, state, out);
            }
            Node::NamedBackref(name) => {
                let index = self
                    .group_names
                    .iter()
                    .position(|entry| entry.as_deref() == Some(name.as_ref()));
                let capture = index.and_then(|index| state.caps.get(index).copied().flatten());
                self.match_backref(capture, state, out);
            }
            Node::Lookahead { positive, body } => {
                let mut inner = Vec::new();
                if !self.eval(body, state.clone(), &mut inner) {
                    return false;
                }
                if *positive {
                    if let Some(first) = inner.into_iter().next() {
                        out.push(State {
                            pos: state.pos,
                            caps: first.caps,
                        });
                    }
                } else if inner.is_empty() {
                    out.push(state);
                }
            }
            Node::Lookbehind { positive, body } => {
                let mut matched: Option<State> = None;
                for start in (0..=state.pos).rev() {
                    let mut inner = Vec::new();
                    let probe = State {
                        pos: start,
                        caps: state.caps.clone(),
                    };
                    if !self.eval(body, probe, &mut inner) {
                        return false;
                    }
                    if let Some(found) = inner.into_iter().find(|st| st.pos == state.pos) {
                        matched = Some(found);
                        break;
                    }
                }
                if *positive {
                    if let Some(found) = matched {
                        out.push(State {
                            pos: state.pos,
                            caps: found.caps,
                        });
                    }
                } else if matched.is_none() {
                    out.push(state);
                }
            }
            Node::Repeat {
                node,
                min,
                max,
                greedy,
            } => {
                if !self.repeat(node, *min, *max, *greedy, 0, state, out) {
                    return false;
                }
            }
        }
        true
    }

    fn match_backref(&self, capture: Option<(usize, usize)>, state: State, out: &mut Vec<State>) {
        let Some((start, end)) = capture else {
            out.push(state);
            return;
        };
        let length = end.saturating_sub(start);
        if state.pos + length > self.input.len() {
            return;
        }
        for offset in 0..length {
            let Some(&expected) = self.input.get(start + offset) else {
                return;
            };
            let Some(&actual) = self.input.get(state.pos + offset) else {
                return;
            };
            if !chars_equal(expected, actual, self.ignore_case) {
                return;
            }
        }
        out.push(State {
            pos: state.pos + length,
            caps: state.caps,
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn repeat(
        &mut self,
        node: &Node,
        min: usize,
        max: Option<usize>,
        greedy: bool,
        count: usize,
        state: State,
        out: &mut Vec<State>,
    ) -> bool {
        let can_more = max.is_none_or(|m| count < m);
        if greedy {
            if can_more {
                let mut next = Vec::new();
                if !self.eval(node, state.clone(), &mut next) {
                    return false;
                }
                for st in next {
                    let zero_width = st.pos == state.pos;
                    if zero_width && count >= min {
                        continue;
                    }
                    if !self.repeat(node, min, max, greedy, count + 1, st, out) {
                        return false;
                    }
                }
            }
            if count >= min {
                out.push(state);
            }
        } else {
            if count >= min {
                out.push(state.clone());
            }
            if can_more {
                let mut next = Vec::new();
                if !self.eval(node, state.clone(), &mut next) {
                    return false;
                }
                for st in next {
                    let zero_width = st.pos == state.pos;
                    if zero_width && count >= min {
                        continue;
                    }
                    if !self.repeat(node, min, max, greedy, count + 1, st, out) {
                        return false;
                    }
                }
            }
        }
        true
    }
}

/// Compiles a pattern with flags; returns a descriptive error string on failure.
pub(crate) fn compile(pattern: &str, flags: &str) -> Result<Regex, String> {
    let mut ignore_case = false;
    let mut multiline = false;
    let mut dot_all = false;
    let mut unicode = false;
    let mut sticky = false;
    let mut has_indices = false;
    for flag in flags.chars() {
        match flag {
            'g' => {}
            'i' => ignore_case = true,
            'm' => multiline = true,
            's' => dot_all = true,
            'u' => unicode = true,
            'y' => sticky = true,
            'd' => has_indices = true,
            other => return Err(format!("unsupported regular expression flag `{other}`")),
        }
    }
    let mut parser = Parser {
        chars: pattern.chars().collect(),
        pos: 0,
        groups: 0,
        group_names: vec![None],
        unicode,
    };
    let root = parser.parse_alternation()?;
    if parser.pos != parser.chars.len() {
        return Err("unexpected `)` in regular expression".to_string());
    }
    Ok(Regex {
        root,
        ignore_case,
        multiline,
        dot_all,
        unicode,
        sticky,
        has_indices,
        group_count: parser.groups,
        group_names: parser.group_names,
    })
}

impl Regex {
    /// Searches for the first match at or after `start` (Unicode scalar index).
    pub fn find(&self, input: &str, start: usize) -> Option<RegexMatch> {
        let chars: Vec<char> = input.chars().collect();
        if start > chars.len() {
            return None;
        }
        let positions: Box<dyn Iterator<Item = usize>> = if self.sticky {
            Box::new(std::iter::once(start))
        } else {
            Box::new(start..=chars.len())
        };
        for position in positions {
            let mut matcher = Matcher {
                input: &chars,
                ignore_case: self.ignore_case,
                multiline: self.multiline,
                dot_all: self.dot_all,
                group_names: &self.group_names,
                steps: 0,
                limit: 200_000,
            };
            let mut results = Vec::new();
            let state = State {
                pos: position,
                caps: vec![None; self.group_count + 1],
            };
            if !matcher.eval(&self.root, state, &mut results) {
                return None;
            }
            if let Some(mut result) = results.into_iter().next() {
                result.caps[0] = Some((position, result.pos));
                let named = self
                    .group_names
                    .iter()
                    .enumerate()
                    .skip(1)
                    .filter_map(|(index, name)| {
                        name.as_ref().map(|name| {
                            (Rc::clone(name), result.caps.get(index).copied().flatten())
                        })
                    })
                    .collect();
                return Some(RegexMatch {
                    start: position,
                    end: result.pos,
                    captures: result.caps,
                    named,
                });
            }
        }
        None
    }
}
