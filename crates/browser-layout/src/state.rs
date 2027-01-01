//! Shared layout state, float context, sizing helpers and intrinsic widths.

use std::borrow::Cow;
use std::sync::Arc;

use browser_common::{EdgeSizes, NodeId, Point, Rect, Size};
use browser_css::{BoxSizing, ComputedStyle, Display, LengthValue, Position, WhiteSpace};
use browser_dom::DomTree;
use browser_gfx::{TextEngine, TextMetrics};
use rustc_hash::FxHashMap;

use crate::boxtree::{
    BoxId, BoxKind, FormWidget, ImageInfo, LayoutBox, MAX_BOXES, box_escapes_clip,
};
use crate::util::{
    edge_px, edges_px, gfx_text_style, is_block_level_display, is_frame_tag, is_image_tag,
    is_media_tag, is_out_of_flow, line_height_px, non_negative, resolve_len, used_border,
};
use crate::{ImageResolver, LayoutTree, TextFragment};

/// A pending absolutely/fixed positioned box.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PendingAbs {
    pub box_id: BoxId,
    pub static_x: f32,
    pub static_y: f32,
}

/// Float side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FloatSide {
    Left,
    Right,
}

/// One float in a block formatting context.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FloatItem {
    pub rect: Rect,
    pub side: FloatSide,
}

/// Float state for one block formatting context.
#[derive(Clone, Debug, Default)]
pub(crate) struct FloatCtx {
    pub floats: Vec<FloatItem>,
}

impl FloatCtx {
    /// Available horizontal interval at vertical span `[y, y + height]`.
    pub fn available(&self, y: f32, height: f32, x: f32, width: f32) -> (f32, f32) {
        let mut left = x;
        let mut right = x + width;
        let h = if height.is_finite() && height > 0.0 {
            height
        } else {
            1.0
        };
        let bottom = y + h;
        for f in &self.floats {
            let overlaps = f.rect.y < bottom && f.rect.bottom() > y;
            if !overlaps {
                continue;
            }
            match f.side {
                FloatSide::Left => left = left.max(f.rect.right()),
                FloatSide::Right => right = right.min(f.rect.x),
            }
        }
        if left > right {
            left = x;
            right = x + width;
        }
        (left, right)
    }

    /// y position pushed below floats matching `clear`.
    pub fn clear_y(&self, mut y: f32, clear: browser_css::Clear) -> f32 {
        if clear == browser_css::Clear::None {
            return y;
        }
        for f in &self.floats {
            let matches = match clear {
                browser_css::Clear::None => false,
                browser_css::Clear::Left => f.side == FloatSide::Left,
                browser_css::Clear::Right => f.side == FloatSide::Right,
                browser_css::Clear::Both => true,
            };
            if matches {
                y = y.max(f.rect.bottom());
            }
        }
        y
    }

    /// Next float bottom strictly greater than `y`, if any.
    pub fn next_bottom(&self, y: f32) -> Option<f32> {
        let mut best: Option<f32> = None;
        for f in &self.floats {
            if f.rect.bottom() > y + 0.01 {
                best = Some(match best {
                    Some(b) => b.min(f.rect.bottom()),
                    None => f.rect.bottom(),
                });
            }
        }
        best
    }

    /// Bottom of the lowest float (or `y` when none).
    pub fn max_bottom(&self, y: f32) -> f32 {
        let mut b = y;
        for f in &self.floats {
            b = b.max(f.rect.bottom());
        }
        b
    }

    pub fn add(&mut self, rect: Rect, side: FloatSide) {
        self.floats.push(FloatItem { rect, side });
    }
}

/// Containing-block parameters and overrides for laying out one block box.
#[derive(Clone, Copy, Debug)]
pub(crate) struct BlockCb {
    /// Containing block content-box left edge.
    pub x: f32,
    /// Border-box top y to place the box at (unless overridden).
    pub y: f32,
    /// Containing block content-box width.
    pub width: f32,
    /// Containing block definite content height, if any.
    pub height: Option<f32>,
    /// Explicit border-box x override (absolute/flex/grid/table cells).
    pub x_override: Option<f32>,
    /// Explicit content width override.
    pub width_override: Option<f32>,
    /// Explicit content height override.
    pub height_override: Option<f32>,
    /// Shrink-to-fit when width is auto (floats, inline-blocks, abs).
    pub shrink_to_fit: bool,
    /// First child's top margin already collapsed into this box's margin.
    pub collapse_top: bool,
    /// Last child's bottom margin escapes into this box's margin.
    pub collapse_bottom: bool,
}

/// Resolved horizontal metrics of a block box.
#[derive(Clone, Copy, Debug)]
pub(crate) struct WidthResult {
    pub content_w: f32,
    pub margin_left: f32,
    pub margin_right: f32,
    pub padding: EdgeSizes,
    pub border: EdgeSizes,
}

/// Mutable per-pass layout state.
pub(crate) struct LayoutState<'a> {
    pub dom: &'a DomTree,
    pub text: &'a mut TextEngine,
    pub images: &'a dyn ImageResolver,
    pub boxes: Vec<LayoutBox>,
    pub fragments: Vec<TextFragment>,
    pub viewport_w: f32,
    pub viewport_h: f32,
    pub pending_abs: Vec<PendingAbs>,
    pub pending_fixed: Vec<PendingAbs>,
    pub depth: u32,
    pub capped: bool,
    pub auto_height_cache: FxHashMap<(BoxId, u32), f32>,
}

impl<'a> LayoutState<'a> {
    pub(crate) fn style(&self, id: BoxId) -> Arc<ComputedStyle> {
        Arc::clone(&self.boxes[id as usize].style)
    }

    pub(crate) fn children(&self, id: BoxId) -> Vec<BoxId> {
        self.boxes[id as usize].children.clone()
    }

