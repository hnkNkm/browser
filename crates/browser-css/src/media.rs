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
            line_height: 16.0 * 1.2,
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
    // Range feature syntax: `(width >= 768px)`, `(768px <= width)` and
    // `(400px <= width <= 800px)`. The operator is stored with the value so
    // the public `MediaQuery::Feature` shape (and engine serialization) stays
    // unchanged; `eval_feature` recognizes a leading comparison operator.
    if let Some(range) = parse_range_feature(inner) {
        return Some(range);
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
        return matches!(
            name,
            "color"
                | "width"
                | "height"
                | "device-width"
                | "device-height"
                | "aspect-ratio"
                | "resolution"
                | "hover"
                | "pointer"
        );
    };
    let value = value.trim();
    if let Some((op, operand)) = split_range_value(value) {
        return eval_range_feature(name, op, operand, ctx);
    }
    let lower = value.to_ascii_lowercase();
    match name {
        "min-width" | "min-device-width" => {
            eval_len_px(value, ctx).is_some_and(|px| ctx.viewport_width >= px)
        }
        "max-width" | "max-device-width" => {
            eval_len_px(value, ctx).is_some_and(|px| ctx.viewport_width <= px)
        }
        "min-height" | "min-device-height" => {
            eval_len_px(value, ctx).is_some_and(|px| ctx.viewport_height >= px)
        }
        "max-height" | "max-device-height" => {
            eval_len_px(value, ctx).is_some_and(|px| ctx.viewport_height <= px)
        }
        "width" | "device-width" => {
            eval_len_px(value, ctx).is_some_and(|px| (ctx.viewport_width - px).abs() < 0.5)
        }
        "height" | "device-height" => {
            eval_len_px(value, ctx).is_some_and(|px| (ctx.viewport_height - px).abs() < 0.5)
        }
        "min-aspect-ratio" | "min-device-aspect-ratio" => parse_ratio(value)
            .zip(viewport_ratio(ctx))
            .is_some_and(|(target, actual)| actual >= target),
        "max-aspect-ratio" | "max-device-aspect-ratio" => parse_ratio(value)
            .zip(viewport_ratio(ctx))
            .is_some_and(|(target, actual)| actual <= target),
        "min-resolution" => {
            parse_resolution(value).is_some_and(|dppx| DEFAULT_RESOLUTION_DPPX >= dppx)
        }
        "max-resolution" => {
            parse_resolution(value).is_some_and(|dppx| DEFAULT_RESOLUTION_DPPX <= dppx)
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
        "aspect-ratio" | "device-aspect-ratio" => {
            let Some(ratio) = parse_ratio(value) else {
                return false;
            };
            let Some(actual) = viewport_ratio(ctx) else {
                return false;
            };
            (actual - ratio).abs() < 0.01
        }
        "resolution" => parse_resolution(value)
            .is_some_and(|dppx| (DEFAULT_RESOLUTION_DPPX - dppx).abs() < 0.0001),
        _ => false,
    }
}

/// Deterministic screen resolution used to evaluate `resolution` queries.
const DEFAULT_RESOLUTION_DPPX: f32 = 1.0;

fn viewport_ratio(ctx: &MediaContext) -> Option<f32> {
    if ctx.viewport_height != 0.0 && ctx.viewport_height.is_finite() {
        Some(ctx.viewport_width / ctx.viewport_height)
    } else {
        None
    }
}

fn parse_ratio(value: &str) -> Option<f32> {
    let parts: Vec<&str> = value.split('/').map(|s| s.trim()).collect();
    let ratio = if parts.len() == 2 {
        let a = parts[0].parse::<f32>().ok()?;
        let b = parts[1].parse::<f32>().ok()?;
        if b == 0.0 {
            return None;
        }
        a / b
    } else if parts.len() == 1 {
        value.trim().parse::<f32>().ok()?
    } else {
        return None;
    };
    if ratio.is_finite() && ratio >= 0.0 {
        Some(ratio)
    } else {
        None
    }
}

fn parse_resolution(value: &str) -> Option<f32> {
    let lower = value.trim().to_ascii_lowercase();
    let (num, factor) = if let Some(v) = lower.strip_suffix("dppx") {
        (v, 1.0)
    } else if let Some(v) = lower.strip_suffix("dpcm") {
        (v, 1.0 / 37.795_276)
    } else if let Some(v) = lower.strip_suffix("dpi") {
        (v, 1.0 / 96.0)
    } else if let Some(v) = lower.strip_suffix('x') {
        (v, 1.0)
    } else {
        (lower.as_str(), 1.0)
    };
    let n = num.trim().parse::<f32>().ok()?;
    if n.is_finite() && n >= 0.0 {
        Some(n * factor)
    } else {
        None
    }
}

