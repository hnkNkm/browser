//! Stylesheet rule-list parser, declaration parser, at-rules, `@supports` and
//! `@layer` handling.
//!
//! Parsing is total: malformed input is recovered at the declaration or rule
//! boundary and never panics.

use browser_common::NodeId;
use browser_dom::DomTree;

use crate::error::CssError;
use crate::media::{
    ContainerQuery, MediaContext, MediaQuery, parse_container_query, parse_media_query_list,
};
use crate::selector::parse_selector_list_tokens;
use crate::tokenizer::{Token, tokenize};
use crate::values::{
    ResolveContext, parse_color_tokens_with_current, parse_length_value, split_commas,
    tokens_to_string, trim_ws,
};

/// Maximum number of style rules kept per stylesheet.
pub const MAX_RULES: usize = 100_000;
/// Maximum nested at-rule depth.
const MAX_AT_DEPTH: usize = 32;

/// Cascade origin of a stylesheet.
///
/// Cascade order (low to high): UA normal < User normal < Author normal <
/// Blocker normal < Author `!important` < Blocker `!important` < User
/// `!important` < UA `!important`. See [`crate::style`] for details.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Default)]
pub enum Origin {
    UserAgent,
    User,
    #[default]
    Author,
    Blocker,
}

/// A single declaration inside a rule or `style` attribute.
#[derive(Clone, Debug, PartialEq)]
pub struct Declaration {
    /// Property name (ASCII-lowercased unless it is a `--custom` property).
    pub name: String,
    /// Raw value tokens (may contain `var()` functions).
    pub value: Vec<Token>,
    /// Whether the declaration had `!important`.
    pub important: bool,
}

/// A style rule with prelude selectors and declarations.
#[derive(Clone, Debug)]
pub struct StyleRule {
    pub selectors: crate::selector::SelectorList,
    pub declarations: Vec<Declaration>,
    pub origin: Origin,
    /// Monotonic order within the owning stylesheet.
    pub source_order: u32,
    /// Cascade layer path (`"base"`, `"base.components"`), or `None` if unlayered.
    pub layer: Option<String>,
    /// `@media` condition wrapping this rule, if any.
    pub media: Option<MediaQuery>,
    /// Enclosing `@container` conditions (outermost to innermost).
    pub container_queries: Vec<ContainerQuery>,
}

/// One source entry from an `@font-face` `src` descriptor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FontFaceSource {
    /// A `url(...)` source with an optional `format(...)` hint.
    Url {
        /// URL as written in the stylesheet (resolved against the sheet base).
        url: String,
        /// Lowercased format hint (`woff`, `woff2`, `truetype`, ...), if any.
        format: Option<String>,
    },
    /// A `local(...)` family name reference.
    Local(String),
}

/// A parsed `@font-face` block.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FontFace {
    pub family: Option<String>,
    pub sources: Vec<FontFaceSource>,
    pub weight: Option<String>,
    pub style: Option<String>,
}

/// Syntax category accepted by a CSS `@property` registration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PropertySyntax {
    Any,
    Color,
    Length,
    LengthPercentage,
    Percentage,
    Number,
    Integer,
    Angle,
}

/// A parsed CSS `@property` registration.
#[derive(Clone, Debug, PartialEq)]
pub struct PropertyRegistration {
    pub name: String,
    pub syntax: PropertySyntax,
    pub inherits: bool,
    pub initial_value: Vec<Token>,
    /// `@media` condition wrapping this registration, if any.
    pub media: Option<MediaQuery>,
}

/// A parsed stylesheet.
#[derive(Clone, Debug, Default)]
pub struct StyleSheet {
    pub origin: Origin,
    pub rules: Vec<StyleRule>,
    /// `(url, media)` pairs from `@import` in source order.
    pub imports: Vec<(String, Option<MediaQuery>)>,
    /// Layer paths in declaration order (preorder: outer layer before nested).
    pub layer_order: Vec<String>,
    /// Parsed `@font-face` descriptors.
    pub font_faces: Vec<FontFace>,
    /// Parsed `@property` registrations in source order.
    pub properties: Vec<PropertyRegistration>,
    /// Base URL of the source stylesheet (used to resolve relative `url()`s).
    pub base_url: Option<String>,
    /// Shadow root scope (`None` = document/light tree stylesheet).
    pub scope: Option<NodeId>,
    /// Non-fatal parse errors encountered.
    pub errors: Vec<CssError>,
}

impl StyleSheet {
    /// `@import` entries `(url, optional media query)` in source order.
    pub fn imports(&self) -> &[(String, Option<MediaQuery>)] {
        &self.imports
    }

    /// Number of style rules.
    pub fn len(&self) -> usize {
        self.rules.len()
    }

    /// Whether the stylesheet has no rules.
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }
}

/// Parse a stylesheet. Never panics; malformed constructs are skipped with
/// error recovery.
pub fn parse_stylesheet_with_base(css: &str, origin: Origin, base_url: Option<&str>) -> StyleSheet {
    let mut sheet = parse_stylesheet(css, origin);
    sheet.base_url = base_url.map(str::to_string);
    sheet
}

pub fn parse_stylesheet(css: &str, origin: Origin) -> StyleSheet {
    let toks = tokenize(css);
    let mut sheet = StyleSheet {
        origin,
        ..StyleSheet::default()
    };
    let mut parser = RuleListParser {
        toks: &toks,
        pos: 0,
        anon_counter: 0,
        containers: Vec::new(),
    };
    parser.parse_rule_list(
        &mut sheet,
        origin,
        None,
        None,
        0,
        &mut |sheet: &mut StyleSheet, name: &str| {
            if !sheet.layer_order.iter().any(|l| l == name) {
                sheet.layer_order.push(name.to_string());
            }
        },
    );
    sheet
}

/// Parse a declaration list (rule block or inline `style` attribute).
pub fn parse_declaration_list(toks: &[Token]) -> Vec<Declaration> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < toks.len() {
        while pos < toks.len()
            && (toks[pos].is_whitespace() || matches!(toks[pos], Token::Semicolon))
        {
            pos += 1;
        }
        if pos >= toks.len() || matches!(toks[pos], Token::Eof | Token::RBrace) {
            break;
        }
        // At-rules inside declaration lists (e.g. @media) are skipped.
        if matches!(toks[pos], Token::AtKeyword(_)) {
            pos = skip_at_rule_in_block(toks, pos);
            continue;
        }
        // Stray block or delimiter: skip a balanced block.
        if matches!(toks[pos], Token::LBrace) {
            pos = skip_balanced(toks, pos, Token::LBrace, Token::RBrace);
            continue;
        }
        if !matches!(toks[pos], Token::Ident(_)) {
            // Skip to next semicolon.
            pos = skip_to_semicolon(toks, pos);
            continue;
        }
        let start = pos;
        pos = skip_to_decl_end(toks, pos);
        let decl_tokens = trim_ws(&toks[start..pos]);
        if pos < toks.len() && matches!(toks[pos], Token::Semicolon) {
            pos += 1;
        }
        if let Some(decl) = build_declaration(decl_tokens) {
            out.push(decl);
        }
    }
    out
}

