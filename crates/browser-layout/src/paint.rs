//! Display list construction in CSS 2.1 stacking order.

use std::sync::Arc;

use browser_common::{
    Affine2D, BorderRadii, Color, CornerRadii, EdgeSizes, ImageId, NodeId, Point, Rect, Size,
};
use browser_css::{
    BackgroundImage, BackgroundPosition, BackgroundRepeat, BackgroundSize, BorderStyle,
    BoxShadow as CssBoxShadow, Display, GradientKind as CssGradientKind,
    GradientSpec as CssGradientSpec, LengthValue, ObjectFit, Overflow, Position, RadialShape,
    RadialSize, Visibility,
};
use browser_dom::DomTree;
use browser_gfx::{
    BorderColors, BorderLineStyle, BorderStyles, DisplayItem, DisplayList, GradientKind,
    GradientSpec, GradientStop as DisplayGradientStop, ImageSampling, MaskLayer, ScrollbarAxis,
    TextStyle, compute_sticky_offset, scrollbar_tracks, viewport_scrollbar_tracks,
};

use crate::boxtree::{BoxId, BoxKind, FormWidget, LayoutBox};
use crate::{FindHighlight, LayoutTree, SelectionHighlight};

pub(crate) fn build_display_list(
    tree: &LayoutTree,
    _dom: &DomTree,
    _styles: &browser_css::StyleTree,
    highlight: Option<&FindHighlight>,
    selection: Option<&SelectionHighlight>,
) -> DisplayList {
    let (canvas_bg_box, canvas_bg_node) = find_canvas_background(tree);
    let mut painter = Painter {
        tree,
        list: DisplayList::with_capacity(tree.boxes.len().saturating_mul(2)),
        clips: Vec::new(),
        selection,
        canvas_bg_node,
    };
    if tree.zoom != 1.0 {
        painter.list.push(DisplayItem::PushTransform {
            matrix: Affine2D::scale(tree.zoom, tree.zoom),
        });
    }
    if let Some(body_id) = canvas_bg_box
        && let Some(body) = tree.boxes.get(body_id as usize)
    {
        let width = tree.viewport.width.max(tree.content_size.width).max(1.0);
        let height = tree.viewport.height.max(tree.content_size.height).max(1.0);
        let canvas_rect = Rect::new(0.0, 0.0, width, height);
        let bg = body.style.background_color();
        if bg.a > 0 {
            painter.list.push(DisplayItem::FillRect {
                rect: canvas_rect,
                color: bg,
                border_radius: BorderRadii::ZERO,
            });
        }
        paint_background_layers(&mut painter.list, body, canvas_rect, BorderRadii::ZERO);
    }
    if tree.boxes.get(tree.root as usize).is_some() {
        // Paint the root's children through the root's stacking order.
        painter.paint_box(tree.root, 0);
    }
    if let Some(hl) = highlight {
        for (i, m) in hl.matches.iter().enumerate() {
            let color = if hl.current == Some(i) {
                Color::rgba(255, 140, 0, 150)
            } else {
                Color::rgba(255, 235, 0, 120)
            };
            let chain = tree.scroll_chain_for_node(m.node);
            for (rect, offset) in &chain {
                painter.list.push(DisplayItem::PushClip {
                    rect: *rect,
                    border_radius: BorderRadii::ZERO,
                });
                if offset.x != 0.0 || offset.y != 0.0 {
                    painter.list.push(DisplayItem::PushTransform {
                        matrix: Affine2D::translate(-offset.x, -offset.y),
                    });
                }
            }
            for r in &m.rects {
                painter.list.push(DisplayItem::FillRect {
                    rect: *r,
                    color,
                    border_radius: BorderRadii::ZERO,
                });
            }
            for (_, offset) in chain.iter().rev() {
                if offset.x != 0.0 || offset.y != 0.0 {
                    painter.list.push(DisplayItem::PopTransform);
                }
                painter.list.push(DisplayItem::PopClip);
            }
        }
    }
    // Viewport-anchored page scrollbars (root document and child frames).
    let viewport = tree.viewport;
    let max_x = (tree.content_size.width - viewport.width).max(0.0);
    let max_y = (tree.content_size.height - viewport.height).max(0.0);
    let vertical = max_y > 0.0;
    let horizontal = max_x > 0.0;
    let (vertical_track, horizontal_track) =
        viewport_scrollbar_tracks(viewport, vertical, horizontal);
    if let Some(track) = vertical_track {
        painter.list.push(DisplayItem::ViewportScrollbar {
            axis: ScrollbarAxis::Vertical,
            track,
            port: viewport.height,
            max_scroll: max_y,
        });
    }
    if let Some(track) = horizontal_track {
        painter.list.push(DisplayItem::ViewportScrollbar {
            axis: ScrollbarAxis::Horizontal,
            track,
            port: viewport.width,
            max_scroll: max_x,
        });
    }
    if tree.zoom != 1.0 {
        painter.list.push(DisplayItem::PopTransform);
    }
    painter.list
}

pub(crate) fn build_selection_overlay_display_list(
    tree: &LayoutTree,
    selection: &SelectionHighlight,
) -> DisplayList {
    let mut list = DisplayList::with_capacity(selection.ranges.len().saturating_mul(2) + 4);
    if tree.zoom != 1.0 {
        list.push(DisplayItem::PushTransform {
            matrix: Affine2D::scale(tree.zoom, tree.zoom),
        });
    }
    let color = Color::rgba(51, 132, 255, 110);
    for range in &selection.ranges {
        let Some(f) = tree.fragments.get(range.fragment) else {
            continue;
        };
        if !f.visible {
            continue;
        }
        let Some(rect) = crate::inspect::fragment_range_rect(f, range.start, range.end) else {
            continue;
        };
        let shift = tree
            .fragment_scroll_shifts
            .get(range.fragment)
            .copied()
            .unwrap_or(Point::ZERO);
        let shifted = Rect::new(rect.x - shift.x, rect.y - shift.y, rect.width, rect.height);
        list.push(DisplayItem::FillRect {
            rect: shifted,
            color,
            border_radius: BorderRadii::ZERO,
        });
    }
    if tree.zoom != 1.0 {
        list.push(DisplayItem::PopTransform);
    }
    list
}

#[derive(Clone, Copy)]
struct ClipFrame {
    owner: BoxId,
    rect: Rect,
    /// Inner scroll offset translated into `list` for this clip, if any.
    scroll: Option<Point>,
}

