#![forbid(unsafe_code)]
//! Scratch layout engine: box tree, formatting contexts and fragment geometry.
//!
//! # Coordinate system and zoom
//!
//! All layout geometry (box rectangles, text fragment rectangles, find match
//! rectangles, `node_rect`, `content_size` and `viewport`) is expressed in
//! **unzoomed CSS pixels** relative to the document's content origin.
//!
//! [`LayoutContext::viewport`] is the logical (device-independent) viewport
//! size in pixels *after* zoom. Layout runs against a layout viewport of
//! `viewport / zoom` CSS pixels (recorded by [`LayoutTree::viewport`]).
//! [`LayoutTree::build_display_list`] wraps the emitted commands in
//! `PushTransform(scale(zoom))`, so rendered coordinates are CSS pixels
//! multiplied by `zoom`.
//!
//! [`LayoutTree::hit_test`] takes a viewport point in logical pixels (after
//! zoom, relative to the viewport's top-left corner) and a scroll offset in
//! unzoomed content CSS pixels, and converts with
//! `content_point = viewport_point / zoom + scroll`.
//!
//! Scrollable extent: `content_size` is the actual laid-out content bounds
//! (union of box border boxes expanded by right/bottom margins). The engine
//! computes the maximum unzoomed scroll offset as
//! `max(0, content_size - viewport())` and multiplies by `zoom` when passing it
//! to the rasterizer (the display list transform already includes zoom).
//!
//! `overflow: auto/scroll` containers additionally support inner scrolling:
//! [`LayoutTree::max_inner_scroll`] reports each container's scrollable
//! overflow extent relative to its padding box, [`LayoutTree::set_inner_scroll_offsets`]
//! installs the current per-container offsets, painting translates descendants
//! by the offsets inside the container's padding-box clip, and hit testing /
//! text position queries apply the same offsets. The engine owns the
//! persistent offsets and rebuilds the display list when they change. Overlay
//! scrollbars are emitted as display items and resolved for hit testing via
//! [`LayoutTree::scrollbar_snapshot`]; `overflow: hidden/clip` boxes remain
//! non-scrollable.
//!
//! # Formatting contexts
//!
//! The crate implements block formatting contexts (width resolution, margin
//! collapsing, floats/clear, min/max sizing, box-sizing), inline formatting
//! contexts (line breaking with CJK kinsoku, white-space modes, text-align,
//! vertical-align, inline-blocks, replaced elements), positioned layout
//! (`relative`, `absolute`, `fixed`, basic `sticky`), flexbox level 1, table
//! layout (`colspan`/`rowspan`, border-collapse approximation) and basic CSS
//! grid.

mod block;
mod boxtree;
mod flex;
mod frameset;
mod grid;
mod inline;
mod inline_tokens;
mod inspect;
mod paint;
mod scrollbar;
mod state;
mod table;
mod util;

use std::cell::RefCell;
use std::sync::Arc;

use browser_common::{Affine2D, ImageId, MemoryUsage, NodeId, Point, Rect, Size};
use browser_css::{MediaContext, StyleTree};
use browser_dom::DomTree;
use browser_gfx::{DisplayList, StickyInsets, TextEngine, TextStyle, compute_sticky_offset};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::boxtree::BoxId;
use crate::state::LayoutState;

pub use scrollbar::{FrameViewport, ScrollbarGeometry, ScrollbarOwner, ScrollbarSnapshot};

/// Parameters for one layout pass.
#[derive(Clone, Debug)]
pub struct LayoutContext {
    /// Logical viewport size (after zoom), in device-independent pixels.
    pub viewport: Size,
    /// Zoom factor applied to the final rendered coordinates (1.0 = 100%).
    pub zoom: f32,
    /// Media context (used for viewport units in style computation).
    pub media: MediaContext,
}

impl Default for LayoutContext {
    fn default() -> Self {
        Self {
            viewport: Size::new(800.0, 600.0),
            zoom: 1.0,
            media: MediaContext::default(),
        }
    }
}

impl LayoutContext {
    /// Sanitized zoom factor (finite, positive, capped at 1000).
    pub fn effective_zoom(&self) -> f32 {
        let z = self.zoom;
        if z.is_finite() && z > 0.0 {
            z.clamp(0.01, 1000.0)
        } else {
            1.0
        }
    }

    /// Logical viewport sanitized to at least 1x1.
    pub fn effective_viewport(&self) -> Size {
        let w = if self.viewport.width.is_finite() {
            self.viewport.width
        } else {
            1.0
        };
        let h = if self.viewport.height.is_finite() {
            self.viewport.height
        } else {
            1.0
        };
        Size::new(w.max(1.0), h.max(1.0))
    }
}

/// Resolves decoded image data for replaced elements and CSS backgrounds.
pub trait ImageResolver {
    /// Return the decoded image id and intrinsic CSS-pixel size for a node.
    fn image(&self, node: NodeId) -> Option<(ImageId, Size)>;

    /// Intrinsic video dimensions (`videoWidth`/`videoHeight`) for a
    /// `<video>` element once metadata is known.
    fn media_size(&self, _node: NodeId) -> Option<Size> {
        None
    }

    /// Return the decoded image for a CSS `url(...)` background declared on
    /// `node`, given the raw URL and its stylesheet base URL (if any).
    fn background_image(
        &self,
        _node: NodeId,
        _url: &str,
        _base: Option<&str>,
    ) -> Option<(ImageId, Size)> {
        None
    }

    /// Return the decoded image for a CSS `url(...)` mask declared on `node`.
    /// The engine shares one URL image cache between backgrounds and masks.
    fn mask_image(&self, node: NodeId, url: &str, base: Option<&str>) -> Option<(ImageId, Size)> {
        self.background_image(node, url, base)
    }
}

/// Image resolver that never resolves images.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoImages;

impl ImageResolver for NoImages {
    fn image(&self, _node: NodeId) -> Option<(ImageId, Size)> {
        None
    }
}

impl<F> ImageResolver for F
where
    F: Fn(NodeId) -> Option<(ImageId, Size)>,
{
    fn image(&self, node: NodeId) -> Option<(ImageId, Size)> {
        self(node)
    }
}

/// A laid-out run of visible text on one line.
#[derive(Clone, Debug)]
pub struct TextFragment {
    /// DOM node of the text box (a text node or generated pseudo host).
    pub node: NodeId,
    /// Nearest element host used for hit testing, selection and find results.
    pub host: NodeId,
    /// Rendered text (after whitespace collapsing and text-transform).
    pub text: Arc<str>,
    /// Tight text rectangle in absolute unzoomed content CSS pixels.
    pub rect: Rect,
    /// Absolute baseline y coordinate.
    pub baseline: f32,
    /// Graphics text style (font size in unzoomed CSS pixels).
    pub style: Arc<TextStyle>,
    /// False when `visibility: hidden` (or collapse) suppresses painting.
    pub visible: bool,
}

/// One find-in-page match in content coordinates.
#[derive(Clone, Debug, PartialEq)]
pub struct FindMatch {
    /// One or more rectangles (one per line/box fragment segment).
    pub rects: Vec<Rect>,
    /// DOM node of the first text fragment of the match.
    pub node: NodeId,
}

/// Find-in-page highlight overlay description.
#[derive(Clone, Debug, Default)]
pub struct FindHighlight {
    /// All matches for the current query.
    pub matches: Vec<FindMatch>,
    /// Index of the focused match (painted orange).
    pub current: Option<usize>,
}

/// A caret boundary in laid-out page text.
///
/// `fragment` indexes [`LayoutTree::text_fragments`] and `offset` is a
/// Unicode scalar-value offset within that fragment's rendered text (not a
/// byte offset).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TextPosition {
    /// Index into [`LayoutTree::text_fragments`].
    pub fragment: usize,
    /// Unicode scalar offset within the fragment text, clamped to its length.
    pub offset: usize,
}

/// A page text selection between two caret boundaries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TextSelection {
    /// Fixed end of the selection (where the drag started).
    pub anchor: TextPosition,
    /// Moving end of the selection (current drag position).
    pub focus: TextPosition,
}

/// Selected character range within one text fragment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelectionFragmentRange {
    /// Index into [`LayoutTree::text_fragments`].
    pub fragment: usize,
    /// Start Unicode scalar offset (inclusive).
    pub start: usize,
    /// End Unicode scalar offset (exclusive).
    pub end: usize,
}

/// Per-fragment selection overlay description consumed by layout painting.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SelectionHighlight {
    /// Selected ranges in fragment order.
    pub ranges: Vec<SelectionFragmentRange>,
}

/// Alignment requested by `Element.scrollIntoView()` on one axis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollAlign {
    /// Align the target's leading edge with the scrollport's leading edge.
    Start,
    /// Center the target within the scrollport.
    Center,
    /// Align the target's trailing edge with the scrollport's trailing edge.
    End,
    /// Scroll the minimum distance needed to make the target visible.
    Nearest,
}

impl ScrollAlign {
    /// Parse a `scrollIntoView` `block`/`inline` option value. Returns `None`
    /// for unrecognized values so callers can leave the axis unchanged.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "start" => Some(Self::Start),
            "center" => Some(Self::Center),
            "end" => Some(Self::End),
            "nearest" => Some(Self::Nearest),
            _ => None,
        }
    }
}

/// Resolved sticky-positioning metadata for one laid-out box.
#[derive(Clone, Debug, PartialEq)]
pub struct StickyBox {
    /// Internal layout box index.
    pub box_id: u32,
    /// DOM node of the sticky element.
    pub node: NodeId,
    /// Normal-flow border box in unzoomed content CSS pixels.
    pub rect: Rect,
    /// Containing block content box in unzoomed content CSS pixels.
    pub containing_rect: Rect,
    /// Resolved top/right/bottom/left insets (`None` when `auto`).
    pub insets: StickyInsets,
    /// `z-index` when specified.
    pub z_index: Option<i32>,
}

/// Result of applying a paint-only style update to a [`LayoutTree`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PaintOnlyUpdate {
    /// Styles were updated in place; tile invalidation can be limited to the
    /// old/new visual bounds (unzoomed content CSS px).
    Partial {
        old: Option<Rect>,
        new: Option<Rect>,
    },
    /// Styles were updated in place, but changed pixels cannot be bounded
    /// safely; the caller should reset cached tiles.
    Full,
    /// The update could not be applied safely; the caller must relayout.
    Unsupported,
}