fn skip_to_semicolon(toks: &[Token], mut pos: usize) -> usize {
    let mut depth = 0i32;
    while pos < toks.len() {
        match &toks[pos] {
            Token::LParen | Token::LBracket | Token::LBrace | Token::Function(_) => depth += 1,
            Token::RParen | Token::RBracket | Token::RBrace => {
                if matches!(toks[pos], Token::RBrace) && depth == 0 {
                    return pos;
                }
                depth = depth.saturating_sub(1);
            }
            Token::Semicolon if depth <= 0 => return pos,
            Token::Eof => return pos,
            _ => {}
        }
        pos += 1;
    }
    pos
}

fn skip_to_decl_end(toks: &[Token], mut pos: usize) -> usize {
    let mut depth = 0i32;
    while pos < toks.len() {
        match &toks[pos] {
            Token::LParen | Token::LBracket | Token::LBrace | Token::Function(_) => depth += 1,
            Token::RParen | Token::RBracket => depth = depth.saturating_sub(1),
            Token::RBrace => {
                if depth <= 0 {
                    return pos;
                }
                depth -= 1;
            }
            Token::Semicolon if depth <= 0 => return pos,
            Token::Eof => return pos,
            _ => {}
        }
        pos += 1;
    }
    pos
}

fn skip_balanced(toks: &[Token], start: usize, open: Token, close: Token) -> usize {
    let mut depth = 0i32;
    let mut pos = start;
    while pos < toks.len() {
        if toks[pos] == open {
            depth += 1;
        } else if toks[pos] == close {
            depth -= 1;
            if depth == 0 {
                return pos + 1;
            }
        } else if matches!(toks[pos], Token::Eof) {
            return pos;
        }
        pos += 1;
    }
    pos
}

fn skip_at_rule_in_block(toks: &[Token], start: usize) -> usize {
    let mut pos = start + 1;
    let mut depth = 0i32;
    while pos < toks.len() {
        match &toks[pos] {
            Token::LParen | Token::LBracket | Token::Function(_) => depth += 1,
            Token::RParen | Token::RBracket => depth = depth.saturating_sub(1),
            Token::LBrace if depth == 0 => {
                return skip_balanced(toks, pos, Token::LBrace, Token::RBrace);
            }
            Token::Semicolon if depth <= 0 => return pos + 1,
            Token::RBrace | Token::Eof if depth <= 0 => return pos,
            _ => {}
        }
        pos += 1;
    }
    pos
}

fn build_declaration(toks: &[Token]) -> Option<Declaration> {
    let toks = trim_ws(toks);
    let Token::Ident(raw_name) = toks.first()? else {
        return None;
    };
    // Must have a colon right after the name.
    let mut idx = 1;
    while matches!(toks.get(idx), Some(Token::Whitespace)) {
        idx += 1;
    }
    if !matches!(toks.get(idx), Some(Token::Colon)) {
        return None;
    }
    idx += 1;
    let name = if raw_name.starts_with("--") {
        raw_name.clone()
    } else {
        raw_name.to_ascii_lowercase()
    };
    let mut value = trim_ws(&toks[idx..]).to_vec();
    // Strip trailing `!important`.
    let mut important = false;
    if let Some(bang_idx) = find_trailing_important(&value) {
        important = true;
        value = trim_ws(&value[..bang_idx]).to_vec();
    }
    if value.is_empty() {
        return None;
    }
    Some(Declaration {
        name,
        value,
        important,
    })
}

fn find_trailing_important(value: &[Token]) -> Option<usize> {
    // Find last non-whitespace token: must be Ident("important").
    let mut end = value.len();
    while end > 0 && value[end - 1].is_whitespace() {
        end -= 1;
    }
    if end == 0 {
        return None;
    }
    match &value[end - 1] {
        Token::Ident(s) if s.eq_ignore_ascii_case("important") => {}
        _ => return None,
    }
    // Preceding non-whitespace token must be Delim('!').
    let mut bang = end - 1;
    while bang > 0 && value[bang - 1].is_whitespace() {
        bang -= 1;
    }
    if bang == 0 {
        return None;
    }
    if matches!(value[bang - 1], Token::Delim('!')) {
        Some(bang - 1)
    } else {
        None
    }
}

struct RuleListParser<'a> {
    toks: &'a [Token],
    pos: usize,
    anon_counter: u32,
    containers: Vec<ContainerQuery>,
}

impl<'a> RuleListParser<'a> {
    fn peek(&self) -> Option<&Token> {
        self.toks.get(self.pos)
    }

