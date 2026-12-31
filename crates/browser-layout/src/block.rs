//! Block layout, floats, absolutely/fixed positioned boxes and relative offsets.

use std::sync::Arc;

use browser_common::{EdgeSizes, Rect};
use browser_css::{BoxSizing, Clear, ComputedStyle, Display, Float, LengthValue, Position};
use browser_gfx::StickyInsets;

use crate::boxtree::{BoxId, BoxKind, StickyInfo};
use crate::state::{BlockCb, FloatCtx, FloatSide, LayoutState, PendingAbs, WidthResult};
use crate::util::{
    collapse_margins, edges_px, is_block_level_display, is_image_tag, is_media_tag, is_out_of_flow,
    line_height_px, resolve_len, resolve_or_zero, used_border,
};

impl<'a> LayoutState<'a> {
    /// Lay out the synthetic document root and drain page-level positioned boxes.
    pub(crate) fn layout_document(&mut self, root: BoxId) {
        let vw = self.viewport_w;
        let vh = self.viewport_h;
        let mut floats = FloatCtx::default();
        let cb = BlockCb {
            x: 0.0,
            y: 0.0,
            width: vw,
            height: None,
            x_override: Some(0.0),
            width_override: None,
            height_override: None,
            shrink_to_fit: false,
            collapse_top: false,
            collapse_bottom: false,
        };
        self.layout_box(root, cb, &mut floats);

        // Absolute boxes whose containing block is the initial containing block.
        let drain_abs = std::mem::take(&mut self.pending_abs);
        let icb = Rect::new(0.0, 0.0, vw, vh);
        for p in drain_abs {
            self.layout_abs(p, icb, false);
        }
        // Fixed positioned boxes (including ones created while laying abs boxes).
        let mut guard = 0;
        while guard < 32 {
            guard += 1;
            if self.pending_fixed.is_empty() {
                break;
            }
            let fixed = std::mem::take(&mut self.pending_fixed);
            for p in fixed {
                self.layout_abs(p, icb, true);
            }
        }
        let _ = vh;
    }

