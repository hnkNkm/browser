//! CSS selector parsing, specificity and DOM matching.
//!
//! Selectors are parsed into a typed AST and matched right-to-left against a
//! [`DomTree`]. Errors are recovered per complex selector: invalid selectors
//! are dropped from a list without discarding the valid ones.

use browser_common::NodeId;
use browser_dom::{DomTree, NodeData, NodeFlags};

use crate::error::CssError;
use crate::style::PseudoElement;
use crate::tokenizer::{Token, tokenize};
use crate::values::{split_commas, trim_ws};

/// Selector specificity `(id, class/attr/pseudo-class, type/pseudo-element)`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Specificity {
    pub id: u32,
    pub class: u32,
    pub tag: u32,
}

impl Specificity {
    pub const ZERO: Self = Self {
        id: 0,
        class: 0,
        tag: 0,
    };
}

impl std::ops::Add for Specificity {
    type Output = Self;
    fn add(self, rhs: Self) -> Self {
        Self {
            id: self.id.saturating_add(rhs.id),
            class: self.class.saturating_add(rhs.class),
            tag: self.tag.saturating_add(rhs.tag),
        }
    }
}

/// A parsed selector list (`a, b > c`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SelectorList {
    pub selectors: Vec<ComplexSelector>,
}

impl SelectorList {
    pub fn is_empty(&self) -> bool {
        self.selectors.is_empty()
    }

    /// Maximum specificity across the list.
    pub fn max_specificity(&self) -> Specificity {
        self.selectors
            .iter()
            .map(|s| s.specificity)
            .max()
            .unwrap_or(Specificity::ZERO)
    }
}

/// Combinator between two compound selectors.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Combinator {
    Descendant,
    Child,
    NextSibling,
    SubsequentSibling,
}

/// A complex selector: compounds left-to-right with combining combinators.
#[derive(Clone, Debug, PartialEq)]
pub struct ComplexSelector {
    pub compounds: Vec<CompoundSelector>,
    /// `combinators[i]` connects `compounds[i]` to `compounds[i + 1]`.
    pub combinators: Vec<Combinator>,
    pub pseudo_element: Option<PseudoElement>,
    pub specificity: Specificity,
}

/// Type selector part of a compound.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TypeSelector {
    Universal,
    Tag(String),
}

/// Attribute selector operator.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AttrOp {
    Equals,
    Includes,
    DashMatch,
    Prefix,
    Suffix,
    Substring,
}

/// Attribute selector `[name op value i]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttrSelector {
    pub name: String,
    pub op: Option<AttrOp>,
    pub value: Option<String>,
    pub case_insensitive: bool,
    /// Explicit `s` flag: force case-sensitive comparison even for attributes
    /// that are case-insensitive by default in HTML.
    pub case_sensitive: bool,
}

/// `:nth-child(An+B)` formula.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Nth {
    pub a: i32,
    pub b: i32,
}

impl Nth {
    /// Whether 1-based index `index` matches `An+B` for some `n >= 0`.
    pub fn matches(&self, index: i32) -> bool {
        if self.a == 0 {
            index == self.b
        } else {
            let diff = index - self.b;
            if self.a > 0 {
                diff >= 0 && diff % self.a == 0
            } else {
                diff <= 0 && diff % self.a == 0
            }
        }
    }
}

/// Supported pseudo-classes; unknown ones never match.
#[derive(Clone, Debug, PartialEq)]
pub enum PseudoClass {
    Hover,
    Active,
    Focus,
    FocusVisible,
    Link,
    Visited,
    AnyLink,
    FirstChild,
    LastChild,
    OnlyChild,
    FirstOfType,
    LastOfType,
    OnlyOfType,
    NthChild(Nth),
    NthLastChild(Nth),
    NthOfType(Nth),
    NthLastOfType(Nth),
    Not(SelectorList),
    Is(SelectorList),
    Where(SelectorList),
    Root,
    Checked,
    Disabled,
    Enabled,
    Empty,
    Target,
    Unknown(String),
}

/// One compound selector (e.g. `div#main.foo[data-x]:hover`).
#[derive(Clone, Debug, PartialEq)]
pub struct CompoundSelector {
    pub type_selector: Option<TypeSelector>,
    pub id: Option<String>,
    pub classes: Vec<String>,
    pub attrs: Vec<AttrSelector>,
    pub pseudos: Vec<PseudoClass>,
}

impl CompoundSelector {
    fn new() -> Self {
        Self {
            type_selector: None,
            id: None,
            classes: Vec::new(),
            attrs: Vec::new(),
            pseudos: Vec::new(),
        }
    }
}

/// Rightmost key used to bucket selectors for fast candidate lookup.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SelectorKey {
    Id(String),
    Class(String),
    Tag(String),
    Universal,
}

impl ComplexSelector {
    /// The bucket key for this selector: the strongest simple selector in the
    /// rightmost compound (id > class > tag > universal).
    pub fn rightmost_key(&self) -> SelectorKey {
        if let Some(compound) = self.compounds.last() {
            if let Some(id) = &compound.id {
                return SelectorKey::Id(id.clone());
            }
            if let Some(class) = compound.classes.first() {
                return SelectorKey::Class(class.clone());
            }
            if let Some(TypeSelector::Tag(tag)) = &compound.type_selector {
                return SelectorKey::Tag(tag.to_ascii_lowercase());
            }
        }
        SelectorKey::Universal
    }
}

