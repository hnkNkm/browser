//! Lightweight frameset / frame / iframe browsing contexts (ADR-0007).
//!
//! The root document stays in [`PageEngine`](crate::PageEngine) top-level
//! fields; child frames live here in [`FrameTree`]. Each [`FrameDocument`]
//! owns only document data (DOM, style, layout, display list, metadata and
//! interaction state) and never a network client, storage handle, rasterizer,
//! tile cache or rendered frame.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use browser_common::url::origin_of;
use browser_common::{
    Affine2D, BorderRadii, Color, CursorIcon, EngineToUi, FrameHistoryEntry, FrameId, ImageId,
    MemoryUsage, NodeId, Point, Rect, ResourceType, SandboxFlags, SecurityState, Size, Url,
};
use browser_css::{
    ContainerSizeMap, ContainerType, Cursor, MediaContext, Origin, StyleIndex, StyleSheet,
    StyleTree,
};
use browser_dom::DomTree;
use browser_gfx::{DisplayItem, DisplayList, Rasterizer, TextEngine, TextStyle};
use browser_html::{ParseOptions, decode_html_bytes, parse_document_with_options};
use browser_js::JsEngine;
use browser_layout::{
    FindHighlight, LayoutContext, LayoutTree, SelectionHighlight, TextPosition, TextSelection,
};
use browser_net::{CancellationToken, CspPolicy, FetchRequest, NetClient, NetError};
use browser_storage::Storage;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::config::{EngineConfig, HARD_MAX_FRAME_COUNT};
use crate::forms;
use crate::page::{LoadedWebFont, PostRequest};

/// Maximum child frame nesting depth (`root = 0`).
pub const MAX_FRAME_DEPTH: usize = 8;
/// Maximum URL bytes recorded in frame history/snapshots.
pub const FRAME_HISTORY_URL_MAX_BYTES: usize = 2048;
/// Maximum frame history entries recorded per tab.
pub const FRAME_HISTORY_MAX_ENTRIES: usize = 16;
/// Viewport margin used for `loading=lazy` intersection checks (CSS px).
pub const LAZY_FRAME_MARGIN: f32 = 300.0;
/// Offscreen duration after which a child display list is trimmed.
pub const OFFSCREEN_FRAME_TRIM_SECS: u64 = 10;

/// Effective per-tab frame limits derived from [`EngineConfig`] with hard
/// caps applied.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FrameLimits {
    pub max_frames: usize,
    pub max_depth: usize,
    pub max_html_bytes: usize,
    pub max_srcdoc_bytes: usize,
    pub max_total_html_bytes: usize,
    pub max_dom_nodes: usize,
    pub max_total_dom_nodes: usize,
    pub max_layout_boxes: usize,
    pub max_total_layout_boxes: usize,
    pub max_display_items: usize,
    pub max_total_display_items: usize,
    pub deadline: Duration,
}

impl FrameLimits {
    pub(crate) fn from_config(cfg: &EngineConfig) -> Self {
        let max_html = cfg
            .max_frame_html_bytes
            .min(crate::config::DEFAULT_MAX_FRAME_HTML_BYTES)
            .min(cfg.max_html_bytes.max(1));
        Self {
            max_frames: cfg.max_frame_count.clamp(1, HARD_MAX_FRAME_COUNT),
            max_depth: cfg.max_frame_depth.min(MAX_FRAME_DEPTH),
            max_html_bytes: max_html.max(1),
            max_srcdoc_bytes: cfg
                .max_frame_srcdoc_bytes
                .min(crate::config::DEFAULT_MAX_FRAME_SRCDOC_BYTES),
            max_total_html_bytes: cfg
                .max_frame_total_html_bytes
                .min(crate::config::DEFAULT_MAX_FRAME_TOTAL_HTML_BYTES),
            max_dom_nodes: cfg
                .max_frame_dom_nodes
                .min(crate::config::DEFAULT_MAX_FRAME_DOM_NODES),
            max_total_dom_nodes: cfg
                .max_frame_total_dom_nodes
                .min(crate::config::DEFAULT_MAX_FRAME_TOTAL_DOM_NODES),
            max_layout_boxes: cfg
                .max_frame_layout_boxes
                .min(crate::config::DEFAULT_MAX_FRAME_LAYOUT_BOXES),
            max_total_layout_boxes: cfg
                .max_frame_total_layout_boxes
                .min(crate::config::DEFAULT_MAX_FRAME_TOTAL_LAYOUT_BOXES),
            max_display_items: cfg
                .max_frame_display_items
                .min(crate::config::DEFAULT_MAX_FRAME_DISPLAY_ITEMS),
            max_total_display_items: cfg
                .max_frame_total_display_items
                .min(crate::config::DEFAULT_MAX_FRAME_TOTAL_DISPLAY_ITEMS),
            deadline: Duration::from_millis(cfg.frame_load_deadline_ms),
        }
    }
}

/// Origin of a child frame document.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FrameOrigin {
    /// Serialized tuple origin (`scheme://host[:port]`).
    Tuple(String),
    /// Opaque origin (sandbox without `allow-same-origin`, `data:`, ...).
    Opaque,
}

impl FrameOrigin {
    /// Tuple origin for `url`, or opaque when the URL has no tuple origin.
    pub fn from_url(url: &Url) -> Self {
        origin_of(url).map(Self::Tuple).unwrap_or(Self::Opaque)
    }

    /// Serialized tuple origin, if any.
    pub fn tuple(&self) -> Option<&str> {
        match self {
            Self::Tuple(value) => Some(value),
            Self::Opaque => None,
        }
    }
}

/// Aggregate frame budgets (ADR-0007 §3).
#[derive(Debug, Clone)]
pub struct FrameBudget {
    /// Maximum child frame count per tab (default 16, hard 32).
    pub frames: usize,
    /// Aggregate decoded child HTML budget (default 16 MiB).
    pub html_bytes: usize,
    /// Aggregate child DOM node budget (default 250k).
    pub dom_nodes: usize,
    /// Aggregate child layout box budget (default 250k).
    pub layout_boxes: usize,
    /// Aggregate expanded display list item budget (default 250k).
    pub display_items: usize,
}

impl Default for FrameBudget {
    fn default() -> Self {
        Self {
            frames: crate::config::DEFAULT_MAX_FRAME_COUNT,
            html_bytes: crate::config::DEFAULT_MAX_FRAME_TOTAL_HTML_BYTES,
            dom_nodes: crate::config::DEFAULT_MAX_FRAME_TOTAL_DOM_NODES,
            layout_boxes: crate::config::DEFAULT_MAX_FRAME_TOTAL_LAYOUT_BOXES,
            display_items: crate::config::DEFAULT_MAX_FRAME_TOTAL_DISPLAY_ITEMS,
        }
    }
}

impl FrameBudget {
    pub(crate) fn from_limits(limits: &FrameLimits) -> Self {
        Self {
            frames: limits.max_frames,
            html_bytes: limits.max_total_html_bytes,
            dom_nodes: limits.max_total_dom_nodes,
            layout_boxes: limits.max_total_layout_boxes,
            display_items: limits.max_total_display_items,
        }
    }
}

/// Load state of a child frame document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameLoadState {
    /// Slot exists but no load has started.
    Pending,
    /// Fetch/parse in progress for `generation`.
    Loading { generation: u64 },
    /// Document loaded and ready.
    Loaded,
    /// `loading=lazy` iframe deferred until near the viewport.
    LazyDeferred,
    /// Load failed or was blocked; render a bounded placeholder.
    Failed(FrameFailure),
}

/// Reason a child frame degraded to a placeholder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameFailure {
    Network,
    Blocked,
    Csp,
    XFrameOptions,
    TooLarge,
    NodeCap,
    BoxCap,
    DepthCap,
    CountCap,
    Timeout,
    Unsupported,
}

impl FrameFailure {
    /// Short user-visible placeholder message.
    pub fn message(self) -> &'static str {
        match self {
            Self::Network => "Frame failed to load",
            Self::Blocked => "Frame blocked",
            Self::Csp => "Frame blocked by CSP",
            Self::XFrameOptions => "Frame blocked by X-Frame-Options",
            Self::TooLarge => "Frame content too large",
            Self::NodeCap => "Frame node limit reached",
            Self::BoxCap => "Frame layout limit reached",
            Self::DepthCap => "Frame nesting too deep",
            Self::CountCap => "Frame limit reached",
            Self::Timeout => "Frame load timed out",
            Self::Unsupported => "Unsupported frame content",
        }
    }
}

/// Lazy-load state of a frame owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LazyState {
    Eager,
    Lazy { near_viewport: bool },
}

/// Source kind of a frame document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameKind {
    Frame,
    Iframe,
    Srcdoc,
    AboutBlank,
}

/// Frame-qualified interaction target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HitTarget {
    /// Hit a DOM node inside `frame`.
    Node(FrameId, NodeId),
    /// Hit the frame element itself (no child hit).
    Frame(FrameId, NodeId),
}

impl HitTarget {
    pub fn frame_id(self) -> FrameId {
        match self {
            Self::Node(frame, _) | Self::Frame(frame, _) => frame,
        }
    }

    pub fn node_id(self) -> NodeId {
        match self {
            Self::Node(_, node) | Self::Frame(_, node) => node,
        }
    }

    pub fn is_root(self) -> bool {
        self.frame_id() == FrameId::ROOT
    }
}

/// Per-document state for a child browsing context.
pub struct FrameDocument {
    pub id: FrameId,
    /// Parent frame id; `None` for direct children of the root document.
    pub parent: Option<FrameId>,
    /// Owning `<frame>` / `<iframe>` node in the parent DOM.
    pub owner_node: Option<NodeId>,
    pub name: String,
    pub kind: FrameKind,
    pub sandbox: Option<SandboxFlags>,
    pub viewport: Size,
    pub scroll: Point,
    pub url: Url,
    pub base_url: Url,
    pub origin: FrameOrigin,
    pub title: String,
    pub security: SecurityState,
    pub csp: Option<CspPolicy>,
    pub dom: DomTree,
    pub styles: StyleTree,
    pub sheets: Option<Vec<StyleSheet>>,
    pub style_index: Option<StyleIndex>,
    pub container_sizes: ContainerSizeMap,
    pub layout: LayoutTree,
    pub display_list: DisplayList,
    pub display_list_valid: bool,
    pub generation: u64,
    pub images: FxHashMap<NodeId, (ImageId, Size)>,
    pub url_images: FxHashMap<String, (ImageId, Size)>,
    pub failed_background_urls: FxHashSet<String>,
    pub external_css: Vec<(String, Origin, Option<String>)>,
    pub blocker_css: String,
    pub children: FxHashMap<NodeId, FrameId>,
    pub child_order: Vec<FrameId>,
    pub load: FrameLoadState,
    pub load_generation: u64,
    pub lazy: LazyState,
    pub last_visible: Option<Instant>,
    pub hover_chain: Vec<NodeId>,
    pub selection: Option<TextSelection>,
    pub focused: Option<NodeId>,
    pub pending_hover_generation: Option<u64>,
    pub js: Option<Box<dyn JsEngine>>,
    pub(crate) has_base_element: bool,
    pub(crate) html_bytes: usize,
    pub(crate) owner_fingerprint: u64,
}

impl FrameDocument {
    /// Whether the document completed loading.
    pub fn is_loaded(&self) -> bool {
        self.load == FrameLoadState::Loaded
    }

    /// Whether this document is a failed placeholder.
    pub fn failure(&self) -> Option<FrameFailure> {
        match self.load {
            FrameLoadState::Failed(failure) => Some(failure),
            _ => None,
        }
    }

    /// Maximum child scroll offset in unzoomed CSS px.
    pub fn max_scroll(&self) -> Point {
        let vp = self.layout.viewport();
        let content = self.layout.content_size();
        Point::new(
            (content.width - vp.width).max(0.0),
            (content.height - vp.height).max(0.0),
        )
    }

    /// Clamp child scroll to the laid-out content extent.
    pub fn clamp_scroll(&mut self) {
        let max = self.max_scroll();
        let x = if self.scroll.x.is_finite() {
            self.scroll.x
        } else {
            0.0
        };
        let y = if self.scroll.y.is_finite() {
            self.scroll.y
        } else {
            0.0
        };
        self.scroll = Point::new(x.clamp(0.0, max.x), y.clamp(0.0, max.y));
    }

    /// Estimated bytes for DOM/style/layout/display-list data (aggregated into
    /// the existing `TabMemoryStats` categories).
    pub fn estimated_bytes(&self) -> usize {
        self.dom
            .estimated_bytes()
            .saturating_add(self.styles.estimated_bytes())
            .saturating_add(self.layout.estimated_bytes())
            .saturating_add(self.display_list.estimated_bytes())
    }

    /// Estimated metadata overhead not counted in the DOM/style/layout/display
    /// categories (URLs, stylesheet caches, maps, frame struct itself).
    pub fn overhead_bytes(&self) -> usize {
        let mut bytes = std::mem::size_of::<Self>()
            .saturating_add(self.url.as_str().len())
            .saturating_add(self.base_url.as_str().len())
            .saturating_add(self.title.capacity())
            .saturating_add(self.name.capacity())
            .saturating_add(self.blocker_css.capacity());
        for (css, _, base) in &self.external_css {
            bytes = bytes
                .saturating_add(css.len())
                .saturating_add(base.as_ref().map_or(0, String::len));
        }
        if let Some(sheets) = &self.sheets {
            bytes = bytes.saturating_add(
                sheets
                    .len()
                    .saturating_mul(std::mem::size_of::<StyleSheet>()),
            );
        }
        if self.style_index.is_some() {
            bytes = bytes.saturating_add(std::mem::size_of::<StyleIndex>());
        }
        bytes = bytes.saturating_add(
            self.container_sizes
                .capacity()
                .saturating_mul(std::mem::size_of::<(NodeId, browser_css::ContainerSize)>()),
        );
        for url in self.url_images.keys() {
            bytes = bytes.saturating_add(url.len().saturating_add(64));
        }
        for url in &self.failed_background_urls {
            bytes = bytes.saturating_add(url.len().saturating_add(32));
        }
        bytes = bytes
            .saturating_add(
                self.images
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(NodeId, (ImageId, Size))>()),
            )
            .saturating_add(
                self.children
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(NodeId, FrameId)>()),
            )
            .saturating_add(
                self.child_order
                    .capacity()
                    .saturating_mul(std::mem::size_of::<FrameId>()),
            )
            .saturating_add(
                self.hover_chain
                    .capacity()
                    .saturating_mul(std::mem::size_of::<NodeId>()),
            );
        bytes
    }
}

/// Owns all child frame documents for one tab.
#[derive(Default)]
pub struct FrameTree {
    frames: FxHashMap<FrameId, FrameDocument>,
    root_children: Vec<FrameId>,
    root_children_by_node: FxHashMap<NodeId, FrameId>,
    next_id: u32,
    budget: FrameBudget,
}

impl FrameTree {
    /// Construct an empty tree with the given aggregate budget.
    pub fn new(budget: FrameBudget) -> Self {
        Self {
            frames: FxHashMap::default(),
            root_children: Vec::new(),
            root_children_by_node: FxHashMap::default(),
            next_id: 1,
            budget,
        }
    }