    /// True for replaced images, frames and native form widgets.
    pub(crate) fn is_leaf(&self, id: BoxId) -> bool {
        let b = &self.boxes[id as usize];
        if b.kind != BoxKind::Element {
            return false;
        }
        if b.form.is_some() {
            return !b.has_button_children();
        }
        self.dom
            .tag_name(b.node)
            .is_some_and(|tag| is_image_tag(tag) || is_frame_tag(tag) || is_media_tag(tag))
    }

    /// Resolve the intrinsic content size of a replaced element/form widget.
    ///
    /// Also caches the resolved image info on the box.
    pub(crate) fn leaf_content_size(&mut self, id: BoxId) -> Option<(f32, f32)> {
        if self.boxes[id as usize].kind != BoxKind::Element {
            return None;
        }
        if self.boxes[id as usize].has_button_children() {
            return None;
        }
        let node = self.boxes[id as usize].node;
        let style = Arc::clone(&self.boxes[id as usize].style);
        if let Some(tag) = self.dom.tag_name(node) {
            if tag.eq_ignore_ascii_case("iframe") {
                return Some((300.0, 150.0));
            }
            if tag.eq_ignore_ascii_case("frame") {
                // `<frame>` content geometry is assigned by the enclosing
                // frameset cell; standalone frames collapse to zero unless
                // CSS gives them a definite size.
                return Some((0.0, 0.0));
            }
            if is_media_tag(tag) {
                // `<video>` is a replaced element with the HTML default
                // object size 300x150 until metadata reports videoWidth /
                // videoHeight. A poster (if any) is painted through the
                // normal image path but does not determine intrinsic size.
                if self.boxes[id as usize].image.is_none()
                    && let Some((image_id, size)) = self.images.image(node)
                {
                    self.boxes[id as usize].image = Some(ImageInfo { id: image_id, size });
                }
                if !tag.eq_ignore_ascii_case("video") {
                    // `<audio>` has no visual box (UA style hides it).
                    return Some((0.0, 0.0));
                }
                if let Some(size) = self.images.media_size(node)
                    && size.width.is_finite()
                    && size.height.is_finite()
                    && size.width > 0.0
                    && size.height > 0.0
                {
                    return Some((size.width, size.height));
                }
                return Some((300.0, 150.0));
            }
        }
        let is_img = self.dom.tag_name(node).is_some_and(is_image_tag);
        if is_img {
            if self.boxes[id as usize].image.is_none()
                && let Some((image_id, size)) = self.images.image(node)
            {
                let w = if size.width.is_finite() && size.width > 0.0 {
                    size.width
                } else {
                    0.0
                };
                let h = if size.height.is_finite() && size.height > 0.0 {
                    size.height
                } else {
                    0.0
                };
                self.boxes[id as usize].image = Some(ImageInfo {
                    id: image_id,
                    size: Size::new(w, h),
                });
            }
            let img = self.boxes[id as usize].image;
            return Some(match img {
                Some(info) => (info.size.width, info.size.height),
                None => (0.0, 0.0),
            });
        }
        let form = self.boxes[id as usize].form.clone()?;
        let pad = edges_px(style.padding(), 0.0);
        let border = used_border(&style);
        let pad_h = pad.horizontal();
        let border_h = border.horizontal();
        let line_h = line_height_px(&style);
        let border_box = matches!(style.box_sizing(), BoxSizing::BorderBox);
        let convert_total = |total: f32| -> f32 {
            if border_box {
                (total - pad_h - border_h).max(0.0)
            } else {
                total
            }
        };
        let (w, h) = match &form.widget {
            FormWidget::TextInput { .. } => {
                let size_attr = self
                    .dom
                    .get_attribute(node, "size")
                    .and_then(|s| s.trim().parse::<u32>().ok())
                    .filter(|&n| n > 0);
                let total = match size_attr {
                    Some(n) => n as f32 * 8.0,
                    None => 170.0,
                };
                (convert_total(total), line_h)
            }
            FormWidget::Textarea { .. } => {
                let cols = self
                    .dom
                    .get_attribute(node, "cols")
                    .and_then(|s| s.trim().parse::<u32>().ok())
                    .filter(|&n| n > 0)
                    .unwrap_or(20);
                let rows = self
                    .dom
                    .get_attribute(node, "rows")
                    .and_then(|s| s.trim().parse::<u32>().ok())
                    .filter(|&n| n > 0)
                    .unwrap_or(2);
                let ch = self.measure_width("0", &style).max(1.0);
                (cols as f32 * ch, rows as f32 * line_h)
            }
            FormWidget::Select { .. } => (convert_total(170.0), line_h),
            FormWidget::Button { label } => {
                let w = self.measure_width(label, &style);
                (w, line_h)
            }
            FormWidget::Checkbox { .. } | FormWidget::Radio { .. } => (13.0, 13.0),
        };
        Some((w, h))
    }

    /// Resolve a replaced element's content size for layout, accounting for a
    /// definite cross-axis size and intrinsic aspect ratio.
    pub(crate) fn leaf_size_for_cb(
        &mut self,
        id: BoxId,
        style: &ComputedStyle,
        cb_height: Option<f32>,
    ) -> Option<(f32, f32)> {
        let (iw, ih) = self.leaf_content_size(id)?;
        let ratio = style
            .box_model
            .aspect_ratio
            .filter(|r| r.is_finite() && *r > 0.0);
        let height_spec = self.specified_content_height(style, cb_height);
        if let Some(r) = ratio
            && !style.width().is_definite()
            && let Some(h) = height_spec
            && h > 0.0
        {
            return Some(((h * r).max(0.0), h));
        }
        if iw <= 0.0 || ih <= 0.0 || style.width().is_definite() {
            return Some((iw, ih));
        }
        let node = self.boxes[id as usize].node;
        let is_img = self
            .dom
            .tag_name(node)
            .is_some_and(|tag| is_image_tag(tag) || is_media_tag(tag));
        if is_img && let Some(h) = height_spec {
            let w = if let Some(r) = ratio {
                h * r
            } else {
                h * iw / ih
            };
            return Some((w.max(0.0), h));
        }
        Some((iw, ih))
    }