/// Viewport context used when mapping layout boxes into visual content
/// coordinates (unzoomed CSS px, inner-scroll adjusted).
///
/// `scroll` is the document's page scroll offset in unzoomed CSS pixels.
/// `framed` marks layouts embedded in a `<frame>`/`<iframe>` viewport
/// (`PushViewport` scope), where the rasterizer resolves viewport-anchored
/// sticky/fixed offsets from the frame's own viewport scroll state instead of
/// the accumulated ancestor transform.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VisualViewport {
    /// Page scroll offset in unzoomed CSS pixels.
    pub scroll: Point,
    /// Whether this layout is embedded in a child frame viewport.
    pub framed: bool,
}

impl VisualViewport {
    /// Viewport context for the root document layout.
    pub fn root(scroll: Point) -> Self {
        Self {
            scroll,
            framed: false,
        }
    }

    /// Viewport context for a child frame document layout.
    pub fn frame(scroll: Point) -> Self {
        Self {
            scroll,
            framed: true,
        }
    }
}

/// Result of a full layout pass: box arena, text fragments and geometry.
#[derive(Clone, Debug)]
pub struct LayoutTree {
    pub(crate) boxes: Vec<boxtree::LayoutBox>,
    pub(crate) fragments: Vec<TextFragment>,
    pub(crate) root: BoxId,
    pub(crate) viewport: Size,
    pub(crate) logical_viewport: Size,
    pub(crate) zoom: f32,
    pub(crate) content_size: Size,
    pub(crate) capped: bool,
    /// Whether the tree contains sticky or fixed boxes painted as overlays.
    pub(crate) has_overlay: bool,
    /// Whether any laid-out box has a CSS transform.
    pub(crate) has_transforms: bool,
    /// Whether [`LayoutTree::scrollbar_snapshot`] has any scrollbars or frame
    /// viewports to resolve. When false the snapshot is empty and O(1).
    pub(crate) has_scroll_snapshot: bool,
    /// Unique identity of this layout pass, used by engine-side caches to
    /// detect layout rebuilds/resizes/zooms without interior mutability.
    pub(crate) layout_epoch: u64,
    /// Monotonic revision incremented whenever inner scroll offsets (and thus
    /// `fragment_scroll_shifts`) change; keys scrollbar and text-hit caches.
    pub(crate) scroll_revision: u64,
    /// Current inner scroll offsets keyed by scroll container DOM node.
    pub(crate) scroll_offsets: FxHashMap<NodeId, Point>,
    /// Maximum inner scroll offset per `overflow: auto/scroll` container.
    pub(crate) scroll_extents: FxHashMap<NodeId, Point>,
    /// Accumulated ancestor inner-scroll translation per layout box.
    pub(crate) box_scroll_shifts: Vec<Point>,
    /// Accumulated ancestor inner-scroll translation per text fragment.
    pub(crate) fragment_scroll_shifts: Vec<Point>,
    /// Dense O(1) lookup from `NodeId` to its primary laid-out `BoxId`
    /// (`u32::MAX` when absent).
    pub(crate) node_to_primary_box: Vec<u32>,
    /// Overflow/secondary laid-out boxes keyed by `NodeId`.
    pub(crate) node_extra_boxes: FxHashMap<NodeId, Vec<BoxId>>,
    /// Lazily cached text-selection model shared across drag/copy queries.
    pub(crate) selection_model: std::sync::OnceLock<inspect::SelectionModel>,
    /// Lazily cached spatial index for nearest-text-fragment hit testing,
    /// keyed by [`LayoutTree::scroll_revision`].
    pub(crate) text_hit_index: RefCell<Option<inspect::TextHitIndex>>,
}

impl LayoutTree {
    /// Run layout for `dom` and `styles`.
    ///
    /// Never panics for degenerate input: empty/detached DOMs produce an empty
    /// tree, the viewport is clamped to at least 1x1, and box creation is
    /// capped at [`boxtree::MAX_BOXES`] boxes.
    pub fn layout(
        dom: &DomTree,
        styles: &StyleTree,
        ctx: &LayoutContext,
        text: &mut TextEngine,
        images: &dyn ImageResolver,
    ) -> LayoutTree {
        let zoom = ctx.effective_zoom();
        let logical = ctx.effective_viewport();
        let layout_w = (logical.width / zoom).max(1.0);
        let layout_h = (logical.height / zoom).max(1.0);
        let viewport = Size::new(layout_w, layout_h);

        let mut builder = boxtree::BoxTreeBuilder::new(dom, styles);
        let root = builder.build_document();
        let capped = builder.capped;
        // Resolve CSS background URL layers once per box before painting.
        for b in &mut builder.boxes {
            if !b.style.box_model.background_layers.is_empty() {
                b.background_images = b
                    .style
                    .box_model
                    .background_layers
                    .iter()
                    .map(|layer| match layer {
                        browser_css::BackgroundImage::Url { url, base } => images
                            .background_image(b.node, url, base.as_deref())
                            .map(|(id, size)| boxtree::ImageInfo { id, size }),
                        browser_css::BackgroundImage::Gradient(_) => None,
                    })
                    .collect();
            }
            if !b.style.box_model.mask_layers.is_empty() {
                b.mask_images = b
                    .style
                    .box_model
                    .mask_layers
                    .iter()
                    .map(|layer| match layer {
                        browser_css::BackgroundImage::Url { url, base } => images
                            .mask_image(b.node, url, base.as_deref())
                            .map(|(id, size)| boxtree::ImageInfo { id, size }),
                        browser_css::BackgroundImage::Gradient(_) => None,
                    })
                    .collect();
            }
        }
        let mut state = LayoutState {
            dom,
            text,
            images,
            boxes: builder.boxes,
            fragments: Vec::new(),
            viewport_w: layout_w,
            viewport_h: layout_h,
            pending_abs: Vec::new(),
            pending_fixed: Vec::new(),
            depth: 0,
            capped,
            auto_height_cache: FxHashMap::default(),
        };
        state.layout_document(root);
        let mut tree = state.finish(root, viewport, logical, zoom);
        tree.capped = capped;
        tree
    }

    /// Create an empty layout tree for a placeholder document (no boxes).
    ///
    /// Used when a child browsing context must exist (for example
    /// `iframe.contentWindow` immediately after insertion) before its first
    /// real layout pass.
    pub fn empty(viewport: Size) -> LayoutTree {
        let width = if viewport.width.is_finite() {
            viewport.width.max(1.0)
        } else {
            1.0
        };
        let height = if viewport.height.is_finite() {
            viewport.height.max(1.0)
        } else {
            1.0
        };
        let size = Size::new(width, height);
        LayoutTree {
            boxes: Vec::new(),
            fragments: Vec::new(),
            root: 0,
            viewport: size,
            logical_viewport: size,
            zoom: 1.0,
            content_size: Size::ZERO,
            capped: false,
            has_overlay: false,
            has_transforms: false,
            has_scroll_snapshot: false,
            layout_epoch: state::NEXT_LAYOUT_EPOCH
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            scroll_revision: 0,
            scroll_offsets: FxHashMap::default(),
            scroll_extents: FxHashMap::default(),
            box_scroll_shifts: Vec::new(),
            fragment_scroll_shifts: Vec::new(),
            node_to_primary_box: Vec::new(),
            node_extra_boxes: FxHashMap::default(),
            selection_model: std::sync::OnceLock::new(),
            text_hit_index: std::cell::RefCell::new(None),
        }
    }

    /// Layout viewport in unzoomed CSS pixels (`ctx.viewport / zoom`).
    pub fn viewport(&self) -> Size {
        self.viewport
    }

    /// Unique identity of this layout pass (changes on every rebuild/resize/zoom).
    pub fn layout_epoch(&self) -> u64 {
        self.layout_epoch
    }

    /// Monotonic revision of inner scroll offsets; changes whenever
    /// [`LayoutTree::set_inner_scroll_offset`] or
    /// [`LayoutTree::set_inner_scroll_offsets`] updates offsets.
    pub fn scroll_state_revision(&self) -> u64 {
        self.scroll_revision
    }

    /// Whether any scrollbars or embedded frame viewports can exist.
    pub fn has_scroll_snapshot(&self) -> bool {
        self.has_scroll_snapshot
    }

    /// Logical viewport as supplied in [`LayoutContext::viewport`].
    pub fn logical_viewport(&self) -> Size {
        self.logical_viewport
    }

    /// Zoom factor used by this layout pass.
    pub fn zoom(&self) -> f32 {
        self.zoom
    }

    /// Actual laid-out content bounds in unzoomed CSS pixels.
    ///
    /// The engine computes `max_scroll = max(0, content_size - viewport())`.
    pub fn content_size(&self) -> Size {
        self.content_size
    }

    /// Maximum inner scroll offset for a scroll container (`overflow: auto` /
    /// `overflow: scroll`) in unzoomed CSS pixels, or `None` when `node` is
    /// not a laid-out scroll container.
    pub fn max_inner_scroll(&self, node: NodeId) -> Option<Point> {
        self.scroll_extents.get(&node).copied()
    }

    /// Current inner scroll offset for `node` in unzoomed CSS pixels.
    pub fn inner_scroll(&self, node: NodeId) -> Point {
        self.scroll_offsets
            .get(&node)
            .copied()
            .map(sanitize_scroll_point)
            .unwrap_or(Point::ZERO)
    }

    /// Total inner scroll translation applied to `node` by its scroll
    /// container ancestors (excluding `node`'s own scroll offset).
    ///
    /// Subtracting this from [`LayoutTree::node_rect`] yields the node's
    /// visual position in root content coordinates before page scroll.
    pub fn node_scroll_shift(&self, node: NodeId) -> Point {
        let Some(box_id) = self.primary_box_for_node(node) else {
            return Point::ZERO;
        };
        self.box_scroll_shifts
            .get(box_id as usize)
            .copied()
            .map(sanitize_scroll_point)
            .unwrap_or(Point::ZERO)
    }

    /// Set the inner scroll offset for `node`, clamping to its scrollable
    /// overflow extent. Non-scrollable nodes are ignored.
    ///
    /// Only the scroll container's descendants are updated (their accumulated
    /// inner-scroll shifts change by the offset delta); the full-tree walk is
    /// reserved for [`LayoutTree::set_inner_scroll_offsets`].
    pub fn set_inner_scroll_offset(&mut self, node: NodeId, offset: Point) {
        let offset = sanitize_scroll_point(offset);
        let Some(max) = self.scroll_extents.get(&node).copied() else {
            return;
        };
        let clamped = Point::new(offset.x.clamp(0.0, max.x), offset.y.clamp(0.0, max.y));
        let old = self.inner_scroll(node);
        if clamped == Point::ZERO {
            self.scroll_offsets.remove(&node);
        } else {
            self.scroll_offsets.insert(node, clamped);
        }
        let delta = Point::new(clamped.x - old.x, clamped.y - old.y);
        if delta.x != 0.0 || delta.y != 0.0 {
            self.apply_inner_scroll_delta(node, delta);
        }
        self.scroll_revision = self.scroll_revision.wrapping_add(1);
    }