    /// Aggregate frame budget.
    pub fn budget(&self) -> &FrameBudget {
        &self.budget
    }

    /// Number of child frame documents (including placeholders).
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Direct children of the root document in document order.
    pub fn root_children(&self) -> &[FrameId] {
        &self.root_children
    }

    /// Root owner-node to frame mapping.
    pub fn root_children_by_node(&self) -> &FxHashMap<NodeId, FrameId> {
        &self.root_children_by_node
    }

    /// Look up a child frame document.
    pub fn get(&self, id: FrameId) -> Option<&FrameDocument> {
        self.frames.get(&id)
    }

    /// Mutable lookup of a child frame document.
    pub fn get_mut(&mut self, id: FrameId) -> Option<&mut FrameDocument> {
        self.frames.get_mut(&id)
    }

    /// Iterate over all child frame documents (unordered).
    pub fn iter(&self) -> impl Iterator<Item = &FrameDocument> {
        self.frames.values()
    }

    pub(crate) fn iter_mut(&mut self) -> impl Iterator<Item = &mut FrameDocument> {
        self.frames.values_mut()
    }

    /// Child frame ids in document order (root children first, depth-first).
    pub fn document_order(&self) -> Vec<FrameId> {
        let mut out = Vec::with_capacity(self.frames.len());
        self.collect_order_root(&mut out);
        out
    }

    fn collect_order_root(&self, out: &mut Vec<FrameId>) {
        for id in &self.root_children {
            self.collect_order(*id, out);
        }
    }

    fn collect_order(&self, id: FrameId, out: &mut Vec<FrameId>) {
        let Some(doc) = self.frames.get(&id) else {
            return;
        };
        out.push(id);
        for child in &doc.child_order {
            self.collect_order(*child, out);
        }
    }

    /// Depth of `id` (`root = 0`, direct root child = 1).
    pub fn depth(&self, id: FrameId) -> usize {
        let mut depth = 1usize;
        let mut current = self.frames.get(&id).and_then(|doc| doc.parent);
        let mut guard = 0usize;
        while let Some(parent) = current {
            depth = depth.saturating_add(1);
            guard += 1;
            if guard > MAX_FRAME_DEPTH + 2 {
                break;
            }
            current = self.frames.get(&parent).and_then(|doc| doc.parent);
        }
        depth
    }

    /// Find a frame by exact `name` attribute in document order.
    pub fn frame_by_name(&self, name: &str) -> Option<FrameId> {
        if name.is_empty() {
            return None;
        }
        self.document_order()
            .into_iter()
            .find(|id| self.frames.get(id).is_some_and(|doc| doc.name == name))
    }

    /// Parent of `id` (None = root document / direct root child).
    pub fn parent_of(&self, id: FrameId) -> Option<FrameId> {
        self.frames.get(&id).and_then(|doc| doc.parent)
    }

    /// Find the child frame of `parent` owned by `owner_node`.
    pub fn child_for_owner(&self, parent: FrameId, owner_node: NodeId) -> Option<FrameId> {
        if parent == FrameId::ROOT {
            self.root_children_by_node.get(&owner_node).copied()
        } else {
            self.frames
                .get(&parent)
                .and_then(|doc| doc.children.get(&owner_node).copied())
        }
    }

    /// Document-order index path for `id` (index among parent's frame owners).
    pub fn index_path(&self, id: FrameId) -> Vec<u16> {
        let mut path = Vec::new();
        let mut current = Some(id);
        let mut guard = 0usize;
        while let Some(frame) = current {
            guard += 1;
            if guard > MAX_FRAME_DEPTH + 4 {
                break;
            }
            let Some(doc) = self.frames.get(&frame) else {
                break;
            };
            let index = match doc.parent {
                None => self.root_children.iter().position(|f| *f == frame),
                Some(parent) => self
                    .frames
                    .get(&parent)
                    .and_then(|p| p.child_order.iter().position(|f| *f == frame)),
            };
            let Some(index) = index else {
                break;
            };
            path.push(index.min(u16::MAX as usize) as u16);
            current = doc.parent;
        }
        path.reverse();
        path
    }

    /// Recorded child frame positions for history/snapshots (document order,
    /// bounded to 16 entries and 2 KiB URLs).
    pub fn history_entries(&self) -> Vec<FrameHistoryEntry> {
        let mut out = Vec::new();
        self.collect_history_root(&mut out);
        out
    }

    fn collect_history_root(&self, out: &mut Vec<FrameHistoryEntry>) {
        for id in &self.root_children {
            if out.len() >= FRAME_HISTORY_MAX_ENTRIES {
                break;
            }
            self.collect_history(*id, &[], out);
        }
    }

    fn collect_history(&self, id: FrameId, parent_path: &[u16], out: &mut Vec<FrameHistoryEntry>) {
        if out.len() >= FRAME_HISTORY_MAX_ENTRIES {
            return;
        }
        let Some(doc) = self.frames.get(&id) else {
            return;
        };
        let index = match doc.parent {
            None => self.root_children.iter().position(|f| *f == id),
            Some(parent) => self
                .frames
                .get(&parent)
                .and_then(|p| p.child_order.iter().position(|f| *f == id)),
        };
        let mut path = parent_path.to_vec();
        path.push(index.unwrap_or(0).min(u16::MAX as usize) as u16);
        out.push(FrameHistoryEntry::new(
            doc.name.clone(),
            path.clone(),
            truncate_history_url(&doc.url),
            doc.scroll.x,
            doc.scroll.y,
        ));
        for child in &doc.child_order {
            if out.len() >= FRAME_HISTORY_MAX_ENTRIES {
                break;
            }
            self.collect_history(*child, &path, out);
        }
    }

    /// Aggregate retained HTML bytes across child frames.
    pub fn used_html_bytes(&self) -> usize {
        self.frames
            .values()
            .map(|doc| doc.html_bytes)
            .fold(0usize, usize::saturating_add)
    }

    /// Aggregate DOM nodes across child frames.
    pub fn used_dom_nodes(&self) -> usize {
        self.frames
            .values()
            .map(|doc| doc.dom.len())
            .fold(0usize, usize::saturating_add)
    }

    /// Aggregate layout boxes across child frames.
    pub fn used_layout_boxes(&self) -> usize {
        self.frames
            .values()
            .map(|doc| doc.layout.box_count())
            .fold(0usize, usize::saturating_add)
    }

    /// Aggregate display list items across child frames.
    pub fn used_display_items(&self) -> usize {
        self.frames
            .values()
            .map(|doc| doc.display_list.len())
            .fold(0usize, usize::saturating_add)
    }

    /// Remove a frame and all of its descendants.
    pub fn remove_subtree(&mut self, id: FrameId) {
        let Some(doc) = self.frames.remove(&id) else {
            return;
        };
        if let Some(parent) = doc.parent {
            if let Some(parent_doc) = self.frames.get_mut(&parent) {
                parent_doc.children.retain(|_, child| *child != id);
                parent_doc.child_order.retain(|child| *child != id);
            }
        } else {
            self.root_children_by_node.retain(|_, child| *child != id);
            self.root_children.retain(|child| *child != id);
        }
        for child in doc.child_order {
            self.remove_subtree(child);
        }
    }

    /// Drop all child frames.
    pub fn clear(&mut self) {
        self.frames.clear();
        self.root_children.clear();
        self.root_children_by_node.clear();
    }

    fn allocate_id(&mut self) -> FrameId {
        let id = FrameId(self.next_id.max(1));
        self.next_id = id.0.wrapping_add(1).max(1);
        id
    }

    /// Total estimated memory across child frames (doc categories + overhead).
    pub fn estimated_bytes(&self) -> usize {
        let mut total = std::mem::size_of::<Self>()
            .saturating_add(
                self.frames
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(FrameId, FrameDocument)>()),
            )
            .saturating_add(
                self.root_children
                    .capacity()
                    .saturating_mul(std::mem::size_of::<FrameId>()),
            )
            .saturating_add(
                self.root_children_by_node
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(NodeId, FrameId)>()),
            );
        for doc in self.frames.values() {
            total = total
                .saturating_add(doc.estimated_bytes())
                .saturating_add(doc.overhead_bytes());
        }
        total
    }
}

fn truncate_history_url(url: &Url) -> Url {
    if url.as_str().len() <= FRAME_HISTORY_URL_MAX_BYTES {
        return url.clone();
    }
    let mut cleaned = url.clone();
    cleaned.set_query(None);
    cleaned.set_fragment(None);
    if cleaned.as_str().len() <= FRAME_HISTORY_URL_MAX_BYTES {
        return cleaned;
    }
    if let Some(origin) = origin_of(url) {
        if let Ok(root) = Url::parse(&format!("{origin}/")) {
            if root.as_str().len() <= FRAME_HISTORY_URL_MAX_BYTES {
                return root;
            }
        }
    }
    crate::util::about_blank_url()
}

/// Shared tab services passed to child-frame loading and layout.
pub(crate) struct FrameServices<'a> {
    pub net: &'a NetClient,
    pub storage: Option<&'a Arc<Mutex<Storage>>>,
    pub rasterizer: &'a mut Rasterizer,
    pub cfg: &'a EngineConfig,
    pub cancellation: &'a CancellationToken,
    pub next_image_id: &'a mut u64,
    pub blocked_count: &'a mut u32,
    pub web_font_bytes: &'a mut usize,
    pub loaded_web_fonts: &'a mut FxHashMap<String, LoadedWebFont>,
    pub deadline: Option<Instant>,
}

/// Immutable context for the root document, used as the ancestor of root
/// children.
#[derive(Clone)]
pub(crate) struct RootFrameContext {
    pub url: Url,
    pub base_url: Url,
    pub origin: FrameOrigin,
    pub security: SecurityState,
    pub csp: Option<CspPolicy>,
    pub scroll: Point,
    pub viewport: Size,
}

impl RootFrameContext {
    fn parent_info(&self) -> ParentFrameInfo {
        ParentFrameInfo {
            id: FrameId::ROOT,
            depth: 0,
            url: self.url.clone(),
            base_url: self.base_url.clone(),
            origin: self.origin.clone(),
            security: self.security,
            csp: self.csp.clone(),
            scroll: self.scroll,
            viewport: self.viewport,
            ancestors: vec![self.url.clone()],
        }
    }
}

/// Embedding parent information for one child browsing context.
#[derive(Clone)]
struct ParentFrameInfo {
    id: FrameId,
    depth: usize,
    url: Url,
    base_url: Url,
    origin: FrameOrigin,
    security: SecurityState,
    csp: Option<CspPolicy>,
    scroll: Point,
    viewport: Size,
    /// Effective ancestor URLs from root through the direct parent.
    ancestors: Vec<Url>,
}

/// Budget usage of temporarily removed ancestor documents while recursively
/// syncing children.
#[derive(Clone, Copy, Default)]
struct ReservedUsage {
    slots: usize,
    html_bytes: usize,
    dom_nodes: usize,
    layout_boxes: usize,
}

#[derive(Clone, Copy, Default)]
struct BudgetRemaining {
    html_bytes: usize,
    dom_nodes: usize,
    layout_boxes: usize,
}

/// Metadata for one `<frame>` / `<iframe>` owner in document order.
#[derive(Clone)]
struct OwnerEntry {
    node: NodeId,
    kind: FrameKind,
    name: String,
    sandbox: Option<SandboxFlags>,
    src: Option<String>,
    srcdoc: Option<String>,
    lazy: LazyState,
    referrer_policy: Option<String>,
    viewport: Size,
    fingerprint: u64,
}

#[derive(Clone)]
struct FrameMeta {
    id: FrameId,
    parent: Option<FrameId>,
    owner_node: Option<NodeId>,
    name: String,
    kind: FrameKind,
    sandbox: Option<SandboxFlags>,
    viewport: Size,
    lazy: LazyState,
    owner_fingerprint: u64,
}

impl FrameMeta {
    fn from_owner(owner: &OwnerEntry, id: FrameId, parent: FrameId) -> Self {
        Self {
            id,
            parent: if parent == FrameId::ROOT {
                None
            } else {
                Some(parent)
            },
            owner_node: Some(owner.node),
            name: owner.name.clone(),
            kind: owner.kind,
            sandbox: owner.sandbox,
            viewport: owner.viewport,
            lazy: owner.lazy,
            owner_fingerprint: owner.fingerprint,
        }
    }

    fn from_doc(doc: &FrameDocument) -> Self {
        Self {
            id: doc.id,
            parent: doc.parent,
            owner_node: doc.owner_node,
            name: doc.name.clone(),
            kind: doc.kind,
            sandbox: doc.sandbox,
            viewport: doc.viewport,
            lazy: doc.lazy,
            owner_fingerprint: doc.owner_fingerprint,
        }
    }
}

enum FrameLoadRequest {
    Owner(OwnerEntry),
    Navigate {
        url: Url,
        post: Option<PostRequest>,
        source_url: Url,
        referrer_policy: Option<String>,
    },
}

fn collect_owners(dom: &DomTree, layout: &LayoutTree) -> Vec<OwnerEntry> {
    let mut out = Vec::new();
    for node in dom.descendants(NodeId::ROOT) {
        let Some(tag) = dom.tag_name(node) else {
            continue;
        };
        let tag_lower = tag.to_ascii_lowercase();
        if tag_lower != "frame" && tag_lower != "iframe" {
            continue;
        }
        let tag_frame = tag_lower == "frame";
        let srcdoc = dom.get_attribute(node, "srcdoc").map(str::to_string);
        let src = dom
            .get_attribute(node, "src")
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        let kind = if srcdoc.is_some() {
            FrameKind::Srcdoc
        } else if src
            .as_deref()
            .is_none_or(|raw| raw.eq_ignore_ascii_case("about:blank"))
        {
            FrameKind::AboutBlank
        } else if tag_frame {
            FrameKind::Frame
        } else {
            FrameKind::Iframe
        };
        let name = dom
            .get_attribute(node, "name")
            .unwrap_or("")
            .trim()
            .to_string();
        let sandbox = dom
            .get_attribute(node, "sandbox")
            .map(SandboxFlags::from_attribute);
        let lazy = if !tag_frame
            && dom
                .get_attribute(node, "loading")
                .is_some_and(|value| value.trim().eq_ignore_ascii_case("lazy"))
        {
            LazyState::Lazy {
                near_viewport: false,
            }
        } else {
            LazyState::Eager
        };
        let referrer_policy = dom
            .get_attribute(node, "referrerpolicy")
            .map(|value| value.trim().to_string());
        let viewport = layout
            .frame_content_rect(node)
            .map(|rect| Size::new(rect.width.max(0.0), rect.height.max(0.0)))
            .unwrap_or(Size::new(300.0, 150.0));
        let fingerprint = owner_fingerprint(tag_frame, kind, src.as_deref(), srcdoc.as_deref());
        out.push(OwnerEntry {
            node,
            kind,
            name,
            sandbox,
            src,
            srcdoc,
            lazy,
            referrer_policy,
            viewport,
            fingerprint,
        });
    }
    out
}

