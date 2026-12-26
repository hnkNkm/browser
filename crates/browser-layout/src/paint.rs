//! Display list construction in CSS 2.1 stacking order.

use browser_common::{Affine2D, BorderRadii, Color, EdgeSizes, Point, Rect};
use browser_css::{BorderStyle, Display, Overflow, Position, Visibility};
use browser_dom::DomTree;
use browser_gfx::{
    BorderColors, BorderLineStyle, BorderStyles, DisplayItem, DisplayList, ImageSampling, TextStyle,
};

use crate::boxtree::{BoxId, BoxKind, FormWidget, LayoutBox};
use crate::{FindHighlight, LayoutTree};

pub(crate) fn build_display_list(
    tree: &LayoutTree,
    _dom: &DomTree,
    _styles: &browser_css::StyleTree,
    highlight: Option<&FindHighlight>,
) -> DisplayList {
    let mut painter = Painter {
        tree,
        list: DisplayList::with_capacity(tree.boxes.len().saturating_mul(2)),
        clips: Vec::new(),
    };
    if tree.zoom != 1.0 {
        painter.list.push(DisplayItem::PushTransform {
            matrix: Affine2D::scale(tree.zoom, tree.zoom),
        });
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
            for r in &m.rects {
                painter.list.push(DisplayItem::FillRect {
                    rect: *r,
                    color,
                    border_radius: BorderRadii::ZERO,
                });
            }
        }
    }
    if tree.zoom != 1.0 {
        painter.list.push(DisplayItem::PopTransform);
    }
    painter.list
}

#[derive(Clone, Copy)]
struct ClipFrame {
    owner: BoxId,
    rect: Rect,
}

struct Painter<'a> {
    tree: &'a LayoutTree,
    list: DisplayList,
    /// Overflow clip frames currently emitted into `list`.
    clips: Vec<ClipFrame>,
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
        // clip stack and restore it after painting this subtree.
        let mut popped_clips: Vec<ClipFrame> = Vec::new();
        if matches!(position, Position::Absolute | Position::Fixed) {
            while let Some(top) = self.clips.last().copied() {
                if !self.tree.box_escapes_clip(top.owner, id) {
                    break;
                }
                self.clips.pop();
                self.list.push(DisplayItem::PopClip);
                popped_clips.push(top);
            }
        }
        let sticky_marker = position == Position::Sticky && b.sticky.is_some();
        let fixed_marker = position == Position::Fixed;
        if sticky_marker {
            if let Some(info) = &b.sticky {
                let containing_rect = self.tree.sticky_containing_rect(info);
                self.list.push(DisplayItem::PushSticky {
                    normal_rect: b.rect,
                    containing_rect,
                    insets: info.insets,
                    viewport: self.tree.viewport,
                });
            }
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

        if visible {
            self.paint_own(b);
        }

        let clips = b.clips;
        if clips {
            let pad = b.padding_rect();
            self.list.push(DisplayItem::PushClip {
                rect: pad,
                border_radius: BorderRadii::ZERO,
            });
            self.clips.push(ClipFrame {
                owner: id,
                rect: pad,
            });
        }

        // Categorize children by paint phase.
        let parent_flex_grid = matches!(
            b.display,
            Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid
        );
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
            let pos = cb.style.position();
            let z = cb.style.z_index();
            let op = cb.style.opacity();
            let is_positioned = !matches!(pos, Position::Static);
            let z_applies = z.is_some() && (is_positioned || parent_flex_grid);
            let has_transform = !cb.style.transform().is_empty();
            let creates_sc = z_applies || has_transform || (op.is_finite() && op < 1.0);
            if is_positioned || creates_sc {
                let zz = z.unwrap_or(0);
                if zz < 0 {
                    neg.push((zz, idx, c));
                } else {
                    positioned.push((zz, idx, c));
                }
            } else if matches!(
                cb.style.float(),
                browser_css::Float::Left | browser_css::Float::Right
            ) {
                floats.push(c);
            } else if matches!(
                cb.display,
                Display::Inline
                    | Display::InlineBlock
                    | Display::InlineFlex
                    | Display::InlineGrid
                    | Display::InlineTable
            ) || cb.is_text()
            {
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

        if clips {
            self.clips.pop();
            self.list.push(DisplayItem::PopClip);
        }
        if opacity_group {
            self.list.push(DisplayItem::PopOpacity);
        }
        if transform.is_some() {
            self.list.push(DisplayItem::PopTransform);
        }
        if sticky_marker {
            self.list.push(DisplayItem::PopSticky);
        } else if fixed_marker {
            self.list.push(DisplayItem::PopFixed);
        }
        for frame in popped_clips.into_iter().rev() {
            self.list.push(DisplayItem::PushClip {
                rect: frame.rect,
                border_radius: BorderRadii::ZERO,
            });
            self.clips.push(frame);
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
                    self.list.push(DisplayItem::DrawText {
                        origin: Point::new(f.rect.x, f.baseline),
                        text: f.text.clone(),
                        style: (*f.style).clone(),
                    });
                }
            }
            BoxKind::Anonymous => {
                // Root/anonymous wrappers have no visual box of their own.
            }
            BoxKind::Element | BoxKind::Pseudo(_) => {
                self.paint_box_decoration(b);
                if let Some(img) = b.image {
                    let dest = b.content_rect();
                    if dest.width > 0.0 && dest.height > 0.0 {
                        self.list.push(DisplayItem::DrawImage {
                            dest,
                            image_id: img.id,
                            sampling: ImageSampling::Linear,
                        });
                    }
                }
                if let Some(form) = &b.form {
                    self.paint_form_widget(b, form);
                }
                if let Some(marker) = &b.marker {
                    self.list.push(DisplayItem::DrawText {
                        origin: Point::new(marker.rect.x, marker.baseline),
                        text: marker.text.clone(),
                        style: (*marker.style).clone(),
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
        let fragments: &[Rect] = if b.kind == BoxKind::Element && !b.inline_fragments.is_empty() {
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
            if bg.a > 0 {
                self.list.push(DisplayItem::FillRect {
                    rect: *rect,
                    color: bg,
                    border_radius: r,
                });
            }
            // Fallback button background when the UA style was overridden to transparent.
            if bg.a == 0 {
                if let Some(form) = &b.form {
                    if matches!(form.widget, FormWidget::Button { .. }) {
                        let color = if b.disabled {
                            Color::rgb(0xdd, 0xdd, 0xdd)
                        } else {
                            Color::rgb(0xef, 0xef, 0xef)
                        };
                        self.list.push(DisplayItem::FillRect {
                            rect: *rect,
                            color,
                            border_radius: r,
                        });
                    }
                }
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
                    text: label.clone(),
                    style: ts,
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
                    text: label.clone(),
                    style: ts,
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
                    text: "▾".to_string(),
                    style: arrow,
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
                        text,
                        style: ts,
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
                        text: line.to_string(),
                        style: ts,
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