struct Painter<'a> {
    tree: &'a LayoutTree,
    list: DisplayList,
    /// Overflow clip frames currently emitted into `list`.
    clips: Vec<ClipFrame>,
    selection: Option<&'a SelectionHighlight>,
    /// Body box whose background was propagated to the canvas.
    canvas_bg_node: Option<NodeId>,
}

impl<'a> Painter<'a> {
    fn paint_box(&mut self, id: BoxId, depth: u32) {
        if depth > 1024 {
            return;
        }
        let Some(b) = self.tree.boxes.get(id as usize) else {
            return;
        };
        if !b.laid_out {
            return;
        }
        let style = &b.style;
        let position = style.position();
        // Positioned boxes whose containing block lies outside an active
        // overflow clip escape that clip; pop the inapplicable suffix of the
        // clip stack and restore it after painting this subtree. Any escaped
        // inner-scroll translations are compensated so the positioned box
        // keeps its layout coordinates.
        let mut popped_clips: Vec<ClipFrame> = Vec::new();
        if matches!(position, Position::Absolute | Position::Fixed) {
            while let Some(top) = self.clips.last().copied() {
                if !self.tree.box_escapes_clip(top.owner, id) {
                    break;
                }
                self.clips.pop();
                if let Some(offset) = top.scroll {
                    self.list.push(DisplayItem::PushTransform {
                        matrix: Affine2D::translate(offset.x, offset.y),
                    });
                }
                self.list.push(DisplayItem::PopClip);
                popped_clips.push(top);
            }
        }
        let sticky_marker = position == Position::Sticky && b.sticky.is_some();
        let fixed_marker = position == Position::Fixed;
        if sticky_marker {
            self.push_sticky_scope(id, b);
        } else if fixed_marker {
            self.list.push(DisplayItem::PushFixed);
        }
        let transform = crate::util::transform_matrix(style, b.rect);
        if let Some(matrix) = transform {
            self.list.push(DisplayItem::PushTransform { matrix });
        }
        let opacity = if style.opacity().is_finite() {
            style.opacity().clamp(0.0, 1.0)
        } else {
            1.0
        };
        let visible = matches!(style.visibility(), Visibility::Visible);
        let opacity_group = opacity < 1.0;
        if opacity_group {
            self.list.push(DisplayItem::PushOpacity { alpha: opacity });
        }
        let mask_layers = box_mask_layers(b);
        let mask_group = !mask_layers.is_empty();
        if mask_group {
            self.list.push(DisplayItem::PushMask {
                rect: b.rect,
                layers: mask_layers,
            });
        }

        if visible {
            self.paint_own(b);
        }

        let clips = b.clips;
        if clips {
            self.push_box_clip(id, b);
        }

        // Categorize children by paint phase; fast-path 0/1 child and
        // uniform non-positioned runs to avoid 5 Vec allocations per box.
        if !b.children.is_empty() {
            let parent_flex_grid = matches!(
                b.display,
                Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid
            );
            let is_stacking_child = |cb: &LayoutBox| -> bool {
                let pos = cb.style.position();
                let z = cb.style.z_index();
                let op = cb.style.opacity();
                let is_positioned = !matches!(pos, Position::Static);
                let z_applies = z.is_some() && (is_positioned || parent_flex_grid);
                is_positioned
                    || z_applies
                    || cb.style.has_transform()
                    || (op.is_finite() && op < 1.0)
            };
            let is_inline_child = |cb: &LayoutBox| -> bool {
                matches!(
                    cb.display,
                    Display::Inline
                        | Display::InlineBlock
                        | Display::InlineFlex
                        | Display::InlineGrid
                        | Display::InlineTable
                ) || cb.is_text()
            };
            let is_float_child = |cb: &LayoutBox| -> bool {
                matches!(
                    cb.style.float(),
                    browser_css::Float::Left | browser_css::Float::Right
                )
            };
            if b.children.len() == 1 {
                let c = b.children[0];
                if self
                    .tree
                    .boxes
                    .get(c as usize)
                    .is_some_and(|cb| cb.laid_out)
                {
                    self.paint_box(c, depth + 1);
                }
            } else {
                let mut all_block = true;
                let mut all_inline = true;
                for &c in &b.children {
                    let Some(cb) = self.tree.boxes.get(c as usize) else {
                        continue;
                    };
                    if !cb.laid_out {
                        continue;
                    }
                    if is_stacking_child(cb) || is_float_child(cb) {
                        all_block = false;
                        all_inline = false;
                        break;
                    }
                    if is_inline_child(cb) {
                        all_block = false;
                    } else {
                        all_inline = false;
                    }
                }
                if all_block || all_inline {
                    for &c in &b.children {
                        if self
                            .tree
                            .boxes
                            .get(c as usize)
                            .is_some_and(|cb| cb.laid_out)
                        {
                            self.paint_box(c, depth + 1);
                        }
                    }
                } else {
                    let mut neg: Vec<(i32, usize, BoxId)> = Vec::new();
                    let mut blocks: Vec<BoxId> = Vec::new();
                    let mut floats: Vec<BoxId> = Vec::new();
                    let mut inline: Vec<BoxId> = Vec::new();
                    let mut positioned: Vec<(i32, usize, BoxId)> = Vec::new();
                    for (idx, &c) in b.children.iter().enumerate() {
                        let Some(cb) = self.tree.boxes.get(c as usize) else {
                            continue;
                        };
                        if !cb.laid_out {
                            continue;
                        }
                        if is_stacking_child(cb) {
                            let zz = cb.style.z_index().unwrap_or(0);
                            if zz < 0 {
                                neg.push((zz, idx, c));
                            } else {
                                positioned.push((zz, idx, c));
                            }
                        } else if is_float_child(cb) {
                            floats.push(c);
                        } else if is_inline_child(cb) {
                            inline.push(c);
                        } else {
                            blocks.push(c);
                        }
                    }
                    neg.sort_by_key(|(z, i, _)| (*z, *i));
                    positioned.sort_by_key(|(z, i, _)| (*z, *i));

                    for (_, _, c) in neg {
                        self.paint_box(c, depth + 1);
                    }
                    for c in blocks {
                        self.paint_box(c, depth + 1);
                    }
                    for c in floats {
                        self.paint_box(c, depth + 1);
                    }
                    for c in inline {
                        self.paint_box(c, depth + 1);
                    }
                    for (_, _, c) in positioned {
                        self.paint_box(c, depth + 1);
                    }
                }
            }
        }

        if clips {
            self.pop_box_clip(b);
        }
        if visible {
            self.paint_outline(b);
        }
        if mask_group {
            self.list.push(DisplayItem::PopMask);
        }
        if opacity_group {
            self.list.push(DisplayItem::PopOpacity);
        }
        if transform.is_some() {
            self.list.push(DisplayItem::PopTransform);
        }
        if sticky_marker {
            if self.tree.nearest_scrollport(id).is_some() {
                self.list.push(DisplayItem::PopTransform);
            } else {
                self.list.push(DisplayItem::PopSticky);
            }
        } else if fixed_marker {
            self.list.push(DisplayItem::PopFixed);
        }
        for frame in &popped_clips {
            if frame.scroll.is_some() {
                self.list.push(DisplayItem::PopTransform);
            }
        }
        // Restore escaped clips outer-to-inner. Current transforms still
        // include the escaped scroll containers' translations, so adjust each
        // restored clip rect back into the current local coordinate system.
        let mut remaining_shift = Point::ZERO;
        for frame in &popped_clips {
            if let Some(offset) = frame.scroll {
                remaining_shift.x += offset.x;
                remaining_shift.y += offset.y;
            }
        }
        for frame in popped_clips.into_iter().rev() {
            let rect = frame.rect.translate(remaining_shift.x, remaining_shift.y);
            self.list.push(DisplayItem::PushClip {
                rect,
                border_radius: BorderRadii::ZERO,
            });
            self.clips.push(frame);
            if let Some(offset) = frame.scroll {
                remaining_shift.x -= offset.x;
                remaining_shift.y -= offset.y;
            }
        }
    }