    /// Measure a string's advance width with a computed style.
    pub(crate) fn measure_text(&mut self, text: &str, style: &ComputedStyle) -> TextMetrics {
        let ts = gfx_text_style(style);
        self.text.measure(text, &ts)
    }

    pub(crate) fn measure_width(&mut self, text: &str, style: &ComputedStyle) -> f32 {
        self.measure_text(text, style).width
    }

    /// Resolve used horizontal metrics (width, margins, padding, border).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn resolve_width(
        &self,
        style: &ComputedStyle,
        cb_width: f32,
        available: f32,
        shrink_to_fit: bool,
        leaf: Option<(f32, f32)>,
        intrinsic: (f32, f32),
        forced: Option<f32>,
    ) -> WidthResult {
        let pad = edges_px(style.padding(), cb_width);
        let border = used_border(style);
        let pad_h = pad.horizontal();
        let border_h = border.horizontal();
        let margins = edges_px(style.margin(), cb_width);
        let m = style.margin();
        let ml_auto = crate::util::is_auto(&m.left);
        let mr_auto = crate::util::is_auto(&m.right);
        let mut ml = if ml_auto { 0.0 } else { margins.left };
        let mut mr = if mr_auto { 0.0 } else { margins.right };
        let border_box = matches!(style.box_sizing(), BoxSizing::BorderBox);

        if let Some(content) = forced {
            let content = non_negative(content);
            return WidthResult {
                content_w: content,
                margin_left: ml,
                margin_right: mr,
                padding: pad,
                border,
            };
        }

        let spec = resolve_len(style.width(), cb_width);
        let mut content_w = if let Some(w) = spec {
            if border_box {
                (w - pad_h - border_h).max(0.0)
            } else {
                w.max(0.0)
            }
        } else if let Some((iw, _)) = leaf.filter(|_| !style.width().is_definite()) {
            iw.max(0.0)
        } else if shrink_to_fit {
            let (min_c, max_c) = intrinsic;
            let outer_max = max_c + pad_h + border_h;
            let outer_min = min_c + pad_h + border_h;
            let avail = non_negative(available - ml - mr);
            let outer = outer_max.min(avail).max(outer_min.min(avail));
            (outer - pad_h - border_h).max(0.0)
        } else {
            let avail = available - ml - mr - pad_h - border_h;
            avail.max(0.0)
        };
        let unclamped_w = content_w;
        content_w = clamp_width(style, content_w, pad_h, border_h, cb_width);
        // A max-width clamp on an auto-width block makes the used width
        // definite for auto-margin resolution (CSS 2.1 §10.3.3). An
        // auto-width block-level table is shrink-to-fit and still honors
        // auto horizontal margins (CSS 2.1 §17.5.2).
        let width_definite = spec.is_some()
            || (!shrink_to_fit && (content_w - unclamped_w).abs() > 0.001)
            || (shrink_to_fit && matches!(style.display(), Display::Table));
        if width_definite {
            let outer = content_w + pad_h + border_h;
            let remaining = cb_width - outer - ml - mr;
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
        WidthResult {
            content_w,
            margin_left: ml,
            margin_right: mr,
            padding: pad,
            border,
        }
    }

    /// Resolve a specified content height against a definite containing height.
    pub(crate) fn specified_content_height(
        &self,
        style: &ComputedStyle,
        cb_height: Option<f32>,
    ) -> Option<f32> {
        let value = style.height();
        let h = match value {
            LengthValue::Px(px) => Some(*px),
            LengthValue::Percent(p) => cb_height.map(|cbh| p * cbh / 100.0),
            LengthValue::Calc(c) => cb_height.map(|cbh| c.resolve(cbh)),
            LengthValue::Math(e) => cb_height.map(|cbh| e.resolve(cbh)),
            _ => None,
        }?;
        let pad_v = edge_px(&style.padding().top, 0.0) + edge_px(&style.padding().bottom, 0.0);
        let border_v = used_border(style).vertical();
        let content = match style.box_sizing() {
            BoxSizing::BorderBox => (h - pad_v - border_v).max(0.0),
            BoxSizing::ContentBox => h,
        };
        let _ = pad_v;
        Some(content.max(0.0))
    }

    /// Clamp a content height using min-height/max-height.
    pub(crate) fn clamp_height(
        &self,
        style: &ComputedStyle,
        content: f32,
        cb_height: Option<f32>,
    ) -> f32 {
        let pad_v = edge_px(&style.padding().top, 0.0) + edge_px(&style.padding().bottom, 0.0);
        let border_v = used_border(style).vertical();
        let adjust = |v: f32| -> f32 {
            match style.box_sizing() {
                BoxSizing::BorderBox => (v - pad_v - border_v).max(0.0),
                BoxSizing::ContentBox => v.max(0.0),
            }
        };
        let resolve = |value: &LengthValue| -> Option<f32> {
            match value {
                LengthValue::Px(px) => Some(*px),
                LengthValue::Percent(p) => cb_height.map(|cbh| p * cbh / 100.0),
                LengthValue::Calc(c) => cb_height.map(|cbh| c.resolve(cbh)),
                LengthValue::Math(e) => cb_height.map(|cbh| e.resolve(cbh)),
                _ => None,
            }
        };
        let h0 = non_negative(content);
        let mut h = h0;
        if let Some(min) = resolve(&style.box_model.min_height) {
            h = h.max(adjust(min));
        }
        if let Some(max) = resolve(&style.box_model.max_height) {
            h = h.min(adjust(max).max(0.0));
        }
        h.max(0.0)
    }

    /// Intrinsic (min-content, max-content) content widths.
    pub(crate) fn intrinsic_width(&mut self, id: BoxId) -> (f32, f32) {
        self.intrinsic_width_depth(id, 0)
    }

    pub(crate) fn intrinsic_width_depth(&mut self, id: BoxId, depth: u32) -> (f32, f32) {
        if depth > 128 {
            return (0.0, 0.0);
        }
        if let Some(cached) = self.boxes[id as usize].intrinsic {
            return cached;
        }
        let kind = self.boxes[id as usize].kind;
        let style = Arc::clone(&self.boxes[id as usize].style);
        let display = self.boxes[id as usize].display;
        let text_opt = self.boxes[id as usize].text.clone();
        let ratio = style
            .box_model
            .aspect_ratio
            .filter(|r| r.is_finite() && *r > 0.0);

        if matches!(display, Display::Table | Display::InlineTable)
            && kind != BoxKind::Text
            && !self.is_leaf(id)
        {
            let r = crate::table::table_intrinsic_width(self, id, depth);
            if let Some(b) = self.boxes.get_mut(id as usize) {
                b.intrinsic = Some(r);
            }
            return r;
        }

        let result = if kind == BoxKind::Text {
            let t = text_opt.unwrap_or_default();
            self.text_intrinsic(&t, &style)
        } else if self.is_leaf(id) {
            let pad_h = edges_px(style.padding(), 0.0).horizontal();
            let border_h = used_border(&style).horizontal();
            let height_spec = self.specified_content_height(&style, None);
            if let LengthValue::Px(px) = style.width() {
                let c = match style.box_sizing() {
                    BoxSizing::BorderBox => (px - pad_h - border_h).max(0.0),
                    BoxSizing::ContentBox => px.max(0.0),
                };
                (c, c)
            } else if let (Some(r), Some(h)) = (ratio, height_spec) {
                let w = (h * r).max(0.0);
                (w, w)
            } else {
                let (iw, ih) = self.leaf_content_size(id).unwrap_or((0.0, 0.0));
                let node = self.boxes[id as usize].node;
                let is_img = self
                    .dom
                    .tag_name(node)
                    .is_some_and(|tag| is_image_tag(tag) || is_media_tag(tag));
                if is_img && iw > 0.0 && ih > 0.0 {
                    if let Some(h) = height_spec {
                        let w = (h * iw / ih).max(0.0);
                        (w, w)
                    } else {
                        (iw.max(0.0), iw.max(0.0))
                    }
                } else {
                    (iw.max(0.0), iw.max(0.0))
                }
            }
        } else {
            // Specified fixed width overrides shrink-to-fit.
            let w_spec = match style.width() {
                LengthValue::Px(px) => Some(*px),
                _ => None,
            };
            let ratio_w = if !style.width().is_definite() {
                ratio
                    .zip(self.specified_content_height(&style, None))
                    .and_then(|(r, h)| (h > 0.0).then_some(h * r))
            } else {
                None
            };
            if let Some(px) = w_spec {
                let pad_h = edges_px(style.padding(), 0.0).horizontal();
                let border_h = used_border(&style).horizontal();
                let c = match style.box_sizing() {
                    BoxSizing::BorderBox => (px - pad_h - border_h).max(0.0),
                    BoxSizing::ContentBox => px.max(0.0),
                };
                (c, c.max(0.0))
            } else if let Some(w) = ratio_w {
                (w.max(0.0), w.max(0.0))
            } else {
                let children = self.children(id);
                let is_flex_row = matches!(display, Display::Flex | Display::InlineFlex)
                    && matches!(
                        style.flex.direction,
                        browser_css::FlexDirection::Row | browser_css::FlexDirection::RowReverse
                    );
                let is_flex_col =
                    matches!(display, Display::Flex | Display::InlineFlex) && !is_flex_row;
                let is_grid = matches!(display, Display::Grid | Display::InlineGrid);
                let is_table_part = matches!(
                    display,
                    Display::TableRow
                        | Display::TableRowGroup
                        | Display::TableHeaderGroup
                        | Display::TableFooterGroup
                );
                let mut max_total = 0.0f32;
                let mut min_total = 0.0f32;
                let mut inline_max = 0.0f32;
                let mut inline_min = 0.0f32;
                let mut has_inline = false;
                let mut row_max = 0.0f32;
                let mut row_min = 0.0f32;
                let mut row_count = 0usize;
                for c in children {
                    let c_style = Arc::clone(&self.boxes[c as usize].style);
                    if is_out_of_flow(&c_style) {
                        continue;
                    }
                    let is_br = self.boxes[c as usize]
                        .tag
                        .as_deref()
                        .is_some_and(|t| t.eq_ignore_ascii_case("br"));
                    let (cmax, cmin) = self.child_intrinsic(c, depth + 1);
                    let is_text = self.boxes[c as usize].kind == BoxKind::Text;
                    let (extra_h, extra_v) = if is_text {
                        (0.0, 0.0)
                    } else {
                        let ph = edges_px(c_style.padding(), 0.0).horizontal();
                        let mh = edges_px(c_style.margin(), 0.0).horizontal();
                        let bh = used_border(&c_style).horizontal();
                        let pv = edges_px(c_style.padding(), 0.0).vertical();
                        let mv = edges_px(c_style.margin(), 0.0).vertical();
                        let bv = used_border(&c_style).vertical();
                        (ph + mh + bh, pv + mv + bv)
                    };
                    let _ = extra_v;
                    let outer_max = cmax + extra_h;
                    let outer_min = cmin + extra_h;
                    if is_flex_row || is_grid || is_table_part {
                        row_max += outer_max;
                        row_min = row_min.max(outer_min);
                        row_count += 1;
                    } else if is_flex_col {
                        max_total = max_total.max(outer_max);
                        min_total = min_total.max(outer_min);
                    } else {
                        let block = is_block_level_display(self.boxes[c as usize].display)
                            && !self.boxes[c as usize].is_text();
                        if block {
                            if has_inline {
                                max_total = max_total.max(inline_max);
                                min_total = min_total.max(inline_min);
                                inline_max = 0.0;
                                inline_min = 0.0;
                                has_inline = false;
                            }
                            max_total = max_total.max(outer_max);
                            min_total = min_total.max(outer_min);
                        } else if is_br {
                            // A forced line break ends the current max-content
                            // line; the next inline content starts a new line.
                            if has_inline {
                                max_total = max_total.max(inline_max);
                                min_total = min_total.max(inline_min);
                                inline_max = 0.0;
                                inline_min = 0.0;
                                has_inline = false;
                            }
                        } else {
                            has_inline = true;
                            inline_max += outer_max;
                            inline_min = inline_min.max(outer_min);
                        }
                    }
                }
                if is_flex_row || is_grid || is_table_part {
                    max_total = row_max;
                    min_total = row_min;
                    if is_flex_row || is_grid {
                        let gap = resolve_len(&style.flex.column_gap, 0.0)
                            .unwrap_or(0.0)
                            .max(0.0);
                        let gaps = gap * row_count.saturating_sub(1) as f32;
                        max_total += gaps;
                        min_total += gaps;
                    }
                }
                if has_inline {
                    max_total = max_total.max(inline_max);
                    min_total = min_total.max(inline_min);
                }
                (min_total.max(0.0), max_total.max(0.0))
            }
        };
        if let Some(b) = self.boxes.get_mut(id as usize) {
            b.intrinsic = Some(result);
        }
        result
    }

    fn child_intrinsic(&mut self, id: BoxId, depth: u32) -> (f32, f32) {
        let (min_c, max_c) = self.intrinsic_width_depth(id, depth);
        // Replaced elements ignore percent width for intrinsic sizing.
        (max_c, min_c)
    }

    fn text_intrinsic(&mut self, text: &str, style: &ComputedStyle) -> (f32, f32) {
        let ws = style.white_space();
        let transformed = crate::util::apply_text_transform(text, style.inherited.text_transform);
        let preserve_spaces = matches!(
            ws,
            WhiteSpace::Pre | WhiteSpace::PreWrap | WhiteSpace::BreakSpaces
        );
        let preserve_breaks = matches!(
            ws,
            WhiteSpace::Pre | WhiteSpace::PreWrap | WhiteSpace::PreLine | WhiteSpace::BreakSpaces
        );
        let mut max_w = 0.0f32;
        let mut min_w = 0.0f32;
        if preserve_breaks {
            for raw_line in transformed.split('\n') {
                let line: Cow<'_, str> = if preserve_spaces {
                    Cow::Borrowed(raw_line)
                } else {
                    collapse_ws(raw_line)
                };
                if !line.is_empty() {
                    self.text_intrinsic_line(&line, style, &mut max_w, &mut min_w);
                }
            }
        } else {
            let line: Cow<'_, str> = if preserve_spaces {
                Cow::Borrowed(transformed.as_ref())
            } else {
                collapse_ws(transformed.as_ref())
            };
            if !line.is_empty() {
                self.text_intrinsic_line(&line, style, &mut max_w, &mut min_w);
            }
        }
        (min_w.min(max_w).max(0.0), max_w.max(0.0))
    }

    fn text_intrinsic_line(
        &mut self,
        line: &str,
        style: &ComputedStyle,
        max_w: &mut f32,
        min_w: &mut f32,
    ) {
        let w = self.measure_width(line, style);
        *max_w = max_w.max(w);
        // Min content width: widest unbreakable token.
        let mut token_start: Option<usize> = None;
        for (idx, ch) in line.char_indices() {
            if ch == ' ' || ch == '\t' {
                if let Some(s) = token_start.take() {
                    let tw = self.measure_width(&line[s..idx], style);
                    *min_w = min_w.max(tw);
                }
            } else if is_cjk(ch) {
                if let Some(s) = token_start.take() {
                    let tw = self.measure_width(&line[s..idx], style);
                    *min_w = min_w.max(tw);
                }
                let mut buf = [0u8; 4];
                let cw = self.measure_width(ch.encode_utf8(&mut buf), style);
                *min_w = min_w.max(cw);
            } else if token_start.is_none() {
                token_start = Some(idx);
            }
        }
        if let Some(s) = token_start {
            let tw = self.measure_width(&line[s..], style);
            *min_w = min_w.max(tw);
        }
    }

    pub(crate) fn intrinsic_width_depth_pub(&mut self, id: BoxId, depth: u32) -> (f32, f32) {
        self.intrinsic_width_depth(id, depth)
    }

    /// Translate a box and all its descendants and fragments.
    pub(crate) fn translate_subtree(&mut self, id: BoxId, dx: f32, dy: f32) {
        if !dx.is_finite() || !dy.is_finite() || (dx == 0.0 && dy == 0.0) {
            return;
        }
        let mut stack = vec![id];
        let mut guard = 0usize;
        while let Some(cur) = stack.pop() {
            guard += 1;
            if guard > MAX_BOXES {
                break;
            }
            let Some(idx) = self.boxes.get(cur as usize).map(|_| cur as usize) else {
                continue;
            };
            let (children, frag_indices) = {
                let b = &mut self.boxes[idx];
                b.rect.x += dx;
                b.rect.y += dy;
                if let Some(m) = &mut b.marker {
                    m.rect.x += dx;
                    m.rect.y += dy;
                    m.baseline += dy;
                }
                for f in &mut b.inline_fragments {
                    f.x += dx;
                    f.y += dy;
                }
                (
                    std::mem::take(&mut b.children),
                    std::mem::take(&mut b.frag_indices),
                )
            };
            for &fi in &frag_indices {
                if let Some(f) = self.fragments.get_mut(fi) {
                    f.rect.x += dx;
                    f.rect.y += dy;
                    f.baseline += dy;
                }
            }
            stack.extend(children.iter().copied());
            if let Some(b) = self.boxes.get_mut(idx) {
                b.children = children;
                b.frag_indices = frag_indices;
            }
        }
    }

    /// Finalize the layout result.
    pub(crate) fn finish(
        mut self,
        root: BoxId,
        viewport: Size,
        logical: Size,
        zoom: f32,
    ) -> LayoutTree {
        // Mark ancestors of absolute/fixed boxes so hit testing can safely
        // prune overflow-clip subtrees that contain no escaping descendants.
        let box_count = self.boxes.len();
        for i in 0..box_count {
            if matches!(
                self.boxes[i].style.position(),
                Position::Absolute | Position::Fixed
            ) {
                let mut cur = self.boxes[i].parent;
                let mut guard = 0usize;
                while let Some(pid) = cur {
                    guard += 1;
                    if guard > 2048 {
                        break;
                    }
                    let Some(pb) = self.boxes.get_mut(pid as usize) else {
                        break;
                    };
                    if pb.has_escaping_descendant {
                        break;
                    }
                    pb.has_escaping_descendant = true;
                    cur = pb.parent;
                }
            }
        }
        // Build O(1) NodeId -> box lookup index.
        let dense_cap = box_count.saturating_mul(8).max(4096);
        let mut max_node_idx = 0usize;
        for b in &self.boxes {
            if b.laid_out && (b.node.0 as usize) < dense_cap {
                max_node_idx = max_node_idx.max(b.node.0 as usize + 1);
            }
        }
        let mut node_to_primary_box = vec![u32::MAX; max_node_idx];
        let mut node_extra_boxes: FxHashMap<NodeId, Vec<BoxId>> = FxHashMap::default();
        for (idx, b) in self.boxes.iter().enumerate() {
            if !b.laid_out {
                continue;
            }
            let bid = idx as BoxId;
            let ni = b.node.0 as usize;
            if let Some(slot) = node_to_primary_box.get_mut(ni) {
                if *slot == u32::MAX {
                    *slot = bid;
                } else {
                    let prev_kind = self.boxes[*slot as usize].kind;
                    if b.kind == BoxKind::Element && prev_kind != BoxKind::Element {
                        let old = std::mem::replace(slot, bid);
                        node_extra_boxes.entry(b.node).or_default().push(old);
                    } else {
                        node_extra_boxes.entry(b.node).or_default().push(bid);
                    }
                }
            } else {
                node_extra_boxes.entry(b.node).or_default().push(bid);
            }
        }
        let has_overlay = self.boxes.iter().any(|b| {
            b.laid_out && (b.sticky.is_some() || matches!(b.style.position(), Position::Fixed))
        });
        let has_transforms = self
            .boxes
            .iter()
            .any(|b| b.laid_out && b.style.has_transform());
        let (max_x, max_y) = scrollable_bounds(&self.boxes, root);
        let scroll_extents = scroll_container_extents(&self.boxes, &self.fragments, root);
        let fragment_count = self.fragments.len();
        let content_size = Size::new(max_x.max(0.0), max_y.max(0.0));
        let has_page_scroll =
            content_size.width > viewport.width || content_size.height > viewport.height;
        let has_frame_boxes = self.boxes.iter().any(|b| {
            b.laid_out
                && b.kind == BoxKind::Element
                && b.tag.as_deref().is_some_and(crate::util::is_frame_tag)
        });
        let has_scroll_snapshot = !scroll_extents.is_empty() || has_page_scroll || has_frame_boxes;
        let mut tree = LayoutTree {
            boxes: self.boxes,
            fragments: self.fragments,
            root,
            viewport,
            logical_viewport: logical,
            zoom,
            content_size,
            capped: self.capped,
            has_overlay,
            has_transforms,
            has_scroll_snapshot,
            layout_epoch: NEXT_LAYOUT_EPOCH.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            scroll_revision: 0,
            scroll_offsets: FxHashMap::default(),
            scroll_extents,
            box_scroll_shifts: vec![Point::ZERO; box_count],
            fragment_scroll_shifts: vec![Point::ZERO; fragment_count],
            node_to_primary_box,
            node_extra_boxes,
            selection_model: std::sync::OnceLock::new(),
            text_hit_index: std::cell::RefCell::new(None),
        };
        tree.recompute_scroll_shifts();
        tree
    }
}