    /// Replace all inner scroll offsets, keeping only laid-out scroll
    /// containers and clamping each to its scrollable overflow extent.
    pub fn set_inner_scroll_offsets(&mut self, offsets: &FxHashMap<NodeId, Point>) {
        let mut next: FxHashMap<NodeId, Point> = FxHashMap::default();
        for (&node, &offset) in offsets {
            let Some(max) = self.scroll_extents.get(&node).copied() else {
                continue;
            };
            let offset = sanitize_scroll_point(offset);
            let clamped = Point::new(offset.x.clamp(0.0, max.x), offset.y.clamp(0.0, max.y));
            if clamped != Point::ZERO {
                next.insert(node, clamped);
            }
        }
        self.scroll_offsets = next;
        self.recompute_scroll_shifts();
    }

    /// Compute clamped inner scroll offsets for the scroll containers
    /// enclosing `node` that would bring `rect` (in layout/content
    /// coordinates) into view. Returns the changed `(node, offset)` pairs and
    /// the resulting visual rect after applying all container offsets.
    ///
    /// Containers that already show `rect` keep their current offset. The
    /// result is deterministic and does not mutate the tree; callers apply
    /// the returned offsets with [`LayoutTree::set_inner_scroll_offset`].
    pub fn scroll_offsets_to_reveal(
        &self,
        node: NodeId,
        rect: Rect,
    ) -> (Vec<(NodeId, Point)>, Rect) {
        self.scroll_offsets_to_reveal_with(
            node,
            rect,
            Some(ScrollAlign::Nearest),
            Some(ScrollAlign::Nearest),
        )
    }

    /// Compute clamped inner scroll offsets for the scroll containers
    /// enclosing `node` using the requested per-axis alignment.
    ///
    /// `block` controls the vertical axis and `inline` the horizontal axis;
    /// `None` leaves that axis unchanged. Containers that already satisfy the
    /// requested alignment keep their current offset. The result is
    /// deterministic and does not mutate the tree; callers apply the returned
    /// offsets with [`LayoutTree::set_inner_scroll_offset`].
    pub fn scroll_offsets_to_reveal_with(
        &self,
        node: NodeId,
        rect: Rect,
        block: Option<ScrollAlign>,
        inline: Option<ScrollAlign>,
    ) -> (Vec<(NodeId, Point)>, Rect) {
        if !rect.x.is_finite()
            || !rect.y.is_finite()
            || !rect.width.is_finite()
            || !rect.height.is_finite()
        {
            return (Vec::new(), rect);
        }
        let chain = self.scroll_chain_with_nodes(node);
        let mut effective = rect;
        let mut updates = Vec::new();
        for (container, pad, offset) in chain.iter().rev() {
            if *container == node {
                continue;
            }
            let Some(max) = self.scroll_extents.get(container).copied() else {
                continue;
            };
            let next_x = match inline {
                Some(ScrollAlign::Start) => effective.x - pad.x,
                Some(ScrollAlign::Center) => {
                    effective.x + effective.width / 2.0 - (pad.x + pad.width / 2.0)
                }
                Some(ScrollAlign::End) => effective.right() - pad.right(),
                Some(ScrollAlign::Nearest) => {
                    if effective.x < pad.x + offset.x {
                        effective.x - pad.x
                    } else if effective.right() > pad.right() + offset.x {
                        effective.right() - pad.right()
                    } else {
                        offset.x
                    }
                }
                None => offset.x,
            };
            let next_y = match block {
                Some(ScrollAlign::Start) => effective.y - pad.y,
                Some(ScrollAlign::Center) => {
                    effective.y + effective.height / 2.0 - (pad.y + pad.height / 2.0)
                }
                Some(ScrollAlign::End) => effective.bottom() - pad.bottom(),
                Some(ScrollAlign::Nearest) => {
                    if effective.y < pad.y + offset.y {
                        effective.y - pad.y
                    } else if effective.bottom() > pad.bottom() + offset.y {
                        effective.bottom() - pad.bottom()
                    } else {
                        offset.y
                    }
                }
                None => offset.y,
            };
            let next = Point::new(next_x.clamp(0.0, max.x), next_y.clamp(0.0, max.y));
            effective = Rect::new(
                effective.x - next.x,
                effective.y - next.y,
                effective.width,
                effective.height,
            );
            if next != *offset {
                updates.push((*container, next));
            }
        }
        updates.reverse();
        (updates, effective)
    }

    /// Nearest-first chain of scroll container ancestors of `node`, including
    /// `node` itself when it is a scroll container.
    pub fn scrollable_ancestors(&self, node: NodeId) -> Vec<NodeId> {
        let Some(start) = self.primary_box_for_node(node) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut current = Some(start);
        let mut guard = 0usize;
        while let Some(id) = current {
            guard += 1;
            if guard > 2048 {
                break;
            }
            let Some(b) = self.boxes.get(id as usize) else {
                break;
            };
            if b.laid_out
                && b.is_scroll_container()
                && self.scroll_extents.contains_key(&b.node)
                && out.last().copied() != Some(b.node)
            {
                out.push(b.node);
            }
            current = b.parent;
        }
        out
    }

    /// Visual (inner-scroll-adjusted) rectangle of a laid-out text fragment in
    /// root content coordinates before page scroll.
    pub fn text_fragment_rect(&self, index: usize) -> Option<Rect> {
        let fragment = self.fragments.get(index)?;
        let shift = self
            .fragment_scroll_shifts
            .get(index)
            .copied()
            .unwrap_or(Point::ZERO);
        Some(Rect::new(
            fragment.rect.x - shift.x,
            fragment.rect.y - shift.y,
            fragment.rect.width,
            fragment.rect.height,
        ))
    }

    /// Whether any visible text fragment contains `content_point` after
    /// accounting for inner scroll offsets.
    pub fn text_fragment_at_content(&self, content_point: Point) -> bool {
        if !content_point.x.is_finite() || !content_point.y.is_finite() {
            return false;
        }
        self.fragments.iter().enumerate().any(|(index, fragment)| {
            if !fragment.visible || fragment.text.is_empty() {
                return false;
            }
            let shift = self
                .fragment_scroll_shifts
                .get(index)
                .copied()
                .unwrap_or(Point::ZERO);
            let rect = Rect::new(
                fragment.rect.x - shift.x,
                fragment.rect.y - shift.y,
                fragment.rect.width,
                fragment.rect.height,
            );
            rect.contains(content_point)
        })
    }

    /// Whether any laid-out box is sticky or fixed and must be painted as a
    /// viewport-anchored overlay rather than baked into content tiles.
    pub fn has_overlay(&self) -> bool {
        self.has_overlay
    }

    /// Whether any laid-out box has a CSS transform.
    pub fn has_transforms(&self) -> bool {
        self.has_transforms
    }

    /// Resolved sticky metadata for every laid-out sticky box.
    ///
    /// `rect` is the normal-flow border box (no static inset translation);
    /// paint and hit testing apply the clamped offset for the current scroll.
    pub fn sticky_boxes(&self) -> Vec<StickyBox> {
        let mut out = Vec::new();
        for (idx, b) in self.boxes.iter().enumerate() {
            if !b.laid_out {
                continue;
            }
            let Some(info) = &b.sticky else {
                continue;
            };
            out.push(StickyBox {
                box_id: idx as u32,
                node: b.node,
                rect: b.rect,
                containing_rect: self.sticky_containing_rect(info),
                insets: info.insets,
                z_index: b.style.z_index(),
            });
        }
        out
    }

    /// Bottom edge (unzoomed CSS px) of sticky elements pinned to the top that
    /// span nearly the full viewport width (typically a site header).
    ///
    /// Used to offset anchor/fragment scrolls so targets land below the header.
    pub fn sticky_top_extent(&self) -> f32 {
        let mut extent = 0.0f32;
        for b in &self.boxes {
            if !b.laid_out {
                continue;
            }
            let Some(info) = &b.sticky else {
                continue;
            };
            let Some(top) = info.insets.top else {
                continue;
            };
            if b.rect.width < self.viewport.width * 0.9 {
                continue;
            }
            let bottom = top + b.rect.height;
            if bottom.is_finite() && bottom > extent {
                extent = bottom;
            }
        }
        extent.clamp(0.0, self.viewport.height.max(0.0))
    }

    /// Containing block content box for a sticky box in unzoomed CSS px.
    pub(crate) fn sticky_containing_rect(&self, info: &boxtree::StickyInfo) -> Rect {
        let fallback = Rect::new(0.0, 0.0, self.viewport.width, self.viewport.height);
        match info
            .containing_box
            .and_then(|id| self.boxes.get(id as usize))
        {
            Some(cb) => cb.content_rect(),
            None => fallback,
        }
    }

    /// Whether the box cap was reached while building the tree.
    pub fn capped(&self) -> bool {
        self.capped
    }

    /// Number of layout boxes (including text and anonymous boxes).
    pub fn box_count(&self) -> usize {
        self.boxes.len()
    }

    /// All laid-out text fragments in document order.
    pub fn text_fragments(&self) -> &[TextFragment] {
        &self.fragments
    }

    /// Primary border-box rectangle of a DOM node in unzoomed content CSS px.
    ///
    /// For elements with multiple inline fragments the union is returned; for
    /// text nodes the union of the node's text fragments is returned.
    pub fn node_rect(&self, node: NodeId) -> Option<Rect> {
        self.node_rect_inner(node, RectKind::Border)
    }

    /// Border-box rectangle(s) for an inline element (all line fragments).
    pub fn node_fragments(&self, node: NodeId) -> Vec<Rect> {
        if let Some(id) = self.primary_box_for_node(node)
            && let Some(b) = self.boxes.get(id as usize)
            && b.kind == boxtree::BoxKind::Element
        {
            if !b.inline_fragments.is_empty() {
                return b.inline_fragments.clone();
            }
            return vec![b.rect];
        }
        if let Some(extras) = self.node_extra_boxes.get(&node) {
            for &id in extras {
                if let Some(b) = self.boxes.get(id as usize)
                    && b.kind == boxtree::BoxKind::Element
                {
                    if !b.inline_fragments.is_empty() {
                        return b.inline_fragments.clone();
                    }
                    return vec![b.rect];
                }
            }
        }
        Vec::new()
    }