    /// Lay out one block-level box (also used for floated, absolute, flex and
    /// grid items, table cells and atomic inline-blocks).
    pub(crate) fn layout_box(&mut self, id: BoxId, cb: BlockCb, floats: &mut FloatCtx) {
        if self.depth >= 1024 {
            return;
        }
        let Some(b) = self.boxes.get(id as usize) else {
            return;
        };
        if b.laid_out {
            return;
        }
        if b.kind == BoxKind::Element && b.tag.as_deref().is_some_and(crate::util::is_frameset_tag)
        {
            let viewport = Rect::new(0.0, 0.0, self.viewport_w, self.viewport_h);
            self.layout_frameset(id, viewport);
            return;
        }
        self.boxes[id as usize].laid_out = true;
        self.depth += 1;

        let style = self.style(id);
        let display = self.boxes[id as usize].display;
        let leaf = self.leaf_size_for_cb(id, &style, cb.height);
        let ratio = style
            .box_model
            .aspect_ratio
            .filter(|r| r.is_finite() && *r > 0.0);
        let spec_h = self.specified_content_height(&style, cb.height);
        let is_table = matches!(display, Display::Table | Display::InlineTable);
        let wants_shrink = cb.shrink_to_fit
            || (is_table
                && !style.width().is_definite()
                && !matches!(
                    style.width(),
                    LengthValue::Percent(_) | LengthValue::Calc(_)
                ));
        let (min_c, max_c) = if wants_shrink
            && leaf.is_none()
            && !style.width().is_definite()
            && !self.is_leaf(id)
        {
            self.intrinsic_width(id)
        } else {
            (0.0, 0.0)
        };
        let width_res: WidthResult = self.resolve_width(
            &style,
            cb.width,
            cb.width,
            wants_shrink,
            leaf,
            (min_c, max_c),
            cb.width_override,
        );
        let pad_h = width_res.padding.horizontal();
        let pad_v = width_res.padding.vertical();
        let border_h = width_res.border.horizontal();
        let border_v = width_res.border.vertical();

        // Resolve vertical margins against the containing block width.
        let style_margins = edges_px(style.margin(), cb.width);
        let (ml, mr) = if cb.x_override.is_some() {
            (style_margins.left, style_margins.right)
        } else {
            (width_res.margin_left, width_res.margin_right)
        };
        let bx = cb.x_override.unwrap_or(cb.x + ml);
        let border_box_w = width_res.content_w + pad_h + border_h;

        {
            let b = &mut self.boxes[id as usize];
            b.padding = width_res.padding;
            b.border = width_res.border;
            b.margin = EdgeSizes::new(style_margins.top, mr, style_margins.bottom, ml);
            b.content_width = width_res.content_w;
            b.rect.x = if bx.is_finite() { bx } else { 0.0 };
            b.rect.y = if cb.y.is_finite() { cb.y } else { 0.0 };
            b.rect.width = if border_box_w.is_finite() {
                border_box_w.max(0.0)
            } else {
                0.0
            };
            b.rect.height = 0.0;
        }

        let content_x =
            self.boxes[id as usize].rect.x + width_res.border.left + width_res.padding.left;
        let content_y =
            self.boxes[id as usize].rect.y + width_res.border.top + width_res.padding.top;
        let content_w = width_res.content_w;

        // Determine the definite content height for percentage children. A
        // preferred `aspect-ratio` with auto height derives the height from the
        // resolved width.
        let mut known_h: Option<f32> = cb.height_override.or(spec_h);
        if known_h.is_none()
            && let Some(r) = ratio
        {
            known_h = Some((width_res.content_w / r).max(0.0));
        }

        // Abs descendants drained by this box when it is a containing block.
        let abs_mark = self.pending_abs.len();

        let mut content_h: Option<f32> = known_h;
        let mut baseline_abs: Option<f32> = None;
        let has_children = !self.boxes[id as usize].children.is_empty();

        if cb.height_override.is_none() && !has_children && leaf.is_some() {
            // Leaf box: height comes from intrinsic content or aspect ratio.
            let (iw, ih) = leaf.unwrap_or((0.0, 0.0));
            let is_img = self
                .dom
                .tag_name(self.boxes[id as usize].node)
                .is_some_and(|tag| is_image_tag(tag) || is_media_tag(tag));
            if spec_h.is_none() && content_h.is_none() {
                let h = if is_img && style.width().is_definite() && iw > 0.0 && ih > 0.0 {
                    content_w * ih / iw
                } else {
                    ih
                };
                content_h = Some(h);
            }
        } else if has_children || leaf.is_none() {
            if self.is_leaf(id) {
                // Form widgets with children are still leaves.
                if content_h.is_none() {
                    content_h = leaf.map(|(_, ih)| ih);
                }
            } else {
                let is_bfc = self.boxes[id as usize].bfc_root;
                let ignore_first = cb.collapse_top || self.can_collapse_top(id, &style);
                let ignore_last = cb.collapse_bottom || self.can_collapse_bottom(id, &style);
                let mut local_floats = FloatCtx::default();
                let (h, base) = if is_bfc {
                    let r = self.layout_children_dispatch(
                        id,
                        content_x,
                        content_y,
                        content_w,
                        known_h,
                        &style,
                        &mut local_floats,
                        ignore_first,
                        ignore_last,
                    );
                    let float_bottom = local_floats.max_bottom(content_y);
                    let h = r.0.max(float_bottom - content_y);
                    (h, r.1)
                } else {
                    self.layout_children_dispatch(
                        id,
                        content_x,
                        content_y,
                        content_w,
                        known_h,
                        &style,
                        floats,
                        ignore_first,
                        ignore_last,
                    )
                };
                if content_h.is_none() {
                    content_h = Some(h);
                }
                baseline_abs = base;
            }
        } else if spec_h.is_none() && has_children {
            // Text box laid as a block fallback.
            let h = line_height_px(&style);
            content_h = Some(h);
        }

        // Resolve final content height.
        let raw_h = content_h.unwrap_or(0.0);
        let final_h = self.clamp_height(&style, raw_h, cb.height);
        let border_box_h = final_h + pad_v + border_v;
        {
            let b = &mut self.boxes[id as usize];
            b.content_height = final_h;
            b.rect.height = if border_box_h.is_finite() {
                border_box_h.max(0.0)
            } else {
                0.0
            };
            b.baseline = match baseline_abs {
                Some(abs) => (abs - b.rect.y).clamp(0.0, b.rect.height),
                None => b.rect.height,
            };
        }

        // Positioned box: drain abs descendants against this padding box.
        let position = style.position();
        if matches!(
            position,
            Position::Relative | Position::Absolute | Position::Fixed | Position::Sticky
        ) {
            let drain = self.pending_abs.split_off(abs_mark);
            let cb_rect = self.boxes[id as usize].padding_rect();
            for p in drain {
                self.layout_abs(p, cb_rect, false);
            }
        }

        // Relative offsets are applied visually after normal flow.
        if matches!(position, Position::Relative) {
            let left = resolve_len(&style.box_model.left, cb.width);
            let right = resolve_len(&style.box_model.right, cb.width);
            let cb_h = cb.height.unwrap_or(0.0);
            let top = resolve_len(&style.box_model.top, cb_h);
            let bottom = resolve_len(&style.box_model.bottom, cb_h);
            let dx = match (left, right) {
                (Some(l), _) => l,
                (None, Some(r)) => -r,
                _ => 0.0,
            };
            let dy = match (top, bottom) {
                (Some(t), _) => t,
                (None, Some(b)) => -b,
                _ => 0.0,
            };
            self.translate_subtree(id, dx, dy);
        }

        // Sticky boxes keep their normal-flow geometry; insets are resolved
        // here and applied at paint/hit-test time for the current page scroll.
        if position == Position::Sticky {
            let insets = StickyInsets {
                top: resolve_vertical_inset(&style.box_model.top, cb.height),
                right: resolve_len(&style.box_model.right, cb.width),
                bottom: resolve_vertical_inset(&style.box_model.bottom, cb.height),
                left: resolve_len(&style.box_model.left, cb.width),
            };
            let containing_box = self.sticky_containing_block(id);
            if let Some(b) = self.boxes.get_mut(id as usize) {
                b.sticky = Some(StickyInfo {
                    containing_box,
                    insets,
                });
            }
        }

        // Position the list marker outside the padding box.
        self.finalize_marker(id, &style);

        self.depth = self.depth.saturating_sub(1);
    }