    fn push_box_clip(&mut self, id: BoxId, b: &LayoutBox) {
        let pad = b.padding_rect();
        self.list.push(DisplayItem::PushClip {
            rect: pad,
            border_radius: BorderRadii::ZERO,
        });
        let scroll = self.tree.inner_scroll_for_box(b);
        let clip_scroll = if scroll.x != 0.0 || scroll.y != 0.0 {
            self.list.push(DisplayItem::PushTransform {
                matrix: Affine2D::translate(-scroll.x, -scroll.y),
            });
            Some(scroll)
        } else {
            None
        };
        self.clips.push(ClipFrame {
            owner: id,
            rect: pad,
            scroll: clip_scroll,
        });
    }

    fn pop_box_clip(&mut self, b: &LayoutBox) {
        if self
            .clips
            .last()
            .is_some_and(|frame| frame.scroll.is_some())
        {
            self.list.push(DisplayItem::PopTransform);
        }
        // The scrollbar stays inside the padding-box clip but outside the
        // container's own inner-scroll translation.
        self.paint_box_scrollbars(b);
        self.clips.pop();
        self.list.push(DisplayItem::PopClip);
    }

    fn paint_box_scrollbars(&mut self, b: &LayoutBox) {
        if !b.is_scroll_container() || !matches!(b.style.visibility(), Visibility::Visible) {
            return;
        }
        let Some(max) = self.tree.max_inner_scroll(b.node) else {
            return;
        };
        let (scroll_x_axis, scroll_y_axis) = b.scroll_axes();
        let vertical = scroll_y_axis
            && (max.y > 0.0 || matches!(b.style.box_model.overflow_y, Overflow::Scroll));
        let horizontal = scroll_x_axis
            && (max.x > 0.0 || matches!(b.style.box_model.overflow_x, Overflow::Scroll));
        if !vertical && !horizontal {
            return;
        }
        let pad = b.padding_rect();
        let (vertical_track, horizontal_track) = scrollbar_tracks(pad, vertical, horizontal);
        let scroll = self.tree.inner_scroll(b.node);
        if let Some(track) = vertical_track {
            self.list.push(DisplayItem::Scrollbar {
                axis: ScrollbarAxis::Vertical,
                track,
                port: pad.height,
                max_scroll: max.y,
                scroll: scroll.y,
            });
        }
        if let Some(track) = horizontal_track {
            self.list.push(DisplayItem::Scrollbar {
                axis: ScrollbarAxis::Horizontal,
                track,
                port: pad.width,
                max_scroll: max.x,
                scroll: scroll.x,
            });
        }
    }

    fn push_sticky_scope(&mut self, id: BoxId, b: &LayoutBox) {
        let Some(info) = &b.sticky else {
            return;
        };
        let containing_rect = self.tree.sticky_containing_rect(info);
        if let Some((port, offset)) = self.tree.nearest_scrollport(id) {
            let scroll_origin = Point::new(port.x + offset.x, port.y + offset.y);
            let delta = compute_sticky_offset(
                b.rect,
                containing_rect,
                info.insets,
                port.size(),
                scroll_origin,
            );
            self.list.push(DisplayItem::PushTransform {
                matrix: Affine2D::translate(delta.x, delta.y),
            });
        } else {
            self.list.push(DisplayItem::PushSticky {
                normal_rect: b.rect,
                containing_rect,
                insets: info.insets,
                viewport: self.tree.viewport,
            });
        }
    }

    fn paint_own(&mut self, b: &LayoutBox) {
        match b.kind {
            BoxKind::Text => {
                for &fi in &b.frag_indices {
                    let Some(f) = self.tree.fragments.get(fi) else {
                        continue;
                    };
                    if !f.visible {
                        continue;
                    }
                    if let Some(selection) = self.selection {
                        for range in &selection.ranges {
                            if range.fragment != fi {
                                continue;
                            }
                            if let Some(rect) =
                                crate::inspect::fragment_range_rect(f, range.start, range.end)
                            {
                                self.list.push(DisplayItem::FillRect {
                                    rect,
                                    color: Color::rgba(51, 132, 255, 110),
                                    border_radius: BorderRadii::ZERO,
                                });
                            }
                        }
                    }
                    self.list.push(DisplayItem::DrawText {
                        origin: Point::new(f.rect.x, f.baseline),
                        text: Arc::clone(&f.text),
                        style: Arc::clone(&f.style),
                    });
                }
            }
            BoxKind::Anonymous => {
                // Root/anonymous wrappers have no visual box of their own.
            }
            BoxKind::Element | BoxKind::Pseudo(_) => {
                self.paint_box_decoration(b);
                if b.kind == BoxKind::Element
                    && b.tag.as_deref().is_some_and(crate::util::is_frame_tag)
                {
                    self.list.push(DisplayItem::DrawFrame {
                        node: b.node,
                        content_rect: b.content_rect(),
                    });
                }
                if let Some(img) = b.image {
                    let content = b.content_rect();
                    if content.width > 0.0 && content.height > 0.0 {
                        let (dest, clip) = fit_image_rect(b.style.object_fit(), content, img.size);
                        if clip {
                            self.list.push(DisplayItem::PushClip {
                                rect: content,
                                border_radius: BorderRadii::ZERO,
                            });
                        }
                        self.list.push(DisplayItem::DrawImage {
                            dest,
                            image_id: img.id,
                            sampling: ImageSampling::Linear,
                        });
                        if clip {
                            self.list.push(DisplayItem::PopClip);
                        }
                    }
                }
                if let Some(form) = &b.form {
                    self.paint_form_widget(b, form);
                }
                if let Some(marker) = &b.marker {
                    self.list.push(DisplayItem::DrawText {
                        origin: Point::new(marker.rect.x, marker.baseline),
                        text: Arc::clone(&marker.text),
                        style: Arc::clone(&marker.style),
                    });
                }
            }
        }
    }

