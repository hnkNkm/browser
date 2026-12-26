//! Inline token collection and text tokenization (whitespace, CJK, kinsoku).

use std::sync::Arc;

use browser_common::NodeId;
use browser_css::{ComputedStyle, Display, Float, Position, VerticalAlign, Visibility};
use browser_gfx::TextStyle;

use crate::boxtree::{BoxId, BoxKind};
use crate::state::{BlockCb, FloatCtx, LayoutState};
use crate::util::{
    apply_text_transform, edges_px, gfx_text_style, is_block_level_display, is_out_of_flow,
    line_height_px, preserves_newlines, preserves_whitespace, used_border,
};

/// One measured text atom (word, space run, or CJK character cluster).
#[derive(Clone, Debug)]
pub(crate) struct Atom {
    pub box_id: BoxId,
    pub host: NodeId,
    pub text: String,
    pub width: f32,
    /// Full line-height box height.
    pub height: f32,
    /// Distance from the atom's top to its baseline.
    pub ascent: f32,
    pub text_ascent: f32,
    pub text_descent: f32,
    pub style: Arc<TextStyle>,
    pub visible: bool,
    /// True for collapsible single spaces (dropped at line start/end).
    pub collapsible_space: bool,
    pub break_after: bool,
    pub shift: f32,
    /// False for `white-space: nowrap` / `pre` (no automatic wrapping).
    pub wrap_allowed: bool,
}

/// Pre-laid-out atomic inline box (inline-block, replaced, form widget).
#[derive(Clone, Copy, Debug)]
pub(crate) struct AtomicInfo {
    pub box_id: BoxId,
    pub width: f32,
    pub height: f32,
    pub ascent: f32,
    pub margin_left: f32,
    pub margin_top: f32,
    pub valign: VerticalAlign,
}

impl AtomicInfo {
    pub(crate) fn is_baseline_aligned(&self) -> bool {
        matches!(
            self.valign,
            VerticalAlign::Baseline
                | VerticalAlign::Sub
                | VerticalAlign::Super
                | VerticalAlign::Length(_)
        )
    }
}

/// Inline token stream item.
#[derive(Clone, Debug)]
pub(crate) enum Token {
    Open { box_id: BoxId, lead: f32 },
    Close { box_id: BoxId, trail: f32 },
    Atom(Atom),
    Atomic(AtomicInfo),
    ForceBreak,
    Abs { box_id: BoxId, fixed: bool },
    Float { box_id: BoxId },
}

impl<'a> LayoutState<'a> {
    /// Flatten the inline content of `parent_id` into a token stream.
    pub(crate) fn collect_inline_tokens(&mut self, parent_id: BoxId, avail_w: f32) -> Vec<Token> {
        let mut tokens = Vec::new();
        let children = self.children(parent_id);
        for c in children {
            self.collect_inline_box(c, avail_w, &mut tokens, 0);
        }
        tokens
    }

    fn collect_inline_box(&mut self, id: BoxId, avail_w: f32, out: &mut Vec<Token>, depth: u32) {
        if depth > 256 {
            return;
        }
        let Some(b) = self.boxes.get(id as usize) else {
            return;
        };
        let kind = b.kind;
        let display = b.display;
        let style = Arc::clone(&b.style);
        let node = b.node;

        if let Some(tag) = self.dom.tag_name(node) {
            if tag.eq_ignore_ascii_case("br") && kind == BoxKind::Element {
                out.push(Token::ForceBreak);
                return;
            }
            if tag.eq_ignore_ascii_case("wbr") && kind == BoxKind::Element {
                return;
            }
        }

        if is_out_of_flow(&style) {
            let fixed = matches!(style.position(), Position::Fixed);
            out.push(Token::Abs { box_id: id, fixed });
            return;
        }
        if matches!(style.float(), Float::Left | Float::Right) {
            out.push(Token::Float { box_id: id });
            return;
        }

        if kind == BoxKind::Text {
            let text = self.boxes[id as usize].text.clone().unwrap_or_default();
            let host = self.host_element(id);
            self.boxes[id as usize].laid_out = true;
            self.tokenize_text(id, host, &text, &style, out);
            return;
        }

        let inline_box = matches!(display, Display::Inline)
            && !self.is_leaf(id)
            && !self.boxes[id as usize].bfc_root;
        if inline_box {
            self.boxes[id as usize].laid_out = true;
            let margin = edges_px(style.margin(), avail_w);
            let pad = edges_px(style.padding(), avail_w);
            let border = used_border(&style);
            let lead = margin.left + border.left + pad.left;
            let trail = margin.right + border.right + pad.right;
            out.push(Token::Open { box_id: id, lead });
            let children = self.boxes[id as usize].children.clone();
            for c in children {
                self.collect_inline_box(c, avail_w, out, depth + 1);
            }
            out.push(Token::Close { box_id: id, trail });
            return;
        }

        // Atomic inline-level box: lay it out at the origin first. A
        // block-level box inside an inline (e.g. a `<div>` inside an unknown
        // inline wrapper element) behaves like an anonymous-block split: it
        // takes the containing block width rather than shrink-to-fit.
        let info = if is_block_level_display(display) {
            self.layout_block_in_inline(id, avail_w)
        } else {
            self.layout_atomic(id, avail_w)
        };
        out.push(Token::Atomic(info));
    }