/// Parse a selector list from source text.
///
/// Lenient: invalid complex selectors are skipped; returns an error only when
/// no valid selector remains.
pub fn parse_selector_list(input: &str) -> Result<SelectorList, CssError> {
    let toks = tokenize(input);
    parse_selector_list_tokens(&toks)
}

/// Parse a selector list from a token slice (which must end with `Eof` or be
/// bounded by the caller; trailing tokens are ignored).
pub fn parse_selector_list_tokens(toks: &[Token]) -> Result<SelectorList, CssError> {
    let mut list = SelectorList::default();
    for part in split_commas(toks) {
        if part
            .iter()
            .all(|t| matches!(t, Token::Eof) || t.is_whitespace())
        {
            continue;
        }
        if let Some(sel) = parse_complex_selector(part) {
            list.selectors.push(sel);
        }
    }
    if list.selectors.is_empty() {
        Err(CssError::new("invalid selector"))
    } else {
        Ok(list)
    }
}

fn parse_complex_selector(toks: &[Token]) -> Option<ComplexSelector> {
    let mut p = SelParser { toks, pos: 0 };
    let mut_sel = p.parse_complex()?;
    p.skip_ws();
    if p.peek().is_some() {
        return None;
    }
    Some(mut_sel)
}

struct SelParser<'a> {
    toks: &'a [Token],
    pos: usize,
}

impl<'a> SelParser<'a> {
    fn peek(&self) -> Option<&Token> {
        self.toks.get(self.pos)
    }

    fn bump(&mut self) -> Option<&Token> {
        let t = self.toks.get(self.pos)?;
        self.pos += 1;
        Some(t)
    }

    fn skip_ws(&mut self) -> bool {
        let mut saw = false;
        while matches!(self.peek(), Some(Token::Whitespace)) {
            saw = true;
            self.pos += 1;
        }
        saw
    }

    fn parse_complex(&mut self) -> Option<ComplexSelector> {
        let mut compounds = Vec::new();
        let mut combinators = Vec::new();
        let mut specificities = Vec::new();
        let mut pseudo_element = None;
        loop {
            self.skip_ws();
            let (compound, spec, pe) = self.parse_compound()?;
            compounds.push(compound);
            specificities.push(spec);
            if let Some(pe) = pe {
                pseudo_element = Some(pe);
                // Pseudo-elements may only appear at the end of a selector.
                self.skip_ws();
                if self.peek().is_some() {
                    return None;
                }
                break;
            }
            let saw_ws = self.skip_ws();
            let comb = match self.peek() {
                None => break,
                Some(Token::Delim('>')) => {
                    self.bump();
                    Some(Combinator::Child)
                }
                Some(Token::Delim('+')) => {
                    self.bump();
                    Some(Combinator::NextSibling)
                }
                Some(Token::Delim('~')) => {
                    self.bump();
                    Some(Combinator::SubsequentSibling)
                }
                Some(_) if saw_ws => Some(Combinator::Descendant),
                Some(_) => return None,
            };
            let comb = comb?;
            self.skip_ws();
            combinators.push(comb);
        }
        if compounds.is_empty() {
            return None;
        }
        let mut specificity = Specificity::ZERO;
        for s in specificities {
            specificity = specificity + s;
        }
        if pseudo_element.is_some() {
            specificity.tag = specificity.tag.saturating_add(1);
        }
        Some(ComplexSelector {
            compounds,
            combinators,
            pseudo_element,
            specificity,
        })
    }

