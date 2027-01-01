//! Lightweight frameset / frame / iframe browsing contexts (ADR-0007).
//!
//! The root document stays in [`PageEngine`](crate::PageEngine) top-level
//! fields; child frames live here in [`FrameTree`]. Each [`FrameDocument`]
//! owns only document data (DOM, style, layout, display list, metadata and
//! interaction state) and never a network client, storage handle, rasterizer,
//! tile cache or rendered frame.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use browser_common::url::{origin_of, site_key};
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
use browser_js::{JsEngine, JsError, JsLimits, LifecyclePhase};
use browser_layout::{
    FindHighlight, LayoutContext, LayoutTree, ScrollAlign, SelectionHighlight, TextPosition,
    TextSelection,
};
use browser_net::{CancellationToken, CspPolicy, FetchRequest, NetClient, NetError};
use browser_storage::Storage;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::config::{EngineConfig, HARD_MAX_FRAME_COUNT};
use crate::forms;
use crate::js_host::{HostWorld, ImportMap, JsHost, NavRequest, RootDocRefs, ScrollRequest};
use crate::load::{DocumentImageLoader, ImageLoadOutcome};
use crate::page::{LoadMode, LoadedWebFont, PostRequest};
use crate::util::unix_now_ms;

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

fn has_navigation_event(events: &[EngineToUi]) -> bool {
    events
        .iter()
        .any(|event| matches!(event, EngineToUi::LoadStarted { .. }))
}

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
    /// Per-container inner scroll offsets (unzoomed CSS px) for this document.
    pub inner_scroll: FxHashMap<NodeId, Point>,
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
    /// DOM stylesheet generation when `sheets`/`style_index` were built.
    pub sheets_generation: Option<u64>,
    pub container_sizes: ContainerSizeMap,
    pub layout: LayoutTree,
    pub display_list: Arc<DisplayList>,
    pub display_list_valid: bool,
    pub generation: u64,
    pub images: FxHashMap<NodeId, (ImageId, Size)>,
    pub(crate) image_states: FxHashMap<NodeId, crate::load::ImageState>,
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
    pub js_enabled: bool,
    pub js_initialized: bool,
    pub js_disabled_for_load: bool,
    pub js_timeout_count: u32,
    pub timer_origin: Option<u64>,
    pub(crate) import_map: ImportMap,
    pub adopted_stylesheets: FxHashMap<NodeId, Vec<String>>,
    pub handled_scripts: FxHashSet<NodeId>,
    pub pending_dynamic_scripts: Vec<NodeId>,
    pub pending_dynamic_images: Vec<NodeId>,
    pub current_script: Option<NodeId>,
    pub history_state: String,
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
        out.push(
            FrameHistoryEntry::new(
                doc.name.clone(),
                path.clone(),
                truncate_history_url(&doc.url),
                doc.scroll.x,
                doc.scroll.y,
            )
            .with_inner_scroll(crate::page::inner_scroll_entries(&doc.inner_scroll)),
        );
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
            .map(|doc| display_list_item_count(&doc.display_list))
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
    if let Some(origin) = origin_of(url)
        && let Ok(root) = Url::parse(&format!("{origin}/"))
        && root.as_str().len() <= FRAME_HISTORY_URL_MAX_BYTES
    {
        return root;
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
    pub site_js: &'a FxHashMap<String, bool>,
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
    pub js_enabled: bool,
    pub sandbox: Option<SandboxFlags>,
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
            js_enabled: self.js_enabled,
            sandbox: self.sandbox,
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
    js_enabled: bool,
    sandbox: Option<SandboxFlags>,
}

/// Budget usage of temporarily removed ancestor documents while recursively
/// syncing children.
#[derive(Clone, Copy, Default)]
struct ReservedUsage {
    slots: usize,
    html_bytes: usize,
    dom_nodes: usize,
    layout_boxes: usize,
    js_frames: usize,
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
    js_budget_allowed: bool,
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
            js_budget_allowed: false,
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
            js_budget_allowed: false,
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
    placeholder_document_with(
        meta, load, url, base_url, origin, security, csp, dom, styles, layout,
    )
}

#[allow(clippy::too_many_arguments)]
fn placeholder_document_with(
    meta: FrameMeta,
    load: FrameLoadState,
    url: Url,
    base_url: Url,
    origin: FrameOrigin,
    security: SecurityState,
    csp: Option<CspPolicy>,
    dom: DomTree,
    styles: StyleTree,
    layout: LayoutTree,
) -> FrameDocument {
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
        inner_scroll: FxHashMap::default(),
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
        sheets_generation: None,
        container_sizes: ContainerSizeMap::default(),
        layout,
        display_list: Arc::new(DisplayList::new()),
        display_list_valid: false,
        generation,
        images: FxHashMap::default(),
        image_states: FxHashMap::default(),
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
        js_enabled: false,
        js_initialized: false,
        js_disabled_for_load: false,
        js_timeout_count: 0,
        timer_origin: None,
        import_map: ImportMap::default(),
        adopted_stylesheets: FxHashMap::default(),
        handled_scripts: FxHashSet::default(),
        pending_dynamic_scripts: Vec::new(),
        pending_dynamic_images: Vec::new(),
        current_script: None,
        history_state: "null".to_string(),
        has_base_element: false,
        html_bytes: 0,
        owner_fingerprint: meta.owner_fingerprint,
    }
}

/// Parsed `<iframe>` / `<frame>` owner attributes for synchronous frame
/// materialization (before the next layout/sync pass).
pub(crate) struct PendingFrameOwner {
    pub owner: NodeId,
    pub kind: FrameKind,
    pub name: String,
    pub sandbox: Option<SandboxFlags>,
    pub src: Option<String>,
    pub lazy: LazyState,
    pub fingerprint: u64,
}

