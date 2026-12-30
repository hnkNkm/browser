//! Inline formatting context: line boxes, breaking, alignment, atomics.

use std::sync::Arc;

use browser_common::Rect;

use browser_css::{ComputedStyle, Overflow, Position, TextAlign, TextOverflow};

use crate::TextFragment;
use crate::boxtree::BoxId;
use crate::inline_tokens::{Atom, AtomicInfo, Token};
use crate::state::{FloatCtx, LayoutState, PendingAbs};
use crate::util::{effective_text_align, line_height_px, resolve_len};

enum ItemKind {
    Text(Atom),
    Space(Atom),
    Atomic(AtomicInfo),
    Spacer,
}

struct LineItem {
    x: f32,
    width: f32,
    kind: ItemKind,
}

struct InlineFrag {
    box_id: BoxId,
    x0: f32,
    x1: f32,
}

struct OpenBox {
    box_id: BoxId,
    start_x: f32,
}

struct LineState {
    y: f32,
    left: f32,
    right: f32,
    x: f32,
    items: Vec<LineItem>,
    inline_frags: Vec<InlineFrag>,
    open: Vec<OpenBox>,
    last_was_space: bool,
    has_content: bool,
    space_count: usize,
    strut_ascent: f32,
    strut_descent: f32,
}

impl LineState {
    fn new(y: f32, left: f32, right: f32, strut_ascent: f32, strut_descent: f32) -> Self {
        Self {
            y,
            left,
            right,
            x: left,
            items: Vec::new(),
            inline_frags: Vec::new(),
            open: Vec::new(),
            last_was_space: false,
            has_content: false,
            space_count: 0,
            strut_ascent,
            strut_descent,
        }
    }

    fn start_new_line(&mut self, y: f32, left: f32, right: f32, reopen: Vec<BoxId>) {
        self.y = y;
        self.left = left;
        self.right = right;
        self.x = left;
        self.items.clear();
        self.inline_frags.clear();
        self.last_was_space = false;
        self.has_content = false;
        self.space_count = 0;
        self.open = reopen
            .into_iter()
            .map(|box_id| OpenBox {
                box_id,
                start_x: left,
            })
            .collect();
    }
}