    /// Convenience alias for [`LayoutTree::node_rect`] (border box).
    pub fn node_border_rect(&self, node: NodeId) -> Option<Rect> {
        self.node_rect_inner(node, RectKind::Border)
    }

    /// Content-box rectangle of a node.
    pub fn node_content_rect(&self, node: NodeId) -> Option<Rect> {
        self.node_rect_inner(node, RectKind::Content)
    }

    fn node_rect_inner(&self, node: NodeId, kind: RectKind) -> Option<Rect> {
        let mut out: Option<Rect> = None;
        let mut found = false;
        let primary = self
            .node_to_primary_box
            .get(node.0 as usize)
            .copied()
            .filter(|&id| id != u32::MAX);
        let extras = self
            .node_extra_boxes
            .get(&node)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        for id in primary.into_iter().chain(extras.iter().copied()) {
            let Some(b) = self.boxes.get(id as usize) else {
                continue;
            };
            if !b.laid_out {
                continue;
            }
            // Prefer the primary element box over anonymous wrappers.
            if found && b.kind != boxtree::BoxKind::Element && b.kind != boxtree::BoxKind::Text {
                continue;
            }
            let rect = match kind {
                RectKind::Border => b.rect,
                RectKind::Content => b.content_rect(),
            };
            if b.kind == boxtree::BoxKind::Element && !b.inline_fragments.is_empty() {
                let mut u: Option<Rect> = None;
                for f in &b.inline_fragments {
                    u = Some(match u {
                        Some(prev) => prev.union(*f),
                        None => *f,
                    });
                }
                if let Some(u) = u {
                    out = Some(match out {
                        Some(prev) => prev.union(u),
                        None => u,
                    });
                    found = true;
                }
                continue;
            }
            if b.kind == boxtree::BoxKind::Text {
                // Union of text fragments for the text box via its index list.
                let mut u: Option<Rect> = None;
                for &fi in &b.frag_indices {
                    if let Some(f) = self.fragments.get(fi) {
                        u = Some(match u {
                            Some(prev) => prev.union(f.rect),
                            None => f.rect,
                        });
                    }
                }
                if let Some(u) = u {
                    out = Some(match out {
                        Some(prev) => prev.union(u),
                        None => u,
                    });
                    found = true;
                }
                continue;
            }
            out = Some(match out {
                Some(prev) => prev.union(rect),
                None => rect,
            });
            found = true;
        }
        out
    }

    /// Compute a scroll offset that brings `node` into view.
    ///
    /// `viewport` is the layout viewport in unzoomed CSS pixels; the returned
    /// scroll offset is in unzoomed content CSS pixels and is never negative.
    pub fn scroll_into_view(&self, node: NodeId, viewport: Size, scroll: Point) -> Point {
        let Some(rect) = self.node_rect(node) else {
            return Point::new(scroll.x.max(0.0), scroll.y.max(0.0));
        };
        let vw = if viewport.width.is_finite() {
            viewport.width.max(1.0)
        } else {
            1.0
        };
        let vh = if viewport.height.is_finite() {
            viewport.height.max(1.0)
        } else {
            1.0
        };
        let max_x = (self.content_size.width - vw).max(0.0);
        let max_y = (self.content_size.height - vh).max(0.0);
        let mut sx = if scroll.x.is_finite() {
            scroll.x.max(0.0)
        } else {
            0.0
        };
        let mut sy = if scroll.y.is_finite() {
            scroll.y.max(0.0)
        } else {
            0.0
        };
        if rect.x < sx {
            sx = rect.x;
        } else if rect.right() > sx + vw {
            sx = rect.right() - vw;
        }
        if rect.y < sy {
            sy = rect.y;
        } else if rect.bottom() > sy + vh {
            sy = rect.bottom() - vh;
        }
        Point::new(sx.clamp(0.0, max_x.max(0.0)), sy.clamp(0.0, max_y.max(0.0)))
    }

    /// Update laid-out box/text/marker styles from `styles` after a paint-only
    /// style change without re-running layout.
    ///
    /// `changed_nodes` lists DOM nodes whose computed style changed; their
    /// visual bounds (plus affected text fragments, shadow/outline extents,
    /// and transformed subtree bounds) are accumulated into old/new
    /// invalidation rectangles in root visual content coordinates. CSS
    /// transforms, sticky/fixed translations (resolved from `viewport`) and
    /// inner-scroll translations are mapped through ancestor transforms.
    /// Returns [`PaintOnlyUpdate::Unsupported`] (without modifying the tree)
    /// when a styled box has no matching style. Returns
    /// [`PaintOnlyUpdate::Full`] when changed pixels cannot be bounded safely:
    /// html/body canvas changes, oversized subtrees, or invalid geometry.
    pub fn update_styles_paint_only(
        &mut self,
        dom: &DomTree,
        styles: &StyleTree,
        changed_nodes: &[NodeId],
        viewport: VisualViewport,
        images: &dyn ImageResolver,
    ) -> PaintOnlyUpdate {
        // Validate first so a rejected update leaves the tree untouched.
        for b in &self.boxes {
            if !b.laid_out {
                continue;
            }
            let new_style = match b.kind {
                boxtree::BoxKind::Element => styles.get(b.node),
                boxtree::BoxKind::Pseudo(pe) => styles.get_pseudo(b.node, pe),
                boxtree::BoxKind::Text | boxtree::BoxKind::Anonymous => continue,
            };
            if new_style.is_none() {
                return PaintOnlyUpdate::Unsupported;
            }
        }
        let changed: FxHashSet<NodeId> = changed_nodes.iter().copied().collect();
        let new_lookup = Some((styles, &changed));
        let mut full_bounds = false;
        let mut old_union: Option<Rect> = None;
        let mut new_union: Option<Rect> = None;
        // Accumulate old/new paint bounds before mutating box styles.
        for (idx, b) in self.boxes.iter().enumerate() {
            if !b.laid_out || !changed.contains(&b.node) {
                continue;
            }
            let new_style = match b.kind {
                boxtree::BoxKind::Element => styles.get(b.node),
                boxtree::BoxKind::Pseudo(pe) => styles.get_pseudo(b.node, pe),
                boxtree::BoxKind::Text | boxtree::BoxKind::Anonymous => continue,
            };
            let Some(new_style) = new_style else {
                continue;
            };
            if Arc::ptr_eq(&b.style, new_style) {
                continue;
            }
            if is_canvas_box(b) {
                full_bounds = true;
                continue;
            }
            let old_tm = crate::util::transform_matrix(&b.style, b.rect);
            let new_tm = crate::util::transform_matrix(new_style, b.rect);
            let transform_changed = old_tm != new_tm;
            let opacity_z_changed = b.style.opacity() != new_style.opacity()
                || b.style.z_index() != new_style.z_index();
            if transform_changed || opacity_z_changed {
                // A transform change moves the whole subtree; opacity and
                // z-index changes alter compositing/stacking for the whole
                // subtree without changing layout. Bound the invalidation to
                // every box, text fragment and marker in that subtree (mapped
                // through transforms and inner scroll).
                match (
                    self.subtree_visual_bounds(idx, None, viewport),
                    self.subtree_visual_bounds(idx, new_lookup, viewport),
                ) {
                    (Some(old_sub), Some(new_sub)) => {
                        old_union = Some(union_rect(old_union, old_sub));
                        new_union = Some(union_rect(new_union, new_sub));
                    }
                    _ => full_bounds = true,
                }
                if transform_changed {
                    continue;
                }
            }
            let (Some(old_m), Some(new_m)) = (
                box_visual_matrix(self, idx, None, viewport),
                box_visual_matrix(self, idx, new_lookup, viewport),
            ) else {
                full_bounds = true;
                continue;
            };
            let fragments: &[Rect] = if !b.inline_fragments.is_empty() {
                &b.inline_fragments
            } else {
                std::slice::from_ref(&b.rect)
            };
            let mut ok = true;
            for rect in fragments {
                if rect.width <= 0.0 || rect.height <= 0.0 {
                    continue;
                }
                let old_bounds = old_m.transform_rect(box_paint_bounds(*rect, &b.style));
                let new_bounds = new_m.transform_rect(box_paint_bounds(*rect, new_style));
                if !rect_is_usable(old_bounds) || !rect_is_usable(new_bounds) {
                    ok = false;
                    break;
                }
                old_union = Some(union_rect(old_union, old_bounds));
                new_union = Some(union_rect(new_union, new_bounds));
            }
            if let Some(marker) = &b.marker {
                let local = expand_rect(marker.rect, 2.0);
                let old_bounds = old_m.transform_rect(local);
                let new_bounds = new_m.transform_rect(local);
                if !rect_is_usable(old_bounds) || !rect_is_usable(new_bounds) {
                    full_bounds = true;
                } else {
                    old_union = Some(union_rect(old_union, old_bounds));
                    new_union = Some(union_rect(new_union, new_bounds));
                }
            }
            if !ok {
                full_bounds = true;
            }
        }
        let mut changed_boxes: Vec<usize> = Vec::new();
        for (idx, b) in self.boxes.iter_mut().enumerate() {
            let new_style = match b.kind {
                boxtree::BoxKind::Element => styles.get(b.node).cloned(),
                boxtree::BoxKind::Pseudo(pe) => styles.get_pseudo(b.node, pe).cloned(),
                boxtree::BoxKind::Text | boxtree::BoxKind::Anonymous => None,
            };
            let Some(new_style) = new_style else {
                continue;
            };
            if Arc::ptr_eq(&b.style, &new_style) {
                continue;
            }
            b.style = new_style;
            b.background_images = b
                .style
                .box_model
                .background_layers
                .iter()
                .map(|layer| match layer {
                    browser_css::BackgroundImage::Url { url, base } => images
                        .background_image(b.node, url, base.as_deref())
                        .map(|(id, size)| boxtree::ImageInfo { id, size }),
                    browser_css::BackgroundImage::Gradient(_) => None,
                })
                .collect();
            b.mask_images = b
                .style
                .box_model
                .mask_layers
                .iter()
                .map(|layer| match layer {
                    browser_css::BackgroundImage::Url { url, base } => images
                        .mask_image(b.node, url, base.as_deref())
                        .map(|(id, size)| boxtree::ImageInfo { id, size }),
                    browser_css::BackgroundImage::Gradient(_) => None,
                })
                .collect();
            if b.marker.is_some()
                && let Some(marker) = b.marker.as_mut()
            {
                marker.style = Arc::new(crate::util::gfx_text_style(&b.style));
            }
            changed_boxes.push(idx);
        }
        // Text boxes inherit paint properties (color, text-decoration,
        // visibility) from the nearest element/pseudo ancestor box; refresh
        // their computed style and text fragments after element styles update.
        let mut text_updates: Vec<(usize, Arc<browser_css::ComputedStyle>)> = Vec::new();
        for (idx, b) in self.boxes.iter().enumerate() {
            if !b.laid_out || b.kind != boxtree::BoxKind::Text {
                continue;
            }
            let mut current = b.parent;
            let mut guard = 0usize;
            let mut inherited = None;
            let mut pseudo_parent = false;
            while let Some(parent_id) = current {
                guard += 1;
                if guard > 2048 {
                    break;
                }
                let Some(parent) = self.boxes.get(parent_id as usize) else {
                    break;
                };
                if let boxtree::BoxKind::Pseudo(_) = parent.kind {
                    inherited = Some(Arc::clone(&parent.style.inherited));
                    pseudo_parent = true;
                    break;
                }
                if parent.kind == boxtree::BoxKind::Element {
                    inherited = Some(Arc::clone(&parent.style.inherited));
                    break;
                }
                current = parent.parent;
            }
            // Prefer the DOM parent element's computed style: it also covers
            // `display: contents` wrappers, which have no box of their own.
            if !pseudo_parent {
                let mut node = b.node;
                for _ in 0..64 {
                    let Some(parent) = dom.parent(node) else {
                        break;
                    };
                    if parent == NodeId::ROOT {
                        break;
                    }
                    if let Some(style) = styles.get(parent) {
                        inherited = Some(Arc::clone(&style.inherited));
                        break;
                    }
                    node = parent;
                }
            }
            let Some(inherited) = inherited else {
                continue;
            };
            if Arc::ptr_eq(&b.style.inherited, &inherited) {
                continue;
            }
            let style = Arc::new(browser_css::ComputedStyle {
                inherited,
                box_model: Arc::clone(&b.style.box_model),
                flex: Arc::clone(&b.style.flex),
                grid: Arc::clone(&b.style.grid),
                pseudo: b.style.pseudo,
            });
            let matrix = box_visual_matrix(self, idx, None, viewport);
            for &fi in &b.frag_indices {
                let Some(fragment) = self.fragments.get(fi) else {
                    full_bounds = true;
                    continue;
                };
                if fragment.rect.width <= 0.0 || fragment.rect.height <= 0.0 {
                    continue;
                }
                let Some(matrix) = matrix else {
                    full_bounds = true;
                    continue;
                };
                let bounds = matrix.transform_rect(expand_rect(fragment.rect, 2.0));
                if !rect_is_usable(bounds) {
                    full_bounds = true;
                    continue;
                }
                old_union = Some(union_rect(old_union, bounds));
                new_union = Some(union_rect(new_union, bounds));
            }
            text_updates.push((idx, style));
        }
        for (idx, style) in text_updates {
            let Some(b) = self.boxes.get_mut(idx) else {
                continue;
            };
            b.style = style;
            let gfx_style = Arc::new(crate::util::gfx_text_style(&b.style));
            let visible = matches!(b.style.visibility(), browser_css::Visibility::Visible);
            for &fi in &b.frag_indices {
                if let Some(fragment) = self.fragments.get_mut(fi) {
                    fragment.style = Arc::clone(&gfx_style);
                    fragment.visible = visible;
                }
            }
            changed_boxes.push(idx);
        }
        if !changed_boxes.is_empty() {
            self.has_transforms = self
                .boxes
                .iter()
                .any(|b| b.laid_out && b.style.has_transform());
        }
        if full_bounds {
            PaintOnlyUpdate::Full
        } else {
            PaintOnlyUpdate::Partial {
                old: old_union,
                new: new_union,
            }
        }
    }