    /// Nearest block-container ancestor used as the sticky containing block.
    fn sticky_containing_block(&self, id: BoxId) -> Option<BoxId> {
        let mut current = self.boxes.get(id as usize).and_then(|b| b.parent);
        let mut guard = 0usize;
        while let Some(p) = current {
            guard += 1;
            if guard > 1024 {
                break;
            }
            let Some(b) = self.boxes.get(p as usize) else {
                break;
            };
            if b.kind != BoxKind::Text && is_block_container_display(b.display) {
                return Some(p);
            }
            current = b.parent;
        }
        None
    }

    fn finalize_marker(&mut self, id: BoxId, style: &ComputedStyle) {
        let Some(marker) = self.boxes[id as usize].marker.clone() else {
            return;
        };
        let m = self.text.measure(&marker.text, &marker.style);
        let lh = line_height_px(style);
        let b = &self.boxes[id as usize];
        let content_top = b.rect.y + b.border.top + b.padding.top;
        let baseline = content_top + ((lh - m.height).max(0.0) / 2.0) + m.ascent;
        let x = b.rect.x - m.width - 7.0;
        if let Some(mk) = &mut self.boxes[id as usize].marker {
            mk.rect = Rect::new(x, baseline - m.ascent, m.width.max(0.0), m.height.max(0.0));
            mk.baseline = baseline;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn layout_children_dispatch(
        &mut self,
        id: BoxId,
        cx: f32,
        cy: f32,
        cw: f32,
        ch_def: Option<f32>,
        style: &Arc<ComputedStyle>,
        floats: &mut FloatCtx,
        ignore_first: bool,
        ignore_last: bool,
    ) -> (f32, Option<f32>) {
        let display = self.boxes[id as usize].display;
        match display {
            Display::Flex | Display::InlineFlex => {
                let h = self.layout_flex_children(id, cx, cy, cw, ch_def, style);
                (h, None)
            }
            Display::Grid | Display::InlineGrid => {
                let h = self.layout_grid_children(id, cx, cy, cw, ch_def, style);
                (h, None)
            }
            Display::Table | Display::InlineTable => {
                let h = self.layout_table_children(id, cx, cy, cw, ch_def, style);
                (h, None)
            }
            _ => {
                let children = self.children(id);
                let mut has_inline = false;
                let mut has_block = false;
                for &c in &children {
                    let cb = &self.boxes[c as usize];
                    if is_out_of_flow(&cb.style) {
                        continue;
                    }
                    if matches!(cb.style.float(), Float::Left | Float::Right) {
                        continue;
                    }
                    if cb.is_text() || !is_block_level_display(cb.display) {
                        has_inline = true;
                    } else {
                        has_block = true;
                    }
                }
                if has_inline && !has_block {
                    self.layout_inline_children(id, cx, cy, cw, floats)
                } else {
                    self.layout_block_children(
                        id,
                        cx,
                        cy,
                        cw,
                        ch_def,
                        style,
                        floats,
                        ignore_first,
                        ignore_last,
                    )
                }
            }
        }
    }

    /// Stack normal-flow block children vertically with margin collapsing.
    #[allow(clippy::too_many_arguments)]
    fn layout_block_children(
        &mut self,
        id: BoxId,
        content_x: f32,
        content_y: f32,
        content_w: f32,
        ch_def: Option<f32>,
        style: &Arc<ComputedStyle>,
        floats: &mut FloatCtx,
        ignore_first: bool,
        ignore_last: bool,
    ) -> (f32, Option<f32>) {
        let children = self.children(id);
        let first_blk = self.first_block_child(id);
        let last_blk = self.last_block_child(id);
        let center_blocks = matches!(style.text_align(), browser_css::TextAlign::WebkitCenter);
        let mut y = content_y;
        let mut pending = 0.0f32;
        let mut has_any = false;
        let mut last_baseline: Option<f32> = None;

        for c in children {
            let (c_style, c_display, c_text) = {
                let b = &self.boxes[c as usize];
                (Arc::clone(&b.style), b.display, b.is_text())
            };
            if is_out_of_flow(&c_style) {
                let sy = y + if has_any { pending.max(0.0) } else { 0.0 };
                let p = PendingAbs {
                    box_id: c,
                    static_x: content_x,
                    static_y: sy,
                };
                if matches!(c_style.position(), Position::Fixed) {
                    self.pending_fixed.push(p);
                } else {
                    self.pending_abs.push(p);
                }
                continue;
            }
            if matches!(c_style.float(), Float::Left | Float::Right) {
                let fy = y + if has_any { pending.max(0.0) } else { 0.0 };
                self.layout_float(c, content_x, content_w, fy, floats);
                continue;
            }
            if c_text || !is_block_level_display(c_display) {
                continue;
            }

            let (mt_raw, mb_raw) = self.raw_margins(c, content_w);
            let is_first = first_blk == Some(c);
            let is_last = last_blk == Some(c);
            let empty = self.is_margin_empty(c);
            let mt_outer = self.outer_margin_top(c, content_w);
            let mb_outer = self.outer_margin_bottom(c, content_w);
            let mt = if is_first && ignore_first {
                0.0
            } else if empty {
                mt_raw
            } else {
                mt_outer
            };
            let mb_eff = if empty { mb_raw } else { mb_outer };
            let clear = c_style.clear();

            if empty {
                let combined = if has_any {
                    collapse_margins(pending, collapse_margins(mt, mb_raw))
                } else {
                    collapse_margins(mt, mb_raw)
                };
                let mut y_b = y + combined;
                if !matches!(clear, Clear::None) {
                    y_b = y_b.max(floats.clear_y(y, clear));
                }
                let child_cb = BlockCb {
                    x: content_x,
                    y: y_b,
                    width: content_w,
                    height: ch_def,
                    x_override: None,
                    width_override: None,
                    height_override: None,
                    shrink_to_fit: false,
                    collapse_top: false,
                    collapse_bottom: false,
                };
                self.layout_box(c, child_cb, floats);
                if center_blocks {
                    self.center_block_child(c, content_w);
                }
                pending = combined;
                has_any = true;
                last_baseline =
                    Some(self.boxes[c as usize].rect.y + self.boxes[c as usize].baseline);
                continue;
            }

            let mut gap = if has_any {
                collapse_margins(pending, mt)
            } else {
                mt
            };
            let mut y_b = y + gap;
            if !matches!(clear, Clear::None) {
                let cy = floats.clear_y(y_b, clear);
                if cy > y_b {
                    y_b = cy;
                    gap = y_b - y;
                }
            }
            let child_cb = BlockCb {
                x: content_x,
                y: y_b,
                width: content_w,
                height: ch_def,
                x_override: None,
                width_override: None,
                height_override: None,
                shrink_to_fit: false,
                collapse_top: ignore_first && is_first,
                collapse_bottom: ignore_last && is_last,
            };
            self.layout_box(c, child_cb, floats);
            if center_blocks {
                self.center_block_child(c, content_w);
            }
            let cb_box = &self.boxes[c as usize];
            y = cb_box.rect.bottom();
            last_baseline = Some(cb_box.rect.y + cb_box.baseline);
            pending = mb_eff;
            has_any = true;
        }
        let mut h = (y - content_y).max(0.0);
        // In a BFC (or when bottom padding/border prevents collapsing), the
        // last child's bottom margin contributes to the parent's auto height.
        if !ignore_last && has_any {
            h += pending.max(0.0);
        }
        (h, last_baseline)
    }

    /// Center an in-flow block-level child's margin box in the parent's
    /// content box (Blink's `-webkit-center` / `<center>` behavior).
    fn center_block_child(&mut self, id: BoxId, content_w: f32) {
        let b = &self.boxes[id as usize];
        let margin_box = b.margin.left + b.rect.width + b.margin.right;
        let delta = ((content_w - margin_box) / 2.0).max(0.0);
        if delta > 0.0 {
            self.translate_subtree(id, delta, 0.0);
        }
    }

    /// Lay out a floated box, positioning it around existing floats.
    pub(crate) fn layout_float(
        &mut self,
        id: BoxId,
        cb_x: f32,
        cb_width: f32,
        y: f32,
        floats: &mut FloatCtx,
    ) {
        let style = self.style(id);
        let clear = style.clear();
        let start_y = floats.clear_y(y, clear);
        let leaf = self.leaf_size_for_cb(id, &style, None);
        let wants_shrink = leaf.is_none() && !style.width().is_definite() && !self.is_leaf(id);
        let intrinsic = if wants_shrink {
            self.intrinsic_width(id)
        } else {
            (0.0, 0.0)
        };
        let wr = self.resolve_width(&style, cb_width, cb_width, true, leaf, intrinsic, None);
        let outer_w = wr.content_w
            + wr.padding.horizontal()
            + wr.border.horizontal()
            + wr.margin_left
            + wr.margin_right;
        let side = match style.float() {
            Float::Right => FloatSide::Right,
            _ => FloatSide::Left,
        };
        let mut fy = start_y;
        let mut chosen_x = cb_x + wr.margin_left;
        let mut attempts = 0;
        while attempts < 64 {
            attempts += 1;
            let (left, right) = floats.available(fy, 1.0, cb_x, cb_width);
            if right - left >= outer_w - 0.01 {
                chosen_x = match side {
                    FloatSide::Left => left + wr.margin_left,
                    FloatSide::Right => {
                        right
                            - wr.margin_right
                            - (wr.content_w + wr.padding.horizontal() + wr.border.horizontal())
                    }
                };
                break;
            }
            match floats.next_bottom(fy) {
                Some(next) if next > fy + 0.01 => fy = next,
                _ => {
                    // Too wide to fit beside existing floats; place at full width.
                    chosen_x = match side {
                        FloatSide::Left => cb_x + wr.margin_left,
                        FloatSide::Right => {
                            cb_x + cb_width
                                - wr.margin_right
                                - (wr.content_w + wr.padding.horizontal() + wr.border.horizontal())
                        }
                    };
                    break;
                }
            }
        }
        let child_cb = BlockCb {
            x: cb_x,
            y: fy,
            width: cb_width,
            height: None,
            x_override: Some(chosen_x),
            width_override: Some(wr.content_w),
            height_override: None,
            shrink_to_fit: false,
            collapse_top: false,
            collapse_bottom: false,
        };
        let mut local = FloatCtx::default();
        self.layout_box(id, child_cb, &mut local);
        let b = &self.boxes[id as usize];
        let margin_rect = Rect::new(
            b.rect.x - b.margin.left,
            b.rect.y - b.margin.top,
            b.rect.width + b.margin.left + b.margin.right,
            b.rect.height + b.margin.top + b.margin.bottom,
        );
        floats.add(margin_rect, side);
    }

    /// Lay out an absolutely or fixed positioned box against `cb` (the
    /// containing block's padding box or the initial containing block).
    pub(crate) fn layout_abs(&mut self, p: PendingAbs, cb: Rect, fixed: bool) {
        let id = p.box_id;
        if self.boxes[id as usize].laid_out {
            return;
        }
        let style = self.style(id);
        let pad = edges_px(style.padding(), cb.width);
        let border = used_border(&style);
        let margins = edges_px(style.margin(), cb.width);
        let m = style.margin();
        let ml_auto = crate::util::is_auto(&m.left);
        let mr_auto = crate::util::is_auto(&m.right);
        let mt_auto = crate::util::is_auto(&m.top);
        let mb_auto = crate::util::is_auto(&m.bottom);
        let mut ml = margins.left;
        let mut mr = margins.right;
        let mt = margins.top;
        let mb = margins.bottom;
        let _ = fixed;

        let left = resolve_len(&style.box_model.left, cb.width);
        let right = resolve_len(&style.box_model.right, cb.width);
        let top = resolve_len(&style.box_model.top, cb.height);
        let bottom = resolve_len(&style.box_model.bottom, cb.height);
        let width_spec = resolve_len(style.width(), cb.width);
        let height_spec = resolve_len(style.height(), cb.height);
        let border_box = matches!(style.box_sizing(), BoxSizing::BorderBox);
        let pad_h = pad.horizontal();
        let pad_v = pad.vertical();
        let border_h = border.horizontal();
        let border_v = border.vertical();
        let leaf = self.leaf_size_for_cb(id, &style, Some(cb.height));
        let intrinsic = if leaf.is_none() && !self.is_leaf(id) {
            self.intrinsic_width(id)
        } else {
            (0.0, 0.0)
        };

        // Horizontal sizing.
        let content_w_opt: Option<f32> = if let Some(w) = width_spec {
            Some(if border_box {
                (w - pad_h - border_h).max(0.0)
            } else {
                w.max(0.0)
            })
        } else if let (Some(l), Some(r)) = (left, right) {
            let auto_margins = (if ml_auto { 0.0 } else { ml }) + (if mr_auto { 0.0 } else { mr });
            Some((cb.width - l - r - auto_margins - pad_h - border_h).max(0.0))
        } else if let Some((iw, _)) = leaf {
            Some(iw.max(0.0))
        } else {
            let avail = cb.width - left.unwrap_or(0.0);
            let wr = self.resolve_width(&style, cb.width, avail, true, None, intrinsic, None);
            Some(wr.content_w)
        };
        let mut content_w = content_w_opt.unwrap_or(0.0);
        content_w = crate::state::clamp_width(&style, content_w, pad_h, border_h, cb.width);
        let outer_w = content_w + pad_h + border_h;

        // Horizontal auto margins with definite inset pair + width.
        if let (Some(l), Some(r)) = (left, right) {
            {
                let remaining = cb.width - l - r - outer_w;
                if ml_auto && mr_auto {
                    let half = (remaining / 2.0).max(0.0);
                    ml = half;
                    mr = half;
                } else if ml_auto {
                    ml = remaining.max(0.0);
                } else if mr_auto {
                    mr = remaining.max(0.0);
                }
            }
        }

        // Vertical sizing.
        let content_h_opt: Option<f32> = if let Some(h) = height_spec {
            Some(if border_box {
                (h - pad_v - border_v).max(0.0)
            } else {
                h.max(0.0)
            })
        } else if let (Some(t), Some(b)) = (top, bottom) {
            let auto_margins = (if mt_auto { 0.0 } else { mt }) + (if mb_auto { 0.0 } else { mb });
            Some((cb.height - t - b - auto_margins - pad_v - border_v).max(0.0))
        } else {
            None
        };
        let outer_h_est = content_h_opt.unwrap_or(0.0) + pad_v + border_v;
        let mut y_final = if let Some(t) = top {
            cb.y + t + mt
        } else if let Some(b) = bottom {
            cb.bottom() - b - mb - outer_h_est
        } else {
            p.static_y + mt
        };
        if let (Some(t), Some(b)) = (top, bottom) {
            let remaining = cb.height - t - b - outer_h_est;
            if mt_auto && mb_auto {
                let half = (remaining / 2.0).max(0.0);
                y_final = cb.y + t + half;
            } else if mt_auto {
                y_final = cb.y + t + remaining.max(0.0);
            }
        }
        let x_final = if let Some(l) = left {
            cb.x + l + ml
        } else if let Some(r) = right {
            cb.right() - r - mr - outer_w
        } else {
            p.static_x + ml
        };

        let child_cb = BlockCb {
            x: cb.x,
            y: y_final,
            width: cb.width,
            height: Some(cb.height),
            x_override: Some(x_final),
            width_override: Some(content_w),
            height_override: content_h_opt,
            shrink_to_fit: false,
            collapse_top: false,
            collapse_bottom: false,
        };
        let mut local = FloatCtx::default();
        self.layout_box(id, child_cb, &mut local);
        // Store the used margins for content bounds/scroll extents.
        if let Some(b) = self.boxes.get_mut(id as usize) {
            b.margin = EdgeSizes::new(mt, mr, mb, ml);
        }
    }

    // ---- Margin collapsing helpers ----

    fn raw_margins(&self, id: BoxId, cb_width: f32) -> (f32, f32) {
        let s = &self.boxes[id as usize].style;
        let mt = resolve_or_zero(&s.margin().top, cb_width);
        let mb = resolve_or_zero(&s.margin().bottom, cb_width);
        (mt, mb)
    }

    pub(crate) fn is_margin_empty(&self, id: BoxId) -> bool {
        let b = &self.boxes[id as usize];
        if !matches!(
            b.display,
            Display::Block | Display::ListItem | Display::FlowRoot
        ) {
            return false;
        }
        if b.bfc_root || b.clips {
            return false;
        }
        // Percentage padding (for example the aspect-ratio `:before`
        // `padding-top: 56.11%` used by YouTube thumbnails) is still 0 in
        // `b.padding` before the child is laid out, so inspect the computed
        // lengths as well; otherwise a pseudo-element with padding is treated
        // as margin-empty and its height is dropped from the parent.
        let pad_lengths = b.style.padding();
        if [
            &pad_lengths.top,
            &pad_lengths.right,
            &pad_lengths.bottom,
            &pad_lengths.left,
        ]
        .iter()
        .any(|len| len.resolve_px(1.0).is_some_and(|v| v.abs() > 0.001))
        {
            return false;
        }
        if b.padding.top > 0.0
            || b.padding.bottom > 0.0
            || b.padding.left > 0.0
            || b.padding.right > 0.0
            || b.border.top > 0.0
            || b.border.bottom > 0.0
            || b.border.left > 0.0
            || b.border.right > 0.0
        {
            return false;
        }
        if !matches!(
            b.style.height(),
            LengthValue::Auto | LengthValue::Keyword(_)
        ) {
            return false;
        }
        if let Some(min_h) = self.style_min_height_px(&b.style)
            && min_h > 0.0
        {
            return false;
        }
        for &c in &b.children {
            let cb = &self.boxes[c as usize];
            if cb.is_text() {
                if cb.text.as_deref().is_some_and(|t| !t.trim().is_empty()) {
                    return false;
                }
            } else {
                return false;
            }
        }
        true
    }

    fn style_min_height_px(&self, style: &ComputedStyle) -> Option<f32> {
        match style.box_model.min_height {
            LengthValue::Px(px) => Some(px),
            _ => None,
        }
    }

    fn first_block_child(&self, id: BoxId) -> Option<BoxId> {
        for &c in &self.boxes[id as usize].children {
            let b = &self.boxes[c as usize];
            if is_out_of_flow(&b.style) {
                continue;
            }
            if matches!(b.style.float(), Float::Left | Float::Right) {
                continue;
            }
            if !b.is_text() && is_block_level_display(b.display) {
                return Some(c);
            }
        }
        None
    }

    fn last_block_child(&self, id: BoxId) -> Option<BoxId> {
        for &c in self.boxes[id as usize].children.iter().rev() {
            let b = &self.boxes[c as usize];
            if is_out_of_flow(&b.style) {
                continue;
            }
            if matches!(b.style.float(), Float::Left | Float::Right) {
                continue;
            }
            if !b.is_text() && is_block_level_display(b.display) {
                return Some(c);
            }
        }
        None
    }

    fn can_collapse_parent_edges(&self, id: BoxId, style: &ComputedStyle) -> bool {
        let b = &self.boxes[id as usize];
        if b.bfc_root || b.clips {
            return false;
        }
        if !matches!(
            b.display,
            Display::Block | Display::ListItem | Display::FlowRoot
        ) {
            return false;
        }
        let _ = style;
        true
    }

    pub(crate) fn can_collapse_top(&self, id: BoxId, style: &ComputedStyle) -> bool {
        if !self.can_collapse_parent_edges(id, style) {
            return false;
        }
        let b = &self.boxes[id as usize];
        if b.border.top > 0.0 || b.padding.top > 0.0 {
            return false;
        }
        self.first_block_child(id).is_some()
    }

    pub(crate) fn can_collapse_bottom(&self, id: BoxId, style: &ComputedStyle) -> bool {
        if !self.can_collapse_parent_edges(id, style) {
            return false;
        }
        let b = &self.boxes[id as usize];
        if b.border.bottom > 0.0 || b.padding.bottom > 0.0 {
            return false;
        }
        if !matches!(style.height(), LengthValue::Auto | LengthValue::Keyword(_)) {
            return false;
        }
        if let Some(min_h) = self.style_min_height_px(style)
            && min_h > 0.0
        {
            return false;
        }
        self.last_block_child(id).is_some()
    }

    pub(crate) fn outer_margin_top(&self, id: BoxId, cb_width: f32) -> f32 {
        let (mt, mb) = self.raw_margins(id, cb_width);
        if self.is_margin_empty(id) {
            return collapse_margins(mt, mb);
        }
        let style = &self.boxes[id as usize].style;
        if self.can_collapse_top(id, style)
            && let Some(first) = self.first_block_child(id)
        {
            return collapse_margins(mt, self.outer_margin_top(first, cb_width));
        }
        mt
    }

    pub(crate) fn outer_margin_bottom(&self, id: BoxId, cb_width: f32) -> f32 {
        let (mt, mb) = self.raw_margins(id, cb_width);
        if self.is_margin_empty(id) {
            return collapse_margins(mt, mb);
        }
        let style = &self.boxes[id as usize].style;
        if self.can_collapse_bottom(id, style)
            && let Some(last) = self.last_block_child(id)
        {
            return collapse_margins(mb, self.outer_margin_bottom(last, cb_width));
        }
        mb
    }
}

fn is_block_container_display(d: Display) -> bool {
    is_block_level_display(d)
        || matches!(
            d,
            Display::InlineBlock | Display::InlineFlex | Display::InlineGrid | Display::InlineTable
        )
}

/// Resolve a vertical inset against an optional definite containing height.
fn resolve_vertical_inset(value: &LengthValue, cb_height: Option<f32>) -> Option<f32> {
    match value {
        LengthValue::Px(px) if px.is_finite() => Some(*px),
        LengthValue::Percent(p) => cb_height.map(|h| p * h / 100.0).filter(|v| v.is_finite()),
        LengthValue::Calc(c) => cb_height.map(|h| c.resolve(h)).filter(|v| v.is_finite()),
        LengthValue::Math(e) => cb_height.map(|h| e.resolve(h)).filter(|v| v.is_finite()),
        _ => None,
    }
}