    fn skip_ws(&mut self) {
        while let Some(t) = self.peek() {
            if t.is_whitespace() || matches!(t, Token::Cdo | Token::Cdc) {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn parse_rule_list(
        &mut self,
        sheet: &mut StyleSheet,
        origin: Origin,
        current_layer: Option<String>,
        current_media: Option<MediaQuery>,
        depth: usize,
        register_layer: &mut dyn FnMut(&mut StyleSheet, &str),
    ) {
        if depth > MAX_AT_DEPTH {
            return;
        }
        loop {
            if sheet.rules.len() >= MAX_RULES {
                return;
            }
            self.skip_ws();
            let Some(tok) = self.peek().cloned() else {
                return;
            };
            match tok {
                Token::Eof => return,
                Token::RBrace => {
                    // Stray closing brace at rule-list level.
                    self.pos += 1;
                }
                Token::Semicolon => {
                    self.pos += 1;
                }
                Token::AtKeyword(name) => {
                    self.pos += 1;
                    self.handle_at_rule(
                        &name,
                        sheet,
                        origin,
                        current_layer.clone(),
                        current_media.clone(),
                        depth,
                        register_layer,
                    );
                }
                _ => {
                    if let Some((prelude_range, block_range)) = self.consume_qualified_rule_ranges()
                    {
                        let prelude = &self.toks[prelude_range.0..prelude_range.1];
                        let block = &self.toks[block_range.0..block_range.1];
                        let selectors = match parse_selector_list_tokens(prelude) {
                            Ok(s) => s,
                            Err(e) => {
                                if sheet.errors.len() < 32 {
                                    sheet.errors.push(e);
                                }
                                continue;
                            }
                        };
                        let declarations = parse_declaration_list(block);
                        let source_order = sheet.rules.len() as u32;
                        sheet.rules.push(StyleRule {
                            selectors,
                            declarations,
                            origin,
                            source_order,
                            layer: current_layer.clone(),
                            media: current_media.clone(),
                            container_queries: self.containers.clone(),
                        });
                    } else if matches!(self.peek(), None | Some(Token::Eof)) {
                        // End of input: nothing left to recover.
                        return;
                    }
                    // A stray top-level `;` or `}` discarded a malformed
                    // declaration/rule; continue with the remaining rules.
                }
            }
        }
    }

    /// Consume a qualified rule's prelude (until `{`) and block as index ranges
    /// into `self.tokens` (zero token clones).
    fn consume_qualified_rule_ranges(&mut self) -> Option<((usize, usize), (usize, usize))> {
        let prelude_start = self.pos;
        let mut paren_depth = 0i32;
        loop {
            let tok = self.peek()?;
            match tok {
                Token::Eof => return None,
                Token::Semicolon if paren_depth <= 0 => {
                    self.pos += 1;
                    return None;
                }
                Token::LBrace if paren_depth <= 0 => {
                    let prelude_end = self.pos;
                    self.pos += 1;
                    let block_range = self.consume_block_range();
                    return Some(((prelude_start, prelude_end), block_range));
                }
                Token::LParen | Token::Function(_) => {
                    paren_depth += 1;
                    self.pos += 1;
                }
                Token::RParen => {
                    paren_depth = (paren_depth - 1).max(0);
                    self.pos += 1;
                }
                Token::RBrace if paren_depth <= 0 => {
                    self.pos += 1;
                    return None;
                }
                _ => {
                    self.pos += 1;
                }
            }
        }
    }

    /// Consume tokens after an opening `{` up to its matching `}` (exclusive)
    /// as an index range into `self.tokens` (zero token clones).
    fn consume_block_range(&mut self) -> (usize, usize) {
        let start = self.pos;
        let mut depth = 1i32;
        while let Some(tok) = self.peek() {
            match tok {
                Token::LBrace => {
                    depth += 1;
                    self.pos += 1;
                }
                Token::RBrace => {
                    let end = self.pos;
                    depth -= 1;
                    self.pos += 1;
                    if depth == 0 {
                        return (start, end);
                    }
                }
                Token::Eof => return (start, self.pos),
                _ => {
                    self.pos += 1;
                }
            }
        }
        (start, self.pos)
    }

    /// Consume an at-rule prelude up to `;` (returns `None` block) or `{...}`.
    fn consume_at_rule_prelude(&mut self) -> (Vec<Token>, Option<Vec<Token>>) {
        let (prelude_range, block_range) = self.consume_at_rule_prelude_ranges();
        let prelude = self.toks[prelude_range.0..prelude_range.1].to_vec();
        let block = block_range.map(|(s, e)| self.toks[s..e].to_vec());
        (prelude, block)
    }

    /// Zero-clone range variant of `consume_at_rule_prelude`.
    fn consume_at_rule_prelude_ranges(&mut self) -> ((usize, usize), Option<(usize, usize)>) {
        let prelude_start = self.pos;
        let mut depth = 0i32;
        loop {
            let Some(tok) = self.peek() else {
                return ((prelude_start, self.pos), None);
            };
            match tok {
                Token::Eof => return ((prelude_start, self.pos), None),
                Token::Semicolon if depth <= 0 => {
                    let end = self.pos;
                    self.pos += 1;
                    return ((prelude_start, end), None);
                }
                Token::LBrace if depth <= 0 => {
                    let end = self.pos;
                    self.pos += 1;
                    let block = self.consume_block_range();
                    return ((prelude_start, end), Some(block));
                }
                Token::LParen | Token::LBracket | Token::Function(_) => {
                    depth += 1;
                    self.pos += 1;
                }
                Token::RParen | Token::RBracket => {
                    depth = (depth - 1).max(0);
                    self.pos += 1;
                }
                Token::LBrace if depth > 0 => {
                    depth += 1;
                    self.pos += 1;
                }
                Token::RBrace => {
                    if depth > 0 {
                        depth -= 1;
                        self.pos += 1;
                    } else {
                        return ((prelude_start, self.pos), None);
                    }
                }
                _ => {
                    self.pos += 1;
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_at_rule(
        &mut self,
        raw_name: &str,
        sheet: &mut StyleSheet,
        origin: Origin,
        current_layer: Option<String>,
        current_media: Option<MediaQuery>,
        depth: usize,
        register_layer: &mut dyn FnMut(&mut StyleSheet, &str),
    ) {
        let name = raw_name.to_ascii_lowercase();
        match name.as_str() {
            "charset" | "namespace" => {
                let _ = self.consume_at_rule_prelude();
            }
            "import" => {
                let (prelude, _block) = self.consume_at_rule_prelude();
                if let Some((url, media)) = parse_import_prelude(&prelude) {
                    sheet.imports.push((url, media));
                }
            }
            "media" => {
                let (prelude, block) = self.consume_at_rule_prelude();
                let Some(block) = block else { return };
                let mq = parse_media_query_list(&prelude);
                let combined = combine_media(current_media, mq);
                self.parse_nested_block(
                    &block,
                    sheet,
                    origin,
                    current_layer,
                    combined,
                    self.containers.clone(),
                    depth + 1,
                    register_layer,
                );
            }
            "supports" => {
                let (prelude, block) = self.consume_at_rule_prelude();
                let Some(block) = block else { return };
                if eval_supports(&prelude) {
                    self.parse_nested_block(
                        &block,
                        sheet,
                        origin,
                        current_layer,
                        current_media,
                        self.containers.clone(),
                        depth + 1,
                        register_layer,
                    );
                }
            }
            "layer" => {
                let (prelude, block) = self.consume_at_rule_prelude();
                let names: Vec<String> = split_commas(&prelude)
                    .into_iter()
                    .map(|p| tokens_to_string(trim_ws(p)).trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                match block {
                    None => {
                        for n in names {
                            let full = nest_layer(current_layer.as_deref(), &n);
                            register_layer(sheet, &full);
                        }
                    }
                    Some(block) => {
                        let raw = names.into_iter().next().unwrap_or_default();
                        let layer_name = if raw.is_empty() {
                            self.anon_counter = self.anon_counter.wrapping_add(1);
                            format!("__anon_{}", self.anon_counter)
                        } else {
                            raw
                        };
                        let full = nest_layer(current_layer.as_deref(), &layer_name);
                        register_layer(sheet, &full);
                        self.parse_nested_block(
                            &block,
                            sheet,
                            origin,
                            Some(full),
                            current_media,
                            self.containers.clone(),
                            depth + 1,
                            register_layer,
                        );
                    }
                }
            }
            "font-face" => {
                let (prelude, block) = self.consume_at_rule_prelude();
                let _ = prelude;
                if let Some(block) = block {
                    let decls = parse_declaration_list(&block);
                    sheet.font_faces.push(font_face_from_decls(&decls));
                }
            }
            "property" => {
                let (prelude, block) = self.consume_at_rule_prelude();
                if let Some(block) = block
                    && let Some(registration) =
                        parse_property_registration(&prelude, &block, current_media.as_ref())
                {
                    sheet.properties.push(registration);
                }
            }
            "container" => {
                let (prelude, block) = self.consume_at_rule_prelude();
                let Some(block) = block else { return };
                let Some(query) = parse_container_query(&prelude) else {
                    return;
                };
                let mut containers = self.containers.clone();
                containers.push(query);
                self.parse_nested_block(
                    &block,
                    sheet,
                    origin,
                    current_layer,
                    current_media,
                    containers,
                    depth + 1,
                    register_layer,
                );
            }
            "keyframes" | "-webkit-keyframes" | "-moz-keyframes" | "page" | "counter-style"
            | "scope" | "starting-style" => {
                let _ = self.consume_at_rule_prelude();
            }
            _ => {
                // Unknown at-rule: skip statement or balanced block.
                let _ = self.consume_at_rule_prelude();
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn parse_nested_block(
        &mut self,
        block: &[Token],
        sheet: &mut StyleSheet,
        origin: Origin,
        layer: Option<String>,
        media: Option<MediaQuery>,
        containers: Vec<ContainerQuery>,
        depth: usize,
        register_layer: &mut dyn FnMut(&mut StyleSheet, &str),
    ) {
        let mut nested = RuleListParser {
            toks: block,
            pos: 0,
            anon_counter: self.anon_counter,
            containers,
        };
        nested.parse_rule_list(sheet, origin, layer, media, depth, register_layer);
        self.anon_counter = nested.anon_counter;
    }
}

fn nest_layer(current: Option<&str>, name: &str) -> String {
    match current {
        Some(cur) if !cur.is_empty() => format!("{cur}.{name}"),
        _ => name.to_string(),
    }
}

fn combine_media(outer: Option<MediaQuery>, inner: Option<MediaQuery>) -> Option<MediaQuery> {
    match (outer, inner) {
        (None, m) => m,
        (m, None) => m,
        (Some(a), Some(b)) => Some(MediaQuery::And(vec![a, b])),
    }
}

fn parse_import_prelude(prelude: &[Token]) -> Option<(String, Option<MediaQuery>)> {
    let prelude = trim_ws(prelude);
    if prelude.is_empty() {
        return None;
    }
    let (url, rest_start) = match &prelude[0] {
        Token::String(s) => (s.clone(), 1),
        Token::Url(u) => (u.clone(), 1),
        Token::Function(f) if f.eq_ignore_ascii_case("url") => {
            let mut i = 1;
            while matches!(prelude.get(i), Some(Token::Whitespace)) {
                i += 1;
            }
            let url = match prelude.get(i)? {
                Token::String(s) => s.clone(),
                _ => return None,
            };
            i += 1;
            while matches!(prelude.get(i), Some(Token::Whitespace)) {
                i += 1;
            }
            if matches!(prelude.get(i), Some(Token::RParen)) {
                i += 1;
            }
            (url, i)
        }
        _ => return None,
    };
    let rest = trim_ws(&prelude[rest_start..]);
    let media = if rest.is_empty() {
        None
    } else {
        parse_media_query_list(rest)
    };
    Some((url, media))
}

fn parse_property_registration(
    prelude: &[Token],
    block: &[Token],
    media: Option<&MediaQuery>,
) -> Option<PropertyRegistration> {
    let name = match trim_ws(prelude) {
        [Token::Ident(s)] if s.starts_with("--") && s.len() > 2 => s.clone(),
        _ => return None,
    };
    let mut syntax = None;
    let mut inherits = None;
    let mut initial_value = None;
    for decl in parse_declaration_list(block) {
        if decl.important {
            return None;
        }
        match decl.name.as_str() {
            "syntax" => {
                let value = trim_ws(&decl.value);
                let raw = match value {
                    [Token::String(s)] => s.trim().to_ascii_lowercase(),
                    _ => return None,
                };
                syntax = Some(match raw.as_str() {
                    "*" => PropertySyntax::Any,
                    "<color>" => PropertySyntax::Color,
                    "<length>" => PropertySyntax::Length,
                    "<length-percentage>" => PropertySyntax::LengthPercentage,
                    "<percentage>" => PropertySyntax::Percentage,
                    "<number>" => PropertySyntax::Number,
                    "<integer>" => PropertySyntax::Integer,
                    "<angle>" => PropertySyntax::Angle,
                    _ => return None,
                });
            }
            "inherits" => {
                inherits = match trim_ws(&decl.value) {
                    [Token::Ident(s)] if s.eq_ignore_ascii_case("true") => Some(true),
                    [Token::Ident(s)] if s.eq_ignore_ascii_case("false") => Some(false),
                    _ => return None,
                };
            }
            "initial-value" => {
                let value = trim_ws(&decl.value).to_vec();
                if value.is_empty() {
                    return None;
                }
                initial_value = Some(value);
            }
            _ => {}
        }
    }
    let syntax = syntax?;
    let inherits = inherits?;
    let initial_value = initial_value?;
    if contains_var(&initial_value)
        || initial_value
            .iter()
            .any(|token| matches!(token, Token::Ident(s) if s.eq_ignore_ascii_case("currentcolor")))
    {
        return None;
    }
    if !validate_property_initial_value(syntax, &initial_value) {
        return None;
    }
    Some(PropertyRegistration {
        name,
        syntax,
        inherits,
        initial_value,
        media: media.cloned(),
    })
}

fn validate_property_initial_value(syntax: PropertySyntax, toks: &[Token]) -> bool {
    let toks = trim_ws(toks);
    if toks.is_empty() {
        return false;
    }
    let ctx = ResolveContext::default();
    match syntax {
        PropertySyntax::Any => true,
        PropertySyntax::Color => parse_color_tokens_with_current(toks, None).is_some(),
        PropertySyntax::Length | PropertySyntax::LengthPercentage => {
            let allow_percent = syntax == PropertySyntax::LengthPercentage;
            match parse_length_value(toks, &ctx) {
                Some(crate::values::LengthValue::Px(_)) => true,
                Some(crate::values::LengthValue::Percent(_)) => allow_percent,
                Some(crate::values::LengthValue::Calc(c)) => allow_percent || c.percent == 0.0,
                Some(crate::values::LengthValue::Math(e)) => {
                    if allow_percent {
                        e.resolve(100.0).is_finite()
                    } else {
                        let a = e.resolve(0.0);
                        let b = e.resolve(100.0);
                        a.is_finite() && b.is_finite() && (a - b).abs() < 0.001
                    }
                }
                _ => false,
            }
        }
        PropertySyntax::Percentage => match parse_length_value(toks, &ctx) {
            Some(crate::values::LengthValue::Percent(_)) => true,
            Some(crate::values::LengthValue::Calc(c)) => c.px == 0.0 && c.percent != 0.0,
            Some(crate::values::LengthValue::Math(e)) => {
                let a = e.resolve(0.0);
                let b = e.resolve(100.0);
                a.is_finite() && b.is_finite() && a.abs() < 0.001 && b != 0.0
            }
            _ => false,
        },
        PropertySyntax::Number => matches!(toks, [Token::Number(n)] if n.is_finite()),
        PropertySyntax::Integer => {
            matches!(toks, [Token::Number(n)] if n.is_finite() && n.fract() == 0.0)
        }
        PropertySyntax::Angle => match toks {
            [Token::Number(n)] => *n == 0.0,
            [Token::Dimension(n, unit)] if n.is_finite() => matches!(
                unit.to_ascii_lowercase().as_str(),
                "deg" | "rad" | "grad" | "turn"
            ),
            _ => false,
        },
    }
}

fn font_face_from_decls(decls: &[Declaration]) -> FontFace {
    let mut ff = FontFace::default();
    for d in decls {
        match d.name.as_str() {
            "font-family" => ff.family = parse_font_face_family(&d.value),
            "src" => {
                let sources = parse_font_face_src(&d.value);
                if !sources.is_empty() {
                    ff.sources = sources;
                }
            }
            "font-weight" => ff.weight = Some(tokens_to_string(&d.value).trim().to_string()),
            "font-style" => ff.style = Some(tokens_to_string(&d.value).trim().to_string()),
            _ => {}
        }
    }
    ff
}

fn parse_font_face_family(toks: &[Token]) -> Option<String> {
    let toks = trim_ws(toks);
    if toks.is_empty() {
        return None;
    }
    let name = match toks {
        [Token::String(s)] => s.clone(),
        _ => tokens_to_string(toks)
            .trim()
            .trim_matches(['"', '\''])
            .to_string(),
    };
    let name = name.trim().to_string();
    if name.is_empty() { None } else { Some(name) }
}

fn parse_font_face_src(toks: &[Token]) -> Vec<FontFaceSource> {
    let mut sources = Vec::new();
    for part in split_commas(toks) {
        if let Some(source) = parse_font_face_source(part) {
            sources.push(source);
        }
    }
    sources
}

fn parse_font_face_source(toks: &[Token]) -> Option<FontFaceSource> {
    let toks = trim_ws(toks);
    let first = toks.first()?;
    match first {
        Token::Url(url) => {
            let url = url.trim();
            if url.is_empty() {
                return None;
            }
            let format = parse_font_format(&toks[1..]);
            Some(FontFaceSource::Url {
                url: url.to_string(),
                format,
            })
        }
        Token::Function(name) if name.eq_ignore_ascii_case("url") => {
            let (arg, rest) = split_function_args(&toks[1..])?;
            let arg = trim_ws(arg);
            let url = match arg {
                [Token::String(s)] => s.trim().to_string(),
                [Token::Url(u)] => u.trim().to_string(),
                _ => tokens_to_string(arg)
                    .trim()
                    .trim_matches(['"', '\''])
                    .to_string(),
            };
            if url.is_empty() {
                return None;
            }
            let format = parse_font_format(rest);
            Some(FontFaceSource::Url { url, format })
        }
        Token::Function(name) if name.eq_ignore_ascii_case("local") => {
            let (arg, _) = split_function_args(&toks[1..])?;
            let arg = trim_ws(arg);
            let local = match arg {
                [Token::String(s)] => s.trim().to_string(),
                _ => tokens_to_string(arg)
                    .trim()
                    .trim_matches(['"', '\''])
                    .to_string(),
            };
            if local.is_empty() {
                None
            } else {
                Some(FontFaceSource::Local(local))
            }
        }
        _ => None,
    }
}

/// Split tokens immediately after a function token into its arguments and the
/// tokens following the matching `)`.
fn split_function_args(toks: &[Token]) -> Option<(&[Token], &[Token])> {
    let mut depth = 1i32;
    for (index, tok) in toks.iter().enumerate() {
        match tok {
            Token::Function(_) | Token::LParen => depth += 1,
            Token::RParen => {
                depth -= 1;
                if depth == 0 {
                    return Some((&toks[..index], &toks[index + 1..]));
                }
            }
            _ => {}
        }
    }
    None
}

fn parse_font_format(toks: &[Token]) -> Option<String> {
    let mut index = 0usize;
    while let Some(tok) = toks.get(index) {
        match tok {
            Token::Whitespace => index += 1,
            Token::Function(name) if name.eq_ignore_ascii_case("format") => {
                let (arg, _) = split_function_args(&toks[index + 1..])?;
                let arg = trim_ws(arg);
                let value = match arg {
                    [Token::String(s)] => s.clone(),
                    [Token::Ident(s)] => s.clone(),
                    _ => tokens_to_string(arg)
                        .trim()
                        .trim_matches(['"', '\''])
                        .to_string(),
                };
                let value = value.trim().to_ascii_lowercase();
                return if value.is_empty() { None } else { Some(value) };
            }
            Token::Eof => break,
            _ => index += 1,
        }
    }
    None
}

/// Evaluate an `@supports` condition.
pub fn eval_supports(toks: &[Token]) -> bool {
    let toks = trim_ws(toks);
    let mut p = SupportsParser { toks, pos: 0 };
    match p.parse_or() {
        Some(v) => {
            p.skip_ws();
            p.pos == p.toks.len() && v
        }
        None => false,
    }
}

struct SupportsParser<'a> {
    toks: &'a [Token],
    pos: usize,
}

impl<'a> SupportsParser<'a> {
    fn skip_ws(&mut self) {
        while matches!(self.toks.get(self.pos), Some(Token::Whitespace)) {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<&Token> {
        self.toks.get(self.pos)
    }

    fn eat_ident(&mut self, name: &str) -> bool {
        self.skip_ws();
        if let Some(Token::Ident(s)) = self.peek()
            && s.eq_ignore_ascii_case(name)
        {
            self.pos += 1;
            return true;
        }
        false
    }

    fn parse_or(&mut self) -> Option<bool> {
        let mut v = self.parse_and()?;
        while self.eat_ident("or") {
            let rhs = self.parse_and()?;
            v = v || rhs;
        }
        Some(v)
    }

    fn parse_and(&mut self) -> Option<bool> {
        let mut v = self.parse_not()?;
        while self.eat_ident("and") {
            let rhs = self.parse_not()?;
            v = v && rhs;
        }
        Some(v)
    }

    fn parse_not(&mut self) -> Option<bool> {
        self.skip_ws();
        if let Some(Token::Ident(s)) = self.peek()
            && s.eq_ignore_ascii_case("not")
        {
            self.pos += 1;
            let v = self.parse_not()?;
            return Some(!v);
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Option<bool> {
        self.skip_ws();
        match self.peek().cloned()? {
            Token::LParen => {
                self.pos += 1;
                let start = self.pos;
                let mut depth = 1i32;
                while let Some(t) = self.toks.get(self.pos) {
                    match t {
                        Token::LParen | Token::Function(_) => depth += 1,
                        Token::RParen => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    self.pos += 1;
                }
                if depth != 0 {
                    return None;
                }
                let inner = trim_ws(&self.toks[start..self.pos]);
                self.pos += 1;
                // Either a declaration `prop: value` or a nested condition.
                if let Some(ci) = find_top_level_colon(inner) {
                    let name_toks = trim_ws(&inner[..ci]);
                    let value_toks = trim_ws(&inner[ci + 1..]);
                    let name = match name_toks {
                        [Token::Ident(s)] => s.to_ascii_lowercase(),
                        _ => return Some(false),
                    };
                    return Some(supports_declaration(&name, value_toks));
                }
                let mut p = SupportsParser {
                    toks: inner,
                    pos: 0,
                };
                let v = p.parse_or()?;
                p.skip_ws();
                if p.pos == p.toks.len() { Some(v) } else { None }
            }
            Token::Function(f) if f.eq_ignore_ascii_case("selector") => {
                self.pos += 1;
                let start = self.pos;
                let mut depth = 1i32;
                while let Some(t) = self.toks.get(self.pos) {
                    match t {
                        Token::LParen | Token::Function(_) => depth += 1,
                        Token::RParen => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    self.pos += 1;
                }
                if depth != 0 {
                    return None;
                }
                let inner = &self.toks[start..self.pos];
                self.pos += 1;
                parse_selector_list_tokens(inner).ok().map(|_| true)
            }
            Token::Ident(s) if s.eq_ignore_ascii_case("selector") => {
                self.pos += 1;
                self.skip_ws();
                if !matches!(self.peek(), Some(Token::LParen)) {
                    return Some(false);
                }
                self.pos += 1;
                let start = self.pos;
                let mut depth = 1i32;
                while let Some(t) = self.toks.get(self.pos) {
                    match t {
                        Token::LParen | Token::Function(_) => depth += 1,
                        Token::RParen => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    self.pos += 1;
                }
                if depth != 0 {
                    return None;
                }
                let inner = &self.toks[start..self.pos];
                self.pos += 1;
                parse_selector_list_tokens(inner).ok().map(|_| true)
            }
            _ => None,
        }
    }
}

fn find_top_level_colon(toks: &[Token]) -> Option<usize> {
    let mut depth = 0i32;
    for (i, t) in toks.iter().enumerate() {
        match t {
            Token::LParen | Token::LBracket | Token::Function(_) => depth += 1,
            Token::RParen | Token::RBracket => depth -= 1,
            Token::Colon if depth == 0 => return Some(i),
            _ => {}
        }
    }
    None
}

fn supports_declaration(name: &str, value_toks: &[Token]) -> bool {
    if !is_supported_property(name) {
        return false;
    }
    let value_toks = trim_ws(value_toks);
    if value_toks.is_empty() {
        return false;
    }
    if value_toks.iter().any(|t| {
        matches!(
            t,
            Token::Semicolon | Token::LBrace | Token::RBrace | Token::Eof
        )
    }) {
        return false;
    }
    // `var()` is always considered supported.
    if contains_var(value_toks) {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    let rctx = ResolveContext::default();
    match lower.as_str() {
        "display" => matches!(
            tokens_to_string(value_toks)
                .trim()
                .to_ascii_lowercase()
                .as_str(),
            "block"
                | "inline"
                | "inline-block"
                | "flex"
                | "inline-flex"
                | "grid"
                | "inline-grid"
                | "none"
                | "list-item"
                | "table"
                | "inline-table"
                | "table-row"
                | "table-row-group"
                | "table-header-group"
                | "table-footer-group"
                | "table-cell"
                | "table-column"
                | "table-column-group"
                | "table-caption"
                | "flow-root"
                | "contents"
        ),
        "position" => matches!(
            tokens_to_string(value_toks)
                .trim()
                .to_ascii_lowercase()
                .as_str(),
            "static" | "relative" | "absolute" | "fixed" | "sticky"
        ),
        "width"
        | "height"
        | "min-width"
        | "max-width"
        | "min-height"
        | "max-height"
        | "margin-top"
        | "margin-right"
        | "margin-bottom"
        | "margin-left"
        | "padding-top"
        | "padding-right"
        | "padding-bottom"
        | "padding-left"
        | "margin-inline"
        | "margin-inline-start"
        | "margin-inline-end"
        | "margin-block"
        | "margin-block-start"
        | "margin-block-end"
        | "padding-inline"
        | "padding-inline-start"
        | "padding-inline-end"
        | "padding-block"
        | "padding-block-start"
        | "padding-block-end"
        | "transform-origin"
        | "top"
        | "right"
        | "bottom"
        | "left"
        | "text-indent"
        | "font-size" => {
            let text = tokens_to_string(value_toks);
            let text = text.trim().to_ascii_lowercase();
            matches!(
                text.as_str(),
                "auto"
                    | "none"
                    | "min-content"
                    | "max-content"
                    | "fit-content"
                    | "initial"
                    | "inherit"
                    | "unset"
            ) || parse_length_value(value_toks, &rctx).is_some()
        }
        "color" | "background-color" | "border-color" => {
            parse_color_tokens_with_current(value_toks, Some(browser_common::Color::BLACK))
                .is_some()
        }
        _ => true,
    }
}

fn contains_var(toks: &[Token]) -> bool {
    toks.iter()
        .any(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("var")))
}

/// Supported CSS property names (used by `@supports` and validation).
pub fn is_supported_property(name: &str) -> bool {
    if name.starts_with("--") {
        return true;
    }
    matches!(
        name.to_ascii_lowercase().as_str(),
        "display"
            | "position"
            | "float"
            | "clear"
            | "width"
            | "height"
            | "min-width"
            | "max-width"
            | "min-height"
            | "max-height"
            | "margin"
            | "margin-top"
            | "margin-right"
            | "margin-bottom"
            | "margin-left"
            | "margin-inline"
            | "margin-inline-start"
            | "margin-inline-end"
            | "margin-block"
            | "margin-block-start"
            | "margin-block-end"
            | "padding"
            | "padding-top"
            | "padding-right"
            | "padding-bottom"
            | "padding-left"
            | "padding-inline"
            | "padding-inline-start"
            | "padding-inline-end"
            | "padding-block"
            | "padding-block-start"
            | "padding-block-end"
            | "border"
            | "border-top"
            | "border-right"
            | "border-bottom"
            | "border-left"
            | "border-width"
            | "border-style"
            | "border-color"
            | "border-top-width"
            | "border-right-width"
            | "border-bottom-width"
            | "border-left-width"
            | "border-top-style"
            | "border-right-style"
            | "border-bottom-style"
            | "border-left-style"
            | "border-top-color"
            | "border-right-color"
            | "border-bottom-color"
            | "border-left-color"
            | "border-radius"
            | "border-top-left-radius"
            | "border-top-right-radius"
            | "border-bottom-right-radius"
            | "border-bottom-left-radius"
            | "box-sizing"
            | "top"
            | "right"
            | "bottom"
            | "left"
            | "inset"
            | "overflow"
            | "overflow-x"
            | "overflow-y"
            | "z-index"
            | "opacity"
            | "background"
            | "background-color"
            | "background-image"
            | "background-repeat"
            | "background-size"
            | "background-position"
            | "mask"
            | "mask-image"
            | "mask-repeat"
            | "mask-size"
            | "mask-position"
            | "-webkit-mask"
            | "-webkit-mask-image"
            | "-webkit-mask-repeat"
            | "-webkit-mask-size"
            | "-webkit-mask-position"
            | "color"
            | "font"
            | "font-family"
            | "font-size"
            | "font-weight"
            | "font-style"
            | "line-height"
            | "text-align"
            | "text-indent"
            | "white-space"
            | "letter-spacing"
            | "word-spacing"
            | "text-decoration"
            | "text-transform"
            | "visibility"
            | "list-style"
            | "list-style-type"
            | "cursor"
            | "vertical-align"
            | "pointer-events"
            | "fill"
            | "stroke"
            | "content"
            | "flex"
            | "flex-flow"
            | "flex-direction"
            | "flex-wrap"
            | "justify-content"
            | "align-items"
            | "align-self"
            | "align-content"
            | "flex-grow"
            | "flex-shrink"
            | "flex-basis"
            | "order"
            | "gap"
            | "row-gap"
            | "column-gap"
            | "grid-template"
            | "grid-template-columns"
            | "grid-template-rows"
            | "grid-template-areas"
            | "grid-area"
            | "grid-column"
            | "grid-row"
            | "grid-column-start"
            | "grid-column-end"
            | "grid-row-start"
            | "grid-row-end"
            | "grid-auto-flow"
            | "border-collapse"
            | "border-spacing"
            | "table-layout"
            | "caption-side"
            | "text-overflow"
            | "word-break"
            | "overflow-wrap"
            | "transform"
            | "transform-origin"
            | "translate"
            | "rotate"
            | "scale"
            | "box-shadow"
            | "text-shadow"
            | "outline"
            | "outline-width"
            | "outline-style"
            | "outline-color"
            | "outline-offset"
            | "resize"
            | "user-select"
            | "object-fit"
            | "aspect-ratio"
            | "container-type"
            | "container-name"
            | "container"
    )
}

/// Collect all stylesheets for a document: cached UA sheet, blocker CSS,
/// external author CSS (in the order supplied), and `<style>` elements in
/// document order.
///
/// `<style media="...">` elements whose media attribute does not match are
/// skipped. `<link rel="stylesheet">` fetching is the engine's job; pass the
/// fetched CSS through `external_css`.
pub fn build_document_stylesheets(
    dom: &DomTree,
    external_css: &[(String, Origin)],
    blocker_css: &str,
    media: &MediaContext,
) -> Vec<StyleSheet> {
    let entries: Vec<(String, Origin, Option<String>)> = external_css
        .iter()
        .map(|(css, origin)| (css.clone(), *origin, None))
        .collect();
    build_document_stylesheets_with_bases(dom, &entries, blocker_css, media, None)
}

/// Like [`build_document_stylesheets`], carrying each external stylesheet's
/// base URL and an optional base URL for inline `<style>` elements.
pub fn build_document_stylesheets_with_bases(
    dom: &DomTree,
    external_css: &[(String, Origin, Option<String>)],
    blocker_css: &str,
    media: &MediaContext,
    inline_base: Option<&str>,
) -> Vec<StyleSheet> {
    // The legacy entry point keeps the historical sheet list (no extra
    // scripting-disabled `<noscript>` rule); document loaders that know the
    // scripting state call `build_document_stylesheets_with_bases_and_scripting`.
    build_document_stylesheets_with_bases_and_scripting(
        dom,
        external_css,
        blocker_css,
        media,
        inline_base,
        true,
    )
}

/// Like [`build_document_stylesheets_with_bases`], with scripting-aware UA
/// rules: when scripting is disabled `<noscript>` fallback markup is shown;
/// when scripting is enabled the parser stores its contents as raw text and
/// the UA rule hides it (`display: none` in `ua.css`).
pub fn build_document_stylesheets_with_bases_and_scripting(
    dom: &DomTree,
    external_css: &[(String, Origin, Option<String>)],
    blocker_css: &str,
    media: &MediaContext,
    inline_base: Option<&str>,
    scripting_enabled: bool,
) -> Vec<StyleSheet> {
    let mut sheets = Vec::new();
    sheets.push(ua_stylesheet());
    if !scripting_enabled {
        sheets.push(parse_stylesheet(
            "noscript { display: inline; }",
            Origin::UserAgent,
        ));
    }

    // Blocker cosmetic sheet.
    if !blocker_css.trim().is_empty() {
        sheets.push(parse_stylesheet(blocker_css, Origin::Blocker));
    }

    // External author CSS.
    for (css, origin, base) in external_css {
        sheets.push(parse_stylesheet_with_base(css, *origin, base.as_deref()));
    }

    // `<style>` elements in document order.
    for node in dom.descendants(browser_common::NodeId::ROOT) {
        if !dom
            .tag_name(node)
            .is_some_and(|tag| tag.eq_ignore_ascii_case("style"))
        {
            continue;
        }
        // Check optional media attribute.
        if let Some(media_attr) = dom.get_attribute(node, "media") {
            let toks = tokenize(media_attr);
            if let Some(mq) = parse_media_query_list(&toks)
                && !mq.matches(media)
            {
                continue;
            }
        }
        let css = dom.text_content(node);
        if !css.trim().is_empty() {
            sheets.push(parse_stylesheet_with_base(
                &css,
                Origin::Author,
                inline_base,
            ));
        }
    }
    sheets
}

/// Returns the shared, pre-parsed user-agent stylesheet without cloning.
pub fn default_ua_stylesheet() -> std::sync::Arc<StyleSheet> {
    static UA: std::sync::LazyLock<std::sync::Arc<StyleSheet>> = std::sync::LazyLock::new(|| {
        std::sync::Arc::new(parse_stylesheet(default_ua_css(), Origin::UserAgent))
    });
    std::sync::Arc::clone(&UA)
}

fn ua_stylesheet() -> StyleSheet {
    (*default_ua_stylesheet()).clone()
}

/// Builds scoped UA + author stylesheets for every connected shadow root.
///
/// Each returned sheet has `scope = Some(shadow_root)`. Document stylesheets
/// are intentionally excluded so shadow selectors cannot match outer nodes.
pub fn media_attr_matches_for_shadow(dom: &DomTree, node: NodeId, media: &MediaContext) -> bool {
    let Some(media_attr) = dom.get_attribute(node, "media") else {
        return true;
    };
    let toks = tokenize(media_attr);
    parse_media_query_list(&toks).is_none_or(|mq| mq.matches(media))
}

pub fn build_shadow_stylesheets(
    dom: &DomTree,
    media: &MediaContext,
    inline_base: Option<&str>,
) -> Vec<StyleSheet> {
    let mut sheets = Vec::new();
    for root in dom.shadow_roots() {
        if !dom.is_connected(root) {
            continue;
        }
        let mut ua = ua_stylesheet();
        ua.scope = Some(root);
        sheets.push(ua);
        for node in dom.descendants(root) {
            if !dom
                .tag_name(node)
                .is_some_and(|tag| tag.eq_ignore_ascii_case("style"))
            {
                continue;
            }
            if !media_attr_matches_for_shadow(dom, node, media) {
                continue;
            }
            let css = dom.text_content(node);
            if css.trim().is_empty() {
                continue;
            }
            let mut sheet = parse_stylesheet_with_base(&css, Origin::Author, inline_base);
            sheet.scope = Some(root);
            sheets.push(sheet);
        }
    }
    sheets
}

/// Built-in user-agent stylesheet text.
pub fn default_ua_css() -> &'static str {
    include_str!("../assets/ua.css")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn basic_rules_and_declarations() {
        let sheet = parse_stylesheet(
            "h1, p { color: red; margin: 0 1em !important; } .x { display: none; }",
            Origin::Author,
        );
        assert_eq!(sheet.rules.len(), 2);
        assert_eq!(sheet.rules[0].declarations.len(), 2);
        assert!(sheet.rules[0].declarations[1].important);
        assert_eq!(sheet.rules[0].declarations[0].name, "color");
        assert_eq!(sheet.rules[1].source_order, 1);
    }

    #[test]
    fn property_rule_parsed_with_syntax_inherits_initial_and_media() {
        let sheet = parse_stylesheet(
            r#"
            @property --c {
                syntax: "<color>";
                inherits: false;
                initial-value: red;
            }
            @media (min-width: 500px) {
                @property --n {
                    syntax: "<number>";
                    inherits: true;
                    initial-value: 2;
                }
            }
            "#,
            Origin::Author,
        );
        assert_eq!(sheet.properties.len(), 2);
        assert_eq!(sheet.properties[0].name, "--c");
        assert_eq!(sheet.properties[0].syntax, PropertySyntax::Color);
        assert!(!sheet.properties[0].inherits);
        assert_eq!(tokens_to_string(&sheet.properties[0].initial_value), "red");
        assert!(sheet.properties[0].media.is_none());
        assert_eq!(sheet.properties[1].name, "--n");
        assert_eq!(sheet.properties[1].syntax, PropertySyntax::Number);
        assert!(sheet.properties[1].inherits);
        assert!(sheet.properties[1].media.is_some());
    }

    #[test]
    fn unknown_property_is_kept_but_ignored_later() {
        let sheet = parse_stylesheet("p { -x-foo: 1; color: blue; }", Origin::Author);
        assert_eq!(sheet.rules[0].declarations.len(), 2);
    }

    #[test]
    fn error_recovery_keeps_later_rules() {
        let css = "p { color: red; bad-decl ; display: block; } @unknown { a { b: c } } .ok { width: 10px } } q { color: green }";
        let sheet = parse_stylesheet(css, Origin::Author);
        let names: Vec<String> = sheet
            .rules
            .iter()
            .map(|r| {
                r.selectors.selectors[0].compounds[0]
                    .type_selector
                    .as_ref()
                    .map(|t| format!("{t:?}"))
                    .unwrap_or_default()
            })
            .collect();
        assert!(names.iter().any(|n| n.contains("q")));
        // Declarations after the bad one survive.
        let p_rule = sheet
            .rules
            .iter()
            .find(|r| matches!(r.selectors.selectors[0].compounds[0].type_selector, Some(crate::selector::TypeSelector::Tag(ref t)) if t == "p"))
            .unwrap();
        assert!(p_rule.declarations.iter().any(|d| d.name == "display"));
    }

    #[test]
    fn at_media_and_supports_parsed() {
        let css = "@media screen and (min-width: 600px) { p { color: red } } @media print { p { color: black } } @supports (display: grid) { .g { display: grid } } @supports (display: bogus) { .bad { display: block } }";
        let sheet = parse_stylesheet(css, Origin::Author);
        assert_eq!(sheet.rules.len(), 3);
        let m = crate::media::MediaContext::default();
        assert!(sheet.rules[0].media.as_ref().unwrap().matches(&m));
        assert!(!sheet.rules[1].media.as_ref().unwrap().matches(&m));
        assert!(sheet.rules[2].media.is_none());
    }

    #[test]
    fn imports_recorded() {
        let sheet = parse_stylesheet(
            "@import url(\"a.css\"); @import 'b.css' screen and (max-width: 500px); p { color: red }",
            Origin::Author,
        );
        assert_eq!(sheet.imports.len(), 2);
        assert_eq!(sheet.imports[0].0, "a.css");
        assert!(sheet.imports[0].1.is_none());
        assert_eq!(sheet.imports[1].0, "b.css");
        assert!(sheet.imports[1].1.is_some());
        assert_eq!(sheet.rules.len(), 1);
    }

    #[test]
    fn layers_and_nesting() {
        let css = "@layer base, theme; @layer base { p { color: red } @layer inner { p { color: blue } } } @layer { p { color: green } }";
        let sheet = parse_stylesheet(css, Origin::Author);
        assert_eq!(sheet.layer_order[0], "base");
        assert_eq!(sheet.layer_order[1], "theme");
        assert!(sheet.layer_order.contains(&"base.inner".to_string()));
        assert!(sheet.layer_order.iter().any(|l| l.starts_with("__anon_")));
        assert_eq!(sheet.rules.len(), 3);
        assert_eq!(sheet.rules[0].layer.as_deref(), Some("base"));
        assert_eq!(sheet.rules[1].layer.as_deref(), Some("base.inner"));
    }

    #[test]
    fn font_face_and_keyframes_skipped() {
        let sheet = parse_stylesheet(
            "@font-face { font-family: Foo; src: url(f.woff2); } @keyframes spin { from { opacity: 0 } to { opacity: 1 } } p { color: red }",
            Origin::Author,
        );
        assert_eq!(sheet.rules.len(), 1);
        assert_eq!(sheet.font_faces.len(), 1);
        assert_eq!(sheet.font_faces[0].family.as_deref(), Some("Foo"));
        assert_eq!(
            sheet.font_faces[0].sources,
            vec![FontFaceSource::Url {
                url: "f.woff2".to_string(),
                format: None,
            }]
        );
    }

    #[test]
    fn font_face_sources_are_structured() {
        let css = "@font-face { font-family: 'My Font'; font-weight: 400; font-style: italic; src: local('My Font'), url('../fonts/a.woff2?v=1') format('WOFF2'), url(../fonts/a.woff?v=2) format(woff), url(\"../fonts/a.ttf\") format(\"truetype\"); }";
        let sheet = parse_stylesheet(css, Origin::Author);
        assert_eq!(sheet.font_faces.len(), 1);
        let face = &sheet.font_faces[0];
        assert_eq!(face.family.as_deref(), Some("My Font"));
        assert_eq!(face.weight.as_deref(), Some("400"));
        assert_eq!(face.style.as_deref(), Some("italic"));
        assert_eq!(
            face.sources,
            vec![
                FontFaceSource::Local("My Font".to_string()),
                FontFaceSource::Url {
                    url: "../fonts/a.woff2?v=1".to_string(),
                    format: Some("woff2".to_string()),
                },
                FontFaceSource::Url {
                    url: "../fonts/a.woff?v=2".to_string(),
                    format: Some("woff".to_string()),
                },
                FontFaceSource::Url {
                    url: "../fonts/a.ttf".to_string(),
                    format: Some("truetype".to_string()),
                },
            ]
        );
    }

    #[test]
    fn font_awesome_malformed_css_recovers_all_rules() {
        let css = include_str!("../tests/fixtures/font-awesome-min.css");
        let sheet = parse_stylesheet(css, Origin::Author);
        assert_eq!(sheet.font_faces.len(), 1);
        let face = &sheet.font_faces[0];
        assert_eq!(face.family.as_deref(), Some("FontAwesome"));
        assert_eq!(
            face.sources,
            vec![
                FontFaceSource::Url {
                    url: "../fonts/fontawesome-webfont.woff2?v=4.7.0".to_string(),
                    format: Some("woff2".to_string()),
                },
                FontFaceSource::Url {
                    url: "../fonts/fontawesome-webfont.woff?v=4.7.0".to_string(),
                    format: Some("woff".to_string()),
                },
            ]
        );
        assert_eq!(sheet.rules.len(), 710);
        let fa = sheet
            .rules
            .iter()
            .find(|rule| {
                rule.selectors.selectors.iter().any(|selector| {
                    selector
                        .compounds
                        .first()
                        .and_then(|compound| compound.classes.first())
                        .is_some_and(|class| class == "fa")
                })
            })
            .unwrap();
        assert!(
            fa.declarations
                .iter()
                .any(|declaration| declaration.name == "font")
        );
        assert!(
            sheet.rules.iter().any(|rule| {
                rule.selectors.selectors.iter().any(|selector| {
                    selector
                        .compounds
                        .first()
                        .and_then(|compound| compound.classes.first())
                        .is_some_and(|class| class == "fa-search")
                }) && rule
                    .declarations
                    .iter()
                    .any(|declaration| declaration.name == "content")
            }),
            "rules after the stray top-level declarations must be parsed"
        );
    }

    #[test]
    fn hostile_nesting_and_truncation_no_panic() {
        let deep = "@media screen { ".repeat(200) + "p{color:red}" + &"}".repeat(200);
        let sheet = parse_stylesheet(&deep, Origin::Author);
        let _ = sheet.rules.len();
        let unclosed = "p { color: red; .x { y: z";
        let sheet = parse_stylesheet(unclosed, Origin::Author);
        assert!(sheet.rules.len() <= 1);
        assert!(parse_stylesheet("", Origin::Author).is_empty());
    }
}
