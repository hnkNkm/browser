//! Scrollbar geometry resolved in viewport logical pixels.
//!
//! Layout owns the scroll offsets and box geometry; this module exposes a
//! snapshot of every visible inner-container and page scrollbar (track, thumb,
//! clip) plus the viewport transform of embedded frames so the engine can map
//! child-frame scrollbars into root viewport coordinates for hit testing.

use browser_common::{Affine2D, NodeId, Point, Rect, Size};
use browser_css::{Display, Overflow, Position, Visibility};
use browser_gfx::compute_sticky_offset;
use browser_gfx::scrollbar::{
    ScrollbarAxis, scrollbar_tracks, thumb_rect, viewport_scrollbar_tracks,
};
use rustc_hash::FxHashMap;

use crate::LayoutTree;
use crate::boxtree::{BoxId, BoxKind};

/// Owner of one resolved scrollbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollbarOwner {
    /// Page (viewport) scrollbar of the document.
    Page,
    /// Inner `overflow: auto/scroll` container node.
    Container(NodeId),
}

/// One resolved scrollbar in viewport logical pixels (post-zoom).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollbarGeometry {
    /// Scrollbar owner (page or inner container).
    pub owner: ScrollbarOwner,
    /// Scrollbar orientation.
    pub axis: ScrollbarAxis,
    /// Track rectangle in viewport logical pixels.
    pub track: Rect,
    /// Thumb rectangle in viewport logical pixels.
    pub thumb: Rect,
    /// Visible clip rectangle in viewport logical pixels.
    pub clip: Rect,
    /// Scrollport extent along the axis in unzoomed CSS pixels.
    pub port: f32,
    /// Maximum scroll offset along the axis in unzoomed CSS pixels.
    pub max_scroll: f32,
    /// Current scroll offset along the axis in unzoomed CSS pixels.
    pub scroll: f32,
}

/// Transform and clip of a `<frame>`/`<iframe>` content viewport.
///
/// `transform` maps the child document's viewport CSS pixels (child logical
/// pixels; child layout zoom is 1.0) into the parent's viewport logical
/// pixels. `clip` is the visible rectangle in parent viewport logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameViewport {
    /// Child viewport -> parent viewport logical transform.
    pub transform: Affine2D,
    /// Visible clip rectangle in parent viewport logical pixels.
    pub clip: Rect,
}

/// Resolved scrollbar geometry for one document.
#[derive(Clone, Debug, Default)]
pub struct ScrollbarSnapshot {
    /// Visible scrollbars in approximate paint order (children, then inner
    /// containers, then page scrollbars).
    pub scrollbars: Vec<ScrollbarGeometry>,
    /// Frame content viewport transforms keyed by frame owner node.
    pub frames: FxHashMap<NodeId, FrameViewport>,
}

#[derive(Clone, Copy)]
struct ClipEntry {
    owner: BoxId,
    /// Clip rectangle in content-point space (the same space hit testing uses).
    rect: Rect,
    scroll: Option<Point>,
}

#[derive(Clone, Copy)]
enum ChildBucket {
    Negative(i32),
    Positioned(i32),
    Float,
    Inline,
    Block,
}

/// Classify a laid-out child box into the same paint-order bucket the full
/// painter uses. Returns `None` for unlaid-out or missing boxes.
fn classify_child(tree: &LayoutTree, id: BoxId, parent_flex_grid: bool) -> Option<ChildBucket> {
    let cb = tree.boxes.get(id as usize)?;
    if !cb.laid_out {
        return None;
    }
    let pos = cb.style.position();
    let z = cb.style.z_index();
    let opacity = cb.style.opacity();
    let is_positioned = !matches!(pos, Position::Static);
    let z_applies = z.is_some() && (is_positioned || parent_flex_grid);
    let has_transform = cb.style.has_transform();
    let creates_sc = z_applies || has_transform || opacity < 1.0;
    if is_positioned || creates_sc {
        let zz = z.unwrap_or(0);
        return Some(if zz < 0 {
            ChildBucket::Negative(zz)
        } else {
            ChildBucket::Positioned(zz)
        });
    }
    if matches!(
        cb.style.float(),
        browser_css::Float::Left | browser_css::Float::Right
    ) {
        return Some(ChildBucket::Float);
    }
    if matches!(
        cb.display,
        Display::Inline
            | Display::InlineBlock
            | Display::InlineFlex
            | Display::InlineGrid
            | Display::InlineTable
    ) || cb.is_text()
    {
        return Some(ChildBucket::Inline);
    }
    Some(ChildBucket::Block)
}

