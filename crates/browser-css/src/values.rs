//! CSS value primitives: lengths, `calc()`, colors, keywords and token helpers.

use browser_common::Color;

use crate::tokenizer::Token;

/// A parsed CSS length with its unit.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum LengthUnit {
    Px,
    Em,
    Rem,
    Percent,
    Vw,
    Vh,
    Vmin,
    Vmax,
    Ch,
    Ex,
    Pt,
    Pc,
    In,
    Cm,
    Mm,
    Q,
}

impl LengthUnit {
    /// Parse a unit identifier (case-insensitive).
    pub fn parse(unit: &str) -> Option<Self> {
        Some(match unit.to_ascii_lowercase().as_str() {
            "px" => Self::Px,
            "em" => Self::Em,
            "rem" => Self::Rem,
            "%" => Self::Percent,
            "vw" => Self::Vw,
            "vh" => Self::Vh,
            "vmin" => Self::Vmin,
            "vmax" => Self::Vmax,
            "ch" => Self::Ch,
            "ex" => Self::Ex,
            "pt" => Self::Pt,
            "pc" => Self::Pc,
            "in" => Self::In,
            "cm" => Self::Cm,
            "mm" => Self::Mm,
            "q" => Self::Q,
            _ => return None,
        })
    }

    fn absolute_px_factor(self) -> Option<f32> {
        Some(match self {
            Self::Px => 1.0,
            Self::Pt => 96.0 / 72.0,
            Self::Pc => 16.0,
            Self::In => 96.0,
            Self::Cm => 96.0 / 2.54,
            Self::Mm => 96.0 / 25.4,
            Self::Q => 96.0 / 101.6,
            _ => return None,
        })
    }
}

/// A CSS length (`10px`, `1.5em`, `50%`, …).
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct CssLength {
    pub value: f32,
    pub unit: LengthUnit,
}

impl CssLength {
    /// Zero pixels.
    pub const ZERO: Self = Self {
        value: 0.0,
        unit: LengthUnit::Px,
    };

    /// Construct a length.
    pub const fn new(value: f32, unit: LengthUnit) -> Self {
        Self { value, unit }
    }

    /// Resolve to CSS pixels given font/viewport context.
    pub fn to_px(&self, ctx: &ResolveContext) -> Option<f32> {
        Some(match self.unit {
            LengthUnit::Px => self.value,
            LengthUnit::Em => self.value * ctx.font_size,
            LengthUnit::Rem => self.value * ctx.root_font_size,
            LengthUnit::Vw => self.value * ctx.viewport_width / 100.0,
            LengthUnit::Vh => self.value * ctx.viewport_height / 100.0,
            LengthUnit::Vmin => self.value * ctx.viewport_width.min(ctx.viewport_height) / 100.0,
            LengthUnit::Vmax => self.value * ctx.viewport_width.max(ctx.viewport_height) / 100.0,
            LengthUnit::Ch => self.value * ctx.font_size * 0.5,
            LengthUnit::Ex => self.value * ctx.font_size * 0.5,
            LengthUnit::Percent => return None,
            other => self.value * other.absolute_px_factor()?,
        })
    }
}

/// Context used to resolve lengths at computed-value time.
#[derive(Copy, Clone, Debug)]
pub struct ResolveContext {
    pub font_size: f32,
    pub root_font_size: f32,
    pub viewport_width: f32,
    pub viewport_height: f32,
}

impl Default for ResolveContext {
    fn default() -> Self {
        Self {
            font_size: 16.0,
            root_font_size: 16.0,
            viewport_width: 800.0,
            viewport_height: 600.0,
        }
    }
}

/// Result of evaluating a length / `calc()` expression: `px + percent%` of the
/// containing block.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct CalcValue {
    pub px: f32,
    pub percent: f32,
}

impl CalcValue {
    pub const ZERO: Self = Self {
        px: 0.0,
        percent: 0.0,
    };

    pub const fn px(px: f32) -> Self {
        Self { px, percent: 0.0 }
    }

    /// Resolve against a containing-block size.
    pub fn resolve(&self, containing_block: f32) -> f32 {
        self.px + self.percent * containing_block / 100.0
    }
}