    fn parse_compound(&mut self) -> Option<(CompoundSelector, Specificity, Option<PseudoElement>)> {
        let mut compound = CompoundSelector::new();
        let mut spec = Specificity::ZERO;
        let mut pseudo_element = None;

        // Optional type selector or universal, or `*|`.
        match self.peek() {
            Some(Token::Ident(tag)) => {
                let tag = tag.clone();
                self.bump();
                compound.type_selector = Some(TypeSelector::Tag(tag));
                spec.tag = spec.tag.saturating_add(1);
            }
            Some(Token::Delim('*')) => {
                self.bump();
                compound.type_selector = Some(TypeSelector::Universal);
            }
            _ => {}
        }

        let mut any = compound.type_selector.is_some();
        loop {
            match self.peek() {
                Some(Token::Hash(h)) => {
                    let h = h.clone();
                    self.bump();
                    if compound.id.is_some() {
                        // Multiple ids allowed by parser; last wins for matching.
                    }
                    compound.id = Some(h);
                    spec.id = spec.id.saturating_add(1);
                    any = true;
                }
                Some(Token::Delim('.')) => {
                    self.bump();
                    let name = self.take_ident()?;
                    compound.classes.push(name);
                    spec.class = spec.class.saturating_add(1);
                    any = true;
                }
                Some(Token::LBracket) => {
                    self.bump();
                    let attr = self.parse_attr()?;
                    compound.attrs.push(attr);
                    spec.class = spec.class.saturating_add(1);
                    any = true;
                }
                Some(Token::Colon) => {
                    self.bump();
                    let double = matches!(self.peek(), Some(Token::Colon));
                    if double {
                        self.bump();
                    }
                    if double {
                        let name = self.take_ident()?;
                        match name.to_ascii_lowercase().as_str() {
                            "before" => pseudo_element = Some(PseudoElement::Before),
                            "after" => pseudo_element = Some(PseudoElement::After),
                            _ => return None,
                        }
                        any = true;
                        // Pseudo-element ends compound.
                        break;
                    }
                    // Functional pseudo or simple pseudo-class.
                    match self.peek().cloned() {
                        Some(Token::Ident(name)) => {
                            self.bump();
                            match name.to_ascii_lowercase().as_str() {
                                "before" => {
                                    pseudo_element = Some(PseudoElement::Before);
                                    any = true;
                                    break;
                                }
                                "after" => {
                                    pseudo_element = Some(PseudoElement::After);
                                    any = true;
                                    break;
                                }
                                _ => {
                                    let pc = simple_pseudo_class(&name)?;
                                    spec = spec + pseudo_specificity(&pc);
                                    compound.pseudos.push(pc);
                                }
                            }
                        }
                        Some(Token::Function(name)) => {
                            self.bump();
                            let args = self.take_function_args()?;
                            let (pc, pspec) = self.parse_functional_pseudo(&name, &args)?;
                            spec = spec + pspec;
                            compound.pseudos.push(pc);
                        }
                        _ => return None,
                    }
                    any = true;
                }
                _ => break,
            }
        }
        if !any {
            return None;
        }
        Some((compound, spec, pseudo_element))
    }

    fn take_ident(&mut self) -> Option<String> {
        match self.bump()? {
            Token::Ident(s) => Some(s.clone()),
            _ => None,
        }
    }

    /// Consume tokens until the closing `)` of the current function.
    fn take_function_args(&mut self) -> Option<Vec<Token>> {
        let mut depth = 1i32;
        let mut out = Vec::new();
        while let Some(t) = self.bump() {
            match t {
                Token::RParen => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(out);
                    }
                    out.push(t.clone());
                }
                Token::LParen | Token::Function(_) => {
                    depth += 1;
                    out.push(t.clone());
                }
                Token::Eof => return None,
                _ => out.push(t.clone()),
            }
        }
        None
    }

    fn parse_functional_pseudo(
        &self,
        name: &str,
        args: &[Token],
    ) -> Option<(PseudoClass, Specificity)> {
        let lname = name.to_ascii_lowercase();
        match lname.as_str() {
            "not" | "is" | "where" => {
                let list = parse_selector_list_tokens(args).ok()?;
                let max = list.max_specificity();
                let spec = if lname == "where" {
                    Specificity::ZERO
                } else {
                    max
                };
                let pc = match lname.as_str() {
                    "not" => PseudoClass::Not(list),
                    "is" => PseudoClass::Is(list),
                    _ => PseudoClass::Where(list),
                };
                Some((pc, spec))
            }
            "nth-child" | "nth-last-child" | "nth-of-type" | "nth-last-of-type" => {
                // Strip an optional `of <selector>` (unsupported for matching; reject).
                let nth = parse_nth(args)?;
                let pc = match lname.as_str() {
                    "nth-child" => PseudoClass::NthChild(nth),
                    "nth-last-child" => PseudoClass::NthLastChild(nth),
                    "nth-of-type" => PseudoClass::NthOfType(nth),
                    _ => PseudoClass::NthLastOfType(nth),
                };
                Some((
                    pc,
                    Specificity {
                        id: 0,
                        class: 1,
                        tag: 0,
                    },
                ))
            }
            _ => Some((PseudoClass::Unknown(lname), Specificity::ZERO)),
        }
    }

    fn parse_attr(&mut self) -> Option<AttrSelector> {
        self.skip_ws();
        let name = self.take_ident()?;
        self.skip_ws();
        let mut case_insensitive = false;
        let mut case_sensitive = false;
        let (op, value) = if matches!(self.peek(), Some(Token::RBracket)) {
            self.bump();
            return Some(AttrSelector {
                name,
                op: None,
                value: None,
                case_insensitive: false,
                case_sensitive: false,
            });
        } else {
            let op = match self.bump()? {
                Token::Delim('=') => AttrOp::Equals,
                Token::Delim('~') => {
                    if matches!(self.bump()?, Token::Delim('=')) {
                        AttrOp::Includes
                    } else {
                        return None;
                    }
                }
                Token::Delim('|') => {
                    if matches!(self.bump()?, Token::Delim('=')) {
                        AttrOp::DashMatch
                    } else {
                        return None;
                    }
                }
                Token::Delim('^') => {
                    if matches!(self.bump()?, Token::Delim('=')) {
                        AttrOp::Prefix
                    } else {
                        return None;
                    }
                }
                Token::Delim('$') => {
                    if matches!(self.bump()?, Token::Delim('=')) {
                        AttrOp::Suffix
                    } else {
                        return None;
                    }
                }
                Token::Delim('*') => {
                    if matches!(self.bump()?, Token::Delim('=')) {
                        AttrOp::Substring
                    } else {
                        return None;
                    }
                }
                _ => return None,
            };
            self.skip_ws();
            let value = match self.bump()? {
                Token::Ident(s) | Token::String(s) => s.clone(),
                Token::Number(n) => {
                    if *n == n.trunc() {
                        format!("{}", *n as i64)
                    } else {
                        format!("{n}")
                    }
                }
                _ => return None,
            };
            let mut saw_flag = false;
            loop {
                self.skip_ws();
                match self.peek() {
                    Some(Token::RBracket) => {
                        self.bump();
                        break;
                    }
                    Some(Token::Ident(flag)) => {
                        let flag = flag.to_ascii_lowercase();
                        match flag.as_str() {
                            "i" => case_insensitive = true,
                            "s" => case_sensitive = true,
                            _ => return None,
                        }
                        self.bump();
                        saw_flag = true;
                    }
                    _ => return None,
                }
            }
            let _ = saw_flag;
            (Some(op), Some(value))
        };
        Some(AttrSelector {
            name,
            op,
            value,
            case_insensitive,
            case_sensitive,
        })
    }
}