fn owner_fingerprint(
    tag_frame: bool,
    kind: FrameKind,
    src: Option<&str>,
    srcdoc: Option<&str>,
) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    let mut mix = |bytes: &[u8]| {
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x100000001b3);
    };
    mix(&[u8::from(tag_frame), kind as u8]);
    mix(src.unwrap_or("").as_bytes());
    mix(srcdoc.unwrap_or("").as_bytes());
    hash
}

fn media_context_for(viewport: Size, prefers_dark: bool) -> MediaContext {
    MediaContext {
        viewport_width: if viewport.width.is_finite() {
            viewport.width.max(1.0)
        } else {
            1.0
        },
        viewport_height: if viewport.height.is_finite() {
            viewport.height.max(1.0)
        } else {
            1.0
        },
        prefers_dark,
        prefers_reduced_motion: false,
    }
}

fn empty_layout_for(
    viewport: Size,
    text_engine: &mut TextEngine,
    prefers_dark: bool,
) -> (DomTree, StyleTree, LayoutTree) {
    let dom = DomTree::new();
    let media = media_context_for(viewport, prefers_dark);
    let styles = browser_css::compute_styles(&dom, &[], &media);
    let layout = LayoutTree::layout(
        &dom,
        &styles,
        &LayoutContext {
            viewport,
            zoom: 1.0,
            media,
        },
        text_engine,
        &browser_layout::NoImages,
    );
    (dom, styles, layout)
}

#[allow(clippy::too_many_arguments)]
fn placeholder_document(
    meta: FrameMeta,
    load: FrameLoadState,
    url: Url,
    base_url: Url,
    origin: FrameOrigin,
    security: SecurityState,
    csp: Option<CspPolicy>,
    text_engine: &mut TextEngine,
    prefers_dark: bool,
) -> FrameDocument {
    let (dom, styles, layout) = empty_layout_for(meta.viewport, text_engine, prefers_dark);
    let generation = dom.generation();
    FrameDocument {
        id: meta.id,
        parent: meta.parent,
        owner_node: meta.owner_node,
        name: meta.name,
        kind: meta.kind,
        sandbox: meta.sandbox,
        viewport: meta.viewport,
        scroll: Point::ZERO,
        url,
        base_url,
        origin,
        title: String::new(),
        security,
        csp,
        dom,
        styles,
        sheets: None,
        style_index: None,
        container_sizes: ContainerSizeMap::default(),
        layout,
        display_list: DisplayList::new(),
        display_list_valid: false,
        generation,
        images: FxHashMap::default(),
        url_images: FxHashMap::default(),
        failed_background_urls: FxHashSet::default(),
        external_css: Vec::new(),
        blocker_css: String::new(),
        children: FxHashMap::default(),
        child_order: Vec::new(),
        load,
        load_generation: 0,
        lazy: meta.lazy,
        last_visible: None,
        hover_chain: Vec::new(),
        selection: None,
        focused: None,
        pending_hover_generation: None,
        js: None,
        has_base_element: false,
        html_bytes: 0,
        owner_fingerprint: meta.owner_fingerprint,
    }
}

fn compute_origin(
    kind: FrameKind,
    url: &Url,
    parent_origin: &FrameOrigin,
    sandbox: Option<SandboxFlags>,
) -> FrameOrigin {
    if sandbox.is_some_and(|flags| !flags.allows_same_origin()) {
        return FrameOrigin::Opaque;
    }
    match kind {
        FrameKind::Srcdoc | FrameKind::AboutBlank => parent_origin.clone(),
        FrameKind::Frame | FrameKind::Iframe => FrameOrigin::from_url(url),
    }
}

fn is_about_blank_url(url: &Url) -> bool {
    url.scheme().eq_ignore_ascii_case("about")
        && url.path().trim_matches('/').eq_ignore_ascii_case("blank")
}

fn effective_ancestor_url(kind: FrameKind, url: &Url, origin: &FrameOrigin) -> Url {
    if matches!(kind, FrameKind::Srcdoc | FrameKind::AboutBlank) {
        if let FrameOrigin::Tuple(tuple) = origin {
            if let Ok(parsed) = Url::parse(&format!("{tuple}/")) {
                return parsed;
            }
        }
    }
    url.clone()
}

struct FrameImageResolver<'a> {
    node_images: &'a FxHashMap<NodeId, (ImageId, Size)>,
    url_images: &'a FxHashMap<String, (ImageId, Size)>,
    base_url: &'a Url,
}

impl browser_layout::ImageResolver for FrameImageResolver<'_> {
    fn image(&self, node: NodeId) -> Option<(ImageId, Size)> {
        self.node_images.get(&node).copied()
    }

    fn background_image(
        &self,
        _node: NodeId,
        url: &str,
        base: Option<&str>,
    ) -> Option<(ImageId, Size)> {
        let base = base
            .and_then(|value| Url::parse(value).ok())
            .unwrap_or_else(|| self.base_url.clone());
        let abs = crate::load::resolve_url(&base, url)?;
        self.url_images.get(abs.as_str()).copied()
    }
}

fn compute_frame_sheets_and_styles(
    dom: &DomTree,
    external_css: &[(String, Origin, Option<String>)],
    blocker_css: &str,
    media: &MediaContext,
    base_url: &Url,
    container_sizes: Option<&ContainerSizeMap>,
) -> (Vec<StyleSheet>, StyleIndex, StyleTree) {
    let mut sheets = browser_css::build_document_stylesheets_with_bases(
        dom,
        external_css,
        blocker_css,
        media,
        Some(base_url.as_str()),
    );
    sheets.extend(browser_css::build_shadow_stylesheets(
        dom,
        media,
        Some(base_url.as_str()),
    ));
    let index = StyleIndex::new(&sheets);
    let styles = browser_css::compute_styles_with_index_and_container_sizes(
        dom,
        &sheets,
        media,
        &index,
        container_sizes,
    );
    (sheets, index, styles)
}

fn collect_container_sizes_for(
    dom: &DomTree,
    styles: &StyleTree,
    layout: &LayoutTree,
) -> ContainerSizeMap {
    let mut sizes = ContainerSizeMap::default();
    let roots = std::iter::once(NodeId::ROOT).chain(dom.shadow_roots());
    for root in roots {
        for node in dom.descendants(root) {
            if !dom.is_element(node) {
                continue;
            }
            let Some(style) = styles.get(node) else {
                continue;
            };
            let container_type = style.container_type();
            if container_type == ContainerType::Normal {
                continue;
            }
            let Some(rect) = layout.node_content_rect(node) else {
                continue;
            };
            let width = if rect.width.is_finite() {
                rect.width.max(0.0)
            } else {
                0.0
            };
            let height = if container_type == ContainerType::Size {
                Some(if rect.height.is_finite() {
                    rect.height.max(0.0)
                } else {
                    0.0
                })
            } else {
                None
            };
            sizes.insert(node, browser_css::ContainerSize { width, height });
        }
    }
    sizes
}

fn styles_use_container(styles: &StyleTree, index: Option<&StyleIndex>) -> bool {
    index.is_some_and(|index| index.uses_container())
        || styles
            .iter()
            .any(|(_, style)| style.container_type() != ContainerType::Normal)
}

#[allow(clippy::too_many_arguments)]
fn layout_frame_document_inner(
    dom: &DomTree,
    styles: &StyleTree,
    images: &FxHashMap<NodeId, (ImageId, Size)>,
    url_images: &FxHashMap<String, (ImageId, Size)>,
    base_url: &Url,
    viewport: Size,
    media: &MediaContext,
    text_engine: &mut TextEngine,
) -> LayoutTree {
    let resolver = FrameImageResolver {
        node_images: images,
        url_images,
        base_url,
    };
    LayoutTree::layout(
        dom,
        styles,
        &LayoutContext {
            viewport,
            zoom: 1.0,
            media: *media,
        },
        text_engine,
        &resolver,
    )
}

/// Recompute styles and layout for an existing child document (viewport
/// change or hover style change) using its cached parsed stylesheets when
/// available.
pub(crate) fn relayout_frame_document(
    doc: &mut FrameDocument,
    text_engine: &mut TextEngine,
    cfg: &EngineConfig,
) {
    let media = media_context_for(doc.viewport, cfg.prefers_dark);
    let has_media_style = doc.dom.descendants(NodeId::ROOT).into_iter().any(|node| {
        doc.dom
            .tag_name(node)
            .is_some_and(|tag| tag.eq_ignore_ascii_case("style"))
            && doc.dom.has_attribute(node, "media")
    });
    if has_media_style {
        doc.sheets = None;
        doc.style_index = None;
    }
    if doc.sheets.is_none() || doc.style_index.is_none() {
        let (sheets, index, styles) = compute_frame_sheets_and_styles(
            &doc.dom,
            &doc.external_css,
            &doc.blocker_css,
            &media,
            &doc.base_url,
            if doc.container_sizes.is_empty() {
                None
            } else {
                Some(&doc.container_sizes)
            },
        );
        doc.sheets = Some(sheets);
        doc.style_index = Some(index);
        doc.styles = styles;
    } else {
        let use_container = styles_use_container(&doc.styles, doc.style_index.as_ref());
        let container_sizes = if use_container && !doc.container_sizes.is_empty() {
            Some(&doc.container_sizes)
        } else {
            None
        };
        if let (Some(sheets), Some(index)) = (doc.sheets.as_ref(), doc.style_index.as_ref()) {
            doc.styles = browser_css::compute_styles_with_index_and_container_sizes(
                &doc.dom,
                sheets,
                &media,
                index,
                container_sizes,
            );
        }
    }
    let mut layout = layout_frame_document_inner(
        &doc.dom,
        &doc.styles,
        &doc.images,
        &doc.url_images,
        &doc.base_url,
        doc.viewport,
        &media,
        text_engine,
    );
    if styles_use_container(&doc.styles, doc.style_index.as_ref()) {
        let sizes = collect_container_sizes_for(&doc.dom, &doc.styles, &layout);
        if !sizes.is_empty() && sizes != doc.container_sizes {
            if let (Some(sheets), Some(index)) = (doc.sheets.as_ref(), doc.style_index.as_ref()) {
                doc.styles = browser_css::compute_styles_with_index_and_container_sizes(
                    &doc.dom,
                    sheets,
                    &media,
                    index,
                    Some(&sizes),
                );
                doc.container_sizes = sizes;
                layout = layout_frame_document_inner(
                    &doc.dom,
                    &doc.styles,
                    &doc.images,
                    &doc.url_images,
                    &doc.base_url,
                    doc.viewport,
                    &media,
                    text_engine,
                );
            }
        } else {
            doc.container_sizes = sizes;
        }
    } else {
        doc.container_sizes.clear();
    }
    doc.layout = layout;
    doc.clamp_scroll();
    doc.display_list_valid = false;
    doc.generation = doc.dom.generation();
    doc.pending_hover_generation = None;
}

/// Recompute child hover styles using cached sheets; returns whether computed
/// styles changed.
pub(crate) fn recompute_frame_hover_styles(doc: &mut FrameDocument, cfg: &EngineConfig) -> bool {
    if doc
        .style_index
        .as_ref()
        .is_some_and(|index| !index.uses_hover())
    {
        doc.pending_hover_generation = None;
        return false;
    }
    let media = media_context_for(doc.viewport, cfg.prefers_dark);
    let (Some(sheets), Some(index)) = (doc.sheets.as_ref(), doc.style_index.as_ref()) else {
        return true;
    };
    let container_sizes = if doc.container_sizes.is_empty() {
        None
    } else {
        Some(&doc.container_sizes)
    };
    let styles = browser_css::compute_styles_with_index_and_container_sizes(
        &doc.dom,
        sheets,
        &media,
        index,
        container_sizes,
    );
    if crate::page::style_trees_equal(&doc.styles, &styles) {
        false
    } else {
        doc.styles = styles;
        true
    }
}

fn rebuild_frame_display_list_with(
    doc: &mut FrameDocument,
    highlight: Option<&FindHighlight>,
    selection: Option<&SelectionHighlight>,
) {
    doc.display_list =
        doc.layout
            .build_display_list_with_selection(&doc.dom, &doc.styles, highlight, selection);
    doc.display_list_valid = true;
}

fn child_selection_highlight(doc: &FrameDocument) -> Option<SelectionHighlight> {
    doc.selection
        .and_then(|selection| doc.layout.selection_highlight(selection))
}

fn about_srcdoc_url() -> Url {
    Url::parse("about:srcdoc").unwrap_or_else(|_| crate::util::about_blank_url())
}

fn strip_fragment(url: &Url) -> Url {
    let mut out = url.clone();
    out.set_fragment(None);
    out
}

fn origin_url(url: &Url) -> Option<Url> {
    origin_of(url).and_then(|origin| Url::parse(&format!("{origin}/")).ok())
}

fn referrer_for_policy(policy: Option<&str>, source: &Url, target: &Url) -> Option<Url> {
    if !matches!(source.scheme(), "http" | "https") {
        return None;
    }
    let same = crate::load::same_origin(source, target);
    let downgrade = source.scheme() == "https" && target.scheme() == "http";
    match policy.unwrap_or("").trim().to_ascii_lowercase().as_str() {
        "no-referrer" => None,
        "origin" => origin_url(source),
        "same-origin" => same.then(|| strip_fragment(source)),
        "strict-origin" => {
            if downgrade {
                None
            } else {
                origin_url(source)
            }
        }
        "strict-origin-when-cross-origin" => {
            if same {
                Some(strip_fragment(source))
            } else if downgrade {
                None
            } else {
                origin_url(source)
            }
        }
        "unsafe-url" => Some(strip_fragment(source)),
        _ => Some(strip_fragment(source)),
    }
}