/// A specified length / percentage / calc / keyword.
#[derive(Clone, Debug, PartialEq, Default)]
pub enum LengthValue {
    /// `auto`
    #[default]
    Auto,
    /// Pure px result (em/rem/vw resolved at computed time).
    Px(f32),
    /// Pure percentage of containing block.
    Percent(f32),
    /// Mixed px + percentage, e.g. `calc(100% - 20px)`.
    Calc(CalcValue),
    /// Keyword other than auto (e.g. `none`, `max-content`, `fit-content`).
    Keyword(String),
}

impl LengthValue {
    /// Whether this value is definite (not `auto`/keyword).
    pub fn is_definite(&self) -> bool {
        matches!(self, Self::Px(_) | Self::Percent(_) | Self::Calc(_))
    }

    /// Resolve to px against a containing block, if definite.
    pub fn resolve_px(&self, containing_block: f32) -> Option<f32> {
        Some(match self {
            Self::Px(px) => *px,
            Self::Percent(p) => *p * containing_block / 100.0,
            Self::Calc(c) => c.resolve(containing_block),
            _ => return None,
        })
    }
}

/// Trim leading/trailing whitespace tokens and trailing EOF markers.
pub fn trim_ws(mut toks: &[Token]) -> &[Token] {
    while matches!(toks.first(), Some(Token::Whitespace | Token::Eof)) {
        toks = &toks[1..];
    }
    while matches!(toks.last(), Some(Token::Whitespace | Token::Eof)) {
        toks = &toks[..toks.len() - 1];
    }
    toks
}