    fn paint_box_decoration(&mut self, b: &LayoutBox) {
        let style = &b.style;
        let bg = style.background_color();
        let radii = style.border_radius();
        let has_border = b.border.top > 0.0
            || b.border.right > 0.0
            || b.border.bottom > 0.0
            || b.border.left > 0.0;
        let fragments: &[Rect] = if matches!(b.kind, BoxKind::Element | BoxKind::Pseudo(_))
            && !b.inline_fragments.is_empty()
        {
            &b.inline_fragments
        } else {
            std::slice::from_ref(&b.rect)
        };
        let multi = fragments.len() > 1;
        for (fi, rect) in fragments.iter().enumerate() {
            if rect.width <= 0.0 || rect.height <= 0.0 {
                continue;
            }
            let r = if multi { BorderRadii::ZERO } else { radii };
            for shadow in style.box_shadows().iter().rev().filter(|s| !s.inset) {
                push_box_shadow(&mut self.list, *rect, shadow, false, r);
            }
            let skip_canvas_bg = b.kind == BoxKind::Element && self.canvas_bg_node == Some(b.node);
            if bg.a > 0 && !skip_canvas_bg {
                self.list.push(DisplayItem::FillRect {
                    rect: *rect,
                    color: bg,
                    border_radius: r,
                });
            }
            if !skip_canvas_bg {
                paint_background_layers(&mut self.list, b, *rect, r);
            }
            for shadow in style.box_shadows().iter().rev().filter(|s| s.inset) {
                push_box_shadow(&mut self.list, *rect, shadow, true, r);
            }
            if has_border {
                let widths = if multi {
                    let mut w = b.border;
                    if fi > 0 {
                        w.left = 0.0;
                    }
                    if fi + 1 < fragments.len() {
                        w.right = 0.0;
                    }
                    w
                } else {
                    b.border
                };
                let colors = BorderColors {
                    top: style.border_color().top,
                    right: style.border_color().right,
                    bottom: style.border_color().bottom,
                    left: style.border_color().left,
                };
                let bs = style.border_style();
                let styles = BorderStyles {
                    top: map_border_style(bs.top),
                    right: map_border_style(bs.right),
                    bottom: map_border_style(bs.bottom),
                    left: map_border_style(bs.left),
                };
                self.list.push(DisplayItem::StrokeBorder {
                    rect: *rect,
                    widths: EdgeSizesAlias {
                        top: widths.top,
                        right: widths.right,
                        bottom: widths.bottom,
                        left: widths.left,
                    }
                    .into_gfx(),
                    colors,
                    styles,
                    radii: r,
                });
            }
        }
    }

    fn paint_outline(&mut self, b: &LayoutBox) {
        let style = &b.style;
        let outline = style.outline();
        if matches!(outline.style, BorderStyle::None | BorderStyle::Hidden)
            || outline.width <= 0.0
            || outline.color.a == 0
            || !outline.width.is_finite()
            || !outline.offset.is_finite()
        {
            return;
        }
        let fragments: &[Rect] = if matches!(b.kind, BoxKind::Element | BoxKind::Pseudo(_))
            && !b.inline_fragments.is_empty()
        {
            &b.inline_fragments
        } else {
            std::slice::from_ref(&b.rect)
        };
        let multi = fragments.len() > 1;
        let radii = style.border_radius();
        for rect in fragments {
            if rect.width <= 0.0 || rect.height <= 0.0 {
                continue;
            }
            let expand = outline.offset + outline.width;
            let outer = Rect::new(
                rect.x - expand,
                rect.y - expand,
                rect.width + expand * 2.0,
                rect.height + expand * 2.0,
            );
            if !outer.x.is_finite()
                || !outer.y.is_finite()
                || !outer.width.is_finite()
                || !outer.height.is_finite()
                || outer.width <= 0.0
                || outer.height <= 0.0
            {
                continue;
            }
            let r = if multi {
                BorderRadii::ZERO
            } else {
                expand_paint_radii(radii, expand.max(0.0), outer.width, outer.height)
            };
            self.list.push(DisplayItem::StrokeBorder {
                rect: outer,
                widths: EdgeSizes::uniform(outline.width),
                colors: BorderColors::uniform(outline.color),
                styles: BorderStyles::uniform(map_border_style(outline.style)),
                radii: r,
            });
        }
    }