    /// Build a display list in CSS 2.1 stacking order for this layout.
    pub fn build_display_list(
        &self,
        dom: &DomTree,
        styles: &StyleTree,
        highlight: Option<&FindHighlight>,
    ) -> DisplayList {
        paint::build_display_list(self, dom, styles, highlight, None)
    }

    /// Build a display list with both find-in-page and text-selection overlays.
    pub fn build_display_list_with_selection(
        &self,
        dom: &DomTree,
        styles: &StyleTree,
        highlight: Option<&FindHighlight>,
        selection: Option<&SelectionHighlight>,
    ) -> DisplayList {
        paint::build_display_list(self, dom, styles, highlight, selection)
    }

    /// Build a display list without selection highlights (safe to keep cached
    /// while text selection drags).
    pub fn build_display_list_static(
        &self,
        dom: &DomTree,
        styles: &StyleTree,
        highlight: Option<&FindHighlight>,
    ) -> DisplayList {
        paint::build_display_list(self, dom, styles, highlight, None)
    }

    /// Build an overlay-only display list containing text-selection highlight
    /// rectangles for `selection`.
    pub fn build_selection_overlay_display_list(
        &self,
        selection: &SelectionHighlight,
    ) -> DisplayList {
        paint::build_selection_overlay_display_list(self, selection)
    }

    /// Hit test a viewport point against laid-out text and return the nearest
    /// caret boundary.
    ///
    /// `viewport_point` is in logical (post-zoom) pixels relative to the
    /// viewport; `scroll` is the unzoomed content scroll offset.
    pub fn text_position_at(&self, viewport_point: Point, scroll: Point) -> Option<TextPosition> {
        inspect::text_position_at(self, viewport_point, scroll)
    }

    /// Hit test an unzoomed content-space point against laid-out text.
    pub fn text_position_at_content(&self, content_point: Point) -> Option<TextPosition> {
        inspect::text_position_at_content(self, content_point)
    }

    /// Selected character ranges for `anchor..focus`, in document order.
    pub fn selection_fragments(
        &self,
        anchor: TextPosition,
        focus: TextPosition,
    ) -> Vec<SelectionFragmentRange> {
        inspect::selection_fragments(self, anchor, focus)
    }

    /// One rectangle per selected fragment segment in unzoomed content CSS px.
    pub fn selection_rects(&self, anchor: TextPosition, focus: TextPosition) -> Vec<Rect> {
        inspect::selection_rects(self, anchor, focus)
    }

    /// Selected rendered text between `anchor` and `focus`.
    ///
    /// Line and block boundaries are separated by `\n`.
    pub fn selection_text(&self, anchor: TextPosition, focus: TextPosition) -> String {
        inspect::selection_text(self, anchor, focus)
    }

    /// Build a selection highlight description for painting.
    pub fn selection_highlight(&self, selection: TextSelection) -> Option<SelectionHighlight> {
        let ranges = self.selection_fragments(selection.anchor, selection.focus);
        if ranges.is_empty() {
            None
        } else {
            Some(SelectionHighlight { ranges })
        }
    }

    /// Selection covering all visible laid-out text, if any.
    pub fn select_all_text(&self) -> Option<TextSelection> {
        inspect::select_all_text(self)
    }

    /// Hit test a viewport point against laid-out boxes.
    ///
    /// `viewport_point` is in logical (post-zoom) pixels relative to the
    /// viewport top-left; `scroll` is the scroll offset in unzoomed content
    /// CSS pixels. Returns the deepest hit DOM node (text hits map to the
    /// nearest element ancestor).
    pub fn hit_test(&self, viewport_point: Point, scroll: Point) -> Option<NodeId> {
        inspect::hit_test(self, viewport_point, scroll)
    }

    /// Map a root viewport point (logical post-zoom pixels) into the content
    /// box local coordinates (unzoomed CSS px, origin at the child viewport
    /// top-left) of a `<frame>`/`<iframe>` element.
    ///
    /// Accounts for ancestor transforms, clips, sticky and fixed translations.
    /// Returns `None` when the node has no laid-out frame box or the point is
    /// clipped out by an ancestor.
    pub fn frame_local_point(
        &self,
        node: NodeId,
        viewport_point: Point,
        scroll: Point,
    ) -> Option<Point> {
        inspect::frame_local_point(self, node, viewport_point, scroll)
    }

    /// Content-box rectangle of a laid-out `<frame>`/`<iframe>` element in
    /// unzoomed content CSS pixels.
    pub fn frame_content_rect(&self, node: NodeId) -> Option<Rect> {
        inspect::frame_content_rect(self, node)
    }

    /// Visual border-box rectangle of `node` in root content coordinates,
    /// applying the inner-scroll translations paint/hit testing actually use.
    ///
    /// Unlike [`LayoutTree::node_rect`] minus [`LayoutTree::node_scroll_shift`],
    /// this accounts for positioned boxes that escape an ancestor scroll clip
    /// (their scroll translation is compensated by the painter).
    pub fn node_visual_rect(&self, node: NodeId) -> Option<Rect> {
        let id = self.primary_box_for_node(node)?;
        let b = self.boxes.get(id as usize)?;
        if !b.laid_out {
            return None;
        }
        let shift = self.box_visual_scroll_shift(id);
        Some(Rect::new(
            b.rect.x - shift.x,
            b.rect.y - shift.y,
            b.rect.width,
            b.rect.height,
        ))
    }

    /// Visual content-box rectangle of a laid-out `<frame>`/`<iframe>` element
    /// in root content coordinates (inner-scroll adjusted, clip-escape aware).
    pub fn frame_content_visual_rect(&self, node: NodeId) -> Option<Rect> {
        let id = self.primary_box_for_node(node)?;
        let b = self.boxes.get(id as usize)?;
        if !(b.laid_out
            && b.kind == boxtree::BoxKind::Element
            && b.tag.as_deref().is_some_and(crate::util::is_frame_tag))
        {
            return None;
        }
        let rect = b.content_rect();
        let shift = self.box_visual_scroll_shift(id);
        Some(Rect::new(
            rect.x - shift.x,
            rect.y - shift.y,
            rect.width,
            rect.height,
        ))
    }

    /// Matrix mapping a laid-out box's local layout coordinates into root
    /// visual content coordinates (unzoomed CSS px, inner-scroll adjusted),
    /// including the box's own transform, ancestor transforms, sticky/fixed
    /// translations and clip-escape compensation. Returns `None` when the chain
    /// cannot be resolved safely (invalid geometry or exceeded walk cap).
    pub fn node_visual_matrix(&self, node: NodeId, viewport: VisualViewport) -> Option<Affine2D> {
        let id = self.primary_box_for_node(node)?;
        let b = self.boxes.get(id as usize)?;
        if !b.laid_out {
            return None;
        }
        box_visual_matrix(self, id as usize, None, viewport)
    }