struct Walker<'a> {
    tree: &'a LayoutTree,
    page_scroll: Point,
    zoom: f32,
    logical: Size,
    out: ScrollbarSnapshot,
}

fn intersect(a: Rect, b: Rect) -> Option<Rect> {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = a.right().min(b.right());
    let y1 = a.bottom().min(b.bottom());
    if x1 > x0 && y1 > y0 {
        Some(Rect::new(x0, y0, x1 - x0, y1 - y0))
    } else {
        None
    }
}

impl Walker<'_> {
    fn viewport_acc(&self, box_acc: Affine2D) -> Affine2D {
        Affine2D::scale(self.zoom, self.zoom)
            * Affine2D::translate(-self.page_scroll.x, -self.page_scroll.y)
            * box_acc
    }

    fn active_viewport_clip(&self, clips: &[ClipEntry]) -> Rect {
        let mut clip = Rect::new(
            0.0,
            0.0,
            self.logical.width.max(0.0),
            self.logical.height.max(0.0),
        );
        let to_view = Affine2D::scale(self.zoom, self.zoom)
            * Affine2D::translate(-self.page_scroll.x, -self.page_scroll.y);
        for entry in clips {
            let transformed = to_view.transform_rect(entry.rect);
            if transformed.x.is_finite()
                && transformed.y.is_finite()
                && transformed.width.is_finite()
                && transformed.height.is_finite()
                && let Some(next) = intersect(clip, transformed)
            {
                clip = next;
            } else {
                return Rect::ZERO;
            }
        }
        clip
    }

    fn visit(&mut self, id: BoxId, clips: &mut Vec<ClipEntry>, mut acc: Affine2D, depth: u32) {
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
        let visible = matches!(style.visibility(), Visibility::Visible);

        // Mirror paint/hit-test clip escape and sticky/fixed translations.
        let mut popped_clips: Vec<ClipEntry> = Vec::new();
        let mut escape_shift = Point::ZERO;
        if matches!(style.position(), Position::Absolute | Position::Fixed) {
            while let Some(top) = clips.last().copied() {
                if !self.tree.box_escapes_clip(top.owner, id) {
                    break;
                }
                clips.pop();
                if let Some(offset) = top.scroll {
                    escape_shift.x += offset.x;
                    escape_shift.y += offset.y;
                }
                popped_clips.push(top);
            }
            if escape_shift.x != 0.0 || escape_shift.y != 0.0 {
                acc = acc * Affine2D::translate(escape_shift.x, escape_shift.y);
            }
        }
        if let Some(info) = &b.sticky {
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
                acc = Affine2D::translate(delta.x, delta.y) * acc;
            } else {
                let effective = Point::new(self.page_scroll.x - acc.e, self.page_scroll.y - acc.f);
                let delta = compute_sticky_offset(
                    b.rect,
                    containing_rect,
                    info.insets,
                    self.tree.viewport,
                    effective,
                );
                acc = Affine2D::translate(delta.x, delta.y) * acc;
            }
        } else if matches!(style.position(), Position::Fixed) {
            acc = Affine2D::translate(self.page_scroll.x, self.page_scroll.y);
        }
        let box_acc = match crate::util::transform_matrix(style, b.rect) {
            Some(matrix) => acc * matrix,
            None => acc,
        };
        let view_acc = self.viewport_acc(box_acc);
        let active_clip = self.active_viewport_clip(clips);

        let mut own_scrollbars: Vec<ScrollbarGeometry> = Vec::new();
        if visible
            && b.is_scroll_container()
            && let Some(max) = self.tree.scroll_extents.get(&b.node).copied()
        {
            let (scroll_x_axis, scroll_y_axis) = b.scroll_axes();
            let overflow_x = b.style.box_model.overflow_x;
            let overflow_y = b.style.box_model.overflow_y;
            let vertical = scroll_y_axis && (max.y > 0.0 || matches!(overflow_y, Overflow::Scroll));
            let horizontal =
                scroll_x_axis && (max.x > 0.0 || matches!(overflow_x, Overflow::Scroll));
            if vertical || horizontal {
                let pad = b.padding_rect();
                let scroll = self.tree.inner_scroll(b.node);
                let (vertical_track, horizontal_track) =
                    scrollbar_tracks(pad, vertical, horizontal);
                let mut push_axis = |axis: ScrollbarAxis,
                                     track: Rect,
                                     port: f32,
                                     max_scroll: f32,
                                     scroll_value: f32| {
                    let thumb_local = thumb_rect(track, axis, port, max_scroll, scroll_value);
                    let track_vis = view_acc.transform_rect(track);
                    let thumb_vis = view_acc.transform_rect(thumb_local);
                    if track_vis.width <= 0.0 || track_vis.height <= 0.0 {
                        return;
                    }
                    if intersect(track_vis, active_clip).is_none() {
                        return;
                    }
                    own_scrollbars.push(ScrollbarGeometry {
                        owner: ScrollbarOwner::Container(b.node),
                        axis,
                        track: track_vis,
                        thumb: thumb_vis,
                        clip: active_clip,
                        port,
                        max_scroll,
                        scroll: scroll_value,
                    });
                };
                if let Some(track) = vertical_track {
                    push_axis(ScrollbarAxis::Vertical, track, pad.height, max.y, scroll.y);
                }
                if let Some(track) = horizontal_track {
                    push_axis(ScrollbarAxis::Horizontal, track, pad.width, max.x, scroll.x);
                }
            }
        }

        if b.kind == BoxKind::Element && b.tag.as_deref().is_some_and(crate::util::is_frame_tag) {
            let content = b.content_rect();
            let transform = view_acc * Affine2D::translate(content.x, content.y);
            let clip = if visible {
                intersect(active_clip, view_acc.transform_rect(content)).unwrap_or(Rect::ZERO)
            } else {
                Rect::ZERO
            };
            self.out
                .frames
                .entry(b.node)
                .or_insert(FrameViewport { transform, clip });
        }

        let scroll_offset = self.tree.inner_scroll_for_box(b);
        let has_scroll = scroll_offset.x != 0.0 || scroll_offset.y != 0.0;
        let pushed_clip = if b.clips {
            clips.push(ClipEntry {
                owner: id,
                rect: box_acc.transform_rect(b.padding_rect()),
                scroll: has_scroll.then_some(scroll_offset),
            });
            true
        } else {
            false
        };
        let child_acc = if has_scroll {
            box_acc * Affine2D::translate(-scroll_offset.x, -scroll_offset.y)
        } else {
            box_acc
        };

        let parent_flex_grid = matches!(
            b.display,
            Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid
        );
        // Only stacking-context boxes need sorting; plain blocks/floats/inline
        // children are visited by re-scanning `children` so the common case
        // allocates no per-container bucket Vecs.
        let mut neg: Vec<(i32, usize, BoxId)> = Vec::new();
        let mut positioned: Vec<(i32, usize, BoxId)> = Vec::new();
        for (idx, &c) in b.children.iter().enumerate() {
            match classify_child(self.tree, c, parent_flex_grid) {
                Some(ChildBucket::Negative(z)) => neg.push((z, idx, c)),
                Some(ChildBucket::Positioned(z)) => positioned.push((z, idx, c)),
                _ => {}
            }
        }
        neg.sort_by_key(|(z, i, _)| (*z, *i));
        positioned.sort_by_key(|(z, i, _)| (*z, *i));
        for (_, _, c) in neg {
            self.visit(c, clips, child_acc, depth + 1);
        }
        for &c in &b.children {
            if matches!(
                classify_child(self.tree, c, parent_flex_grid),
                Some(ChildBucket::Block)
            ) {
                self.visit(c, clips, child_acc, depth + 1);
            }
        }
        for &c in &b.children {
            if matches!(
                classify_child(self.tree, c, parent_flex_grid),
                Some(ChildBucket::Float)
            ) {
                self.visit(c, clips, child_acc, depth + 1);
            }
        }
        for &c in &b.children {
            if matches!(
                classify_child(self.tree, c, parent_flex_grid),
                Some(ChildBucket::Inline)
            ) {
                self.visit(c, clips, child_acc, depth + 1);
            }
        }
        for (_, _, c) in positioned {
            self.visit(c, clips, child_acc, depth + 1);
        }
        if pushed_clip {
            clips.pop();
        }
        for frame in popped_clips.into_iter().rev() {
            clips.push(frame);
        }
        self.out.scrollbars.extend(own_scrollbars);
    }
}