impl<'a> LayoutState<'a> {
    /// Lay out the inline content of a block container into line boxes.
    pub(crate) fn layout_inline_children(
        &mut self,
        parent_id: BoxId,
        cx: f32,
        cy: f32,
        cw: f32,
        floats: &mut FloatCtx,
    ) -> (f32, Option<f32>) {
        let style = self.style(parent_id);
        let align = effective_text_align(style.text_align());
        let strut_lh = line_height_px(&style).max(1.0);
        let strut_ascent = strut_lh * 0.8;
        let strut_descent = strut_lh - strut_ascent;
        let tokens = self.collect_inline_tokens(parent_id, cw);

        let (left, right) = floats.available(cy, strut_lh, cx, cw);
        let indent = resolve_len(&style.inherited.text_indent, cw).unwrap_or(0.0);
        let mut ls = LineState::new(cy, left + indent, right, strut_ascent, strut_descent);
        let mut last_baseline: Option<f32> = None;
        let mut deferred_abs: Vec<(PendingAbs, BoxId)> = Vec::new();

        for tok in tokens {
            match tok {
                Token::Abs { box_id, fixed } => {
                    let sx = if ls.has_content { ls.x } else { ls.left };
                    let p = PendingAbs {
                        box_id,
                        static_x: sx,
                        static_y: ls.y,
                    };
                    if fixed {
                        self.pending_fixed.push(p);
                    } else if let Some(container) = self.nearest_positioned_inline(&ls.open) {
                        deferred_abs.push((p, container));
                    } else {
                        self.pending_abs.push(p);
                    }
                }
                Token::Float { box_id } => {
                    let had = ls.has_content || !ls.items.is_empty() || !ls.open.is_empty();
                    let reopen = if had {
                        let (_, base, reopen) = self.finish_inline_line(&style, &mut ls, false);
                        last_baseline = Some(base);
                        reopen
                    } else {
                        ls.open.drain(..).map(|o| o.box_id).collect()
                    };
                    let fy = ls.y;
                    self.layout_float(box_id, cx, cw, fy, floats);
                    let (l, r) = floats.available(fy, strut_lh, cx, cw);
                    ls.start_new_line(fy, l, r, reopen);
                }
                Token::ForceBreak => {
                    let (_, base, reopen) = self.finish_inline_line(&style, &mut ls, false);
                    last_baseline = Some(base);
                    let new_y = ls.y;
                    let (l, r) = floats.available(new_y, strut_lh, cx, cw);
                    ls.start_new_line(new_y, l, r, reopen);
                }
                Token::Open { box_id, lead } => {
                    let start_x = ls.x;
                    ls.open.push(OpenBox { box_id, start_x });
                    if lead > 0.0 {
                        ls.items.push(LineItem {
                            x: ls.x,
                            width: lead,
                            kind: ItemKind::Spacer,
                        });
                        ls.x += lead;
                        ls.has_content = true;
                    }
                }
                Token::Close { box_id, trail } => {
                    if trail > 0.0 {
                        ls.items.push(LineItem {
                            x: ls.x,
                            width: trail,
                            kind: ItemKind::Spacer,
                        });
                        ls.x += trail;
                        ls.has_content = true;
                    }
                    if let_some_close(&mut ls, box_id) {
                        // Fragment closed in finish.
                    }
                }
                Token::Atom(atom) => {
                    self.place_inline_atom(&style, align, &mut ls, floats, cx, cw, strut_lh, atom);
                }
                Token::Atomic(info) => {
                    let wrap_ok = !matches!(
                        style.white_space(),
                        browser_css::WhiteSpace::Nowrap | browser_css::WhiteSpace::Pre
                    );
                    if wrap_ok && ls.x + info.width > ls.right + 0.01 && ls.has_content {
                        let justify = matches!(align, TextAlign::Justify);
                        let (_, base, reopen) = self.finish_inline_line(&style, &mut ls, justify);
                        last_baseline = Some(base);
                        let new_y = ls.y;
                        let (l, r) = floats.available(new_y, strut_lh, cx, cw);
                        ls.start_new_line(new_y, l, r, reopen);
                    }
                    ls.items.push(LineItem {
                        x: ls.x,
                        width: info.width,
                        kind: ItemKind::Atomic(info),
                    });
                    ls.x += info.width;
                    ls.has_content = true;
                    ls.last_was_space = false;
                }
            }
        }

        if ls.has_content || !ls.items.is_empty() || !ls.open.is_empty() {
            let (_, base, _reopen) = self.finish_inline_line(&style, &mut ls, false);
            last_baseline = Some(base);
        }
        // Absolute descendants of a positioned inline are resolved against the
        // union of that inline element's line fragments, which is only known
        // after every line has been laid out. If the inline produced no
        // fragment, fall back to the enclosing block's pending list.
        for (p, container) in deferred_abs {
            if let Some(cb) = self.inline_containing_rect(container) {
                self.layout_abs(p, cb, false);
            } else {
                self.pending_abs.push(p);
            }
        }
        let h = (ls.y - cy).max(0.0);
        (h, last_baseline)
    }

    fn nearest_positioned_inline(&self, open: &[OpenBox]) -> Option<BoxId> {
        open.iter().rev().find_map(|open_box| {
            let style = &self.boxes.get(open_box.box_id as usize)?.style;
            (!matches!(style.position(), Position::Static) || style.has_transform())
                .then_some(open_box.box_id)
        })
    }