fn simple_pseudo_class(name: &str) -> Option<PseudoClass> {
    let lower = name.to_ascii_lowercase();
    Some(match lower.as_str() {
        "hover" => PseudoClass::Hover,
        "active" => PseudoClass::Active,
        "focus" => PseudoClass::Focus,
        "focus-visible" => PseudoClass::FocusVisible,
        "link" => PseudoClass::Link,
        "visited" => PseudoClass::Visited,
        "any-link" => PseudoClass::AnyLink,
        "first-child" => PseudoClass::FirstChild,
        "last-child" => PseudoClass::LastChild,
        "only-child" => PseudoClass::OnlyChild,
        "first-of-type" => PseudoClass::FirstOfType,
        "last-of-type" => PseudoClass::LastOfType,
        "only-of-type" => PseudoClass::OnlyOfType,
        "root" => PseudoClass::Root,
        "checked" => PseudoClass::Checked,
        "disabled" => PseudoClass::Disabled,
        "enabled" => PseudoClass::Enabled,
        "empty" => PseudoClass::Empty,
        "target" => PseudoClass::Target,
        _ => PseudoClass::Unknown(lower),
    })
}

fn pseudo_specificity(pc: &PseudoClass) -> Specificity {
    match pc {
        PseudoClass::Where(_) => Specificity::ZERO,
        PseudoClass::Not(list) | PseudoClass::Is(list) => list.max_specificity(),
        PseudoClass::Unknown(_) => Specificity::ZERO,
        _ => Specificity {
            id: 0,
            class: 1,
            tag: 0,
        },
    }
}

/// Parse an `An+B` expression.
pub fn parse_nth(toks: &[Token]) -> Option<Nth> {
    let toks = trim_ws(toks);
    if toks.is_empty() {
        return None;
    }
    // Reject `of <selector>`.
    if toks
        .iter()
        .any(|t| matches!(t, Token::Ident(s) if s.eq_ignore_ascii_case("of")))
    {
        return None;
    }
    let mut s = String::new();
    for t in toks {
        match t {
            Token::Whitespace => {}
            Token::Ident(v) => s.push_str(&v.to_ascii_lowercase()),
            Token::Dimension(n, u) => {
                if *n == n.trunc() {
                    s.push_str(&format!("{}", *n as i64));
                } else {
                    return None;
                }
                s.push_str(&u.to_ascii_lowercase());
            }
            Token::Number(n) => {
                if *n != n.trunc() {
                    return None;
                }
                let v = *n as i64;
                if v >= 0 && !s.is_empty() && !s.ends_with('n') {
                    // Whitespace-separated positive B, e.g. `2n 1` is invalid CSS
                    // but tolerating `2n + 1` already concatenates cleanly.
                }
                if v >= 0
                    && !s.is_empty()
                    && !s.ends_with('n')
                    && !s.ends_with('+')
                    && !s.ends_with('-')
                {
                    // e.g. "2n" "1" -> invalid; reject to be spec-like.
                    return None;
                }
                if v < 0 {
                    s.push_str(&format!("{v}"));
                } else {
                    if !s.is_empty() && !s.ends_with('n') && !s.ends_with('+') && !s.ends_with('-')
                    {
                        return None;
                    }
                    s.push_str(&format!("{v}"));
                }
            }
            Token::Delim('+') => s.push('+'),
            Token::Delim('-') => s.push('-'),
            _ => return None,
        }
    }
    parse_anb_str(&s)
}