    /// Axis-aligned visual bounds of a laid-out node's border box in root
    /// visual content coordinates, applying inner scroll, CSS transforms and
    /// sticky/fixed translations for `viewport`.
    pub fn node_visual_bounds(&self, node: NodeId, viewport: VisualViewport) -> Option<Rect> {
        let id = self.primary_box_for_node(node)?;
        let b = self.boxes.get(id as usize)?;
        if !b.laid_out {
            return None;
        }
        let matrix = box_visual_matrix(self, id as usize, None, viewport)?;
        let out = matrix.transform_rect(b.rect);
        rect_is_usable(out).then_some(out)
    }

    /// Visual invalidation rectangles covering every pixel that can differ
    /// between this layout pass and `other` after a style-only or root DOM
    /// mutation (for example a layout-affecting `:focus` rule, style/class/
    /// attribute change or text update).
    ///
    /// Returns `Some(rects)` in unzoomed root visual content coordinates
    /// (inner-scroll adjusted, transforms and sticky/fixed applied) when both
    /// trees have identical box kind/parent/children structure. Boxes whose
    /// node id, style, geometry, text/fragments, form widget or image changed
    /// are bounded as changed boxes (including replaced text/element nodes
    /// that preserve box structure). Returns `None` when the trees are
    /// structurally different, contain canvas boxes, exceed the defensive box
    /// cap, or bounds cannot be resolved safely; callers must then fall back
    /// to a full tile reset.
    pub fn visual_diff_rects(
        &self,
        other: &LayoutTree,
        viewport: VisualViewport,
    ) -> Option<Vec<Rect>> {
        const MAX_CHANGED_BOXES: usize = 256;
        if self.viewport != other.viewport
            || self.logical_viewport != other.logical_viewport
            || self.zoom != other.zoom
            || self.boxes.len() != other.boxes.len()
            || self.fragments.len() != other.fragments.len()
        {
            return None;
        }
        let mut changed: Vec<usize> = Vec::new();
        for (idx, (a, b)) in self.boxes.iter().zip(other.boxes.iter()).enumerate() {
            if a.laid_out != b.laid_out
                || a.kind != b.kind
                || a.parent != b.parent
                || a.children != b.children
            {
                return None;
            }
            if !a.laid_out {
                continue;
            }
            let style_changed = !Arc::ptr_eq(&a.style, &b.style)
                && !browser_css::computed_style_eq(&a.style, &b.style);
            let geometry_changed = a.rect != b.rect
                || a.inline_fragments != b.inline_fragments
                || a.frag_indices != b.frag_indices
                || a.clips != b.clips
                || a.text != b.text;
            let marker_changed = match (&a.marker, &b.marker) {
                (None, None) => false,
                (Some(ma), Some(mb)) => ma.text != mb.text || ma.rect != mb.rect,
                _ => true,
            };
            let content_changed = a.node != b.node
                || a.tag != b.tag
                || a.form != b.form
                || a.image != b.image
                || a.background_images != b.background_images
                || a.mask_images != b.mask_images
                || a.disabled != b.disabled;
            let fragments_changed =
                a.frag_indices
                    .iter()
                    .zip(b.frag_indices.iter())
                    .any(|(&ia, &ib)| {
                        let (Some(fa), Some(fb)) =
                            (self.fragments.get(ia), other.fragments.get(ib))
                        else {
                            return true;
                        };
                        fa.node != fb.node
                            || fa.text != fb.text
                            || fa.rect != fb.rect
                            || fa.baseline != fb.baseline
                            || fa.visible != fb.visible
                            || !Arc::ptr_eq(&fa.style, &fb.style)
                                && !text_style_eq(&fa.style, &fb.style)
                    });
            if !(style_changed
                || geometry_changed
                || marker_changed
                || fragments_changed
                || content_changed)
            {
                continue;
            }
            if changed.len() >= MAX_CHANGED_BOXES {
                return None;
            }
            changed.push(idx);
        }
        let mut rects = Vec::with_capacity(changed.len().saturating_mul(2));
        for idx in changed {
            let old_bounds = self.subtree_visual_bounds(idx, None, viewport)?;
            let new_bounds = other.subtree_visual_bounds(idx, None, viewport)?;
            for bounds in [old_bounds, new_bounds] {
                if !rect_is_usable(bounds) {
                    return None;
                }
                rects.push(bounds);
            }
        }
        Some(rects)
    }

    /// Matrix mapping a `<frame>`/`<iframe>` element's content-box local
    /// coordinates (origin at the content box top-left, before child page
    /// scroll) into root visual content coordinates of this layout tree.
    /// Returns `None` when the node is not a laid-out frame element, the
    /// transform chain is unresolvable, or the resulting matrix is
    /// non-invertible.
    pub fn frame_content_matrix(&self, node: NodeId, viewport: VisualViewport) -> Option<Affine2D> {
        let id = self.primary_box_for_node(node)?;
        let b = self.boxes.get(id as usize)?;
        if !(b.laid_out
            && b.kind == boxtree::BoxKind::Element
            && b.tag.as_deref().is_some_and(crate::util::is_frame_tag))
        {
            return None;
        }
        let content = b.content_rect();
        let matrix = box_visual_matrix(self, id as usize, None, viewport)?;
        let out = matrix * Affine2D::translate(content.x, content.y);
        let det = out.a * out.d - out.b * out.c;
        (affine_is_finite(out) && det.is_finite() && det.abs() >= 1.0e-9).then_some(out)
    }

    /// Find all occurrences of `query` in visible rendered text.
    ///
    /// Matching is ASCII case-insensitive unless `case_sensitive` is true.
    /// Each match carries one rectangle per line/fragment segment it spans.
    /// Empty queries produce no matches.
    pub fn find_matches(&self, query: &str, case_sensitive: bool) -> Vec<FindMatch> {
        inspect::find_matches(self, query, case_sensitive)
    }

    /// Deterministic JSON dump of the box tree (`--dump-layout`).
    pub fn dump_json(&self) -> String {
        inspect::dump_json(self)
    }

    /// Human-readable indented dump of the box tree.
    pub fn dump_text(&self) -> String {
        inspect::dump_text(self)
    }

    /// Estimated retained heap bytes.
    pub fn estimated_bytes(&self) -> usize {
        let mut bytes = std::mem::size_of::<Self>()
            + self.boxes.capacity() * std::mem::size_of::<boxtree::LayoutBox>()
            + self.fragments.capacity() * std::mem::size_of::<TextFragment>()
            + self.scroll_offsets.capacity() * std::mem::size_of::<(NodeId, Point)>()
            + self.scroll_extents.capacity() * std::mem::size_of::<(NodeId, Point)>()
            + self.box_scroll_shifts.capacity() * std::mem::size_of::<Point>()
            + self.fragment_scroll_shifts.capacity() * std::mem::size_of::<Point>()
            + self.node_to_primary_box.capacity() * std::mem::size_of::<u32>()
            + self.node_extra_boxes.capacity() * std::mem::size_of::<(NodeId, Vec<BoxId>)>();
        if let Ok(index) = self.text_hit_index.try_borrow()
            && let Some(index) = index.as_ref()
        {
            bytes = bytes.saturating_add(index.estimated_bytes());
        }
        for b in &self.boxes {
            bytes = bytes.saturating_add(b.children.capacity() * std::mem::size_of::<BoxId>());
            bytes = bytes.saturating_add(b.frag_indices.capacity() * std::mem::size_of::<usize>());
            bytes =
                bytes.saturating_add(b.inline_fragments.capacity() * std::mem::size_of::<Rect>());
            if let Some(t) = &b.text {
                bytes = bytes.saturating_add(t.capacity());
            }
            if let Some(t) = &b.tag {
                bytes = bytes.saturating_add(t.capacity());
            }
            if let Some(m) = &b.marker {
                bytes = bytes.saturating_add(m.text.len());
                bytes =
                    bytes.saturating_add(m.style.font_family.len() * std::mem::size_of::<String>());
                for f in m.style.font_family.iter() {
                    bytes = bytes.saturating_add(f.capacity());
                }
            }
            if let Some(f) = &b.form {
                bytes = bytes.saturating_add(form_bytes(f));
            }
        }
        for f in &self.fragments {
            bytes = bytes.saturating_add(f.text.len());
        }
        bytes
    }

    /// Index of the root synthetic box (internal).
    #[allow(dead_code)]
    pub(crate) fn root_box(&self) -> BoxId {
        self.root
    }

    pub(crate) fn primary_box_for_node(&self, node: NodeId) -> Option<BoxId> {
        if let Some(&id) = self.node_to_primary_box.get(node.0 as usize)
            && id != u32::MAX
        {
            return Some(id);
        }
        let extras = self.node_extra_boxes.get(&node)?;
        let mut fallback = None;
        for &id in extras {
            let Some(b) = self.boxes.get(id as usize) else {
                continue;
            };
            if !b.laid_out {
                continue;
            }
            if b.kind == boxtree::BoxKind::Element {
                return Some(id);
            }
            if fallback.is_none() {
                fallback = Some(id);
            }
        }
        fallback
    }

    /// Visual (inner-scroll-adjusted, clip-escape aware, transform-mapped)
    /// rectangles for every range in a selection highlight, in unzoomed root
    /// content CSS px.
    ///
    /// Returns `None` when any range cannot be resolved to a finite positive
    /// rectangle or a transform cannot be mapped; callers should fall back to
    /// a full tile reset in that case.
    pub fn selection_visual_rects(
        &self,
        highlight: &SelectionHighlight,
        viewport: VisualViewport,
    ) -> Option<Vec<Rect>> {
        if highlight.ranges.is_empty() {
            return Some(Vec::new());
        }
        let mut wanted: FxHashSet<usize> = FxHashSet::default();
        for range in &highlight.ranges {
            wanted.insert(range.fragment);
        }
        let mut matrices: FxHashMap<usize, Affine2D> = FxHashMap::default();
        for (idx, b) in self.boxes.iter().enumerate() {
            if !b.laid_out || b.frag_indices.is_empty() {
                continue;
            }
            if !b.frag_indices.iter().any(|fi| wanted.contains(fi)) {
                continue;
            }
            let matrix = box_visual_matrix(self, idx, None, viewport)?;
            for &fi in &b.frag_indices {
                if wanted.contains(&fi) {
                    matrices.insert(fi, matrix);
                }
            }
        }
        let mut rects = Vec::with_capacity(highlight.ranges.len());
        for range in &highlight.ranges {
            let fragment = self.fragments.get(range.fragment)?;
            let rect = crate::inspect::fragment_range_rect(fragment, range.start, range.end)?;
            let matrix = matrices
                .get(&range.fragment)
                .copied()
                .unwrap_or(Affine2D::IDENTITY);
            let bounds = matrix.transform_rect(expand_rect(rect, 2.0));
            if !rect_is_usable(bounds) {
                return None;
            }
            rects.push(bounds);
        }
        Some(rects)
    }