#[allow(clippy::too_many_arguments)]
fn failed_frame_doc(
    meta: &FrameMeta,
    _parent: &ParentFrameInfo,
    failure: FrameFailure,
    url: Url,
    base_url: Url,
    origin: FrameOrigin,
    security: SecurityState,
    csp: Option<CspPolicy>,
    text_engine: &mut TextEngine,
    prefers_dark: bool,
) -> FrameDocument {
    placeholder_document(
        meta.clone(),
        FrameLoadState::Failed(failure),
        url,
        base_url,
        origin,
        security,
        csp,
        text_engine,
        prefers_dark,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_frame_document(
    meta: FrameMeta,
    request: FrameLoadRequest,
    parent: &ParentFrameInfo,
    services: &mut FrameServices<'_>,
    limits: &FrameLimits,
    remaining: &BudgetRemaining,
    _depth: usize,
) -> FrameDocument {
    let viewport = meta.viewport;
    let prefers_dark = services.cfg.prefers_dark;
    let _ = &services.storage;
    let mut kind;
    let mut source_url = parent.url.clone();
    let referrer_policy;
    let mut post: Option<PostRequest> = None;
    let mut local_html: Option<String> = None;
    let mut network_url: Option<Url> = None;
    let mut requested_url = crate::util::about_blank_url();

    match request {
        FrameLoadRequest::Owner(owner) => {
            kind = owner.kind;
            referrer_policy = owner.referrer_policy.clone();
            match kind {
                FrameKind::Srcdoc => {
                    let raw = owner.srcdoc.unwrap_or_default();
                    let url = about_srcdoc_url();
                    if raw.len() > limits.max_srcdoc_bytes || raw.len() > remaining.html_bytes {
                        let origin = compute_origin(kind, &url, &parent.origin, meta.sandbox);
                        return failed_frame_doc(
                            &meta,
                            parent,
                            FrameFailure::TooLarge,
                            url,
                            parent.base_url.clone(),
                            origin,
                            parent.security,
                            parent.csp.clone(),
                            services.rasterizer.text_engine_mut(),
                            prefers_dark,
                        );
                    }
                    requested_url = url;
                    local_html = Some(raw);
                }
                FrameKind::AboutBlank => {
                    requested_url = crate::util::about_blank_url();
                    local_html = Some(String::new());
                }
                FrameKind::Frame | FrameKind::Iframe => {
                    let raw = owner.src.unwrap_or_default();
                    if raw.trim().is_empty() {
                        kind = FrameKind::AboutBlank;
                        requested_url = crate::util::about_blank_url();
                        local_html = Some(String::new());
                    } else {
                        let Some(url) = crate::load::resolve_url(&parent.base_url, &raw) else {
                            let origin =
                                compute_origin(kind, &requested_url, &parent.origin, meta.sandbox);
                            return failed_frame_doc(
                                &meta,
                                parent,
                                FrameFailure::Unsupported,
                                requested_url,
                                parent.base_url.clone(),
                                origin,
                                parent.security,
                                parent.csp.clone(),
                                services.rasterizer.text_engine_mut(),
                                prefers_dark,
                            );
                        };
                        if is_about_blank_url(&url) {
                            kind = FrameKind::AboutBlank;
                            requested_url = url;
                            local_html = Some(String::new());
                        } else {
                            requested_url = url.clone();
                            network_url = Some(url);
                        }
                    }
                }
            }
        }
        FrameLoadRequest::Navigate {
            url,
            post: request_post,
            source_url: initiator,
            referrer_policy: policy,
        } => {
            kind = if is_about_blank_url(&url) {
                FrameKind::AboutBlank
            } else if meta.kind == FrameKind::Frame {
                FrameKind::Frame
            } else {
                FrameKind::Iframe
            };
            requested_url = url.clone();
            source_url = initiator;
            referrer_policy = policy;
            post = request_post;
            if kind == FrameKind::AboutBlank {
                local_html = Some(String::new());
            } else {
                network_url = Some(url);
            }
        }
    }

    let mut url = requested_url.clone();
    let mut base_url = parent.base_url.clone();
    let mut origin = compute_origin(kind, &url, &parent.origin, meta.sandbox);
    let mut security = parent.security;
    let mut csp = parent.csp.clone();
    let mut has_base_element = false;
    let mut html = String::new();
    let mut html_bytes = 0usize;

    if let Some(local) = local_html {
        html_bytes = local.len();
        html = local;
    } else if let Some(child_url) = network_url {
        if let Some(parent_csp) = &parent.csp {
            if !parent_csp.allows(ResourceType::Frame, &child_url, &parent.url) {
                return failed_frame_doc(
                    &meta,
                    parent,
                    FrameFailure::Csp,
                    child_url,
                    parent.base_url.clone(),
                    compute_origin(kind, &requested_url, &parent.origin, meta.sandbox),
                    parent.security,
                    parent.csp.clone(),
                    services.rasterizer.text_engine_mut(),
                    prefers_dark,
                );
            }
        }
        if crate::load::web_to_local_blocked(&parent.url, &child_url) {
            return failed_frame_doc(
                &meta,
                parent,
                FrameFailure::Blocked,
                child_url,
                parent.base_url.clone(),
                compute_origin(kind, &requested_url, &parent.origin, meta.sandbox),
                parent.security,
                parent.csp.clone(),
                services.rasterizer.text_engine_mut(),
                prefers_dark,
            );
        }
        if remaining.dom_nodes == 0 {
            return failed_frame_doc(
                &meta,
                parent,
                FrameFailure::NodeCap,
                child_url,
                parent.base_url.clone(),
                compute_origin(kind, &requested_url, &parent.origin, meta.sandbox),
                parent.security,
                parent.csp.clone(),
                services.rasterizer.text_engine_mut(),
                prefers_dark,
            );
        }
        if services.cancellation.is_cancelled()
            || services
                .deadline
                .is_some_and(|deadline| Instant::now() >= deadline)
        {
            return failed_frame_doc(
                &meta,
                parent,
                FrameFailure::Timeout,
                child_url,
                parent.base_url.clone(),
                compute_origin(kind, &requested_url, &parent.origin, meta.sandbox),
                parent.security,
                parent.csp.clone(),
                services.rasterizer.text_engine_mut(),
                prefers_dark,
            );
        }
        let referrer = referrer_for_policy(referrer_policy.as_deref(), &source_url, &child_url);
        let suppress_referer_source =
            referrer.is_none() && matches!(source_url.scheme(), "http" | "https");
        let mut fetch = match post {
            Some(post) => FetchRequest::post(child_url.clone(), post.body, &post.content_type)
                .with_resource_type(ResourceType::Frame),
            None => FetchRequest::frame(child_url.clone()),
        }
        .with_cancellation(services.cancellation.clone());
        if !suppress_referer_source {
            fetch = fetch.with_source_url(source_url);
        }
        if let Some(referrer) = referrer {
            fetch = fetch.with_referrer(referrer);
        }
        let response = match services.net.fetch_blocking(fetch) {
            Ok(response) => response,
            Err(NetError::Blocked { .. }) => {
                *services.blocked_count = services.blocked_count.saturating_add(1);
                return failed_frame_doc(
                    &meta,
                    parent,
                    FrameFailure::Blocked,
                    child_url,
                    parent.base_url.clone(),
                    compute_origin(kind, &requested_url, &parent.origin, meta.sandbox),
                    parent.security,
                    parent.csp.clone(),
                    services.rasterizer.text_engine_mut(),
                    prefers_dark,
                );
            }
            Err(NetError::Cancelled) => {
                let failure = if services
                    .deadline
                    .is_some_and(|deadline| Instant::now() >= deadline)
                {
                    FrameFailure::Timeout
                } else {
                    FrameFailure::Network
                };
                return failed_frame_doc(
                    &meta,
                    parent,
                    failure,
                    child_url,
                    parent.base_url.clone(),
                    compute_origin(kind, &requested_url, &parent.origin, meta.sandbox),
                    parent.security,
                    parent.csp.clone(),
                    services.rasterizer.text_engine_mut(),
                    prefers_dark,
                );
            }
            Err(_) => {
                return failed_frame_doc(
                    &meta,
                    parent,
                    FrameFailure::Network,
                    child_url,
                    parent.base_url.clone(),
                    compute_origin(kind, &requested_url, &parent.origin, meta.sandbox),
                    parent.security,
                    parent.csp.clone(),
                    services.rasterizer.text_engine_mut(),
                    prefers_dark,
                );
            }
        };
        if services
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            return failed_frame_doc(
                &meta,
                parent,
                FrameFailure::Timeout,
                response.url,
                parent.base_url.clone(),
                compute_origin(kind, &requested_url, &parent.origin, meta.sandbox),
                parent.security,
                parent.csp.clone(),
                services.rasterizer.text_engine_mut(),
                prefers_dark,
            );
        }
        let final_url = response.url.clone();
        let child_security = crate::load::security_for_url(&final_url, response.https_fallback);
        let child_origin = compute_origin(kind, &final_url, &parent.origin, meta.sandbox);
        if response.content_disposition_is_attachment() {
            return failed_frame_doc(
                &meta,
                parent,
                FrameFailure::Unsupported,
                final_url,
                parent.base_url.clone(),
                child_origin,
                child_security,
                parent.csp.clone(),
                services.rasterizer.text_engine_mut(),
                prefers_dark,
            );
        }
        if response.body.len() > limits.max_html_bytes {
            return failed_frame_doc(
                &meta,
                parent,
                FrameFailure::TooLarge,
                final_url,
                parent.base_url.clone(),
                child_origin,
                child_security,
                parent.csp.clone(),
                services.rasterizer.text_engine_mut(),
                prefers_dark,
            );
        }
        let child_csp = response
            .header("content-security-policy")
            .and_then(CspPolicy::parse_header);
        if let Some(policy) = &child_csp {
            for ancestor in &parent.ancestors {
                if !policy.allows_frame_ancestor(ancestor, &final_url) {
                    return failed_frame_doc(
                        &meta,
                        parent,
                        FrameFailure::Csp,
                        final_url,
                        parent.base_url.clone(),
                        child_origin,
                        child_security,
                        child_csp.clone(),
                        services.rasterizer.text_engine_mut(),
                        prefers_dark,
                    );
                }
            }
        }
        if !browser_net::x_frame_options_allows(&response.headers, &final_url, &parent.ancestors) {
            return failed_frame_doc(
                &meta,
                parent,
                FrameFailure::XFrameOptions,
                final_url,
                parent.base_url.clone(),
                child_origin,
                child_security,
                child_csp.clone(),
                services.rasterizer.text_engine_mut(),
                prefers_dark,
            );
        }
        let charset = response.charset.clone();
        let decoded = decode_html_bytes(&response.body, charset.as_deref());
        drop(response);
        if decoded.len() > limits.max_html_bytes || decoded.len() > remaining.html_bytes {
            return failed_frame_doc(
                &meta,
                parent,
                FrameFailure::TooLarge,
                final_url,
                parent.base_url.clone(),
                child_origin,
                child_security,
                child_csp.clone(),
                services.rasterizer.text_engine_mut(),
                prefers_dark,
            );
        }
        html_bytes = decoded.len();
        html = decoded;
        url = final_url.clone();
        base_url = final_url;
        origin = child_origin;
        security = child_security;
        csp = child_csp;
    }

    if html.len() > remaining.html_bytes {
        return failed_frame_doc(
            &meta,
            parent,
            FrameFailure::TooLarge,
            url,
            parent.base_url.clone(),
            origin,
            security,
            csp,
            services.rasterizer.text_engine_mut(),
            prefers_dark,
        );
    }

    let node_cap = limits.max_dom_nodes.min(remaining.dom_nodes);
    if node_cap == 0 {
        return failed_frame_doc(
            &meta,
            parent,
            FrameFailure::NodeCap,
            url,
            parent.base_url.clone(),
            origin,
            security,
            csp,
            services.rasterizer.text_engine_mut(),
            prefers_dark,
        );
    }
    let parse_limit = node_cap.saturating_add(1).min(browser_dom::MAX_NODES);
    let parse_options = ParseOptions {
        scripting_enabled: false,
        frames_enabled: true,
        max_nodes: parse_limit,
        ..ParseOptions::default()
    };
    let parsed = parse_document_with_options(&html, &parse_options);
    drop(html);
    let mut dom = parsed.dom;
    if dom.len() > node_cap {
        return failed_frame_doc(
            &meta,
            parent,
            FrameFailure::NodeCap,
            url,
            parent.base_url.clone(),
            origin,
            security,
            csp,
            services.rasterizer.text_engine_mut(),
            prefers_dark,
        );
    }
    forms::ensure_form_states(&mut dom);

    // Resolve `<base href>`.
    for node in dom.descendants(NodeId::ROOT) {
        if dom
            .tag_name(node)
            .is_some_and(|tag| tag.eq_ignore_ascii_case("base"))
        {
            if let Some(href) = dom.get_attribute(node, "href") {
                let href = href.trim();
                if !href.is_empty() {
                    if let Ok(base) = base_url.join(href) {
                        base_url = base;
                        has_base_element = true;
                        break;
                    }
                }
            }
        }
    }
    let title = crate::load::extract_title(&dom);

    let mut blocker_css = String::new();
    if services.cfg.config.blocker.enabled && services.cfg.config.blocker.cosmetic_filtering {
        let host = url.host_str().unwrap_or("");
        if !host.is_empty() && !services.net.is_host_allowlisted(host) {
            blocker_css = services.net.cosmetic_css_for(host);
        }
    }

    let media = media_context_for(viewport, prefers_dark);
    let mut external_css = Vec::new();
    let mut document_font_faces = Vec::new();
    crate::load::load_document_stylesheets_into(crate::load::StylesheetLoadInput {
        net: services.net,
        dom: &dom,
        base_url: &base_url,
        csp: csp.as_ref(),
        doc_url: &url,
        token: services.cancellation,
        media: &media,
        external_css: &mut external_css,
        document_font_faces: &mut document_font_faces,
        blocked_count: &mut *services.blocked_count,
    });
    let faces = std::mem::take(&mut document_font_faces);
    let web_font_budget = crate::config::mib(services.cfg.config.memory.web_font_cache_mb);
    crate::load::load_document_web_fonts_into(crate::load::WebFontLoadInput {
        load_web_fonts: services.cfg.config.general.load_web_fonts,
        budget_bytes: web_font_budget,
        net: services.net,
        csp: csp.as_ref(),
        doc_url: &url,
        token: services.cancellation,
        rasterizer: &mut *services.rasterizer,
        loaded_web_fonts: &mut *services.loaded_web_fonts,
        web_font_bytes: &mut *services.web_font_bytes,
        blocked_count: &mut *services.blocked_count,
        faces,
    });

    let (sheets, style_index, mut styles) =
        compute_frame_sheets_and_styles(&dom, &external_css, &blocker_css, &media, &base_url, None);
    let mut images = FxHashMap::default();
    let mut url_images = FxHashMap::default();
    let mut failed_background_urls = FxHashSet::default();
    {
        let mut loader = crate::load::DocumentImageLoader {
            dom: &dom,
            styles: &styles,
            base_url: &base_url,
            csp: csp.as_ref(),
            doc_url: &url,
            token: Some(services.cancellation),
            net: services.net,
            rasterizer: &mut *services.rasterizer,
            next_image_id: &mut *services.next_image_id,
            blocked_count: &mut *services.blocked_count,
            images: &mut images,
            url_images: &mut url_images,
            failed_background_urls: &mut failed_background_urls,
        };
        loader.load_images();
        loader.load_backgrounds();
    }

    let mut layout = layout_frame_document_inner(
        &dom,
        &styles,
        &images,
        &url_images,
        &base_url,
        viewport,
        &media,
        services.rasterizer.text_engine_mut(),
    );
    if layout.capped()
        || layout.box_count() > limits.max_layout_boxes
        || layout.box_count() > remaining.layout_boxes
    {
        return failed_frame_doc(
            &meta,
            parent,
            FrameFailure::BoxCap,
            url,
            parent.base_url.clone(),
            origin,
            security,
            csp,
            services.rasterizer.text_engine_mut(),
            prefers_dark,
        );
    }
    let mut container_sizes = ContainerSizeMap::default();
    if styles_use_container(&styles, Some(&style_index)) {
        let sizes = collect_container_sizes_for(&dom, &styles, &layout);
        if !sizes.is_empty() {
            let (_, _, restyled) = compute_frame_sheets_and_styles(
                &dom,
                &external_css,
                &blocker_css,
                &media,
                &base_url,
                Some(&sizes),
            );
            styles = restyled;
            layout = layout_frame_document_inner(
                &dom,
                &styles,
                &images,
                &url_images,
                &base_url,
                viewport,
                &media,
                services.rasterizer.text_engine_mut(),
            );
            if layout.capped()
                || layout.box_count() > limits.max_layout_boxes
                || layout.box_count() > remaining.layout_boxes
            {
                return failed_frame_doc(
                    &meta,
                    parent,
                    FrameFailure::BoxCap,
                    url,
                    parent.base_url.clone(),
                    origin,
                    security,
                    csp,
                    services.rasterizer.text_engine_mut(),
                    prefers_dark,
                );
            }
            container_sizes = sizes;
        }
    }
    let display_list = layout.build_display_list_with_selection(&dom, &styles, None, None);
    if display_list.len() > limits.max_display_items {
        return failed_frame_doc(
            &meta,
            parent,
            FrameFailure::TooLarge,
            url,
            parent.base_url.clone(),
            origin,
            security,
            csp,
            services.rasterizer.text_engine_mut(),
            prefers_dark,
        );
    }
    let generation = dom.generation();
    let last_visible = Some(Instant::now());
    FrameDocument {
        id: meta.id,
        parent: meta.parent,
        owner_node: meta.owner_node,
        name: meta.name,
        kind,
        sandbox: meta.sandbox,
        viewport,
        scroll: Point::ZERO,
        url,
        base_url,
        origin,
        title,
        security,
        csp,
        dom,
        styles,
        sheets: Some(sheets),
        style_index: Some(style_index),
        container_sizes,
        layout,
        display_list,
        display_list_valid: true,
        generation,
        images,
        url_images,
        failed_background_urls,
        external_css,
        blocker_css,
        children: FxHashMap::default(),
        child_order: Vec::new(),
        load: FrameLoadState::Loaded,
        load_generation: 0,
        lazy: meta.lazy,
        last_visible,
        hover_chain: Vec::new(),
        selection: None,
        focused: None,
        pending_hover_generation: None,
        js: None,
        has_base_element,
        html_bytes,
        owner_fingerprint: meta.owner_fingerprint,
    }
}

fn remaining_budget(tree: &FrameTree, reserved: &ReservedUsage) -> BudgetRemaining {
    BudgetRemaining {
        html_bytes: tree
            .budget
            .html_bytes
            .saturating_sub(tree.used_html_bytes().saturating_add(reserved.html_bytes)),
        dom_nodes: tree
            .budget
            .dom_nodes
            .saturating_sub(tree.used_dom_nodes().saturating_add(reserved.dom_nodes)),
        layout_boxes: tree.budget.layout_boxes.saturating_sub(
            tree.used_layout_boxes()
                .saturating_add(reserved.layout_boxes),
        ),
    }
}

fn degrade_to_placeholder(
    doc: &mut FrameDocument,
    failure: FrameFailure,
    text_engine: &mut TextEngine,
    prefers_dark: bool,
) {
    let meta = FrameMeta::from_doc(doc);
    let replacement = placeholder_document(
        meta,
        FrameLoadState::Failed(failure),
        doc.url.clone(),
        doc.base_url.clone(),
        doc.origin.clone(),
        doc.security,
        doc.csp.clone(),
        text_engine,
        prefers_dark,
    );
    *doc = replacement;
}

fn deferred_document(
    meta: FrameMeta,
    owner: &OwnerEntry,
    parent: &ParentFrameInfo,
    services: &mut FrameServices<'_>,
) -> FrameDocument {
    let url = match owner.kind {
        FrameKind::Srcdoc => about_srcdoc_url(),
        FrameKind::AboutBlank => crate::util::about_blank_url(),
        FrameKind::Frame | FrameKind::Iframe => owner
            .src
            .as_deref()
            .and_then(|raw| crate::load::resolve_url(&parent.base_url, raw))
            .unwrap_or_else(crate::util::about_blank_url),
    };
    let origin = compute_origin(owner.kind, &url, &parent.origin, meta.sandbox);
    placeholder_document(
        meta,
        FrameLoadState::LazyDeferred,
        url,
        parent.base_url.clone(),
        origin,
        parent.security,
        parent.csp.clone(),
        services.rasterizer.text_engine_mut(),
        services.cfg.prefers_dark,
    )
}

#[allow(clippy::too_many_arguments)]
fn load_slot(
    tree: &mut FrameTree,
    services: &mut FrameServices<'_>,
    parent: &ParentFrameInfo,
    owner: &OwnerEntry,
    frame_id: FrameId,
    depth: usize,
    reserved: &ReservedUsage,
    limits: &FrameLimits,
) {
    let old = tree.frames.remove(&frame_id);
    let mut meta = old
        .as_ref()
        .map(FrameMeta::from_doc)
        .unwrap_or_else(|| FrameMeta::from_owner(owner, frame_id, parent.id));
    meta.lazy = owner.lazy;
    meta.name = owner.name.clone();
    meta.sandbox = owner.sandbox;
    meta.kind = if old.as_ref().is_some_and(|doc| {
        doc.owner_fingerprint == owner.fingerprint && doc.load == FrameLoadState::Loaded
    }) {
        old.as_ref().map_or(owner.kind, |doc| doc.kind)
    } else {
        owner.kind
    };
    meta.owner_fingerprint = owner.fingerprint;
    drop(old);
    if matches!(
        owner.lazy,
        LazyState::Lazy {
            near_viewport: false
        }
    ) {
        let doc = deferred_document(meta, owner, parent, services);
        tree.frames.insert(frame_id, doc);
        return;
    }
    let remaining = remaining_budget(tree, reserved);
    let doc = build_frame_document(
        meta,
        FrameLoadRequest::Owner(owner.clone()),
        parent,
        services,
        limits,
        &remaining,
        depth,
    );
    tree.frames.insert(frame_id, doc);
}

fn rect_intersects_lazy_viewport(rect: Rect, scroll: Point, viewport: Size) -> bool {
    let x0 = scroll.x - LAZY_FRAME_MARGIN;
    let y0 = scroll.y - LAZY_FRAME_MARGIN;
    let x1 = scroll.x + viewport.width + LAZY_FRAME_MARGIN;
    let y1 = scroll.y + viewport.height + LAZY_FRAME_MARGIN;
    rect.x < x1 && rect.right() > x0 && rect.y < y1 && rect.bottom() > y0
}

#[allow(clippy::too_many_arguments)]
fn sync_loaded_slot_children(
    tree: &mut FrameTree,
    services: &mut FrameServices<'_>,
    parent: &ParentFrameInfo,
    frame_id: FrameId,
    depth: usize,
    ordinal: &mut usize,
    reserved: &mut ReservedUsage,
    visible: bool,
    deadline: Instant,
    limits: &FrameLimits,
) {
    let Some(mut doc) = tree.frames.remove(&frame_id) else {
        return;
    };
    if doc.load != FrameLoadState::Loaded || depth > limits.max_depth {
        tree.frames.insert(frame_id, doc);
        return;
    }
    let ancestor_url = effective_ancestor_url(doc.kind, &doc.url, &doc.origin);
    let mut ancestors = parent.ancestors.clone();
    ancestors.push(ancestor_url);
    let child_parent = ParentFrameInfo {
        id: frame_id,
        depth,
        url: doc.url.clone(),
        base_url: doc.base_url.clone(),
        origin: doc.origin.clone(),
        security: doc.security,
        csp: doc.csp.clone(),
        scroll: doc.scroll,
        viewport: doc.viewport,
        ancestors,
    };
    let mut children_map = std::mem::take(&mut doc.children);
    let mut child_order = std::mem::take(&mut doc.child_order);
    let mut child_reserved = *reserved;
    child_reserved.slots = child_reserved.slots.saturating_add(1);
    child_reserved.html_bytes = child_reserved.html_bytes.saturating_add(doc.html_bytes);
    child_reserved.dom_nodes = child_reserved.dom_nodes.saturating_add(doc.dom.len());
    child_reserved.layout_boxes = child_reserved
        .layout_boxes
        .saturating_add(doc.layout.box_count());
    sync_children(
        tree,
        services,
        &child_parent,
        &doc.dom,
        &doc.layout,
        &mut children_map,
        &mut child_order,
        ordinal,
        &mut child_reserved,
        visible,
        deadline,
        limits,
    );
    doc.children = children_map;
    doc.child_order = child_order;
    tree.frames.insert(frame_id, doc);
}

#[allow(clippy::too_many_arguments)]
fn sync_children(
    tree: &mut FrameTree,
    services: &mut FrameServices<'_>,
    parent: &ParentFrameInfo,
    parent_dom: &DomTree,
    parent_layout: &LayoutTree,
    children_map: &mut FxHashMap<NodeId, FrameId>,
    child_order: &mut Vec<FrameId>,
    ordinal: &mut usize,
    reserved: &mut ReservedUsage,
    visible: bool,
    deadline: Instant,
    limits: &FrameLimits,
) {
    let owners = collect_owners(parent_dom, parent_layout);
    let owner_nodes: FxHashSet<NodeId> = owners.iter().map(|owner| owner.node).collect();

    let stale_nodes: Vec<NodeId> = children_map
        .keys()
        .copied()
        .filter(|node| !owner_nodes.contains(node))
        .collect();
    for node in stale_nodes {
        if let Some(frame_id) = children_map.remove(&node) {
            tree.remove_subtree(frame_id);
        }
    }
    let live_ids: FxHashSet<FrameId> = children_map.values().copied().collect();
    child_order.retain(|id| live_ids.contains(id));

    let depth = parent.depth + 1;
    let mut slot_owners: Vec<(FrameId, OwnerEntry)> = Vec::new();
    for owner in &owners {
        *ordinal = ordinal.saturating_add(1);
        let frame_ordinal = *ordinal;
        let mut owner = owner.clone();
        let mut frame_id = children_map.get(&owner.node).copied();
        if let Some(existing) = frame_id {
            if !tree.frames.contains_key(&existing) {
                children_map.remove(&owner.node);
                frame_id = None;
            }
        }
        let mut created = false;
        let frame_id = match frame_id {
            Some(id) => id,
            None => {
                if tree.frames.len().saturating_add(reserved.slots) >= HARD_MAX_FRAME_COUNT {
                    continue;
                }
                let id = tree.allocate_id();
                let meta = FrameMeta::from_owner(&owner, id, parent.id);
                let doc = placeholder_document(
                    meta,
                    FrameLoadState::Pending,
                    crate::util::about_blank_url(),
                    parent.base_url.clone(),
                    parent.origin.clone(),
                    parent.security,
                    parent.csp.clone(),
                    services.rasterizer.text_engine_mut(),
                    services.cfg.prefers_dark,
                );
                tree.frames.insert(id, doc);
                children_map.insert(owner.node, id);
                created = true;
                id
            }
        };

        let mut reload = false;
        if let Some(doc) = tree.frames.get_mut(&frame_id) {
            doc.parent = if parent.id == FrameId::ROOT {
                None
            } else {
                Some(parent.id)
            };
            doc.owner_node = Some(owner.node);
            doc.name = owner.name.clone();
            let sandbox_changed = doc.sandbox != owner.sandbox;
            doc.sandbox = owner.sandbox;
            if sandbox_changed {
                doc.origin = compute_origin(doc.kind, &doc.url, &parent.origin, owner.sandbox);
            }
            if let LazyState::Lazy {
                near_viewport: true,
            } = doc.lazy
            {
                if matches!(owner.lazy, LazyState::Lazy { .. }) {
                    owner.lazy = LazyState::Lazy {
                        near_viewport: true,
                    };
                }
            }
            if !doc.is_loaded() {
                doc.lazy = owner.lazy;
            }
            if doc.owner_fingerprint != owner.fingerprint {
                reload = true;
            }
            let changed = (doc.viewport.width - owner.viewport.width).abs() >= 0.5
                || (doc.viewport.height - owner.viewport.height).abs() >= 0.5;
            if changed {
                doc.viewport = owner.viewport;
                if doc.load == FrameLoadState::Loaded {
                    relayout_frame_document(
                        doc,
                        services.rasterizer.text_engine_mut(),
                        services.cfg,
                    );
                }
            }
        }

        if depth > limits.max_depth {
            if let Some(doc) = tree.frames.get_mut(&frame_id) {
                if !matches!(doc.load, FrameLoadState::Failed(FrameFailure::DepthCap)) {
                    degrade_to_placeholder(
                        doc,
                        FrameFailure::DepthCap,
                        services.rasterizer.text_engine_mut(),
                        services.cfg.prefers_dark,
                    );
                }
            }
            continue;
        }
        if frame_ordinal > tree.budget.frames {
            if let Some(doc) = tree.frames.get_mut(&frame_id) {
                if !matches!(doc.load, FrameLoadState::Failed(FrameFailure::CountCap)) {
                    degrade_to_placeholder(
                        doc,
                        FrameFailure::CountCap,
                        services.rasterizer.text_engine_mut(),
                        services.cfg.prefers_dark,
                    );
                }
            }
            continue;
        }
        let cap_cleared = tree.frames.get(&frame_id).is_some_and(|doc| {
            matches!(
                doc.load,
                FrameLoadState::Failed(FrameFailure::CountCap | FrameFailure::DepthCap)
            )
        });
        if cap_cleared {
            if let Some(doc) = tree.frames.get_mut(&frame_id) {
                doc.load = FrameLoadState::Pending;
            }
        }

        let need_load = created
            || reload
            || cap_cleared
            || tree.frames.get(&frame_id).is_some_and(|doc| {
                doc.load == FrameLoadState::Pending
                    || (doc.load == FrameLoadState::LazyDeferred
                        && matches!(owner.lazy, LazyState::Eager))
            });
        if need_load {
            load_slot(
                tree, services, parent, &owner, frame_id, depth, reserved, limits,
            );
        }
        slot_owners.push((frame_id, owner));

        let loaded = tree
            .frames
            .get(&frame_id)
            .is_some_and(|doc| doc.load == FrameLoadState::Loaded);
        if loaded {
            sync_loaded_slot_children(
                tree, services, parent, frame_id, depth, ordinal, reserved, visible, deadline,
                limits,
            );
        }
    }

    for (frame_id, owner) in &slot_owners {
        let deferred = tree
            .frames
            .get(frame_id)
            .is_some_and(|doc| doc.load == FrameLoadState::LazyDeferred);
        if !deferred {
            continue;
        }
        let Some(rect) = parent_layout.frame_content_rect(owner.node) else {
            continue;
        };
        let near = rect_intersects_lazy_viewport(rect, parent.scroll, parent.viewport);
        if let Some(doc) = tree.frames.get_mut(frame_id) {
            doc.lazy = LazyState::Lazy {
                near_viewport: near,
            };
        }
        if near && visible {
            let mut owner = owner.clone();
            owner.lazy = LazyState::Lazy {
                near_viewport: true,
            };
            load_slot(
                tree, services, parent, &owner, *frame_id, depth, reserved, limits,
            );
            let loaded = tree
                .frames
                .get(frame_id)
                .is_some_and(|doc| doc.load == FrameLoadState::Loaded);
            if loaded {
                sync_loaded_slot_children(
                    tree, services, parent, *frame_id, depth, ordinal, reserved, visible, deadline,
                    limits,
                );
            }
        }
    }

    *child_order = owners
        .iter()
        .filter_map(|owner| children_map.get(&owner.node).copied())
        .collect();
}

fn build_root_context(
    url: &Url,
    base_url: &Url,
    security: SecurityState,
    csp: Option<&CspPolicy>,
    scroll: Point,
    viewport: Size,
) -> RootFrameContext {
    let origin = FrameOrigin::from_url(url);
    RootFrameContext {
        url: url.clone(),
        base_url: base_url.clone(),
        origin,
        security,
        csp: csp.cloned(),
        scroll,
        viewport,
    }
}

impl crate::page::PageEngine {
    /// Rebuild any invalid child display lists using their own find/selection
    /// highlights. Called before composing the root display list.
    pub(crate) fn ensure_child_display_lists(&mut self) {
        let mut highlights: FxHashMap<FrameId, Option<FindHighlight>> = FxHashMap::default();
        if !self.find_query.is_empty() {
            for id in self.frames.document_order() {
                highlights.insert(id, self.find_highlight_for_frame(id));
            }
        }
        let mut tree = std::mem::take(&mut self.frames);
        for doc in tree.frames.values_mut() {
            if doc.load != FrameLoadState::Loaded || doc.display_list_valid {
                continue;
            }
            if doc.sheets.is_none() || doc.style_index.is_none() {
                let media = media_context_for(doc.viewport, self.cfg.prefers_dark);
                let (sheets, index, styles) = compute_frame_sheets_and_styles(
                    &doc.dom,
                    &doc.external_css,
                    &doc.blocker_css,
                    &media,
                    &doc.base_url,
                    if doc.container_sizes.is_empty() {
                        None
                    } else {
                        Some(&doc.container_sizes)
                    },
                );
                doc.sheets = Some(sheets);
                doc.style_index = Some(index);
                doc.styles = styles;
            }
            let selection = child_selection_highlight(doc);
            let highlight = highlights.get(&doc.id).and_then(|value| value.as_ref());
            rebuild_frame_display_list_with(doc, highlight, selection.as_ref());
        }
        self.frames = tree;
    }

    /// Scan the root/child DOM for frame owners, create/remove slots, enforce
    /// budgets and load pending eager frames (plus near-viewport lazy frames).
    pub(crate) fn sync_frames_after_layout(&mut self) {
        let limits = FrameLimits::from_config(&self.cfg);
        let deadline = Instant::now() + limits.deadline;
        let root_ctx = build_root_context(
            &self.url,
            &self.base_url,
            self.security,
            self.csp.as_ref(),
            self.scroll,
            Size::new(
                (self.viewport.width / self.zoom).max(1.0),
                (self.viewport.height / self.zoom).max(1.0),
            ),
        );
        let mut tree = std::mem::take(&mut self.frames);
        let token = self.cancellation.clone().unwrap_or_default();
        let mut services = FrameServices {
            net: &self.net,
            storage: self.storage.as_ref(),
            rasterizer: &mut self.rasterizer,
            cfg: &self.cfg,
            cancellation: &token,
            next_image_id: &mut self.next_image_id,
            blocked_count: &mut self.blocked_count,
            web_font_bytes: &mut self.web_font_bytes,
            loaded_web_fonts: &mut self.loaded_web_fonts,
            deadline: Some(deadline),
        };
        let parent = root_ctx.parent_info();
        let mut children_map = std::mem::take(&mut tree.root_children_by_node);
        let mut child_order = std::mem::take(&mut tree.root_children);
        let mut ordinal = 0usize;
        let mut reserved = ReservedUsage::default();
        sync_children(
            &mut tree,
            &mut services,
            &parent,
            &self.dom,
            &self.layout,
            &mut children_map,
            &mut child_order,
            &mut ordinal,
            &mut reserved,
            self.visible,
            deadline,
            &limits,
        );
        tree.root_children_by_node = children_map;
        tree.root_children = child_order;
        self.frames = tree;
        if let Some(target) = self.pointer_target {
            if target.frame_id() != FrameId::ROOT && self.frames.get(target.frame_id()).is_none() {
                self.pointer_target = None;
            }
        }
        if self.focused_frame != FrameId::ROOT && self.frames.get(self.focused_frame).is_none() {
            self.focused_frame = FrameId::ROOT;
            self.focused = None;
        }
        if self.hover_frame != FrameId::ROOT && self.frames.get(self.hover_frame).is_none() {
            self.hover_frame = FrameId::ROOT;
        }
        if self.selection_frame != FrameId::ROOT && self.frames.get(self.selection_frame).is_none()
        {
            self.selection_frame = FrameId::ROOT;
            self.selection_drag = false;
        }
        if !self.find_query.is_empty() {
            self.refresh_find_matches();
            self.invalidate_child_display_lists();
        }
    }
}

const FRAME_EXPAND_WRAPPER_ITEMS: usize = 6;
const FRAME_EXPAND_PLACEHOLDER_ITEMS: usize = 4;

fn lookup_frame_child(tree: &FrameTree, parent: FrameId, owner: NodeId) -> Option<FrameId> {
    tree.child_for_owner(parent, owner)
}

fn expanded_frame_estimate(
    tree: &FrameTree,
    frame_id: FrameId,
    memo: &mut FxHashMap<FrameId, usize>,
    depth: usize,
) -> usize {
    if let Some(value) = memo.get(&frame_id) {
        return *value;
    }
    if depth > MAX_FRAME_DEPTH + 2 {
        return 0;
    }
    let Some(doc) = tree.get(frame_id) else {
        return 0;
    };
    let mut total = 0usize;
    for item in doc.display_list.items() {
        if let DisplayItem::DrawFrame { node, .. } = item {
            if let Some(child) = lookup_frame_child(tree, frame_id, *node) {
                if tree
                    .get(child)
                    .is_some_and(|child_doc| child_doc.load == FrameLoadState::Loaded)
                {
                    total = total
                        .saturating_add(FRAME_EXPAND_WRAPPER_ITEMS)
                        .saturating_add(expanded_frame_estimate(tree, child, memo, depth + 1));
                } else {
                    total = total.saturating_add(FRAME_EXPAND_PLACEHOLDER_ITEMS);
                }
            } else {
                total = total.saturating_add(FRAME_EXPAND_PLACEHOLDER_ITEMS);
            }
        } else {
            total = total.saturating_add(1);
        }
        if total > 2_000_000 {
            break;
        }
    }
    memo.insert(frame_id, total);
    total
}

fn placeholder_message(doc: Option<&FrameDocument>) -> &'static str {
    match doc.map(|doc| &doc.load) {
        Some(FrameLoadState::LazyDeferred) => "Lazy frame",
        Some(FrameLoadState::Pending) => "Loading frame",
        Some(FrameLoadState::Loading { .. }) => "Loading frame",
        Some(FrameLoadState::Failed(failure)) => failure.message(),
        _ => "Frame limit reached",
    }
}

