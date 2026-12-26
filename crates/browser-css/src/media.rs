//! `@media` queries and the viewport/preference context used to evaluate them.

use crate::tokenizer::Token;
use crate::values::{ResolveContext, tokens_to_string, trim_ws};

/// Environment used to evaluate media queries and viewport units.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct MediaContext {
    pub viewport_width: f32,
    pub viewport_height: f32,
    pub prefers_dark: bool,
    pub prefers_reduced_motion: bool,
}

impl Default for MediaContext {
    fn default() -> Self {
        Self {
            viewport_width: 800.0,
            viewport_height: 600.0,
            prefers_dark: false,
            prefers_reduced_motion: false,
        }
    }
}

impl MediaContext {
    fn resolve(&self) -> ResolveContext {
        ResolveContext {
            font_size: 16.0,
            root_font_size: 16.0,
            viewport_width: self.viewport_width,
            viewport_height: self.viewport_height,
        }
    }
}

/// A parsed media query (one comma-separated entry).
#[derive(Clone, Debug, PartialEq)]
pub enum MediaQuery {
    /// Matches everything.
    Always,
    /// Matches nothing.
    Never,
    /// Media type (`screen`, `all`, `print`, …).
    MediaType(String),
    /// Feature test `(name: value)` or boolean `(name)`.
    Feature { name: String, value: Option<String> },
    /// Logical negation of the inner query.
    Not(Box<MediaQuery>),
    /// All sub-queries must match.
    And(Vec<MediaQuery>),
    /// Any sub-query must match.
    Or(Vec<MediaQuery>),
}

impl MediaQuery {
    /// Evaluate this query against a media context.
    pub fn matches(&self, ctx: &MediaContext) -> bool {
        match self {
            Self::Always => true,
            Self::Never => false,
            Self::MediaType(t) => match t.as_str() {
                "all" | "screen" => true,
                "print" => false,
                _ => false,
            },
            Self::Feature { name, value } => eval_feature(name, value.as_deref(), ctx),
            Self::Not(inner) => !inner.matches(ctx),
            Self::And(parts) => parts.iter().all(|p| p.matches(ctx)),
            Self::Or(parts) => parts.iter().any(|p| p.matches(ctx)),
        }
    }
}

/// Parse a comma-separated media query list from tokens.
///
/// Returns `None` when the list is empty (meaning "no media restriction" at
/// `@import` time) or invalid; invalid entries evaluate to [`MediaQuery::Never`].
pub fn parse_media_query_list(toks: &[Token]) -> Option<MediaQuery> {
    let parts = crate::values::split_commas(toks);
    let mut queries = Vec::new();
    for part in parts {
        if part.is_empty() {
            continue;
        }
        queries.push(parse_query(part));
    }
    if queries.is_empty() {
        return None;
    }
    if queries.len() == 1 {
        Some(queries.remove(0))
    } else {
        Some(MediaQuery::Or(queries))
    }
}

fn parse_query(toks: &[Token]) -> MediaQuery {
    let toks = trim_ws(toks);
    if toks.is_empty() {
        return MediaQuery::Never;
    }
    if let Token::Ident(first) = &toks[0] {
        if first.eq_ignore_ascii_case("not") {
            let rest = trim_ws(&toks[1..]);
            if rest.is_empty() {
                return MediaQuery::Never;
            }
            return MediaQuery::Not(Box::new(parse_query(rest)));
        }
    }
    let mut p = MqParser { toks, pos: 0 };
    match p.parse_or() {
        Some(q) => {
            p.skip_ws();
            if p.pos == p.toks.len() {
                q
            } else {
                MediaQuery::Never
            }
        }
        None => MediaQuery::Never,
    }
}

struct MqParser<'a> {
    toks: &'a [Token],
    pos: usize,
}