/// Split a token slice on top-level commas, trimming whitespace around each part.
pub fn split_commas(toks: &[Token]) -> Vec<&[Token]> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    for (i, t) in toks.iter().enumerate() {
        match t {
            Token::LParen | Token::LBracket | Token::LBrace | Token::Function(_) => depth += 1,
            Token::RParen | Token::RBracket | Token::RBrace => depth = depth.saturating_sub(1),
            Token::Comma if depth == 0 => {
                out.push(trim_ws(&toks[start..i]));
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(trim_ws(&toks[start..]));
    out
}

/// Split a token slice on top-level whitespace (outside parentheses).
pub fn split_whitespace(toks: &[Token]) -> Vec<&[Token]> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start: Option<usize> = None;
    for (i, t) in toks.iter().enumerate() {
        match t {
            Token::LParen | Token::LBracket | Token::LBrace | Token::Function(_) => {
                depth += 1;
                start.get_or_insert(i);
            }
            Token::RParen | Token::RBracket | Token::RBrace => {
                depth = depth.saturating_sub(1);
                start.get_or_insert(i);
            }
            Token::Whitespace if depth <= 0 => {
                if let Some(s) = start.take() {
                    out.push(trim_ws(&toks[s..i]));
                }
            }
            _ => {
                start.get_or_insert(i);
            }
        }
    }
    if let Some(s) = start {
        out.push(trim_ws(&toks[s..]));
    }
    out
}

/// Serialize tokens back to CSS text (for custom properties and `content`).
pub fn tokens_to_string(toks: &[Token]) -> String {
    let mut out = String::new();
    let mut prev_ws = false;
    for t in toks {
        if t.is_whitespace() {
            if !prev_ws && !out.is_empty() {
                out.push(' ');
            }
            prev_ws = true;
            continue;
        }
        prev_ws = false;
        match t {
            Token::Ident(s) => out.push_str(s),
            Token::Function(s) => {
                out.push_str(s);
                out.push('(');
            }
            Token::AtKeyword(s) => {
                out.push('@');
                out.push_str(s);
            }
            Token::Hash(s) => {
                out.push('#');
                out.push_str(s);
            }
            Token::String(s) => {
                out.push('"');
                for c in s.chars() {
                    if c == '"' || c == '\\' {
                        out.push('\\');
                    }
                    out.push(c);
                }
                out.push('"');
            }
            Token::Url(u) => {
                out.push_str("url(");
                out.push_str(u);
                out.push(')');
            }
            Token::Number(n) => out.push_str(&fmt_num(*n)),
            Token::Percentage(n) => {
                out.push_str(&fmt_num(*n));
                out.push('%');
            }
            Token::Dimension(n, u) => {
                out.push_str(&fmt_num(*n));
                out.push_str(u);
            }
            Token::Delim(c) => out.push(*c),
            Token::Colon => out.push(':'),
            Token::Semicolon => out.push(';'),
            Token::Comma => out.push(','),
            Token::LBracket => out.push('['),
            Token::RBracket => out.push(']'),
            Token::LParen => out.push('('),
            Token::RParen => out.push(')'),
            Token::LBrace => out.push('{'),
            Token::RBrace => out.push('}'),
            Token::Whitespace => {}
            Token::Cdo => out.push_str("<!--"),
            Token::Cdc => out.push_str("-->"),
            Token::Eof => {}
        }
    }
    out
}

fn fmt_num(n: f32) -> String {
    if n == n.trunc() && n.abs() < 1e9 {
        format!("{}", n as i64)
    } else {
        format!("{n}")
    }
}

/// Parse a single length/percentage token. Returns `None` for non-lengths.
pub fn parse_length_token(tok: &Token) -> Option<CssLength> {
    match tok {
        Token::Number(n) if *n == 0.0 => Some(CssLength::ZERO),
        Token::Dimension(n, u) => Some(CssLength::new(*n, LengthUnit::parse(u)?)),
        Token::Percentage(n) => Some(CssLength::new(*n, LengthUnit::Percent)),
        _ => None,
    }
}

/// Parse a length token that must not be a percentage (for border widths etc.).
pub fn parse_absolute_length_token(tok: &Token) -> Option<CssLength> {
    let l = parse_length_token(tok)?;
    if l.unit == LengthUnit::Percent {
        None
    } else {
        Some(l)
    }
}

/// Parse a token slice into a [`LengthValue`], resolving `em`/`rem`/`vw`/`vh`
/// and `calc()` at computed-value time with `ctx`. Percentages are preserved.
///
/// Returns `None` if the tokens are not a length or a recognized keyword.
pub fn parse_length_value(toks: &[Token], ctx: &ResolveCtx) -> Option<LengthValue> {
    let toks = trim_ws(toks);
    if toks.is_empty() {
        return None;
    }
    if toks.len() == 1 {
        if let Some(lv) = parse_single_length(&toks[0], ctx) {
            return Some(lv);
        }
    }
    if let Token::Function(name) = &toks[0] {
        if name.eq_ignore_ascii_case("calc") && matches!(toks.last(), Some(Token::RParen)) {
            let inner = &toks[1..toks.len() - 1];
            let cv = evaluate_calc(inner, ctx)?;
            return Some(length_from_calc(cv));
        }
    }
    None
}

/// Length resolution context shared by value parsing.
pub type ResolveCtx = ResolveContext;

fn parse_single_length(tok: &Token, ctx: &ResolveContext) -> Option<LengthValue> {
    let l = parse_length_token(tok)?;
    if l.unit == LengthUnit::Percent {
        return Some(LengthValue::Percent(l.value));
    }
    l.to_px(ctx).map(LengthValue::Px)
}

fn length_from_calc(cv: CalcValue) -> LengthValue {
    if cv.percent == 0.0 {
        LengthValue::Px(cv.px)
    } else if cv.px == 0.0 {
        LengthValue::Percent(cv.percent)
    } else {
        LengthValue::Calc(cv)
    }
}

/// Evaluate a `calc()` expression (tokens between the parentheses) into
/// `px + percent%`. Supports `+`, `-`, `*`, `/`, parentheses and nested calc.
pub fn evaluate_calc(toks: &[Token], ctx: &ResolveContext) -> Option<CalcValue> {
    let mut p = CalcParser {
        toks: trim_ws(toks),
        pos: 0,
        ctx,
    };
    let v = p.parse_expr()?;
    p.skip_ws();
    if p.pos != p.toks.len() {
        return None;
    }
    if !v.px.is_finite() || !v.percent.is_finite() {
        return None;
    }
    Some(v)
}

struct CalcParser<'a> {
    toks: &'a [Token],
    pos: usize,
    ctx: &'a ResolveContext,
}