/// Monotonic identity allocator for layout passes (cache invalidation key).
pub(crate) static NEXT_LAYOUT_EPOCH: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(1);

/// Compute the root scrollable overflow bounds while respecting overflow
/// clips. Descendants of an overflow hidden/clip/auto/scroll box are clipped
/// to its padding box (so the box contributes its own size rather than
/// unbounded content); absolutely positioned boxes whose containing block
/// lies outside a clip escape it, matching paint/hit-test behavior. Fixed
/// boxes are excluded because they do not contribute to root scrolling.
fn scrollable_bounds(boxes: &[LayoutBox], root: BoxId) -> (f32, f32) {
    fn visit(
        boxes: &[LayoutBox],
        id: BoxId,
        clips: &mut Vec<(BoxId, Rect)>,
        max_x: &mut f32,
        max_y: &mut f32,
        depth: u32,
    ) {
        if depth > 2048 {
            return;
        }
        let Some(b) = boxes.get(id as usize) else {
            return;
        };
        if !b.laid_out || matches!(b.style.position(), Position::Fixed) {
            return;
        }
        let mut popped: Vec<(BoxId, Rect)> = Vec::new();
        if matches!(b.style.position(), Position::Absolute) {
            while let Some(&(owner, rect)) = clips.last() {
                if box_escapes_clip(boxes, owner, id) {
                    clips.pop();
                    popped.push((owner, rect));
                } else {
                    break;
                }
            }
        }
        let active_clip = clips.iter().fold(None::<Rect>, |acc, (_, rect)| {
            Some(match acc {
                Some(prev) => prev.intersect(*rect).unwrap_or(Rect::ZERO),
                None => *rect,
            })
        });
        if (b.rect.width > 0.0 || b.rect.height > 0.0)
            && b.rect.x.is_finite()
            && b.rect.y.is_finite()
        {
            let mr = if b.margin.right.is_finite() && b.margin.right > 0.0 {
                b.margin.right
            } else {
                0.0
            };
            let mb = if b.margin.bottom.is_finite() && b.margin.bottom > 0.0 {
                b.margin.bottom
            } else {
                0.0
            };
            let mut contribute = true;
            let mut right = b.rect.right() + mr;
            let mut bottom = b.rect.bottom() + mb;
            if let Some(clip) = active_clip {
                let rect = Rect::new(
                    b.rect.x,
                    b.rect.y,
                    b.rect.width.max(0.0),
                    b.rect.height.max(0.0),
                );
                if rect.intersect(clip).is_none() {
                    contribute = false;
                }
                right = right.min(clip.right());
                bottom = bottom.min(clip.bottom());
            }
            if contribute {
                *max_x = max_x.max(right);
                *max_y = max_y.max(bottom);
            }
        }
        if b.clips {
            clips.push((id, b.padding_rect()));
        }
        for &child in &b.children {
            visit(boxes, child, clips, max_x, max_y, depth + 1);
        }
        if b.clips {
            clips.pop();
        }
        for frame in popped.into_iter().rev() {
            clips.push(frame);
        }
    }

    let mut max_x = 0.0f32;
    let mut max_y = 0.0f32;
    let mut clips: Vec<(BoxId, Rect)> = Vec::new();
    visit(boxes, root, &mut clips, &mut max_x, &mut max_y, 0);
    (max_x, max_y)
}