impl<'a> MqParser<'a> {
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
        if let Some(Token::Ident(s)) = self.peek() {
            if s.eq_ignore_ascii_case(name) {
                self.pos += 1;
                return true;
            }
        }
        false
    }

    fn parse_or(&mut self) -> Option<MediaQuery> {
        let mut parts = vec![self.parse_and()?];
        while self.eat_ident("or") {
            parts.push(self.parse_and()?);
        }
        if parts.len() == 1 {
            Some(parts.remove(0))
        } else {
            Some(MediaQuery::Or(parts))
        }
    }

    fn parse_and(&mut self) -> Option<MediaQuery> {
        let mut parts = vec![self.parse_primary()?];
        while self.eat_ident("and") {
            parts.push(self.parse_primary()?);
        }
        if parts.len() == 1 {
            Some(parts.remove(0))
        } else {
            Some(MediaQuery::And(parts))
        }
    }

    fn parse_primary(&mut self) -> Option<MediaQuery> {
        self.skip_ws();
        match self.peek().cloned()? {
            Token::Ident(s) => {
                self.pos += 1;
                let lower = s.to_ascii_lowercase();
                if lower == "not" {
                    let inner = self.parse_primary()?;
                    Some(MediaQuery::Not(Box::new(inner)))
                } else if lower == "only" {
                    self.parse_primary()
                } else if lower == "all" || lower == "screen" || lower == "print" {
                    Some(MediaQuery::MediaType(lower))
                } else {
                    // Unknown media type never matches.
                    Some(MediaQuery::Never)
                }
            }
            Token::LParen => {
                self.pos += 1;
                let start = self.pos;
                let mut depth = 1i32;
                while let Some(t) = self.toks.get(self.pos) {
                    match t {
                        Token::LParen => depth += 1,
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
                self.pos += 1; // consume ')'
                parse_feature_or_condition(inner)
            }
            _ => None,
        }
    }
}

fn parse_feature_or_condition(inner: &[Token]) -> Option<MediaQuery> {
    let inner = trim_ws(inner);
    if inner.is_empty() {
        return None;
    }
    // Look for a top-level colon -> feature `name: value`.
    let mut depth = 0i32;
    let mut colon = None;
    for (i, t) in inner.iter().enumerate() {
        match t {
            Token::LParen | Token::LBracket | Token::Function(_) => depth += 1,
            Token::RParen | Token::RBracket => depth -= 1,
            Token::Colon if depth == 0 => {
                colon = Some(i);
                break;
            }
            _ => {}
        }
    }
    if let Some(ci) = colon {
        let name_toks = trim_ws(&inner[..ci]);
        let value_toks = trim_ws(&inner[ci + 1..]);
        let name = match name_toks {
            [Token::Ident(s)] => s.to_ascii_lowercase(),
            _ => return Some(MediaQuery::Never),
        };
        let value = tokens_to_string(value_toks);
        return Some(MediaQuery::Feature {
            name,
            value: Some(value),
        });
    }
    // Boolean feature: a single identifier.
    if let [Token::Ident(name)] = inner {
        return Some(MediaQuery::Feature {
            name: name.to_ascii_lowercase(),
            value: None,
        });
    }
    // Nested condition.
    let mut p = MqParser {
        toks: inner,
        pos: 0,
    };
    let q = p.parse_or()?;
    p.skip_ws();
    if p.pos == p.toks.len() {
        Some(q)
    } else {
        Some(MediaQuery::Never)
    }
}

fn eval_feature(name: &str, value: Option<&str>, ctx: &MediaContext) -> bool {
    let Some(value) = value else {
        return matches!(name, "color" | "width" | "height" | "hover" | "pointer");
    };
    let value = value.trim();
    let lower = value.to_ascii_lowercase();
    match name {
        "min-width" => eval_len_px(value, ctx).is_some_and(|px| ctx.viewport_width >= px),
        "max-width" => eval_len_px(value, ctx).is_some_and(|px| ctx.viewport_width <= px),
        "min-height" => eval_len_px(value, ctx).is_some_and(|px| ctx.viewport_height >= px),
        "max-height" => eval_len_px(value, ctx).is_some_and(|px| ctx.viewport_height <= px),
        "width" => eval_len_px(value, ctx).is_some_and(|px| (ctx.viewport_width - px).abs() < 0.5),
        "height" => {
            eval_len_px(value, ctx).is_some_and(|px| (ctx.viewport_height - px).abs() < 0.5)
        }
        "orientation" => match lower.as_str() {
            "landscape" => ctx.viewport_width >= ctx.viewport_height,
            "portrait" => ctx.viewport_width < ctx.viewport_height,
            _ => false,
        },
        "prefers-color-scheme" => match lower.as_str() {
            "dark" => ctx.prefers_dark,
            "light" => !ctx.prefers_dark,
            _ => false,
        },
        "prefers-reduced-motion" => match lower.as_str() {
            "reduce" => ctx.prefers_reduced_motion,
            "no-preference" => !ctx.prefers_reduced_motion,
            _ => false,
        },
        "aspect-ratio" => {
            let parts: Vec<&str> = value.split('/').map(|s| s.trim()).collect();
            let ratio = if parts.len() == 2 {
                match (parts[0].parse::<f32>(), parts[1].parse::<f32>()) {
                    (Ok(a), Ok(b)) if b != 0.0 => a / b,
                    _ => return false,
                }
            } else {
                match value.parse::<f32>() {
                    Ok(v) => v,
                    Err(_) => return false,
                }
            };
            let actual = if ctx.viewport_height != 0.0 {
                ctx.viewport_width / ctx.viewport_height
            } else {
                return false;
            };
            (actual - ratio).abs() < 0.01
        }
        _ => false,
    }
}

fn eval_len_px(value: &str, ctx: &MediaContext) -> Option<f32> {
    let toks = crate::tokenizer::tokenize(value);
    let rctx = ctx.resolve();
    match crate::values::parse_length_value(&toks[..toks.len().saturating_sub(1)], &rctx)? {
        crate::values::LengthValue::Px(px) => Some(px),
        _ => None,
    }
}