impl<'a> CalcParser<'a> {
    fn skip_ws(&mut self) {
        while matches!(self.toks.get(self.pos), Some(Token::Whitespace)) {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<&Token> {
        self.toks.get(self.pos)
    }

    fn parse_expr(&mut self) -> Option<CalcValue> {
        let mut lhs = self.parse_term()?;
        loop {
            self.skip_ws();
            let negate = match self.peek() {
                Some(Token::Delim('+')) => false,
                Some(Token::Delim('-')) => true,
                _ => break,
            };
            self.pos += 1;
            let rhs = self.parse_term()?;
            if negate {
                lhs = CalcValue {
                    px: lhs.px - rhs.px,
                    percent: lhs.percent - rhs.percent,
                };
            } else {
                lhs = CalcValue {
                    px: lhs.px + rhs.px,
                    percent: lhs.percent + rhs.percent,
                };
            }
        }
        Some(lhs)
    }

    fn parse_term(&mut self) -> Option<CalcValue> {
        let mut lhs = self.parse_factor()?;
        loop {
            self.skip_ws();
            let op = match self.peek() {
                Some(Token::Delim('*')) => '*',
                Some(Token::Delim('/')) => '/',
                _ => break,
            };
            self.pos += 1;
            let rhs = self.parse_factor()?;
            if op == '*' {
                if rhs.percent == 0.0 {
                    lhs = CalcValue {
                        px: lhs.px * rhs.px,
                        percent: lhs.percent * rhs.px,
                    };
                } else if lhs.percent == 0.0 && lhs.px == 0.0 {
                    lhs = CalcValue {
                        px: 0.0,
                        percent: rhs.percent,
                    };
                } else if lhs.percent == 0.0 {
                    lhs = CalcValue {
                        px: rhs.percent * lhs.px,
                        percent: 0.0,
                    };
                } else {
                    return None;
                }
            } else {
                if rhs.percent != 0.0 || rhs.px == 0.0 {
                    return None;
                }
                lhs = CalcValue {
                    px: lhs.px / rhs.px,
                    percent: lhs.percent / rhs.px,
                };
            }
        }
        Some(lhs)
    }

    fn parse_factor(&mut self) -> Option<CalcValue> {
        self.skip_ws();
        let tok = self.peek()?.clone();
        match tok {
            Token::LParen => {
                self.pos += 1;
                let v = self.parse_expr()?;
                self.skip_ws();
                if !matches!(self.peek(), Some(Token::RParen)) {
                    return None;
                }
                self.pos += 1;
                Some(v)
            }
            Token::Function(name) if name.eq_ignore_ascii_case("calc") => {
                self.pos += 1;
                let v = self.parse_expr()?;
                self.skip_ws();
                if !matches!(self.peek(), Some(Token::RParen)) {
                    return None;
                }
                self.pos += 1;
                Some(v)
            }
            Token::Number(n) => {
                self.pos += 1;
                Some(CalcValue {
                    px: n,
                    percent: 0.0,
                })
            }
            other => {
                let l = parse_length_token(&other)?;
                self.pos += 1;
                if l.unit == LengthUnit::Percent {
                    Some(CalcValue {
                        px: 0.0,
                        percent: l.value,
                    })
                } else {
                    Some(CalcValue {
                        px: l.to_px(self.ctx)?,
                        percent: 0.0,
                    })
                }
            }
        }
    }
}

/// Parse a CSS color from a token slice (supports hex, named colors, rgb/rgba,
/// hsl/hsla, `transparent`). Returns `None` for `currentColor` or invalid values.
pub fn parse_color_tokens(toks: &[Token]) -> Option<Color> {
    let toks = trim_ws(toks);
    if toks.len() != 1 {
        // Function form spans multiple tokens; handle below.
        return parse_color_function(toks);
    }
    match &toks[0] {
        Token::Hash(h) => parse_hex_color(h),
        Token::Ident(name) => parse_named_color(name),
        Token::Function(_) => parse_color_function(toks),
        _ => None,
    }
}

fn parse_hex_color(h: &str) -> Option<Color> {
    let bytes = h.as_bytes();
    if !bytes.iter().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let nibble = |b: u8| -> Option<u8> { (b as char).to_digit(16).map(|d| d as u8) };
    match bytes.len() {
        3 => {
            let r = nibble(bytes[0])?;
            let g = nibble(bytes[1])?;
            let b = nibble(bytes[2])?;
            Some(Color::rgb(r * 17, g * 17, b * 17))
        }
        4 => {
            let r = nibble(bytes[0])?;
            let g = nibble(bytes[1])?;
            let b = nibble(bytes[2])?;
            let a = nibble(bytes[3])?;
            Some(Color::rgba(r * 17, g * 17, b * 17, a * 17))
        }
        6 => {
            let v = u32::from_str_radix(h, 16).ok()?;
            Some(Color::hex(v))
        }
        8 => {
            let v = u32::from_str_radix(h, 16).ok()?;
            Some(Color::hex_rgba(v))
        }
        _ => None,
    }
}

fn parse_color_function(toks: &[Token]) -> Option<Color> {
    let Token::Function(name) = toks.first()? else {
        return None;
    };
    if !matches!(toks.last(), Some(Token::RParen)) {
        return None;
    }
    let inner = &toks[1..toks.len() - 1];
    let args = split_commas(inner);
    let lname = name.to_ascii_lowercase();
    match lname.as_str() {
        "rgb" | "rgba" => {
            if args.len() < 3 {
                // Space-separated syntax: rgb(255 0 0 / 50%).
                let parts = split_whitespace(inner);
                return parse_rgb_components(&parts);
            }
            let mut parts: Vec<&[Token]> = args.clone();
            // Handle `rgb(255 0 0 / 0.5)` with a single comma-less arg.
            if args.len() == 1 {
                let slash_parts = split_slash(args[0]);
                let mut combined = Vec::new();
                for s in slash_parts {
                    combined.extend(split_whitespace(s));
                }
                parts = combined;
            }
            parse_rgb_components(&parts)
        }
        "hsl" | "hsla" => {
            let parts: Vec<&[Token]> = if args.len() >= 3 {
                args
            } else {
                split_whitespace(inner)
            };
            parse_hsl_components(&parts)
        }
        _ => None,
    }
}

fn split_slash(toks: &[Token]) -> Vec<&[Token]> {
    let mut out = Vec::new();
    let mut start = 0;
    for (i, t) in toks.iter().enumerate() {
        if matches!(t, Token::Delim('/')) {
            out.push(trim_ws(&toks[start..i]));
            start = i + 1;
        }
    }
    out.push(trim_ws(&toks[start..]));
    out
}

fn parse_channel(part: &[Token]) -> Option<(f32, bool)> {
    let part = trim_ws(part);
    if part.len() != 1 {
        return None;
    }
    match &part[0] {
        Token::Number(n) => Some((*n, false)),
        Token::Percentage(p) => Some((*p, true)),
        _ => None,
    }
}

fn parse_rgb_components(parts: &[&[Token]]) -> Option<Color> {
    if parts.len() < 3 {
        return None;
    }
    let channel = |p: &[Token]| -> Option<u8> {
        let (v, is_pct) = parse_channel(p)?;
        let scaled = if is_pct { v * 2.55 } else { v };
        Some(scaled.round().clamp(0.0, 255.0) as u8)
    };
    let r = channel(parts[0])?;
    let g = channel(parts[1])?;
    let b = channel(parts[2])?;
    let a = if let Some(alpha_toks) = parts.get(3) {
        parse_alpha(alpha_toks)?
    } else {
        255
    };
    Some(Color::rgba(r, g, b, a))
}

fn parse_alpha(toks: &[Token]) -> Option<u8> {
    let (v, is_pct) = parse_channel(toks)?;
    let a = if is_pct { v / 100.0 } else { v };
    Some((a.clamp(0.0, 1.0) * 255.0).round() as u8)
}

fn parse_hsl_components(parts: &[&[Token]]) -> Option<Color> {
    if parts.len() < 3 {
        return None;
    }
    let (h, _) = parse_angle(parts[0])?;
    let (s, _) = parse_channel(parts[1])?;
    let (l, _) = parse_channel(parts[2])?;
    let a = if let Some(alpha_toks) = parts.get(3) {
        parse_alpha(alpha_toks)?
    } else {
        255
    };
    let s = (s / 100.0).clamp(0.0, 1.0);
    let l = (l / 100.0).clamp(0.0, 1.0);
    let h = h.rem_euclid(360.0) / 360.0;
    let (r, g, b) = hsl_to_rgb(h, s, l);
    Some(Color::rgba(
        (r * 255.0).round() as u8,
        (g * 255.0).round() as u8,
        (b * 255.0).round() as u8,
        a,
    ))
}

fn parse_angle(toks: &[Token]) -> Option<(f32, bool)> {
    let toks = trim_ws(toks);
    if toks.len() != 1 {
        return None;
    }
    match &toks[0] {
        Token::Number(n) => Some((*n, false)),
        Token::Dimension(n, u) => {
            let v = match u.to_ascii_lowercase().as_str() {
                "deg" => *n,
                "rad" => *n * 180.0 / std::f32::consts::PI,
                "grad" => *n * 0.9,
                "turn" => *n * 360.0,
                _ => return None,
            };
            Some((v, true))
        }
        _ => None,
    }
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> (f32, f32, f32) {
    if s == 0.0 {
        return (l, l, l);
    }
    let q = if l < 0.5 {
        l * (1.0 + s)
    } else {
        l + s - l * s
    };
    let p = 2.0 * l - q;
    let hue = |mut t: f32| -> f32 {
        t = t.rem_euclid(1.0);
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        }
    };
    (hue(h + 1.0 / 3.0), hue(h), hue(h - 1.0 / 3.0))
}

/// Parse a named CSS color (lowercase names). Includes the common CSS palette.
pub fn parse_named_color(name: &str) -> Option<Color> {
    let name = name.to_ascii_lowercase();
    let c = match name.as_str() {
        "transparent" => return Some(Color::TRANSPARENT),
        "black" => Color::rgb(0, 0, 0),
        "silver" => Color::rgb(192, 192, 192),
        "gray" | "grey" => Color::rgb(128, 128, 128),
        "white" => Color::rgb(255, 255, 255),
        "maroon" => Color::rgb(128, 0, 0),
        "red" => Color::rgb(255, 0, 0),
        "purple" => Color::rgb(128, 0, 128),
        "fuchsia" | "magenta" => Color::rgb(255, 0, 255),
        "green" => Color::rgb(0, 128, 0),
        "lime" => Color::rgb(0, 255, 0),
        "olive" => Color::rgb(128, 128, 0),
        "yellow" => Color::rgb(255, 255, 0),
        "navy" => Color::rgb(0, 0, 128),
        "blue" => Color::rgb(0, 0, 255),
        "teal" => Color::rgb(0, 128, 128),
        "aqua" | "cyan" => Color::rgb(0, 255, 255),
        "orange" => Color::rgb(255, 165, 0),
        "aliceblue" => Color::rgb(240, 248, 255),
        "antiquewhite" => Color::rgb(250, 235, 215),
        "aquamarine" => Color::rgb(127, 255, 212),
        "azure" => Color::rgb(240, 255, 255),
        "beige" => Color::rgb(245, 245, 220),
        "bisque" => Color::rgb(255, 228, 196),
        "blanchedalmond" => Color::rgb(255, 235, 205),
        "blueviolet" => Color::rgb(138, 43, 226),
        "brown" => Color::rgb(165, 42, 42),
        "burlywood" => Color::rgb(222, 184, 135),
        "cadetblue" => Color::rgb(95, 158, 160),
        "chartreuse" => Color::rgb(127, 255, 0),
        "chocolate" => Color::rgb(210, 105, 30),
        "coral" => Color::rgb(255, 127, 80),
        "cornflowerblue" => Color::rgb(100, 149, 237),
        "cornsilk" => Color::rgb(255, 248, 220),
        "crimson" => Color::rgb(220, 20, 60),
        "darkblue" => Color::rgb(0, 0, 139),
        "darkcyan" => Color::rgb(0, 139, 139),
        "darkgoldenrod" => Color::rgb(184, 134, 11),
        "darkgray" | "darkgrey" => Color::rgb(169, 169, 169),
        "darkgreen" => Color::rgb(0, 100, 0),
        "darkkhaki" => Color::rgb(189, 183, 107),
        "darkmagenta" => Color::rgb(139, 0, 139),
        "darkolivegreen" => Color::rgb(85, 107, 47),
        "darkorange" => Color::rgb(255, 140, 0),
        "darkorchid" => Color::rgb(153, 50, 204),
        "darkred" => Color::rgb(139, 0, 0),
        "darksalmon" => Color::rgb(233, 150, 122),
        "darkseagreen" => Color::rgb(143, 188, 143),
        "darkslateblue" => Color::rgb(72, 61, 139),
        "darkslategray" | "darkslategrey" => Color::rgb(47, 79, 79),
        "darkturquoise" => Color::rgb(0, 206, 209),
        "darkviolet" => Color::rgb(148, 0, 211),
        "deeppink" => Color::rgb(255, 20, 147),
        "deepskyblue" => Color::rgb(0, 191, 255),
        "dimgray" | "dimgrey" => Color::rgb(105, 105, 105),
        "dodgerblue" => Color::rgb(30, 144, 255),
        "firebrick" => Color::rgb(178, 34, 34),
        "floralwhite" => Color::rgb(255, 250, 240),
        "forestgreen" => Color::rgb(34, 139, 34),
        "gainsboro" => Color::rgb(220, 220, 220),
        "ghostwhite" => Color::rgb(248, 248, 255),
        "gold" => Color::rgb(255, 215, 0),
        "goldenrod" => Color::rgb(218, 165, 32),
        "greenyellow" => Color::rgb(173, 255, 47),
        "honeydew" => Color::rgb(240, 255, 240),
        "hotpink" => Color::rgb(255, 105, 180),
        "indianred" => Color::rgb(205, 92, 92),
        "indigo" => Color::rgb(75, 0, 130),
        "ivory" => Color::rgb(255, 255, 240),
        "khaki" => Color::rgb(240, 230, 140),
        "lavender" => Color::rgb(230, 230, 250),
        "lavenderblush" => Color::rgb(255, 240, 245),
        "lawngreen" => Color::rgb(124, 252, 0),
        "lemonchiffon" => Color::rgb(255, 250, 205),
        "lightblue" => Color::rgb(173, 216, 230),
        "lightcoral" => Color::rgb(240, 128, 128),
        "lightcyan" => Color::rgb(224, 255, 255),
        "lightgoldenrodyellow" => Color::rgb(250, 250, 210),
        "lightgray" | "lightgrey" => Color::rgb(211, 211, 211),
        "lightgreen" => Color::rgb(144, 238, 144),
        "lightpink" => Color::rgb(255, 182, 193),
        "lightsalmon" => Color::rgb(255, 160, 122),
        "lightseagreen" => Color::rgb(32, 178, 170),
        "lightskyblue" => Color::rgb(135, 206, 250),
        "lightslategray" | "lightslategrey" => Color::rgb(119, 136, 153),
        "lightsteelblue" => Color::rgb(176, 196, 222),
        "lightyellow" => Color::rgb(255, 255, 224),
        "limegreen" => Color::rgb(50, 205, 50),
        "linen" => Color::rgb(250, 240, 230),
        "mediumaquamarine" => Color::rgb(102, 205, 170),
        "mediumblue" => Color::rgb(0, 0, 205),
        "mediumorchid" => Color::rgb(186, 85, 211),
        "mediumpurple" => Color::rgb(147, 112, 219),
        "mediumseagreen" => Color::rgb(60, 179, 113),
        "mediumslateblue" => Color::rgb(123, 104, 238),
        "mediumspringgreen" => Color::rgb(0, 250, 154),
        "mediumturquoise" => Color::rgb(72, 209, 204),
        "mediumvioletred" => Color::rgb(199, 21, 133),
        "midnightblue" => Color::rgb(25, 25, 112),
        "mintcream" => Color::rgb(245, 255, 250),
        "mistyrose" => Color::rgb(255, 228, 225),
        "moccasin" => Color::rgb(255, 228, 181),
        "navajowhite" => Color::rgb(255, 222, 173),
        "oldlace" => Color::rgb(253, 245, 230),
        "olivedrab" => Color::rgb(107, 142, 35),
        "orangered" => Color::rgb(255, 69, 0),
        "orchid" => Color::rgb(218, 112, 214),
        "palegoldenrod" => Color::rgb(238, 232, 170),
        "palegreen" => Color::rgb(152, 251, 152),
        "paleturquoise" => Color::rgb(175, 238, 238),
        "palevioletred" => Color::rgb(219, 112, 147),
        "papayawhip" => Color::rgb(255, 239, 213),
        "peachpuff" => Color::rgb(255, 218, 185),
        "peru" => Color::rgb(205, 133, 63),
        "pink" => Color::rgb(255, 192, 203),
        "plum" => Color::rgb(221, 160, 221),
        "powderblue" => Color::rgb(176, 224, 230),
        "rebeccapurple" => Color::rgb(102, 51, 153),
        "rosybrown" => Color::rgb(188, 143, 143),
        "royalblue" => Color::rgb(65, 105, 225),
        "saddlebrown" => Color::rgb(139, 69, 19),
        "salmon" => Color::rgb(250, 128, 114),
        "sandybrown" => Color::rgb(244, 164, 96),
        "seagreen" => Color::rgb(46, 139, 87),
        "seashell" => Color::rgb(255, 245, 238),
        "sienna" => Color::rgb(160, 82, 45),
        "skyblue" => Color::rgb(135, 206, 235),
        "slateblue" => Color::rgb(106, 90, 205),
        "slategray" | "slategrey" => Color::rgb(112, 128, 144),
        "snow" => Color::rgb(255, 250, 250),
        "springgreen" => Color::rgb(0, 255, 127),
        "steelblue" => Color::rgb(70, 130, 180),
        "tan" => Color::rgb(210, 180, 140),
        "thistle" => Color::rgb(216, 191, 216),
        "tomato" => Color::rgb(255, 99, 71),
        "turquoise" => Color::rgb(64, 224, 208),
        "violet" => Color::rgb(238, 130, 238),
        "wheat" => Color::rgb(245, 222, 179),
        "whitesmoke" => Color::rgb(245, 245, 245),
        "yellowgreen" => Color::rgb(154, 205, 50),
        _ => return None,
    };
    Some(c)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn toks(s: &str) -> Vec<Token> {
        crate::tokenizer::tokenize(s)
    }

    #[test]
    fn colors() {
        assert_eq!(
            parse_color_tokens(&toks("#fff")),
            Some(Color::rgb(255, 255, 255))
        );
        assert_eq!(
            parse_color_tokens(&toks("#ff0000")),
            Some(Color::rgb(255, 0, 0))
        );
        assert_eq!(
            parse_color_tokens(&toks("#f00f")),
            Some(Color::rgba(255, 0, 0, 255))
        );
        assert_eq!(
            parse_color_tokens(&toks("rgba(10, 20, 30, 0.5)")),
            Some(Color::rgba(10, 20, 30, 128))
        );
        assert_eq!(
            parse_color_tokens(&toks("rgb(100% 0% 0%)")),
            Some(Color::rgb(255, 0, 0))
        );
        assert_eq!(
            parse_color_tokens(&toks("hsl(0, 100%, 50%)")),
            Some(Color::rgb(255, 0, 0))
        );
        assert_eq!(
            parse_color_tokens(&toks("transparent")),
            Some(Color::TRANSPARENT)
        );
        assert_eq!(
            parse_color_tokens(&toks("rebeccapurple")),
            Some(Color::rgb(102, 51, 153))
        );
        assert_eq!(parse_color_tokens(&toks("notacolor")), None);
        assert_eq!(parse_color_tokens(&toks("rgb(1,2)")), None);
        assert_eq!(parse_color_tokens(&toks("#ggg")), None);
    }

    #[test]
    fn lengths_and_calc() {
        let ctx = ResolveContext::default();
        assert_eq!(
            parse_length_value(&toks("10px"), &ctx),
            Some(LengthValue::Px(10.0))
        );
        assert_eq!(
            parse_length_value(&toks("2em"), &ctx),
            Some(LengthValue::Px(32.0))
        );
        assert_eq!(
            parse_length_value(&toks("50%"), &ctx),
            Some(LengthValue::Percent(50.0))
        );
        assert_eq!(
            parse_length_value(&toks("calc(100% - 20px)"), &ctx),
            Some(LengthValue::Calc(CalcValue {
                px: -20.0,
                percent: 100.0
            }))
        );
        assert_eq!(
            parse_length_value(&toks("calc(1em + 2px)"), &ctx),
            Some(LengthValue::Px(18.0))
        );
        assert_eq!(
            parse_length_value(&toks("calc((10px + 2px) * 3)"), &ctx),
            Some(LengthValue::Px(36.0))
        );
        assert_eq!(
            parse_length_value(&toks("calc(10px / 2)"), &ctx),
            Some(LengthValue::Px(5.0))
        );
        assert_eq!(
            parse_length_value(&toks("10vw"), &ctx),
            Some(LengthValue::Px(80.0))
        );
        assert_eq!(parse_length_value(&toks("calc(10px + foo)"), &ctx), None);
        assert_eq!(
            parse_length_value(&toks("0"), &ctx),
            Some(LengthValue::Px(0.0))
        );
    }

    #[test]
    fn split_helpers() {
        let t = toks("a , b(c, d) , e");
        let parts = split_commas(&t);
        assert_eq!(parts.len(), 3);
        assert_eq!(tokens_to_string(parts[0]), "a");
        assert_eq!(tokens_to_string(parts[1]), "b(c, d)");
        let t = toks("1px 2px");
        assert_eq!(split_whitespace(&t).len(), 2);
    }
}