#[derive(Clone, Copy)]
struct ScrollClipEntry {
    owner: BoxId,
    rect: Rect,
    container: Option<BoxId>,
}

struct ScrollContainerState {
    pad: Rect,
    max_right: f32,
    max_bottom: f32,
    scroll_x: bool,
    scroll_y: bool,
}

/// Compute the per-container scrollable overflow extents (maximum scroll
/// offset on each axis) for every `overflow: auto/scroll` box.
///
/// Descendants are clamped by any nested overflow clips (matching
/// [`scrollable_bounds`]); boxes whose containing block escapes a clip do not
/// contribute to that container, and fixed-positioned subtrees contribute only
/// to scroll containers inside themselves.
fn scroll_container_extents(
    boxes: &[LayoutBox],
    fragments: &[TextFragment],
    root: BoxId,
) -> FxHashMap<NodeId, Point> {
    fn contribute(
        state: &mut ScrollContainerState,
        rect: Rect,
        margin_right: f32,
        margin_bottom: f32,
        inner_clip: Option<Rect>,
    ) {
        let mut right = rect.right() + margin_right;
        let mut bottom = rect.bottom() + margin_bottom;
        if let Some(clip) = inner_clip {
            let rect = Rect::new(rect.x, rect.y, rect.width.max(0.0), rect.height.max(0.0));
            if rect.intersect(clip).is_none() {
                return;
            }
            right = right.min(clip.right());
            bottom = bottom.min(clip.bottom());
        }
        if right.is_finite() && right > state.max_right {
            state.max_right = right;
        }
        if bottom.is_finite() && bottom > state.max_bottom {
            state.max_bottom = bottom;
        }
    }

    fn box_bounds(b: &LayoutBox, fragments: &[TextFragment]) -> Option<Rect> {
        if b.kind == BoxKind::Text && !b.frag_indices.is_empty() {
            let mut union: Option<Rect> = None;
            for &fi in &b.frag_indices {
                let Some(fragment) = fragments.get(fi) else {
                    continue;
                };
                union = Some(match union {
                    Some(prev) => prev.union(fragment.rect),
                    None => fragment.rect,
                });
            }
            if union.is_some() {
                return union;
            }
        }
        if !b.inline_fragments.is_empty() {
            let mut union: Option<Rect> = None;
            for fragment in &b.inline_fragments {
                union = Some(match union {
                    Some(prev) => prev.union(*fragment),
                    None => *fragment,
                });
            }
            if union.is_some() {
                return union;
            }
        }
        if b.rect.width > 0.0 || b.rect.height > 0.0 {
            Some(b.rect)
        } else {
            None
        }
    }

    enum Step {
        Enter {
            id: BoxId,
            depth: u32,
        },
        Exit {
            pushed_clip: bool,
            popped: Vec<ScrollClipEntry>,
            saved_clips: Vec<ScrollClipEntry>,
            is_fixed: bool,
        },
    }

    let mut states: FxHashMap<BoxId, ScrollContainerState> = FxHashMap::default();
    let mut clips: Vec<ScrollClipEntry> = Vec::new();
    let mut steps: Vec<Step> = vec![Step::Enter { id: root, depth: 0 }];
    let mut visited = 0usize;
    let max_steps = boxes.len().saturating_mul(4).saturating_add(64);
    while let Some(step) = steps.pop() {
        visited += 1;
        if visited > max_steps {
            break;
        }
        match step {
            Step::Exit {
                pushed_clip,
                popped,
                saved_clips,
                is_fixed,
            } => {
                if pushed_clip {
                    clips.pop();
                }
                for entry in popped.into_iter().rev() {
                    clips.push(entry);
                }
                if is_fixed {
                    clips = saved_clips;
                }
            }
            Step::Enter { id, depth } => {
                if depth > 2048 {
                    continue;
                }
                let Some(b) = boxes.get(id as usize) else {
                    continue;
                };
                if !b.laid_out {
                    continue;
                }
                let is_fixed = matches!(b.style.position(), Position::Fixed);
                let saved_clips = if is_fixed {
                    std::mem::take(&mut clips)
                } else {
                    Vec::new()
                };
                let mut popped: Vec<ScrollClipEntry> = Vec::new();
                if !is_fixed {
                    if matches!(b.style.position(), Position::Absolute) {
                        while let Some(top) = clips.last().copied() {
                            if box_escapes_clip(boxes, top.owner, id) {
                                if let Some(entry) = clips.pop() {
                                    popped.push(entry);
                                }
                            } else {
                                break;
                            }
                        }
                    }
                    if let Some(bounds) = box_bounds(b, fragments)
                        && bounds.x.is_finite()
                        && bounds.y.is_finite()
                    {
                        let margin_right = if b.margin.right.is_finite() && b.margin.right > 0.0 {
                            b.margin.right
                        } else {
                            0.0
                        };
                        let margin_bottom = if b.margin.bottom.is_finite() && b.margin.bottom > 0.0
                        {
                            b.margin.bottom
                        } else {
                            0.0
                        };
                        let mut inner_clip: Option<Rect> = None;
                        for entry in clips.iter().rev() {
                            if let Some(container) = entry.container
                                && let Some(state) = states.get_mut(&container)
                            {
                                contribute(state, bounds, margin_right, margin_bottom, inner_clip);
                            }
                            inner_clip = Some(match inner_clip {
                                Some(prev) => prev.intersect(entry.rect).unwrap_or(Rect::ZERO),
                                None => entry.rect,
                            });
                        }
                    }
                }
                let mut pushed_clip = false;
                let (scroll_x, scroll_y) = b.scroll_axes();
                if b.is_scroll_container() {
                    let pad = b.padding_rect();
                    states.entry(id).or_insert_with(|| ScrollContainerState {
                        pad,
                        max_right: if pad.right().is_finite() {
                            pad.right()
                        } else {
                            0.0
                        },
                        max_bottom: if pad.bottom().is_finite() {
                            pad.bottom()
                        } else {
                            0.0
                        },
                        scroll_x,
                        scroll_y,
                    });
                    if b.clips {
                        clips.push(ScrollClipEntry {
                            owner: id,
                            rect: pad,
                            container: Some(id),
                        });
                        pushed_clip = true;
                    }
                } else if b.clips {
                    clips.push(ScrollClipEntry {
                        owner: id,
                        rect: b.padding_rect(),
                        container: None,
                    });
                    pushed_clip = true;
                }
                steps.push(Step::Exit {
                    pushed_clip,
                    popped,
                    saved_clips,
                    is_fixed,
                });
                for &child in b.children.iter().rev() {
                    steps.push(Step::Enter {
                        id: child,
                        depth: depth + 1,
                    });
                }
            }
        }
    }
    let mut out: FxHashMap<NodeId, Point> = FxHashMap::default();
    for (box_id, state) in states {
        let Some(b) = boxes.get(box_id as usize) else {
            continue;
        };
        let pad_right = if state.pad.right().is_finite() {
            state.pad.right()
        } else {
            0.0
        };
        let pad_bottom = if state.pad.bottom().is_finite() {
            state.pad.bottom()
        } else {
            0.0
        };
        let max_x = if state.scroll_x {
            (state.max_right - pad_right).max(0.0)
        } else {
            0.0
        };
        let max_y = if state.scroll_y {
            (state.max_bottom - pad_bottom).max(0.0)
        } else {
            0.0
        };
        let max_x = if max_x.is_finite() { max_x } else { 0.0 };
        let max_y = if max_y.is_finite() { max_y } else { 0.0 };
        let entry = out.entry(b.node).or_insert(Point::ZERO);
        entry.x = entry.x.max(max_x);
        entry.y = entry.y.max(max_y);
    }
    out
}