    fn paint_form_widget(&mut self, b: &LayoutBox, form: &crate::boxtree::FormInfo) {
        let style = &b.style;
        let content = b.content_rect();
        if content.width <= 0.0 || content.height <= 0.0 {
            return;
        }
        let base_text = crate::util::gfx_text_style(style);
        let color = if b.disabled {
            Color::rgb(0x88, 0x88, 0x88)
        } else {
            style.color()
        };
        let fs = base_text.font_size.max(1.0);
        let ascent = fs * 0.8;
        let descent = fs * 0.2;
        let line_baseline = |top: f32, line_h: f32| -> f32 {
            top + ((line_h - (ascent + descent)).max(0.0) / 2.0) + ascent
        };
        match &form.widget {
            FormWidget::Button { label } => {
                if b.has_button_children() {
                    return;
                }
                let w = estimate_text_width(label, fs);
                let x = content.x + ((content.width - w) / 2.0).max(0.0);
                let y = line_baseline(content.y, content.height);
                let mut ts = base_text;
                ts.color = color;
                self.list.push(DisplayItem::PushClip {
                    rect: b.padding_rect(),
                    border_radius: BorderRadii::ZERO,
                });
                self.list.push(DisplayItem::DrawText {
                    origin: Point::new(x, y),
                    text: Arc::from(label.as_str()),
                    style: Arc::new(ts),
                });
                self.list.push(DisplayItem::PopClip);
            }
            FormWidget::Select { label } => {
                let mut ts = base_text.clone();
                ts.color = color;
                self.list.push(DisplayItem::PushClip {
                    rect: b.padding_rect(),
                    border_radius: BorderRadii::ZERO,
                });
                self.list.push(DisplayItem::DrawText {
                    origin: Point::new(content.x, line_baseline(content.y, content.height)),
                    text: Arc::from(label.as_str()),
                    style: Arc::new(ts),
                });
                let mut arrow = base_text;
                arrow.color = Color::rgb(0x44, 0x44, 0x44);
                if let Some(last) = self.list.items.last_mut() {
                    let _ = last;
                }
                self.list.push(DisplayItem::PopClip);
                // Arrow glyph at right edge.
                self.list.push(DisplayItem::DrawText {
                    origin: Point::new(
                        content.right() - fs * 0.8,
                        line_baseline(content.y, content.height),
                    ),
                    text: Arc::from("▾"),
                    style: Arc::new(arrow),
                });
            }
            FormWidget::TextInput {
                value,
                placeholder,
                input_type,
            } => {
                let display = if value.is_empty() {
                    String::new()
                } else if input_type == "password" {
                    "•".repeat(value.chars().count())
                } else {
                    value.clone()
                };
                let (text, ts) = if display.is_empty() && !placeholder.is_empty() {
                    let mut t = base_text.clone();
                    t.color = Color::rgb(0x99, 0x99, 0x99);
                    (placeholder.clone(), t)
                } else {
                    let mut t = base_text;
                    t.color = color;
                    (display, t)
                };
                self.list.push(DisplayItem::PushClip {
                    rect: b.padding_rect(),
                    border_radius: BorderRadii::ZERO,
                });
                if !text.is_empty() {
                    self.list.push(DisplayItem::DrawText {
                        origin: Point::new(content.x, line_baseline(content.y, content.height)),
                        text: Arc::from(text),
                        style: Arc::new(ts),
                    });
                }
                self.list.push(DisplayItem::PopClip);
            }
            FormWidget::Textarea { value } => {
                let line_h = (fs * 1.2).max(1.0);
                self.list.push(DisplayItem::PushClip {
                    rect: b.padding_rect(),
                    border_radius: BorderRadii::ZERO,
                });
                for (i, line) in value.split('\n').enumerate() {
                    let top = content.y + i as f32 * line_h;
                    if top > content.bottom() {
                        break;
                    }
                    let mut ts = base_text.clone();
                    ts.color = color;
                    self.list.push(DisplayItem::DrawText {
                        origin: Point::new(content.x, line_baseline(top, line_h)),
                        text: Arc::from(line),
                        style: Arc::new(ts),
                    });
                }
                self.list.push(DisplayItem::PopClip);
            }
            FormWidget::Checkbox { checked } => {
                if *checked {
                    let color = if b.disabled {
                        Color::rgb(0x88, 0x88, 0x88)
                    } else {
                        Color::rgb(0x22, 0x22, 0x22)
                    };
                    let w = content.width;
                    let h = content.height;
                    self.list.push(DisplayItem::FillRect {
                        rect: Rect::new(
                            content.x + w * 0.15,
                            content.y + h * 0.45,
                            w * 0.3,
                            h * 0.18,
                        ),
                        color,
                        border_radius: BorderRadii::ZERO,
                    });
                    self.list.push(DisplayItem::FillRect {
                        rect: Rect::new(
                            content.x + w * 0.38,
                            content.y + h * 0.2,
                            w * 0.2,
                            h * 0.5,
                        ),
                        color,
                        border_radius: BorderRadii::ZERO,
                    });
                }
            }
            FormWidget::Radio { checked } => {
                if *checked {
                    let color = if b.disabled {
                        Color::rgb(0x88, 0x88, 0x88)
                    } else {
                        Color::rgb(0x22, 0x22, 0x22)
                    };
                    let w = content.width.min(content.height);
                    let r = w * 0.25;
                    self.list.push(DisplayItem::FillRect {
                        rect: Rect::new(
                            content.x + (content.width - r * 2.0) / 2.0,
                            content.y + (content.height - r * 2.0) / 2.0,
                            r * 2.0,
                            r * 2.0,
                        ),
                        color,
                        border_radius: BorderRadii::uniform(r),
                    });
                }
            }
        }
    }
}

const MAX_BACKGROUND_TILES: usize = 512;

fn raw_gradient_stops(stops: &[browser_css::GradientStop], base: f32) -> Vec<(f32, Color)> {
    if stops.is_empty() {
        return Vec::new();
    }
    if stops.len() == 1 {
        return vec![(0.0, stops[0].color), (1.0, stops[0].color)];
    }
    let mut raw: Vec<(f32, Color)> = stops
        .iter()
        .map(|stop| {
            let pos = match &stop.position {
                Some(lv) => {
                    let px = crate::util::resolve_len(lv, base).unwrap_or(0.0);
                    if base.abs() > 1e-6 { px / base } else { 0.0 }
                }
                None => f32::NAN,
            };
            (pos, stop.color)
        })
        .collect();
    let n = raw.len();
    if raw[0].0.is_nan() {
        raw[0].0 = 0.0;
    }
    if raw[n - 1].0.is_nan() {
        raw[n - 1].0 = 1.0;
    }
    let mut i = 0usize;
    while i < n {
        if raw[i].0.is_nan() {
            let prev = i - 1;
            let mut j = i;
            while j < n && raw[j].0.is_nan() {
                j += 1;
            }
            let next = j.min(n - 1);
            let start = raw[prev].0;
            let end = raw[next].0.max(start);
            let count = (next - prev).max(1) as f32;
            for (offset, item) in raw[i..j].iter_mut().enumerate() {
                let t = (i + offset - prev) as f32 / count;
                item.0 = start + (end - start) * t;
            }
            i = j;
        } else {
            i += 1;
        }
    }
    let mut prev = f32::NEG_INFINITY;
    for item in &mut raw {
        let mut p = if item.0.is_finite() { item.0 } else { 0.0 };
        if p < prev {
            p = prev;
        }
        prev = p;
        item.0 = p;
    }
    raw
}

