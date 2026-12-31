//! CSS value primitives: lengths, `calc()`, colors, keywords and token helpers.

use std::borrow::Cow;

use browser_common::Color;

use crate::tokenizer::Token;

/// Borrow `s` unchanged when it is already ASCII lowercase, otherwise allocate
/// the lowercased copy. Avoids a heap allocation on every case-insensitive
/// keyword/unit/color comparison for the common already-lowercase CSS tokens.
pub(crate) fn ascii_lower_cow(s: &str) -> Cow<'_, str> {
    if s.bytes().any(|byte| byte.is_ascii_uppercase()) {
        Cow::Owned(s.to_ascii_lowercase())
    } else {
        Cow::Borrowed(s)
    }
}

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
    /// Dynamic viewport height (`dvh`), resolved as the viewport height.
    Dvh,
    /// Small viewport height (`svh`), resolved as the viewport height.
    Svh,
    /// Large viewport height (`lvh`), resolved as the viewport height.
    Lvh,
    /// Dynamic viewport width (`dvw`), resolved as the viewport width.
    Dvw,
    /// Small viewport width (`svw`), resolved as the viewport width.
    Svw,
    /// Large viewport width (`lvw`), resolved as the viewport width.
    Lvw,
    /// Line-height unit (`lh`), resolved with the current line-height context.
    Lh,
    /// Container inline-size unit (`cqw`/`cqi`), falling back to the viewport width.
    Cqw,
    /// Container inline-size unit alias (`cqi`), falling back to the viewport width.
    Cqi,
    /// Container block-size unit (`cqh`/`cqb`), falling back to the viewport height.
    Cqh,
    /// Container block-size unit alias (`cqb`), falling back to the viewport height.
    Cqb,
    /// Smaller container unit (`cqmin`), falling back to the viewport minimum.
    Cqmin,
    /// Larger container unit (`cqmax`), falling back to the viewport maximum.
    Cqmax,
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
        Some(match ascii_lower_cow(unit).as_ref() {
            "px" => Self::Px,
            "em" => Self::Em,
            "rem" => Self::Rem,
            "%" => Self::Percent,
            "vw" => Self::Vw,
            "vh" => Self::Vh,
            "vmin" => Self::Vmin,
            "vmax" => Self::Vmax,
            "dvh" => Self::Dvh,
            "svh" => Self::Svh,
            "lvh" => Self::Lvh,
            "dvw" => Self::Dvw,
            "svw" => Self::Svw,
            "lvw" => Self::Lvw,
            "lh" => Self::Lh,
            "cqw" => Self::Cqw,
            "cqi" => Self::Cqi,
            "cqh" => Self::Cqh,
            "cqb" => Self::Cqb,
            "cqmin" => Self::Cqmin,
            "cqmax" => Self::Cqmax,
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
            LengthUnit::Dvh | LengthUnit::Svh | LengthUnit::Lvh => {
                self.value * ctx.viewport_height / 100.0
            }
            LengthUnit::Dvw | LengthUnit::Svw | LengthUnit::Lvw => {
                self.value * ctx.viewport_width / 100.0
            }
            LengthUnit::Lh => self.value * ctx.line_height,
            LengthUnit::Cqw | LengthUnit::Cqi => self.value * ctx.container_width / 100.0,
            LengthUnit::Cqh | LengthUnit::Cqb => self.value * ctx.container_height / 100.0,
            LengthUnit::Cqmin => self.value * ctx.container_width.min(ctx.container_height) / 100.0,
            LengthUnit::Cqmax => self.value * ctx.container_width.max(ctx.container_height) / 100.0,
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
    /// Resolved line-height in px used by the `lh` unit. Computed styles pass
    /// the element's inherited line-height; standalone callers default to
    /// `font_size * 1.2`.
    pub line_height: f32,
    /// Nearest query-container content width in px used by `cqw`/`cqi` (and
    /// `cqmin`/`cqmax`). Falls back to the viewport when no container exists.
    pub container_width: f32,
    /// Nearest query-container content height in px used by `cqh`/`cqb` (and
    /// `cqmin`/`cqmax`). Falls back to the viewport when unavailable.
    pub container_height: f32,
}

impl Default for ResolveContext {
    fn default() -> Self {
        Self {
            font_size: 16.0,
            root_font_size: 16.0,
            viewport_width: 800.0,
            viewport_height: 600.0,
            line_height: 16.0 * 1.2,
            container_width: 800.0,
            container_height: 600.0,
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
    /// A nested CSS math function (`min()`, `max()`, `clamp()`, `calc()`
    /// combining them) that must be resolved against a containing block.
    Math(MathExpr),
    /// Keyword other than auto (e.g. `none`, `max-content`, `fit-content`).
    Keyword(String),
}

impl LengthValue {
    /// Whether this value is definite (not `auto`/keyword).
    pub fn is_definite(&self) -> bool {
        matches!(
            self,
            Self::Px(_) | Self::Percent(_) | Self::Calc(_) | Self::Math(_)
        )
    }

    /// Resolve to px against a containing block, if definite.
    pub fn resolve_px(&self, containing_block: f32) -> Option<f32> {
        Some(match self {
            Self::Px(px) => *px,
            Self::Percent(p) => *p * containing_block / 100.0,
            Self::Calc(c) => c.resolve(containing_block),
            Self::Math(e) => {
                let v = e.resolve(containing_block);
                if v.is_finite() {
                    v
                } else {
                    return None;
                }
            }
            _ => return None,
        })
    }
}

/// A CSS math expression resolved against a containing-block size.
///
/// `min()`, `max()` and `clamp()` arguments may mix px and percentages, so
/// they cannot always be folded into a single [`CalcValue`] at
/// computed-value time. Expressions whose operands are all px or all
/// percentages are folded into [`MathExpr::Linear`].
#[derive(Clone, Debug, PartialEq)]
pub enum MathExpr {
    /// A linear combination `px + percent%` of the containing block.
    Linear(CalcValue),
    /// `min(a, b, ...)`.
    Min(Vec<MathExpr>),
    /// `max(a, b, ...)`.
    Max(Vec<MathExpr>),
    /// `clamp(min, val, max)`.
    Clamp(Box<MathExpr>, Box<MathExpr>, Box<MathExpr>),
    /// Addition of two sub-expressions.
    Add(Box<MathExpr>, Box<MathExpr>),
    /// Subtraction of two sub-expressions.
    Sub(Box<MathExpr>, Box<MathExpr>),
    /// Multiplication by a unitless scalar.
    Scale(Box<MathExpr>, f32),
}

impl MathExpr {
    /// Resolve against a containing-block size in CSS px.
    pub fn resolve(&self, containing_block: f32) -> f32 {
        match self {
            Self::Linear(c) => c.resolve(containing_block),
            Self::Min(items) => items
                .iter()
                .map(|e| e.resolve(containing_block))
                .fold(f32::INFINITY, f32::min),
            Self::Max(items) => items
                .iter()
                .map(|e| e.resolve(containing_block))
                .fold(f32::NEG_INFINITY, f32::max),
            Self::Clamp(lo, val, hi) => {
                let lo = lo.resolve(containing_block);
                let val = val.resolve(containing_block);
                let hi = hi.resolve(containing_block);
                val.min(hi).max(lo)
            }
            Self::Add(a, b) => a.resolve(containing_block) + b.resolve(containing_block),
            Self::Sub(a, b) => a.resolve(containing_block) - b.resolve(containing_block),
            Self::Scale(a, k) => a.resolve(containing_block) * k,
        }
    }

    fn linear_px(&self) -> Option<f32> {
        match self {
            Self::Linear(c) if c.percent == 0.0 => Some(c.px),
            _ => None,
        }
    }

    fn linear_percent(&self) -> Option<f32> {
        match self {
            Self::Linear(c) if c.px == 0.0 => Some(c.percent),
            _ => None,
        }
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

/// Whether `next` starts a new CSS component value after `prev`.
///
/// CSS tokenization already splits most adjacent values (e.g. a dimension and
/// an identifier become one dimension token), but a closing `)` or a
/// self-contained `url()`/string/hash can be immediately followed by another
/// component value without whitespace. Minified shorthands such as
/// `padding: 22px max(...)0 max(...)` rely on this boundary.
pub(crate) fn component_boundary(prev: &Token, next: &Token) -> bool {
    let next_starts_value = matches!(
        next,
        Token::Number(_)
            | Token::Percentage(_)
            | Token::Dimension(_, _)
            | Token::Ident(_)
            | Token::Function(_)
            | Token::Url(_)
            | Token::Hash(_)
            | Token::String(_)
            | Token::LParen
            | Token::Delim('+')
            | Token::Delim('-')
    );
    if !next_starts_value {
        return false;
    }
    matches!(
        prev,
        Token::RParen
            | Token::RBracket
            | Token::RBrace
            | Token::Url(_)
            | Token::String(_)
            | Token::Hash(_)
            | Token::Percentage(_)
            | Token::Dimension(_, _)
            | Token::Number(_)
            | Token::Ident(_)
    )
}

/// Split a token slice on top-level whitespace and CSS component-value
/// boundaries (outside functions/parentheses).
pub fn split_whitespace(toks: &[Token]) -> Vec<&[Token]> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start: Option<usize> = None;
    let mut prev: Option<&Token> = None;
    for (i, t) in toks.iter().enumerate() {
        if matches!(t, Token::Whitespace) && depth <= 0 {
            if let Some(s) = start.take() {
                out.push(trim_ws(&toks[s..i]));
            }
            prev = None;
            continue;
        }
        if depth <= 0
            && let (Some(s), Some(p)) = (start, prev)
            && component_boundary(p, t)
        {
            out.push(trim_ws(&toks[s..i]));
            start = None;
            prev = None;
        }
        match t {
            Token::LParen | Token::LBracket | Token::LBrace | Token::Function(_) => {
                depth += 1;
                start.get_or_insert(i);
            }
            Token::RParen | Token::RBracket | Token::RBrace => {
                depth = depth.saturating_sub(1);
                start.get_or_insert(i);
            }
            Token::Eof => {
                if let Some(s) = start.take() {
                    out.push(trim_ws(&toks[s..i]));
                }
                prev = None;
                continue;
            }
            _ => {
                start.get_or_insert(i);
            }
        }
        if !matches!(t, Token::Whitespace) {
            prev = Some(t);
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
/// and `calc()`/`min()`/`max()`/`clamp()`/`env()` at computed-value time with
/// `ctx`. Percentages are preserved.
///
/// Returns `None` if the tokens are not a length or a recognized keyword.
pub fn parse_length_value(toks: &[Token], ctx: &ResolveCtx) -> Option<LengthValue> {
    let expr = parse_length_expr(toks, ctx)?;
    Some(match expr {
        MathExpr::Linear(cv) => length_from_calc(cv),
        other => LengthValue::Math(other),
    })
}

/// Length resolution context shared by value parsing.
pub type ResolveCtx = ResolveContext;

fn length_from_calc(cv: CalcValue) -> LengthValue {
    if cv.percent == 0.0 {
        LengthValue::Px(cv.px)
    } else if cv.px == 0.0 {
        LengthValue::Percent(cv.percent)
    } else {
        LengthValue::Calc(cv)
    }
}

fn parse_length_expr(toks: &[Token], ctx: &ResolveContext) -> Option<MathExpr> {
    let toks = trim_ws(toks);
    if toks.is_empty() {
        return None;
    }
    // Keep the historical rejection of a bare non-zero unitless number while
    // allowing the full calc/math grammar (parentheses, nested functions,
    // multiplication/division and env() fallbacks) everywhere a length is
    // parsed, including min()/max()/clamp() arguments.
    if let [Token::Number(n)] = toks {
        return if *n == 0.0 {
            Some(MathExpr::Linear(CalcValue::ZERO))
        } else {
            None
        };
    }
    parse_math_tokens(toks, ctx)
}

fn length_token_expr(l: CssLength, ctx: &ResolveContext) -> Option<MathExpr> {
    if l.unit == LengthUnit::Percent {
        Some(MathExpr::Linear(CalcValue {
            px: 0.0,
            percent: l.value,
        }))
    } else {
        let px = l.to_px(ctx)?;
        Some(MathExpr::Linear(CalcValue::px(px)))
    }
}

fn parse_math_function(name: &str, inner: &[Token], ctx: &ResolveContext) -> Option<MathExpr> {
    let lname = ascii_lower_cow(name);
    match lname.as_ref() {
        "calc" => parse_math_tokens(inner, ctx),
        "min" | "max" => {
            let args = split_commas(inner);
            if args.is_empty() || args.iter().any(|a| trim_ws(a).is_empty()) {
                return None;
            }
            let mut exprs = Vec::with_capacity(args.len());
            for a in args {
                exprs.push(parse_length_expr(a, ctx)?);
            }
            Some(fold_min_max(lname.as_ref() == "min", exprs))
        }
        "clamp" => {
            let args = split_commas(inner);
            if args.len() != 3 || args.iter().any(|a| trim_ws(a).is_empty()) {
                return None;
            }
            let lo = parse_length_expr(args[0], ctx)?;
            let val = parse_length_expr(args[1], ctx)?;
            let hi = parse_length_expr(args[2], ctx)?;
            Some(fold_clamp(lo, val, hi))
        }
        "env" => parse_env(inner, ctx),
        _ => None,
    }
}

fn parse_env(inner: &[Token], ctx: &ResolveContext) -> Option<MathExpr> {
    let (name_toks, fallback) = split_first_comma(inner);
    let name_toks = trim_ws(name_toks);
    match name_toks {
        [Token::Ident(s)] if !s.is_empty() => {}
        _ => return None,
    }
    match fallback {
        Some(fb) => {
            let fb = trim_ws(fb);
            if fb.is_empty() {
                return None;
            }
            parse_length_expr(fb, ctx)
        }
        // Safe-area insets and unknown environment variables resolve to 0 when
        // no fallback is supplied.
        None => Some(MathExpr::Linear(CalcValue::ZERO)),
    }
}

fn fold_min_max(is_min: bool, args: Vec<MathExpr>) -> MathExpr {
    if args.iter().all(|a| a.linear_px().is_some()) {
        let mut best = if is_min {
            f32::INFINITY
        } else {
            f32::NEG_INFINITY
        };
        for a in &args {
            if let Some(v) = a.linear_px() {
                best = if is_min { best.min(v) } else { best.max(v) };
            }
        }
        return MathExpr::Linear(CalcValue::px(best));
    }
    if args.iter().all(|a| a.linear_percent().is_some()) {
        let mut best = if is_min {
            f32::INFINITY
        } else {
            f32::NEG_INFINITY
        };
        for a in &args {
            if let Some(v) = a.linear_percent() {
                best = if is_min { best.min(v) } else { best.max(v) };
            }
        }
        return MathExpr::Linear(CalcValue {
            px: 0.0,
            percent: best,
        });
    }
    if is_min {
        MathExpr::Min(args)
    } else {
        MathExpr::Max(args)
    }
}

fn fold_clamp(lo: MathExpr, val: MathExpr, hi: MathExpr) -> MathExpr {
    if let (Some(a), Some(v), Some(b)) = (lo.linear_px(), val.linear_px(), hi.linear_px()) {
        return MathExpr::Linear(CalcValue::px(v.min(b).max(a)));
    }
    if let (Some(a), Some(v), Some(b)) = (
        lo.linear_percent(),
        val.linear_percent(),
        hi.linear_percent(),
    ) {
        return MathExpr::Linear(CalcValue {
            px: 0.0,
            percent: v.min(b).max(a),
        });
    }
    MathExpr::Clamp(Box::new(lo), Box::new(val), Box::new(hi))
}

fn negate_expr(expr: MathExpr) -> MathExpr {
    match expr {
        MathExpr::Linear(c) => MathExpr::Linear(CalcValue {
            px: -c.px,
            percent: -c.percent,
        }),
        MathExpr::Scale(inner, factor) => MathExpr::Scale(inner, -factor),
        other => MathExpr::Scale(Box::new(other), -1.0),
    }
}

fn add_expr(a: MathExpr, b: MathExpr, subtract: bool) -> MathExpr {
    if let (MathExpr::Linear(x), MathExpr::Linear(y)) = (&a, &b) {
        let (px, percent) = if subtract {
            (x.px - y.px, x.percent - y.percent)
        } else {
            (x.px + y.px, x.percent + y.percent)
        };
        return MathExpr::Linear(CalcValue { px, percent });
    }
    if subtract {
        MathExpr::Sub(Box::new(a), Box::new(b))
    } else {
        MathExpr::Add(Box::new(a), Box::new(b))
    }
}

fn mul_linear(lhs: &CalcValue, rhs: &CalcValue) -> Option<CalcValue> {
    if rhs.percent == 0.0 {
        Some(CalcValue {
            px: lhs.px * rhs.px,
            percent: lhs.percent * rhs.px,
        })
    } else if lhs.percent == 0.0 && lhs.px == 0.0 {
        Some(CalcValue {
            px: 0.0,
            percent: rhs.percent,
        })
    } else if lhs.percent == 0.0 {
        Some(CalcValue {
            px: rhs.percent * lhs.px,
            percent: 0.0,
        })
    } else {
        None
    }
}

fn scalar_factor(e: &MathExpr) -> Option<f32> {
    match e {
        MathExpr::Linear(c) if c.percent == 0.0 && c.px.is_finite() => Some(c.px),
        _ => None,
    }
}

fn mul_expr(a: MathExpr, b: MathExpr) -> Option<MathExpr> {
    match (&a, &b) {
        (MathExpr::Linear(x), MathExpr::Linear(y)) => mul_linear(x, y).map(MathExpr::Linear),
        _ => {
            if let Some(s) = scalar_factor(&b) {
                Some(MathExpr::Scale(Box::new(a), s))
            } else {
                scalar_factor(&a).map(|s| MathExpr::Scale(Box::new(b), s))
            }
        }
    }
}

fn div_expr(a: MathExpr, b: MathExpr) -> Option<MathExpr> {
    match (&a, &b) {
        (MathExpr::Linear(x), MathExpr::Linear(y)) => {
            if y.percent != 0.0 || y.px == 0.0 {
                return None;
            }
            Some(MathExpr::Linear(CalcValue {
                px: x.px / y.px,
                percent: x.percent / y.px,
            }))
        }
        _ => {
            let s = scalar_factor(&b)?;
            if s == 0.0 {
                return None;
            }
            Some(MathExpr::Scale(Box::new(a), 1.0 / s))
        }
    }
}

/// Evaluate a `calc()` expression (tokens between the parentheses) into
/// `px + percent%`. Supports `+`, `-`, `*`, `/`, parentheses and nested calc.
pub fn evaluate_calc(toks: &[Token], ctx: &ResolveContext) -> Option<CalcValue> {
    match parse_math_tokens(toks, ctx)? {
        MathExpr::Linear(cv) if cv.px.is_finite() && cv.percent.is_finite() => Some(cv),
        _ => None,
    }
}

fn parse_math_tokens(toks: &[Token], ctx: &ResolveContext) -> Option<MathExpr> {
    let mut p = MathParser {
        toks: trim_ws(toks),
        pos: 0,
        ctx,
    };
    let v = p.parse_expr()?;
    p.skip_ws();
    if p.pos != p.toks.len() {
        return None;
    }
    Some(v)
}

struct MathParser<'a> {
    toks: &'a [Token],
    pos: usize,
    ctx: &'a ResolveContext,
}

impl MathParser<'_> {
    fn skip_ws(&mut self) {
        while matches!(self.toks.get(self.pos), Some(Token::Whitespace)) {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<&Token> {
        self.toks.get(self.pos)
    }

    fn parse_expr(&mut self) -> Option<MathExpr> {
        let mut lhs = self.parse_term()?;
        loop {
            self.skip_ws();
            let subtract = match self.peek() {
                Some(Token::Delim('+')) => false,
                Some(Token::Delim('-')) => true,
                _ => break,
            };
            self.pos += 1;
            let rhs = self.parse_term()?;
            lhs = add_expr(lhs, rhs, subtract);
        }
        Some(lhs)
    }

    fn parse_term(&mut self) -> Option<MathExpr> {
        let mut lhs = self.parse_factor()?;
        loop {
            self.skip_ws();
            let multiply = match self.peek() {
                Some(Token::Delim('*')) => true,
                Some(Token::Delim('/')) => false,
                _ => break,
            };
            self.pos += 1;
            let rhs = self.parse_factor()?;
            lhs = if multiply {
                mul_expr(lhs, rhs)?
            } else {
                div_expr(lhs, rhs)?
            };
        }
        Some(lhs)
    }

    fn parse_factor(&mut self) -> Option<MathExpr> {
        self.skip_ws();
        // Copy the slice reference out so matching a token borrows the token
        // slice (lifetime `'a`) instead of `self`, avoiding a per-factor
        // `Token::clone()` allocation.
        let toks = self.toks;
        match toks.get(self.pos)? {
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
            Token::Function(name) => {
                let end = find_matching_rparen(toks, self.pos + 1)?;
                let inner = &toks[self.pos + 1..end];
                let expr = parse_math_function(name, inner, self.ctx)?;
                self.pos = end + 1;
                Some(expr)
            }
            Token::Number(n) => {
                let n = *n;
                self.pos += 1;
                Some(MathExpr::Linear(CalcValue {
                    px: n,
                    percent: 0.0,
                }))
            }
            Token::Delim('-') => {
                self.pos += 1;
                let value = self.parse_factor()?;
                Some(negate_expr(value))
            }
            Token::Delim('+') => {
                self.pos += 1;
                self.parse_factor()
            }
            other => {
                let l = parse_length_token(other)?;
                self.pos += 1;
                length_token_expr(l, self.ctx)
            }
        }
    }
}

fn find_matching_rparen(toks: &[Token], start: usize) -> Option<usize> {
    let mut depth = 1i32;
    let mut i = start;
    while i < toks.len() {
        match &toks[i] {
            Token::Function(_) | Token::LParen => depth += 1,
            Token::RParen => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            Token::Eof => return None,
            _ => {}
        }
        i += 1;
    }
    None
}

fn split_first_comma(toks: &[Token]) -> (&[Token], Option<&[Token]>) {
    let mut depth = 0i32;
    for (i, t) in toks.iter().enumerate() {
        match t {
            Token::Function(_) | Token::LParen | Token::LBracket | Token::LBrace => depth += 1,
            Token::RParen | Token::RBracket | Token::RBrace => depth -= 1,
            Token::Comma if depth <= 0 => return (&toks[..i], Some(&toks[i + 1..])),
            _ => {}
        }
    }
    (toks, None)
}

/// Parse a CSS color from a token slice (supports hex, named colors, rgb/rgba,
/// hsl/hsla, `transparent`, and nested `color-mix()`). Returns `None` for
/// `currentColor` or invalid values.
pub fn parse_color_tokens(toks: &[Token]) -> Option<Color> {
    parse_color_tokens_with_current(toks, None)
}

/// Like [`parse_color_tokens`], resolving `currentColor` when a current color
/// is supplied (for property values and `color-mix()` operands).
pub fn parse_color_tokens_with_current(
    toks: &[Token],
    current_color: Option<Color>,
) -> Option<Color> {
    parse_color_tokens_depth(toks, current_color, 0)
}

fn parse_color_tokens_depth(
    toks: &[Token],
    current_color: Option<Color>,
    depth: u32,
) -> Option<Color> {
    if depth > 16 {
        return None;
    }
    let toks = trim_ws(toks);
    if toks.len() != 1 {
        // Function form spans multiple tokens; handle below.
        return parse_color_function_depth(toks, current_color, depth + 1);
    }
    match &toks[0] {
        Token::Hash(h) => parse_hex_color(h),
        Token::Ident(name) if name.eq_ignore_ascii_case("currentcolor") => current_color,
        Token::Ident(name) => parse_named_color(name),
        Token::Function(_) => parse_color_function_depth(toks, current_color, depth + 1),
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

fn parse_color_function_depth(
    toks: &[Token],
    current_color: Option<Color>,
    depth: u32,
) -> Option<Color> {
    if depth > 16 {
        return None;
    }
    let Token::Function(name) = toks.first()? else {
        return None;
    };
    if !matches!(toks.last(), Some(Token::RParen)) {
        return None;
    }
    let inner = &toks[1..toks.len() - 1];
    let args = split_commas(inner);
    let lname = ascii_lower_cow(name);
    match lname.as_ref() {
        "color-mix" => parse_color_mix(inner, current_color, depth + 1),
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

struct MixStop {
    color: Color,
    percent: Option<f32>,
}

fn parse_mix_stop(arg: &[Token], current_color: Option<Color>, depth: u32) -> Option<MixStop> {
    let arg = trim_ws(arg);
    if arg.is_empty() {
        return None;
    }
    let (color_toks, percent) = match arg.last() {
        Some(Token::Percentage(p)) => {
            if arg.len() < 2 || !arg[arg.len() - 2].is_whitespace() {
                return None;
            }
            if !p.is_finite() || *p < 0.0 || *p > 100.0 {
                return None;
            }
            (trim_ws(&arg[..arg.len() - 1]), Some(*p))
        }
        _ => (arg, None),
    };
    if color_toks.is_empty() {
        return None;
    }
    let color = parse_color_tokens_depth(color_toks, current_color, depth)?;
    Some(MixStop { color, percent })
}

fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb(c: f32) -> f32 {
    if c <= 0.0031308 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

fn parse_color_mix(inner: &[Token], current_color: Option<Color>, depth: u32) -> Option<Color> {
    let args = split_commas(inner);
    if args.len() != 3 || args.iter().any(|a| trim_ws(a).is_empty()) {
        return None;
    }
    let space_parts = split_whitespace(trim_ws(args[0]));
    if space_parts.len() != 2 {
        return None;
    }
    let kw = match trim_ws(space_parts[0]) {
        [Token::Ident(kw)] => kw,
        _ => return None,
    };
    if !kw.eq_ignore_ascii_case("in") {
        return None;
    }
    let space = match trim_ws(space_parts[1]) {
        [Token::Ident(space)] => ascii_lower_cow(space).into_owned(),
        _ => return None,
    };
    let linear = match space.as_str() {
        "srgb" => false,
        "srgb-linear" => true,
        _ => return None,
    };
    let stop1 = parse_mix_stop(args[1], current_color, depth)?;
    let stop2 = parse_mix_stop(args[2], current_color, depth)?;
    let (p1, p2) = match (stop1.percent, stop2.percent) {
        (None, None) => (50.0, 50.0),
        (Some(p), None) => (p, 100.0 - p),
        (None, Some(p)) => (100.0 - p, p),
        (Some(a), Some(b)) => (a, b),
    };
    let sum = p1 + p2;
    if !sum.is_finite() || sum <= 0.0 {
        return None;
    }
    let w1 = p1 / sum;
    let w2 = p2 / sum;
    let alpha_scale = (sum / 100.0).min(1.0);
    let channel = |c: u8| -> f32 {
        let v = f32::from(c) / 255.0;
        if linear { srgb_to_linear(v) } else { v }
    };
    let a1 = f32::from(stop1.color.a) / 255.0;
    let a2 = f32::from(stop2.color.a) / 255.0;
    let alpha = a1 * w1 + a2 * w2;
    if !alpha.is_finite() || alpha <= 1e-6 {
        return Some(Color::TRANSPARENT);
    }
    let mix = |c1: u8, c2: u8| -> f32 {
        let premul = channel(c1) * a1 * w1 + channel(c2) * a2 * w2;
        let v = (premul / alpha).clamp(0.0, 1.0);
        if linear { linear_to_srgb(v) } else { v }
    };
    let out_alpha = (alpha * alpha_scale).clamp(0.0, 1.0);
    Some(Color::rgba(
        (mix(stop1.color.r, stop2.color.r) * 255.0)
            .round()
            .clamp(0.0, 255.0) as u8,
        (mix(stop1.color.g, stop2.color.g) * 255.0)
            .round()
            .clamp(0.0, 255.0) as u8,
        (mix(stop1.color.b, stop2.color.b) * 255.0)
            .round()
            .clamp(0.0, 255.0) as u8,
        (out_alpha * 255.0).round().clamp(0.0, 255.0) as u8,
    ))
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
            let v = match ascii_lower_cow(u).as_ref() {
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
    let name = ascii_lower_cow(name);
    let c = match name.as_ref() {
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
    fn color_mix_srgb_linear_percentages_and_current_color() {
        assert_eq!(
            parse_color_tokens(&toks("color-mix(in srgb, red, blue)")),
            Some(Color::rgb(128, 0, 128))
        );
        assert_eq!(
            parse_color_tokens(&toks("color-mix(in srgb, red 25%, blue 75%)")),
            Some(Color::rgb(64, 0, 191))
        );
        assert_eq!(
            parse_color_tokens(&toks("color-mix(in srgb, red 20%, blue 30%)")),
            Some(Color::rgba(102, 0, 153, 128))
        );
        assert_eq!(
            parse_color_tokens(&toks("color-mix(in srgb, red, blue 20%)")),
            Some(Color::rgb(204, 0, 51))
        );
        assert_eq!(
            parse_color_tokens(&toks(
                "color-mix(in srgb, rgba(255, 0, 0, 0.5), rgba(0, 0, 255, 0.5))"
            )),
            Some(Color::rgba(128, 0, 128, 128))
        );
        let linear = parse_color_tokens(&toks("color-mix(in srgb-linear, red, blue)")).unwrap();
        assert_eq!((linear.r, linear.g, linear.b), (188, 0, 188));
        assert_eq!(
            parse_color_tokens(&toks(
                "color-mix(in srgb, color-mix(in srgb, red, white), black)"
            )),
            Some(Color::rgb(128, 64, 64))
        );
        assert_eq!(
            parse_color_tokens_with_current(
                &toks("color-mix(in srgb, currentColor, white)"),
                Some(Color::rgb(255, 0, 0))
            ),
            Some(Color::rgb(255, 128, 128))
        );
        assert_eq!(
            parse_color_tokens(&toks("color-mix(in oklab, red, blue)")),
            None
        );
        assert_eq!(
            parse_color_tokens(&toks("color-mix(in srgb, red 0%, blue 0%)")),
            None
        );
        assert_eq!(
            parse_color_tokens(&toks("color-mix(in srgb, red 101%, blue)")),
            None
        );
        assert_eq!(
            parse_color_tokens(&toks("color-mix(in srgb, red 30%, blue 80%, green)")),
            None
        );
        assert_eq!(
            parse_color_tokens(&toks("color-mix(in srgb, red, blue 30% blue)")),
            None
        );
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

    fn resolve(toks_str: &str, cb: f32) -> Option<f32> {
        parse_length_value(&toks(toks_str), &ResolveContext::default())?.resolve_px(cb)
    }

    #[test]
    fn min_max_clamp_math_functions() {
        let ctx = ResolveContext::default();
        assert_eq!(
            parse_length_value(&toks("min(10px, 20px)"), &ctx),
            Some(LengthValue::Px(10.0))
        );
        assert_eq!(
            parse_length_value(&toks("max(10px, 2em)"), &ctx),
            Some(LengthValue::Px(32.0))
        );
        // Mixed percentage/px math resolves against the containing block.
        let min = parse_length_value(&toks("min(100%, 400px)"), &ctx).unwrap();
        assert!(matches!(min, LengthValue::Math(_)));
        assert!(min.is_definite());
        assert_eq!(min.resolve_px(300.0), Some(300.0));
        assert_eq!(min.resolve_px(500.0), Some(400.0));

        let clamp = parse_length_value(&toks("clamp(10px, 50%, 20px)"), &ctx).unwrap();
        assert_eq!(clamp.resolve_px(100.0), Some(20.0));
        assert_eq!(clamp.resolve_px(20.0), Some(10.0));
        assert_eq!(clamp.resolve_px(300.0), Some(20.0));
        assert_eq!(
            parse_length_value(&toks("clamp(1rem, 2vw, 3rem)"), &ctx),
            Some(LengthValue::Px(16.0))
        );
        // Nested math functions and calc() arithmetic.
        assert_eq!(
            resolve("min(max(10px, 5%), clamp(15px, 100%, 40px))", 100.0),
            Some(10.0)
        );
        assert_eq!(
            resolve("min(max(10px, 5%), clamp(15px, 100%, 40px))", 1000.0),
            Some(40.0)
        );
        assert_eq!(resolve("calc(100% - min(20px, 10%))", 100.0), Some(90.0));
        assert_eq!(resolve("calc(100% - min(20px, 10%))", 400.0), Some(380.0));
        assert_eq!(resolve("calc(min(10px, 20px) * 2 + 1px)", 0.0), Some(21.0));
        assert_eq!(
            parse_length_value(&toks("min(10px)"), &ctx),
            Some(LengthValue::Px(10.0))
        );
        assert_eq!(parse_length_value(&toks("clamp(10px, 20px)"), &ctx), None);
        assert_eq!(parse_length_value(&toks("min(10px, foo)"), &ctx), None);
    }

    #[test]
    fn env_resolves_to_fallback_or_zero() {
        let ctx = ResolveContext::default();
        assert_eq!(
            parse_length_value(&toks("env(safe-area-inset-top)"), &ctx),
            Some(LengthValue::Px(0.0))
        );
        assert_eq!(
            parse_length_value(&toks("env(safe-area-inset-top, 12px)"), &ctx),
            Some(LengthValue::Px(12.0))
        );
        assert_eq!(
            parse_length_value(&toks("env(unknown-env, calc(2px + 3px))"), &ctx),
            Some(LengthValue::Px(5.0))
        );
        assert_eq!(
            parse_length_value(&toks("env(unknown-env, min(10px, 20px))"), &ctx),
            Some(LengthValue::Px(10.0))
        );
        assert_eq!(parse_length_value(&toks("env()"), &ctx), None);
        assert_eq!(parse_length_value(&toks("env(x,)"), &ctx), None);
    }

    #[test]
    fn modern_viewport_line_height_and_container_units() {
        let ctx = ResolveContext::default();
        // 800x600 viewport, 16px font, 19.2px default line-height.
        let cases = [
            ("10dvh", 60.0),
            ("10svh", 60.0),
            ("10lvh", 60.0),
            ("10dvw", 80.0),
            ("10svw", 80.0),
            ("10lvw", 80.0),
            ("1lh", 19.2),
            ("10cqw", 80.0),
            ("10cqi", 80.0),
            ("10cqh", 60.0),
            ("10cqb", 60.0),
            ("10cqmin", 60.0),
            ("10cqmax", 80.0),
        ];
        for (input, expected) in cases {
            match parse_length_value(&toks(input), &ctx) {
                Some(LengthValue::Px(px)) => {
                    assert!(
                        (px - expected).abs() < 0.01,
                        "{input}: expected {expected}, got {px}"
                    )
                }
                other => panic!("{input}: unexpected {other:?}"),
            }
        }
        let lh_ctx = ResolveContext {
            line_height: 30.0,
            ..ctx
        };
        assert_eq!(
            parse_length_value(&toks("2lh"), &lh_ctx),
            Some(LengthValue::Px(60.0))
        );
        assert_eq!(
            parse_length_value(&toks("min(10lh, 1dvh)"), &lh_ctx),
            Some(LengthValue::Px(6.0))
        );
        let container_ctx = ResolveContext {
            container_width: 400.0,
            container_height: 200.0,
            ..ctx
        };
        for (input, expected) in [
            ("25cqw", 100.0),
            ("25cqi", 100.0),
            ("25cqh", 50.0),
            ("25cqb", 50.0),
            ("25cqmin", 50.0),
            ("25cqmax", 100.0),
            ("calc(10cqw + 10cqh)", 60.0),
        ] {
            match parse_length_value(&toks(input), &container_ctx) {
                Some(LengthValue::Px(px)) => {
                    assert!(
                        (px - expected).abs() < 0.01,
                        "{input}: expected {expected}, got {px}"
                    )
                }
                other => panic!("{input}: unexpected {other:?}"),
            }
        }
    }

    #[test]
    fn full_calc_grammar_inside_math_functions_and_env() {
        let ctx = ResolveContext {
            viewport_width: 1280.0,
            ..ResolveContext::default()
        };
        assert_eq!(
            parse_length_value(&toks("max(0px,(100vw - 1200px)/2)"), &ctx),
            Some(LengthValue::Px(40.0))
        );
        let wide = ResolveContext {
            viewport_width: 1920.0,
            ..ctx
        };
        assert_eq!(
            parse_length_value(&toks("max(0px,(100vw - 1200px)/2)"), &wide),
            Some(LengthValue::Px(360.0))
        );
        assert_eq!(
            parse_length_value(&toks("max(0px,(100vw - 2000px)/2)"), &ctx),
            Some(LengthValue::Px(0.0))
        );
        assert_eq!(
            parse_length_value(&toks("calc(-1*(10px + 2*clamp(4px, 20px, 8px)))"), &ctx),
            Some(LengthValue::Px(-26.0))
        );
        assert_eq!(
            parse_length_value(&toks("min((100% - 20px)/2, 30px)"), &ctx)
                .and_then(|v| v.resolve_px(100.0)),
            Some(30.0)
        );
        assert_eq!(
            parse_length_value(&toks("env(unknown, (20px - 4px)/2)"), &ctx),
            Some(LengthValue::Px(8.0))
        );
        assert_eq!(
            parse_length_value(&toks("clamp(0px, (100vw - 1200px)/2, 100px)"), &ctx),
            Some(LengthValue::Px(40.0))
        );
        // Unary operators and nested parentheses in calc().
        assert_eq!(
            parse_length_value(&toks("calc(10px + -(2px * 3))"), &ctx),
            Some(LengthValue::Px(4.0))
        );
    }

    #[test]
    fn split_whitespace_handles_component_boundaries() {
        let t = toks("22px max(var(--g),env(safe-area-inset-right,0px))0 max(var(--g),env(x,0px))");
        let parts = split_whitespace(&t);
        assert_eq!(parts.len(), 4, "parts: {parts:?}");
        assert_eq!(tokens_to_string(parts[0]), "22px");
        assert_eq!(
            tokens_to_string(parts[1]),
            "max(var(--g),env(safe-area-inset-right,0px))"
        );
        assert_eq!(tokens_to_string(parts[2]), "0");
        assert_eq!(tokens_to_string(parts[3]), "max(var(--g),env(x,0px))");
        let url = toks("url(a.png)no-repeat red");
        let parts = split_whitespace(&url);
        assert_eq!(parts.len(), 3);
        assert_eq!(tokens_to_string(parts[0]), "url(a.png)");
        assert_eq!(tokens_to_string(parts[1]), "no-repeat");
    }
}