    fn host_element(&self, id: BoxId) -> NodeId {
        let mut cur = Some(id);
        let mut guard = 0;
        while let Some(c) = cur {
            guard += 1;
            if guard > 1024 {
                break;
            }
            let b = &self.boxes[c as usize];
            if matches!(b.kind, BoxKind::Element | BoxKind::Pseudo(_)) {
                return b.node;
            }
            if self.dom.is_element(b.node) {
                return b.node;
            }
            cur = b.parent;
        }
        NodeId::ROOT
    }

    /// Lay out an atomic inline-level box at the origin and return its outer metrics.
    pub(crate) fn layout_atomic(&mut self, id: BoxId, avail_w: f32) -> AtomicInfo {
        let cb = BlockCb {
            x: 0.0,
            y: 0.0,
            width: avail_w.max(0.0),
            height: None,
            x_override: Some(0.0),
            width_override: None,
            height_override: None,
            shrink_to_fit: true,
            collapse_top: false,
            collapse_bottom: false,
        };
        let mut local = FloatCtx::default();
        self.layout_box(id, cb, &mut local);
        let b = &self.boxes[id as usize];
        let baseline_off = if b.clips { b.rect.height } else { b.baseline };
        let valign = b.style.box_model.vertical_align;
        AtomicInfo {
            box_id: id,
            width: b.rect.width + b.margin.left + b.margin.right,
            height: b.rect.height + b.margin.top + b.margin.bottom,
            ascent: b.margin.top + baseline_off,
            margin_left: b.margin.left,
            margin_top: b.margin.top,
            valign,
        }
    }

    /// Lay out a block-level box encountered inside an inline formatting
    /// context at the containing block width (no shrink-to-fit).
    pub(crate) fn layout_block_in_inline(&mut self, id: BoxId, avail_w: f32) -> AtomicInfo {
        let cb = BlockCb {
            x: 0.0,
            y: 0.0,
            width: avail_w.max(0.0),
            height: None,
            x_override: Some(0.0),
            width_override: None,
            height_override: None,
            shrink_to_fit: false,
            collapse_top: false,
            collapse_bottom: false,
        };
        let mut local = FloatCtx::default();
        self.layout_box(id, cb, &mut local);
        let b = &self.boxes[id as usize];
        AtomicInfo {
            box_id: id,
            width: b.rect.width + b.margin.left + b.margin.right,
            height: b.rect.height + b.margin.top + b.margin.bottom,
            ascent: b.margin.top,
            margin_left: b.margin.left,
            margin_top: b.margin.top,
            // Block-in-inline boxes sit at the top of their line rather than
            // aligning to the baseline of sibling inline content.
            valign: VerticalAlign::Top,
        }
    }