fn push_frame_placeholder(
    out: &mut DisplayList,
    content_rect: Rect,
    message: &str,
    remaining: &mut usize,
) {
    if *remaining < FRAME_EXPAND_PLACEHOLDER_ITEMS {
        return;
    }
    out.push(DisplayItem::PushClip {
        rect: content_rect,
        border_radius: BorderRadii::ZERO,
    });
    if content_rect.width > 0.5 && content_rect.height > 0.5 {
        out.push(DisplayItem::FillRect {
            rect: content_rect,
            color: Color::rgb(240, 240, 240),
            border_radius: BorderRadii::ZERO,
        });
        let style = TextStyle {
            font_size: 12.0,
            color: Color::rgb(90, 90, 90),
            ..TextStyle::default()
        };
        out.push(DisplayItem::DrawText {
            origin: Point::new(content_rect.x + 6.0, content_rect.y + 18.0),
            text: message.to_string(),
            style,
        });
    } else {
        out.push(DisplayItem::FillRect {
            rect: content_rect,
            color: Color::rgb(240, 240, 240),
            border_radius: BorderRadii::ZERO,
        });
        out.push(DisplayItem::FillRect {
            rect: content_rect,
            color: Color::rgb(240, 240, 240),
            border_radius: BorderRadii::ZERO,
        });
    }
    out.push(DisplayItem::PopClip);
    *remaining = remaining.saturating_sub(FRAME_EXPAND_PLACEHOLDER_ITEMS);
}