/// Clamp content width using computed min/max-width.
pub(crate) fn clamp_width(
    style: &ComputedStyle,
    content: f32,
    pad_h: f32,
    border_h: f32,
    cb_width: f32,
) -> f32 {
    let adjust = |v: f32| -> f32 {
        match style.box_sizing() {
            BoxSizing::BorderBox => (v - pad_h - border_h).max(0.0),
            BoxSizing::ContentBox => v.max(0.0),
        }
    };
    let mut w = non_negative(content);
    if let Some(min) = resolve_len(&style.box_model.min_width, cb_width) {
        w = w.max(adjust(min));
    }
    if let Some(max) = resolve_len(&style.box_model.max_width, cb_width) {
        w = w.min(adjust(max).max(0.0));
    }
    w.max(0.0)
}

/// Collapse runs of ASCII whitespace into single spaces without allocating
/// when the input is already collapsed.
fn collapse_ws(line: &str) -> Cow<'_, str> {
    let is_ws = |ch: char| matches!(ch, ' ' | '\t' | '\r' | '\n');
    let mut needs_collapse = false;
    let mut prev_space = false;
    for ch in line.chars() {
        if is_ws(ch) {
            if prev_space || ch != ' ' {
                needs_collapse = true;
                break;
            }
            prev_space = true;
        } else {
            prev_space = false;
        }
    }
    if !needs_collapse {
        return Cow::Borrowed(line);
    }
    let mut out = String::with_capacity(line.len());
    let mut prev_space = false;
    for ch in line.chars() {
        if is_ws(ch) {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    Cow::Owned(out)
}

pub(crate) fn is_cjk(ch: char) -> bool {
    matches!(ch as u32,
        0x2E80..=0x2FFF
        | 0x3000..=0x303F
        | 0x3040..=0x30FF
        | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF
        | 0xAC00..=0xD7AF
        | 0xF900..=0xFAFF
        | 0xFF00..=0xFFEF
        | 0x20000..=0x2FA1F)
}