    /// Tokenize a text box's content according to white-space and CJK rules.
    fn tokenize_text(
        &mut self,
        box_id: BoxId,
        host: NodeId,
        text: &str,
        style: &ComputedStyle,
        out: &mut Vec<Token>,
    ) {
        let ws = style.white_space();
        let preserve = preserves_whitespace(ws);
        let preserve_nl = preserves_newlines(ws);
        let transformed = apply_text_transform(text, style.inherited.text_transform);
        let ts = Arc::new(gfx_text_style(style));
        let lh = line_height_px(style);
        let visible = matches!(style.visibility(), Visibility::Visible);
        let shift = vertical_shift(&style.box_model.vertical_align, style.font_size());
        let collapsible = !preserve;
        let wrap_allowed = !matches!(
            ws,
            browser_css::WhiteSpace::Nowrap | browser_css::WhiteSpace::Pre
        );

        macro_rules! make_atom {
            ($s:expr, $coll:expr, $ba:expr) => {{
                let s: &str = $s;
                let m = self.text.measure(s, &ts);
                let ascent = m.ascent + (lh - m.height) * 0.5;
                Atom {
                    box_id,
                    host,
                    text: s.to_string(),
                    width: m.width.max(0.0),
                    height: lh,
                    ascent,
                    text_ascent: m.ascent,
                    text_descent: m.descent,
                    style: Arc::clone(&ts),
                    visible,
                    collapsible_space: $coll,
                    break_after: $ba,
                    shift,
                    wrap_allowed,
                }
            }};
        }
        macro_rules! flush_word {
            ($word:expr) => {{
                if !$word.is_empty() {
                    let atom = make_atom!($word.as_str(), false, false);
                    out.push(Token::Atom(atom));
                    $word.clear();
                }
            }};
        }
        macro_rules! emit_space {
            () => {{
                let already = matches!(out.last(), Some(Token::Atom(prev)) if prev.collapsible_space);
                if !already {
                    let atom = make_atom!(" ", true, true);
                    out.push(Token::Atom(atom));
                }
            }};
        }

        let mut word = String::new();
        let mut col = 0usize;
        let mut chars = transformed.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\n' && preserve_nl {
                flush_word!(word);
                out.push(Token::ForceBreak);
                col = 0;
                continue;
            }
            if ch == '\n' && !preserve_nl {
                flush_word!(word);
                if collapsible {
                    emit_space!();
                } else {
                    let atom = make_atom!(" ", false, true);
                    out.push(Token::Atom(atom));
                }
                continue;
            }
            let is_ws = ch == ' ' || ch == '\t' || ch == '\r' || ch == '\x0c';
            if is_ws {
                if collapsible {
                    while matches!(chars.peek(), Some(' ' | '\t' | '\r' | '\x0c')) {
                        chars.next();
                    }
                    flush_word!(word);
                    emit_space!();
                    continue;
                }
                flush_word!(word);
                let mut spaces = 0usize;
                let mut cur = Some(ch);
                while let Some(c) = cur {
                    if !matches!(c, ' ' | '\t' | '\r') {
                        break;
                    }
                    if c == '\t' {
                        let n = 8 - (col % 8);
                        spaces += n;
                        col += n;
                    } else if c == ' ' {
                        spaces += 1;
                        col += 1;
                    }
                    cur = match chars.peek() {
                        Some(' ' | '\t' | '\r') => chars.next(),
                        _ => None,
                    };
                }
                if spaces > 0 {
                    let s = " ".repeat(spaces);
                    let atom = make_atom!(s.as_str(), false, true);
                    out.push(Token::Atom(atom));
                }
                continue;
            }
            col += 1;
            if is_cjk_char(ch) {
                flush_word!(word);
                let mut buf = [0u8; 4];
                let atom = make_atom!(ch.encode_utf8(&mut buf), false, true);
                push_cjk_atom(self, out, atom);
                continue;
            }
            word.push(ch);
        }
        flush_word!(word);
    }
}

/// Append a CJK atom, applying basic kinsoku line-start/line-end merging.
pub(crate) fn push_cjk_atom(this: &mut LayoutState<'_>, out: &mut Vec<Token>, atom: Atom) {
    let no_start = atom.text.chars().next().is_some_and(no_line_start);
    let prev_no_end = match out.last() {
        Some(Token::Atom(prev)) => prev.text.chars().last().is_some_and(no_line_end),
        _ => false,
    };
    if (no_start || prev_no_end) && matches!(out.last(), Some(Token::Atom(_))) {
        let style = Arc::clone(&atom.style);
        let lh = atom.height;
        let merge_text = atom.text.clone();
        if let Some(Token::Atom(prev)) = out.last_mut() {
            if !prev.collapsible_space {
                let merged = format!("{}{}", prev.text, merge_text);
                let m = this.text.measure(&merged, &style);
                prev.text = merged;
                prev.width = m.width.max(0.0);
                prev.ascent = m.ascent + (lh - m.height) * 0.5;
                prev.text_ascent = m.ascent;
                prev.text_descent = m.descent;
                prev.break_after = atom.break_after;
                return;
            }
        }
    }
    out.push(Token::Atom(atom));
}

pub(crate) fn vertical_shift(va: &VerticalAlign, font_size: f32) -> f32 {
    match va {
        VerticalAlign::Sub => font_size * 0.2,
        VerticalAlign::Super => -font_size * 0.4,
        VerticalAlign::Length(l) => -l,
        _ => 0.0,
    }
}

pub(crate) fn is_cjk_char(ch: char) -> bool {
    crate::state::is_cjk(ch)
}

/// Characters prohibited at the start of a line (basic kinsoku).
pub(crate) fn no_line_start(ch: char) -> bool {
    matches!(
        ch,
        '。' | '、'
            | '，'
            | '．'
            | '！'
            | '？'
            | '：'
            | '；'
            | '）'
            | '」'
            | '』'
            | '】'
            | '〉'
            | '》'
            | '〕'
            | '｝'
            | 'ー'
            | 'っ'
            | 'ゃ'
            | 'ゅ'
            | 'ょ'
            | 'ぁ'
            | 'ぃ'
            | 'ぅ'
            | 'ぇ'
            | 'ぉ'
            | 'ん'
            | 'ッ'
            | 'ャ'
            | 'ュ'
            | 'ョ'
            | ','
            | '.'
            | ';'
            | ':'
            | '!'
            | '?'
            | ')'
            | ']'
            | '}'
    )
}

/// Characters prohibited at the end of a line (basic kinsoku).
pub(crate) fn no_line_end(ch: char) -> bool {
    matches!(
        ch,
        '（' | '「' | '『' | '【' | '〈' | '《' | '〔' | '｛' | '(' | '[' | '{'
    )
}