fn parse_anb_str(s: &str) -> Option<Nth> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    if s == "odd" {
        return Some(Nth { a: 2, b: 1 });
    }
    if s == "even" {
        return Some(Nth { a: 2, b: 0 });
    }
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut sign = 1i32;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        if bytes[i] == b'-' {
            sign = -1;
        }
        i += 1;
    }
    let num_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    let has_n = i < bytes.len() && bytes[i] == b'n';
    if !has_n {
        if i != bytes.len() || i == num_start {
            return None;
        }
        let b = sign * s[num_start..i].parse::<i32>().ok()?;
        return Some(Nth { a: 0, b });
    }
    let a = if i == num_start {
        sign
    } else {
        sign * s[num_start..i].parse::<i32>().ok()?
    };
    i += 1; // skip 'n'
    let rest = &s[i..];
    if rest.is_empty() {
        return Some(Nth { a, b: 0 });
    }
    // Optional sign then digits.
    let (b, consumed) = parse_signed_int(rest)?;
    if consumed != rest.len() {
        return None;
    }
    Some(Nth { a, b })
}

fn parse_signed_int(s: &str) -> Option<(i32, usize)> {
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut sign = 1i64;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        if bytes[i] == b'-' {
            sign = -1;
        }
        i += 1;
    }
    let start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == start {
        return None;
    }
    let v: i64 = s[start..i].parse().ok()?;
    let v = sign * v;
    i32::try_from(v).ok().map(|v| (v, i))
}

/// Check whether any selector in `list` matches `node`.
pub fn matches_selector_list(dom: &DomTree, node: NodeId, list: &SelectorList) -> bool {
    list.selectors
        .iter()
        .any(|sel| matches_complex(dom, node, sel))
}

/// Match a single complex selector against an element (pseudo-elements never
/// match the element itself).
pub fn matches_complex(dom: &DomTree, node: NodeId, sel: &ComplexSelector) -> bool {
    if sel.pseudo_element.is_some() {
        return false;
    }
    if !dom.is_element(node) {
        return false;
    }
    match_from(dom, node, sel, sel.compounds.len() - 1)
}

/// Match a complex selector's element part, ignoring any trailing
/// pseudo-element (used to select `::before` / `::after` rules for an element).
pub fn matches_complex_ignoring_pseudo_element(
    dom: &DomTree,
    node: NodeId,
    sel: &ComplexSelector,
) -> bool {
    if sel.compounds.is_empty() || !dom.is_element(node) {
        return false;
    }
    match_from(dom, node, sel, sel.compounds.len() - 1)
}

fn match_from(dom: &DomTree, node: NodeId, sel: &ComplexSelector, idx: usize) -> bool {
    if !matches_compound(dom, node, &sel.compounds[idx]) {
        return false;
    }
    if idx == 0 {
        return true;
    }
    let comb = sel.combinators[idx - 1];
    match comb {
        Combinator::Child => match dom.parent(node) {
            Some(p) if dom.is_element(p) => match_from(dom, p, sel, idx - 1),
            _ => false,
        },
        Combinator::Descendant => {
            let mut cur = dom.parent(node);
            while let Some(p) = cur {
                if dom.is_element(p) && match_from(dom, p, sel, idx - 1) {
                    return true;
                }
                cur = dom.parent(p);
            }
            false
        }
        Combinator::NextSibling => match prev_element_sibling(dom, node) {
            Some(p) => match_from(dom, p, sel, idx - 1),
            None => false,
        },
        Combinator::SubsequentSibling => {
            let mut cur = prev_element_sibling(dom, node);
            while let Some(p) = cur {
                if match_from(dom, p, sel, idx - 1) {
                    return true;
                }
                cur = prev_element_sibling(dom, p);
            }
            false
        }
    }
}

fn prev_element_sibling(dom: &DomTree, node: NodeId) -> Option<NodeId> {
    let mut cur = dom.prev_sibling(node);
    while let Some(n) = cur {
        if dom.is_element(n) {
            return Some(n);
        }
        cur = dom.prev_sibling(n);
    }
    None
}

fn next_element_sibling(dom: &DomTree, node: NodeId) -> Option<NodeId> {
    let mut cur = dom.next_sibling(node);
    while let Some(n) = cur {
        if dom.is_element(n) {
            return Some(n);
        }
        cur = dom.next_sibling(n);
    }
    None
}

fn element_index(dom: &DomTree, node: NodeId) -> Option<(i32, i32)> {
    // Returns (1-based index, total element siblings including self).
    if !dom.is_element(node) {
        return None;
    }
    let parent = dom.parent(node)?;
    let mut index = 0i32;
    let mut total = 0i32;
    for child in dom.children(parent) {
        if dom.is_element(child) {
            total += 1;
            if child == node {
                index = total;
            }
        }
    }
    if index == 0 {
        // Parent may not expose children directly via children(); fall back to sibling walk.
        let mut idx = 1i32;
        let mut cur = node;
        while let Some(prev) = prev_element_sibling(dom, cur) {
            idx += 1;
            cur = prev;
        }
        let mut tot = idx;
        let mut cur = node;
        while let Some(next) = next_element_sibling(dom, cur) {
            tot += 1;
            cur = next;
        }
        return Some((idx, tot));
    }
    Some((index, total))
}