#[allow(clippy::too_many_arguments)]
fn expand_frame_draw(
    tree: &FrameTree,
    parent: FrameId,
    node: NodeId,
    content_rect: Rect,
    out: &mut DisplayList,
    remaining: &mut usize,
    depth: usize,
    memo: &mut FxHashMap<FrameId, usize>,
) {
    if *remaining == 0 {
        return;
    }
    let child_id = lookup_frame_child(tree, parent, node);
    let doc = child_id.and_then(|id| tree.get(id).map(|doc| (id, doc)));
    let Some((child_id, doc)) = doc else {
        push_frame_placeholder(out, content_rect, "Frame limit reached", remaining);
        return;
    };
    if doc.load != FrameLoadState::Loaded {
        let message = placeholder_message(Some(doc));
        push_frame_placeholder(out, content_rect, message, remaining);
        return;
    }
    if depth > MAX_FRAME_DEPTH + 1 {
        push_frame_placeholder(out, content_rect, "Frame nesting too deep", remaining);
        return;
    }
    let estimate = FRAME_EXPAND_WRAPPER_ITEMS
        .saturating_add(expanded_frame_estimate(tree, child_id, memo, depth));
    if estimate > *remaining {
        push_frame_placeholder(out, content_rect, "Frame limit reached", remaining);
        return;
    }
    out.push(DisplayItem::PushClip {
        rect: content_rect,
        border_radius: BorderRadii::ZERO,
    });
    out.push(DisplayItem::PushViewport {
        viewport: content_rect.size(),
        scroll: doc.scroll,
    });
    out.push(DisplayItem::PushTransform {
        matrix: Affine2D::translate(content_rect.x, content_rect.y),
    });
    *remaining = remaining.saturating_sub(3);
    expand_frame_items(tree, child_id, doc, out, remaining, depth + 1, memo);
    out.push(DisplayItem::PopTransform);
    out.push(DisplayItem::PopViewport);
    out.push(DisplayItem::PopClip);
    *remaining = remaining.saturating_sub(3);
}

#[allow(clippy::too_many_arguments)]
fn expand_frame_items(
    tree: &FrameTree,
    frame_id: FrameId,
    doc: &FrameDocument,
    out: &mut DisplayList,
    remaining: &mut usize,
    depth: usize,
    memo: &mut FxHashMap<FrameId, usize>,
) {
    for item in doc.display_list.items() {
        match item {
            DisplayItem::DrawFrame { node, content_rect } => {
                expand_frame_draw(
                    tree,
                    frame_id,
                    *node,
                    *content_rect,
                    out,
                    remaining,
                    depth,
                    memo,
                );
            }
            other => {
                if *remaining == 0 {
                    continue;
                }
                out.push(other.clone());
                *remaining = remaining.saturating_sub(1);
            }
        }
    }
}

pub(crate) fn expand_root_frames(
    tree: &FrameTree,
    root_items: &DisplayList,
    budget: usize,
) -> DisplayList {
    let mut out = DisplayList::with_capacity(root_items.len().min(budget));
    let mut remaining = budget;
    let mut memo: FxHashMap<FrameId, usize> = FxHashMap::default();
    for item in root_items.items() {
        match item {
            DisplayItem::DrawFrame { node, content_rect } => {
                expand_frame_draw(
                    tree,
                    FrameId::ROOT,
                    *node,
                    *content_rect,
                    &mut out,
                    &mut remaining,
                    1,
                    &mut memo,
                );
            }
            other => {
                out.push(other.clone());
                remaining = remaining.saturating_sub(1);
            }
        }
    }
    out
}

fn frame_parent_info(
    tree: &FrameTree,
    root_ctx: &RootFrameContext,
    frame_id: FrameId,
) -> Option<ParentFrameInfo> {
    let doc = tree.get(frame_id)?;
    let Some(parent_id) = doc.parent else {
        return Some(root_ctx.parent_info());
    };
    let mut chain = Vec::new();
    let mut current = Some(parent_id);
    let mut guard = 0usize;
    while let Some(id) = current {
        guard += 1;
        if guard > MAX_FRAME_DEPTH + 4 {
            return None;
        }
        let parent_doc = tree.get(id)?;
        chain.push(id);
        current = parent_doc.parent;
    }
    chain.reverse();
    let mut ancestors = vec![root_ctx.url.clone()];
    for id in &chain {
        let ancestor_doc = tree.get(*id)?;
        ancestors.push(effective_ancestor_url(
            ancestor_doc.kind,
            &ancestor_doc.url,
            &ancestor_doc.origin,
        ));
    }
    let parent_doc = tree.get(parent_id)?;
    Some(ParentFrameInfo {
        id: parent_id,
        depth: chain.len(),
        url: parent_doc.url.clone(),
        base_url: parent_doc.base_url.clone(),
        origin: parent_doc.origin.clone(),
        security: parent_doc.security,
        csp: parent_doc.csp.clone(),
        scroll: parent_doc.scroll,
        viewport: parent_doc.viewport,
        ancestors,
    })
}

impl crate::page::PageEngine {
    /// Invalidate the root composed display list/tile cache after child frame
    /// scroll, navigation, style or selection changes.
    pub(crate) fn invalidate_frame_composition(&mut self) {
        self.display_list_valid = false;
        self.overlay_display_list = None;
        self.clear_overlay_layer();
        self.scroll_tiles.reset();
    }

    /// Update the current top-level history entry's recorded frame map.
    pub(crate) fn sync_current_history_frames(&mut self) {
        let entries = self.frames.history_entries();
        if let Some(entry) = self.history.get_mut(self.history_index) {
            entry.frames = entries;
        }
    }

    /// Navigate an existing child frame, keeping its `FrameId` and owner.
    /// Does not push top-level history; callers rebuild/paint as needed.
    pub(crate) fn navigate_child_frame(
        &mut self,
        frame_id: FrameId,
        url: Url,
        post: Option<PostRequest>,
        source_url: Url,
        referrer_policy: Option<String>,
    ) -> bool {
        if frame_id == FrameId::ROOT {
            return false;
        }
        let limits = FrameLimits::from_config(&self.cfg);
        let root_ctx = build_root_context(
            &self.url,
            &self.base_url,
            self.security,
            self.csp.as_ref(),
            self.scroll,
            Size::new(
                (self.viewport.width / self.zoom).max(1.0),
                (self.viewport.height / self.zoom).max(1.0),
            ),
        );
        let mut tree = std::mem::take(&mut self.frames);
        let Some(parent_info) = frame_parent_info(&tree, &root_ctx, frame_id) else {
            self.frames = tree;
            return false;
        };
        let Some(old) = tree.frames.remove(&frame_id) else {
            self.frames = tree;
            return false;
        };
        let meta = FrameMeta::from_doc(&old);
        drop(old);
        let token = self.cancellation.clone().unwrap_or_default();
        let deadline = Instant::now() + limits.deadline;
        let remaining = remaining_budget(&tree, &ReservedUsage::default());
        let depth = parent_info.depth + 1;
        let doc = {
            let mut services = FrameServices {
                net: &self.net,
                storage: self.storage.as_ref(),
                rasterizer: &mut self.rasterizer,
                cfg: &self.cfg,
                cancellation: &token,
                next_image_id: &mut self.next_image_id,
                blocked_count: &mut self.blocked_count,
                web_font_bytes: &mut self.web_font_bytes,
                loaded_web_fonts: &mut self.loaded_web_fonts,
                deadline: Some(deadline),
            };
            build_frame_document(
                meta,
                FrameLoadRequest::Navigate {
                    url,
                    post,
                    source_url,
                    referrer_policy,
                },
                &parent_info,
                &mut services,
                &limits,
                &remaining,
                depth,
            )
        };
        tree.frames.insert(frame_id, doc);
        let mut ordinal = tree.frames.len();
        let mut reserved = ReservedUsage::default();
        {
            let mut services = FrameServices {
                net: &self.net,
                storage: self.storage.as_ref(),
                rasterizer: &mut self.rasterizer,
                cfg: &self.cfg,
                cancellation: &token,
                next_image_id: &mut self.next_image_id,
                blocked_count: &mut self.blocked_count,
                web_font_bytes: &mut self.web_font_bytes,
                loaded_web_fonts: &mut self.loaded_web_fonts,
                deadline: Some(deadline),
            };
            sync_loaded_slot_children(
                &mut tree,
                &mut services,
                &parent_info,
                frame_id,
                depth,
                &mut ordinal,
                &mut reserved,
                self.visible,
                deadline,
                &limits,
            );
        }
        self.frames = tree;
        self.invalidate_frame_composition();
        self.sync_current_history_frames();
        true
    }