impl LayoutTree {
    /// Resolve all visible page and inner-container scrollbars plus embedded
    /// frame viewport transforms for `page_scroll` (unzoomed CSS px).
    pub fn scrollbar_snapshot(&self, page_scroll: Point) -> ScrollbarSnapshot {
        if !self.has_scroll_snapshot {
            return ScrollbarSnapshot::default();
        }
        let zoom = if self.zoom.is_finite() && self.zoom > 0.0 {
            self.zoom
        } else {
            1.0
        };
        let logical = self.logical_viewport;
        let mut walker = Walker {
            tree: self,
            page_scroll,
            zoom,
            logical,
            out: ScrollbarSnapshot::default(),
        };
        let mut clips: Vec<ClipEntry> = Vec::new();
        walker.visit(self.root, &mut clips, Affine2D::IDENTITY, 0);

        let viewport = self.viewport;
        let max_x = (self.content_size.width - viewport.width).max(0.0);
        let max_y = (self.content_size.height - viewport.height).max(0.0);
        let vertical = max_y > 0.0;
        let horizontal = max_x > 0.0;
        let (vertical_track, horizontal_track) =
            viewport_scrollbar_tracks(viewport, vertical, horizontal);
        let scale = Affine2D::scale(zoom, zoom);
        let clip = Rect::new(0.0, 0.0, logical.width.max(0.0), logical.height.max(0.0));
        let mut push_page =
            |axis: ScrollbarAxis, track: Rect, port: f32, max_scroll: f32, scroll_value: f32| {
                let thumb_local = thumb_rect(track, axis, port, max_scroll, scroll_value);
                let track_vis = scale.transform_rect(track);
                let thumb_vis = scale.transform_rect(thumb_local);
                if track_vis.width <= 0.0 || track_vis.height <= 0.0 {
                    return;
                }
                walker.out.scrollbars.push(ScrollbarGeometry {
                    owner: ScrollbarOwner::Page,
                    axis,
                    track: track_vis,
                    thumb: thumb_vis,
                    clip,
                    port,
                    max_scroll,
                    scroll: scroll_value,
                });
            };
        if let Some(track) = vertical_track {
            push_page(
                ScrollbarAxis::Vertical,
                track,
                viewport.height,
                max_y,
                page_scroll.y,
            );
        }
        if let Some(track) = horizontal_track {
            push_page(
                ScrollbarAxis::Horizontal,
                track,
                viewport.width,
                max_x,
                page_scroll.x,
            );
        }
        walker.out
    }
}