fn type_index(dom: &DomTree, node: NodeId) -> Option<(i32, i32)> {
    let tag = dom.tag_name(node)?;
    let parent = dom.parent(node)?;
    let mut children: Vec<NodeId> = dom.children(parent);
    if children.is_empty() {
        // Fallback using sibling links.
        let mut idx = 1i32;
        let mut cur = node;
        while let Some(prev) = prev_element_sibling(dom, cur) {
            if dom
                .tag_name(prev)
                .is_some_and(|t| t.eq_ignore_ascii_case(tag))
            {
                idx += 1;
            }
            cur = prev;
        }
        let mut tot = idx;
        let mut cur = node;
        while let Some(next) = next_element_sibling(dom, cur) {
            if dom
                .tag_name(next)
                .is_some_and(|t| t.eq_ignore_ascii_case(tag))
            {
                tot += 1;
            }
            cur = next;
        }
        return Some((idx, tot));
    }
    children.retain(|c| {
        dom.tag_name(*c)
            .is_some_and(|t| t.eq_ignore_ascii_case(tag))
    });
    let total = children.len() as i32;
    let mut index = 0i32;
    for (i, c) in children.iter().enumerate() {
        if *c == node {
            index = i as i32 + 1;
        }
    }
    if index == 0 {
        return Some((1, total.max(1)));
    }
    Some((index, total))
}

/// Match a compound selector against an element.
pub fn matches_compound(dom: &DomTree, node: NodeId, compound: &CompoundSelector) -> bool {
    let Some(node_ref) = dom.node(node) else {
        return false;
    };
    let Some(elem) = dom.element_data(node) else {
        return false;
    };
    if let Some(ts) = &compound.type_selector {
        match ts {
            TypeSelector::Universal => {}
            TypeSelector::Tag(tag) => {
                let Some(actual) = dom.tag_name(node) else {
                    return false;
                };
                if !actual.eq_ignore_ascii_case(tag) {
                    return false;
                }
            }
        }
    }
    if let Some(id) = &compound.id {
        let actual = elem
            .id
            .map(|a| dom.resolve(a))
            .or_else(|| dom.get_attribute(node, "id"));
        match actual {
            Some(a) if a == id => {}
            _ => return false,
        }
    }
    for class in &compound.classes {
        let found = elem
            .classes
            .iter()
            .any(|a| dom.resolve(*a) == class.as_str())
            || dom
                .get_attribute(node, "class")
                .is_some_and(|v| v.split_ascii_whitespace().any(|c| c == class));
        if !found {
            return false;
        }
    }
    for attr in &compound.attrs {
        if !matches_attr(dom, node, attr) {
            return false;
        }
    }
    for pc in &compound.pseudos {
        if !matches_pseudo(dom, node, pc, node_ref.flags) {
            return false;
        }
    }
    true
}

fn matches_attr(dom: &DomTree, node: NodeId, attr: &AttrSelector) -> bool {
    let Some(actual) = dom.get_attribute(node, &attr.name) else {
        return false;
    };
    let Some(op) = attr.op else {
        return true;
    };
    let Some(expected) = &attr.value else {
        return false;
    };
    let ci = if attr.case_sensitive {
        false
    } else {
        attr.case_insensitive || html_attr_value_ci(&attr.name)
    };
    let (actual_c, expected_c) = if ci {
        (actual.to_ascii_lowercase(), expected.to_ascii_lowercase())
    } else {
        (actual.to_string(), expected.clone())
    };
    match op {
        AttrOp::Equals => actual_c == expected_c,
        AttrOp::Includes => {
            !expected_c.is_empty()
                && actual_c
                    .split_ascii_whitespace()
                    .any(|part| part == expected_c)
        }
        AttrOp::DashMatch => {
            actual_c == expected_c
                || (actual_c.starts_with(&expected_c)
                    && actual_c.as_bytes().get(expected_c.len()) == Some(&b'-'))
        }
        AttrOp::Prefix => !expected_c.is_empty() && actual_c.starts_with(&expected_c),
        AttrOp::Suffix => !expected_c.is_empty() && actual_c.ends_with(&expected_c),
        AttrOp::Substring => !expected_c.is_empty() && actual_c.contains(&expected_c),
    }
}

fn html_attr_value_ci(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "type"
            | "rel"
            | "method"
            | "dir"
            | "align"
            | "valign"
            | "enctype"
            | "target"
            | "scope"
            | "shape"
            | "clear"
            | "wrap"
            | "autocomplete"
            | "inputmode"
            | "loading"
            | "decoding"
            | "crossorigin"
            | "referrerpolicy"
            | "sizes"
    )
}

fn is_link_element(dom: &DomTree, node: NodeId) -> bool {
    matches!(
        dom.tag_name(node)
            .map(|t| t.to_ascii_lowercase())
            .as_deref(),
        Some("a") | Some("area")
    ) && dom.get_attribute(node, "href").is_some()
}

fn is_form_control(dom: &DomTree, node: NodeId) -> bool {
    matches!(
        dom.tag_name(node)
            .map(|t| t.to_ascii_lowercase())
            .as_deref(),
        Some("input")
            | Some("button")
            | Some("select")
            | Some("textarea")
            | Some("option")
            | Some("optgroup")
            | Some("fieldset")
    )
}