fn resolve_gradient_stops(
    stops: &[browser_css::GradientStop],
    base: f32,
) -> Vec<DisplayGradientStop> {
    let raw = raw_gradient_stops(stops, base);
    let mut prev = 0.0f32;
    let mut out = Vec::with_capacity(raw.len());
    for (pos, color) in raw {
        let mut p = if pos.is_finite() { pos } else { 0.0 };
        if p < prev {
            p = prev;
        }
        if p > 1.0 {
            p = 1.0;
        }
        prev = p;
        out.push(DisplayGradientStop { color, position: p });
    }
    if out.len() == 1 {
        out.push(out[0]);
    }
    out
}

fn repeating_gradient_stops(raw: &[(f32, Color)]) -> Option<(f32, f32, Vec<DisplayGradientStop>)> {
    if raw.len() < 2 {
        return None;
    }
    let first = raw[0].0;
    let last = raw[raw.len() - 1].0;
    let period = last - first;
    if !period.is_finite() || period <= 1e-6 {
        return None;
    }
    let mut out = Vec::with_capacity(raw.len());
    let mut prev = 0.0f32;
    for &(pos, color) in raw {
        let mut p = (pos - first) / period;
        if !p.is_finite() {
            p = 0.0;
        }
        if p < prev {
            p = prev;
        }
        if p > 1.0 {
            p = 1.0;
        }
        prev = p;
        out.push(DisplayGradientStop { color, position: p });
    }
    Some((first, period, out))
}

fn css_gradient_to_display(gradient: &CssGradientSpec, rect: Rect) -> Option<GradientSpec> {
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return None;
    }
    match &gradient.kind {
        CssGradientKind::Linear { angle_deg } => {
            let angle = if angle_deg.is_finite() {
                angle_deg.to_radians()
            } else {
                std::f32::consts::PI
            };
            let (sx, sy) = (angle.sin(), -angle.cos());
            let len = (rect.width * sx.abs() + rect.height * sy.abs()).max(0.001);
            let cx = rect.x + rect.width * 0.5;
            let cy = rect.y + rect.height * 0.5;
            let origin = Point::new(cx - sx * len * 0.5, cy - sy * len * 0.5);
            if gradient.repeating {
                let raw = raw_gradient_stops(&gradient.stops, len);
                if let Some((first, period, stops)) = repeating_gradient_stops(&raw) {
                    let start =
                        Point::new(origin.x + sx * len * first, origin.y + sy * len * first);
                    let end = Point::new(start.x + sx * len * period, start.y + sy * len * period);
                    return Some(GradientSpec {
                        kind: GradientKind::Linear { start, end },
                        stops,
                        repeating: true,
                    });
                }
            }
            let start = origin;
            let end = Point::new(cx + sx * len * 0.5, cy + sy * len * 0.5);
            let stops = resolve_gradient_stops(&gradient.stops, len);
            if stops.len() < 2 {
                return None;
            }
            Some(GradientSpec {
                kind: GradientKind::Linear { start, end },
                stops,
                repeating: gradient.repeating,
            })
        }
        CssGradientKind::Radial {
            shape,
            size,
            center_x,
            center_y,
        } => {
            let cx =
                rect.x + crate::util::resolve_len(center_x, rect.width).unwrap_or(rect.width * 0.5);
            let cy = rect.y
                + crate::util::resolve_len(center_y, rect.height).unwrap_or(rect.height * 0.5);
            let left = (cx - rect.x).max(0.0);
            let right = (rect.right() - cx).max(0.0);
            let top = (cy - rect.y).max(0.0);
            let bottom = (rect.bottom() - cy).max(0.0);
            let (mut rx, mut ry) = match size {
                RadialSize::Explicit(w, h) => {
                    let x = crate::util::resolve_len(w, rect.width)
                        .filter(|v| v.is_finite() && *v > 0.0);
                    let y = h
                        .as_ref()
                        .and_then(|v| crate::util::resolve_len(v, rect.height))
                        .filter(|v| v.is_finite() && *v > 0.0);
                    match shape {
                        RadialShape::Circle => {
                            let r = x.or(y).unwrap_or(0.0);
                            (r, r)
                        }
                        RadialShape::Ellipse => (x.unwrap_or(0.0), y.unwrap_or(x.unwrap_or(0.0))),
                    }
                }
                RadialSize::ClosestSide => match shape {
                    RadialShape::Circle => {
                        let r = left.min(right).min(top).min(bottom);
                        (r, r)
                    }
                    RadialShape::Ellipse => (left.min(right), top.min(bottom)),
                },
                RadialSize::FarthestSide => match shape {
                    RadialShape::Circle => {
                        let r = left.max(right).max(top).max(bottom);
                        (r, r)
                    }
                    RadialShape::Ellipse => (left.max(right), top.max(bottom)),
                },
                RadialSize::ClosestCorner => match shape {
                    RadialShape::Circle => {
                        let dx = left.min(right);
                        let dy = top.min(bottom);
                        let r = (dx * dx + dy * dy).sqrt();
                        (r, r)
                    }
                    RadialShape::Ellipse => {
                        let s = std::f32::consts::SQRT_2;
                        (left.min(right) * s, top.min(bottom) * s)
                    }
                },
                RadialSize::FarthestCorner => match shape {
                    RadialShape::Circle => {
                        let dx = left.max(right);
                        let dy = top.max(bottom);
                        let r = (dx * dx + dy * dy).sqrt();
                        (r, r)
                    }
                    RadialShape::Ellipse => {
                        let s = std::f32::consts::SQRT_2;
                        (left.max(right) * s, top.max(bottom) * s)
                    }
                },
            };
            if !rx.is_finite() || !ry.is_finite() || rx <= 0.0 || ry <= 0.0 {
                return None;
            }
            if matches!(shape, RadialShape::Circle) {
                rx = rx.max(ry);
                ry = rx;
            }
            let base = rx.max(ry).max(0.001);
            if gradient.repeating {
                let raw = raw_gradient_stops(&gradient.stops, base);
                if let Some((_, period, stops)) = repeating_gradient_stops(&raw) {
                    rx *= period;
                    ry *= period;
                    return Some(GradientSpec {
                        kind: GradientKind::Radial {
                            center: Point::new(cx, cy),
                            radius_x: rx,
                            radius_y: ry,
                        },
                        stops,
                        repeating: true,
                    });
                }
            }
            let stops = resolve_gradient_stops(&gradient.stops, base);
            if stops.len() < 2 {
                return None;
            }
            Some(GradientSpec {
                kind: GradientKind::Radial {
                    center: Point::new(cx, cy),
                    radius_x: rx,
                    radius_y: ry,
                },
                stops,
                repeating: gradient.repeating,
            })
        }
    }
}