    /// Restore recorded child frame URLs and scroll offsets after a root load
    /// (history back/forward, snapshot restore).
    pub(crate) fn restore_frame_history(&mut self, entries: &[FrameHistoryEntry]) {
        if entries.is_empty() {
            return;
        }
        for entry in entries {
            let found = self.frames.document_order().into_iter().find(|id| {
                self.frames.get(*id).is_some_and(|doc| {
                    doc.name == entry.name && self.frames.index_path(*id) == entry.index_path
                })
            });
            let Some(frame_id) = found else {
                continue;
            };
            let current = self
                .frames
                .get(frame_id)
                .map(|doc| (doc.url.clone(), doc.is_loaded()));
            let Some((current_url, loaded)) = current else {
                continue;
            };
            if !loaded || current_url != entry.url {
                self.navigate_child_frame(frame_id, entry.url.clone(), None, current_url, None);
            }
            if let Some(doc) = self.frames.get_mut(frame_id) {
                doc.scroll = Point::new(entry.scroll_x, entry.scroll_y);
                doc.clamp_scroll();
            }
        }
        self.invalidate_frame_composition();
        self.sync_current_history_frames();
        if !self.find_query.is_empty() {
            self.refresh_find_matches();
            self.invalidate_child_display_lists();
        }
    }
}

/// Resolved `target` browsing context for a link/form navigation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TargetAction {
    Frame(FrameId),
    NewTab,
}

fn child_hover_chain_for(dom: &DomTree, node: NodeId) -> Vec<NodeId> {
    let mut chain = Vec::new();
    let mut current = Some(node);
    let mut steps = 0usize;
    let limit = dom.len().saturating_add(1);
    while let Some(id) = current {
        if dom.node(id).is_none() {
            break;
        }
        if dom.is_element(id) {
            chain.push(id);
        }
        current = dom.parent(id);
        steps += 1;
        if steps > limit {
            break;
        }
    }
    chain
}

fn auto_cursor_for_doc(
    doc: &FrameDocument,
    frame: FrameId,
    hit: Option<NodeId>,
    local_point: Point,
) -> CursorIcon {
    let Some(node) = hit else {
        return CursorIcon::Default;
    };
    let dom = &doc.dom;
    let anchor = forms::nearest_ancestor(dom, node, |d, id| {
        d.tag_name(id)
            .is_some_and(|tag| tag.eq_ignore_ascii_case("a"))
    });
    if let Some(anchor) = anchor {
        if dom
            .get_attribute(anchor, "href")
            .is_some_and(|href| !href.trim().is_empty())
        {
            return CursorIcon::Pointer;
        }
    }
    let _ = frame;
    if let Some(tag) = dom.tag_name(node).map(|tag| tag.to_ascii_lowercase()) {
        match tag.as_str() {
            "textarea" => return CursorIcon::Text,
            "select" | "button" => return CursorIcon::Pointer,
            "input" => {
                let kind = dom
                    .get_attribute(node, "type")
                    .map(|value| value.trim().to_ascii_lowercase())
                    .unwrap_or_else(|| "text".to_string());
                return match kind.as_str() {
                    "checkbox" | "radio" | "submit" | "button" | "reset" | "image" => {
                        CursorIcon::Pointer
                    }
                    "hidden" => CursorIcon::Default,
                    _ => CursorIcon::Text,
                };
            }
            _ => {}
        }
    }
    let content = Point::new(local_point.x + doc.scroll.x, local_point.y + doc.scroll.y);
    if doc
        .layout
        .text_fragments()
        .iter()
        .any(|fragment| fragment.visible && fragment.rect.contains(content))
    {
        CursorIcon::Text
    } else {
        CursorIcon::Default
    }
}

fn map_css_cursor(cursor: Cursor) -> CursorIcon {
    match cursor {
        Cursor::Auto => CursorIcon::Default,
        Cursor::Default => CursorIcon::Default,
        Cursor::Pointer => CursorIcon::Pointer,
        Cursor::Text | Cursor::VerticalText => CursorIcon::Text,
        Cursor::Move => CursorIcon::Move,
        Cursor::Wait => CursorIcon::Wait,
        Cursor::Help => CursorIcon::Help,
        Cursor::Crosshair => CursorIcon::Crosshair,
        Cursor::NotAllowed => CursorIcon::NotAllowed,
        Cursor::Grab => CursorIcon::Grab,
        Cursor::Grabbing => CursorIcon::Grabbing,
        Cursor::Progress => CursorIcon::Progress,
    }
}

impl crate::page::PageEngine {
    /// Hit test the root viewport point (logical post-zoom pixels) across the
    /// root and nested child frames.
    pub fn hit_target(&self, x: f32, y: f32) -> Option<HitTarget> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        self.hit_target_at(FrameId::ROOT, Point::new(x, y), 0)
    }

    fn hit_target_at(&self, frame: FrameId, point: Point, depth: usize) -> Option<HitTarget> {
        let (layout, dom, scroll) = if frame == FrameId::ROOT {
            (&self.layout, &self.dom, self.scroll)
        } else {
            let doc = self.frames.get(frame)?;
            (&doc.layout, &doc.dom, doc.scroll)
        };
        let hit = layout.hit_test(point, scroll)?;
        let node = if dom.is_element(hit) {
            hit
        } else {
            forms::nearest_ancestor(dom, hit, |d, id| d.is_element(id))?
        };
        let is_frame = dom.tag_name(node).is_some_and(|tag| {
            tag.eq_ignore_ascii_case("frame") || tag.eq_ignore_ascii_case("iframe")
        });
        if is_frame {
            if depth < MAX_FRAME_DEPTH + 1 {
                if let Some(child_id) = self.frames.child_for_owner(frame, node) {
                    if let Some(child_doc) = self.frames.get(child_id) {
                        if let Some(local) = layout.frame_local_point(node, point, scroll) {
                            let inside = local.x >= 0.0
                                && local.y >= 0.0
                                && local.x <= child_doc.viewport.width.max(0.0)
                                && local.y <= child_doc.viewport.height.max(0.0);
                            if inside {
                                if let Some(target) = self.hit_target_at(child_id, local, depth + 1)
                                {
                                    return Some(target);
                                }
                            }
                        }
                    }
                }
            }
            return Some(HitTarget::Frame(frame, node));
        }
        Some(HitTarget::Node(frame, node))
    }

    /// Map a root viewport point into the viewport-local coordinates of
    /// `frame` (child zoom is 1.0; root keeps logical viewport pixels).
    pub(crate) fn point_in_frame(&self, frame: FrameId, x: f32, y: f32) -> Option<Point> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let mut point = Point::new(x, y);
        if frame == FrameId::ROOT {
            return Some(point);
        }
        let mut chain = Vec::new();
        let mut current = Some(frame);
        let mut guard = 0usize;
        while let Some(id) = current {
            let doc = self.frames.get(id)?;
            chain.push(id);
            current = doc.parent;
            guard += 1;
            if guard > MAX_FRAME_DEPTH + 4 {
                return None;
            }
        }
        chain.reverse();
        for id in chain {
            let doc = self.frames.get(id)?;
            let owner = doc.owner_node?;
            let parent = doc.parent.unwrap_or(FrameId::ROOT);
            let (layout, scroll) = if parent == FrameId::ROOT {
                (&self.layout, self.scroll)
            } else {
                let parent_doc = self.frames.get(parent)?;
                (&parent_doc.layout, parent_doc.scroll)
            };
            point = layout.frame_local_point(owner, point, scroll)?;
        }
        Some(point)
    }

    /// Find the link anchor and resolved URL for `node` inside `frame`.
    pub(crate) fn link_for_node_in_frame(
        &self,
        frame: FrameId,
        node: NodeId,
    ) -> Option<(NodeId, Url)> {
        let (dom, url, base_url) = if frame == FrameId::ROOT {
            (&self.dom, &self.url, &self.base_url)
        } else {
            let doc = self.frames.get(frame)?;
            (&doc.dom, &doc.url, &doc.base_url)
        };
        let anchor = forms::nearest_ancestor(dom, node, |d, id| {
            d.tag_name(id)
                .is_some_and(|tag| tag.eq_ignore_ascii_case("a"))
        })?;
        let href = dom.get_attribute(anchor, "href")?.trim();
        if href.is_empty() || href.to_ascii_lowercase().starts_with("javascript:") {
            return None;
        }
        let target = if href.starts_with('#') {
            url.join(href).ok()?
        } else {
            Url::parse(href).or_else(|_| base_url.join(href)).ok()?
        };
        Some((anchor, target))
    }

    pub(crate) fn hover_chain_in_frame(&self, frame: FrameId, node: NodeId) -> Vec<NodeId> {
        if frame == FrameId::ROOT {
            child_hover_chain_for(&self.dom, node)
        } else {
            self.frames
                .get(frame)
                .map(|doc| child_hover_chain_for(&doc.dom, node))
                .unwrap_or_default()
        }
    }

    /// Update hover flags for a child document. Returns whether flags changed.
    pub(crate) fn set_child_hover_chain(&mut self, frame_id: FrameId, chain: &[NodeId]) -> bool {
        let mut tree = std::mem::take(&mut self.frames);
        let mut changed = false;
        if let Some(doc) = tree.get_mut(frame_id) {
            for id in &doc.hover_chain {
                if !chain.contains(id) {
                    if let Some(node) = doc.dom.node_mut(*id) {
                        if node.flags.contains(browser_dom::NodeFlags::IS_HOVERED) {
                            node.flags.set_hovered(false);
                            changed = true;
                        }
                    }
                }
            }
            for id in chain {
                if !doc.hover_chain.contains(id) {
                    if let Some(node) = doc.dom.node_mut(*id) {
                        if !node.flags.contains(browser_dom::NodeFlags::IS_HOVERED) {
                            node.flags.set_hovered(true);
                            changed = true;
                        }
                    }
                }
            }
            if changed {
                doc.dom.bump_generation();
                doc.pending_hover_generation = Some(doc.dom.generation());
            }
            doc.hover_chain = chain.to_vec();
        }
        self.frames = tree;
        changed
    }

    pub(crate) fn clear_child_hover(&mut self, frame_id: FrameId) {
        if frame_id != FrameId::ROOT {
            let _ = self.set_child_hover_chain(frame_id, &[]);
        }
    }

    /// Process coalesced child hover style updates on tick. Returns whether any
    /// child restyled/relaid out and the root composition must be rebuilt.
    pub(crate) fn process_child_pending_hover(&mut self) -> bool {
        let mut tree = std::mem::take(&mut self.frames);
        let mut changed = false;
        for doc in tree.frames.values_mut() {
            if doc.pending_hover_generation.is_none() {
                continue;
            }
            let pending = doc.pending_hover_generation;
            doc.pending_hover_generation = None;
            if doc.load != FrameLoadState::Loaded || pending != Some(doc.dom.generation()) {
                continue;
            }
            if recompute_frame_hover_styles(doc, &self.cfg) {
                relayout_frame_document(doc, self.rasterizer.text_engine_mut(), &self.cfg);
                doc.display_list_valid = false;
                changed = true;
            } else {
                doc.generation = doc.dom.generation();
            }
        }
        self.frames = tree;
        if changed {
            self.invalidate_frame_composition();
        }
        changed
    }

    /// Recompute style/layout/display-list for one child (viewport or focus
    /// change) and mark its display list invalid for recomposition.
    pub(crate) fn relayout_child_frame(&mut self, frame_id: FrameId) {
        let mut tree = std::mem::take(&mut self.frames);
        if let Some(doc) = tree.get_mut(frame_id) {
            relayout_frame_document(doc, self.rasterizer.text_engine_mut(), &self.cfg);
            doc.display_list_valid = false;
        }
        self.frames = tree;
    }

    /// Cursor icon for a hit inside a child frame.
    pub(crate) fn child_cursor_for(
        &self,
        frame: FrameId,
        hit: Option<NodeId>,
        local_point: Point,
    ) -> CursorIcon {
        let Some(doc) = self.frames.get(frame) else {
            return CursorIcon::Default;
        };
        let css_cursor = hit
            .and_then(|node| doc.styles.get(node))
            .map_or(Cursor::Auto, |style| style.cursor());
        if css_cursor == Cursor::Auto {
            auto_cursor_for_doc(doc, frame, hit, local_point)
        } else {
            map_css_cursor(css_cursor)
        }
    }

    /// Caret position for a child frame viewport point.
    pub(crate) fn child_selection_position(
        &self,
        frame: FrameId,
        local_point: Point,
    ) -> Option<TextPosition> {
        let doc = self.frames.get(frame)?;
        let position = doc.layout.text_position_at(local_point, doc.scroll)?;
        let fragment = doc.layout.text_fragments().get(position.fragment)?;
        let content = Point::new(local_point.x + doc.scroll.x, local_point.y + doc.scroll.y);
        if !content.x.is_finite() || !content.y.is_finite() {
            return None;
        }
        let pad_y = (fragment.rect.height * 0.5).max(2.0);
        let pad_x = 4.0;
        let near_x =
            content.x >= fragment.rect.x - pad_x && content.x <= fragment.rect.right() + pad_x;
        let near_y =
            content.y >= fragment.rect.y - pad_y && content.y <= fragment.rect.bottom() + pad_y;
        (near_x && near_y).then_some(position)
    }

    /// Selected text for `frame` (root or child).
    pub(crate) fn selection_text_in_frame(&self, frame: FrameId) -> Option<String> {
        if frame == FrameId::ROOT {
            let selection = self.selection?;
            let text = self
                .layout
                .selection_text(selection.anchor, selection.focus);
            return if text.is_empty() { None } else { Some(text) };
        }
        let doc = self.frames.get(frame)?;
        let selection = doc.selection?;
        let text = doc.layout.selection_text(selection.anchor, selection.focus);
        if text.is_empty() { None } else { Some(text) }
    }

    /// Focus a node in `frame`, clearing focus in other frames.
    pub(crate) fn set_focus_in_frame(&mut self, frame: FrameId, target: Option<NodeId>) -> bool {
        if frame == self.focused_frame {
            if frame == FrameId::ROOT {
                return self.set_focused_node(target);
            }
            let mut changed = false;
            if let Some(doc) = self.frames.get_mut(frame) {
                if doc.focused != target {
                    if let Some(old) = doc.focused {
                        if let Some(node) = doc.dom.node_mut(old) {
                            node.flags.set_focused(false);
                        }
                    }
                    if let Some(new) = target {
                        if let Some(node) = doc.dom.node_mut(new) {
                            node.flags.set_focused(true);
                        }
                    }
                    doc.focused = target;
                    doc.dom.bump_generation();
                    changed = true;
                }
            }
            if changed {
                self.relayout_child_frame(frame);
            }
            return changed;
        }
        let previous = self.focused_frame;
        if previous == FrameId::ROOT {
            self.set_focused_node(None);
        } else {
            let mut clear = false;
            if let Some(doc) = self.frames.get_mut(previous) {
                if let Some(old) = doc.focused.take() {
                    if let Some(node) = doc.dom.node_mut(old) {
                        node.flags.set_focused(false);
                    }
                    doc.dom.bump_generation();
                    clear = true;
                }
            }
            if clear {
                self.relayout_child_frame(previous);
            }
        }
        self.focused_frame = frame;
        if frame == FrameId::ROOT {
            self.set_focused_node(target);
            true
        } else {
            if let Some(doc) = self.frames.get_mut(frame) {
                if let Some(old) = doc.focused {
                    if let Some(node) = doc.dom.node_mut(old) {
                        node.flags.set_focused(false);
                    }
                }
                if let Some(new) = target {
                    if let Some(node) = doc.dom.node_mut(new) {
                        node.flags.set_focused(true);
                    }
                }
                doc.focused = target;
                doc.dom.bump_generation();
            }
            self.relayout_child_frame(frame);
            true
        }
    }

    pub(crate) fn source_frame_url(&self, frame: FrameId) -> Url {
        if frame == FrameId::ROOT {
            self.url.clone()
        } else {
            self.frames
                .get(frame)
                .map(|doc| doc.url.clone())
                .unwrap_or_else(|| self.url.clone())
        }
    }

    pub(crate) fn resolve_target(&self, source_frame: FrameId, target: &str) -> TargetAction {
        let trimmed = target.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("_self") {
            return TargetAction::Frame(source_frame);
        }
        if trimmed.eq_ignore_ascii_case("_parent") {
            let parent = if source_frame == FrameId::ROOT {
                FrameId::ROOT
            } else {
                self.frames.parent_of(source_frame).unwrap_or(FrameId::ROOT)
            };
            return TargetAction::Frame(parent);
        }
        if trimmed.eq_ignore_ascii_case("_top") {
            return TargetAction::Frame(FrameId::ROOT);
        }
        if trimmed.eq_ignore_ascii_case("_blank") {
            return TargetAction::NewTab;
        }
        if let Some(id) = self.frames.frame_by_name(trimmed) {
            return TargetAction::Frame(id);
        }
        TargetAction::NewTab
    }

    fn is_ancestor_frame(&self, frame: FrameId, candidate: FrameId) -> bool {
        let mut current = self.frames.parent_of(frame);
        let mut guard = 0usize;
        while let Some(id) = current {
            if id == candidate {
                return true;
            }
            guard += 1;
            if guard > MAX_FRAME_DEPTH + 4 {
                break;
            }
            current = self.frames.parent_of(id);
        }
        false
    }

    /// Sandbox check for `_top` / `_parent` (and ancestor-targeted) navigation.
    pub(crate) fn sandbox_allows_target_navigation(
        &self,
        source_frame: FrameId,
        target: TargetAction,
        explicit_target: &str,
        user_activated: bool,
    ) -> bool {
        if source_frame == FrameId::ROOT {
            return true;
        }
        let Some(flags) = self.frames.get(source_frame).and_then(|doc| doc.sandbox) else {
            return true;
        };
        let explicit_top_or_parent = explicit_target.trim().eq_ignore_ascii_case("_top")
            || explicit_target.trim().eq_ignore_ascii_case("_parent");
        let ancestor_target = match target {
            TargetAction::Frame(id) => {
                id == FrameId::ROOT
                    || (id != source_frame && self.is_ancestor_frame(source_frame, id))
            }
            TargetAction::NewTab => false,
        };
        if explicit_top_or_parent || ancestor_target {
            flags.allows_top_navigation_by_user_activation() && user_activated
        } else {
            true
        }
    }

    pub(crate) fn sandbox_allows_forms(&self, source_frame: FrameId) -> bool {
        if source_frame == FrameId::ROOT {
            return true;
        }
        self.frames
            .get(source_frame)
            .and_then(|doc| doc.sandbox)
            .is_none_or(|flags| flags.allows_forms())
    }

    /// Navigate the resolved target for a link/form from `source_frame`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn navigate_target(
        &mut self,
        source_frame: FrameId,
        explicit_target: &str,
        url: Url,
        post: Option<PostRequest>,
        referrer_policy: Option<String>,
        user_activated: bool,
        new_tab_background: bool,
    ) -> Vec<EngineToUi> {
        let action = self.resolve_target(source_frame, explicit_target);
        if !self.sandbox_allows_target_navigation(
            source_frame,
            action,
            explicit_target,
            user_activated,
        ) {
            return Vec::new();
        }
        let source_url = self.source_frame_url(source_frame);
        match action {
            TargetAction::NewTab => vec![browser_common::EngineToUi::OpenNewTab {
                url,
                background: new_tab_background,
            }],
            TargetAction::Frame(FrameId::ROOT) => {
                if post.is_none()
                    && source_frame == FrameId::ROOT
                    && url.fragment().is_some()
                    && crate::load::same_document_url(&self.url, &url)
                {
                    return self.navigate_fragment(url);
                }
                if let Some(post) = post {
                    self.navigate_internal(
                        url,
                        Some(source_url),
                        false,
                        Some(post),
                        crate::page::LoadMode::Normal,
                    )
                } else {
                    self.navigate(url, Some(source_url))
                }
            }
            TargetAction::Frame(frame_id) => {
                if frame_id == source_frame
                    && post.is_none()
                    && url.fragment().is_some()
                    && self
                        .frames
                        .get(frame_id)
                        .is_some_and(|doc| crate::load::same_document_url(&doc.url, &url))
                {
                    return self.navigate_child_fragment(frame_id, url);
                }
                self.navigate_child_frame_events(frame_id, url, post, source_url, referrer_policy)
            }
        }
    }

    pub(crate) fn navigate_child_frame_events(
        &mut self,
        frame_id: FrameId,
        url: Url,
        post: Option<PostRequest>,
        source_url: Url,
        referrer_policy: Option<String>,
    ) -> Vec<EngineToUi> {
        if !self.navigate_child_frame(frame_id, url, post, source_url, referrer_policy) {
            return Vec::new();
        }
        let mut events = Vec::new();
        if !self.find_query.is_empty() {
            self.refresh_find_matches();
        }
        self.invalidate_child_display_lists();
        self.rebuild_display_list();
        let frame = self.paint_frame();
        self.blocked_event_if_changed(&mut events);
        events.push(browser_common::EngineToUi::LoadFinished {
            tab_id: self.tab_id,
            final_url: self.url.clone(),
            security: self.security,
            same_document: false,
        });
        if let Some(find) = self.find_results_event() {
            events.push(find);
        }
        events.push(self.memory_event());
        events.push(browser_common::EngineToUi::FrameReady {
            tab_id: self.tab_id,
            frame,
        });
        events
    }

    pub(crate) fn navigate_child_fragment(
        &mut self,
        frame_id: FrameId,
        url: Url,
    ) -> Vec<EngineToUi> {
        let mut target_scroll = None;
        if let Some(doc) = self.frames.get_mut(frame_id) {
            doc.url = url.clone();
            if !doc.has_base_element {
                doc.base_url = url.clone();
            }
            if let Some(fragment) = url.fragment() {
                if fragment.is_empty() {
                    target_scroll = Some(Point::ZERO);
                } else {
                    let decoded = crate::util::percent_decode(fragment);
                    let node = doc
                        .dom
                        .get_element_by_id(fragment)
                        .or_else(|| doc.dom.get_element_by_id(&decoded))
                        .or_else(|| {
                            doc.dom.descendants(NodeId::ROOT).into_iter().find(|node| {
                                doc.dom
                                    .tag_name(*node)
                                    .is_some_and(|tag| tag.eq_ignore_ascii_case("a"))
                                    && doc
                                        .dom
                                        .get_attribute(*node, "name")
                                        .is_some_and(|name| name == fragment || name == decoded)
                            })
                        });
                    if let Some(rect) = node.and_then(|node| doc.layout.node_rect(node)) {
                        target_scroll = Some(Point::new(0.0, rect.y.max(0.0)));
                    }
                }
            }
            if let Some(scroll) = target_scroll {
                doc.scroll = scroll;
                doc.clamp_scroll();
            }
        }
        self.invalidate_frame_composition();
        self.sync_current_history_frames();
        let mut events = Vec::new();
        self.invalidate_child_display_lists();
        self.rebuild_display_list();
        let frame = self.paint_frame();
        events.push(browser_common::EngineToUi::LoadFinished {
            tab_id: self.tab_id,
            final_url: self.url.clone(),
            security: self.security,
            same_document: true,
        });
        events.push(browser_common::EngineToUi::FrameReady {
            tab_id: self.tab_id,
            frame,
        });
        events
    }
}