fn is_disabled(dom: &DomTree, node: NodeId) -> bool {
    if !is_form_control(dom, node) {
        return false;
    }
    if dom.get_attribute(node, "disabled").is_some() {
        return true;
    }
    // Disabled fieldset ancestor disables descendants (except its first legend).
    let mut cur = dom.parent(node);
    let mut prev = node;
    while let Some(p) = cur {
        if dom
            .tag_name(p)
            .is_some_and(|t| t.eq_ignore_ascii_case("fieldset"))
            && dom.get_attribute(p, "disabled").is_some()
        {
            let _ = prev;
            return true;
        }
        prev = p;
        cur = dom.parent(p);
    }
    false
}

fn matches_pseudo(dom: &DomTree, node: NodeId, pc: &PseudoClass, flags: NodeFlags) -> bool {
    match pc {
        PseudoClass::Hover => flags.contains(NodeFlags::IS_HOVERED),
        PseudoClass::Active => flags.contains(NodeFlags::IS_ACTIVE),
        PseudoClass::Focus | PseudoClass::FocusVisible => flags.contains(NodeFlags::IS_FOCUSED),
        PseudoClass::Link | PseudoClass::AnyLink => is_link_element(dom, node),
        PseudoClass::Visited => is_link_element(dom, node) && flags.contains(NodeFlags::IS_VISITED),
        PseudoClass::FirstChild => element_index(dom, node).is_some_and(|(i, _)| i == 1),
        PseudoClass::LastChild => element_index(dom, node).is_some_and(|(i, t)| i == t),
        PseudoClass::OnlyChild => element_index(dom, node).is_some_and(|(_, t)| t == 1),
        PseudoClass::FirstOfType => type_index(dom, node).is_some_and(|(i, _)| i == 1),
        PseudoClass::LastOfType => type_index(dom, node).is_some_and(|(i, t)| i == t),
        PseudoClass::OnlyOfType => type_index(dom, node).is_some_and(|(_, t)| t == 1),
        PseudoClass::NthChild(nth) => element_index(dom, node).is_some_and(|(i, _)| nth.matches(i)),
        PseudoClass::NthLastChild(nth) => {
            element_index(dom, node).is_some_and(|(i, t)| nth.matches(t - i + 1))
        }
        PseudoClass::NthOfType(nth) => type_index(dom, node).is_some_and(|(i, _)| nth.matches(i)),
        PseudoClass::NthLastOfType(nth) => {
            type_index(dom, node).is_some_and(|(i, t)| nth.matches(t - i + 1))
        }
        PseudoClass::Not(list) => !matches_selector_list(dom, node, list),
        PseudoClass::Is(list) | PseudoClass::Where(list) => matches_selector_list(dom, node, list),
        PseudoClass::Root => match dom.parent(node) {
            None => true,
            Some(p) => {
                matches!(
                    dom.node(p).map(|n| &n.data),
                    Some(NodeData::Document { .. })
                ) || !dom.is_element(p)
            }
        },
        PseudoClass::Checked => {
            if matches!(
                dom.form_state(node),
                Some(browser_dom::FormControlState::Checkbox { checked: true })
                    | Some(browser_dom::FormControlState::Radio { checked: true, .. })
            ) {
                return true;
            }
            dom.get_attribute(node, "checked").is_some()
                || (dom
                    .tag_name(node)
                    .is_some_and(|t| t.eq_ignore_ascii_case("option"))
                    && dom.get_attribute(node, "selected").is_some())
        }
        PseudoClass::Disabled => is_disabled(dom, node),
        PseudoClass::Enabled => is_form_control(dom, node) && !is_disabled(dom, node),
        PseudoClass::Empty => {
            let mut has_content = false;
            for child in dom.children(node) {
                match dom.node(child).map(|n| &n.data) {
                    Some(NodeData::Element(_)) => {
                        has_content = true;
                        break;
                    }
                    Some(NodeData::Text(t)) if !t.is_empty() => {
                        has_content = true;
                        break;
                    }
                    _ => {}
                }
            }
            !has_content
        }
        PseudoClass::Target => false,
        PseudoClass::Unknown(_) => false,
    }
}

/// Find the first element matching `selector` in document order.
pub fn query_selector(dom: &DomTree, selector: &str) -> Option<NodeId> {
    let Ok(list) = parse_selector_list(selector) else {
        return None;
    };
    dom.descendants(NodeId::ROOT)
        .into_iter()
        .find(|&node| dom.is_element(node) && matches_selector_list(dom, node, &list))
}