    /// Visual (inner-scroll-adjusted, transform-mapped) rectangle of an
    /// arbitrary content-space rectangle belonging to `node` (for example a
    /// find-match highlight box). Returns `None` when geometry cannot be
    /// resolved safely.
    pub fn visual_rect_for_node_rect(
        &self,
        node: NodeId,
        rect: Rect,
        viewport: VisualViewport,
    ) -> Option<Rect> {
        let id = self.primary_box_for_node(node)?;
        let matrix = box_visual_matrix(self, id as usize, None, viewport)?;
        let out = matrix.transform_rect(rect);
        rect_is_usable(out).then_some(out)
    }

    /// Inner-scroll translation that paint applies to `box_id` in root content
    /// coordinates. Positioned boxes that escape an ancestor overflow clip have
    /// that clip's scroll translation compensated (see `paint_box`), so only
    /// non-escaped ancestor scroll containers contribute.
    /// Conservative visual paint bounds for `root_idx` and all laid-out
    /// descendants under the given style lookup, in root visual content
    /// coordinates (unzoomed CSS px, inner-scroll adjusted, transforms
    /// applied). Old bounds pass `None`; new bounds pass the new style tree
    /// and changed-node set so changed descendants use their new transforms.
    ///
    /// Sticky/fixed descendants are resolved through their visual translation
    /// for `viewport`. Returns `None` when the subtree contains html/body
    /// canvas boxes, invalid geometry, unresolvable transforms or exceeds the
    /// documented defensive walk cap; callers then fall back to a full tile
    /// reset.
    fn subtree_visual_bounds(
        &self,
        root_idx: usize,
        new_lookup: Option<(&StyleTree, &FxHashSet<NodeId>)>,
        viewport: VisualViewport,
    ) -> Option<Rect> {
        // Defensive cap: pages are capped at 500k boxes, and a hovered
        // transform/opacity/z-index subtree with more than 65k boxes is rare
        // enough that a full tile reset is cheaper than walking it.
        const MAX_SUBTREE_BOXES: usize = 65_536;
        // Box tree depth is capped at `boxtree::MAX_DEPTH` (1024).
        const MAX_SUBTREE_DEPTH: u32 = 2048;
        let mut union: Option<Rect> = None;
        let mut stack: Vec<(usize, u32)> = vec![(root_idx, 0)];
        let mut visited = 0usize;
        while let Some((idx, depth)) = stack.pop() {
            if depth > MAX_SUBTREE_DEPTH || visited >= MAX_SUBTREE_BOXES {
                return None;
            }
            visited += 1;
            let b = self.boxes.get(idx)?;
            if !b.laid_out {
                continue;
            }
            let style = box_style_for(self, new_lookup, idx)?;
            if is_canvas_box(b) {
                return None;
            }
            let matrix = box_visual_matrix(self, idx, new_lookup, viewport)?;
            let fragments: &[Rect] = if !b.inline_fragments.is_empty() {
                &b.inline_fragments
            } else {
                std::slice::from_ref(&b.rect)
            };
            for rect in fragments {
                if rect.width <= 0.0 || rect.height <= 0.0 {
                    continue;
                }
                let local = box_paint_bounds(*rect, style);
                if !rect_is_usable(local) {
                    return None;
                }
                let mapped = matrix.transform_rect(local);
                if !rect_is_usable(mapped) {
                    return None;
                }
                union = Some(union_rect(union, mapped));
            }
            if b.kind == boxtree::BoxKind::Text {
                for &fi in &b.frag_indices {
                    let fragment = self.fragments.get(fi)?;
                    if !fragment.visible
                        || fragment.text.is_empty()
                        || fragment.rect.width <= 0.0
                        || fragment.rect.height <= 0.0
                    {
                        continue;
                    }
                    let mapped = matrix.transform_rect(expand_rect(fragment.rect, 2.0));
                    if !rect_is_usable(mapped) {
                        return None;
                    }
                    union = Some(union_rect(union, mapped));
                }
            }
            if let Some(marker) = &b.marker {
                let mapped = matrix.transform_rect(expand_rect(marker.rect, 2.0));
                if !rect_is_usable(mapped) {
                    return None;
                }
                union = Some(union_rect(union, mapped));
            }
            for &child in &b.children {
                stack.push((child as usize, depth + 1));
            }
        }
        union
    }

    fn box_visual_scroll_shift(&self, box_id: BoxId) -> Point {
        let Some(b) = self.boxes.get(box_id as usize) else {
            return Point::ZERO;
        };
        let mut clips: Vec<BoxId> = Vec::new();
        let mut current = b.parent;
        let mut guard = 0usize;
        while let Some(id) = current {
            guard += 1;
            if guard > 2048 {
                break;
            }
            let Some(ancestor) = self.boxes.get(id as usize) else {
                break;
            };
            if ancestor.clips {
                clips.push(id);
            }
            current = ancestor.parent;
        }
        clips.reverse();
        let mut keep = clips.len();
        if matches!(
            b.style.position(),
            browser_css::Position::Absolute | browser_css::Position::Fixed
        ) {
            while keep > 0 && self.box_escapes_clip(clips[keep - 1], box_id) {
                keep -= 1;
            }
        }
        let mut shift = Point::ZERO;
        for &clip_id in &clips[..keep] {
            if let Some(clip) = self.boxes.get(clip_id as usize) {
                let own = self.inner_scroll_for_box(clip);
                shift.x += own.x;
                shift.y += own.y;
            }
        }
        Point::new(
            if shift.x.is_finite() { shift.x } else { 0.0 },
            if shift.y.is_finite() { shift.y } else { 0.0 },
        )
    }

    pub(crate) fn inner_scroll_for_box(&self, b: &boxtree::LayoutBox) -> Point {
        if !b.is_scroll_container() {
            return Point::ZERO;
        }
        sanitize_scroll_point(
            self.scroll_offsets
                .get(&b.node)
                .copied()
                .unwrap_or(Point::ZERO),
        )
    }

    /// Nearest `overflow: auto/scroll` ancestor scrollport (padding rect and
    /// inner scroll offset) for a box, used for container-relative sticky
    /// positioning.
    pub(crate) fn nearest_scrollport(&self, box_id: BoxId) -> Option<(Rect, Point)> {
        let mut current = self.boxes.get(box_id as usize).and_then(|b| b.parent);
        let mut guard = 0usize;
        while let Some(id) = current {
            guard += 1;
            if guard > 2048 {
                break;
            }
            let b = self.boxes.get(id as usize)?;
            if b.laid_out && b.is_scroll_container() {
                return Some((b.padding_rect(), self.inner_scroll_for_box(b)));
            }
            current = b.parent;
        }
        None
    }

    /// Outer-to-inner scroll container chain (padding rect, offset) for a DOM
    /// node, used to place/clip find-in-page highlight rects.
    pub(crate) fn scroll_chain_for_node(&self, node: NodeId) -> Vec<(Rect, Point)> {
        self.scroll_chain_with_nodes(node)
            .into_iter()
            .map(|(_, rect, offset)| (rect, offset))
            .collect()
    }

    pub(crate) fn scroll_chain_with_nodes(&self, node: NodeId) -> Vec<(NodeId, Rect, Point)> {
        let Some(start) = self.primary_box_for_node(node) else {
            return Vec::new();
        };
        let mut chain = Vec::new();
        let mut current = Some(start);
        let mut guard = 0usize;
        while let Some(id) = current {
            guard += 1;
            if guard > 2048 {
                break;
            }
            let Some(b) = self.boxes.get(id as usize) else {
                break;
            };
            if b.laid_out && b.is_scroll_container() {
                chain.push((b.node, b.padding_rect(), self.inner_scroll_for_box(b)));
            }
            current = b.parent;
        }
        chain.reverse();
        chain
    }

    /// Apply `delta` to the accumulated inner-scroll shifts of every
    /// descendant box/fragment of the scroll container boxes for `node`.
    ///
    /// Mirrors the traversal in [`LayoutTree::recompute_scroll_shifts`]: a
    /// scroll container's own shift excludes its own offset, while all boxes
    /// below it (including nested containers and escaping positioned boxes)
    /// inherit the offset change.
    fn apply_inner_scroll_delta(&mut self, node: NodeId, delta: Point) {
        let mut roots: Vec<BoxId> = Vec::new();
        if let Some(primary) = self.primary_box_for_node(node)
            && self
                .boxes
                .get(primary as usize)
                .is_some_and(|b| b.laid_out && b.node == node && b.is_scroll_container())
        {
            roots.push(primary);
        }
        if let Some(extras) = self.node_extra_boxes.get(&node) {
            for &id in extras {
                if roots.contains(&id) {
                    continue;
                }
                if self
                    .boxes
                    .get(id as usize)
                    .is_some_and(|b| b.laid_out && b.node == node && b.is_scroll_container())
                {
                    roots.push(id);
                }
            }
        }
        if roots.is_empty() {
            return;
        }
        let mut stack: Vec<BoxId> = Vec::new();
        for root in roots {
            if let Some(b) = self.boxes.get(root as usize) {
                stack.extend_from_slice(&b.children);
            }
        }
        let max_steps = self.boxes.len().saturating_mul(2).saturating_add(16);
        let mut steps = 0usize;
        while let Some(id) = stack.pop() {
            steps += 1;
            if steps > max_steps {
                break;
            }
            let Some(b) = self.boxes.get(id as usize) else {
                continue;
            };
            if let Some(slot) = self.box_scroll_shifts.get_mut(id as usize) {
                let nx = slot.x + delta.x;
                let ny = slot.y + delta.y;
                *slot = Point::new(
                    if nx.is_finite() { nx } else { 0.0 },
                    if ny.is_finite() { ny } else { 0.0 },
                );
            }
            for &fi in &b.frag_indices {
                if let Some(slot) = self.fragment_scroll_shifts.get_mut(fi) {
                    let nx = slot.x + delta.x;
                    let ny = slot.y + delta.y;
                    *slot = Point::new(
                        if nx.is_finite() { nx } else { 0.0 },
                        if ny.is_finite() { ny } else { 0.0 },
                    );
                }
            }
            stack.extend_from_slice(&b.children);
        }
    }