fn split_range_value(value: &str) -> Option<(&str, &str)> {
    for op in ["<=", ">=", "<", ">", "="] {
        if let Some(rest) = value.strip_prefix(op) {
            let rest = rest.trim();
            if !rest.is_empty() {
                return Some((op, rest));
            }
        }
    }
    None
}

fn flip_operator(op: &str) -> &str {
    match op {
        "<" => ">",
        "<=" => ">=",
        ">" => "<",
        ">=" => "<=",
        other => other,
    }
}

/// One top-level comparison operator found in a range feature.
struct RangeOp<'a> {
    start: usize,
    end: usize,
    op: &'a str,
}

fn find_range_ops(inner: &[Token]) -> Vec<RangeOp<'static>> {
    let mut ops = Vec::new();
    let mut depth = 0i32;
    let mut i = 0usize;
    while i < inner.len() {
        match &inner[i] {
            Token::LParen | Token::LBracket | Token::Function(_) => depth += 1,
            Token::RParen | Token::RBracket => depth -= 1,
            Token::Delim(c) if depth == 0 && matches!(c, '<' | '>' | '=') => {
                let op: &'static str = if *c == '=' {
                    "="
                } else if matches!(inner.get(i + 1), Some(Token::Delim('='))) {
                    if *c == '<' { "<=" } else { ">=" }
                } else if *c == '<' {
                    "<"
                } else {
                    ">"
                };
                let end = if op.len() == 2 { i + 2 } else { i + 1 };
                ops.push(RangeOp { start: i, end, op });
                i = end;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    ops
}

fn parse_range_feature(inner: &[Token]) -> Option<MediaQuery> {
    let ops = find_range_ops(inner);
    match ops.as_slice() {
        [] => None,
        [op] => {
            let left = trim_ws(&inner[..op.start]);
            let right = trim_ws(&inner[op.end..]);
            if left.is_empty() || right.is_empty() {
                return Some(MediaQuery::Never);
            }
            if let [Token::Ident(name)] = left {
                let value = format!("{}{}", op.op, tokens_to_string(right));
                return Some(MediaQuery::Feature {
                    name: name.to_ascii_lowercase(),
                    value: Some(value),
                });
            }
            if let [Token::Ident(name)] = right {
                let value = format!("{}{}", flip_operator(op.op), tokens_to_string(left));
                return Some(MediaQuery::Feature {
                    name: name.to_ascii_lowercase(),
                    value: Some(value),
                });
            }
            Some(MediaQuery::Never)
        }
        [first, second] => {
            let left = trim_ws(&inner[..first.start]);
            let middle = trim_ws(&inner[first.end..second.start]);
            let right = trim_ws(&inner[second.end..]);
            let [Token::Ident(name)] = middle else {
                return Some(MediaQuery::Never);
            };
            if left.is_empty() || right.is_empty() {
                return Some(MediaQuery::Never);
            }
            let name = name.to_ascii_lowercase();
            let first_value = format!("{}{}", flip_operator(first.op), tokens_to_string(left));
            let second_value = format!("{}{}", second.op, tokens_to_string(right));
            Some(MediaQuery::And(vec![
                MediaQuery::Feature {
                    name: name.clone(),
                    value: Some(first_value),
                },
                MediaQuery::Feature {
                    name,
                    value: Some(second_value),
                },
            ]))
        }
        _ => Some(MediaQuery::Never),
    }
}

fn compare_range(actual: f32, target: f32, op: &str) -> bool {
    const EPS: f32 = 0.001;
    match op {
        "<" => actual < target - EPS,
        "<=" => actual <= target + EPS,
        ">" => actual > target + EPS,
        ">=" => actual >= target - EPS,
        "=" => (actual - target).abs() <= EPS,
        _ => false,
    }
}

fn eval_range_feature(name: &str, op: &str, operand: &str, ctx: &MediaContext) -> bool {
    match name {
        "width" | "device-width" => eval_len_px(operand, ctx)
            .is_some_and(|target| compare_range(ctx.viewport_width, target, op)),
        "height" | "device-height" => eval_len_px(operand, ctx)
            .is_some_and(|target| compare_range(ctx.viewport_height, target, op)),
        "aspect-ratio" | "device-aspect-ratio" => parse_ratio(operand)
            .zip(viewport_ratio(ctx))
            .is_some_and(|(target, actual)| compare_range(actual, target, op)),
        "resolution" => parse_resolution(operand)
            .is_some_and(|target| compare_range(DEFAULT_RESOLUTION_DPPX, target, op)),
        _ => false,
    }
}

fn eval_len_px(value: &str, ctx: &MediaContext) -> Option<f32> {
    let toks = crate::tokenizer::tokenize(value);
    let rctx = ctx.resolve();
    match crate::values::parse_length_value(&toks[..toks.len().saturating_sub(1)], &rctx)? {
        crate::values::LengthValue::Px(px) => Some(px),
        crate::values::LengthValue::Math(e) => {
            let px = e.resolve(rctx.viewport_width);
            px.is_finite().then_some(px)
        }
        _ => None,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn matches(css: &str, ctx: &MediaContext) -> bool {
        let toks = crate::tokenizer::tokenize(css);
        parse_media_query_list(&toks)
            .expect("valid media query")
            .matches(ctx)
    }

    fn ctx(w: f32, h: f32) -> MediaContext {
        MediaContext {
            viewport_width: w,
            viewport_height: h,
            prefers_dark: false,
            prefers_reduced_motion: false,
        }
    }

    #[test]
    fn range_syntax_width_height_device_and_whitespace() {
        let c = ctx(800.0, 600.0);
        assert!(matches("(width>=768px)", &c));
        assert!(!matches("(width>=900px)", &c));
        assert!(matches("(width <= 800px)", &c));
        assert!(!matches("(width <= 767.98px)", &c));
        assert!(matches("(width<=767.98px)", &ctx(767.98, 600.0)));
        assert!(matches("(height<=500px)", &ctx(800.0, 500.0)));
        assert!(!matches("(height<=500px)", &c));
        assert!(matches("(height > 599px)", &c));
        assert!(!matches("(height > 600px)", &c));
        assert!(matches("(768px <= width)", &c));
        assert!(!matches("(900px <= width)", &c));
        assert!(matches("(500px < height)", &c));
        assert!(matches("(600px >= height)", &c));
        assert!(matches("(device-width >= 800px)", &c));
        assert!(matches("(device-height <= 600px)", &c));
        assert!(matches("(400px <= width <= 800px)", &c));
        assert!(!matches("(400px <= width < 800px)", &c));
        assert!(!matches("(width >= 400px) and (width > 800px)", &c));
        assert!(matches("(width > 500px) and (width < 1000px)", &c));
    }

    #[test]
    fn range_syntax_ratio_and_resolution() {
        let c = ctx(800.0, 600.0);
        assert!(matches("(aspect-ratio >= 4/3)", &c));
        assert!(matches("(aspect-ratio <= 4 / 3)", &c));
        assert!(!matches("(aspect-ratio >= 16/9)", &c));
        assert!(matches("(16/9 <= aspect-ratio)", &ctx(1920.0, 1080.0)));
        assert!(matches("(resolution>=2dpi)", &c));
        assert!(matches("(resolution >= 96dpi)", &c));
        assert!(!matches("(resolution >= 2dppx)", &c));
        assert!(matches("(resolution <= 1dppx)", &c));
        assert!(!matches("(min-resolution: 2dppx)", &ctx(1920.0, 1080.0)));
        assert!(matches("(max-resolution: 2dppx)", &c));
    }

    #[test]
    fn legacy_and_roundtrip_colon_range_syntax_preserved() {
        let c = ctx(800.0, 600.0);
        assert!(matches("(min-width: 768px)", &c));
        assert!(matches("(max-width: 800px)", &c));
        assert!(matches("(width: 800px)", &c));
        assert!(matches("screen and (min-width: 600px)", &c));
        assert!(matches("(width>=768px) and (height>=500px)", &c));
        assert!(!matches("print and (width>=768px)", &c));
        assert!(matches("not print", &c));
        // Engine serialization renders ranges as `(width: >=768px)`; the
        // evaluator accepts that internal round-trip form.
        assert!(matches("(width: >=768px)", &c));
        assert!(!matches("(width: >800px)", &c));
    }
}