/// Find all elements matching `selector` in document order.
pub fn query_selector_all(dom: &DomTree, selector: &str) -> Vec<NodeId> {
    let Ok(list) = parse_selector_list(selector) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for node in dom.descendants(NodeId::ROOT) {
        if dom.is_element(node) && matches_selector_list(dom, node, &list) {
            out.push(node);
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn list(s: &str) -> SelectorList {
        parse_selector_list(s).unwrap()
    }

    #[test]
    fn parse_simple_and_specificity() {
        let l = list("div#main.foo[data-x=\"1\"]:hover");
        assert_eq!(l.selectors.len(), 1);
        let s = &l.selectors[0];
        assert_eq!(
            s.specificity,
            Specificity {
                id: 1,
                class: 3,
                tag: 1
            }
        );
        assert_eq!(s.compounds.len(), 1);
        assert_eq!(s.compounds[0].classes, vec!["foo".to_string()]);
        assert_eq!(s.compounds[0].attrs[0].op, Some(AttrOp::Equals));
        assert_eq!(s.compounds[0].pseudos, vec![PseudoClass::Hover]);
    }

    #[test]
    fn combinators() {
        let l = list("ul > li + li ~ span em");
        let s = &l.selectors[0];
        assert_eq!(s.compounds.len(), 5);
        assert_eq!(
            s.combinators,
            vec![
                Combinator::Child,
                Combinator::NextSibling,
                Combinator::SubsequentSibling,
                Combinator::Descendant,
            ]
        );
        assert_eq!(s.specificity.tag, 5);
    }

    #[test]
    fn pseudo_specificity_rules() {
        let l = list(":where(#a.b) .x");
        assert_eq!(
            l.selectors[0].specificity,
            Specificity {
                id: 0,
                class: 1,
                tag: 0
            }
        );
        let l = list(":is(#a, .b.c)");
        assert_eq!(
            l.selectors[0].specificity,
            Specificity {
                id: 1,
                class: 0,
                tag: 0
            }
        );
        let l = list(":not(div.foo, #bar)");
        assert_eq!(
            l.selectors[0].specificity,
            Specificity {
                id: 1,
                class: 0,
                tag: 0
            }
        );
        let l = list("div::before");
        assert_eq!(
            l.selectors[0].specificity,
            Specificity {
                id: 0,
                class: 0,
                tag: 2
            }
        );
        assert_eq!(l.selectors[0].pseudo_element, Some(PseudoElement::Before));
        let l = list("p:after");
        assert_eq!(l.selectors[0].pseudo_element, Some(PseudoElement::After));
    }

    #[test]
    fn selector_list_recovery() {
        let l = list("div, :::bad, .ok, [broken!, p");
        assert_eq!(l.selectors.len(), 2);
        assert!(parse_selector_list("").is_err());
        assert!(parse_selector_list(",,,").is_err());
    }

    #[test]
    fn attr_ops_and_flags() {
        let l = list("[a][b~=x][c|=en][d^=pre][e$=suf][f*=mid][g=\"V\" i]");
        let c = &l.selectors[0].compounds[0];
        assert_eq!(c.attrs.len(), 7);
        assert_eq!(c.attrs[0].op, None);
        assert_eq!(c.attrs[1].op, Some(AttrOp::Includes));
        assert_eq!(c.attrs[2].op, Some(AttrOp::DashMatch));
        assert_eq!(c.attrs[3].op, Some(AttrOp::Prefix));
        assert_eq!(c.attrs[4].op, Some(AttrOp::Suffix));
        assert_eq!(c.attrs[5].op, Some(AttrOp::Substring));
        assert!(c.attrs[6].case_insensitive);
    }

    #[test]
    fn nth_parsing() {
        let nth = |src: &str| {
            let toks = tokenize(src);
            parse_nth(&toks)
        };
        assert_eq!(nth("odd"), Some(Nth { a: 2, b: 1 }));
        assert_eq!(nth("even"), Some(Nth { a: 2, b: 0 }));
        assert_eq!(nth("3"), Some(Nth { a: 0, b: 3 }));
        assert_eq!(nth("2n+1"), Some(Nth { a: 2, b: 1 }));
        assert_eq!(nth("2n + 1"), Some(Nth { a: 2, b: 1 }));
        assert_eq!(nth("-n+3"), Some(Nth { a: -1, b: 3 }));
        assert_eq!(nth("n-3"), Some(Nth { a: 1, b: -3 }));
        assert_eq!(nth("4n"), Some(Nth { a: 4, b: 0 }));
        assert_eq!(nth("n"), Some(Nth { a: 1, b: 0 }));
        assert_eq!(nth("2n+1 of .x"), None);
        assert_eq_matches();
    }

    fn assert_eq_matches() {
        let odd = Nth { a: 2, b: 1 };
        assert!(odd.matches(1));
        assert!(!odd.matches(2));
        assert!(odd.matches(3));
        let neg = Nth { a: -1, b: 3 };
        assert!(neg.matches(3));
        assert!(neg.matches(2));
        assert!(neg.matches(1));
        assert!(!neg.matches(4));
    }

    #[test]
    fn rightmost_keys() {
        assert_eq!(
            list("#a .b").selectors[0].rightmost_key(),
            SelectorKey::Class("b".into())
        );
        assert_eq!(
            list("div #a.b").selectors[0].rightmost_key(),
            SelectorKey::Id("a".into())
        );
        assert_eq!(
            list(".x div").selectors[0].rightmost_key(),
            SelectorKey::Tag("div".into())
        );
        assert_eq!(
            list("* .x *").selectors[0].rightmost_key(),
            SelectorKey::Universal
        );
    }
}