impl PendingFrameOwner {
    pub(crate) fn from_dom(dom: &DomTree, node: NodeId) -> Option<Self> {
        let tag = dom.tag_name(node)?;
        let tag_lower = tag.to_ascii_lowercase();
        if tag_lower != "frame" && tag_lower != "iframe" {
            return None;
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
        let fingerprint = owner_fingerprint(tag_frame, kind, src.as_deref(), srcdoc.as_deref());
        Some(Self {
            owner: node,
            kind,
            name,
            sandbox,
            src,
            lazy,
            fingerprint,
        })
    }
}

/// Create a placeholder child browsing context immediately so
/// `iframe.contentWindow` / `contentDocument` are non-null right after a
/// dynamic insertion, before the next layout-driven frame sync. The next
/// `sync_frames_after_layout` pass reuses this frame id and loads it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn materialize_pending_child_frame(
    tree: &mut FrameTree,
    parent: FrameId,
    owner: &PendingFrameOwner,
    parent_base_url: &Url,
    parent_origin: &FrameOrigin,
    parent_security: SecurityState,
    parent_csp: Option<&CspPolicy>,
    _parent_viewport: Size,
    parent_sandbox: Option<SandboxFlags>,
    prefers_dark: bool,
    local_children: Option<(&mut FxHashMap<NodeId, FrameId>, &mut Vec<FrameId>)>,
) -> Option<FrameId> {
    let mut local_children = local_children;
    // Reuse an existing frame id for this owner when present.
    let existing = if let Some((children, _)) = local_children.as_mut() {
        children.get(&owner.owner).copied()
    } else if parent == FrameId::ROOT {
        tree.root_children_by_node.get(&owner.owner).copied()
    } else {
        tree.get(parent)
            .and_then(|doc| doc.children.get(&owner.owner).copied())
    };
    if let Some(id) = existing {
        if tree.frames.contains_key(&id) {
            return Some(id);
        }
        // Drop stale mappings left by a removed frame.
        if let Some((children, _)) = local_children.as_mut() {
            children.remove(&owner.owner);
        } else if parent == FrameId::ROOT {
            tree.root_children_by_node.remove(&owner.owner);
            tree.root_children.retain(|child| *child != id);
        } else if let Some(doc) = tree.get_mut(parent) {
            doc.children.remove(&owner.owner);
            doc.child_order.retain(|child| *child != id);
        }
    }
    if tree.frames.len() >= HARD_MAX_FRAME_COUNT {
        return None;
    }
    let id = tree.allocate_id();
    let sandbox = merge_sandbox(parent_sandbox, owner.sandbox);
    let url = if matches!(owner.kind, FrameKind::Srcdoc | FrameKind::AboutBlank) {
        crate::util::about_blank_url()
    } else {
        owner
            .src
            .as_deref()
            .and_then(|raw| crate::load::resolve_url(parent_base_url, raw))
            .filter(|url| matches!(url.scheme(), "http" | "https" | "file" | "about" | "data"))
            .unwrap_or_else(crate::util::about_blank_url)
    };
    let base_url = if matches!(owner.kind, FrameKind::Srcdoc | FrameKind::AboutBlank) {
        parent_base_url.clone()
    } else {
        url.clone()
    };
    let origin = compute_origin(owner.kind, &url, parent_origin, sandbox);
    let viewport = Size::new(300.0, 150.0);
    let meta = FrameMeta {
        id,
        parent: if parent == FrameId::ROOT {
            None
        } else {
            Some(parent)
        },
        owner_node: Some(owner.owner),
        name: owner.name.clone(),
        kind: owner.kind,
        sandbox,
        viewport,
        lazy: owner.lazy,
        owner_fingerprint: owner.fingerprint,
        js_budget_allowed: false,
    };
    let dom = DomTree::new();
    let media = media_context_for(viewport, prefers_dark);
    let styles = browser_css::compute_styles(&dom, &[], &media);
    let layout = LayoutTree::empty(viewport);
    let doc = placeholder_document_with(
        meta,
        FrameLoadState::Pending,
        url,
        base_url,
        origin,
        parent_security,
        parent_csp.cloned(),
        dom,
        styles,
        layout,
    );
    tree.frames.insert(id, doc);
    if let Some((children, order)) = local_children {
        children.insert(owner.owner, id);
        if !order.contains(&id) {
            order.push(id);
        }
    } else if parent == FrameId::ROOT {
        tree.root_children_by_node.insert(owner.owner, id);
        if !tree.root_children.contains(&id) {
            tree.root_children.push(id);
        }
    } else if let Some(parent_doc) = tree.get_mut(parent) {
        parent_doc.children.insert(owner.owner, id);
        if !parent_doc.child_order.contains(&id) {
            parent_doc.child_order.push(id);
        }
    } else {
        tree.frames.remove(&id);
        return None;
    }
    Some(id)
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
    if matches!(kind, FrameKind::Srcdoc | FrameKind::AboutBlank)
        && let FrameOrigin::Tuple(tuple) = origin
        && let Ok(parsed) = Url::parse(&format!("{tuple}/"))
    {
        return parsed;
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
    scripting_enabled: bool,
) -> (Vec<StyleSheet>, StyleIndex, StyleTree) {
    let mut sheets = browser_css::build_document_stylesheets_with_bases_and_scripting(
        dom,
        external_css,
        blocker_css,
        media,
        Some(base_url.as_str()),
        scripting_enabled,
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

/// Clamp retained inner scroll offsets for a child document against its
/// current layout and push them into the layout tree.
fn clamp_frame_inner_scroll(doc: &mut FrameDocument) {
    let mut map = std::mem::take(&mut doc.inner_scroll);
    map.retain(|node, _| doc.dom.is_connected(*node));
    for (node, offset) in map.iter_mut() {
        let x = if offset.x.is_finite() {
            offset.x.max(0.0)
        } else {
            0.0
        };
        let y = if offset.y.is_finite() {
            offset.y.max(0.0)
        } else {
            0.0
        };
        if let Some(max) = doc.layout.max_inner_scroll(*node) {
            *offset = Point::new(x.clamp(0.0, max.x), y.clamp(0.0, max.y));
        } else {
            *offset = Point::new(x, y);
        }
    }
    doc.inner_scroll = map;
    doc.layout.set_inner_scroll_offsets(&doc.inner_scroll);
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
        doc.sheets_generation = None;
    }
    if doc.sheets.is_none()
        || doc.style_index.is_none()
        || doc.sheets_generation != Some(doc.dom.stylesheet_generation())
    {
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
            doc.js_enabled,
        );
        doc.sheets = Some(sheets);
        doc.style_index = Some(index);
        doc.sheets_generation = Some(doc.dom.stylesheet_generation());
        doc.styles = styles;
    } else {
        let use_container = styles_use_container(&doc.styles, doc.style_index.as_ref());
        let container_sizes = if use_container && !doc.container_sizes.is_empty() {
            Some(&doc.container_sizes)
        } else {
            None
        };
        if let (Some(sheets), Some(index)) = (doc.sheets.as_ref(), doc.style_index.as_ref()) {
            let styles = browser_css::compute_styles_reusing(
                &doc.dom,
                sheets,
                &media,
                index,
                container_sizes,
                &doc.styles,
            );
            doc.styles = styles;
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
    clamp_frame_inner_scroll(doc);
    doc.display_list_valid = false;
    doc.generation = doc.dom.generation();
    doc.pending_hover_generation = None;
}

/// Recompute child hover styles using cached sheets, reusing equal computed
/// styles; classifies the change so paint-only hovers can skip relayout.
pub(crate) fn recompute_frame_hover_styles(
    doc: &mut FrameDocument,
    cfg: &EngineConfig,
) -> crate::page::HoverStyleChange {
    use crate::page::HoverStyleChange;
    if doc
        .style_index
        .as_ref()
        .is_some_and(|index| !index.uses_hover())
    {
        doc.pending_hover_generation = None;
        return HoverStyleChange::Unchanged;
    }
    let media = media_context_for(doc.viewport, cfg.prefers_dark);
    let (Some(sheets), Some(index)) = (doc.sheets.as_ref(), doc.style_index.as_ref()) else {
        return HoverStyleChange::Layout;
    };
    let container_sizes = if doc.container_sizes.is_empty() {
        None
    } else {
        Some(&doc.container_sizes)
    };
    let styles = browser_css::compute_styles_reusing(
        &doc.dom,
        sheets,
        &media,
        index,
        container_sizes,
        &doc.styles,
    );
    if crate::page::style_trees_equal(&doc.styles, &styles) {
        return HoverStyleChange::Unchanged;
    }
    let (diff, changed_nodes) = browser_css::diff_style_trees_with_nodes(&doc.styles, &styles);
    doc.styles = styles;
    match diff {
        browser_css::StyleTreeDiff::Unchanged => HoverStyleChange::Unchanged,
        browser_css::StyleTreeDiff::LayoutAffecting => HoverStyleChange::Layout,
        browser_css::StyleTreeDiff::PaintOnly => {
            let resolver = FrameImageResolver {
                node_images: &doc.images,
                url_images: &doc.url_images,
                base_url: &doc.base_url,
            };
            match doc.layout.update_styles_paint_only(
                &doc.dom,
                &doc.styles,
                &changed_nodes,
                browser_layout::VisualViewport::frame(doc.scroll),
                &resolver,
            ) {
                browser_layout::PaintOnlyUpdate::Unsupported => HoverStyleChange::Layout,
                browser_layout::PaintOnlyUpdate::Full => HoverStyleChange::PaintOnly {
                    old: None,
                    new: None,
                    full_reset: true,
                },
                browser_layout::PaintOnlyUpdate::Partial { old, new } => {
                    HoverStyleChange::PaintOnly {
                        old,
                        new,
                        full_reset: false,
                    }
                }
            }
        }
    }
}

fn rebuild_frame_display_list_with(
    doc: &mut FrameDocument,
    highlight: Option<&FindHighlight>,
    selection: Option<&SelectionHighlight>,
) {
    doc.display_list = compress_frame_display_list(doc.layout.build_display_list_with_selection(
        &doc.dom,
        &doc.styles,
        highlight,
        selection,
    ));
    doc.display_list_valid = true;
}

/// Split a frame's own display list at `DrawFrame` boundaries into `SubList`
/// segments so nested-frame composition can embed the frame's own items via
/// `Arc` clones instead of cloning every item.
///
/// Each segment and each `DrawFrame` is wrapped with balanced copies of any
/// enclosing clip/transform/opacity/viewport/sticky/fixed scope markers, so
/// the compressed list renders identically when expanded inline (every unit
/// sees the same active scope state and paint order). Scopes left open at the
/// end of the list are closed at the end (render-neutral, nothing follows);
/// stray pop markers with no open scope are emitted verbatim as barriers
/// between balanced compressed regions. Only lists with mismatched scope
/// kinds, excessive nesting or excessive exact wrapper expansion are kept
/// verbatim.
fn compress_frame_display_list(mut list: DisplayList) -> Arc<DisplayList> {
    if !display_list_has_draw_frame(&list) {
        return Arc::new(list);
    }
    // Painter/box depth caps are 1024-2048; keep a documented defensive cap.
    const MAX_COMPRESS_DEPTH: usize = 1024;
    // Exact wrapper-expansion caps: item-wise copying remains the fallback for
    // pathological lists, but normal scope/frame combinations compress.
    const MAX_COMPRESS_EXPANSION_RATIO: usize = 256;
    const MAX_COMPRESSED_ITEMS: usize = 1_000_000;
    let mut stack: Vec<u8> = Vec::new();
    for item in list.items() {
        if let Some(kind) = scope_push_kind(item) {
            if stack.len() >= MAX_COMPRESS_DEPTH {
                return Arc::new(list);
            }
            stack.push(kind);
        } else if let Some(kind) = scope_pop_kind(item)
            && let Some(top) = stack.last()
        {
            if *top != kind {
                return Arc::new(list);
            }
            stack.pop();
        }
    }
    // Compute the exact number of emitted items (including SubList contents)
    // produced by the split pass below so compression is only skipped when the
    // exact expansion exceeds the defensive cap.
    let mut emitted_items = 0usize;
    let mut open_depth = 0usize;
    let mut segment_len = 0usize;
    let mut segment_has_content = false;
    let mut needs_prefix = false;
    let flush_count = |emitted: &mut usize,
                       segment_len: &mut usize,
                       has_content: &mut bool,
                       open_depth: usize| {
        if *has_content {
            *emitted = emitted
                .saturating_add(*segment_len)
                .saturating_add(open_depth);
        }
        *segment_len = 0;
        *has_content = false;
    };
    for item in list.items() {
        if scope_push_kind(item).is_some() {
            if needs_prefix {
                segment_len = segment_len.saturating_add(open_depth);
                needs_prefix = false;
            }
            open_depth = open_depth.saturating_add(1);
            segment_len = segment_len.saturating_add(1);
        } else if scope_pop_kind(item).is_some() {
            if needs_prefix {
                segment_len = segment_len.saturating_add(open_depth);
                needs_prefix = false;
            }
            if open_depth == 0 {
                flush_count(
                    &mut emitted_items,
                    &mut segment_len,
                    &mut segment_has_content,
                    0,
                );
                emitted_items = emitted_items.saturating_add(1);
            } else {
                open_depth = open_depth.saturating_sub(1);
                segment_len = segment_len.saturating_add(1);
            }
        } else if matches!(item, DisplayItem::DrawFrame { .. }) {
            flush_count(
                &mut emitted_items,
                &mut segment_len,
                &mut segment_has_content,
                open_depth,
            );
            emitted_items =
                emitted_items.saturating_add(open_depth.saturating_mul(2).saturating_add(1));
            needs_prefix = true;
        } else {
            if needs_prefix {
                segment_len = segment_len.saturating_add(open_depth);
                needs_prefix = false;
            }
            segment_len = segment_len.saturating_add(1);
            segment_has_content = true;
        }
    }
    flush_count(
        &mut emitted_items,
        &mut segment_len,
        &mut segment_has_content,
        open_depth,
    );
    let cap = list
        .len()
        .saturating_mul(MAX_COMPRESS_EXPANSION_RATIO)
        .saturating_add(16_384)
        .min(MAX_COMPRESSED_ITEMS);
    if emitted_items > cap {
        return Arc::new(list);
    }
    let mut items = std::mem::take(&mut list.items);
    let mut out = DisplayList::with_capacity(list.len().min(1024));
    let mut segment = DisplayList::new();
    let mut segment_has_content = false;
    let mut open: Vec<(DisplayItem, DisplayItem)> = Vec::new();
    let mut needs_prefix = false;
    for item in items.drain(..) {
        if let Some(kind) = scope_push_kind(&item) {
            if needs_prefix {
                for (push, _) in &open {
                    segment.push(push.clone());
                }
                needs_prefix = false;
            }
            open.push((item.clone(), scope_pop_item(kind)));
            segment.push(item);
        } else if scope_pop_kind(&item).is_some() {
            if needs_prefix {
                for (push, _) in &open {
                    segment.push(push.clone());
                }
                needs_prefix = false;
            }
            if open.is_empty() {
                flush_compressed_segment(&mut segment, &mut segment_has_content, &open, &mut out);
                out.push(item);
            } else {
                open.pop();
                segment.push(item);
            }
        } else if matches!(item, DisplayItem::DrawFrame { .. }) {
            flush_compressed_segment(&mut segment, &mut segment_has_content, &open, &mut out);
            for (push, _) in &open {
                out.push(push.clone());
            }
            out.push(item);
            for (_, pop) in open.iter().rev() {
                out.push(pop.clone());
            }
            needs_prefix = true;
        } else {
            if needs_prefix {
                for (push, _) in &open {
                    segment.push(push.clone());
                }
                needs_prefix = false;
            }
            segment.push(item);
            segment_has_content = true;
        }
    }
    flush_compressed_segment(&mut segment, &mut segment_has_content, &open, &mut out);
    Arc::new(out)
}

fn scope_push_kind(item: &DisplayItem) -> Option<u8> {
    match item {
        DisplayItem::PushClip { .. } => Some(0),
        DisplayItem::PushTransform { .. } => Some(1),
        DisplayItem::PushOpacity { .. } => Some(2),
        DisplayItem::PushViewport { .. } => Some(3),
        DisplayItem::PushSticky { .. } => Some(4),
        DisplayItem::PushFixed => Some(5),
        DisplayItem::PushMask { .. } => Some(6),
        _ => None,
    }
}

fn scope_pop_kind(item: &DisplayItem) -> Option<u8> {
    match item {
        DisplayItem::PopClip => Some(0),
        DisplayItem::PopTransform => Some(1),
        DisplayItem::PopOpacity => Some(2),
        DisplayItem::PopViewport => Some(3),
        DisplayItem::PopSticky => Some(4),
        DisplayItem::PopFixed => Some(5),
        DisplayItem::PopMask => Some(6),
        _ => None,
    }
}

fn scope_pop_item(kind: u8) -> DisplayItem {
    match kind {
        0 => DisplayItem::PopClip,
        1 => DisplayItem::PopTransform,
        2 => DisplayItem::PopOpacity,
        3 => DisplayItem::PopViewport,
        4 => DisplayItem::PopSticky,
        5 => DisplayItem::PopFixed,
        _ => DisplayItem::PopMask,
    }
}

fn flush_compressed_segment(
    segment: &mut DisplayList,
    segment_has_content: &mut bool,
    open: &[(DisplayItem, DisplayItem)],
    out: &mut DisplayList,
) {
    if *segment_has_content && !segment.is_empty() {
        for (_, pop) in open.iter().rev() {
            segment.push(pop.clone());
        }
        out.push(DisplayItem::SubList(Arc::new(std::mem::take(segment))));
    } else {
        segment.items.clear();
    }
    *segment_has_content = false;
}

fn display_list_item_count(list: &DisplayList) -> usize {
    fn count(list: &DisplayList, depth: usize) -> usize {
        if depth > 64 {
            return list.len();
        }
        list.items().iter().fold(0usize, |acc, item| match item {
            DisplayItem::SubList(sub) => acc.saturating_add(count(sub, depth + 1)),
            _ => acc.saturating_add(1),
        })
    }
    count(list, 0)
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
        if let Some(parent_csp) = &parent.csp
            && !parent_csp.allows(ResourceType::Frame, &child_url, &parent.url)
        {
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
        let child_csp = CspPolicy::from_response_headers(&response.headers);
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
    let js_enabled = browser_js::JS_ENGINE_AVAILABLE
        && meta.js_budget_allowed
        && sandbox_allows_scripts(meta.sandbox)
        && match kind {
            FrameKind::AboutBlank | FrameKind::Srcdoc => parent.js_enabled,
            FrameKind::Frame | FrameKind::Iframe => {
                js_allowed_for_url_with(services.cfg, services.site_js, services.storage, &url)
            }
        };
    let parse_limit = node_cap.saturating_add(1).min(browser_dom::MAX_NODES);
    let parse_options = ParseOptions {
        scripting_enabled: js_enabled,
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
            && let Some(href) = dom.get_attribute(node, "href")
        {
            let href = href.trim();
            if !href.is_empty()
                && let Ok(base) = base_url.join(href)
            {
                base_url = base;
                has_base_element = true;
                break;
            }
        }
    }
    let title = crate::load::extract_title(&dom);
    let import_map = ImportMap::parse(&dom, &base_url);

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

    let (sheets, style_index, mut styles) = compute_frame_sheets_and_styles(
        &dom,
        &external_css,
        &blocker_css,
        &media,
        &base_url,
        None,
        js_enabled,
    );
    let mut images = FxHashMap::default();
    let mut image_states = FxHashMap::default();
    let mut url_images = FxHashMap::default();
    let mut failed_background_urls = FxHashSet::default();
    {
        let mut loader = crate::load::DocumentImageLoader {
            dom: &dom,
            styles: &styles,
            sheets: Some(&sheets),
            media,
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
            image_states: &mut image_states,
            failed_background_urls: &mut failed_background_urls,
            device_pixel_ratio: services.cfg.scale_factor,
        };
        let _ = loader.load_images();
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
                js_enabled,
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
    let sheets_generation = Some(dom.stylesheet_generation());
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
        inner_scroll: FxHashMap::default(),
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
        sheets_generation,
        container_sizes,
        layout,
        display_list: compress_frame_display_list(display_list),
        display_list_valid: true,
        generation,
        images,
        image_states,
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
        js_enabled,
        js_initialized: false,
        js_disabled_for_load: false,
        js_timeout_count: 0,
        timer_origin: None,
        import_map,
        adopted_stylesheets: FxHashMap::default(),
        handled_scripts: FxHashSet::default(),
        pending_dynamic_scripts: Vec::new(),
        pending_dynamic_images: Vec::new(),
        current_script: None,
        history_state: "null".to_string(),
        has_base_element,
        html_bytes,
        owner_fingerprint: meta.owner_fingerprint,
    }
}

fn merge_sandbox(
    parent: Option<SandboxFlags>,
    child: Option<SandboxFlags>,
) -> Option<SandboxFlags> {
    match (parent, child) {
        (None, child) => child,
        (parent, None) => parent,
        (Some(parent), Some(child)) => Some(SandboxFlags::from_bits(parent.bits() & child.bits())),
    }
}

fn sandbox_allows_scripts(sandbox: Option<SandboxFlags>) -> bool {
    sandbox.is_none_or(|flags| flags.allows_scripts())
}

fn js_allowed_for_url_with(
    cfg: &EngineConfig,
    site_js: &FxHashMap<String, bool>,
    storage: Option<&Arc<Mutex<Storage>>>,
    url: &Url,
) -> bool {
    use browser_storage::JsMode;
    if url.scheme() == "about" {
        return false;
    }
    let key = site_key(url);
    let override_value = site_js.get(&key).copied().or_else(|| {
        let storage = storage?;
        let guard = storage.lock().unwrap_or_else(|poison| poison.into_inner());
        let settings = guard.site_settings(&key).ok().flatten()?;
        settings.js_enabled
    });
    match cfg.config.javascript.mode {
        JsMode::Disabled => false,
        JsMode::Enabled => override_value != Some(false),
        JsMode::Allowlist => override_value == Some(true),
    }
}

fn effective_child_js_pool(cfg: &EngineConfig) -> usize {
    let total = crate::config::mib(cfg.config.javascript.max_heap_mb);
    if total == 0 {
        return 0;
    }
    cfg.frame_js_pool_bytes.min(total / 2)
}

fn effective_child_js_frames(cfg: &EngineConfig) -> usize {
    let max_realms = cfg.max_frame_js_frames.clamp(1, 4);
    let heap = cfg.frame_js_max_heap_bytes;
    let pool = effective_child_js_pool(cfg);
    if heap == 0 || pool == 0 {
        // Unlimited child heap (or an unlimited root heap) imposes no
        // aggregate pool limit; the realm-count cap still applies.
        return max_realms;
    }
    let heap = heap.clamp(4 * 1024 * 1024, 8 * 1024 * 1024);
    let by_pool = pool / heap.max(1);
    max_realms.min(by_pool)
}

fn child_js_quota_available(
    tree: &FrameTree,
    reserved: &ReservedUsage,
    cfg: &EngineConfig,
) -> bool {
    let max = effective_child_js_frames(cfg);
    if max == 0 {
        return false;
    }
    let active = tree
        .frames
        .values()
        .filter(|doc| doc.js_enabled && !doc.js_disabled_for_load)
        .count()
        .saturating_add(reserved.js_frames);
    active < max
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
    meta.js_budget_allowed = child_js_quota_available(tree, reserved, services.cfg);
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
        js_enabled: doc.js_enabled && !doc.js_disabled_for_load,
        sandbox: doc.sandbox,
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
    if doc.js_enabled {
        child_reserved.js_frames = child_reserved.js_frames.saturating_add(1);
    }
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
        owner.sandbox = merge_sandbox(parent.sandbox, owner.sandbox);
        let mut frame_id = children_map.get(&owner.node).copied();
        if let Some(existing) = frame_id
            && !tree.frames.contains_key(&existing)
        {
            children_map.remove(&owner.node);
            frame_id = None;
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
                && matches!(owner.lazy, LazyState::Lazy { .. })
            {
                owner.lazy = LazyState::Lazy {
                    near_viewport: true,
                };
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
            if let Some(doc) = tree.frames.get_mut(&frame_id)
                && !matches!(doc.load, FrameLoadState::Failed(FrameFailure::DepthCap))
            {
                degrade_to_placeholder(
                    doc,
                    FrameFailure::DepthCap,
                    services.rasterizer.text_engine_mut(),
                    services.cfg.prefers_dark,
                );
            }
            continue;
        }
        if frame_ordinal > tree.budget.frames {
            if let Some(doc) = tree.frames.get_mut(&frame_id)
                && !matches!(doc.load, FrameLoadState::Failed(FrameFailure::CountCap))
            {
                degrade_to_placeholder(
                    doc,
                    FrameFailure::CountCap,
                    services.rasterizer.text_engine_mut(),
                    services.cfg.prefers_dark,
                );
            }
            continue;
        }
        let cap_cleared = tree.frames.get(&frame_id).is_some_and(|doc| {
            matches!(
                doc.load,
                FrameLoadState::Failed(FrameFailure::CountCap | FrameFailure::DepthCap)
            )
        });
        if cap_cleared && let Some(doc) = tree.frames.get_mut(&frame_id) {
            doc.load = FrameLoadState::Pending;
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
    js_enabled: bool,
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
        js_enabled,
        sandbox: None,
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
            if doc.sheets.is_none()
                || doc.style_index.is_none()
                || doc.sheets_generation != Some(doc.dom.stylesheet_generation())
            {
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
                    doc.js_enabled,
                );
                doc.sheets = Some(sheets);
                doc.style_index = Some(index);
                doc.sheets_generation = Some(doc.dom.stylesheet_generation());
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
            self.js_enabled && !self.js_disabled_for_load,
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
            site_js: &self.site_js,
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
        self.init_pending_child_js();
        if let Some(target) = self.pointer_target
            && target.frame_id() != FrameId::ROOT
            && self.frames.get(target.frame_id()).is_none()
        {
            self.pointer_target = None;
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
        } else if let DisplayItem::SubList(sub) = item {
            total = total.saturating_add(display_list_item_count(sub));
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
            text: Arc::from(message),
            style: Arc::new(style),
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
    if display_list_has_draw_frame(&doc.display_list) {
        expand_child_frame_items_into(tree, child_id, doc, out, remaining, depth + 1, memo);
    } else {
        // Leaf child frame: reference its display list without cloning items.
        out.push(DisplayItem::SubList(Arc::clone(&doc.display_list)));
        *remaining = remaining.saturating_sub(doc.display_list.len());
    }
    out.push(DisplayItem::PopTransform);
    out.push(DisplayItem::PopViewport);
    out.push(DisplayItem::PopClip);
    *remaining = remaining.saturating_sub(3);
}

fn display_list_has_draw_frame(list: &DisplayList) -> bool {
    list.items()
        .iter()
        .any(|item| matches!(item, DisplayItem::DrawFrame { .. }))
}

fn push_items_within_budget(
    items: &[DisplayItem],
    out: &mut DisplayList,
    remaining: &mut usize,
    depth: usize,
) {
    if depth > 64 {
        return;
    }
    for item in items {
        if *remaining == 0 {
            return;
        }
        match item {
            DisplayItem::SubList(sub) => {
                let count = display_list_item_count(sub);
                if count <= *remaining {
                    out.push(DisplayItem::SubList(Arc::clone(sub)));
                    *remaining = remaining.saturating_sub(count);
                } else {
                    push_items_within_budget(sub.items(), out, remaining, depth + 1);
                }
            }
            other => {
                out.push(other.clone());
                *remaining = remaining.saturating_sub(1);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn expand_child_frame_items_into(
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
            DisplayItem::SubList(sub) => {
                let count = display_list_item_count(sub);
                if count <= *remaining {
                    out.push(DisplayItem::SubList(Arc::clone(sub)));
                    *remaining = remaining.saturating_sub(count);
                } else {
                    push_items_within_budget(sub.items(), out, remaining, 0);
                }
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
    mut root_items: DisplayList,
    budget: usize,
) -> DisplayList {
    // Fast path: no embedded frames, so the freshly built root display list can
    // be used directly without cloning every item.
    if !display_list_has_draw_frame(&root_items) {
        return root_items;
    }
    let mut out = DisplayList::with_capacity(root_items.len().min(budget));
    let mut remaining = budget;
    let mut memo: FxHashMap<FrameId, usize> = FxHashMap::default();
    for item in std::mem::take(&mut root_items.items) {
        match item {
            DisplayItem::DrawFrame { node, content_rect } => {
                expand_frame_draw(
                    tree,
                    FrameId::ROOT,
                    node,
                    content_rect,
                    &mut out,
                    &mut remaining,
                    1,
                    &mut memo,
                );
            }
            other => {
                out.push(other);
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
        js_enabled: parent_doc.js_enabled && !parent_doc.js_disabled_for_load,
        sandbox: parent_doc.sandbox,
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

    /// Apply partial display-list/tile invalidation for child-frame scroll
    /// changes (no DOM/layout mutation) and paint when visible.
    ///
    /// Falls back to a full display-list rebuild/tile reset when the root list
    /// is invalid, another child display list is stale, or a child frame
    /// viewport rect cannot be resolved (including non-invertible or
    /// unresolvable transforms).
    pub(crate) fn apply_child_scroll_composition(
        &mut self,
        frames: &[FrameId],
        events: &mut Vec<EngineToUi>,
    ) {
        let changed: Vec<FrameId> = frames
            .iter()
            .copied()
            .filter(|frame| *frame != FrameId::ROOT && self.frames.get(*frame).is_some())
            .collect();
        if changed.is_empty() {
            return;
        }
        let mut tree = std::mem::take(&mut self.frames);
        for &frame in &changed {
            if let Some(doc) = tree.get_mut(frame) {
                doc.display_list_valid = false;
            }
        }
        self.frames = tree;
        if self.dom.generation() != self.last_built_generation
            || events
                .iter()
                .any(|event| matches!(event, EngineToUi::LoadStarted { .. }))
        {
            self.display_list_valid = false;
            return;
        }
        self.rebuild_display_list_for_scroll_changes(&[], &changed, false);
        if !self.visible {
            return;
        }
        let frame = self.paint_scroll_frame();
        events.push(EngineToUi::FrameReady {
            tab_id: self.tab_id,
            frame,
        });
    }

    /// Map a child-local visual content rectangle (unzoomed child CSS px,
    /// inner-scroll adjusted, before child page scroll) into root content
    /// coordinates, applying child zoom, nested frame transforms,
    /// ancestor/root CSS transforms, sticky/fixed translations and inner
    /// scrolls, and clipping to each enclosing frame viewport. Returns `None`
    /// when the chain cannot be resolved safely (missing frame/owner,
    /// non-invertible/unresolvable transform, or non-finite geometry).
    pub(crate) fn map_child_visual_rect_to_root(&self, frame: FrameId, rect: Rect) -> Option<Rect> {
        if !rect.x.is_finite()
            || !rect.y.is_finite()
            || !rect.width.is_finite()
            || !rect.height.is_finite()
        {
            return None;
        }
        if frame == FrameId::ROOT {
            return Some(rect);
        }
        let mut current = frame;
        let mut mapped = rect;
        let mut guard = 0usize;
        loop {
            guard += 1;
            if guard > MAX_FRAME_DEPTH + 4 {
                return None;
            }
            let doc = self.frames.get(current)?;
            let owner = doc.owner_node?;
            let parent = doc.parent.unwrap_or(FrameId::ROOT);
            let (parent_layout, parent_viewport) = if parent == FrameId::ROOT {
                (
                    &self.layout,
                    browser_layout::VisualViewport::root(self.scroll),
                )
            } else {
                let parent_doc = self.frames.get(parent)?;
                (
                    &parent_doc.layout,
                    browser_layout::VisualViewport::frame(parent_doc.scroll),
                )
            };
            let frame_rect = parent_layout.frame_content_rect(owner)?;
            if !frame_rect.x.is_finite()
                || !frame_rect.y.is_finite()
                || !frame_rect.width.is_finite()
                || !frame_rect.height.is_finite()
            {
                return None;
            }
            if frame_rect.width <= 0.0 || frame_rect.height <= 0.0 {
                return Some(Rect::ZERO);
            }
            let sx = if doc.scroll.x.is_finite() {
                doc.scroll.x
            } else {
                return None;
            };
            let sy = if doc.scroll.y.is_finite() {
                doc.scroll.y
            } else {
                return None;
            };
            let zoom = doc.layout.zoom();
            if !zoom.is_finite() || zoom <= 0.0 {
                return None;
            }
            let viewport = doc.layout.logical_viewport();
            if !viewport.width.is_finite() || !viewport.height.is_finite() {
                return None;
            }
            let matrix = parent_layout.frame_content_matrix(owner, parent_viewport)?;
            let Some(next) =
                map_child_rect_through_frame(mapped, Point::new(sx, sy), zoom, viewport, matrix)
            else {
                return Some(Rect::ZERO);
            };
            if next.width <= 0.0 || next.height <= 0.0 {
                return Some(Rect::ZERO);
            }
            if parent == FrameId::ROOT {
                let out = Rect::new(
                    next.x - 1.0,
                    next.y - 1.0,
                    next.width + 2.0,
                    next.height + 2.0,
                );
                return (out.x.is_finite()
                    && out.y.is_finite()
                    && out.width.is_finite()
                    && out.height.is_finite())
                .then_some(out);
            }
            mapped = next;
            current = parent;
        }
    }

    /// Visual (inner-scroll-adjusted) invalidation rects for a child frame's
    /// selection in child-local content coordinates. `None` means bounds could
    /// not be resolved and callers must fall back to the whole child viewport.
    pub(crate) fn child_selection_visual_rects(
        &self,
        frame: FrameId,
        selection: Option<TextSelection>,
    ) -> Option<Vec<Rect>> {
        let Some(selection) = selection else {
            return Some(Vec::new());
        };
        let doc = self.frames.get(frame)?;
        let Some(highlight) = doc.layout.selection_highlight(selection) else {
            return Some(Vec::new());
        };
        doc.layout.selection_visual_rects(
            &highlight,
            browser_layout::VisualViewport::frame(doc.scroll),
        )
    }

    /// Apply partial display-list/tile invalidation for child-frame changes
    /// whose affected pixels are bounded by child-local visual rects, mapping
    /// them into root coordinates and invalidating only intersecting root
    /// tiles (plus the child frame viewport when mapping is unresolved).
    pub(crate) fn apply_child_rect_composition(
        &mut self,
        changes: &[ChildRectChange],
        events: &mut Vec<EngineToUi>,
    ) {
        self.apply_rect_composition(&[], changes, events);
    }

    /// Apply partial display-list/tile invalidation for child frames whose DOM
    /// was mutated and relayouted by child JS while the root document/layout
    /// stayed unchanged. Returns true when the partial composition painted a
    /// frame into `events`; false means the caller must fall back to a full
    /// root composition reset (root generation is bumped to schedule it).
    pub(crate) fn apply_child_dom_composition(
        &mut self,
        frames: &[FrameId],
        events: &mut Vec<EngineToUi>,
    ) -> bool {
        let mut changed: Vec<FrameId> = Vec::new();
        for &frame in frames {
            if frame != FrameId::ROOT
                && self.frames.get(frame).is_some()
                && !changed.contains(&frame)
            {
                changed.push(frame);
            }
        }
        if changed.is_empty() {
            return false;
        }
        if self.visible
            && self.display_list_valid
            && self.dom.generation() == self.last_built_generation
            && self.find_query.is_empty()
            && !events
                .iter()
                .any(|event| matches!(event, EngineToUi::LoadStarted { .. }))
        {
            // Child DOM mutations can add/remove nested frames; resync the
            // frame tree (and load newly discovered frames) without
            // relayouting the root document.
            self.sync_frames_after_layout();
            if self.dom.generation() != self.last_built_generation {
                // A nested child script mutated the root during sync.
                self.display_list_valid = false;
                self.invalidate_frame_composition();
                return false;
            }
            let changes: Vec<ChildRectChange> = changed
                .into_iter()
                .map(|frame| ChildRectChange { frame, rects: None })
                .collect();
            let mut out = Vec::new();
            self.apply_rect_composition(&[], &changes, &mut out);
            events.extend(out);
            return true;
        }
        self.dom.bump_generation();
        self.display_list_valid = false;
        self.invalidate_frame_composition();
        false
    }

    /// Apply partial display-list/tile invalidation for root-content rects
    /// and/or child-frame changes. Child-local rects are mapped into root
    /// coordinates; mapped rects that clip empty inside the child viewport
    /// mean nothing visible in that frame changed, so its tiles are kept
    /// (the display list is still rebuilt and the overlay cache dropped).
    /// Unresolved mappings fall back to the whole child viewport, and only
    /// unresolvable frame geometry forces a full tile reset.
    pub(crate) fn apply_rect_composition(
        &mut self,
        root_rects: &[Rect],
        changes: &[ChildRectChange],
        events: &mut Vec<EngineToUi>,
    ) {
        let mut merged: Vec<(FrameId, Option<Vec<Rect>>)> = Vec::new();
        for change in changes {
            if change.frame == FrameId::ROOT || self.frames.get(change.frame).is_none() {
                continue;
            }
            if let Some((_, existing)) = merged.iter_mut().find(|(frame, _)| *frame == change.frame)
            {
                match (existing.as_mut(), &change.rects) {
                    (Some(list), Some(more)) => list.extend(more.iter().copied()),
                    _ => *existing = None,
                }
            } else {
                merged.push((change.frame, change.rects.clone()));
            }
        }
        if merged.is_empty() && root_rects.is_empty() {
            return;
        }
        let mut tree = std::mem::take(&mut self.frames);
        for (frame, _) in &merged {
            if let Some(doc) = tree.get_mut(*frame) {
                doc.display_list_valid = false;
            }
        }
        self.frames = tree;
        if self.dom.generation() != self.last_built_generation
            || events
                .iter()
                .any(|event| matches!(event, EngineToUi::LoadStarted { .. }))
        {
            self.display_list_valid = false;
            return;
        }
        let mut rects: Vec<Rect> = Vec::new();
        let mut allowed: Vec<FrameId> = Vec::new();
        let mut force_full = false;
        for &rect in root_rects {
            if rect.x.is_finite()
                && rect.y.is_finite()
                && rect.width.is_finite()
                && rect.height.is_finite()
                && rect.width > 0.0
                && rect.height > 0.0
            {
                rects.push(rect);
            } else {
                force_full = true;
            }
        }
        for (frame, child_rects) in &merged {
            if !allowed.contains(frame) {
                allowed.push(*frame);
            }
            let mut frame_rects: Vec<Rect> = Vec::new();
            let mut mapped_all = true;
            match child_rects {
                Some(list) => {
                    for &rect in list {
                        match self.map_child_visual_rect_to_root(*frame, rect) {
                            Some(mapped) => {
                                if mapped.width > 0.0
                                    && mapped.height > 0.0
                                    && mapped.x.is_finite()
                                    && mapped.y.is_finite()
                                {
                                    frame_rects.push(mapped);
                                }
                            }
                            None => {
                                mapped_all = false;
                                break;
                            }
                        }
                    }
                }
                None => mapped_all = false,
            }
            if !mapped_all {
                match self.root_frame_viewport_rect(*frame) {
                    Some(rect)
                        if rect.width > 0.0
                            && rect.height > 0.0
                            && rect.x.is_finite()
                            && rect.y.is_finite()
                            && rect.width.is_finite()
                            && rect.height.is_finite() =>
                    {
                        rects.push(rect);
                    }
                    _ => force_full = true,
                }
            } else if frame_rects.is_empty() {
                // Every changed rect mapped to an empty/clipped-out region of
                // the child viewport: no visible pixels changed in this frame.
            } else {
                rects.extend(frame_rects);
            }
        }
        if !force_full && rects.is_empty() {
            // Nothing visible changed, but the composed list must still be
            // rebuilt (child display lists were marked invalid above). Keep
            // cached tiles unless the root list or another loaded child list
            // is already stale.
            let other_child_invalid = self.frames.iter().any(|doc| {
                doc.load == FrameLoadState::Loaded
                    && !doc.display_list_valid
                    && !allowed.contains(&doc.id)
            });
            if !self.display_list_valid || other_child_invalid {
                force_full = true;
            }
        }
        if force_full {
            self.rebuild_display_list();
        } else if rects.is_empty() {
            self.rebuild_display_list_keeping_tiles();
        } else {
            let _ = self.rebuild_display_list_after_scroll(&rects, &allowed);
        }
        if !self.visible {
            return;
        }
        let frame = self.paint_scroll_frame();
        events.push(EngineToUi::FrameReady {
            tab_id: self.tab_id,
            frame,
        });
    }

    /// Rebuild the composed display list after child frames were relayouted
    /// (focus/selection state changes) and invalidate only tiles intersecting
    /// their mapped viewports. Falls back to a full composition reset when
    /// geometry cannot be resolved or the root list is stale. Does not paint.
    pub(crate) fn rebuild_after_child_frame_changes(&mut self, frames: &[FrameId]) {
        let mut allowed: Vec<FrameId> = Vec::new();
        for &frame in frames {
            if frame != FrameId::ROOT
                && self.frames.get(frame).is_some()
                && !allowed.contains(&frame)
            {
                allowed.push(frame);
            }
        }
        if allowed.is_empty() {
            return;
        }
        self.rebuild_display_list_for_scroll_changes(&[], &allowed, false);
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
            self.js_enabled && !self.js_disabled_for_load,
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
        let mut meta = FrameMeta::from_doc(&old);
        meta.js_budget_allowed =
            child_js_quota_available(&tree, &ReservedUsage::default(), &self.cfg);
        let mut descendants = old.child_order.clone();
        drop(old);
        while let Some(descendant) = descendants.pop() {
            if let Some(doc) = tree.frames.remove(&descendant) {
                descendants.extend(doc.child_order.iter().copied());
            }
        }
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
                site_js: &self.site_js,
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
                site_js: &self.site_js,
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
        self.init_pending_child_js();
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
            let mut scroll_changed = false;
            if let Some(doc) = self.frames.get_mut(frame_id) {
                let old_scroll = doc.scroll;
                doc.scroll = Point::new(entry.scroll_x, entry.scroll_y);
                doc.clamp_scroll();
                scroll_changed = doc.scroll != old_scroll;
                doc.inner_scroll = crate::page::restore_inner_scroll(
                    &doc.dom,
                    &mut doc.layout,
                    &entry.inner_scroll,
                );
                doc.display_list_valid = false;
            }
            if scroll_changed {
                self.queue_page_scroll_event(frame_id);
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

fn frame_scroll_target(rect: Rect, vp: Size, max: Point, scroll: Point) -> Point {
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
    Point::new(x.clamp(0.0, max.x), y.clamp(0.0, max.y))
}

/// Page scroll target that aligns `rect` (already adjusted for inner container
/// scroll offsets) inside the document viewport.
fn align_scroll_target(
    rect: Rect,
    vp: Size,
    max: Point,
    scroll: Point,
    block: Option<ScrollAlign>,
    inline: Option<ScrollAlign>,
) -> Point {
    if !rect.x.is_finite()
        || !rect.y.is_finite()
        || !rect.width.is_finite()
        || !rect.height.is_finite()
    {
        return scroll;
    }
    let vw = if vp.width.is_finite() {
        vp.width.max(1.0)
    } else {
        1.0
    };
    let vh = if vp.height.is_finite() {
        vp.height.max(1.0)
    } else {
        1.0
    };
    let mut x = scroll.x;
    let mut y = scroll.y;
    match block {
        Some(ScrollAlign::Start) => y = rect.y,
        Some(ScrollAlign::Center) => y = rect.y + rect.height / 2.0 - vh / 2.0,
        Some(ScrollAlign::End) => y = rect.bottom() - vh,
        Some(ScrollAlign::Nearest) => {
            if rect.y < y {
                y = rect.y;
            } else if rect.bottom() > y + vh {
                y = rect.bottom() - vh;
            }
        }
        None => {}
    }
    match inline {
        Some(ScrollAlign::Start) => x = rect.x,
        Some(ScrollAlign::Center) => x = rect.x + rect.width / 2.0 - vw / 2.0,
        Some(ScrollAlign::End) => x = rect.right() - vw,
        Some(ScrollAlign::Nearest) => {
            if rect.x < x {
                x = rect.x;
            } else if rect.right() > x + vw {
                x = rect.right() - vw;
            }
        }
        None => {}
    }
    Point::new(x.clamp(0.0, max.x), y.clamp(0.0, max.y))
}

/// Map one child-local visual content rect (unzoomed child CSS px, inner-scroll
/// adjusted, before page scroll) through a frame viewport: apply page scroll
/// and child zoom, clip to the logical child viewport, and transform through
/// the parent frame content matrix. Returns `None` for non-finite input; an
/// empty intersection yields `Rect::ZERO`.
fn map_child_rect_through_frame(
    rect: Rect,
    scroll: Point,
    zoom: f32,
    logical_viewport: Size,
    parent_matrix: browser_common::Affine2D,
) -> Option<Rect> {
    if !rect.x.is_finite()
        || !rect.y.is_finite()
        || !rect.width.is_finite()
        || !rect.height.is_finite()
        || !scroll.x.is_finite()
        || !scroll.y.is_finite()
        || !zoom.is_finite()
        || zoom <= 0.0
        || !logical_viewport.width.is_finite()
        || !logical_viewport.height.is_finite()
    {
        return None;
    }
    let after_scroll = Rect::new(
        (rect.x - scroll.x) * zoom,
        (rect.y - scroll.y) * zoom,
        rect.width * zoom,
        rect.height * zoom,
    );
    let viewport_rect = Rect::new(
        0.0,
        0.0,
        logical_viewport.width.max(0.0),
        logical_viewport.height.max(0.0),
    );
    let Some(clipped) = after_scroll.intersect(viewport_rect) else {
        return Some(Rect::ZERO);
    };
    let next = parent_matrix.transform_rect(clipped);
    if !next.x.is_finite()
        || !next.y.is_finite()
        || !next.width.is_finite()
        || !next.height.is_finite()
    {
        return None;
    }
    if next.width <= 0.0 || next.height <= 0.0 {
        return Some(Rect::ZERO);
    }
    Some(next)
}

/// Inner scroll containers and documents changed by a `scrollIntoView` pass.
#[derive(Default)]
pub(crate) struct ScrollIntoViewChanges {
    pub inner: Vec<(FrameId, NodeId)>,
    pub pages: Vec<FrameId>,
}

/// One child-frame invalidation request for the partial composition path.
#[derive(Clone)]
pub(crate) struct ChildRectChange {
    pub frame: FrameId,
    /// Child-local visual content rects (unzoomed child CSS px) whose pixels
    /// changed. `None` falls back to invalidating the whole child viewport.
    pub rects: Option<Vec<Rect>>,
}

/// Coalesced child hover style changes processed on tick.
#[derive(Default)]
pub(crate) struct ChildHoverChanges {
    /// Child frames invalidated by hover (paint-only rects or `None` for a
    /// child relayout, which only affects pixels inside the frame viewport).
    pub paint_only: Vec<ChildRectChange>,
}

impl ChildHoverChanges {
    pub fn changed(&self) -> bool {
        !self.paint_only.is_empty()
    }
}

/// Scroll changes produced while revealing a child frame's owner in its
/// ancestor chain, without invalidating the composed display list yet.
#[derive(Default)]
pub(crate) struct FrameRevealChanges {
    pub root_inner_nodes: Vec<NodeId>,
    pub child_frames: Vec<FrameId>,
}

/// Per-axis `scrollIntoView` alignment options.
#[derive(Clone, Copy, Default)]
pub(crate) struct ScrollIntoViewOptions {
    pub block: Option<ScrollAlign>,
    pub inline: Option<ScrollAlign>,
}

/// Mutable scroll state for one document during a `scrollIntoView` pass.
pub(crate) struct DocScrollState<'a> {
    pub frame: FrameId,
    pub layout: &'a mut LayoutTree,
    pub inner_scroll: &'a mut FxHashMap<NodeId, Point>,
    pub scroll: &'a mut Point,
}

/// Detached child document being mutated by its own JS host (its frame is not
/// currently in the frame tree while the child callback runs).
pub(crate) struct LocalScrollDoc<'a> {
    pub frame: FrameId,
    pub parent: FrameId,
    pub owner: Option<NodeId>,
    pub layout: &'a mut LayoutTree,
    pub inner_scroll: &'a mut FxHashMap<NodeId, Point>,
    pub scroll: &'a mut Point,
    pub display_list_valid: &'a mut bool,
}

impl LocalScrollDoc<'_> {
    fn state(&mut self) -> DocScrollState<'_> {
        DocScrollState {
            frame: self.frame,
            layout: &mut *self.layout,
            inner_scroll: &mut *self.inner_scroll,
            scroll: &mut *self.scroll,
        }
    }
}

fn scroll_doc_into_view(
    doc: DocScrollState<'_>,
    node: NodeId,
    options: ScrollIntoViewOptions,
    changes: &mut ScrollIntoViewChanges,
) -> bool {
    let DocScrollState {
        frame,
        layout,
        inner_scroll,
        scroll,
    } = doc;
    let Some(rect) = layout.node_rect(node) else {
        return false;
    };
    let (updates, visual) =
        layout.scroll_offsets_to_reveal_with(node, rect, options.block, options.inline);
    let mut changed = false;
    for (container, offset) in updates {
        if offset.x == 0.0 && offset.y == 0.0 {
            inner_scroll.remove(&container);
        } else {
            inner_scroll.insert(container, offset);
        }
        layout.set_inner_scroll_offset(container, offset);
        changes.inner.push((frame, container));
        changed = true;
    }
    let vp = layout.viewport();
    let content = layout.content_size();
    let max = Point::new(
        (content.width - vp.width).max(0.0),
        (content.height - vp.height).max(0.0),
    );
    let next = align_scroll_target(visual, vp, max, *scroll, options.block, options.inline);
    if next != *scroll {
        *scroll = next;
        changes.pages.push(frame);
        changed = true;
    }
    changed
}

fn reveal_frame_owner_in_doc(
    parent_frame: FrameId,
    doc: DocScrollState<'_>,
    owner: NodeId,
    changes: &mut ScrollIntoViewChanges,
) -> bool {
    let DocScrollState {
        layout,
        inner_scroll,
        scroll,
        ..
    } = doc;
    let Some(rect) = layout.frame_content_rect(owner) else {
        return false;
    };
    let (updates, visual) = layout.scroll_offsets_to_reveal(owner, rect);
    let mut changed = false;
    for (container, offset) in updates {
        if offset.x == 0.0 && offset.y == 0.0 {
            inner_scroll.remove(&container);
        } else {
            inner_scroll.insert(container, offset);
        }
        layout.set_inner_scroll_offset(container, offset);
        changes.inner.push((parent_frame, container));
        changed = true;
    }
    let vp = layout.viewport();
    let content = layout.content_size();
    let max = Point::new(
        (content.width - vp.width).max(0.0),
        (content.height - vp.height).max(0.0),
    );
    let next = frame_scroll_target(visual, vp, max, *scroll);
    if next != *scroll {
        *scroll = next;
        changes.pages.push(parent_frame);
        changed = true;
    }
    changed
}

fn reveal_owner_chain(
    root: DocScrollState<'_>,
    frames: &mut FrameTree,
    mut local: Option<&mut LocalScrollDoc<'_>>,
    mut parent: FrameId,
    mut owner: NodeId,
    changes: &mut ScrollIntoViewChanges,
) {
    let mut guard = 0usize;
    while guard <= MAX_FRAME_DEPTH + 4 {
        guard += 1;
        if parent == FrameId::ROOT {
            reveal_frame_owner_in_doc(
                FrameId::ROOT,
                DocScrollState {
                    frame: root.frame,
                    layout: &mut *root.layout,
                    inner_scroll: &mut *root.inner_scroll,
                    scroll: &mut *root.scroll,
                },
                owner,
                changes,
            );
            break;
        }
        if let Some(doc) = local.as_deref_mut().filter(|doc| doc.frame == parent) {
            let changed = reveal_frame_owner_in_doc(parent, doc.state(), owner, changes);
            if changed {
                *doc.display_list_valid = false;
            }
        } else if let Some(doc) = frames.get_mut(parent) {
            let changed = reveal_frame_owner_in_doc(
                parent,
                DocScrollState {
                    frame: parent,
                    layout: &mut doc.layout,
                    inner_scroll: &mut doc.inner_scroll,
                    scroll: &mut doc.scroll,
                },
                owner,
                changes,
            );
            if changed {
                doc.display_list_valid = false;
            }
        } else {
            break;
        }
        let next = if let Some(doc) = local.as_deref().filter(|doc| doc.frame == parent) {
            doc.owner.map(|owner| (doc.parent, owner))
        } else {
            frames.get(parent).and_then(|doc| {
                doc.owner_node
                    .map(|owner| (doc.parent.unwrap_or(FrameId::ROOT), owner))
            })
        };
        let Some((next_parent, next_owner)) = next else {
            break;
        };
        parent = next_parent;
        owner = next_owner;
    }
}

pub(crate) fn scroll_into_view_in_tree(
    root: DocScrollState<'_>,
    frames: &mut FrameTree,
    target: FrameId,
    node: NodeId,
    options: ScrollIntoViewOptions,
    mut local: Option<&mut LocalScrollDoc<'_>>,
) -> ScrollIntoViewChanges {
    let mut changes = ScrollIntoViewChanges::default();
    let mut ancestors: Option<(FrameId, NodeId)> = None;
    if target == FrameId::ROOT {
        scroll_doc_into_view(
            DocScrollState {
                frame: FrameId::ROOT,
                layout: &mut *root.layout,
                inner_scroll: &mut *root.inner_scroll,
                scroll: &mut *root.scroll,
            },
            node,
            options,
            &mut changes,
        );
    } else if let Some(doc) = local.as_deref_mut().filter(|doc| doc.frame == target) {
        if scroll_doc_into_view(doc.state(), node, options, &mut changes) {
            *doc.display_list_valid = false;
        }
        ancestors = doc.owner.map(|owner| (doc.parent, owner));
    } else if let Some(doc) = frames.get_mut(target) {
        let changed = scroll_doc_into_view(
            DocScrollState {
                frame: target,
                layout: &mut doc.layout,
                inner_scroll: &mut doc.inner_scroll,
                scroll: &mut doc.scroll,
            },
            node,
            options,
            &mut changes,
        );
        if changed {
            doc.display_list_valid = false;
        }
        ancestors = doc
            .owner_node
            .map(|owner| (doc.parent.unwrap_or(FrameId::ROOT), owner));
    }
    if let Some((parent, owner)) = ancestors {
        reveal_owner_chain(root, frames, local, parent, owner, &mut changes);
    }
    changes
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
    if let Some(anchor) = anchor
        && dom
            .get_attribute(anchor, "href")
            .is_some_and(|href| !href.trim().is_empty())
    {
        return CursorIcon::Pointer;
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
    if doc.layout.text_fragment_at_content(content) {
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
            if depth < MAX_FRAME_DEPTH + 1
                && let Some(child_id) = self.frames.child_for_owner(frame, node)
                && let Some(child_doc) = self.frames.get(child_id)
                && let Some(local) = layout.frame_local_point(node, point, scroll)
            {
                let inside = local.x >= 0.0
                    && local.y >= 0.0
                    && local.x <= child_doc.viewport.width.max(0.0)
                    && local.y <= child_doc.viewport.height.max(0.0);
                if inside && let Some(target) = self.hit_target_at(child_id, local, depth + 1) {
                    return Some(target);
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
                if !chain.contains(id)
                    && let Some(node) = doc.dom.node_mut(*id)
                    && node.flags.contains(browser_dom::NodeFlags::IS_HOVERED)
                {
                    node.flags.set_hovered(false);
                    changed = true;
                }
            }
            for id in chain {
                if !doc.hover_chain.contains(id)
                    && let Some(node) = doc.dom.node_mut(*id)
                    && !node.flags.contains(browser_dom::NodeFlags::IS_HOVERED)
                {
                    node.flags.set_hovered(true);
                    changed = true;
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

    /// Process coalesced child hover style updates on tick.
    pub(crate) fn process_child_pending_hover(&mut self) -> ChildHoverChanges {
        let mut tree = std::mem::take(&mut self.frames);
        let mut changes = ChildHoverChanges::default();
        for doc in tree.frames.values_mut() {
            if doc.pending_hover_generation.is_none() {
                continue;
            }
            let pending = doc.pending_hover_generation;
            doc.pending_hover_generation = None;
            if doc.load != FrameLoadState::Loaded || pending != Some(doc.dom.generation()) {
                continue;
            }
            match recompute_frame_hover_styles(doc, &self.cfg) {
                crate::page::HoverStyleChange::Layout => {
                    relayout_frame_document(doc, self.rasterizer.text_engine_mut(), &self.cfg);
                    doc.display_list_valid = false;
                    // A child relayout is clipped to the frame viewport;
                    // invalidating that mapped rect preserves root tiles
                    // outside the frame.
                    changes.paint_only.push(ChildRectChange {
                        frame: doc.id,
                        rects: None,
                    });
                }
                crate::page::HoverStyleChange::PaintOnly {
                    old,
                    new,
                    full_reset,
                } => {
                    doc.generation = doc.dom.generation();
                    doc.display_list_valid = false;
                    let rects = if full_reset {
                        None
                    } else {
                        let mut rects = Vec::new();
                        if let Some(rect) = old {
                            rects.push(rect);
                        }
                        if let Some(rect) = new {
                            rects.push(rect);
                        }
                        (!rects.is_empty()).then_some(rects)
                    };
                    changes.paint_only.push(ChildRectChange {
                        frame: doc.id,
                        rects,
                    });
                }
                crate::page::HoverStyleChange::Unchanged => {
                    doc.generation = doc.dom.generation();
                }
            }
        }
        self.frames = tree;
        changes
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
        let rect = doc.layout.text_fragment_rect(position.fragment)?;
        let content = Point::new(local_point.x + doc.scroll.x, local_point.y + doc.scroll.y);
        if !content.x.is_finite() || !content.y.is_finite() {
            return None;
        }
        let pad_y = (rect.height * 0.5).max(2.0);
        let pad_x = 4.0;
        let near_x = content.x >= rect.x - pad_x && content.x <= rect.right() + pad_x;
        let near_y = content.y >= rect.y - pad_y && content.y <= rect.bottom() + pad_y;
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
            if let Some(doc) = self.frames.get_mut(frame)
                && doc.focused != target
            {
                if let Some(old) = doc.focused
                    && let Some(node) = doc.dom.node_mut(old)
                {
                    node.flags.set_focused(false);
                }
                if let Some(new) = target
                    && let Some(node) = doc.dom.node_mut(new)
                {
                    node.flags.set_focused(true);
                }
                doc.focused = target;
                doc.dom.bump_generation();
                changed = true;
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
            if let Some(doc) = self.frames.get_mut(previous)
                && let Some(old) = doc.focused.take()
            {
                if let Some(node) = doc.dom.node_mut(old) {
                    node.flags.set_focused(false);
                }
                doc.dom.bump_generation();
                clear = true;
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
                if let Some(old) = doc.focused
                    && let Some(node) = doc.dom.node_mut(old)
                {
                    node.flags.set_focused(false);
                }
                if let Some(new) = target
                    && let Some(node) = doc.dom.node_mut(new)
                {
                    node.flags.set_focused(true);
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
        let root_dirty = self.dom.generation() != self.last_built_generation;
        if root_dirty {
            forms::ensure_form_states(&mut self.dom);
            self.rebuild_styles();
            self.rebuild_layout();
        }
        if !self.find_query.is_empty() {
            self.refresh_find_matches();
        }
        let frame = if root_dirty || !self.find_query.is_empty() {
            // Root layout or find highlights changed: rebuild every child
            // display list and the whole composition.
            self.invalidate_child_display_lists();
            self.rebuild_display_list();
            self.paint_frame()
        } else {
            // Only the navigated child's display list changed; invalidate the
            // mapped child frame viewport and preserve unaffected root tiles.
            self.invalidate_child_display_list(frame_id);
            let partial = self.rebuild_display_list_for_scroll_changes(&[], &[frame_id], false);
            if partial {
                self.paint_scroll_frame()
            } else {
                self.paint_frame()
            }
        };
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
        events.extend(std::mem::take(&mut self.pending_events));
        events
    }

    pub(crate) fn navigate_child_fragment(
        &mut self,
        frame_id: FrameId,
        url: Url,
    ) -> Vec<EngineToUi> {
        let mut target_scroll = None;
        let mut scroll_changed = false;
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
                let old_scroll = doc.scroll;
                doc.scroll = scroll;
                doc.clamp_scroll();
                scroll_changed = doc.scroll != old_scroll;
            }
        }
        if scroll_changed {
            self.queue_page_scroll_event(frame_id);
        }
        self.sync_current_history_frames();
        let mut events = Vec::new();
        let frame = if scroll_changed {
            self.invalidate_child_display_list(frame_id);
            let partial = self.rebuild_display_list_for_scroll_changes(&[], &[frame_id], false);
            if partial {
                self.paint_scroll_frame()
            } else {
                self.paint_frame()
            }
        } else if self.display_list_valid {
            self.paint_scroll_frame()
        } else {
            self.rebuild_display_list();
            self.paint_frame()
        };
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

    /// Mark one child frame's display list invalid so the next composition
    /// rebuilds only that child's list.
    pub(crate) fn invalidate_child_display_list(&mut self, frame: FrameId) {
        if frame != FrameId::ROOT
            && let Some(doc) = self.frames.get_mut(frame)
        {
            doc.display_list_valid = false;
        }
    }

    /// Scroll the enclosing inner containers and page for `node` using the
    /// requested `scrollIntoView` alignment. `frame` is the document that owns
    /// `node`; child frames also scroll parent containers around their frame
    /// owners up to the root document.
    pub(crate) fn scroll_into_view_node(
        &mut self,
        frame: FrameId,
        node: NodeId,
        block: Option<ScrollAlign>,
        inline: Option<ScrollAlign>,
    ) -> bool {
        let changes = scroll_into_view_in_tree(
            DocScrollState {
                frame: FrameId::ROOT,
                layout: &mut self.layout,
                inner_scroll: &mut self.inner_scroll,
                scroll: &mut self.scroll,
            },
            &mut self.frames,
            frame,
            node,
            ScrollIntoViewOptions { block, inline },
            None,
        );
        self.apply_scroll_into_view_changes(changes)
    }

    fn apply_child_scroll_changes(&mut self, changes: ScrollIntoViewChanges) -> (bool, bool) {
        let any = !changes.inner.is_empty() || !changes.pages.is_empty();
        if !any {
            return (false, false);
        }
        let root_page = changes.pages.contains(&FrameId::ROOT);
        let root_changed = root_page
            || changes
                .inner
                .iter()
                .any(|(frame, _)| *frame == FrameId::ROOT);
        if root_page {
            self.js_scrolled_during_load = true;
            self.update_history_scroll();
        }
        if root_changed {
            self.js_inner_scrolled_during_load = true;
            self.display_list_valid = false;
        }
        for (frame, node) in changes.inner {
            self.queue_inner_scroll_event(frame, node);
        }
        for frame in changes.pages {
            self.queue_page_scroll_event(frame);
        }
        (true, root_changed)
    }

    fn apply_scroll_into_view_changes(&mut self, changes: ScrollIntoViewChanges) -> bool {
        if changes.inner.is_empty() && changes.pages.is_empty() {
            return false;
        }
        let root_inner = changes
            .inner
            .iter()
            .any(|(frame, _)| *frame == FrameId::ROOT);
        let root_page = changes.pages.contains(&FrameId::ROOT);
        if root_page {
            self.js_scrolled_during_load = true;
            self.update_history_scroll();
        }
        if root_inner || root_page {
            self.js_inner_scrolled_during_load = true;
        }
        let mut root_nodes: Vec<NodeId> = Vec::new();
        let mut child_inner_frames: Vec<FrameId> = Vec::new();
        let mut child_frames: Vec<FrameId> = Vec::new();
        for &(frame, node) in &changes.inner {
            if frame == FrameId::ROOT {
                root_nodes.push(node);
            } else {
                if !child_inner_frames.contains(&frame) {
                    child_inner_frames.push(frame);
                }
                if !child_frames.contains(&frame) {
                    child_frames.push(frame);
                }
            }
        }
        for &frame in &changes.pages {
            if frame != FrameId::ROOT && !child_frames.contains(&frame) {
                child_frames.push(frame);
            }
        }
        if !child_inner_frames.is_empty() {
            let mut tree = std::mem::take(&mut self.frames);
            for &frame in &child_inner_frames {
                if let Some(doc) = tree.get_mut(frame) {
                    doc.display_list_valid = false;
                }
            }
            self.frames = tree;
        }
        if !root_nodes.is_empty() || !child_frames.is_empty() {
            if self.display_list_valid && self.dom.generation() == self.last_built_generation {
                self.rebuild_display_list_for_scroll_changes(&root_nodes, &child_frames, false);
            } else {
                self.display_list_valid = false;
            }
        }
        for (frame, node) in changes.inner {
            self.queue_inner_scroll_event(frame, node);
        }
        for frame in changes.pages {
            self.queue_page_scroll_event(frame);
        }
        self.sync_current_history_frames();
        true
    }

    /// Scroll a child frame's ancestors so the frame's content box is visible
    /// in each parent viewport.
    ///
    /// Returns the root inner containers and child frames whose scroll state
    /// changed so callers can apply partial display-list/tile invalidation
    /// instead of resetting the whole composition.
    pub(crate) fn scroll_frame_into_view(&mut self, frame: FrameId) -> FrameRevealChanges {
        let mut changes = FrameRevealChanges::default();
        if frame == FrameId::ROOT {
            return changes;
        }
        let mut chain = Vec::new();
        let mut current = Some(frame);
        let mut guard = 0usize;
        while let Some(id) = current {
            let Some(doc) = self.frames.get(id) else {
                return changes;
            };
            chain.push(id);
            current = doc.parent;
            guard += 1;
            if guard > MAX_FRAME_DEPTH + 4 {
                return changes;
            }
        }
        chain.reverse();
        let mut changed_inner: Vec<(FrameId, NodeId)> = Vec::new();
        let mut changed_pages: Vec<FrameId> = Vec::new();
        for id in chain {
            let Some(doc) = self.frames.get(id) else {
                continue;
            };
            let Some(owner) = doc.owner_node else {
                continue;
            };
            let parent = doc.parent.unwrap_or(FrameId::ROOT);
            if parent == FrameId::ROOT {
                let Some(rect) = self.layout.frame_content_rect(owner) else {
                    continue;
                };
                let (updates, visual) = self.layout.scroll_offsets_to_reveal(owner, rect);
                for (node, offset) in updates {
                    if offset.x == 0.0 && offset.y == 0.0 {
                        self.inner_scroll.remove(&node);
                    } else {
                        self.inner_scroll.insert(node, offset);
                    }
                    self.layout.set_inner_scroll_offset(node, offset);
                    changed_inner.push((FrameId::ROOT, node));
                    if !changes.root_inner_nodes.contains(&node) {
                        changes.root_inner_nodes.push(node);
                    }
                }
                let vp = self.layout.viewport();
                let max = self.max_scroll();
                let scroll = self.scroll;
                let next = frame_scroll_target(visual, vp, max, scroll);
                if next != scroll {
                    self.scroll = next;
                    self.update_history_scroll();
                    changed_pages.push(FrameId::ROOT);
                }
            } else {
                let mut inner_changed = false;
                let page_changed;
                if let Some(parent_doc) = self.frames.get_mut(parent) {
                    let Some(rect) = parent_doc.layout.frame_content_rect(owner) else {
                        continue;
                    };
                    let (updates, visual) = parent_doc.layout.scroll_offsets_to_reveal(owner, rect);
                    for (node, offset) in updates {
                        if offset.x == 0.0 && offset.y == 0.0 {
                            parent_doc.inner_scroll.remove(&node);
                        } else {
                            parent_doc.inner_scroll.insert(node, offset);
                        }
                        parent_doc.layout.set_inner_scroll_offset(node, offset);
                        changed_inner.push((parent, node));
                        inner_changed = true;
                    }
                    if inner_changed {
                        parent_doc.display_list_valid = false;
                    }
                    let vp = parent_doc.layout.viewport();
                    let max = parent_doc.max_scroll();
                    let scroll = parent_doc.scroll;
                    let next = frame_scroll_target(visual, vp, max, scroll);
                    page_changed = next != scroll;
                    if page_changed {
                        parent_doc.scroll = next;
                        changed_pages.push(parent);
                    }
                } else {
                    continue;
                }
                if (inner_changed || page_changed) && !changes.child_frames.contains(&parent) {
                    changes.child_frames.push(parent);
                }
            }
        }
        for (frame, node) in changed_inner {
            self.queue_inner_scroll_event(frame, node);
        }
        for frame in changed_pages {
            self.queue_page_scroll_event(frame);
        }
        self.sync_current_history_frames();
        changes
    }

    /// Load near-viewport lazy frames and trim long-offscreen child display
    /// lists. Returns the child frames whose display lists/composition changed
    /// (newly loaded or visible-but-invalid) so callers can apply partial
    /// viewport invalidation instead of resetting the whole composition.
    pub(crate) fn check_lazy_frames_and_trim(&mut self) -> Vec<FrameId> {
        let mut changed_frames: Vec<FrameId> = Vec::new();
        let has_deferred = self
            .frames
            .iter()
            .any(|doc| doc.load == FrameLoadState::LazyDeferred);
        if has_deferred && self.visible {
            let before: Vec<FrameId> = self
                .frames
                .iter()
                .filter(|doc| doc.load == FrameLoadState::Loaded)
                .map(|doc| doc.id)
                .collect();
            self.sync_frames_after_layout();
            let after: Vec<FrameId> = self
                .frames
                .iter()
                .filter(|doc| doc.load == FrameLoadState::Loaded)
                .map(|doc| doc.id)
                .collect();
            for id in &after {
                if !before.contains(id) && !changed_frames.contains(id) {
                    changed_frames.push(*id);
                }
            }
            if after.len() != before.len() && changed_frames.is_empty() {
                // A loaded frame was replaced in place; conservatively
                // invalidate every loaded child viewport.
                for id in after {
                    if !changed_frames.contains(&id) {
                        changed_frames.push(id);
                    }
                }
            }
        }
        let now = Instant::now();
        let order = self.frames.document_order();
        let root_list_valid = self.display_list_valid;
        let mut visible_map: FxHashMap<FrameId, bool> = FxHashMap::default();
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
                        && !changed_frames.contains(&id)
                    {
                        changed_frames.push(id);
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
                        doc.display_list = Arc::new(DisplayList::new());
                        doc.display_list_valid = false;
                        trimmed = true;
                    }
                }
            }
            let _ = trimmed;
        }
        changed_frames
    }
}

// ---------------------------------------------------------------------------
// Phase 3: bounded child JavaScript realms
// ---------------------------------------------------------------------------

struct ChildHostEffects {
    navs: Vec<NavRequest>,
    canvas_commits: Vec<(NodeId, u32, u32, Vec<u8>)>,
    /// The child script mutated the root document through a same-origin
    /// remote DOM proxy (root DOM generation was bumped by the mutation).
    root_dom_mutated: bool,
    /// The child script changed a root page or inner scroll offset.
    root_scrolled: bool,
    dirty_frames: Vec<FrameId>,
    /// Frames whose own scroll offsets changed (no DOM/layout mutation);
    /// eligible for partial display-list/tile invalidation.
    scrolled_frames: Vec<FrameId>,
    scrolled: bool,
}

fn child_tag_is(dom: &DomTree, node: NodeId, want: &str) -> bool {
    dom.tag_name(node)
        .is_some_and(|tag| tag.eq_ignore_ascii_case(want))
}

fn child_is_connected(dom: &DomTree, node: NodeId) -> bool {
    let mut current = node;
    for _ in 0..100_000 {
        if current == NodeId::ROOT {
            return true;
        }
        match dom.parent(current) {
            Some(parent) => current = parent,
            None => return false,
        }
    }
    false
}

fn child_script_kind(dom: &DomTree, node: NodeId) -> Option<bool> {
    let script_type = dom
        .get_attribute(node, "type")
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match script_type.as_str() {
        "module" => Some(true),
        ""
        | "text/javascript"
        | "application/javascript"
        | "text/ecmascript"
        | "application/ecmascript"
        | "application/x-javascript"
        | "text/js" => {
            if dom.has_attribute(node, "nomodule") {
                None
            } else {
                Some(false)
            }
        }
        _ => None,
    }
}

fn child_load_script_source(
    doc: &FrameDocument,
    net: &NetClient,
    blocked_count: &mut u32,
    token: &CancellationToken,
    node: NodeId,
    inline_index: usize,
) -> Result<(String, String), ()> {
    let src = doc
        .dom
        .get_attribute(node, "src")
        .map(str::trim)
        .filter(|src| !src.is_empty())
        .map(str::to_string);
    let nonce = doc.dom.get_attribute(node, "nonce").map(str::to_string);
    if let Some(src) = src {
        let abs = crate::load::resolve_url(&doc.base_url, &src).ok_or(())?;
        if let Some(csp) = &doc.csp
            && !csp.allows_script(&abs, &doc.url, nonce.as_deref())
        {
            tracing::warn!(url = %abs, frame = doc.id.raw(), "child frame script blocked by CSP");
            return Err(());
        }
        let request = FetchRequest::document(abs.clone())
            .with_resource_type(ResourceType::Script)
            .with_source_url(doc.url.clone())
            .with_cancellation(token.clone());
        match net.fetch_blocking(request) {
            Ok(response) if (200..300).contains(&response.status) => Ok((
                crate::util::decode_text_bytes(&response.body, response.charset.as_deref()),
                abs.to_string(),
            )),
            Ok(_) => Err(()),
            Err(NetError::Blocked { .. }) => {
                *blocked_count = blocked_count.saturating_add(1);
                Err(())
            }
            Err(_) => Err(()),
        }
    } else {
        let text = doc.dom.text_content(node);
        if let Some(csp) = &doc.csp
            && !csp.allows_inline_script_with(nonce.as_deref(), &text)
        {
            tracing::warn!(
                inline = inline_index,
                frame = doc.id.raw(),
                "child frame inline script blocked by CSP"
            );
            return Err(());
        }
        Ok((text, format!("{}#inline-{inline_index}", doc.url)))
    }
}

fn child_note_js_error(doc: &mut FrameDocument, error: JsError) {
    tracing::warn!(%error, frame = doc.id.raw(), "child frame JavaScript error");
    match error {
        JsError::Timeout => {
            doc.js_timeout_count = doc.js_timeout_count.saturating_add(1);
            if doc.js_timeout_count >= 3 {
                doc.js_disabled_for_load = true;
                doc.js = None;
                doc.pending_dynamic_scripts.clear();
            }
        }
        JsError::OutOfMemory => {
            doc.js_disabled_for_load = true;
            doc.js = None;
            doc.pending_dynamic_scripts.clear();
        }
        _ => {}
    }
}

#[derive(Default)]
struct ChildJsState {
    navs: Vec<NavRequest>,
    root_dom_mutated: bool,
    root_scrolled: bool,
    dirty_frames: Vec<FrameId>,
    scrolled_frames: Vec<FrameId>,
    dom_mutated: bool,
    scrolled: bool,
}

impl crate::page::PageEngine {
    fn with_child_host<R>(
        &mut self,
        doc: &mut FrameDocument,
        tree: &mut FrameTree,
        f: impl FnOnce(&mut dyn JsEngine, &mut JsHost<'_>) -> R,
    ) -> Option<(R, ChildHostEffects)> {
        let layout_valid = doc.dom.generation() == doc.generation;
        let frame_id = doc.id;
        let FrameDocument {
            id,
            parent,
            owner_node,
            name,
            url,
            base_url,
            origin,
            title,
            csp,
            dom,
            styles,
            layout,
            inner_scroll,
            display_list_valid,
            import_map,
            adopted_stylesheets,
            selection,
            history_state,
            focused,
            scroll,
            children,
            child_order,
            js,
            viewport,
            security,
            sandbox,
            current_script,
            pending_dynamic_scripts,
            pending_dynamic_images,
            image_states,
            ..
        } = doc;
        let js = js.as_mut()?;
        let key = match origin {
            FrameOrigin::Tuple(tuple) => tuple.clone(),
            FrameOrigin::Opaque => crate::js_host::local_storage_key(url),
        };
        let mut denied_storage = FxHashMap::default();
        let storage_map: &mut FxHashMap<String, String> = if *origin == FrameOrigin::Opaque {
            &mut denied_storage
        } else {
            self.local_storage.entry(key).or_default()
        };
        let local_origin = origin.clone();
        let local_url = url.to_string();
        let local_name = name.clone();
        let local_title = title.clone();
        let local_parent_frame = parent.unwrap_or(FrameId::ROOT);
        let local_owner_node = *owner_node;
        let local_parent = Some(local_parent_frame);
        let local_owner = local_owner_node;
        let local_children = &mut *children;
        let local_child_order = &mut *child_order;
        let root_focused = self.focused;
        let scale_factor = self.scale_factor;
        let prefers_dark = self.cfg.prefers_dark;
        let cancellation = self.cancellation.clone();
        let net = self.net.clone();
        let viewport_value = *viewport;
        let base_url_text = base_url.to_string();
        let history_state_value = history_state.clone();
        let current_script_value = *current_script;
        let mut host = JsHost {
            dom,
            net,
            current_url: url.clone(),
            nav_requests: Vec::new(),
            title: None,
            active: *focused,
            local_storage: storage_map,
            import_map,
            layout,
            styles,
            image_states,
            media: None,
            dynamic_media: Vec::new(),
            stream: None,
            csp: csp.clone(),
            cancellation,
            viewport: viewport_value,
            scale_factor,
            zoom: 1.0,
            prefers_dark,
            scroll: *scroll,
            inner_scroll,
            pending_inner_scroll: FxHashMap::default(),
            layout_valid,
            scroll_requests: Vec::new(),
            dynamic_scripts: Vec::new(),
            dynamic_images: Vec::new(),
            dynamic_stylesheets: Vec::new(),
            canvas_commits: Vec::new(),
            history_length: 1,
            history_state: history_state_value,
            adopted_stylesheets,
            base_url: base_url_text,
            current_script: current_script_value,
            selection,
            frame_id: *id,
            opaque_origin: *origin == FrameOrigin::Opaque,
            security: *security,
            world: Some(HostWorld {
                root: Some(RootDocRefs {
                    dom: &mut self.dom,
                    layout: &mut self.layout,
                    styles: &self.styles,
                    inner_scroll: &mut self.inner_scroll,
                    url: &self.url,
                    base_url: &self.base_url,
                    title: &mut self.title,
                    focused: root_focused,
                    scroll: self.scroll,
                    security: self.security,
                    csp: self.csp.as_ref(),
                }),
                frames: tree,
                local_frame: *id,
                local_parent,
                local_owner,
                local_origin,
                local_url,
                local_name,
                local_title,
                local_sandbox: *sandbox,
                local_children: Some(local_children),
                local_child_order: Some(local_child_order),
                messages: Vec::new(),
                remote_navs: Vec::new(),
                focus_requests: Vec::new(),
                dirty_root: false,
                dirty_frames: Vec::new(),
                inner_scroll_events: Vec::new(),
                scroll_into_view_requests: Vec::new(),
            }),
        };
        let result = f(js.as_mut(), &mut host);
        let world = host.world.take();
        let world_side = world.map(|mut world| {
            let messages = std::mem::take(&mut world.messages);
            let remote_navs = std::mem::take(&mut world.remote_navs);
            let focus_requests = std::mem::take(&mut world.focus_requests);
            let dirty_root = world.dirty_root;
            let dirty_frames = std::mem::take(&mut world.dirty_frames);
            let inner_scroll_events = std::mem::take(&mut world.inner_scroll_events);
            let scroll_into_view_requests = std::mem::take(&mut world.scroll_into_view_requests);
            (
                messages,
                remote_navs,
                focus_requests,
                dirty_root,
                dirty_frames,
                inner_scroll_events,
                scroll_into_view_requests,
            )
        });
        let navs = std::mem::take(&mut host.nav_requests);
        let scroll_requests = std::mem::take(&mut host.scroll_requests);
        let dynamic_scripts = std::mem::take(&mut host.dynamic_scripts);
        let dynamic_images = std::mem::take(&mut host.dynamic_images);
        let _dynamic_stylesheets = std::mem::take(&mut host.dynamic_stylesheets);
        let canvas_commits = std::mem::take(&mut host.canvas_commits);
        let title_update = host.title.take();
        let active = host.active;
        drop(host);
        if let Some(new_title) = title_update {
            *title = new_title;
        }
        if active != *focused {
            *focused = active;
        }
        pending_dynamic_scripts.extend(dynamic_scripts);
        pending_dynamic_images.extend(dynamic_images);
        // Apply child window and element inner scroll requests against the
        // current layout.
        let mut scrolled = false;
        let mut root_scrolled = false;
        let mut scrolled_frames: Vec<FrameId> = Vec::new();
        let mut changed_inner: Vec<NodeId> = Vec::new();
        if !scroll_requests.is_empty() {
            let vp = layout.viewport();
            let content = layout.content_size();
            let max_x = (content.width - vp.width).max(0.0);
            let max_y = (content.height - vp.height).max(0.0);
            let mut page_changed = false;
            for request in scroll_requests {
                match request {
                    ScrollRequest::To { x, y } => {
                        let old = *scroll;
                        let x = if x.is_finite() { x } else { scroll.x };
                        let y = if y.is_finite() { y } else { scroll.y };
                        *scroll = Point::new(x.clamp(0.0, max_x), y.clamp(0.0, max_y));
                        if *scroll != old {
                            scrolled = true;
                            page_changed = true;
                        }
                    }
                    ScrollRequest::By { dx, dy } => {
                        let old = *scroll;
                        let x = scroll.x + if dx.is_finite() { dx } else { 0.0 };
                        let y = scroll.y + if dy.is_finite() { dy } else { 0.0 };
                        *scroll = Point::new(x.clamp(0.0, max_x), y.clamp(0.0, max_y));
                        if *scroll != old {
                            scrolled = true;
                            page_changed = true;
                        }
                    }
                    ScrollRequest::ElementTo { node, x, y } => {
                        let Some(max) = layout.max_inner_scroll(node) else {
                            inner_scroll.remove(&node);
                            continue;
                        };
                        let old_layout = layout.inner_scroll(node);
                        let old = inner_scroll.get(&node).copied().unwrap_or(Point::ZERO);
                        let x = if x.is_finite() { x } else { old.x };
                        let y = if y.is_finite() { y } else { old.y };
                        let next = Point::new(x.clamp(0.0, max.x), y.clamp(0.0, max.y));
                        if next.x == 0.0 && next.y == 0.0 {
                            inner_scroll.remove(&node);
                        } else {
                            inner_scroll.insert(node, next);
                        }
                        if next != old_layout {
                            layout.set_inner_scroll_offset(node, next);
                            *display_list_valid = false;
                            changed_inner.push(node);
                            scrolled = true;
                            if !scrolled_frames.contains(&frame_id) {
                                scrolled_frames.push(frame_id);
                            }
                        }
                    }
                    ScrollRequest::IntoView {
                        node,
                        block,
                        inline,
                    } => {
                        let mut local_doc = LocalScrollDoc {
                            frame: frame_id,
                            parent: local_parent_frame,
                            owner: local_owner_node,
                            layout: &mut *layout,
                            inner_scroll: &mut *inner_scroll,
                            scroll: &mut *scroll,
                            display_list_valid: &mut *display_list_valid,
                        };
                        let changes = scroll_into_view_in_tree(
                            DocScrollState {
                                frame: FrameId::ROOT,
                                layout: &mut self.layout,
                                inner_scroll: &mut self.inner_scroll,
                                scroll: &mut self.scroll,
                            },
                            tree,
                            frame_id,
                            node,
                            ScrollIntoViewOptions { block, inline },
                            Some(&mut local_doc),
                        );
                        let (changed, root_changed) = self.apply_child_scroll_changes(changes);
                        if changed {
                            scrolled = true;
                            if !root_changed && !scrolled_frames.contains(&frame_id) {
                                scrolled_frames.push(frame_id);
                            }
                        }
                        if root_changed {
                            root_scrolled = true;
                        }
                    }
                }
            }
            if page_changed {
                *display_list_valid = false;
                self.queue_page_scroll_event(frame_id);
                if !scrolled_frames.contains(&frame_id) {
                    scrolled_frames.push(frame_id);
                }
            }
        }
        for node in changed_inner {
            self.queue_inner_scroll_event(frame_id, node);
        }
        let mut effects = ChildHostEffects {
            navs,
            canvas_commits,
            root_dom_mutated: false,
            root_scrolled,
            dirty_frames: Vec::new(),
            scrolled_frames,
            scrolled,
        };
        if let Some((
            messages,
            remote_navs,
            focus_requests,
            dirty_root,
            dirty_frames,
            inner_scroll_events,
            scroll_into_view_requests,
        )) = world_side
        {
            self.pending_frame_messages.extend(messages);
            self.pending_frame_navs.extend(remote_navs);
            self.pending_frame_focus.extend(focus_requests);
            effects.root_dom_mutated = effects.root_dom_mutated || dirty_root;
            effects.dirty_frames = dirty_frames;
            for (frame, node) in inner_scroll_events {
                if frame == FrameId::ROOT {
                    effects.root_scrolled = true;
                } else {
                    if frame == frame_id {
                        *display_list_valid = false;
                    } else if let Some(doc) = tree.get_mut(frame) {
                        doc.display_list_valid = false;
                    }
                    if !effects.scrolled_frames.contains(&frame) {
                        effects.scrolled_frames.push(frame);
                    }
                    effects.scrolled = true;
                }
                self.queue_inner_scroll_event(frame, node);
            }
            for (frame, node, block, inline) in scroll_into_view_requests {
                let mut local_doc = LocalScrollDoc {
                    frame: frame_id,
                    parent: local_parent_frame,
                    owner: local_owner_node,
                    layout: &mut *layout,
                    inner_scroll: &mut *inner_scroll,
                    scroll: &mut *scroll,
                    display_list_valid: &mut *display_list_valid,
                };
                let changes = scroll_into_view_in_tree(
                    DocScrollState {
                        frame: FrameId::ROOT,
                        layout: &mut self.layout,
                        inner_scroll: &mut self.inner_scroll,
                        scroll: &mut self.scroll,
                    },
                    tree,
                    frame,
                    node,
                    ScrollIntoViewOptions { block, inline },
                    Some(&mut local_doc),
                );
                let (changed, root_changed) = self.apply_child_scroll_changes(changes);
                if changed {
                    effects.scrolled = true;
                    if !root_changed && !effects.scrolled_frames.contains(&frame) {
                        effects.scrolled_frames.push(frame);
                    }
                }
                if root_changed {
                    effects.root_scrolled = true;
                }
            }
        }
        Some((result, effects))
    }

    fn apply_child_effects(
        &mut self,
        doc: &mut FrameDocument,
        effects: ChildHostEffects,
        state: &mut ChildJsState,
    ) {
        state.navs.extend(effects.navs);
        if effects.root_dom_mutated {
            state.root_dom_mutated = true;
        }
        if effects.root_scrolled {
            state.root_scrolled = true;
        }
        if effects.scrolled {
            state.scrolled = true;
        }
        for frame in effects.dirty_frames {
            if !state.dirty_frames.contains(&frame) {
                state.dirty_frames.push(frame);
            }
        }
        for frame in effects.scrolled_frames {
            if !state.scrolled_frames.contains(&frame) {
                state.scrolled_frames.push(frame);
            }
        }
        if !effects.canvas_commits.is_empty() {
            for (node, width, height, pixels) in effects.canvas_commits {
                if doc.dom.node(node).is_none() || !child_tag_is(&doc.dom, node, "canvas") {
                    continue;
                }
                if width == 0 || height == 0 {
                    if let Some((id, _)) = doc.images.remove(&node) {
                        self.rasterizer.image_cache_mut().remove(id);
                    }
                    continue;
                }
                let Some(expected) = (width as usize)
                    .checked_mul(height as usize)
                    .and_then(|count| count.checked_mul(4))
                else {
                    continue;
                };
                if pixels.len() != expected
                    || width > browser_gfx::MAX_IMAGE_DIMENSION
                    || height > browser_gfx::MAX_IMAGE_DIMENSION
                    || expected > browser_gfx::MAX_IMAGE_BYTES
                {
                    continue;
                }
                let id = if let Some((id, _)) = doc.images.get(&node).copied() {
                    id
                } else {
                    let id = ImageId(self.next_image_id.max(1));
                    self.next_image_id = id.0.wrapping_add(1).max(1);
                    id
                };
                self.rasterizer.insert_image(
                    id,
                    browser_gfx::ImageData {
                        width,
                        height,
                        pixels,
                    },
                );
                doc.images
                    .insert(node, (id, Size::new(width as f32, height as f32)));
                doc.dom.bump_generation();
                doc.display_list_valid = false;
            }
        }
    }

    fn child_run_microtasks(
        &mut self,
        doc: &mut FrameDocument,
        tree: &mut FrameTree,
        state: &mut ChildJsState,
    ) {
        if doc.js.is_none() || doc.js_disabled_for_load {
            return;
        }
        let outcome = self.with_child_host(doc, tree, |js, host| js.run_microtasks(host));
        if let Some((result, effects)) = outcome {
            self.apply_child_effects(doc, effects, state);
            if let Err(error) = result {
                child_note_js_error(doc, error);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn child_eval_script(
        &mut self,
        doc: &mut FrameDocument,
        tree: &mut FrameTree,
        source: &str,
        filename: &str,
        is_module: bool,
        script_node: Option<NodeId>,
        state: &mut ChildJsState,
    ) {
        if doc.js.is_none() || doc.js_disabled_for_load {
            return;
        }
        doc.current_script = if is_module { None } else { script_node };
        let outcome = self.with_child_host(doc, tree, |js, host| {
            if is_module {
                js.eval_module(source, filename, host)
            } else {
                js.eval_script(source, filename, host)
            }
        });
        doc.current_script = None;
        if let Some((result, effects)) = outcome {
            self.apply_child_effects(doc, effects, state);
            if let Err(error) = result {
                child_note_js_error(doc, error);
            }
        }
    }

    fn child_dispatch_script_event(
        &mut self,
        doc: &mut FrameDocument,
        tree: &mut FrameTree,
        node: NodeId,
        event_type: &str,
        state: &mut ChildJsState,
    ) {
        if doc.js.is_none() || doc.js_disabled_for_load {
            return;
        }
        let mut event = browser_js::DomEvent::new(event_type);
        event.bubbles = false;
        event.cancelable = false;
        event.target = node;
        let outcome =
            self.with_child_host(doc, tree, |js, host| js.dispatch_event(node, &event, host));
        if let Some((result, effects)) = outcome {
            self.apply_child_effects(doc, effects, state);
            if let Err(error) = result {
                child_note_js_error(doc, error);
            }
        }
    }

    fn child_drain_dynamic_scripts(
        &mut self,
        doc: &mut FrameDocument,
        tree: &mut FrameTree,
        token: &CancellationToken,
        state: &mut ChildJsState,
    ) {
        let mut budget = 256u32;
        loop {
            if doc.pending_dynamic_scripts.is_empty() {
                break;
            }
            let queued = std::mem::take(&mut doc.pending_dynamic_scripts);
            for node in queued {
                if doc.js.is_none() || doc.js_disabled_for_load {
                    doc.pending_dynamic_scripts.clear();
                    return;
                }
                if token.is_cancelled() {
                    doc.pending_dynamic_scripts.clear();
                    return;
                }
                if budget == 0 {
                    doc.pending_dynamic_scripts.clear();
                    break;
                }
                if !doc.handled_scripts.insert(node) {
                    continue;
                }
                budget -= 1;
                if doc.dom.node(node).is_none()
                    || !child_tag_is(&doc.dom, node, "script")
                    || !child_is_connected(&doc.dom, node)
                {
                    continue;
                }
                let Some(is_module) = child_script_kind(&doc.dom, node) else {
                    continue;
                };
                let source = child_load_script_source(
                    doc,
                    &self.net,
                    &mut self.blocked_count,
                    token,
                    node,
                    node.0 as usize,
                );
                match source {
                    Ok((source, filename)) => {
                        self.child_eval_script(
                            doc,
                            tree,
                            &source,
                            &filename,
                            is_module,
                            Some(node),
                            state,
                        );
                        self.child_dispatch_script_event(doc, tree, node, "load", state);
                    }
                    Err(()) => {
                        self.child_dispatch_script_event(doc, tree, node, "error", state);
                    }
                }
            }
        }
    }

    fn child_drain_script_work(
        &mut self,
        doc: &mut FrameDocument,
        tree: &mut FrameTree,
        token: &CancellationToken,
        state: &mut ChildJsState,
    ) {
        self.child_drain_dynamic_scripts(doc, tree, token, state);
        if doc.js.is_some() && !doc.js_disabled_for_load {
            self.child_run_microtasks(doc, tree, state);
            self.child_drain_dynamic_scripts(doc, tree, token, state);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn child_execute_initial_script(
        &mut self,
        doc: &mut FrameDocument,
        tree: &mut FrameTree,
        node: NodeId,
        token: &CancellationToken,
        inline_index: usize,
        is_module: bool,
        state: &mut ChildJsState,
    ) {
        if doc.js.is_none() || doc.js_disabled_for_load || token.is_cancelled() {
            return;
        }
        let Ok((source, filename)) = child_load_script_source(
            doc,
            &self.net,
            &mut self.blocked_count,
            token,
            node,
            inline_index,
        ) else {
            return;
        };
        let has_src = doc
            .dom
            .get_attribute(node, "src")
            .is_some_and(|src| !src.trim().is_empty());
        if !has_src && source.trim().is_empty() {
            return;
        }
        self.child_eval_script(doc, tree, &source, &filename, is_module, Some(node), state);
    }

    fn with_child_image_loader<R>(
        &mut self,
        doc: &mut FrameDocument,
        token: Option<&CancellationToken>,
        f: impl FnOnce(&mut DocumentImageLoader<'_>) -> R,
    ) -> R {
        let mut loader = DocumentImageLoader {
            dom: &doc.dom,
            styles: &doc.styles,
            sheets: doc.sheets.as_deref(),
            media: media_context_for(doc.viewport, self.cfg.prefers_dark),
            base_url: &doc.base_url,
            csp: doc.csp.as_ref(),
            doc_url: &doc.url,
            token,
            net: &self.net,
            rasterizer: &mut self.rasterizer,
            next_image_id: &mut self.next_image_id,
            blocked_count: &mut self.blocked_count,
            images: &mut doc.images,
            url_images: &mut doc.url_images,
            image_states: &mut doc.image_states,
            failed_background_urls: &mut doc.failed_background_urls,
            device_pixel_ratio: self.cfg.scale_factor,
        };
        f(&mut loader)
    }

    fn child_refresh_images(&mut self, doc: &mut FrameDocument, token: Option<&CancellationToken>) {
        self.with_child_image_loader(doc, token, |loader| {
            let _ = loader.load_images();
            loader.load_backgrounds();
        });
    }

    /// Drains queued child-frame `<img>` work (including detached
    /// `new Image()` preloaders) even after the child runtime was paused.
    /// Load events are dispatched only while child JS is active.
    fn child_load_dynamic_images(
        &mut self,
        doc: &mut FrameDocument,
        tree: &mut FrameTree,
        token: Option<&CancellationToken>,
        state: &mut ChildJsState,
    ) {
        let mut budget = 200u32;
        let mut dispatched: Vec<(NodeId, bool)> = Vec::new();
        let mut mutated = false;
        loop {
            if doc.pending_dynamic_images.is_empty() || budget == 0 {
                break;
            }
            let queued = std::mem::take(&mut doc.pending_dynamic_images);
            for node in queued {
                if budget == 0 {
                    break;
                }
                if doc.dom.node(node).is_none() {
                    continue;
                }
                if child_tag_is(&doc.dom, node, "img") {
                    budget -= 1;
                    let connected = child_is_connected(&doc.dom, node);
                    let outcome = self.with_child_image_loader(doc, token, |loader| {
                        loader.load_image_element(node)
                    });
                    match outcome {
                        ImageLoadOutcome::Loaded | ImageLoadOutcome::Failed => {
                            if connected {
                                doc.dom.bump_generation();
                                doc.display_list_valid = false;
                                mutated = true;
                            }
                            dispatched.push((node, outcome == ImageLoadOutcome::Loaded));
                        }
                        ImageLoadOutcome::NoSource => {
                            self.with_child_image_loader(doc, token, |loader| {
                                loader.clear_image_element(node);
                            });
                            if connected {
                                doc.dom.bump_generation();
                                doc.display_list_valid = false;
                                mutated = true;
                            }
                        }
                        ImageLoadOutcome::AlreadyAttempted => {}
                    }
                    continue;
                }
                if !child_is_connected(&doc.dom, node) {
                    continue;
                }
                budget -= 1;
                if child_tag_is(&doc.dom, node, "canvas") {
                    let changed = self.with_child_image_loader(doc, token, |loader| {
                        loader.ensure_canvas_image(node, false)
                    });
                    if changed {
                        doc.dom.bump_generation();
                        doc.display_list_valid = false;
                        mutated = true;
                    }
                    continue;
                }
                if child_tag_is(&doc.dom, node, "svg") {
                    let has_ancestor = self.with_child_image_loader(doc, token, |loader| {
                        loader.has_svg_ancestor(node)
                    });
                    if has_ancestor {
                        continue;
                    }
                    if !doc.images.contains_key(&node) {
                        let loaded = self.with_child_image_loader(doc, token, |loader| {
                            loader.load_inline_svg_element(node).is_some()
                        });
                        if loaded {
                            doc.dom.bump_generation();
                            doc.display_list_valid = false;
                            mutated = true;
                        }
                    }
                    continue;
                }
            }
            if !dispatched.is_empty() {
                let events = std::mem::take(&mut dispatched);
                for (node, loaded) in events {
                    if doc.js.is_none() || doc.js_disabled_for_load {
                        break;
                    }
                    let mut event =
                        browser_js::DomEvent::new(if loaded { "load" } else { "error" });
                    event.bubbles = false;
                    event.cancelable = false;
                    event.target = node;
                    let outcome = self.with_child_host(doc, tree, |js, host| {
                        js.dispatch_event(node, &event, host)
                    });
                    if let Some((result, effects)) = outcome {
                        self.apply_child_effects(doc, effects, state);
                        if let Err(error) = result {
                            child_note_js_error(doc, error);
                        }
                    }
                }
            }
        }
        if mutated {
            state.dom_mutated = true;
        }
    }

    fn child_relayout_after_js(&mut self, doc: &mut FrameDocument) {
        crate::forms::ensure_form_states(&mut doc.dom);
        relayout_frame_document(doc, self.rasterizer.text_engine_mut(), &self.cfg);
        doc.display_list_valid = false;
    }

    fn run_child_document_js(
        &mut self,
        doc: &mut FrameDocument,
        tree: &mut FrameTree,
        state: &mut ChildJsState,
    ) {
        let token = self.cancellation.clone().unwrap_or_default();
        // Mark all initial script elements as handled and collect deferred ones.
        let script_nodes: Vec<NodeId> = doc
            .dom
            .descendants(NodeId::ROOT)
            .into_iter()
            .filter(|node| child_tag_is(&doc.dom, *node, "script"))
            .collect();
        for node in &script_nodes {
            doc.handled_scripts.insert(*node);
        }
        let mut deferred: Vec<(NodeId, bool, usize)> = Vec::new();
        for (index, node) in script_nodes.into_iter().enumerate() {
            if doc.js.is_none() || doc.js_disabled_for_load || token.is_cancelled() {
                break;
            }
            let Some(is_module) = child_script_kind(&doc.dom, node) else {
                continue;
            };
            let is_deferred = is_module || doc.dom.has_attribute(node, "defer");
            if is_deferred {
                deferred.push((node, is_module, index));
                continue;
            }
            self.child_execute_initial_script(doc, tree, node, &token, index, is_module, state);
        }
        self.child_drain_script_work(doc, tree, &token, state);
        self.child_load_dynamic_images(doc, tree, Some(&token), state);
        if doc.dom.generation() != doc.generation {
            state.dom_mutated = true;
            self.child_relayout_after_js(doc);
            self.child_refresh_images(doc, Some(&token));
        }
        // Document lifecycle: readyState -> interactive -> complete.
        if doc.js.is_some() && doc.js_enabled && !doc.js_disabled_for_load {
            let ready = self.with_child_host(doc, tree, |js, host| {
                js.dispatch_lifecycle(LifecyclePhase::InteractiveReady, host)
            });
            if let Some((result, effects)) = ready {
                self.apply_child_effects(doc, effects, state);
                if let Err(error) = result {
                    child_note_js_error(doc, error);
                }
            }
            if !deferred.is_empty() {
                for (node, is_module, index) in deferred {
                    if doc.js.is_none() || doc.js_disabled_for_load || token.is_cancelled() {
                        break;
                    }
                    self.child_execute_initial_script(
                        doc, tree, node, &token, index, is_module, state,
                    );
                }
                self.child_drain_script_work(doc, tree, &token, state);
                self.child_load_dynamic_images(doc, tree, Some(&token), state);
                if doc.dom.generation() != doc.generation {
                    state.dom_mutated = true;
                    self.child_relayout_after_js(doc);
                    self.child_refresh_images(doc, Some(&token));
                }
            }
            let interactive = self.with_child_host(doc, tree, |js, host| {
                js.dispatch_lifecycle(LifecyclePhase::Interactive, host)
            });
            if let Some((result, effects)) = interactive {
                self.apply_child_effects(doc, effects, state);
                if let Err(error) = result {
                    child_note_js_error(doc, error);
                }
            }
            self.child_drain_script_work(doc, tree, &token, state);
            self.child_load_dynamic_images(doc, tree, Some(&token), state);
            if doc.js.is_some() && !doc.js_disabled_for_load {
                self.child_run_microtasks(doc, tree, state);
            }
            if doc.dom.generation() != doc.generation {
                state.dom_mutated = true;
                self.child_relayout_after_js(doc);
                self.child_refresh_images(doc, Some(&token));
            }
            if doc.js.is_some() && !doc.js_disabled_for_load {
                let complete = self.with_child_host(doc, tree, |js, host| {
                    js.dispatch_lifecycle(LifecyclePhase::Complete, host)
                });
                if let Some((result, effects)) = complete {
                    self.apply_child_effects(doc, effects, state);
                    if let Err(error) = result {
                        child_note_js_error(doc, error);
                    }
                }
                self.child_drain_script_work(doc, tree, &token, state);
                self.child_load_dynamic_images(doc, tree, Some(&token), state);
                if doc.js.is_some() && !doc.js_disabled_for_load {
                    self.child_run_microtasks(doc, tree, state);
                }
            }
        }
        // Observer callbacks (bounded).
        for _ in 0..3 {
            if doc.js.is_none() || doc.js_disabled_for_load {
                break;
            }
            let before = doc.dom.generation();
            let outcome = self.with_child_host(doc, tree, |js, host| js.run_observers(host));
            if let Some((result, effects)) = outcome {
                self.apply_child_effects(doc, effects, state);
                if let Err(error) = result {
                    child_note_js_error(doc, error);
                }
            }
            if doc.dom.generation() == before {
                break;
            }
            state.dom_mutated = true;
            self.child_relayout_after_js(doc);
        }
        self.child_load_dynamic_images(doc, tree, Some(&token), state);
        if doc.dom.generation() != doc.generation {
            state.dom_mutated = true;
            self.child_relayout_after_js(doc);
            self.child_refresh_images(doc, Some(&token));
        }
        if doc.dom.generation() != doc.generation {
            state.dom_mutated = true;
            self.child_relayout_after_js(doc);
        }
    }

    pub(crate) fn init_pending_child_js(&mut self) {
        if self.child_js_init_guard || self.child_js_init_depth >= 4 {
            return;
        }
        self.child_js_init_guard = true;
        let mut tree = std::mem::take(&mut self.frames);
        let ids = tree.document_order();
        let max_realms = effective_child_js_frames(&self.cfg);
        let child_heap = if self.cfg.frame_js_max_heap_bytes == 0 {
            0
        } else {
            self.cfg
                .frame_js_max_heap_bytes
                .clamp(4 * 1024 * 1024, 8 * 1024 * 1024)
        };
        let mut pending_navs: Vec<(FrameId, Url, Vec<NavRequest>)> = Vec::new();
        let mut dirty_frames: Vec<FrameId> = Vec::new();
        let mut any_child_mutated = false;
        for id in ids {
            let ready = tree.get(id).is_some_and(|doc| {
                doc.load == FrameLoadState::Loaded
                    && doc.js_enabled
                    && !doc.js_initialized
                    && !doc.js_disabled_for_load
                    && doc.js.is_none()
            });
            if !ready {
                continue;
            }
            let active_realms = tree.iter().filter(|doc| doc.js.is_some()).count();
            if active_realms >= max_realms {
                if let Some(doc) = tree.get_mut(id) {
                    doc.js_initialized = true;
                    doc.js_enabled = false;
                }
                continue;
            }
            let Some(mut doc) = tree.frames.remove(&id) else {
                continue;
            };
            doc.js_initialized = true;
            let limits = JsLimits {
                max_heap_bytes: child_heap,
                max_execution_ms: self.cfg.config.javascript.max_execution_ms,
                max_call_stack_depth: 256,
                user_agent: self.cfg.user_agent.clone(),
            };
            match browser_js::create_engine(limits) {
                Ok(engine) => {
                    doc.js = Some(engine);
                    doc.timer_origin = Some(unix_now_ms());
                }
                Err(error) => {
                    tracing::warn!(%error, "failed to create child JavaScript realm; static frame");
                    doc.js_disabled_for_load = true;
                    doc.js_enabled = false;
                    tree.frames.insert(id, doc);
                    continue;
                }
            }
            let mut state = ChildJsState::default();
            let source_url = doc.url.clone();
            self.run_child_document_js(&mut doc, &mut tree, &mut state);
            if state.root_dom_mutated || state.root_scrolled {
                any_child_mutated = true;
            }
            if state.scrolled {
                any_child_mutated = true;
            }
            for frame in state.dirty_frames {
                if !dirty_frames.contains(&frame) {
                    dirty_frames.push(frame);
                }
            }
            if state.dom_mutated || state.scrolled {
                any_child_mutated = true;
            }
            if doc.dom.generation() != doc.generation {
                any_child_mutated = true;
                self.child_relayout_after_js(&mut doc);
            }
            if !state.navs.is_empty() {
                pending_navs.push((id, source_url, state.navs));
            }
            tree.frames.insert(id, doc);
        }
        self.frames = tree;
        self.child_js_init_guard = false;
        // Adjust the root JS heap reservation when any child realm is active.
        self.update_root_js_budget();
        for frame in dirty_frames {
            if frame != FrameId::ROOT && self.frames.get(frame).is_some() {
                self.relayout_child_frame(frame);
                any_child_mutated = true;
            }
        }
        if any_child_mutated {
            // Signal a root recomposition pass; the caller's generation check
            // (or the next tick/partial path) applies the full fallback.
            self.dom.bump_generation();
        }
        self.process_pending_frame_focus();
        if !pending_navs.is_empty() {
            self.child_js_init_depth = self.child_js_init_depth.saturating_add(1);
            let mut produced = self.process_child_js_navs(pending_navs);
            self.child_js_init_depth = self.child_js_init_depth.saturating_sub(1);
            self.pending_events.append(&mut produced);
        }
    }

    pub(crate) fn update_root_js_budget(&mut self) {
        let active_child_realms = self.frames.iter().filter(|doc| doc.js.is_some()).count();
        let root_total = crate::config::mib(self.cfg.config.javascript.max_heap_mb);
        let pool = effective_child_js_pool(&self.cfg);
        let limit = if root_total == 0 {
            0
        } else if active_child_realms > 0 && root_total > pool {
            root_total - pool
        } else {
            root_total
        };
        if let Some(js) = self.js.as_mut() {
            js.set_max_heap_bytes(limit);
        }
    }

    pub(crate) fn process_child_js_navs(
        &mut self,
        requests: Vec<(FrameId, Url, Vec<NavRequest>)>,
    ) -> Vec<EngineToUi> {
        let mut events = Vec::new();
        for (frame_id, source_url, navs) in requests {
            for request in navs {
                match request {
                    NavRequest::Navigate(url) | NavRequest::Replace(url) => {
                        if frame_id == FrameId::ROOT {
                            let mut produced = self.navigate_internal(
                                url,
                                Some(source_url.clone()),
                                false,
                                None,
                                LoadMode::Normal,
                            );
                            events.append(&mut produced);
                        } else if self.frames.get(frame_id).is_some() {
                            let mut produced = self.navigate_child_frame_events(
                                frame_id,
                                url,
                                None,
                                source_url.clone(),
                                None,
                            );
                            events.append(&mut produced);
                        }
                    }
                    NavRequest::Reload => {
                        if frame_id != FrameId::ROOT
                            && let Some(doc) = self.frames.get(frame_id)
                        {
                            let url = doc.url.clone();
                            let mut produced = self.navigate_child_frame_events(
                                frame_id,
                                url,
                                None,
                                source_url.clone(),
                                None,
                            );
                            events.append(&mut produced);
                        }
                    }
                    NavRequest::PushState(url, state) | NavRequest::ReplaceState(url, state) => {
                        if let Some(doc) = self.frames.get_mut(frame_id) {
                            let allowed = match &doc.origin {
                                FrameOrigin::Tuple(tuple) => {
                                    origin_of(&url).is_some_and(|origin| origin == *tuple)
                                }
                                FrameOrigin::Opaque => false,
                            };
                            if allowed {
                                doc.url = url.clone();
                                if !doc.has_base_element {
                                    doc.base_url = url;
                                }
                                doc.history_state = state;
                            }
                        }
                    }
                    NavRequest::Back | NavRequest::Forward => {}
                    NavRequest::OpenTab(url) => {
                        events.push(EngineToUi::OpenNewTab {
                            url,
                            background: false,
                        });
                    }
                    NavRequest::FormSubmit { form, submitter } => {
                        if frame_id != FrameId::ROOT {
                            let mut produced = self.form_submit_in_frame(
                                frame_id,
                                form,
                                submitter,
                                self.user_activated,
                            );
                            events.append(&mut produced);
                        }
                    }
                }
            }
        }
        self.sync_current_history_frames();
        events
    }

    pub(crate) fn process_pending_frame_focus(&mut self) {
        if self.pending_frame_focus.is_empty() {
            return;
        }
        let requests = std::mem::take(&mut self.pending_frame_focus);
        let mut changed = false;
        let mut root_changed = false;
        let mut child_frames: Vec<FrameId> = Vec::new();
        for (frame, node) in requests {
            if frame != FrameId::ROOT && self.frames.get(frame).is_none() {
                continue;
            }
            let previous = self.focused_frame;
            let root_focus_before = self.focused;
            if self.set_focus_in_frame(frame, node) {
                changed = true;
                if self.focused != root_focus_before {
                    root_changed = true;
                } else {
                    if previous != FrameId::ROOT && !child_frames.contains(&previous) {
                        child_frames.push(previous);
                    }
                    if frame != FrameId::ROOT && !child_frames.contains(&frame) {
                        child_frames.push(frame);
                    }
                }
            }
        }
        if !changed {
            return;
        }
        // A root `:focus` flag change leaves tile/display-list invalidation
        // to the caller's generation check so paint-only focus stays partial.
        if !self.visible {
            self.invalidate_frame_composition();
        } else if !root_changed {
            self.rebuild_after_child_frame_changes(&child_frames);
        }
    }

    pub(crate) fn process_pending_frame_navs(&mut self) -> Vec<EngineToUi> {
        let navs = std::mem::take(&mut self.pending_frame_navs);
        let mut events = Vec::new();
        for nav in navs {
            if nav.frame == FrameId::ROOT {
                let allowed = self.sandbox_allows_target_navigation(
                    nav.source,
                    TargetAction::Frame(FrameId::ROOT),
                    "_top",
                    self.user_activated,
                );
                if !allowed {
                    continue;
                }
                let source_url = self.source_frame_url(nav.source);
                let mut produced = if nav.replace {
                    self.navigate_internal(
                        nav.url,
                        Some(source_url),
                        false,
                        None,
                        LoadMode::Replace,
                    )
                } else {
                    self.navigate(nav.url, Some(source_url))
                };
                events.append(&mut produced);
            } else {
                let allowed = self.sandbox_allows_target_navigation(
                    nav.source,
                    TargetAction::Frame(nav.frame),
                    "",
                    self.user_activated,
                );
                if !allowed || self.frames.get(nav.frame).is_none() {
                    continue;
                }
                let source_url = self.source_frame_url(nav.source);
                let mut produced =
                    self.navigate_child_frame_events(nav.frame, nav.url, None, source_url, None);
                events.append(&mut produced);
            }
        }
        events
    }

    fn dispatch_child_message(
        &mut self,
        target: FrameId,
        msg: &crate::js_host::PendingFrameMessage,
        events: &mut Vec<EngineToUi>,
    ) {
        let mut tree = std::mem::take(&mut self.frames);
        let Some(mut doc) = tree.frames.remove(&target) else {
            self.frames = tree;
            return;
        };
        if doc.js.is_none() || doc.js_disabled_for_load || doc.load != FrameLoadState::Loaded {
            tree.frames.insert(target, doc);
            self.frames = tree;
            return;
        }
        let title_before = self.title.clone();
        let mut state = ChildJsState::default();
        let outcome = self.with_child_host(&mut doc, &mut tree, |js, host| {
            js.dispatch_message(&msg.data_json, &msg.origin, msg.from.raw(), host)
        });
        if let Some((result, effects)) = outcome {
            self.apply_child_effects(&mut doc, effects, &mut state);
            if let Err(error) = result {
                child_note_js_error(&mut doc, error);
            }
        }
        let token = self.cancellation.clone().unwrap_or_default();
        self.child_drain_script_work(&mut doc, &mut tree, &token, &mut state);
        self.child_run_microtasks(&mut doc, &mut tree, &mut state);
        self.child_load_dynamic_images(&mut doc, &mut tree, Some(&token), &mut state);
        let mut mutated = false;
        if doc.dom.generation() != doc.generation {
            mutated = true;
            self.child_relayout_after_js(&mut doc);
            self.child_refresh_images(&mut doc, Some(&token));
        }
        let source_url = doc.url.clone();
        let navs = std::mem::take(&mut state.navs);
        let root_dom_mutated = state.root_dom_mutated;
        let root_scrolled = state.root_scrolled;
        let dirty_frames = std::mem::take(&mut state.dirty_frames);
        let scrolled_frames = std::mem::take(&mut state.scrolled_frames);
        let dropped = doc.js.is_none() || doc.js_disabled_for_load;
        let scroll_only = state.scrolled
            && !mutated
            && !root_dom_mutated
            && !root_scrolled
            && dirty_frames.is_empty()
            && doc.dom.generation() == doc.generation
            && self.dom.generation() == self.last_built_generation;
        tree.frames.insert(target, doc);
        self.frames = tree;
        if dropped {
            self.update_root_js_budget();
        }
        let mut child_frames: Vec<FrameId> = Vec::new();
        if mutated && !child_frames.contains(&target) {
            child_frames.push(target);
        }
        for frame in dirty_frames {
            if frame != FrameId::ROOT && self.frames.get(frame).is_some() {
                self.relayout_child_frame(frame);
                if !child_frames.contains(&frame) {
                    child_frames.push(frame);
                }
            }
        }
        if root_scrolled {
            self.dom.bump_generation();
            self.display_list_valid = false;
            self.invalidate_frame_composition();
        } else if root_dom_mutated {
            self.dom.bump_generation();
        }
        if !navs.is_empty() {
            let mut produced = self.process_child_js_navs(vec![(target, source_url, navs)]);
            events.append(&mut produced);
        }
        if !root_scrolled && !root_dom_mutated && !has_navigation_event(events) {
            if !child_frames.is_empty() {
                self.apply_child_dom_composition(&child_frames, events);
            } else if scroll_only {
                self.apply_child_scroll_composition(&scrolled_frames, events);
            }
        }
        if self.title != title_before {
            events.push(EngineToUi::TitleChanged {
                tab_id: self.tab_id,
                title: self.title.clone(),
            });
            if let Some(entry) = self.history.get_mut(self.history_index) {
                entry.title = self.title.clone();
            }
        }
    }

    pub(crate) fn deliver_pending_frame_messages(&mut self) -> Vec<EngineToUi> {
        let mut events = Vec::new();
        let mut rounds = 0u32;
        while !self.pending_frame_messages.is_empty() && rounds < 64 {
            rounds += 1;
            let batch = std::mem::take(&mut self.pending_frame_messages);
            for msg in batch {
                if msg.target == FrameId::ROOT {
                    if self.js.is_none() || !self.js_enabled || self.js_disabled_for_load {
                        continue;
                    }
                    let from = msg.from.raw();
                    let data_json = msg.data_json.clone();
                    let origin = msg.origin.clone();
                    let outcome = self.with_js_host(|js, host| {
                        js.dispatch_message(&data_json, &origin, from, host)
                    });
                    if let Some(Err(error)) = outcome {
                        self.note_js_error(error);
                    }
                    let navs = std::mem::take(&mut self.pending_js_nav);
                    if !navs.is_empty() {
                        let mut produced = self.process_nav_requests(navs);
                        events.append(&mut produced);
                    }
                } else if self.frames.get(msg.target).is_some() {
                    self.dispatch_child_message(msg.target, &msg, &mut events);
                }
            }
        }
        events
    }

    pub(crate) fn dispatch_child_js_event(
        &mut self,
        frame: FrameId,
        target: NodeId,
        event: &browser_js::DomEvent,
    ) -> (bool, Vec<EngineToUi>) {
        let mut events = Vec::new();
        let mut prevented = false;
        if frame == FrameId::ROOT {
            return self.dispatch_js_event(target, event);
        }
        let title_before = self.title.clone();
        let mut tree = std::mem::take(&mut self.frames);
        let Some(mut doc) = tree.frames.remove(&frame) else {
            self.frames = tree;
            return (false, events);
        };
        let mut state = ChildJsState::default();
        let mut mutated = false;
        let token = self.cancellation.clone().unwrap_or_default();
        if doc.js.is_some() && !doc.js_disabled_for_load && doc.load == FrameLoadState::Loaded {
            let outcome = self.with_child_host(&mut doc, &mut tree, |js, host| {
                js.dispatch_event(target, event, host)
            });
            if let Some((result, effects)) = outcome {
                self.apply_child_effects(&mut doc, effects, &mut state);
                match result {
                    Ok(value) => prevented = value,
                    Err(error) => child_note_js_error(&mut doc, error),
                }
            }
            self.child_drain_script_work(&mut doc, &mut tree, &token, &mut state);
            self.child_run_microtasks(&mut doc, &mut tree, &mut state);
            if doc.dom.generation() != doc.generation {
                mutated = true;
                self.child_relayout_after_js(&mut doc);
                self.child_refresh_images(&mut doc, Some(&token));
            }
        }
        if doc.load == FrameLoadState::Loaded {
            self.child_load_dynamic_images(&mut doc, &mut tree, Some(&token), &mut state);
            if doc.dom.generation() != doc.generation {
                mutated = true;
                self.child_relayout_after_js(&mut doc);
            }
        }
        let source_url = doc.url.clone();
        let navs = std::mem::take(&mut state.navs);
        let root_dom_mutated = state.root_dom_mutated;
        let root_scrolled = state.root_scrolled;
        let dirty_frames = std::mem::take(&mut state.dirty_frames);
        let scrolled_frames = std::mem::take(&mut state.scrolled_frames);
        let dropped = doc.js.is_none() || doc.js_disabled_for_load;
        let scroll_only = state.scrolled
            && !mutated
            && !root_dom_mutated
            && !root_scrolled
            && dirty_frames.is_empty()
            && navs.is_empty()
            && doc.dom.generation() == doc.generation
            && self.dom.generation() == self.last_built_generation;
        if state.scrolled && !scroll_only {
            mutated = true;
        }
        tree.frames.insert(frame, doc);
        self.frames = tree;
        if dropped {
            self.update_root_js_budget();
        }
        let mut child_frames: Vec<FrameId> = Vec::new();
        if mutated && !child_frames.contains(&frame) {
            child_frames.push(frame);
        }
        for frame_id in dirty_frames {
            if frame_id != FrameId::ROOT && self.frames.get(frame_id).is_some() {
                self.relayout_child_frame(frame_id);
                mutated = true;
                if !child_frames.contains(&frame_id) {
                    child_frames.push(frame_id);
                }
            }
        }
        if root_scrolled {
            self.dom.bump_generation();
            self.display_list_valid = false;
            self.invalidate_frame_composition();
        } else if root_dom_mutated {
            self.dom.bump_generation();
        }
        if !navs.is_empty() {
            let mut produced = self.process_child_js_navs(vec![(frame, source_url, navs)]);
            events.append(&mut produced);
        }
        let mut frame_navs = self.process_pending_frame_navs();
        events.append(&mut frame_navs);
        let mut messages = self.deliver_pending_frame_messages();
        events.append(&mut messages);
        self.process_pending_frame_focus();
        if scroll_only && !mutated {
            self.apply_child_scroll_composition(&scrolled_frames, &mut events);
        } else if !root_scrolled
            && !root_dom_mutated
            && !child_frames.is_empty()
            && !has_navigation_event(&events)
        {
            self.apply_child_dom_composition(&child_frames, &mut events);
        }
        if self.title != title_before {
            events.push(EngineToUi::TitleChanged {
                tab_id: self.tab_id,
                title: self.title.clone(),
            });
            if let Some(entry) = self.history.get_mut(self.history_index) {
                entry.title = self.title.clone();
            }
        }
        (prevented, events)
    }

    pub(crate) fn run_child_js_tick(&mut self, now_ms: u64) -> Vec<EngineToUi> {
        let mut events = Vec::new();
        if self.frames.is_empty() {
            return events;
        }
        let title_before = self.title.clone();
        let mut tree = std::mem::take(&mut self.frames);
        let ids = tree.document_order();
        let mut pending_navs: Vec<(FrameId, Url, Vec<NavRequest>)> = Vec::new();
        let mut root_dom_mutated = false;
        let mut root_scrolled = false;
        let mut dirty_frames: Vec<FrameId> = Vec::new();
        let mut mutated_frames: Vec<FrameId> = Vec::new();
        let mut scrolled_frames: Vec<FrameId> = Vec::new();
        let mut any_mutated = false;
        let mut realm_dropped = false;
        let tick_start = Instant::now();
        for id in ids {
            let loaded = tree
                .get(id)
                .is_some_and(|doc| doc.load == FrameLoadState::Loaded);
            let active = tree.get(id).is_some_and(|doc| {
                doc.load == FrameLoadState::Loaded && doc.js.is_some() && !doc.js_disabled_for_load
            });
            let has_pending_work = loaded
                && tree.get(id).is_some_and(|doc| {
                    !doc.pending_dynamic_images.is_empty()
                        || !doc.pending_dynamic_scripts.is_empty()
                });
            if !active && !has_pending_work {
                continue;
            }
            if tick_start.elapsed() >= Duration::from_millis(16) {
                break;
            }
            let Some(mut doc) = tree.frames.remove(&id) else {
                continue;
            };
            let mut state = ChildJsState::default();
            let mut doc_mutated = false;
            let token = self.cancellation.clone().unwrap_or_default();
            if active {
                let origin = match doc.timer_origin {
                    Some(origin) if now_ms >= origin => origin,
                    _ => {
                        doc.timer_origin = Some(now_ms);
                        now_ms
                    }
                };
                let relative = now_ms.saturating_sub(origin);
                self.child_run_microtasks(&mut doc, &mut tree, &mut state);
                if doc.js.is_some() && !doc.js_disabled_for_load {
                    let outcome = self.with_child_host(&mut doc, &mut tree, |js, host| {
                        js.run_due_timers(relative, host)
                    });
                    if let Some((result, effects)) = outcome {
                        self.apply_child_effects(&mut doc, effects, &mut state);
                        if let Err(error) = result {
                            child_note_js_error(&mut doc, error);
                        }
                    }
                }
                if doc.js.is_some() && !doc.js_disabled_for_load {
                    self.child_drain_dynamic_scripts(&mut doc, &mut tree, &token, &mut state);
                    self.child_run_microtasks(&mut doc, &mut tree, &mut state);
                    self.child_drain_dynamic_scripts(&mut doc, &mut tree, &token, &mut state);
                    if doc.dom.generation() != doc.generation {
                        any_mutated = true;
                        doc_mutated = true;
                        self.child_relayout_after_js(&mut doc);
                        self.child_refresh_images(&mut doc, Some(&token));
                    }
                    // Observer callbacks.
                    let before = doc.dom.generation();
                    let outcome = self
                        .with_child_host(&mut doc, &mut tree, |js, host| js.run_observers(host));
                    if let Some((result, effects)) = outcome {
                        self.apply_child_effects(&mut doc, effects, &mut state);
                        if let Err(error) = result {
                            child_note_js_error(&mut doc, error);
                        }
                    }
                    if doc.dom.generation() != before {
                        any_mutated = true;
                        doc_mutated = true;
                        self.child_relayout_after_js(&mut doc);
                    }
                }
            } else {
                doc.pending_dynamic_scripts.clear();
            }
            // Image work queued before a child heap pause/timeout must still
            // load; dispatch events only while the child runtime is alive.
            self.child_load_dynamic_images(&mut doc, &mut tree, Some(&token), &mut state);
            if doc.dom.generation() != doc.generation {
                any_mutated = true;
                doc_mutated = true;
                self.child_relayout_after_js(&mut doc);
            }
            if active && (doc.js.is_none() || doc.js_disabled_for_load) {
                realm_dropped = true;
            }
            let source_url = doc.url.clone();
            if state.root_dom_mutated {
                root_dom_mutated = true;
            }
            if state.root_scrolled {
                root_scrolled = true;
            }
            if state.dom_mutated {
                any_mutated = true;
                doc_mutated = true;
            }
            if doc_mutated && !mutated_frames.contains(&id) {
                mutated_frames.push(id);
            }
            for frame in state.scrolled_frames {
                if !scrolled_frames.contains(&frame) {
                    scrolled_frames.push(frame);
                }
            }
            for frame in state.dirty_frames {
                if !dirty_frames.contains(&frame) {
                    dirty_frames.push(frame);
                }
            }
            if !state.navs.is_empty() {
                pending_navs.push((id, source_url, state.navs));
            }
            tree.frames.insert(id, doc);
        }
        self.frames = tree;
        if realm_dropped {
            self.update_root_js_budget();
        }
        for frame in dirty_frames {
            if frame != FrameId::ROOT && self.frames.get(frame).is_some() {
                self.relayout_child_frame(frame);
                any_mutated = true;
                if !mutated_frames.contains(&frame) {
                    mutated_frames.push(frame);
                }
            }
        }
        if root_scrolled {
            self.dom.bump_generation();
            self.display_list_valid = false;
            self.invalidate_frame_composition();
        } else if root_dom_mutated {
            self.dom.bump_generation();
        }
        let had_navs = !pending_navs.is_empty();
        if had_navs {
            let mut produced = self.process_child_js_navs(pending_navs);
            events.append(&mut produced);
        }
        self.process_pending_frame_focus();
        let mut remote_nav_events = self.process_pending_frame_navs();
        events.append(&mut remote_nav_events);
        let mut message_events = self.deliver_pending_frame_messages();
        events.append(&mut message_events);
        if root_scrolled || root_dom_mutated {
            // The root tick's generation check (or settle/load path) handles
            // the root change; child frames stay invalid for that pass.
        } else if any_mutated && !mutated_frames.is_empty() {
            if !has_navigation_event(&events) {
                self.apply_child_dom_composition(&mutated_frames, &mut events);
            }
        } else if !has_navigation_event(&events) && !scrolled_frames.is_empty() {
            self.apply_child_scroll_composition(&scrolled_frames, &mut events);
        }
        if self.title != title_before {
            events.push(EngineToUi::TitleChanged {
                tab_id: self.tab_id,
                title: self.title.clone(),
            });
            if let Some(entry) = self.history.get_mut(self.history_index) {
                entry.title = self.title.clone();
            }
        }
        events
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use browser_common::Color;

    #[test]
    fn expand_root_frames_reuses_list_without_frames() {
        let tree = FrameTree::new(FrameBudget::default());
        let mut list = DisplayList::new();
        for _ in 0..4 {
            list.push(DisplayItem::FillRect {
                rect: Rect::new(0.0, 0.0, 10.0, 10.0),
                color: Color::WHITE,
                border_radius: BorderRadii::ZERO,
            });
        }
        let ptr = list.items().as_ptr();
        let len = list.len();
        let expanded = expand_root_frames(&tree, list, 100);
        assert_eq!(expanded.len(), len);
        assert_eq!(
            expanded.items().as_ptr(),
            ptr,
            "no-frame expansion must move the root list without cloning items"
        );
    }

    #[test]
    fn compress_frame_display_list_splits_at_balanced_draw_frame() {
        let mut list = DisplayList::new();
        list.push(DisplayItem::FillRect {
            rect: Rect::new(0.0, 0.0, 10.0, 10.0),
            color: Color::WHITE,
            border_radius: BorderRadii::ZERO,
        });
        list.push(DisplayItem::DrawFrame {
            node: NodeId(1),
            content_rect: Rect::new(0.0, 0.0, 10.0, 10.0),
        });
        list.push(DisplayItem::FillRect {
            rect: Rect::new(0.0, 0.0, 10.0, 10.0),
            color: Color::BLACK,
            border_radius: BorderRadii::ZERO,
        });
        let compressed = compress_frame_display_list(list);
        assert_eq!(compressed.len(), 3);
        assert!(matches!(compressed.items()[0], DisplayItem::SubList(_)));
        assert!(matches!(
            compressed.items()[1],
            DisplayItem::DrawFrame { .. }
        ));
        assert!(matches!(compressed.items()[2], DisplayItem::SubList(_)));
        assert_eq!(display_list_item_count(&compressed), 3);
    }

    fn sample_fill(color: Color) -> DisplayItem {
        DisplayItem::FillRect {
            rect: Rect::new(0.0, 0.0, 10.0, 10.0),
            color,
            border_radius: BorderRadii::ZERO,
        }
    }

    fn sample_frame(node: u32) -> DisplayItem {
        DisplayItem::DrawFrame {
            node: NodeId(node),
            content_rect: Rect::new(0.0, 0.0, 10.0, 10.0),
        }
    }

    /// Flatten a (possibly compressed) display list, recording whether each
    /// scope push/pop pair is balanced within its own list.
    fn flattened(list: &DisplayList) -> Vec<String> {
        fn walk(list: &DisplayList, out: &mut Vec<String>, depth: usize) {
            assert!(depth < 16, "sub-list nesting too deep");
            let mut local_depth: i64 = 0;
            for item in list.items() {
                match item {
                    DisplayItem::SubList(sub) => walk(sub, out, depth + 1),
                    DisplayItem::PushClip { .. } => {
                        local_depth += 1;
                        out.push("push-clip".into());
                    }
                    DisplayItem::PopClip => {
                        local_depth -= 1;
                        out.push("pop-clip".into());
                    }
                    DisplayItem::PushTransform { .. } => {
                        local_depth += 1;
                        out.push("push-transform".into());
                    }
                    DisplayItem::PopTransform => {
                        local_depth -= 1;
                        out.push("pop-transform".into());
                    }
                    DisplayItem::PushOpacity { .. } => {
                        local_depth += 1;
                        out.push("push-opacity".into());
                    }
                    DisplayItem::PopOpacity => {
                        local_depth -= 1;
                        out.push("pop-opacity".into());
                    }
                    DisplayItem::PushViewport { .. } => {
                        local_depth += 1;
                        out.push("push-viewport".into());
                    }
                    DisplayItem::PopViewport => {
                        local_depth -= 1;
                        out.push("pop-viewport".into());
                    }
                    DisplayItem::PushSticky { .. } => {
                        local_depth += 1;
                        out.push("push-sticky".into());
                    }
                    DisplayItem::PopSticky => {
                        local_depth -= 1;
                        out.push("pop-sticky".into());
                    }
                    DisplayItem::PushFixed => {
                        local_depth += 1;
                        out.push("push-fixed".into());
                    }
                    DisplayItem::PopFixed => {
                        local_depth -= 1;
                        out.push("pop-fixed".into());
                    }
                    DisplayItem::DrawFrame { node, .. } => {
                        out.push(format!("frame-{}", node.0));
                    }
                    DisplayItem::FillRect { color, .. } => {
                        out.push(format!("fill-{:?}", color));
                    }
                    other => out.push(format!("other-{:?}", std::mem::discriminant(other))),
                }
                assert!(
                    local_depth >= 0,
                    "scope pop must not cross a SubList boundary"
                );
            }
            assert_eq!(local_depth, 0, "each SubList must be scope-balanced");
        }
        let mut out = Vec::new();
        walk(list, &mut out, 0);
        out
    }

    #[test]
    fn compress_frame_display_list_wraps_open_scopes_around_draw_frame() {
        let mut list = DisplayList::new();
        list.push(DisplayItem::PushClip {
            rect: Rect::new(0.0, 0.0, 10.0, 10.0),
            border_radius: BorderRadii::ZERO,
        });
        list.push(sample_fill(Color::WHITE));
        list.push(sample_frame(1));
        list.push(sample_fill(Color::BLACK));
        list.push(DisplayItem::PopClip);
        let compressed = compress_frame_display_list(list);
        assert!(compressed.len() >= 3);
        assert_eq!(
            flattened(&compressed),
            vec![
                "push-clip".to_string(),
                format!("fill-{:?}", Color::WHITE),
                "pop-clip".to_string(),
                "push-clip".to_string(),
                "frame-1".to_string(),
                "pop-clip".to_string(),
                "push-clip".to_string(),
                format!("fill-{:?}", Color::BLACK),
                "pop-clip".to_string(),
            ]
        );
        // Segments are Arc-shared sub-lists; wrappers around the frame are
        // ordinary items so expansion sees the same paint order.
        assert!(matches!(compressed.items()[0], DisplayItem::SubList(_)));
        assert!(matches!(
            compressed.items()[1],
            DisplayItem::PushClip { .. }
        ));
        assert!(matches!(
            compressed.items()[2],
            DisplayItem::DrawFrame { .. }
        ));
        assert!(matches!(compressed.items()[3], DisplayItem::PopClip));
        assert!(matches!(compressed.items()[4], DisplayItem::SubList(_)));
    }

    #[test]
    fn compress_frame_display_list_handles_nested_scopes_and_multiple_frames() {
        let mut list = DisplayList::new();
        list.push(DisplayItem::PushOpacity { alpha: 0.5 });
        list.push(DisplayItem::PushTransform {
            matrix: Affine2D::IDENTITY,
        });
        list.push(DisplayItem::PushViewport {
            viewport: Size::new(10.0, 10.0),
            scroll: Point::new(0.0, 0.0),
        });
        list.push(DisplayItem::PushSticky {
            normal_rect: Rect::new(0.0, 0.0, 10.0, 10.0),
            containing_rect: Rect::new(0.0, 0.0, 10.0, 10.0),
            insets: browser_gfx::StickyInsets::default(),
            viewport: Size::new(10.0, 10.0),
        });
        list.push(DisplayItem::PushFixed);
        list.push(sample_frame(1));
        list.push(sample_frame(2));
        list.push(DisplayItem::PopFixed);
        list.push(DisplayItem::PopSticky);
        list.push(DisplayItem::PopViewport);
        list.push(DisplayItem::PopTransform);
        list.push(DisplayItem::PopOpacity);
        let compressed = compress_frame_display_list(list);
        let flat = flattened(&compressed);
        // Both frames remain under all five enclosing scopes in order.
        for node in ["frame-1", "frame-2"] {
            let pos = flat.iter().position(|item| item == node).unwrap();
            let prefix = &flat[..pos];
            let last = |name: &str| {
                prefix
                    .iter()
                    .rposition(|item| item == name)
                    .unwrap_or_else(|| panic!("missing {name}"))
            };
            assert!(last("push-opacity") < last("push-transform"));
            assert!(last("push-transform") < last("push-viewport"));
            assert!(last("push-viewport") < last("push-sticky"));
            assert!(last("push-sticky") < last("push-fixed"));
        }
        // Overlay scopes are balanced per segment and remain discoverable.
        let overlay = crate::page::build_overlay_display_list(&compressed)
            .expect("sticky/fixed scopes must survive compression");
        let overlay_flat = flattened(&overlay);
        for node in ["frame-1", "frame-2"] {
            let pos = overlay_flat.iter().position(|item| item == node).unwrap();
            let prefix = &overlay_flat[..pos];
            assert!(prefix.iter().any(|item| item == "push-sticky"));
            assert!(prefix.iter().any(|item| item == "push-fixed"));
        }
    }

    #[test]
    fn compress_frame_display_list_closes_unclosed_scopes_and_keeps_stray_pops() {
        // Missing trailing PopClip: the clip is closed after the frame, which
        // is render-neutral because nothing follows it.
        let mut list = DisplayList::new();
        list.push(DisplayItem::PushClip {
            rect: Rect::new(0.0, 0.0, 10.0, 10.0),
            border_radius: BorderRadii::ZERO,
        });
        list.push(sample_frame(1));
        let compressed = compress_frame_display_list(list);
        assert_eq!(
            flattened(&compressed),
            vec![
                "push-clip".to_string(),
                "frame-1".to_string(),
                "pop-clip".to_string(),
            ]
        );
        assert_eq!(display_list_item_count(&compressed), 3);

        // Unclosed scope with content before and after a DrawFrame: every
        // segment/frame is wrapped in a balanced copy of the open scope.
        let mut list = DisplayList::new();
        list.push(DisplayItem::PushClip {
            rect: Rect::new(0.0, 0.0, 10.0, 10.0),
            border_radius: BorderRadii::ZERO,
        });
        list.push(sample_fill(Color::WHITE));
        list.push(sample_frame(1));
        list.push(sample_fill(Color::BLACK));
        let compressed = compress_frame_display_list(list);
        assert_eq!(
            flattened(&compressed),
            vec![
                "push-clip".to_string(),
                format!("fill-{:?}", Color::WHITE),
                "pop-clip".to_string(),
                "push-clip".to_string(),
                "frame-1".to_string(),
                "pop-clip".to_string(),
                "push-clip".to_string(),
                format!("fill-{:?}", Color::BLACK),
                "pop-clip".to_string(),
            ]
        );

        // A stray pop at depth zero stays verbatim as a barrier; balanced
        // content after it still compresses around DrawFrames.
        let mut list = DisplayList::new();
        list.push(DisplayItem::PopClip);
        list.push(sample_fill(Color::WHITE));
        list.push(sample_frame(1));
        let compressed = compress_frame_display_list(list);
        assert!(matches!(compressed.items()[0], DisplayItem::PopClip));
        assert!(matches!(compressed.items()[1], DisplayItem::SubList(_)));
        assert!(matches!(
            compressed.items()[2],
            DisplayItem::DrawFrame { .. }
        ));
        let mut flat = Vec::new();
        if let DisplayItem::SubList(sub) = &compressed.items()[1] {
            flat.push(format!("sublist-len-{}", sub.len()));
        }
        assert_eq!(flat, vec!["sublist-len-1".to_string()]);

        // A mismatched pop kind with an open scope is truly invalid and kept
        // verbatim.
        let mut list = DisplayList::new();
        list.push(DisplayItem::PushClip {
            rect: Rect::new(0.0, 0.0, 10.0, 10.0),
            border_radius: BorderRadii::ZERO,
        });
        list.push(DisplayItem::PopTransform);
        list.push(sample_frame(1));
        let compressed = compress_frame_display_list(list);
        assert!(matches!(
            compressed.items()[0],
            DisplayItem::PushClip { .. }
        ));
        assert!(matches!(compressed.items()[1], DisplayItem::PopTransform));
        assert!(matches!(
            compressed.items()[2],
            DisplayItem::DrawFrame { .. }
        ));
        assert_eq!(display_list_item_count(&compressed), 3);
    }

    /// Sequence of drawing events with the active scope stack at each event.
    /// Compression may repeat balanced scope wrappers, so rendered parity is
    /// compared by this effective state rather than raw item order.
    fn rendered_events(list: &DisplayList) -> Vec<(String, Vec<String>)> {
        fn walk(
            list: &DisplayList,
            stack: &mut Vec<String>,
            out: &mut Vec<(String, Vec<String>)>,
            depth: usize,
        ) {
            assert!(depth < 16, "sub-list nesting too deep");
            for item in list.items() {
                match item {
                    DisplayItem::SubList(sub) => walk(sub, stack, out, depth + 1),
                    DisplayItem::PushClip { .. } => stack.push("clip".into()),
                    DisplayItem::PopClip => {
                        assert_eq!(stack.pop().as_deref(), Some("clip"));
                    }
                    DisplayItem::PushTransform { .. } => stack.push("transform".into()),
                    DisplayItem::PopTransform => {
                        assert_eq!(stack.pop().as_deref(), Some("transform"));
                    }
                    DisplayItem::PushOpacity { .. } => stack.push("opacity".into()),
                    DisplayItem::PopOpacity => {
                        assert_eq!(stack.pop().as_deref(), Some("opacity"));
                    }
                    DisplayItem::PushViewport { .. } => stack.push("viewport".into()),
                    DisplayItem::PopViewport => {
                        assert_eq!(stack.pop().as_deref(), Some("viewport"));
                    }
                    DisplayItem::PushSticky { .. } => stack.push("sticky".into()),
                    DisplayItem::PopSticky => {
                        assert_eq!(stack.pop().as_deref(), Some("sticky"));
                    }
                    DisplayItem::PushFixed => stack.push("fixed".into()),
                    DisplayItem::PopFixed => {
                        assert_eq!(stack.pop().as_deref(), Some("fixed"));
                    }
                    DisplayItem::DrawFrame { node, .. } => {
                        out.push((format!("frame-{}", node.0), stack.clone()));
                    }
                    DisplayItem::FillRect { color, .. } => {
                        out.push((format!("fill-{:?}", color), stack.clone()));
                    }
                    _ => {}
                }
            }
        }
        let mut stack = Vec::new();
        let mut out = Vec::new();
        walk(list, &mut stack, &mut out, 0);
        assert!(stack.is_empty(), "draw list must end scope-balanced");
        out
    }

    #[test]
    fn compress_frame_display_list_handles_depth_above_128_and_many_frames() {
        // 200 nested clips around a DrawFrame previously exceeded the 128
        // depth cap and fell back to item-wise copying.
        let depth = 200usize;
        let mut list = DisplayList::new();
        for _ in 0..depth {
            list.push(DisplayItem::PushClip {
                rect: Rect::new(0.0, 0.0, 10.0, 10.0),
                border_radius: BorderRadii::ZERO,
            });
        }
        list.push(sample_fill(Color::WHITE));
        list.push(sample_frame(1));
        list.push(sample_fill(Color::BLACK));
        for _ in 0..depth {
            list.push(DisplayItem::PopClip);
        }
        let original_events = rendered_events(&list);
        let compressed = compress_frame_display_list(list);
        let _ = flattened(&compressed);
        assert_eq!(rendered_events(&compressed), original_events);
        assert!(
            compressed
                .items()
                .iter()
                .any(|item| matches!(item, DisplayItem::DrawFrame { .. }))
        );
        // Segments around the frame are SubLists sharing their content.
        assert!(
            compressed
                .items()
                .iter()
                .any(|item| matches!(item, DisplayItem::SubList(_)))
        );

        // Many DrawFrames under open scopes: exact wrapper estimate stays
        // within the defensive cap and every frame sees the enclosing scopes.
        let mut list = DisplayList::new();
        list.push(DisplayItem::PushTransform {
            matrix: Affine2D::translate(1.0, 2.0),
        });
        list.push(DisplayItem::PushOpacity { alpha: 0.75 });
        for node in 0..300u32 {
            list.push(sample_fill(Color::WHITE));
            list.push(sample_frame(node + 1));
        }
        list.push(DisplayItem::PopOpacity);
        list.push(DisplayItem::PopTransform);
        let original_events = rendered_events(&list);
        let compressed = compress_frame_display_list(list);
        let _ = flattened(&compressed);
        assert_eq!(rendered_events(&compressed), original_events);
        let frames = compressed
            .items()
            .iter()
            .filter(|item| matches!(item, DisplayItem::DrawFrame { .. }))
            .count();
        assert_eq!(frames, 300);
    }

    #[test]
    fn nested_sublist_budget_and_empty_compression_are_safe() {
        let empty = compress_frame_display_list(DisplayList::new());
        assert!(empty.is_empty());
        assert_eq!(display_list_item_count(&empty), 0);

        let mut inner = DisplayList::new();
        for _ in 0..3 {
            inner.push(DisplayItem::FillRect {
                rect: Rect::new(0.0, 0.0, 4.0, 4.0),
                color: Color::WHITE,
                border_radius: BorderRadii::ZERO,
            });
        }
        let mut outer = DisplayList::new();
        outer.push(DisplayItem::SubList(Arc::new(inner)));
        outer.push(DisplayItem::FillRect {
            rect: Rect::new(0.0, 0.0, 4.0, 4.0),
            color: Color::BLACK,
            border_radius: BorderRadii::ZERO,
        });
        assert_eq!(display_list_item_count(&outer), 4);

        let mut budgeted = DisplayList::new();
        let mut remaining = 2usize;
        push_items_within_budget(outer.items(), &mut budgeted, &mut remaining, 0);
        assert_eq!(remaining, 0);
        assert_eq!(display_list_item_count(&budgeted), 2);
    }

    #[test]
    fn map_child_rect_through_frame_applies_zoom_scroll_clip_and_matrix() {
        let identity = Affine2D::IDENTITY;
        let mapped = map_child_rect_through_frame(
            Rect::new(10.0, 20.0, 30.0, 40.0),
            Point::new(5.0, 10.0),
            2.0,
            Size::new(200.0, 100.0),
            identity,
        )
        .expect("valid mapping");
        assert_eq!(mapped, Rect::new(10.0, 20.0, 60.0, 80.0));

        // Clip to the logical child viewport after applying zoom.
        let clipped = map_child_rect_through_frame(
            Rect::new(80.0, 0.0, 60.0, 40.0),
            Point::ZERO,
            2.0,
            Size::new(200.0, 100.0),
            identity,
        )
        .expect("valid clipped mapping");
        assert_eq!(clipped, Rect::new(160.0, 0.0, 40.0, 80.0));

        // Scrolling past the viewport yields an empty rect, not a failure.
        let empty = map_child_rect_through_frame(
            Rect::new(0.0, 0.0, 10.0, 10.0),
            Point::new(300.0, 0.0),
            2.0,
            Size::new(200.0, 100.0),
            identity,
        )
        .expect("offscreen mapping");
        assert_eq!(empty, Rect::ZERO);

        // Parent transform is applied after clipping/zoom.
        let translated = map_child_rect_through_frame(
            Rect::new(0.0, 0.0, 10.0, 10.0),
            Point::ZERO,
            2.0,
            Size::new(200.0, 100.0),
            Affine2D::translate(5.0, 7.0),
        )
        .expect("translated mapping");
        assert_eq!(translated, Rect::new(5.0, 7.0, 20.0, 20.0));

        // Non-finite input or invalid zoom is rejected.
        assert!(
            map_child_rect_through_frame(
                Rect::new(f32::NAN, 0.0, 10.0, 10.0),
                Point::ZERO,
                1.0,
                Size::new(10.0, 10.0),
                identity,
            )
            .is_none()
        );
        assert!(
            map_child_rect_through_frame(
                Rect::new(0.0, 0.0, 10.0, 10.0),
                Point::ZERO,
                0.0,
                Size::new(10.0, 10.0),
                identity,
            )
            .is_none()
        );
    }
}