impl crate::page::PageEngine {
    /// Mark all child display lists invalid (e.g. after a find query change)
    /// so they are rebuilt with updated highlights.
    pub(crate) fn invalidate_child_display_lists(&mut self) {
        let mut tree = std::mem::take(&mut self.frames);
        for doc in tree.frames.values_mut() {
            doc.display_list_valid = false;
        }
        self.frames = tree;
    }

    /// Scroll a child frame's ancestors so the frame's content box is visible
    /// in each parent viewport.
    pub(crate) fn scroll_frame_into_view(&mut self, frame: FrameId) {
        if frame == FrameId::ROOT {
            return;
        }
        let mut chain = Vec::new();
        let mut current = Some(frame);
        let mut guard = 0usize;
        while let Some(id) = current {
            let Some(doc) = self.frames.get(id) else {
                return;
            };
            chain.push(id);
            current = doc.parent;
            guard += 1;
            if guard > MAX_FRAME_DEPTH + 4 {
                return;
            }
        }
        chain.reverse();
        for id in chain {
            let Some(doc) = self.frames.get(id) else {
                continue;
            };
            let Some(owner) = doc.owner_node else {
                continue;
            };
            let parent = doc.parent.unwrap_or(FrameId::ROOT);
            let (rect, vp, scroll, max) = if parent == FrameId::ROOT {
                let Some(rect) = self.layout.frame_content_rect(owner) else {
                    continue;
                };
                let vp = self.layout.viewport();
                let max = self.max_scroll();
                (rect, vp, self.scroll, max)
            } else {
                let Some(parent_doc) = self.frames.get(parent) else {
                    continue;
                };
                let Some(rect) = parent_doc.layout.frame_content_rect(owner) else {
                    continue;
                };
                (
                    rect,
                    parent_doc.layout.viewport(),
                    parent_doc.scroll,
                    parent_doc.max_scroll(),
                )
            };
            let mut x = scroll.x;
            let mut y = scroll.y;
            if rect.x < x {
                x = rect.x;
            } else if rect.right() > x + vp.width {
                x = rect.right() - vp.width;
            }
            if rect.y < y {
                y = rect.y;
            } else if rect.bottom() > y + vp.height {
                y = rect.bottom() - vp.height;
            }
            x = x.clamp(0.0, max.x);
            y = y.clamp(0.0, max.y);
            let next = Point::new(x, y);
            if next == scroll {
                continue;
            }
            if parent == FrameId::ROOT {
                self.scroll = next;
                self.update_history_scroll();
            } else if let Some(parent_doc) = self.frames.get_mut(parent) {
                parent_doc.scroll = next;
            }
            self.invalidate_frame_composition();
        }
        self.sync_current_history_frames();
    }

    /// Load near-viewport lazy frames and trim long-offscreen child display
    /// lists. Returns whether a lazy frame loaded (root composition changed).
    pub(crate) fn check_lazy_frames_and_trim(&mut self) -> bool {
        let mut loaded_changed = false;
        let has_deferred = self
            .frames
            .iter()
            .any(|doc| doc.load == FrameLoadState::LazyDeferred);
        if has_deferred && self.visible {
            let before = self
                .frames
                .iter()
                .filter(|doc| doc.load == FrameLoadState::Loaded)
                .count();
            self.sync_frames_after_layout();
            let after = self
                .frames
                .iter()
                .filter(|doc| doc.load == FrameLoadState::Loaded)
                .count();
            if after > before {
                loaded_changed = true;
                self.invalidate_frame_composition();
            }
        }
        let now = Instant::now();
        let order = self.frames.document_order();
        let root_list_valid = self.display_list_valid;
        let mut visible_map: FxHashMap<FrameId, bool> = FxHashMap::default();
        let mut visible_invalid = false;
        for id in order {
            let Some(doc) = self.frames.get(id) else {
                continue;
            };
            let Some(owner) = doc.owner_node else {
                continue;
            };
            let parent = doc.parent.unwrap_or(FrameId::ROOT);
            let parent_visible = if parent == FrameId::ROOT {
                self.visible
            } else {
                visible_map.get(&parent).copied().unwrap_or(true)
            };
            let (rect, vp, scroll) = if parent == FrameId::ROOT {
                (
                    self.layout.frame_content_rect(owner),
                    self.layout.viewport(),
                    self.scroll,
                )
            } else {
                let Some(parent_doc) = self.frames.get(parent) else {
                    continue;
                };
                (
                    parent_doc.layout.frame_content_rect(owner),
                    parent_doc.layout.viewport(),
                    parent_doc.scroll,
                )
            };
            let intersects = rect.is_some_and(|rect| {
                rect.x < scroll.x + vp.width
                    && rect.right() > scroll.x
                    && rect.y < scroll.y + vp.height
                    && rect.bottom() > scroll.y
            });
            let visible = parent_visible && intersects;
            visible_map.insert(id, visible);
            let mut trimmed = false;
            if let Some(doc) = self.frames.get_mut(id) {
                if visible {
                    doc.last_visible = Some(now);
                    if root_list_valid
                        && !doc.display_list_valid
                        && doc.load == FrameLoadState::Loaded
                    {
                        visible_invalid = true;
                    }
                } else {
                    let since = doc.last_visible.unwrap_or(now);
                    if doc.last_visible.is_none() {
                        doc.last_visible = Some(now);
                    }
                    if now.saturating_duration_since(since).as_millis() as u64
                        >= self.cfg.offscreen_frame_trim_ms
                        && doc.display_list_valid
                        && doc.load == FrameLoadState::Loaded
                    {
                        doc.display_list = DisplayList::new();
                        doc.display_list_valid = false;
                        trimmed = true;
                    }
                }
            }
            let _ = trimmed;
        }
        if visible_invalid {
            self.invalidate_frame_composition();
            loaded_changed = true;
        }
        loaded_changed
    }
}