    pub(crate) fn recompute_scroll_shifts(&mut self) {
        self.scroll_revision = self.scroll_revision.wrapping_add(1);
        let box_count = self.boxes.len();
        let mut box_shifts = vec![Point::ZERO; box_count];
        let mut stack = vec![(self.root, Point::ZERO)];
        let mut guard = 0usize;
        while let Some((id, shift)) = stack.pop() {
            guard += 1;
            if guard > box_count.saturating_mul(2).saturating_add(16) {
                break;
            }
            let Some(b) = self.boxes.get(id as usize) else {
                continue;
            };
            if let Some(slot) = box_shifts.get_mut(id as usize) {
                *slot = shift;
            }
            let own = self.inner_scroll_for_box(b);
            let child_shift = Point::new(
                if shift.x.is_finite() {
                    shift.x + own.x
                } else {
                    0.0
                },
                if shift.y.is_finite() {
                    shift.y + own.y
                } else {
                    0.0
                },
            );
            for &child in &b.children {
                stack.push((child, child_shift));
            }
        }
        self.box_scroll_shifts = box_shifts;
        let mut fragment_shifts = vec![Point::ZERO; self.fragments.len()];
        for (index, b) in self.boxes.iter().enumerate() {
            let shift = self
                .box_scroll_shifts
                .get(index)
                .copied()
                .unwrap_or(Point::ZERO);
            for &fi in &b.frag_indices {
                if let Some(slot) = fragment_shifts.get_mut(fi) {
                    *slot = shift;
                }
            }
        }
        self.fragment_scroll_shifts = fragment_shifts;
    }
}

impl MemoryUsage for LayoutTree {
    fn estimated_bytes(&self) -> usize {
        LayoutTree::estimated_bytes(self)
    }
}

fn text_style_eq(a: &TextStyle, b: &TextStyle) -> bool {
    (Arc::ptr_eq(&a.font_family, &b.font_family) || a.font_family == b.font_family)
        && a.font_size == b.font_size
        && a.font_weight == b.font_weight
        && a.italic == b.italic
        && a.color == b.color
        && a.letter_spacing == b.letter_spacing
        && a.decoration == b.decoration
}

fn is_canvas_box(b: &boxtree::LayoutBox) -> bool {
    b.tag
        .as_deref()
        .is_some_and(|tag| tag.eq_ignore_ascii_case("html") || tag.eq_ignore_ascii_case("body"))
}

fn affine_is_finite(m: Affine2D) -> bool {
    [m.a, m.b, m.c, m.d, m.e, m.f].iter().all(|v| v.is_finite())
}

/// Computed style for a box in either the current (old) tree or the new style
/// tree for changed nodes.
fn box_style_for<'a>(
    tree: &'a LayoutTree,
    new_lookup: Option<(&'a StyleTree, &'a FxHashSet<NodeId>)>,
    idx: usize,
) -> Option<&'a browser_css::ComputedStyle> {
    let b = tree.boxes.get(idx)?;
    if let Some((styles, changed)) = new_lookup
        && changed.contains(&b.node)
    {
        match b.kind {
            boxtree::BoxKind::Element => return styles.get(b.node).map(|s| s.as_ref()),
            boxtree::BoxKind::Pseudo(pe) => {
                return styles.get_pseudo(b.node, pe).map(|s| s.as_ref());
            }
            boxtree::BoxKind::Text | boxtree::BoxKind::Anonymous => {}
        }
    }
    Some(&b.style)
}

/// Matrix mapping a box's local layout coordinates into root visual content
/// coordinates, replicating the painter's transform/clip-scroll order,
/// including sticky/fixed translations and escaped clip-scroll compensation.
fn box_visual_matrix(
    tree: &LayoutTree,
    idx: usize,
    new_lookup: Option<(&StyleTree, &FxHashSet<NodeId>)>,
    viewport: VisualViewport,
) -> Option<Affine2D> {
    const MAX_CHAIN: usize = 2048;
    let target = tree.boxes.get(idx)?;
    if !target.laid_out {
        return None;
    }
    let viewport_scroll = if viewport.scroll.x.is_finite() && viewport.scroll.y.is_finite() {
        viewport.scroll
    } else {
        Point::ZERO
    };
    let mut chain: Vec<usize> = Vec::new();
    let mut current = Some(idx as BoxId);
    let mut guard = 0usize;
    while let Some(id) = current {
        guard += 1;
        if guard > MAX_CHAIN {
            return None;
        }
        let b = tree.boxes.get(id as usize)?;
        chain.push(id as usize);
        current = b.parent;
    }
    chain.reverse();
    // Active overflow clips pushed by ancestor boxes. Each entry records the
    // clip owner and the inner-scroll translation paint applied at that clip;
    // escaping absolute/fixed boxes compensate that translation exactly like
    // `Painter::paint_box` does when it pops inapplicable clips.
    struct ActiveClip {
        owner: BoxId,
        scroll: Option<Point>,
    }
    let mut clips: Vec<ActiveClip> = Vec::new();
    let mut matrix = Affine2D::IDENTITY;
    let last = chain.len().saturating_sub(1);
    for (pos, &id) in chain.iter().enumerate() {
        let b = tree.boxes.get(id)?;
        if id != tree.root as usize && !b.laid_out {
            return None;
        }
        let style = box_style_for(tree, new_lookup, id)?;
        let position = style.position();
        if matches!(
            position,
            browser_css::Position::Absolute | browser_css::Position::Fixed
        ) {
            while let Some(top) = clips.last() {
                if !tree.box_escapes_clip(top.owner, id as BoxId) {
                    break;
                }
                let Some(top) = clips.pop() else {
                    break;
                };
                if let Some(offset) = top.scroll {
                    matrix = matrix * Affine2D::translate(offset.x, offset.y);
                }
            }
        }
        if matches!(position, browser_css::Position::Sticky)
            && let Some(info) = &b.sticky
        {
            let containing_rect = tree.sticky_containing_rect(info);
            let delta = if let Some((port, offset)) = tree.nearest_scrollport(id as BoxId) {
                let scroll_origin = Point::new(port.x + offset.x, port.y + offset.y);
                compute_sticky_offset(
                    b.rect,
                    containing_rect,
                    info.insets,
                    port.size(),
                    scroll_origin,
                )
            } else {
                let effective = if viewport.framed {
                    viewport_scroll
                } else {
                    effective_visual_scroll(matrix, viewport_scroll)
                };
                compute_sticky_offset(
                    b.rect,
                    containing_rect,
                    info.insets,
                    tree.viewport,
                    effective,
                )
            };
            if !delta.x.is_finite() || !delta.y.is_finite() {
                return None;
            }
            matrix = matrix * Affine2D::translate(delta.x, delta.y);
        } else if matches!(position, browser_css::Position::Fixed) {
            let effective = if viewport.framed {
                viewport_scroll
            } else {
                effective_visual_scroll(matrix, viewport_scroll)
            };
            matrix = matrix * Affine2D::translate(effective.x, effective.y);
        }
        if let Some(local) = crate::util::transform_matrix(style, b.rect) {
            if !affine_is_finite(local) {
                return None;
            }
            matrix = matrix * local;
        }
        if pos < last && b.clips {
            let scroll = tree.inner_scroll_for_box(b);
            let scroll = if scroll.x != 0.0 || scroll.y != 0.0 {
                matrix = matrix * Affine2D::translate(-scroll.x, -scroll.y);
                Some(scroll)
            } else {
                None
            };
            clips.push(ActiveClip {
                owner: id as BoxId,
                scroll,
            });
        }
    }
    affine_is_finite(matrix).then_some(matrix)
}

/// Effective page scroll seen by a viewport-anchored sticky/fixed box inside a
/// root layout, mirroring the rasterizer's `effective_scroll` transform
/// inversion (which falls back to zero for rotated/skewed ancestors).
fn effective_visual_scroll(matrix: Affine2D, viewport_scroll: Point) -> Point {
    if matrix.b == 0.0 && matrix.c == 0.0 && matrix.a.abs() > 1.0e-12 && matrix.d.abs() > 1.0e-12 {
        let x = (viewport_scroll.x - matrix.e) / matrix.a;
        let y = (viewport_scroll.y - matrix.f) / matrix.d;
        if x.is_finite() && y.is_finite() {
            return Point::new(x, y);
        }
    }
    Point::ZERO
}

fn rect_is_usable(rect: Rect) -> bool {
    rect.x.is_finite()
        && rect.y.is_finite()
        && rect.width.is_finite()
        && rect.height.is_finite()
        && rect.width > 0.0
        && rect.height > 0.0
}

fn expand_rect(rect: Rect, pad: f32) -> Rect {
    Rect::new(
        rect.x - pad,
        rect.y - pad,
        rect.width + pad * 2.0,
        rect.height + pad * 2.0,
    )
}

fn union_rect(acc: Option<Rect>, rect: Rect) -> Rect {
    match acc {
        Some(existing) => existing.union(rect),
        None => rect,
    }
}

/// Expand a box border rect by any outward-painted box-shadow/outline extents.
fn box_paint_bounds(rect: Rect, style: &browser_css::ComputedStyle) -> Rect {
    let mut out = rect;
    for shadow in &style.box_model.box_shadows {
        if shadow.inset {
            continue;
        }
        let pad = shadow.blur.abs() + shadow.spread.abs() + 1.0;
        let shadow_rect = Rect::new(
            rect.x + shadow.offset_x - pad,
            rect.y + shadow.offset_y - pad,
            rect.width + pad * 2.0,
            rect.height + pad * 2.0,
        );
        out = out.union(shadow_rect);
    }
    let outline = style.box_model.outline;
    if !matches!(
        outline.style,
        browser_css::BorderStyle::None | browser_css::BorderStyle::Hidden
    ) {
        let pad = outline.width.abs() + outline.offset.abs();
        out = expand_rect(out, pad);
    }
    out
}

fn sanitize_scroll_point(point: Point) -> Point {
    Point::new(
        if point.x.is_finite() {
            point.x.max(0.0)
        } else {
            0.0
        },
        if point.y.is_finite() {
            point.y.max(0.0)
        } else {
            0.0
        },
    )
}

fn form_bytes(f: &boxtree::FormInfo) -> usize {
    use boxtree::FormWidget;
    std::mem::size_of::<boxtree::FormInfo>()
        + match &f.widget {
            FormWidget::TextInput {
                value, input_type, ..
            } => value.capacity() + input_type.capacity(),
            FormWidget::Textarea { value } => value.capacity(),
            FormWidget::Button { label } => label.capacity(),
            FormWidget::Select { label } => label.capacity(),
            FormWidget::Checkbox { .. } | FormWidget::Radio { .. } => 0,
        }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RectKind {
    Border,
    Content,
}