    fn inline_containing_rect(&self, box_id: BoxId) -> Option<Rect> {
        let b = self.boxes.get(box_id as usize)?;
        let mut union: Option<Rect> = None;
        for fragment in &b.inline_fragments {
            union = Some(match union {
                Some(prev) => prev.union(*fragment),
                None => *fragment,
            });
        }
        if union.is_none() && b.rect.width > 0.0 && b.rect.height > 0.0 {
            Some(b.rect)
        } else {
            union
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn place_inline_atom(
        &mut self,
        style: &Arc<ComputedStyle>,
        align: TextAlign,
        ls: &mut LineState,
        floats: &mut FloatCtx,
        cx: f32,
        cw: f32,
        strut_lh: f32,
        atom: Atom,
    ) {
        if atom.collapsible_space {
            if !ls.has_content || ls.last_was_space {
                return;
            }
            let w = atom.width;
            let x = ls.x;
            ls.items.push(LineItem {
                x,
                width: w,
                kind: ItemKind::Space(atom),
            });
            ls.x += w;
            ls.space_count += 1;
            ls.last_was_space = true;
            return;
        }
        let justify = matches!(align, TextAlign::Justify);
        if atom.wrap_allowed && ls.x + atom.width > ls.right + 0.01 && ls.has_content {
            let (_, base, reopen) = self.finish_inline_line(style, ls, justify);
            let _ = base;
            let new_y = ls.y;
            let (l, r) = floats.available(new_y, strut_lh, cx, cw);
            ls.start_new_line(new_y, l, r, reopen);
        }
        let line_w = (ls.right - ls.left).max(0.0);
        if atom.wrap_allowed && atom.width > line_w + 0.01 && atom.text.chars().count() > 1 {
            // Break an over-long word into characters.
            let chars: Vec<char> = atom.text.chars().collect();
            for ch in chars {
                let s = ch.to_string();
                let m = self.text.measure(&s, &atom.style);
                let mut ca = atom.clone();
                ca.text = s;
                ca.width = m.width.max(0.0);
                if ls.x + ca.width > ls.right + 0.01 && ls.has_content {
                    let (_, _, reopen) = self.finish_inline_line(style, ls, justify);
                    let new_y = ls.y;
                    let (l, r) = floats.available(new_y, strut_lh, cx, cw);
                    ls.start_new_line(new_y, l, r, reopen);
                }
                let w = ca.width;
                let x = ls.x;
                ls.items.push(LineItem {
                    x,
                    width: w,
                    kind: ItemKind::Text(ca),
                });
                ls.x += w;
                ls.has_content = true;
                ls.last_was_space = false;
            }
            return;
        }
        let w = atom.width;
        let x = ls.x;
        ls.items.push(LineItem {
            x,
            width: w,
            kind: ItemKind::Text(atom),
        });
        ls.x += w;
        ls.has_content = true;
        ls.last_was_space = false;
    }

    fn truncate_line_with_ellipsis(&mut self, ls: &mut LineState) {
        let content_end = ls.items.last().map(|i| i.x + i.width).unwrap_or(ls.left);
        if content_end <= ls.right + 0.01 {
            return;
        }
        let Some(template) = ls.items.iter().find_map(|item| match &item.kind {
            ItemKind::Text(atom) => Some(atom.clone()),
            _ => None,
        }) else {
            return;
        };
        let ellipsis = "…";
        let ellipsis_width = self.text.measure(ellipsis, &template.style).width.max(0.0);
        let target = (ls.right - ellipsis_width).max(ls.left);
        let mut kept: Vec<LineItem> = Vec::new();
        for item in std::mem::take(&mut ls.items) {
            if item.x >= target - 0.01 {
                break;
            }
            match &item.kind {
                ItemKind::Text(_) | ItemKind::Space(_) => {
                    let available = target - item.x;
                    if item.width <= available + 0.01 {
                        kept.push(item);
                        continue;
                    }
                    let a = match &item.kind {
                        ItemKind::Text(atom) | ItemKind::Space(atom) => atom.clone(),
                        _ => break,
                    };
                    if available > 0.0 && !a.text.is_empty() {
                        let mut text = String::new();
                        let mut width = 0.0f32;
                        for ch in a.text.chars() {
                            let mut buf = [0u8; 4];
                            let piece = ch.encode_utf8(&mut buf);
                            let advance = self.text.measure(piece, &a.style).width.max(0.0);
                            if width + advance > available + 0.01 {
                                break;
                            }
                            text.push(ch);
                            width += advance;
                        }
                        if !text.is_empty() {
                            let mut split = a;
                            split.text = text;
                            split.width = width;
                            split.collapsible_space = false;
                            split.break_after = false;
                            kept.push(LineItem {
                                x: item.x,
                                width,
                                kind: ItemKind::Text(split),
                            });
                        }
                    }
                    break;
                }
                ItemKind::Atomic(_) => {
                    if item.x + item.width <= target + 0.01 {
                        kept.push(item);
                    } else {
                        break;
                    }
                }
                ItemKind::Spacer => kept.push(item),
            }
        }
        let ellipsis_x = kept
            .last()
            .map(|item| item.x + item.width)
            .unwrap_or(ls.left);
        let mut ellipsis_atom = template;
        ellipsis_atom.text = ellipsis.to_string();
        ellipsis_atom.width = ellipsis_width;
        ellipsis_atom.collapsible_space = false;
        ellipsis_atom.break_after = false;
        ellipsis_atom.wrap_allowed = false;
        kept.push(LineItem {
            x: ellipsis_x,
            width: ellipsis_width,
            kind: ItemKind::Text(ellipsis_atom),
        });
        ls.items = kept;
    }

    /// Finalize the current line, emitting text fragments and translating atomics.
    fn finish_inline_line(
        &mut self,
        style: &Arc<ComputedStyle>,
        ls: &mut LineState,
        justify_requested: bool,
    ) -> (f32, f32, Vec<BoxId>) {
        // Drop trailing collapsible spaces.
        while let Some(last) = ls.items.last() {
            if matches!(last.kind, ItemKind::Space(_)) {
                ls.items.pop();
            } else {
                break;
            }
        }
        if matches!(style.text_overflow(), TextOverflow::Ellipsis)
            && style.overflow_x() != Overflow::Visible
        {
            self.truncate_line_with_ellipsis(ls);
        }
        ls.space_count = ls
            .items
            .iter()
            .filter(|i| matches!(i.kind, ItemKind::Space(_)))
            .count();
        let content_end = ls.items.last().map(|i| i.x + i.width).unwrap_or(ls.left);
        let x_end = content_end.max(ls.left);

        // Close inline fragments for boxes still open and schedule reopen.
        let open_boxes: Vec<(BoxId, f32)> = ls.open.iter().map(|o| (o.box_id, o.start_x)).collect();
        let reopen: Vec<BoxId> = open_boxes.iter().map(|(id, _)| *id).collect();
        for (box_id, start_x) in open_boxes {
            ls.inline_frags.push(InlineFrag {
                box_id,
                x0: start_x,
                x1: x_end.max(start_x),
            });
        }
        ls.open.clear();

        // Compute line ascent/descent from placed items.
        let mut max_ascent = 0.0f32;
        let mut max_descent = 0.0f32;
        let mut any_metric = false;
        for item in &ls.items {
            match &item.kind {
                ItemKind::Text(a) | ItemKind::Space(a) => {
                    let a_ = a.ascent - a.shift;
                    let d_ = a.height - a.ascent + a.shift;
                    max_ascent = max_ascent.max(a_);
                    max_descent = max_descent.max(d_);
                    any_metric = true;
                }
                ItemKind::Atomic(ai) => {
                    if ai.is_baseline_aligned() {
                        max_ascent = max_ascent.max(ai.ascent);
                        max_descent = max_descent.max(ai.height - ai.ascent);
                        any_metric = true;
                    }
                }
                ItemKind::Spacer => {}
            }
        }
        let (line_ascent, line_descent) = if any_metric && (max_ascent + max_descent) > 0.0 {
            (max_ascent.max(0.0), max_descent.max(0.0))
        } else {
            (ls.strut_ascent, ls.strut_descent)
        };
        // Non-baseline aligned atomics (top/middle/bottom) enlarge the line if taller.
        let mut line_height = (line_ascent + line_descent).max(0.0);
        for item in &ls.items {
            if let ItemKind::Atomic(ai) = &item.kind
                && !ai.is_baseline_aligned()
                && ai.height > line_height
            {
                line_height = ai.height;
            }
        }
        let line_top = ls.y;
        let baseline = line_top + line_ascent;

        // Horizontal alignment.
        let width = (x_end - ls.left).max(0.0);
        let free = ls.right - ls.left - width;
        let align = effective_text_align(style.text_align());
        let offset = match align {
            TextAlign::Right | TextAlign::End => free.max(0.0),
            TextAlign::Center | TextAlign::WebkitCenter => (free / 2.0).max(0.0),
            TextAlign::Left | TextAlign::Start | TextAlign::Justify => 0.0,
        };
        let justify = matches!(align, TextAlign::Justify)
            && justify_requested
            && ls.space_count > 0
            && free > 0.0;
        let extra = if justify {
            free / ls.space_count as f32
        } else {
            0.0
        };

        let items: Vec<LineItem> = std::mem::take(&mut ls.items);
        let mut cum = 0.0f32;
        let mut idx = 0usize;
        while idx < items.len() {
            let is_space = matches!(items[idx].kind, ItemKind::Space(_));
            match &items[idx].kind {
                ItemKind::Text(a) | ItemKind::Space(a) => {
                    let box_id = a.box_id;
                    let node = self.boxes[box_id as usize].node;
                    let start_x = items[idx].x + offset + cum;
                    let eff_w = items[idx].width + if is_space { extra } else { 0.0 };
                    let mut run_text = a.text.clone();
                    let mut run_w = eff_w;
                    let rep = a.clone();
                    let mut next_cum = cum + if is_space { extra } else { 0.0 };
                    let mut j = idx + 1;
                    while j < items.len() {
                        let sp = matches!(items[j].kind, ItemKind::Space(_));
                        let same = match &items[j].kind {
                            ItemKind::Text(b) | ItemKind::Space(b) => b.box_id == box_id,
                            _ => false,
                        };
                        if !same {
                            break;
                        }
                        if let ItemKind::Text(b) | ItemKind::Space(b) = &items[j].kind {
                            run_text.push_str(&b.text);
                            run_w += items[j].width + if sp { extra } else { 0.0 };
                            if sp {
                                next_cum += extra;
                            }
                        }
                        j += 1;
                    }
                    let run_baseline = baseline + rep.shift;
                    let rect = Rect::new(
                        start_x,
                        run_baseline - rep.text_ascent,
                        run_w.max(0.0),
                        (rep.text_ascent + rep.text_descent).max(0.0),
                    );
                    let frag = TextFragment {
                        node,
                        host: rep.host,
                        text: Arc::from(run_text),
                        rect,
                        baseline: run_baseline,
                        style: rep.style,
                        visible: rep.visible,
                    };
                    let frag_idx = self.fragments.len();
                    self.fragments.push(frag);
                    if let Some(b) = self.boxes.get_mut(box_id as usize) {
                        b.frag_indices.push(frag_idx);
                    }
                    idx = j;
                    cum = next_cum;
                }
                ItemKind::Atomic(ai) => {
                    let ai = *ai;
                    let x_pos = items[idx].x + offset + cum;
                    let target_x = x_pos + ai.margin_left;
                    let target_y = match ai.valign {
                        browser_css::VerticalAlign::Top | browser_css::VerticalAlign::TextTop => {
                            line_top + ai.margin_top
                        }
                        browser_css::VerticalAlign::Bottom
                        | browser_css::VerticalAlign::TextBottom => {
                            line_top + line_height - ai.height + ai.margin_top
                        }
                        browser_css::VerticalAlign::Middle => {
                            line_top + (line_height - ai.height).max(0.0) / 2.0 + ai.margin_top
                        }
                        _ => baseline - ai.ascent + ai.margin_top,
                    };
                    let (cur_x, cur_y) = {
                        let b = &self.boxes[ai.box_id as usize];
                        (b.rect.x, b.rect.y)
                    };
                    self.translate_subtree(ai.box_id, target_x - cur_x, target_y - cur_y);
                    idx += 1;
                }
                ItemKind::Spacer => {
                    idx += 1;
                }
            }
        }

        // Inline element fragments.
        let frags = std::mem::take(&mut ls.inline_frags);
        for f in frags {
            if let Some(b) = self.boxes.get_mut(f.box_id as usize) {
                b.inline_fragments.push(Rect::new(
                    f.x0 + offset,
                    line_top,
                    (f.x1 - f.x0).max(0.0),
                    line_height,
                ));
            }
        }

        ls.y = line_top + line_height;
        (line_height, baseline, reopen)
    }
}

/// Close an inline box fragment at a `Close` token.
fn let_some_close(ls: &mut LineState, box_id: BoxId) -> bool {
    if let Some(pos) = ls.open.iter().rposition(|o| o.box_id == box_id) {
        let st = ls.open.remove(pos);
        let x1 = ls.x;
        ls.inline_frags.push(InlineFrag {
            box_id,
            x0: st.start_x,
            x1: x1.max(st.start_x),
        });
        true
    } else {
        false
    }
}