fn resolve_bg_size(size: &BackgroundSize, intrinsic: Size, rect: Rect) -> Option<(f32, f32)> {
    let iw = intrinsic.width;
    let ih = intrinsic.height;
    if !iw.is_finite() || !ih.is_finite() || iw <= 0.0 || ih <= 0.0 {
        return None;
    }
    match size {
        BackgroundSize::Auto => Some((iw, ih)),
        BackgroundSize::Cover => {
            let s = (rect.width / iw).max(rect.height / ih);
            Some((iw * s, ih * s))
        }
        BackgroundSize::Contain => {
            let s = (rect.width / iw).min(rect.height / ih);
            Some((iw * s, ih * s))
        }
        BackgroundSize::Explicit(w, h) => {
            let rw = if matches!(w, LengthValue::Auto) {
                None
            } else {
                crate::util::resolve_len(w, rect.width).filter(|v| v.is_finite() && *v > 0.0)
            };
            let rh = if matches!(h, LengthValue::Auto) {
                None
            } else {
                crate::util::resolve_len(h, rect.height).filter(|v| v.is_finite() && *v > 0.0)
            };
            match (rw, rh) {
                (Some(w), Some(h)) => Some((w, h)),
                (Some(w), None) => Some((w, w * ih / iw)),
                (None, Some(h)) => Some((h * iw / ih, h)),
                (None, None) => Some((iw, ih)),
            }
        }
    }
}

fn resolve_bg_position(pos: &BackgroundPosition, rect: Rect, tile: (f32, f32)) -> (f32, f32) {
    let free_x = rect.width - tile.0;
    let free_y = rect.height - tile.1;
    let x = crate::util::resolve_len(&pos.x, free_x).unwrap_or(0.0);
    let y = crate::util::resolve_len(&pos.y, free_y).unwrap_or(0.0);
    (
        if x.is_finite() { x } else { 0.0 },
        if y.is_finite() { y } else { 0.0 },
    )
}

fn tile_positions(start: f32, length: f32, tile: f32, offset: f32, repeat: bool) -> Vec<f32> {
    if !repeat {
        return vec![start + offset];
    }
    let mut out = Vec::new();
    let base = start + offset.rem_euclid(tile);
    let mut x = base;
    if x > start + 0.01 {
        x -= tile;
    }
    let end = start + length;
    while x < end - 0.01 && out.len() < MAX_BACKGROUND_TILES {
        out.push(x);
        x += tile;
        if !x.is_finite() {
            break;
        }
    }
    if out.is_empty() {
        out.push(start + offset);
    }
    out
}

fn box_has_background(b: &LayoutBox) -> bool {
    b.style.background_color().a != 0
        || !b.style.box_model.background_layers.is_empty()
        || b.style.box_model.background_image.is_some()
}

/// Return the body box whose background propagates to the canvas when the
/// root `html` element has no background of its own.
fn find_canvas_background(tree: &LayoutTree) -> (Option<BoxId>, Option<NodeId>) {
    let mut html_has_bg = false;
    let mut body: Option<BoxId> = None;
    for (idx, b) in tree.boxes.iter().enumerate() {
        if !b.laid_out || b.kind != BoxKind::Element {
            continue;
        }
        let Some(tag) = b.tag.as_deref() else {
            continue;
        };
        if tag.eq_ignore_ascii_case("html") {
            html_has_bg = box_has_background(b);
        } else if tag.eq_ignore_ascii_case("body") && body.is_none() {
            body = Some(idx as BoxId);
        }
    }
    let Some(body_id) = body else {
        return (None, None);
    };
    let Some(body_box) = tree.boxes.get(body_id as usize) else {
        return (None, None);
    };
    if html_has_bg || !box_has_background(body_box) {
        return (None, None);
    }
    (Some(body_id), Some(body_box.node))
}

/// Resolve CSS `mask-image` layers for a box into display-list mask layers.
///
/// Mask URL images are sampled for alpha over tiled destinations matching
/// `mask-size`/`mask-position`/`mask-repeat`. An unresolved URL produces an
/// empty layer so the element is masked out (transparent mask) rather than
/// painted as an opaque rectangle. Gradient masks are not yet supported and
/// are ignored.
fn box_mask_layers(b: &LayoutBox) -> Vec<MaskLayer> {
    let bm = &b.style.box_model;
    if bm.mask_layers.is_empty() {
        return Vec::new();
    }
    let rect = b.rect;
    let mut layers = Vec::new();
    for (idx, layer) in bm.mask_layers.iter().enumerate() {
        match layer {
            BackgroundImage::Url { .. } => {
                let Some(img) = b.mask_images.get(idx).and_then(|v| *v) else {
                    layers.push(MaskLayer {
                        image_id: ImageId(0),
                        tiles: Vec::new(),
                        sampling: ImageSampling::Nearest,
                    });
                    continue;
                };
                let mut tiles = Vec::new();
                if let Some((tile_w, tile_h)) = resolve_bg_size(&bm.mask_size, img.size, rect)
                    && tile_w.is_finite()
                    && tile_h.is_finite()
                    && tile_w > 0.0
                    && tile_h > 0.0
                {
                    let (offset_x, offset_y) =
                        resolve_bg_position(&bm.mask_position, rect, (tile_w, tile_h));
                    let repeat = bm.mask_repeat;
                    let repeat_x =
                        matches!(repeat, BackgroundRepeat::Repeat | BackgroundRepeat::RepeatX);
                    let repeat_y =
                        matches!(repeat, BackgroundRepeat::Repeat | BackgroundRepeat::RepeatY);
                    let xs = tile_positions(rect.x, rect.width, tile_w, offset_x, repeat_x);
                    let ys = tile_positions(rect.y, rect.height, tile_h, offset_y, repeat_y);
                    'tiles: for &y in &ys {
                        for &x in &xs {
                            if tiles.len() >= MAX_BACKGROUND_TILES {
                                break 'tiles;
                            }
                            let tile = Rect::new(x, y, tile_w, tile_h);
                            if tile.right() > rect.x
                                && tile.x < rect.right()
                                && tile.bottom() > rect.y
                                && tile.y < rect.bottom()
                            {
                                tiles.push(tile);
                            }
                        }
                    }
                }
                layers.push(MaskLayer {
                    image_id: img.id,
                    tiles,
                    sampling: ImageSampling::Linear,
                });
            }
            BackgroundImage::Gradient(_) => {}
        }
    }
    layers
}

fn paint_background_layers(list: &mut DisplayList, b: &LayoutBox, rect: Rect, radius: BorderRadii) {
    let style = &b.style;
    if style.box_model.background_layers.is_empty() {
        return;
    }
    for (idx, layer) in style.box_model.background_layers.iter().enumerate().rev() {
        match layer {
            BackgroundImage::Gradient(gradient) => {
                if let Some(spec) = css_gradient_to_display(gradient, rect) {
                    list.push(DisplayItem::FillGradient {
                        rect,
                        border_radius: radius,
                        gradient: spec,
                    });
                }
            }
            BackgroundImage::Url { .. } => {
                let Some(img) = b.background_images.get(idx).and_then(|v| *v) else {
                    continue;
                };
                let Some((tile_w, tile_h)) =
                    resolve_bg_size(&style.box_model.background_size, img.size, rect)
                else {
                    continue;
                };
                if !tile_w.is_finite() || !tile_h.is_finite() || tile_w <= 0.0 || tile_h <= 0.0 {
                    continue;
                }
                let (offset_x, offset_y) = resolve_bg_position(
                    &style.box_model.background_position,
                    rect,
                    (tile_w, tile_h),
                );
                let repeat = style.box_model.background_repeat;
                let repeat_x =
                    matches!(repeat, BackgroundRepeat::Repeat | BackgroundRepeat::RepeatX);
                let repeat_y =
                    matches!(repeat, BackgroundRepeat::Repeat | BackgroundRepeat::RepeatY);
                let xs = tile_positions(rect.x, rect.width, tile_w, offset_x, repeat_x);
                let ys = tile_positions(rect.y, rect.height, tile_h, offset_y, repeat_y);
                let mut tiles = Vec::new();
                for &y in &ys {
                    for &x in &xs {
                        if tiles.len() >= MAX_BACKGROUND_TILES {
                            break;
                        }
                        tiles.push(Rect::new(x, y, tile_w, tile_h));
                    }
                    if tiles.len() >= MAX_BACKGROUND_TILES {
                        break;
                    }
                }
                if tiles.is_empty() {
                    continue;
                }
                list.push(DisplayItem::PushClip {
                    rect,
                    border_radius: radius,
                });
                for dest in tiles {
                    list.push(DisplayItem::DrawImage {
                        dest,
                        image_id: img.id,
                        sampling: ImageSampling::Linear,
                    });
                }
                list.push(DisplayItem::PopClip);
            }
        }
    }
}

struct EdgeSizesAlias {
    top: f32,
    right: f32,
    bottom: f32,
    left: f32,
}

impl EdgeSizesAlias {
    fn into_gfx(self) -> EdgeSizes {
        EdgeSizes::new(self.top, self.right, self.bottom, self.left)
    }
}

fn expand_paint_radii(radii: BorderRadii, by: f32, width: f32, height: f32) -> BorderRadii {
    if by <= 0.0 || radii.is_zero() {
        return radii;
    }
    let cap = (width.min(height) * 0.5).max(0.0);
    let grow =
        |corner: CornerRadii| CornerRadii::new((corner.x + by).min(cap), (corner.y + by).min(cap));
    BorderRadii {
        top_left: grow(radii.top_left),
        top_right: grow(radii.top_right),
        bottom_right: grow(radii.bottom_right),
        bottom_left: grow(radii.bottom_left),
    }
}

fn push_box_shadow(
    list: &mut DisplayList,
    rect: Rect,
    shadow: &CssBoxShadow,
    inset: bool,
    radii: BorderRadii,
) {
    let offset = Point::new(shadow.offset_x, shadow.offset_y);
    if radii.is_zero() {
        list.push(DisplayItem::BoxShadow {
            rect,
            offset,
            blur: shadow.blur,
            spread: shadow.spread,
            color: shadow.color,
            inset,
        });
    } else {
        list.push(DisplayItem::BoxShadowRounded {
            rect,
            offset,
            blur: shadow.blur,
            spread: shadow.spread,
            color: shadow.color,
            inset,
            border_radius: radii,
        });
    }
}

fn fit_image_rect(fit: ObjectFit, content: Rect, intrinsic: Size) -> (Rect, bool) {
    let iw = intrinsic.width;
    let ih = intrinsic.height;
    if !iw.is_finite() || !ih.is_finite() || iw <= 0.0 || ih <= 0.0 {
        return (content, false);
    }
    let (w, h) = match fit {
        ObjectFit::Fill => return (content, false),
        ObjectFit::Contain => {
            let scale = (content.width / iw).min(content.height / ih).max(0.0);
            (iw * scale, ih * scale)
        }
        ObjectFit::Cover => {
            let scale = (content.width / iw).max(content.height / ih).max(0.0);
            (iw * scale, ih * scale)
        }
        ObjectFit::None => (iw, ih),
        ObjectFit::ScaleDown => {
            let scale = (content.width / iw)
                .min(content.height / ih)
                .clamp(0.0, 1.0);
            (iw * scale, ih * scale)
        }
    };
    let dest = Rect::new(
        content.x + (content.width - w) * 0.5,
        content.y + (content.height - h) * 0.5,
        w,
        h,
    );
    let clipped = matches!(
        fit,
        ObjectFit::Cover | ObjectFit::None | ObjectFit::ScaleDown
    );
    (dest, clipped)
}

fn map_border_style(bs: BorderStyle) -> BorderLineStyle {
    match bs {
        BorderStyle::None | BorderStyle::Hidden => BorderLineStyle::None,
        BorderStyle::Solid => BorderLineStyle::Solid,
        BorderStyle::Dashed => BorderLineStyle::Dashed,
        BorderStyle::Dotted => BorderLineStyle::Dotted,
        BorderStyle::Double => BorderLineStyle::Double,
        BorderStyle::Groove | BorderStyle::Ridge | BorderStyle::Inset | BorderStyle::Outset => {
            BorderLineStyle::Other
        }
    }
}

fn estimate_text_width(text: &str, fs: f32) -> f32 {
    text.chars()
        .map(|c| if c.is_ascii() { fs * 0.55 } else { fs })
        .sum()
}

#[allow(dead_code)]
fn _unused(_s: &TextStyle, _o: Overflow) {}
