//! [`browser_js::DomHostBridge`] implementation over the real arena DOM,
//! network client, CSP and per-origin in-memory `localStorage`.

use browser_common::url::origin_of;
use browser_common::{
    Color, EdgeSizes, FrameId, NodeId, Point, Rect, ResourceType, SandboxFlags, SecurityState,
    Size, Url,
};
use browser_css::{
    AlignContent, AlignItems, AlignSelf, BackgroundRepeat, BackgroundSize, BorderCollapse,
    BorderStyle, BoxSizing, Clear, ComputedStyle, ContainerType, Content, ContentItem, Cursor,
    Display, EdgeColors, EdgeLengths, EdgeStyles, FlexDirection, FlexWrap, Float, FontStyle,
    GridAutoFlow, GridLine, GridTrack, JustifyContent, LengthValue, LineHeight, ListStyleType,
    ObjectFit, Overflow, Position, PseudoElement, RepeatCount, StyleTree, TableLayout, TextAlign,
    TextOverflow, TextTransform, Token, TransformFunction, TransformOrigin, VerticalAlign,
    Visibility, WhiteSpace,
};
use browser_dom::{DomTree, FormControlState, Namespace, NodeData, QuirksMode};
use browser_js::{DomHostBridge, FetchBridgeRequest, FetchBridgeResponse};
use browser_layout::{LayoutTree, ScrollAlign, TextSelection};
use browser_net::{
    CorsMode, CorsRequest, CredentialsMode, CspPolicy, FetchRequest, HttpMethod, NetClient,
    NetError, RedirectMode,
};
use rustc_hash::FxHashMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::frames::{
    FrameDocument, FrameOrigin, FrameTree, PendingFrameOwner, materialize_pending_child_frame,
};

/// Navigation or history mutation requested by JavaScript, applied by the
/// engine after the script/event dispatch returns.
#[derive(Debug, Clone)]
pub(crate) enum NavRequest {
    Navigate(Url),
    Replace(Url),
    Reload,
    PushState(Url, String),
    ReplaceState(Url, String),
    Back,
    Forward,
    OpenTab(Url),
    FormSubmit {
        form: NodeId,
        submitter: Option<NodeId>,
    },
}

/// Scroll request queued by `window.scrollTo` / `window.scrollBy` or by
/// `Element.scrollTop` / `scrollLeft` / `scrollTo` / `scrollBy`.
///
/// Applied by `PageEngine` after the current JS callback returns so the host
/// bridge remains synchronous and non-reentrant.
#[derive(Debug, Clone, Copy)]
pub(crate) enum ScrollRequest {
    To {
        x: f32,
        y: f32,
    },
    By {
        dx: f32,
        dy: f32,
    },
    ElementTo {
        node: NodeId,
        x: f32,
        y: f32,
    },
    IntoView {
        node: NodeId,
        block: Option<ScrollAlign>,
        inline: Option<ScrollAlign>,
    },
}

/// Inline `<script type="importmap">` mapping resolved against the document
/// base URL. Supports top-level `imports` and scoped `scopes` with exact keys
/// and trailing-`/` prefix keys.
#[derive(Debug, Clone, Default)]
pub(crate) struct ImportMap {
    entries: Vec<(String, String)>,
    scopes: Vec<(String, Vec<(String, String)>)>,
}

impl ImportMap {
    fn resolve_map_url(raw: &str, base: &Url, prefix: bool) -> Option<String> {
        let raw = raw.trim();
        if raw.is_empty() {
            return None;
        }
        let mut target = Url::parse(raw).or_else(|_| base.join(raw)).ok()?;
        if prefix && !target.path().ends_with('/') {
            target.set_path(&format!("{}/", target.path()));
        }
        Some(target.to_string())
    }

    fn is_url_like(spec: &str) -> bool {
        Url::parse(spec).is_ok()
            || spec.starts_with('/')
            || spec.starts_with("./")
            || spec.starts_with("../")
    }

    fn resolve_specifier_url(spec: &str, base: &str) -> Option<String> {
        let spec = spec.trim();
        if spec.is_empty() {
            return None;
        }
        if let Ok(url) = Url::parse(spec) {
            return Some(url.to_string());
        }
        if Self::is_url_like(spec) {
            let base = Url::parse(base).ok()?;
            return base.join(spec).ok().map(|url| url.to_string());
        }
        None
    }

    fn parse_entries(
        map: &serde_json::Map<String, serde_json::Value>,
        base: &Url,
    ) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for (key, raw_target) in map {
            let Some(raw_target) = raw_target.as_str() else {
                continue;
            };
            let key = key.trim();
            if key.is_empty() || raw_target.trim().is_empty() {
                continue;
            }
            let Some(target) = Self::resolve_map_url(raw_target, base, key.ends_with('/')) else {
                continue;
            };
            // URL-like import-map keys are normalized against the document
            // base URL (e.g. "./assets/a.js" and an absolute URL compare
            // equal after resolution); bare specifiers stay verbatim.
            let normalized_key = if Self::is_url_like(key) {
                Self::resolve_map_url(key, base, key.ends_with('/'))
                    .unwrap_or_else(|| key.to_string())
            } else {
                key.to_string()
            };
            out.push((normalized_key, target));
        }
        out
    }

    fn resolve_entries(entries: &[(String, String)], spec: &str) -> Option<String> {
        if let Some((_, target)) = entries.iter().find(|(key, _)| key == spec) {
            return Some(target.clone());
        }
        let mut best: Option<(&str, &str)> = None;
        for (key, target) in entries {
            if !key.ends_with('/') || !spec.starts_with(key.as_str()) {
                continue;
            }
            if best.is_none_or(|(best_key, _)| key.len() > best_key.len()) {
                best = Some((key.as_str(), target.as_str()));
            }
        }
        let (key, target) = best?;
        Some(format!("{target}{}", &spec[key.len()..]))
    }

    /// Parses all inline import-map scripts in document order.
    pub(crate) fn parse(dom: &DomTree, base: &Url) -> Self {
        let mut entries = Vec::new();
        let mut scopes = Vec::new();
        for node in dom.descendants(NodeId::ROOT) {
            if !dom
                .tag_name(node)
                .is_some_and(|tag| tag.eq_ignore_ascii_case("script"))
            {
                continue;
            }
            let script_type = dom
                .get_attribute(node, "type")
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if script_type != "importmap" {
                continue;
            }
            let text = dom.text_content(node);
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
                continue;
            };
            if let Some(imports) = value.get("imports").and_then(|v| v.as_object()) {
                entries.extend(Self::parse_entries(imports, base));
            }
            if let Some(scope_map) = value.get("scopes").and_then(|v| v.as_object()) {
                for (raw_scope, value) in scope_map {
                    let Some(scope_key) =
                        Self::resolve_map_url(raw_scope, base, raw_scope.trim().ends_with('/'))
                    else {
                        continue;
                    };
                    let Some(map) = value.as_object() else {
                        continue;
                    };
                    let scope_entries = Self::parse_entries(map, base);
                    if !scope_entries.is_empty() {
                        scopes.push((scope_key, scope_entries));
                    }
                }
            }
        }
        Self { entries, scopes }
    }

    fn normalize_referrer(referrer: &str) -> String {
        let raw = referrer.trim();
        if raw.is_empty() {
            return String::new();
        }
        match Url::parse(raw) {
            Ok(mut url) => {
                url.set_fragment(None);
                url.to_string()
            }
            Err(_) => raw.to_string(),
        }
    }

    /// Resolves `specifier` using the most specific matching scope for
    /// `referrer`, then top-level imports (exact key first, then longest
    /// trailing-`/` prefix key).
    pub(crate) fn resolve(&self, specifier: &str, referrer: &str) -> Option<String> {
        let spec = specifier.trim();
        if spec.is_empty() {
            return None;
        }
        let ref_norm = Self::normalize_referrer(referrer);
        // Import maps match URL-like specifiers after resolving them against
        // the referrer (the X/Vite case: an entry module imports
        // "./assets/chunk.js" while the map keys the absolute chunk URL).
        // Bare specifiers are matched verbatim.
        let resolved = if !ref_norm.is_empty() {
            Self::resolve_specifier_url(spec, &ref_norm)
        } else {
            None
        };
        let lookup = resolved.as_deref().unwrap_or(spec);
        if !ref_norm.is_empty() {
            let mut matching: Vec<&(String, Vec<(String, String)>)> = self
                .scopes
                .iter()
                .filter(|(key, _)| {
                    ref_norm == *key || (key.ends_with('/') && ref_norm.starts_with(key.as_str()))
                })
                .collect();
            matching.sort_by_key(|(key, _)| std::cmp::Reverse(key.len()));
            for (_, entries) in matching {
                if let Some(target) = Self::resolve_entries(entries, lookup) {
                    return Some(target);
                }
                if lookup != spec
                    && let Some(target) = Self::resolve_entries(entries, spec)
                {
                    return Some(target);
                }
            }
        }
        Self::resolve_entries(&self.entries, lookup).or_else(|| {
            (lookup != spec)
                .then(|| Self::resolve_entries(&self.entries, spec))
                .flatten()
        })
    }
}

/// Per-origin key for the engine's in-memory `localStorage` map.
pub(crate) fn local_storage_key(url: &Url) -> String {
    origin_of(url).unwrap_or_else(|| format!("opaque:{}", url.scheme()))
}

/// Host bridge passed to [`browser_js::JsEngine`] callbacks.
pub(crate) struct JsHost<'a> {
    pub dom: &'a mut DomTree,
    pub net: NetClient,
    pub current_url: Url,
    pub nav_requests: Vec<NavRequest>,
    pub title: Option<String>,
    pub active: Option<NodeId>,
    pub local_storage: &'a mut FxHashMap<String, String>,
    pub import_map: &'a ImportMap,
    pub layout: &'a LayoutTree,
    pub styles: &'a StyleTree,
    pub image_states: &'a mut FxHashMap<NodeId, crate::load::ImageState>,
    /// Phase 1 media element bridge (root document only; `None` in child frames).
    pub media: Option<crate::media::MediaHostRefs<'a>>,
    /// Media elements added/changed via DOM APIs needing source sync.
    pub dynamic_media: Vec<NodeId>,
    /// Streaming fetch state (root document only; `None` in child frames).
    pub stream: Option<crate::stream::StreamHostRefs<'a>>,
    pub csp: Option<CspPolicy>,
    pub cancellation: Option<browser_net::CancellationToken>,
    pub viewport: Size,
    pub scale_factor: f32,
    pub zoom: f32,
    pub prefers_dark: bool,
    pub scroll: Point,
    /// Current applied per-container inner scroll offsets for this document.
    pub inner_scroll: &'a FxHashMap<NodeId, Point>,
    /// Synchronous view of inner scroll changes requested during this JS call.
    pub pending_inner_scroll: FxHashMap<NodeId, Point>,
    /// Whether `layout` reflects the current DOM (false while classic scripts
    /// run before the initial layout).
    pub layout_valid: bool,
    pub scroll_requests: Vec<ScrollRequest>,
    /// Script elements that became connected during DOM mutations.
    pub dynamic_scripts: Vec<NodeId>,
    /// Image elements that became connected or had `src` updated.
    pub dynamic_images: Vec<NodeId>,
    /// `<link rel="stylesheet">` elements that became connected or changed.
    pub dynamic_stylesheets: Vec<NodeId>,
    /// Canvas pixel buffers flushed by the JS runtime this turn.
    pub canvas_commits: Vec<(NodeId, u32, u32, Vec<u8>)>,
    /// Current session history length at host creation time.
    pub history_length: usize,
    /// Serialized `history.state` JSON for the active entry.
    pub history_state: String,
    /// Constructable stylesheets adopted by document/shadow scopes.
    pub adopted_stylesheets: &'a mut FxHashMap<NodeId, Vec<String>>,
    /// Document base URL (after `<base href>` resolution).
    pub base_url: String,
    /// Classic script currently executing, if any.
    pub current_script: Option<NodeId>,
    /// Current page text selection shared with the engine.
    pub selection: &'a mut Option<TextSelection>,
    /// Frame id of the document this host is bound to (`ROOT` for the root).
    pub frame_id: FrameId,
    /// Whether this document has an opaque origin (sandbox without
    /// `allow-same-origin`).
    pub opaque_origin: bool,
    /// Transport security state of this document (used when materializing
    /// child frames synchronously).
    pub security: SecurityState,
    /// Cross-frame access to the root document and sibling/child frames.
    pub world: Option<HostWorld<'a>>,
}

/// Mutable access to the root document from a child-frame JS host.
pub(crate) struct RootDocRefs<'a> {
    pub dom: &'a mut DomTree,
    pub layout: &'a mut LayoutTree,
    pub styles: &'a StyleTree,
    pub inner_scroll: &'a mut FxHashMap<NodeId, Point>,
    pub url: &'a Url,
    pub base_url: &'a Url,
    pub title: &'a mut String,
    pub focused: Option<NodeId>,
    pub scroll: Point,
    pub security: SecurityState,
    pub csp: Option<&'a CspPolicy>,
}

/// Frame-scoped operation queued by `window.postMessage`.
#[derive(Debug, Clone)]
pub(crate) struct PendingFrameMessage {
    pub from: FrameId,
    pub target: FrameId,
    pub data_json: String,
    pub origin: String,
}

/// Cross-frame navigation requested through a remote `location` or frame op.
#[derive(Debug, Clone)]
pub(crate) struct RemoteFrameNav {
    pub frame: FrameId,
    pub url: Url,
    pub replace: bool,
    pub source: FrameId,
}

/// Access to all documents in the tab for the bootstrap's WindowProxy and
/// same-origin cross-frame DOM proxies.
pub(crate) struct HostWorld<'a> {
    pub root: Option<RootDocRefs<'a>>,
    pub frames: &'a mut FrameTree,
    pub local_frame: FrameId,
    pub local_parent: Option<FrameId>,
    pub local_owner: Option<NodeId>,
    pub local_origin: FrameOrigin,
    pub local_url: String,
    pub local_name: String,
    pub local_title: String,
    pub local_sandbox: Option<SandboxFlags>,
    pub local_children: Option<&'a mut FxHashMap<NodeId, FrameId>>,
    pub local_child_order: Option<&'a mut Vec<FrameId>>,
    pub messages: Vec<PendingFrameMessage>,
    pub remote_navs: Vec<RemoteFrameNav>,
    pub focus_requests: Vec<(FrameId, Option<NodeId>)>,
    pub dirty_root: bool,
    pub dirty_frames: Vec<FrameId>,
    pub inner_scroll_events: Vec<(FrameId, NodeId)>,
    pub scroll_into_view_requests: Vec<(FrameId, NodeId, Option<ScrollAlign>, Option<ScrollAlign>)>,
}

struct DocParts<'b> {
    dom: &'b mut DomTree,
    layout: &'b mut LayoutTree,
    styles: &'b StyleTree,
    inner_scroll: &'b mut FxHashMap<NodeId, Point>,
    title: &'b mut String,
    focused: Option<NodeId>,
    scroll: Point,
}

fn frame_origin_string(origin: &FrameOrigin) -> String {
    match origin {
        FrameOrigin::Tuple(value) => value.clone(),
        FrameOrigin::Opaque => "null".to_string(),
    }
}

fn dom_set_text_content(dom: &mut DomTree, node: NodeId, text: &str) -> bool {
    let Some(kind) = dom.node(node).map(|n| match &n.data {
        NodeData::Text(_) => 0u8,
        NodeData::Comment(_) => 1,
        NodeData::Document { .. }
        | NodeData::Element(_)
        | NodeData::DocumentFragment
        | NodeData::ShadowRoot(_) => 2,
        _ => 3,
    }) else {
        return false;
    };
    match kind {
        0 | 1 => {
            if let Some(n) = dom.node_mut(node) {
                match &mut n.data {
                    NodeData::Text(value) | NodeData::Comment(value) => *value = text.to_string(),
                    _ => {}
                }
            }
            dom.bump_generation();
            true
        }
        2 => {
            for child in dom.child_ids(node) {
                dom.remove_child(node, child);
            }
            if !text.is_empty() {
                let owner = dom.owner_document_of(node).unwrap_or(NodeId::ROOT);
                let text_node = dom.create_text_owned(owner, text);
                dom.append_child(node, text_node);
            }
            true
        }
        _ => false,
    }
}

fn dom_set_style(dom: &mut DomTree, node: NodeId, prop: &str, value: &str) -> bool {
    if !dom.is_element(node) {
        return false;
    }
    let prop = prop.trim();
    if prop.is_empty() {
        return false;
    }
    let value = value.trim();
    let existing = dom.get_attribute(node, "style").unwrap_or("").to_string();
    let mut declarations = style_declarations(&existing);
    let matches = |name: &str| {
        if prop.starts_with("--") {
            name == prop
        } else {
            name.eq_ignore_ascii_case(prop)
        }
    };
    if let Some(slot) = declarations.iter_mut().find(|(name, _)| matches(name)) {
        if value.is_empty() {
            declarations.retain(|(name, _)| !matches(name));
        } else {
            slot.1 = value.to_string();
        }
    } else if !value.is_empty() {
        declarations.push((prop.to_string(), value.to_string()));
    }
    if declarations.is_empty() {
        dom.remove_attribute(node, "style");
    } else {
        let joined = declarations
            .iter()
            .map(|(name, value)| format!("{name}: {value}"))
            .collect::<Vec<_>>()
            .join("; ");
        dom.set_attribute(node, "style", &joined);
    }
    true
}

impl<'a> HostWorld<'a> {
    fn mark_dirty(&mut self, frame: FrameId) {
        if frame == FrameId::ROOT {
            self.dirty_root = true;
        } else {
            if let Some(doc) = self.frames.get_mut(frame) {
                doc.display_list_valid = false;
            }
            if !self.dirty_frames.contains(&frame) {
                self.dirty_frames.push(frame);
            }
        }
    }

    fn root_origin(&self) -> FrameOrigin {
        if self.local_frame == FrameId::ROOT {
            self.local_origin.clone()
        } else {
            self.root
                .as_ref()
                .map(|root| FrameOrigin::from_url(root.url))
                .unwrap_or(FrameOrigin::Opaque)
        }
    }

    fn frame_origin(&self, frame: FrameId) -> Option<FrameOrigin> {
        if frame == self.local_frame {
            return Some(self.local_origin.clone());
        }
        if frame == FrameId::ROOT {
            return Some(self.root_origin());
        }
        self.frames.get(frame).map(|doc| doc.origin.clone())
    }

    fn frame_parent(&self, frame: FrameId) -> i32 {
        if frame == self.local_frame {
            return self.local_parent.map_or(-1, |parent| parent.raw() as i32);
        }
        if frame == FrameId::ROOT {
            return -1;
        }
        self.frames
            .get(frame)
            .map(|doc| doc.parent.unwrap_or(FrameId::ROOT).raw() as i32)
            .unwrap_or(-1)
    }

    fn frame_children(&self, frame: FrameId) -> Vec<FrameId> {
        if frame == self.local_frame {
            if let Some(order) = self.local_child_order.as_deref() {
                return order.to_vec();
            }
            if frame == FrameId::ROOT {
                return self.frames.root_children().to_vec();
            }
            return self
                .frames
                .get(frame)
                .map(|doc| doc.child_order.clone())
                .unwrap_or_default();
        }
        if frame == FrameId::ROOT {
            return self.frames.root_children().to_vec();
        }
        self.frames
            .get(frame)
            .map(|doc| doc.child_order.clone())
            .unwrap_or_default()
    }

    fn frame_name(&self, frame: FrameId) -> String {
        if frame == self.local_frame {
            return self.local_name.clone();
        }
        if frame == FrameId::ROOT {
            return String::new();
        }
        self.frames
            .get(frame)
            .map(|doc| doc.name.clone())
            .unwrap_or_default()
    }

    fn frame_url(&self, frame: FrameId) -> String {
        if frame == self.local_frame {
            return self.local_url.clone();
        }
        if frame == FrameId::ROOT {
            return self
                .root
                .as_ref()
                .map(|root| root.url.to_string())
                .unwrap_or_else(|| self.local_url.clone());
        }
        self.frames
            .get(frame)
            .map(|doc| doc.url.to_string())
            .unwrap_or_else(|| "about:blank".to_string())
    }

    fn frame_base_url(&self, frame: FrameId) -> Option<Url> {
        if frame == self.local_frame {
            return self.local_url.parse::<Url>().ok();
        }
        if frame == FrameId::ROOT {
            return self.root.as_ref().map(|root| root.base_url.clone());
        }
        self.frames.get(frame).map(|doc| doc.base_url.clone())
    }

    fn frame_title(&self, frame: FrameId) -> String {
        if frame == self.local_frame {
            return self.local_title.clone();
        }
        if frame == FrameId::ROOT {
            return self
                .root
                .as_ref()
                .map(|root| crate::load::extract_title(root.dom))
                .unwrap_or_default();
        }
        self.frames
            .get(frame)
            .map(|doc| doc.title.clone())
            .unwrap_or_default()
    }

    fn frame_owner(&self, frame: FrameId) -> Option<(FrameId, NodeId)> {
        if frame == self.local_frame {
            let owner = self.local_owner?;
            let parent = self.local_parent.unwrap_or(FrameId::ROOT);
            return Some((parent, owner));
        }
        if frame == FrameId::ROOT {
            return None;
        }
        let doc = self.frames.get(frame)?;
        let owner = doc.owner_node?;
        Some((doc.parent.unwrap_or(FrameId::ROOT), owner))
    }

    fn frame_for_owner(&self, parent: FrameId, owner: NodeId) -> Option<FrameId> {
        if parent == self.local_frame {
            if let Some(children) = self.local_children.as_deref() {
                return children.get(&owner).copied();
            }
            if parent == FrameId::ROOT {
                return self.frames.root_children_by_node().get(&owner).copied();
            }
            return self.frames.child_for_owner(parent, owner);
        }
        if parent == FrameId::ROOT {
            return self.frames.root_children_by_node().get(&owner).copied();
        }
        self.frames.child_for_owner(parent, owner)
    }

    fn frame_child_by_name(&self, parent: FrameId, name: &str) -> Option<FrameId> {
        if name.is_empty() {
            return None;
        }
        self.frame_children(parent)
            .into_iter()
            .find(|id| self.frame_name(*id) == name)
    }

    fn with_parts<R>(
        &mut self,
        frame: FrameId,
        f: impl FnOnce(&mut DocParts<'_>) -> (R, bool),
    ) -> Option<R> {
        if frame == self.local_frame {
            return None;
        }
        let (result, mutated) = if frame == FrameId::ROOT {
            let root = self.root.as_mut()?;
            let mut parts = DocParts {
                dom: root.dom,
                layout: root.layout,
                styles: root.styles,
                inner_scroll: root.inner_scroll,
                title: root.title,
                focused: root.focused,
                scroll: root.scroll,
            };
            f(&mut parts)
        } else {
            let doc = self.frames.get_mut(frame)?;
            let FrameDocument {
                dom,
                layout,
                styles,
                inner_scroll,
                title,
                focused,
                scroll: scroll_ref,
                ..
            } = doc;
            let mut parts = DocParts {
                dom,
                layout,
                styles,
                inner_scroll,
                title,
                focused: *focused,
                scroll: *scroll_ref,
            };
            f(&mut parts)
        };
        if mutated {
            self.mark_dirty(frame);
        }
        Some(result)
    }
}

fn namespace_from_str(namespace: &str) -> Namespace {
    match namespace {
        "http://www.w3.org/2000/svg" => Namespace::Svg,
        "http://www.w3.org/1998/Math/MathML" => Namespace::MathMl,
        "http://www.w3.org/1999/xhtml" | "" => Namespace::Html,
        _ => Namespace::Xml,
    }
}

fn resolve_against(base: &Url, raw: &str) -> Option<Url> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    if let Ok(abs) = Url::parse(raw) {
        return Some(abs);
    }
    base.join(raw).ok()
}

fn same_origin(a: &Url, b: &Url) -> bool {
    match (origin_of(a), origin_of(b)) {
        (Some(left), Some(right)) => left == right,
        (None, None) => a.scheme() == b.scheme(),
        _ => false,
    }
}

fn style_declarations(style: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for declaration in style.split(';') {
        let Some((name, value)) = declaration.split_once(':') else {
            continue;
        };
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        out.push((name.to_string(), value.trim().to_string()));
    }
    out
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn parse_http_method(raw: &str) -> Option<HttpMethod> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "GET" => Some(HttpMethod::Get),
        "HEAD" => Some(HttpMethod::Head),
        "POST" => Some(HttpMethod::Post),
        "PUT" => Some(HttpMethod::Put),
        "DELETE" => Some(HttpMethod::Delete),
        "PATCH" => Some(HttpMethod::Patch),
        "OPTIONS" => Some(HttpMethod::Options),
        _ => None,
    }
}

fn parse_redirect_mode(mode: &str) -> RedirectMode {
    match mode.trim().to_ascii_lowercase().as_str() {
        "manual" => RedirectMode::Manual,
        "error" => RedirectMode::Error,
        _ => RedirectMode::Follow,
    }
}

fn parse_cors_mode(raw: &str) -> CorsMode {
    match raw.trim().to_ascii_lowercase().as_str() {
        "no-cors" => CorsMode::NoCors,
        "same-origin" => CorsMode::SameOrigin,
        _ => CorsMode::Cors,
    }
}

fn parse_credentials_mode(raw: &str) -> CredentialsMode {
    match raw.trim().to_ascii_lowercase().as_str() {
        "omit" => CredentialsMode::Omit,
        "include" => CredentialsMode::Include,
        _ => CredentialsMode::SameOrigin,
    }
}

fn status_text_for(status: u16) -> &'static str {
    match status {
        100 => "Continue",
        101 => "Switching Protocols",
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        206 => "Partial Content",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        410 => "Gone",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        422 => "Unprocessable Entity",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "",
    }
}

fn format_number(value: f32) -> String {
    if !value.is_finite() {
        return "0".to_string();
    }
    if (value - value.round()).abs() < 0.0005 {
        return format!("{}", value.round() as i64);
    }
    let text = format!("{value:.4}");
    let trimmed = text.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-" {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

fn format_corner_radii(radii: browser_common::CornerRadii) -> String {
    if (radii.x - radii.y).abs() <= 0.01 {
        format!("{}px", format_number(radii.x))
    } else {
        format!("{}px {}px", format_number(radii.x), format_number(radii.y))
    }
}

fn format_border_radius(radii: browser_common::BorderRadii) -> String {
    let corners = [
        radii.top_left,
        radii.top_right,
        radii.bottom_right,
        radii.bottom_left,
    ];
    let first = corners[0];
    if corners
        .iter()
        .all(|corner| corner.x == first.x && corner.y == first.y)
    {
        return format_corner_radii(first);
    }
    corners
        .iter()
        .map(|corner| format_corner_radii(*corner))
        .collect::<Vec<_>>()
        .join(" ")
}

fn format_edge_px(edges: EdgeSizes) -> String {
    let top = format_number(edges.top);
    let right = format_number(edges.right);
    let bottom = format_number(edges.bottom);
    let left = format_number(edges.left);
    if top == right && top == bottom && top == left {
        format!("{top}px")
    } else if top == bottom && right == left {
        format!("{top}px {right}px")
    } else if right == left {
        format!("{top}px {right}px {bottom}px")
    } else {
        format!("{top}px {right}px {bottom}px {left}px")
    }
}

fn format_edge_color(edges: EdgeColors) -> String {
    let top = format_color(edges.top);
    let right = format_color(edges.right);
    let bottom = format_color(edges.bottom);
    let left = format_color(edges.left);
    if top == right && top == bottom && top == left {
        top
    } else if top == bottom && right == left {
        format!("{top} {right}")
    } else if right == left {
        format!("{top} {right} {bottom}")
    } else {
        format!("{top} {right} {bottom} {left}")
    }
}

fn border_style_name(style: browser_css::BorderStyle) -> &'static str {
    match style {
        browser_css::BorderStyle::None => "none",
        browser_css::BorderStyle::Hidden => "hidden",
        browser_css::BorderStyle::Solid => "solid",
        browser_css::BorderStyle::Dashed => "dashed",
        browser_css::BorderStyle::Dotted => "dotted",
        browser_css::BorderStyle::Double => "double",
        browser_css::BorderStyle::Groove => "groove",
        browser_css::BorderStyle::Ridge => "ridge",
        browser_css::BorderStyle::Inset => "inset",
        browser_css::BorderStyle::Outset => "outset",
    }
}

fn format_edge_style(edges: EdgeStyles) -> String {
    let top = border_style_name(edges.top);
    let right = border_style_name(edges.right);
    let bottom = border_style_name(edges.bottom);
    let left = border_style_name(edges.left);
    if top == right && top == bottom && top == left {
        top.to_string()
    } else if top == bottom && right == left {
        format!("{top} {right}")
    } else if right == left {
        format!("{top} {right} {bottom}")
    } else {
        format!("{top} {right} {bottom} {left}")
    }
}

fn format_color(color: Color) -> String {
    if color.a == 255 {
        format!("rgb({}, {}, {})", color.r, color.g, color.b)
    } else {
        let alpha = f32::from(color.a) / 255.0;
        format!(
            "rgba({}, {}, {}, {})",
            color.r,
            color.g,
            color.b,
            format_number(alpha)
        )
    }
}

fn format_length(value: &LengthValue) -> Option<String> {
    match value {
        LengthValue::Auto => Some("auto".to_string()),
        LengthValue::Px(px) => Some(format!("{}px", format_number(*px))),
        LengthValue::Percent(percent) => Some(format!("{}%", format_number(*percent))),
        LengthValue::Calc(calc) => Some(format!(
            "calc({}px + {}%)",
            format_number(calc.px),
            format_number(calc.percent)
        )),
        LengthValue::Keyword(keyword) => Some(keyword.clone()),
        LengthValue::Math(_) => None,
    }
}

fn format_edge_lengths(edges: &EdgeLengths) -> String {
    let top = format_length(&edges.top).unwrap_or_else(|| "auto".to_string());
    let right = format_length(&edges.right).unwrap_or_else(|| "auto".to_string());
    let bottom = format_length(&edges.bottom).unwrap_or_else(|| "auto".to_string());
    let left = format_length(&edges.left).unwrap_or_else(|| "auto".to_string());
    if top == right && top == bottom && top == left {
        top
    } else if top == bottom && right == left {
        format!("{top} {right}")
    } else if right == left {
        format!("{top} {right} {bottom}")
    } else {
        format!("{top} {right} {bottom} {left}")
    }
}

fn format_edge_lengths_px(edges: &EdgeLengths) -> String {
    format_edge_lengths(edges)
}

fn float_name(value: Float) -> &'static str {
    match value {
        Float::None => "none",
        Float::Left => "left",
        Float::Right => "right",
    }
}

fn clear_name(value: Clear) -> &'static str {
    match value {
        Clear::None => "none",
        Clear::Left => "left",
        Clear::Right => "right",
        Clear::Both => "both",
    }
}

fn align_self_name(value: AlignSelf) -> &'static str {
    match value {
        AlignSelf::Auto => "auto",
        AlignSelf::Stretch => "stretch",
        AlignSelf::FlexStart => "flex-start",
        AlignSelf::FlexEnd => "flex-end",
        AlignSelf::Center => "center",
        AlignSelf::Baseline => "baseline",
        AlignSelf::Start => "start",
        AlignSelf::End => "end",
    }
}

fn align_content_name(value: AlignContent) -> &'static str {
    match value {
        AlignContent::Stretch => "stretch",
        AlignContent::FlexStart => "flex-start",
        AlignContent::FlexEnd => "flex-end",
        AlignContent::Center => "center",
        AlignContent::SpaceBetween => "space-between",
        AlignContent::SpaceAround => "space-around",
        AlignContent::SpaceEvenly => "space-evenly",
        AlignContent::Start => "start",
        AlignContent::End => "end",
    }
}

fn grid_auto_flow_name(value: GridAutoFlow) -> &'static str {
    match value {
        GridAutoFlow::Row => "row",
        GridAutoFlow::Column => "column",
        GridAutoFlow::RowDense => "row dense",
        GridAutoFlow::ColumnDense => "column dense",
    }
}

fn format_grid_line(line: GridLine) -> String {
    match line {
        GridLine::Auto => "auto".to_string(),
        GridLine::Line(n) => n.to_string(),
        GridLine::Span(n) => format!("span {n}"),
    }
}

fn format_grid_track(track: &GridTrack) -> String {
    match track {
        GridTrack::Px(px) => format!("{}px", format_number(*px)),
        GridTrack::Percent(percent) => format!("{}%", format_number(*percent)),
        GridTrack::Fr(fr) => format!("{}fr", format_number(*fr)),
        GridTrack::Auto => "auto".to_string(),
        GridTrack::MinContent => "min-content".to_string(),
        GridTrack::MaxContent => "max-content".to_string(),
        GridTrack::MinMax(min, max) => {
            format!(
                "minmax({}, {})",
                format_grid_track(min),
                format_grid_track(max)
            )
        }
        GridTrack::Repeat { count, tracks } => {
            let count_text = match count {
                RepeatCount::Count(n) => n.to_string(),
                RepeatCount::AutoFill => "auto-fill".to_string(),
                RepeatCount::AutoFit => "auto-fit".to_string(),
            };
            let tracks_text = tracks
                .iter()
                .map(format_grid_track)
                .collect::<Vec<_>>()
                .join(" ");
            format!("repeat({count_text}, {tracks_text})")
        }
    }
}

fn format_grid_tracks(tracks: &[GridTrack]) -> String {
    if tracks.is_empty() {
        "none".to_string()
    } else {
        tracks
            .iter()
            .map(format_grid_track)
            .collect::<Vec<_>>()
            .join(" ")
    }
}

fn format_grid_areas(areas: &[Vec<Option<String>>]) -> String {
    if areas.is_empty() {
        return "none".to_string();
    }
    areas
        .iter()
        .map(|row| {
            let names = row
                .iter()
                .map(|cell| cell.as_deref().unwrap_or("."))
                .collect::<Vec<_>>()
                .join(" ");
            format!("\"{names}\"")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn format_background_repeat(value: BackgroundRepeat) -> &'static str {
    match value {
        BackgroundRepeat::Repeat => "repeat",
        BackgroundRepeat::RepeatX => "repeat-x",
        BackgroundRepeat::RepeatY => "repeat-y",
        BackgroundRepeat::NoRepeat => "no-repeat",
    }
}

fn format_background_size(value: &BackgroundSize) -> String {
    match value {
        BackgroundSize::Auto => "auto".to_string(),
        BackgroundSize::Cover => "cover".to_string(),
        BackgroundSize::Contain => "contain".to_string(),
        BackgroundSize::Explicit(x, y) => format!(
            "{} {}",
            format_length(x).unwrap_or_else(|| "auto".to_string()),
            format_length(y).unwrap_or_else(|| "auto".to_string())
        ),
    }
}

fn format_background_position(value: &browser_css::BackgroundPosition) -> String {
    format!(
        "{} {}",
        format_length(&value.x).unwrap_or_else(|| "0%".to_string()),
        format_length(&value.y).unwrap_or_else(|| "0%".to_string())
    )
}

fn format_transform(functions: &[TransformFunction]) -> String {
    if functions.is_empty() {
        return "none".to_string();
    }
    functions
        .iter()
        .map(|function| match function {
            TransformFunction::TranslateX(x) => format!(
                "translateX({})",
                format_length(x).unwrap_or_else(|| "0px".to_string())
            ),
            TransformFunction::TranslateY(y) => format!(
                "translateY({})",
                format_length(y).unwrap_or_else(|| "0px".to_string())
            ),
            TransformFunction::Translate(x, y) => format!(
                "translate({}, {})",
                format_length(x).unwrap_or_else(|| "0px".to_string()),
                format_length(y).unwrap_or_else(|| "0px".to_string())
            ),
            TransformFunction::Scale(x, y) => {
                format!("scale({}, {})", format_number(*x), format_number(*y))
            }
            TransformFunction::Rotate(radians) => {
                format!("rotate({}deg)", format_number(radians.to_degrees()))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn format_transform_origin(origin: &TransformOrigin) -> String {
    format!(
        "{} {}",
        format_length(&origin.x).unwrap_or_else(|| "50%".to_string()),
        format_length(&origin.y).unwrap_or_else(|| "50%".to_string())
    )
}

fn format_box_shadows(shadows: &[browser_css::BoxShadow]) -> String {
    if shadows.is_empty() {
        return "none".to_string();
    }
    shadows
        .iter()
        .map(|shadow| {
            let inset = if shadow.inset { "inset " } else { "" };
            format!(
                "{inset}{}px {}px {}px {}px {}",
                format_number(shadow.offset_x),
                format_number(shadow.offset_y),
                format_number(shadow.blur),
                format_number(shadow.spread),
                format_color(shadow.color)
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn format_content(content: &Content) -> String {
    match content {
        Content::Normal => "normal".to_string(),
        Content::None => "none".to_string(),
        Content::Text(text) => format!("\"{}\"", text.replace('"', "\\\"")),
        Content::Attr(name) => format!("attr({name})"),
        Content::Parts(items) => items
            .iter()
            .map(|item| match item {
                ContentItem::Text(text) => format!("\"{}\"", text.replace('"', "\\\"")),
                ContentItem::Attr(name) => format!("attr({name})"),
            })
            .collect::<Vec<_>>()
            .join(" "),
    }
}

fn list_style_type_name(value: ListStyleType) -> &'static str {
    match value {
        ListStyleType::Disc => "disc",
        ListStyleType::Circle => "circle",
        ListStyleType::Square => "square",
        ListStyleType::Decimal => "decimal",
        ListStyleType::LowerAlpha => "lower-alpha",
        ListStyleType::UpperAlpha => "upper-alpha",
        ListStyleType::LowerRoman => "lower-roman",
        ListStyleType::UpperRoman => "upper-roman",
        ListStyleType::None => "none",
    }
}

fn vertical_align_name(value: VerticalAlign) -> String {
    match value {
        VerticalAlign::Baseline => "baseline".to_string(),
        VerticalAlign::Top => "top".to_string(),
        VerticalAlign::Middle => "middle".to_string(),
        VerticalAlign::Bottom => "bottom".to_string(),
        VerticalAlign::TextTop => "text-top".to_string(),
        VerticalAlign::TextBottom => "text-bottom".to_string(),
        VerticalAlign::Sub => "sub".to_string(),
        VerticalAlign::Super => "super".to_string(),
        VerticalAlign::Length(px) => format!("{}px", format_number(px)),
    }
}

fn table_layout_name(value: TableLayout) -> &'static str {
    match value {
        TableLayout::Auto => "auto",
        TableLayout::Fixed => "fixed",
    }
}

fn border_collapse_name(value: BorderCollapse) -> &'static str {
    match value {
        BorderCollapse::Separate => "separate",
        BorderCollapse::Collapse => "collapse",
    }
}

fn object_fit_name(value: ObjectFit) -> &'static str {
    match value {
        ObjectFit::Fill => "fill",
        ObjectFit::Contain => "contain",
        ObjectFit::Cover => "cover",
        ObjectFit::None => "none",
        ObjectFit::ScaleDown => "scale-down",
    }
}

fn text_overflow_name(value: TextOverflow) -> &'static str {
    match value {
        TextOverflow::Clip => "clip",
        TextOverflow::Ellipsis => "ellipsis",
    }
}

fn container_type_name(value: ContainerType) -> &'static str {
    match value {
        ContainerType::Normal => "normal",
        ContainerType::InlineSize => "inline-size",
        ContainerType::Size => "size",
    }
}

fn format_border_side(width: f32, style: BorderStyle, color: Color) -> String {
    format!(
        "{}px {} {}",
        format_number(width),
        border_style_name(style),
        format_color(color)
    )
}

fn format_tokens(tokens: &[Token]) -> String {
    let mut out = String::new();
    for token in tokens {
        match token {
            Token::Ident(value) => out.push_str(value),
            Token::Function(name) => {
                out.push_str(name);
                out.push('(');
            }
            Token::AtKeyword(name) => {
                out.push('@');
                out.push_str(name);
            }
            Token::Hash(value) => {
                out.push('#');
                out.push_str(value);
            }
            Token::String(value) => {
                out.push('"');
                out.push_str(value);
                out.push('"');
            }
            Token::Url(value) => {
                out.push_str("url(");
                out.push_str(value);
                out.push(')');
            }
            Token::Number(value) => out.push_str(&format_number(*value)),
            Token::Percentage(value) => {
                out.push_str(&format_number(*value));
                out.push('%');
            }
            Token::Dimension(value, unit) => {
                out.push_str(&format_number(*value));
                out.push_str(unit);
            }
            Token::Delim(ch) => out.push(*ch),
            Token::Whitespace => out.push(' '),
            Token::Colon => out.push(':'),
            Token::Semicolon => out.push(';'),
            Token::Comma => out.push(','),
            Token::LBracket => out.push('['),
            Token::RBracket => out.push(']'),
            Token::LParen => out.push('('),
            Token::RParen => out.push(')'),
            Token::LBrace => out.push('{'),
            Token::RBrace => out.push('}'),
            Token::Cdo | Token::Cdc | Token::Eof => {}
        }
    }
    out.trim().to_string()
}

fn display_name(display: Display) -> &'static str {
    match display {
        Display::Block => "block",
        Display::Inline => "inline",
        Display::InlineBlock => "inline-block",
        Display::Flex => "flex",
        Display::InlineFlex => "inline-flex",
        Display::Grid => "grid",
        Display::InlineGrid => "inline-grid",
        Display::None => "none",
        Display::ListItem => "list-item",
        Display::Table => "table",
        Display::InlineTable => "inline-table",
        Display::TableRow => "table-row",
        Display::TableRowGroup => "table-row-group",
        Display::TableHeaderGroup => "table-header-group",
        Display::TableFooterGroup => "table-footer-group",
        Display::TableCell => "table-cell",
        Display::TableColumn => "table-column",
        Display::TableColumnGroup => "table-column-group",
        Display::TableCaption => "table-caption",
        Display::FlowRoot => "flow-root",
        Display::Contents => "contents",
    }
}

fn position_name(position: Position) -> &'static str {
    match position {
        Position::Static => "static",
        Position::Relative => "relative",
        Position::Absolute => "absolute",
        Position::Fixed => "fixed",
        Position::Sticky => "sticky",
    }
}

fn visibility_name(visibility: Visibility) -> &'static str {
    match visibility {
        Visibility::Visible => "visible",
        Visibility::Hidden => "hidden",
        Visibility::Collapse => "collapse",
    }
}

fn overflow_name(overflow: Overflow) -> &'static str {
    match overflow {
        Overflow::Visible => "visible",
        Overflow::Hidden => "hidden",
        Overflow::Scroll => "scroll",
        Overflow::Clip => "clip",
        Overflow::Auto => "auto",
    }
}

fn flex_direction_name(direction: FlexDirection) -> &'static str {
    match direction {
        FlexDirection::Row => "row",
        FlexDirection::RowReverse => "row-reverse",
        FlexDirection::Column => "column",
        FlexDirection::ColumnReverse => "column-reverse",
    }
}

fn flex_wrap_name(wrap: FlexWrap) -> &'static str {
    match wrap {
        FlexWrap::Nowrap => "nowrap",
        FlexWrap::Wrap => "wrap",
        FlexWrap::WrapReverse => "wrap-reverse",
    }
}

fn justify_content_name(value: JustifyContent) -> &'static str {
    match value {
        JustifyContent::FlexStart => "flex-start",
        JustifyContent::FlexEnd => "flex-end",
        JustifyContent::Center => "center",
        JustifyContent::SpaceBetween => "space-between",
        JustifyContent::SpaceAround => "space-around",
        JustifyContent::SpaceEvenly => "space-evenly",
        JustifyContent::Start => "start",
        JustifyContent::End => "end",
        JustifyContent::Left => "left",
        JustifyContent::Right => "right",
    }
}

fn align_items_name(value: AlignItems) -> &'static str {
    match value {
        AlignItems::Stretch => "stretch",
        AlignItems::FlexStart => "flex-start",
        AlignItems::FlexEnd => "flex-end",
        AlignItems::Center => "center",
        AlignItems::Baseline => "baseline",
        AlignItems::Start => "start",
        AlignItems::End => "end",
        AlignItems::SelfStart => "self-start",
        AlignItems::SelfEnd => "self-end",
    }
}

fn box_sizing_name(value: BoxSizing) -> &'static str {
    match value {
        BoxSizing::ContentBox => "content-box",
        BoxSizing::BorderBox => "border-box",
    }
}

fn font_style_name(value: FontStyle) -> &'static str {
    match value {
        FontStyle::Normal => "normal",
        FontStyle::Italic => "italic",
        FontStyle::Oblique => "oblique",
    }
}

fn text_align_name(value: TextAlign) -> &'static str {
    match value {
        TextAlign::Start => "start",
        TextAlign::End => "end",
        TextAlign::Left => "left",
        TextAlign::Right => "right",
        TextAlign::Center => "center",
        TextAlign::WebkitCenter => "-webkit-center",
        TextAlign::Justify => "justify",
    }
}

fn text_transform_name(value: TextTransform) -> &'static str {
    match value {
        TextTransform::None => "none",
        TextTransform::Uppercase => "uppercase",
        TextTransform::Lowercase => "lowercase",
        TextTransform::Capitalize => "capitalize",
    }
}

fn white_space_name(value: WhiteSpace) -> &'static str {
    match value {
        WhiteSpace::Normal => "normal",
        WhiteSpace::Nowrap => "nowrap",
        WhiteSpace::Pre => "pre",
        WhiteSpace::PreWrap => "pre-wrap",
        WhiteSpace::PreLine => "pre-line",
        WhiteSpace::BreakSpaces => "break-spaces",
    }
}

fn cursor_name(value: Cursor) -> &'static str {
    match value {
        Cursor::Auto => "auto",
        Cursor::Default => "default",
        Cursor::Pointer => "pointer",
        Cursor::Text => "text",
        Cursor::Move => "move",
        Cursor::Wait => "wait",
        Cursor::Help => "help",
        Cursor::Crosshair => "crosshair",
        Cursor::NotAllowed => "not-allowed",
        Cursor::Grab => "grab",
        Cursor::Grabbing => "grabbing",
        Cursor::Progress => "progress",
        Cursor::VerticalText => "vertical-text",
    }
}

fn computed_style_value_for(
    style: &ComputedStyle,
    layout_rect: Option<Rect>,
    property: &str,
) -> Option<String> {
    let prop = property.trim().to_ascii_lowercase();
    let box_model = &style.box_model;
    match prop.as_str() {
        "display" => Some(display_name(box_model.display).to_string()),
        "position" => Some(position_name(box_model.position).to_string()),
        "float" => Some(float_name(box_model.float).to_string()),
        "clear" => Some(clear_name(box_model.clear).to_string()),
        "visibility" => Some(visibility_name(style.inherited.visibility).to_string()),
        "overflow" => {
            let x = overflow_name(box_model.overflow_x);
            let y = overflow_name(box_model.overflow_y);
            Some(if x == y {
                x.to_string()
            } else {
                format!("{x} {y}")
            })
        }
        "overflow-x" => Some(overflow_name(box_model.overflow_x).to_string()),
        "overflow-y" => Some(overflow_name(box_model.overflow_y).to_string()),
        "flex-direction" => Some(flex_direction_name(style.flex.direction).to_string()),
        "flex-wrap" => Some(flex_wrap_name(style.flex.wrap).to_string()),
        "flex-flow" => Some(format!(
            "{} {}",
            flex_direction_name(style.flex.direction),
            flex_wrap_name(style.flex.wrap)
        )),
        "flex" => Some(format!(
            "{} {} {}",
            format_number(style.flex.grow),
            format_number(style.flex.shrink),
            format_length(&style.flex.basis).unwrap_or_else(|| "auto".to_string())
        )),
        "justify-content" => Some(justify_content_name(style.flex.justify_content).to_string()),
        "align-items" => Some(align_items_name(style.flex.align_items).to_string()),
        "align-self" => Some(align_self_name(style.flex.align_self).to_string()),
        "align-content" => Some(align_content_name(style.flex.align_content).to_string()),
        "flex-grow" => Some(format_number(style.flex.grow)),
        "flex-shrink" => Some(format_number(style.flex.shrink)),
        "flex-basis" => format_length(&style.flex.basis),
        "order" => Some(style.flex.order.to_string()),
        "row-gap" => format_length(&style.flex.row_gap),
        "column-gap" => format_length(&style.flex.column_gap),
        "gap" => {
            let row = format_length(&style.flex.row_gap).unwrap_or_else(|| "0px".to_string());
            let column = format_length(&style.flex.column_gap).unwrap_or_else(|| "0px".to_string());
            Some(if row == column {
                row
            } else {
                format!("{row} {column}")
            })
        }
        "grid-template-columns" => Some(format_grid_tracks(&style.grid.template_columns)),
        "grid-template-rows" => Some(format_grid_tracks(&style.grid.template_rows)),
        "grid-template-areas" => Some(format_grid_areas(&style.grid.template_areas)),
        "grid-template" => {
            let rows = format_grid_tracks(&style.grid.template_rows);
            let columns = format_grid_tracks(&style.grid.template_columns);
            let areas = format_grid_areas(&style.grid.template_areas);
            Some(if areas != "none" {
                format!("{areas} / {rows} / {columns}")
            } else {
                format!("{rows} / {columns}")
            })
        }
        "grid-auto-flow" => Some(grid_auto_flow_name(style.grid.auto_flow).to_string()),
        "grid-auto-rows" | "grid-auto-columns" => Some("auto".to_string()),
        "grid-area" => Some(style.grid.area.clone().unwrap_or_else(|| {
            let parts = [
                format_grid_line(style.grid.row_start.unwrap_or(GridLine::Auto)),
                format_grid_line(style.grid.column_start.unwrap_or(GridLine::Auto)),
                format_grid_line(style.grid.row_end.unwrap_or(GridLine::Auto)),
                format_grid_line(style.grid.column_end.unwrap_or(GridLine::Auto)),
            ];
            parts.join(" / ")
        })),
        "grid-row-start" => Some(format_grid_line(
            style.grid.row_start.unwrap_or(GridLine::Auto),
        )),
        "grid-row-end" => Some(format_grid_line(
            style.grid.row_end.unwrap_or(GridLine::Auto),
        )),
        "grid-column-start" => Some(format_grid_line(
            style.grid.column_start.unwrap_or(GridLine::Auto),
        )),
        "grid-column-end" => Some(format_grid_line(
            style.grid.column_end.unwrap_or(GridLine::Auto),
        )),
        "grid-row" => Some(format!(
            "{} / {}",
            format_grid_line(style.grid.row_start.unwrap_or(GridLine::Auto)),
            format_grid_line(style.grid.row_end.unwrap_or(GridLine::Auto))
        )),
        "grid-column" => Some(format!(
            "{} / {}",
            format_grid_line(style.grid.column_start.unwrap_or(GridLine::Auto)),
            format_grid_line(style.grid.column_end.unwrap_or(GridLine::Auto))
        )),
        "z-index" => Some(
            box_model
                .z_index
                .map_or_else(|| "auto".to_string(), |value| value.to_string()),
        ),
        "opacity" => Some(format_number(box_model.opacity)),
        "color" => Some(format_color(style.inherited.color)),
        "background-color" => Some(format_color(box_model.background_color)),
        "background" => Some(format!(
            "{} {} {} {} / {}",
            format_color(box_model.background_color),
            box_model
                .background_image
                .clone()
                .unwrap_or_else(|| "none".to_string()),
            format_background_repeat(box_model.background_repeat),
            format_background_position(&box_model.background_position),
            format_background_size(&box_model.background_size)
        )),
        "background-image" => Some(
            box_model
                .background_image
                .clone()
                .unwrap_or_else(|| "none".to_string()),
        ),
        "background-repeat" => {
            Some(format_background_repeat(box_model.background_repeat).to_string())
        }
        "background-size" => Some(format_background_size(&box_model.background_size)),
        "background-position" => Some(format_background_position(&box_model.background_position)),
        "border-radius" => Some(format_border_radius(box_model.border_radius)),
        "border-top-left-radius" => Some(format_corner_radii(box_model.border_radius.top_left)),
        "border-top-right-radius" => Some(format_corner_radii(box_model.border_radius.top_right)),
        "border-bottom-right-radius" => {
            Some(format_corner_radii(box_model.border_radius.bottom_right))
        }
        "border-bottom-left-radius" => {
            Some(format_corner_radii(box_model.border_radius.bottom_left))
        }
        "border-top-width" => Some(format!("{}px", format_number(box_model.border_width.top))),
        "border-right-width" => Some(format!("{}px", format_number(box_model.border_width.right))),
        "border-bottom-width" => Some(format!(
            "{}px",
            format_number(box_model.border_width.bottom)
        )),
        "border-left-width" => Some(format!("{}px", format_number(box_model.border_width.left))),
        "border-width" => Some(format_edge_px(box_model.border_width)),
        "border-top-color" => Some(format_color(box_model.border_color.top)),
        "border-right-color" => Some(format_color(box_model.border_color.right)),
        "border-bottom-color" => Some(format_color(box_model.border_color.bottom)),
        "border-left-color" => Some(format_color(box_model.border_color.left)),
        "border-color" => Some(format_edge_color(box_model.border_color)),
        "border-top-style" => Some(border_style_name(box_model.border_style.top).to_string()),
        "border-right-style" => Some(border_style_name(box_model.border_style.right).to_string()),
        "border-bottom-style" => Some(border_style_name(box_model.border_style.bottom).to_string()),
        "border-left-style" => Some(border_style_name(box_model.border_style.left).to_string()),
        "border-style" => Some(format_edge_style(box_model.border_style)),
        "border-top" => Some(format_border_side(
            box_model.border_width.top,
            box_model.border_style.top,
            box_model.border_color.top,
        )),
        "border-right" => Some(format_border_side(
            box_model.border_width.right,
            box_model.border_style.right,
            box_model.border_color.right,
        )),
        "border-bottom" => Some(format_border_side(
            box_model.border_width.bottom,
            box_model.border_style.bottom,
            box_model.border_color.bottom,
        )),
        "border-left" => Some(format_border_side(
            box_model.border_width.left,
            box_model.border_style.left,
            box_model.border_color.left,
        )),
        "border" => Some(format_border_side(
            box_model.border_width.top,
            box_model.border_style.top,
            box_model.border_color.top,
        )),
        "inset" => Some(format_edge_lengths(&EdgeLengths {
            top: box_model.top.clone(),
            right: box_model.right.clone(),
            bottom: box_model.bottom.clone(),
            left: box_model.left.clone(),
        })),
        "top" => format_length(&box_model.top),
        "right" => format_length(&box_model.right),
        "bottom" => format_length(&box_model.bottom),
        "left" => format_length(&box_model.left),
        "margin" => Some(format_edge_lengths_px(&box_model.margin)),
        "padding" => Some(format_edge_lengths_px(&box_model.padding)),
        "transform" => Some(format_transform(&box_model.transform)),
        "transform-origin" => Some(format_transform_origin(&box_model.transform_origin)),
        "translate" => Some(match &box_model.translate {
            Some((x, y)) => format!(
                "{} {}",
                format_length(x).unwrap_or_else(|| "0px".to_string()),
                format_length(y).unwrap_or_else(|| "0px".to_string())
            ),
            None => "none".to_string(),
        }),
        "rotate" => Some(match box_model.rotate {
            Some(radians) => format!("{}deg", format_number(radians.to_degrees())),
            None => "none".to_string(),
        }),
        "scale" => Some(match box_model.scale {
            Some((x, y)) => format!("{} {}", format_number(x), format_number(y)),
            None => "none".to_string(),
        }),
        "box-shadow" => Some(format_box_shadows(&box_model.box_shadows)),
        "outline" => Some(format_border_side(
            box_model.outline.width,
            box_model.outline.style,
            box_model.outline.color,
        )),
        "outline-width" => Some(format!("{}px", format_number(box_model.outline.width))),
        "outline-style" => Some(border_style_name(box_model.outline.style).to_string()),
        "outline-color" => Some(format_color(box_model.outline.color)),
        "outline-offset" => Some(format!("{}px", format_number(box_model.outline.offset))),
        "aspect-ratio" => Some(match box_model.aspect_ratio {
            Some(ratio) if ratio.is_finite() && ratio > 0.0 => format_number(ratio),
            _ => "auto".to_string(),
        }),
        "object-fit" => Some(object_fit_name(box_model.object_fit).to_string()),
        "text-overflow" => Some(text_overflow_name(box_model.text_overflow).to_string()),
        "content" => Some(format_content(&box_model.content)),
        "container-type" => Some(container_type_name(box_model.container_type).to_string()),
        "container-name" => Some(if box_model.container_name.is_empty() {
            "none".to_string()
        } else {
            box_model.container_name.join(" ")
        }),
        "list-style-type" => {
            Some(list_style_type_name(style.inherited.list_style_type).to_string())
        }
        "letter-spacing" => Some(format!(
            "{}px",
            format_number(style.inherited.letter_spacing)
        )),
        "word-spacing" => Some(format!("{}px", format_number(style.inherited.word_spacing))),
        "text-indent" => format_length(&style.inherited.text_indent),
        "vertical-align" => Some(vertical_align_name(box_model.vertical_align)),
        "table-layout" => Some(table_layout_name(box_model.table_layout).to_string()),
        "border-collapse" => Some(border_collapse_name(box_model.border_collapse).to_string()),
        "border-spacing" => Some(format!(
            "{}px {}px",
            format_number(box_model.border_spacing.0),
            format_number(box_model.border_spacing.1)
        )),
        "font" => Some(format!(
            "{} {} {}px/{} {}",
            font_style_name(style.inherited.font_style),
            style.inherited.font_weight,
            format_number(style.inherited.font_size),
            match style.inherited.line_height {
                LineHeight::Normal => "normal".to_string(),
                LineHeight::Number(value) => format_number(value),
                LineHeight::Px(value) => format!("{}px", format_number(value)),
            },
            style.inherited.font_family.join(", ")
        )),
        "width" => layout_rect
            .map(|rect| format!("{}px", format_number(rect.width)))
            .or_else(|| format_length(&box_model.width)),
        "height" => layout_rect
            .map(|rect| format!("{}px", format_number(rect.height)))
            .or_else(|| format_length(&box_model.height)),
        "min-width" => format_length(&box_model.min_width),
        "max-width" => format_length(&box_model.max_width),
        "min-height" => format_length(&box_model.min_height),
        "max-height" => format_length(&box_model.max_height),
        "padding-top" => format_length(&box_model.padding.top),
        "padding-right" => format_length(&box_model.padding.right),
        "padding-bottom" => format_length(&box_model.padding.bottom),
        "padding-left" => format_length(&box_model.padding.left),
        "margin-top" => format_length(&box_model.margin.top),
        "margin-right" => format_length(&box_model.margin.right),
        "margin-bottom" => format_length(&box_model.margin.bottom),
        "margin-left" => format_length(&box_model.margin.left),
        "box-sizing" => Some(box_sizing_name(box_model.box_sizing).to_string()),
        "font-size" => Some(format!("{}px", format_number(style.inherited.font_size))),
        "font-weight" => Some(style.inherited.font_weight.to_string()),
        "font-style" => Some(font_style_name(style.inherited.font_style).to_string()),
        "font-family" => Some(style.inherited.font_family.join(", ")),
        "line-height" => Some(match style.inherited.line_height {
            LineHeight::Normal => "normal".to_string(),
            LineHeight::Number(value) => format_number(value),
            LineHeight::Px(value) => format!("{}px", format_number(value)),
        }),
        "text-align" => Some(text_align_name(style.inherited.text_align).to_string()),
        "text-transform" => Some(text_transform_name(style.inherited.text_transform).to_string()),
        "text-decoration" => {
            let decoration = style.inherited.text_decoration;
            if decoration.is_none() {
                Some("none".to_string())
            } else {
                let mut parts = Vec::new();
                if decoration.underline {
                    parts.push("underline");
                }
                if decoration.overline {
                    parts.push("overline");
                }
                if decoration.line_through {
                    parts.push("line-through");
                }
                Some(parts.join(" "))
            }
        }
        "white-space" => Some(white_space_name(style.inherited.white_space).to_string()),
        "cursor" => Some(cursor_name(style.inherited.cursor).to_string()),
        "pointer-events" => Some(
            match style.pointer_events() {
                browser_css::PointerEvents::Auto => "auto",
                browser_css::PointerEvents::None => "none",
            }
            .to_string(),
        ),
        _ if prop.starts_with("--") => style.inherited.custom_props.get(&prop).map(format_tokens),
        _ => None,
    }
}

impl JsHost<'_> {
    /// Materialize a placeholder child browsing context for a newly connected
    /// `<iframe>` / `<frame>` so `contentWindow` / `contentDocument` are
    /// available in the same JS turn as the insertion.
    fn materialize_frame_for_owner(&mut self, parent: FrameId, owner: NodeId) -> Option<FrameId> {
        let JsHost {
            dom,
            base_url,
            security,
            csp,
            viewport,
            prefers_dark,
            world,
            ..
        } = self;
        let prefers_dark = *prefers_dark;
        let world = world.as_mut()?;
        let local_frame = world.local_frame;
        if parent == local_frame {
            let owner_info = PendingFrameOwner::from_dom(dom, owner)?;
            if !dom.is_connected(owner) {
                return None;
            }
            let parent_base = Url::parse(base_url).ok()?;
            let parent_origin = world.local_origin.clone();
            let parent_security = *security;
            let parent_csp = csp.as_ref();
            let parent_viewport = *viewport;
            let parent_sandbox = world.local_sandbox;
            let children = world.local_children.as_deref_mut();
            let order = world.local_child_order.as_deref_mut();
            let local_children = match (children, order) {
                (Some(children), Some(order)) => Some((children, order)),
                _ => None,
            };
            materialize_pending_child_frame(
                world.frames,
                parent,
                &owner_info,
                &parent_base,
                &parent_origin,
                parent_security,
                parent_csp,
                parent_viewport,
                parent_sandbox,
                prefers_dark,
                local_children,
            )
        } else if parent == FrameId::ROOT {
            let (
                owner_info,
                parent_base,
                parent_origin,
                parent_security,
                parent_csp,
                parent_viewport,
            ) = {
                let root = world.root.as_mut()?;
                let owner_info = PendingFrameOwner::from_dom(root.dom, owner)?;
                if !root.dom.is_connected(owner) {
                    return None;
                }
                let parent_origin = FrameOrigin::from_url(root.url);
                if world.local_origin == FrameOrigin::Opaque || parent_origin != world.local_origin
                {
                    return None;
                }
                (
                    owner_info,
                    root.base_url.clone(),
                    parent_origin,
                    root.security,
                    root.csp.cloned(),
                    root.layout.viewport(),
                )
            };
            materialize_pending_child_frame(
                world.frames,
                parent,
                &owner_info,
                &parent_base,
                &parent_origin,
                parent_security,
                parent_csp.as_ref(),
                parent_viewport,
                None,
                prefers_dark,
                None,
            )
        } else {
            let (
                owner_info,
                parent_base,
                parent_origin,
                parent_security,
                parent_csp,
                parent_viewport,
                parent_sandbox,
            ) = {
                let doc = world.frames.get(parent)?;
                if world.local_origin == FrameOrigin::Opaque || doc.origin != world.local_origin {
                    return None;
                }
                let owner_info = PendingFrameOwner::from_dom(&doc.dom, owner)?;
                if !doc.dom.is_connected(owner) {
                    return None;
                }
                (
                    owner_info,
                    doc.base_url.clone(),
                    doc.origin.clone(),
                    doc.security,
                    doc.csp.clone(),
                    doc.viewport,
                    doc.sandbox,
                )
            };
            materialize_pending_child_frame(
                world.frames,
                parent,
                &owner_info,
                &parent_base,
                &parent_origin,
                parent_security,
                parent_csp.as_ref(),
                parent_viewport,
                parent_sandbox,
                prefers_dark,
                None,
            )
        }
    }

    fn is_connected(&self, node: NodeId) -> bool {
        self.dom.is_connected(node)
    }

    fn tag_is(&self, node: NodeId, want: &str) -> bool {
        self.dom
            .tag_name(node)
            .is_some_and(|tag| tag.eq_ignore_ascii_case(want))
    }

    fn max_scroll(&self) -> Point {
        let viewport = self.layout.viewport();
        let content = self.layout.content_size();
        Point::new(
            (content.width - viewport.width).max(0.0),
            (content.height - viewport.height).max(0.0),
        )
    }

    /// Inner scroll translation for `node`, including offsets requested earlier
    /// in the current JS callback that `PageEngine` has not applied yet.
    fn inner_scroll_shift(&self, node: NodeId) -> Point {
        let mut shift = self.layout.node_scroll_shift(node);
        if self.pending_inner_scroll.is_empty() {
            return shift;
        }
        for container in self.layout.scrollable_ancestors(node) {
            if container == node {
                continue;
            }
            let Some(pending) = self.pending_inner_scroll.get(&container) else {
                continue;
            };
            let applied = self.layout.inner_scroll(container);
            shift.x += pending.x - applied.x;
            shift.y += pending.y - applied.y;
        }
        shift
    }

    #[allow(clippy::too_many_arguments)]
    fn fetch_cors(
        &mut self,
        target: Url,
        source: Url,
        method: HttpMethod,
        headers: Vec<(String, String)>,
        body: Option<Vec<u8>>,
        mode: CorsMode,
        credentials: CredentialsMode,
        redirect: &str,
        resource_type: ResourceType,
    ) -> Result<FetchBridgeResponse, String> {
        let is_data = target.scheme() == "data";
        let origin = origin_of(&source).unwrap_or_else(|| "null".to_string());
        let cors = (!is_data).then(|| CorsRequest::new(mode, credentials, origin));
        let mut request = FetchRequest::get(target.clone())
            .with_method(method)
            .with_resource_type(resource_type)
            .with_source_url(source.clone())
            .with_credentials(true)
            .with_redirect_mode(parse_redirect_mode(redirect));
        if let Some(body) = body
            && method.allows_body()
        {
            request = request.with_body(body);
        }
        for (name, value) in headers {
            if name.trim().is_empty() {
                continue;
            }
            request = request.with_header(name, value);
        }
        if let Some(cors) = cors {
            request = request.with_cors(cors);
        }
        if let Some(token) = &self.cancellation {
            request = request.with_cancellation(token.clone());
        }
        match self.net.fetch_blocking(request) {
            Ok(response) => {
                let is_redirect_status = matches!(response.status, 301 | 302 | 303 | 307 | 308);
                let redirected = response.url.as_str() != target.as_str() || is_redirect_status;
                let redirect_mode = redirect.trim().to_ascii_lowercase();
                if redirect_mode == "error" && redirected {
                    return Err("Failed to fetch: redirect blocked by redirect mode".to_string());
                }
                if redirect_mode == "manual" && redirected {
                    return Ok(FetchBridgeResponse {
                        status: 0,
                        status_text: String::new(),
                        url: String::new(),
                        content_type: None,
                        headers: Vec::new(),
                        body: Vec::new(),
                        ok: false,
                        response_type: "opaqueredirect".to_string(),
                        redirected: true,
                    });
                }
                let same_origin = origin_of(&source)
                    .zip(origin_of(&response.url))
                    .is_some_and(|(left, right)| left.eq_ignore_ascii_case(&right));
                let response_type = if is_data {
                    "basic"
                } else if mode == CorsMode::NoCors && !same_origin {
                    "opaque"
                } else if mode == CorsMode::Cors && !same_origin {
                    "cors"
                } else {
                    "basic"
                };
                if response_type == "opaque" {
                    return Ok(FetchBridgeResponse {
                        status: 0,
                        status_text: String::new(),
                        url: String::new(),
                        content_type: None,
                        headers: Vec::new(),
                        body: Vec::new(),
                        ok: false,
                        response_type: response_type.to_string(),
                        redirected,
                    });
                }
                Ok(FetchBridgeResponse {
                    status: response.status,
                    status_text: status_text_for(response.status).to_string(),
                    url: response.url.to_string(),
                    content_type: response.header("content-type").map(str::to_string),
                    headers: response.headers.clone(),
                    body: response.body,
                    ok: (200..300).contains(&response.status),
                    response_type: response_type.to_string(),
                    redirected,
                })
            }
            Err(NetError::Cors(message)) => {
                if message.to_ascii_lowercase().contains("cors") {
                    Err(message)
                } else {
                    Err(format!("blocked by CORS policy: {message}"))
                }
            }
            Err(error) => Err(error.to_string()),
        }
    }

    /// Records `<script>`/`<img>` nodes that just became connected (or whose
    /// subtree was inserted) so the engine can execute/fetch them after the
    /// current JS turn returns without re-entering the JS engine.
    fn note_dynamic_nodes(&mut self, root: NodeId) {
        if !self.is_connected(root) || self.dom.node(root).is_none() {
            return;
        }
        let mut scripts = Vec::new();
        let mut images = Vec::new();
        let mut stylesheets = Vec::new();
        let mut media = Vec::new();
        let mut stack = vec![root];
        let mut guard = 0usize;
        while let Some(node) = stack.pop() {
            if guard >= 200_000 {
                break;
            }
            guard += 1;
            if self.tag_is(node, "script") {
                scripts.push(node);
            } else if self.tag_is(node, "link") && self.link_is_stylesheet(node) {
                stylesheets.push(node);
            } else if self.tag_is(node, "img")
                || self.tag_is(node, "svg")
                || self.tag_is(node, "canvas")
            {
                images.push(node);
            } else if self.tag_is(node, "video") || self.tag_is(node, "audio") {
                media.push(node);
            }
            if let Some(shadow) = self.dom.shadow_root(node) {
                stack.push(shadow);
            }
            for child in self.dom.child_ids(node) {
                stack.push(child);
            }
        }
        self.dynamic_scripts.extend(scripts);
        self.dynamic_images.extend(images);
        self.dynamic_stylesheets.extend(stylesheets);
        self.dynamic_media.extend(media);
    }

    fn link_is_stylesheet(&self, node: NodeId) -> bool {
        self.dom.get_attribute(node, "rel").is_some_and(|rel| {
            rel.split_whitespace()
                .any(|part| part.eq_ignore_ascii_case("stylesheet"))
        })
    }

    /// Queue media parents/children affected by a DOM relationship change
    /// (for example a `<source>` appended to a `<video>`).
    fn note_media_relationship(&mut self, parent: NodeId, child: NodeId) {
        if self.tag_is(child, "source")
            && (self.tag_is(parent, "video") || self.tag_is(parent, "audio"))
        {
            self.dynamic_media.push(parent);
        }
        if self.tag_is(child, "video") || self.tag_is(child, "audio") {
            self.dynamic_media.push(child);
        }
    }

    /// Keep the DOM `<title>` element in sync with `document.title` so that
    /// `document.title` reads, `--dump-dom` and serialization reflect script
    /// updates. Creates `<head>`/`<html>` wrappers when missing.
    fn sync_title_element(&mut self, title: &str) {
        let mut existing_title = None;
        for node in self.dom.descendants(NodeId::ROOT) {
            if self
                .dom
                .tag_name(node)
                .is_some_and(|tag| tag.eq_ignore_ascii_case("title"))
            {
                existing_title = Some(node);
                break;
            }
        }
        let title_node = match existing_title {
            Some(node) => node,
            None => {
                let mut head = None;
                let mut html = None;
                for node in self.dom.descendants(NodeId::ROOT) {
                    let Some(tag) = self.dom.tag_name(node) else {
                        continue;
                    };
                    if head.is_none() && tag.eq_ignore_ascii_case("head") {
                        head = Some(node);
                    }
                    if html.is_none() && tag.eq_ignore_ascii_case("html") {
                        html = Some(node);
                    }
                }
                let head = match head {
                    Some(head) => head,
                    None => {
                        let new_head = self.dom.create_element("head");
                        match html {
                            Some(html) => self.dom.append_child(html, new_head),
                            None => {
                                let new_html = self.dom.create_element("html");
                                self.dom.append_child(NodeId::ROOT, new_html);
                                self.dom.append_child(new_html, new_head);
                            }
                        }
                        new_head
                    }
                };
                let new_title = self.dom.create_element("title");
                self.dom.append_child(head, new_title);
                new_title
            }
        };
        for child in self.dom.child_ids(title_node) {
            self.dom.destroy_subtree(child);
        }
        if title.is_empty() {
            self.dom.bump_generation();
        } else {
            let text_node = self.dom.create_text(title);
            self.dom.append_child(title_node, text_node);
        }
    }
}

fn write_style_attribute(host: &mut JsHost<'_>, node: NodeId, declarations: &[(String, String)]) {
    if declarations.is_empty() {
        host.dom.remove_attribute(node, "style");
        return;
    }
    let joined = declarations
        .iter()
        .map(|(name, value)| format!("{name}: {value}"))
        .collect::<Vec<_>>()
        .join("; ");
    host.dom.set_attribute(node, "style", &joined);
}

impl JsHost<'_> {
    /// Drops cached image state when an `<img>` element's effective source
    /// changes so `naturalWidth`/`complete`/`currentSrc` reflect the new load.
    fn clear_image_state_if_changed(&mut self, node: NodeId) {
        if !self.tag_is(node, "img") && !self.tag_is(node, "video") {
            return;
        }
        let current = crate::load::image_source_attribute(
            self.dom,
            node,
            self.viewport.width,
            self.viewport.height,
            self.scale_factor,
        )
        .and_then(|src| {
            Url::parse(&self.base_url)
                .ok()
                .and_then(|base| crate::load::resolve_url(&base, &src))
        })
        .map(|abs| abs.as_str().to_string());
        let matches = match (self.image_states.get(&node), current) {
            (Some(state), Some(current)) => state.src == current,
            (None, None) => true,
            _ => false,
        };
        if !matches {
            self.image_states.remove(&node);
        }
    }

    /// Queues the owning `<picture>`'s `<img>` when a `<source>` changes.
    fn queue_picture_images_for_source(&mut self, node: NodeId) {
        if !self.tag_is(node, "source") {
            return;
        }
        let Some(parent) = self.dom.parent(node) else {
            return;
        };
        if !self.tag_is(parent, "picture") {
            return;
        }
        for child in self.dom.child_ids(parent) {
            if self.tag_is(child, "img") {
                self.clear_image_state_if_changed(child);
                self.dynamic_images.push(child);
            }
        }
    }
}

impl DomHostBridge for JsHost<'_> {
    fn get_element_by_id(&mut self, id: &str) -> Option<NodeId> {
        self.dom.get_element_by_id(id)
    }

    fn query_selector(&mut self, selector: &str) -> Option<NodeId> {
        browser_css::query_selector(self.dom, selector)
    }

    fn query_selector_all(&mut self, selector: &str) -> Vec<NodeId> {
        browser_css::query_selector_all(self.dom, selector)
    }

    fn get_elements_by_class_name(&mut self, class: &str) -> Vec<NodeId> {
        let want = class.trim();
        if want.is_empty() {
            return Vec::new();
        }
        self.dom
            .descendants(NodeId::ROOT)
            .into_iter()
            .filter(|node| {
                self.dom
                    .get_attribute(*node, "class")
                    .is_some_and(|value| value.split_whitespace().any(|token| token == want))
            })
            .collect()
    }

    fn node_rect(&mut self, node: NodeId) -> Option<Rect> {
        if !self.is_connected(node) || self.dom.node(node).is_none() {
            return None;
        }
        let rect = self.layout.node_rect(node)?;
        let shift = self.inner_scroll_shift(node);
        Some(Rect::new(
            rect.x - shift.x,
            rect.y - shift.y,
            rect.width,
            rect.height,
        ))
    }

    fn node_has_box(&mut self, node: NodeId) -> bool {
        self.dom.node(node).is_some()
            && self.is_connected(node)
            && self.layout.node_rect(node).is_some()
    }

    fn node_content_rect(&mut self, node: NodeId) -> Option<Rect> {
        if !self.is_connected(node) || self.dom.node(node).is_none() {
            return None;
        }
        let rect = self.layout.node_content_rect(node)?;
        let shift = self.inner_scroll_shift(node);
        Some(Rect::new(
            rect.x - shift.x,
            rect.y - shift.y,
            rect.width,
            rect.height,
        ))
    }

    fn node_client_rects(&mut self, node: NodeId) -> Vec<Rect> {
        if !self.is_connected(node) || self.dom.node(node).is_none() {
            return Vec::new();
        }
        let shift = self.inner_scroll_shift(node);
        let mut fragments = self.layout.node_fragments(node);
        if fragments.is_empty() {
            fragments = self.layout.node_rect(node).into_iter().collect();
        }
        for rect in &mut fragments {
            rect.x -= shift.x;
            rect.y -= shift.y;
        }
        fragments
    }

    fn scroll_offset(&mut self) -> (f32, f32) {
        (self.scroll.x, self.scroll.y)
    }

    fn scroll_to(&mut self, x: f32, y: f32) -> bool {
        let raw_x = if x.is_finite() { x } else { self.scroll.x };
        let raw_y = if y.is_finite() { y } else { self.scroll.y };
        let max = self.max_scroll();
        self.scroll = Point::new(raw_x.clamp(0.0, max.x), raw_y.clamp(0.0, max.y));
        // Queue the unclamped target: classic scripts run before initial
        // layout, so the final clamp must happen when PageEngine applies it.
        self.scroll_requests
            .push(ScrollRequest::To { x: raw_x, y: raw_y });
        true
    }

    fn scroll_by(&mut self, dx: f32, dy: f32) -> bool {
        let dx = if dx.is_finite() { dx } else { 0.0 };
        let dy = if dy.is_finite() { dy } else { 0.0 };
        let max = self.max_scroll();
        let x = (self.scroll.x + dx).clamp(0.0, max.x);
        let y = (self.scroll.y + dy).clamp(0.0, max.y);
        self.scroll = Point::new(x, y);
        self.scroll_requests.push(ScrollRequest::By { dx, dy });
        true
    }

    fn element_scroll_offset(&mut self, node: NodeId) -> (f32, f32) {
        let point = self
            .pending_inner_scroll
            .get(&node)
            .or_else(|| self.inner_scroll.get(&node))
            .copied()
            .unwrap_or(Point::ZERO);
        (point.x, point.y)
    }

    fn element_scroll_to(&mut self, node: NodeId, x: f32, y: f32) -> bool {
        if !self.is_connected(node) || self.dom.node(node).is_none() {
            return false;
        }
        let (cur_x, cur_y) = self.element_scroll_offset(node);
        let raw_x = if x.is_finite() { x } else { cur_x };
        let raw_y = if y.is_finite() { y } else { cur_y };
        let next = if self.layout_valid {
            match self.layout.max_inner_scroll(node) {
                Some(max) => Point::new(raw_x.clamp(0.0, max.x), raw_y.clamp(0.0, max.y)),
                None => return false,
            }
        } else {
            Point::new(raw_x.max(0.0), raw_y.max(0.0))
        };
        let current = Point::new(cur_x, cur_y);
        if next == current {
            return true;
        }
        self.pending_inner_scroll.insert(node, next);
        // Queue the raw target: a DOM mutation in the same callback may change
        // the scrollable extent before `PageEngine` applies the request.
        self.scroll_requests.push(ScrollRequest::ElementTo {
            node,
            x: raw_x,
            y: raw_y,
        });
        true
    }

    fn element_scroll_into_view(&mut self, node: NodeId, block: &str, inline: &str) -> bool {
        if !self.is_connected(node) || self.dom.node(node).is_none() {
            return false;
        }
        self.scroll_requests.push(ScrollRequest::IntoView {
            node,
            block: ScrollAlign::parse(block),
            inline: ScrollAlign::parse(inline),
        });
        true
    }

    fn element_max_scroll(&mut self, node: NodeId) -> Option<(f32, f32)> {
        if !self.is_connected(node) || self.dom.node(node).is_none() {
            return None;
        }
        self.layout.max_inner_scroll(node).map(|max| (max.x, max.y))
    }

    fn content_size(&mut self) -> (f32, f32) {
        let size = self.layout.content_size();
        (size.width, size.height)
    }

    fn element_scroll_by(&mut self, node: NodeId, dx: f32, dy: f32) -> bool {
        let (cur_x, cur_y) = self.element_scroll_offset(node);
        let dx = if dx.is_finite() { dx } else { 0.0 };
        let dy = if dy.is_finite() { dy } else { 0.0 };
        let raw_x = cur_x + dx;
        let raw_y = cur_y + dy;
        let target_x = if raw_x.is_finite() {
            raw_x
        } else if dx > 0.0 {
            f32::MAX
        } else {
            0.0
        };
        let target_y = if raw_y.is_finite() {
            raw_y
        } else if dy > 0.0 {
            f32::MAX
        } else {
            0.0
        };
        self.element_scroll_to(node, target_x, target_y)
    }

    fn get_elements_by_tag_name(&mut self, tag: &str) -> Vec<NodeId> {
        let want = tag.trim();
        self.dom
            .descendants(NodeId::ROOT)
            .into_iter()
            .filter(|node| {
                self.dom
                    .tag_name(*node)
                    .is_some_and(|name| want == "*" || name.eq_ignore_ascii_case(want))
            })
            .collect()
    }

    fn create_element(&mut self, tag: &str) -> NodeId {
        self.dom.create_element(&tag.to_ascii_lowercase())
    }

    fn create_element_ns(&mut self, tag: &str, namespace: &str) -> NodeId {
        let ns = namespace_from_str(namespace);
        let local = if ns == Namespace::Html {
            tag.to_ascii_lowercase()
        } else {
            tag.to_string()
        };
        self.dom.create_element_ns(&local, ns)
    }

    fn namespace_uri(&mut self, node: NodeId) -> Option<String> {
        self.dom
            .element_data(node)
            .map(|element| match element.namespace {
                Namespace::Html => "http://www.w3.org/1999/xhtml".to_string(),
                Namespace::Svg => "http://www.w3.org/2000/svg".to_string(),
                Namespace::MathMl => "http://www.w3.org/1998/Math/MathML".to_string(),
                Namespace::Xml => String::new(),
            })
    }

    fn create_text_node(&mut self, text: &str) -> NodeId {
        self.dom.create_text(text)
    }

    fn create_element_in(&mut self, owner: NodeId, tag: &str) -> NodeId {
        self.dom
            .create_element_owned(owner, &tag.to_ascii_lowercase())
    }

    fn create_element_ns_in(&mut self, owner: NodeId, tag: &str, namespace: &str) -> NodeId {
        let ns = namespace_from_str(namespace);
        let local = if ns == Namespace::Html {
            tag.to_ascii_lowercase()
        } else {
            tag.to_string()
        };
        self.dom.create_element_ns_owned(owner, &local, ns)
    }

    fn create_text_in(&mut self, owner: NodeId, text: &str) -> NodeId {
        self.dom.create_text_owned(owner, text)
    }

    fn create_comment_in(&mut self, owner: NodeId, text: &str) -> Option<NodeId> {
        Some(self.dom.create_comment_owned(owner, text))
    }

    fn create_fragment(&mut self) -> Option<NodeId> {
        Some(self.dom.create_fragment())
    }

    fn create_fragment_in(&mut self, owner: NodeId) -> Option<NodeId> {
        Some(self.dom.create_fragment_in(owner))
    }

    fn create_document(&mut self) -> Option<NodeId> {
        Some(self.dom.create_document(QuirksMode::NoQuirks))
    }

    fn parse_html_document(&mut self, html: &str) -> Option<NodeId> {
        Some(browser_html::parse_inert_html_document(self.dom, html))
    }

    fn parse_xml_document(&mut self, text: &str, content_type: &str) -> Option<NodeId> {
        Some(browser_html::parse_xml_document(
            self.dom,
            text,
            content_type,
        ))
    }

    fn create_html_document(&mut self, title: &str) -> Option<NodeId> {
        let doc = self.dom.create_document(QuirksMode::NoQuirks);
        let html = self
            .dom
            .create_element_ns_owned(doc, "html", Namespace::Html);
        let head = self
            .dom
            .create_element_ns_owned(doc, "head", Namespace::Html);
        let body = self
            .dom
            .create_element_ns_owned(doc, "body", Namespace::Html);
        self.dom.append_child(doc, html);
        self.dom.append_child(html, head);
        self.dom.append_child(html, body);
        let title_node = self
            .dom
            .create_element_ns_owned(doc, "title", Namespace::Html);
        if !title.is_empty() {
            let text = self.dom.create_text_owned(doc, title);
            self.dom.append_child(title_node, text);
        }
        self.dom.append_child(head, title_node);
        Some(doc)
    }

    fn template_content(&mut self, node: NodeId) -> Option<NodeId> {
        self.dom.template_content(node)
    }

    fn attach_shadow(&mut self, host: NodeId, mode: &str) -> Option<NodeId> {
        let mode = match mode {
            "open" => browser_dom::ShadowRootMode::Open,
            "closed" => browser_dom::ShadowRootMode::Closed,
            _ => return None,
        };
        self.dom.attach_shadow(host, mode)
    }

    fn shadow_root(&mut self, host: NodeId) -> Option<NodeId> {
        let root = self.dom.shadow_root(host)?;
        (self.dom.shadow_root_mode(root) == Some(browser_dom::ShadowRootMode::Open)).then_some(root)
    }

    fn shadow_root_of(&mut self, host: NodeId) -> Option<NodeId> {
        self.dom.shadow_root(host)
    }

    fn shadow_host(&mut self, root: NodeId) -> Option<NodeId> {
        self.dom.shadow_host(root)
    }

    fn shadow_root_mode(&mut self, root: NodeId) -> Option<String> {
        self.dom.shadow_root_mode(root).map(|mode| match mode {
            browser_dom::ShadowRootMode::Open => "open".to_string(),
            browser_dom::ShadowRootMode::Closed => "closed".to_string(),
        })
    }

    fn shadow_roots(&mut self) -> Vec<NodeId> {
        self.dom.shadow_roots()
    }

    fn is_shadow_root(&mut self, node: NodeId) -> bool {
        self.dom.is_shadow_root(node)
    }

    fn assigned_nodes(&mut self, slot: NodeId) -> Vec<NodeId> {
        self.dom.assigned_nodes(slot)
    }

    fn assigned_slot(&mut self, node: NodeId) -> Option<NodeId> {
        self.dom.assigned_slot(node)
    }

    fn set_adopted_style_sheets(&mut self, scope: NodeId, sheets: Vec<String>) -> bool {
        let valid_scope = scope == NodeId::ROOT
            || self.dom.is_shadow_root(scope)
            || matches!(
                self.dom.node(scope).map(|node| &node.data),
                Some(NodeData::Document { .. })
            );
        if !valid_scope {
            return false;
        }
        if sheets.is_empty() {
            self.adopted_stylesheets.remove(&scope);
        } else {
            self.adopted_stylesheets.insert(scope, sheets);
        }
        self.dom.bump_stylesheet_generation();
        self.dom.bump_generation();
        true
    }

    fn node_kind(&mut self, node: NodeId) -> u8 {
        match self.dom.node(node).map(|n| &n.data) {
            Some(NodeData::Element(_)) => 1,
            Some(NodeData::Text(_)) => 3,
            Some(NodeData::Comment(_)) => 8,
            Some(NodeData::Document { .. }) => 9,
            Some(NodeData::Doctype { .. }) => 10,
            Some(NodeData::DocumentFragment | NodeData::ShadowRoot(_)) => 11,
            None => 0,
        }
    }

    fn doctype_name(&mut self, node: NodeId) -> Option<String> {
        match self.dom.node(node).map(|n| &n.data) {
            Some(NodeData::Doctype { name }) => Some(name.clone()),
            _ => None,
        }
    }

    fn element_from_point(&mut self, x: f32, y: f32) -> Option<NodeId> {
        if !self.layout_valid || !x.is_finite() || !y.is_finite() {
            return None;
        }
        let zoom = if self.zoom.is_finite() && self.zoom > 0.0 {
            self.zoom
        } else {
            1.0
        };
        let hit = self
            .layout
            .hit_test(Point::new(x * zoom, y * zoom), self.scroll)?;
        let mut node = hit;
        let mut guard = 0usize;
        while !self.dom.is_element(node) && guard < 100_000 {
            node = self.dom.parent(node)?;
            guard += 1;
        }
        self.dom.is_element(node).then_some(node)
    }

    fn is_defined(&mut self, node: NodeId) -> bool {
        self.dom.is_defined(node)
    }

    fn mark_defined(&mut self, node: NodeId) -> bool {
        self.dom.mark_defined(node)
    }

    fn owner_document(&mut self, node: NodeId) -> Option<NodeId> {
        self.dom.owner_document_of(node)
    }

    fn is_connected_node(&mut self, node: NodeId) -> bool {
        self.dom.is_connected(node)
    }

    fn tree_root(&mut self, node: NodeId) -> Option<NodeId> {
        self.dom.tree_root(node)
    }

    fn compare_document_position(&mut self, a: NodeId, b: NodeId) -> i32 {
        i32::from(self.dom.compare_document_position(a, b))
    }

    fn matches_selector(&mut self, node: NodeId, selector: &str) -> bool {
        let scope = self
            .dom
            .tree_root(node)
            .filter(|root| self.dom.is_shadow_root(*root));
        browser_css::matches_selector_scoped(self.dom, node, selector, scope)
    }

    fn query_selector_in(&mut self, root: NodeId, selector: &str) -> Option<NodeId> {
        browser_css::query_selector_in(self.dom, root, selector)
    }

    fn query_selector_all_in(&mut self, root: NodeId, selector: &str) -> Vec<NodeId> {
        browser_css::query_selector_all_in(self.dom, root, selector)
    }

    fn get_element_by_id_in(&mut self, root: NodeId, id: &str) -> Option<NodeId> {
        self.dom.get_element_by_id_in(root, id)
    }

    fn get_elements_by_tag_name_in(&mut self, root: NodeId, tag: &str) -> Vec<NodeId> {
        let want = tag.trim();
        self.dom
            .descendants(root)
            .into_iter()
            .filter(|node| {
                self.dom
                    .tag_name(*node)
                    .is_some_and(|name| want == "*" || name.eq_ignore_ascii_case(want))
            })
            .collect()
    }

    fn get_elements_by_class_name_in(&mut self, root: NodeId, class: &str) -> Vec<NodeId> {
        let want = class.trim();
        if want.is_empty() {
            return Vec::new();
        }
        self.dom
            .descendants(root)
            .into_iter()
            .filter(|node| {
                self.dom
                    .get_attribute(*node, "class")
                    .is_some_and(|value| value.split_whitespace().any(|token| token == want))
            })
            .collect()
    }

    fn outer_html(&mut self, node: NodeId) -> Option<String> {
        self.dom.node(node)?;
        Some(self.dom.to_html_subtree(node))
    }

    fn css_supports(&mut self, property: &str, value: &str) -> bool {
        browser_css::supports_declaration(property, value)
    }

    fn bump_generation(&mut self) {
        self.dom.bump_generation();
    }

    fn adopt_node(&mut self, node: NodeId, doc: NodeId) -> bool {
        self.dom.set_owner_document_recursive(node, doc)
    }

    fn commit_canvas(&mut self, node: NodeId, width: u32, height: u32, pixels: Vec<u8>) -> bool {
        if !self.dom.is_element(node) || !self.tag_is(node, "canvas") {
            return false;
        }
        let Some(expected) = (width as usize)
            .checked_mul(height as usize)
            .and_then(|count| count.checked_mul(4))
        else {
            return false;
        };
        if pixels.len() != expected {
            return false;
        }
        self.canvas_commits.push((node, width, height, pixels));
        true
    }

    fn encode_png(&mut self, width: u32, height: u32, pixels: &[u8]) -> Option<Vec<u8>> {
        browser_gfx::encode_rgba_png(width, height, pixels).ok()
    }

    fn set_active_element(&mut self, node: Option<NodeId>) -> bool {
        if let Some(target) = node
            && (!self.dom.is_element(target) || !self.dom.is_connected(target))
        {
            return false;
        }
        let old = self.active;
        if let Some(prev) = old
            && let Some(n) = self.dom.node_mut(prev)
        {
            n.flags.set_focused(false);
        }
        self.active = node;
        if let Some(next) = node
            && let Some(n) = self.dom.node_mut(next)
        {
            n.flags.set_focused(true);
        }
        self.dom.bump_generation();
        true
    }

    fn append_child(&mut self, parent: NodeId, child: NodeId) -> bool {
        if self.dom.node(parent).is_none()
            || self.dom.node(child).is_none()
            || child == NodeId::ROOT
        {
            return false;
        }
        self.dom.append_child(parent, child);
        let attached = self.dom.parent(child) == Some(parent);
        if attached {
            self.note_dynamic_nodes(child);
            self.note_media_relationship(parent, child);
        }
        attached
    }

    fn insert_before(&mut self, parent: NodeId, child: NodeId, reference: Option<NodeId>) -> bool {
        if self.dom.node(parent).is_none()
            || self.dom.node(child).is_none()
            || child == NodeId::ROOT
        {
            return false;
        }
        self.dom.insert_before(parent, child, reference);
        let attached = self.dom.parent(child) == Some(parent);
        if attached {
            self.note_dynamic_nodes(child);
            self.note_media_relationship(parent, child);
        }
        attached
    }

    fn remove_child(&mut self, parent: NodeId, child: NodeId) -> bool {
        if self.dom.parent(child) != Some(parent) {
            return false;
        }
        self.dom.remove_child(parent, child);
        if (self.tag_is(child, "source")
            || self.tag_is(child, "video")
            || self.tag_is(child, "audio"))
            && (self.tag_is(parent, "video") || self.tag_is(parent, "audio"))
        {
            self.dynamic_media.push(parent);
        }
        true
    }

    fn remove_node(&mut self, node: NodeId) -> bool {
        let Some(parent) = self.dom.parent(node) else {
            return false;
        };
        self.dom.remove_child(parent, node);
        true
    }

    fn parent_node(&mut self, node: NodeId) -> Option<NodeId> {
        self.dom.parent(node)
    }

    fn child_nodes(&mut self, node: NodeId) -> Vec<NodeId> {
        self.dom.child_ids(node)
    }

    fn first_child(&mut self, node: NodeId) -> Option<NodeId> {
        self.dom.first_child(node)
    }

    fn last_child(&mut self, node: NodeId) -> Option<NodeId> {
        self.dom.last_child(node)
    }

    fn node_meta(&mut self, node: NodeId) -> Option<(u8, String)> {
        let n = self.dom.node(node)?;
        let (kind, tag) = match &n.data {
            NodeData::Element(e) => (1u8, self.dom.resolve(e.tag).to_string()),
            NodeData::Text(_) => (3u8, String::new()),
            NodeData::Comment(_) => (8u8, String::new()),
            NodeData::Document { .. } => (9u8, String::new()),
            NodeData::Doctype { .. } => (10u8, String::new()),
            NodeData::DocumentFragment | NodeData::ShadowRoot(_) => (11u8, String::new()),
        };
        Some((kind, tag))
    }

    fn node_metrics(&mut self, node: NodeId) -> Option<[f32; 8]> {
        let rect = self.layout.node_rect(node)?;
        let content = self.layout.node_content_rect(node).unwrap_or(rect);
        let max_scroll = self.layout.max_inner_scroll(node).unwrap_or(Point::ZERO);
        Some([
            rect.x,
            rect.y,
            rect.width,
            rect.height,
            content.width,
            content.height,
            content.width + max_scroll.x,
            content.height + max_scroll.y,
        ])
    }

    fn next_sibling(&mut self, node: NodeId) -> Option<NodeId> {
        self.dom.next_sibling(node)
    }

    fn previous_sibling(&mut self, node: NodeId) -> Option<NodeId> {
        self.dom.prev_sibling(node)
    }

    fn text_content(&mut self, node: NodeId) -> Option<String> {
        let node_data = self.dom.node(node)?;
        match &node_data.data {
            NodeData::Text(text) | NodeData::Comment(text) => Some(text.clone()),
            _ => Some(self.dom.text_content(node)),
        }
    }

    fn set_text_content(&mut self, node: NodeId, text: &str) -> bool {
        let Some(data_kind) = self.dom.node(node).map(|n| match &n.data {
            NodeData::Text(_) => 0u8,
            NodeData::Comment(_) => 1,
            NodeData::Document { .. }
            | NodeData::Element(_)
            | NodeData::DocumentFragment
            | NodeData::ShadowRoot(_) => 2,
            _ => 3,
        }) else {
            return false;
        };
        match data_kind {
            0 | 1 => {
                if let Some(n) = self.dom.node_mut(node) {
                    match &mut n.data {
                        NodeData::Text(value) | NodeData::Comment(value) => {
                            *value = text.to_string();
                        }
                        _ => {}
                    }
                }
                self.dom.bump_generation();
                if self
                    .dom
                    .parent(node)
                    .is_some_and(|p| self.tag_is(p, "style"))
                {
                    self.dom.bump_stylesheet_generation();
                }
            }
            2 => {
                // Detach (do not destroy) old children so JS can run
                // disconnectedCallback before dropping wrappers.
                for child in self.dom.child_ids(node) {
                    self.dom.remove_child(node, child);
                }
                if !text.is_empty() {
                    let owner = self.dom.owner_document_of(node).unwrap_or(NodeId::ROOT);
                    let text_node = self.dom.create_text_owned(owner, text);
                    self.dom.append_child(node, text_node);
                }
                if self.tag_is(node, "style") {
                    self.dom.bump_stylesheet_generation();
                }
            }
            _ => return false,
        }
        true
    }

    fn tag_name(&mut self, node: NodeId) -> Option<String> {
        self.dom.tag_name(node).map(str::to_string)
    }

    fn inner_html(&mut self, node: NodeId) -> Option<String> {
        self.dom.inner_html(node)
    }

    fn set_inner_html(&mut self, node: NodeId, html: &str) -> bool {
        if self.dom.node(node).is_none() {
            return false;
        }
        browser_html::parse_fragment_into(self.dom, node, html);
        if self.tag_is(node, "style") {
            self.dom.bump_stylesheet_generation();
        }
        for child in self.dom.child_ids(node) {
            self.note_dynamic_nodes(child);
        }
        true
    }

    fn get_attribute(&mut self, node: NodeId, name: &str) -> Option<String> {
        self.dom.get_attribute(node, name).map(str::to_string)
    }

    fn get_attribute_names(&mut self, node: NodeId) -> Vec<String> {
        self.dom
            .attributes(node)
            .iter()
            .map(|attr| self.dom.resolve(attr.name).to_string())
            .collect()
    }

    fn image_dimensions(&mut self, node: NodeId) -> Option<(u32, u32)> {
        self.image_states
            .get(&node)
            .filter(|state| state.loaded)
            .map(|state| (state.width, state.height))
    }

    fn image_complete(&mut self, node: NodeId) -> bool {
        if !self.tag_is(node, "img") {
            return true;
        }
        let Some(src) = crate::load::image_source_attribute(
            self.dom,
            node,
            self.viewport.width,
            self.viewport.height,
            self.scale_factor,
        ) else {
            return true;
        };
        let Some(abs) = Url::parse(&self.base_url)
            .ok()
            .and_then(|base| crate::load::resolve_url(&base, &src))
        else {
            return true;
        };
        self.image_states
            .get(&node)
            .is_some_and(|state| state.src == abs.as_str())
    }

    fn image_current_src(&mut self, node: NodeId) -> Option<String> {
        self.image_states.get(&node).map(|state| state.src.clone())
    }

    fn media_can_play_type(&mut self, media_type: &str) -> String {
        self.media
            .as_ref()
            .map(|media| media.capabilities.can_play_type(media_type).to_string())
            .unwrap_or_default()
    }

    fn media_property(&mut self, node: NodeId, property: &str) -> Option<String> {
        let base_url = self.base_url.clone();
        let media = self.media.as_mut()?;
        media.property(self.dom, node, &base_url, property)
    }

    fn media_play(&mut self, node: NodeId) -> String {
        let base_url = self.base_url.clone();
        let Some(media) = self.media.as_mut() else {
            return "not_supported".to_string();
        };
        media.play(self.dom, node, &base_url).to_string()
    }

    fn media_pause(&mut self, node: NodeId) -> bool {
        let Some(media) = self.media.as_mut() else {
            return false;
        };
        media.pause(self.dom, node)
    }

    fn media_load(&mut self, node: NodeId) -> bool {
        let base_url = self.base_url.clone();
        let Some(media) = self.media.as_mut() else {
            return false;
        };
        media.load(self.dom, node, &base_url)
    }

    fn media_set_current_time(&mut self, node: NodeId, time: f64) -> bool {
        let base_url = self.base_url.clone();
        let Some(media) = self.media.as_mut() else {
            return false;
        };
        media.set_current_time(self.dom, node, &base_url, time)
    }

    fn media_set_volume(&mut self, node: NodeId, volume: f64) -> bool {
        let base_url = self.base_url.clone();
        let Some(media) = self.media.as_mut() else {
            return false;
        };
        media.set_volume(self.dom, node, &base_url, volume)
    }

    fn media_set_rate(&mut self, node: NodeId, rate: f64) -> bool {
        let base_url = self.base_url.clone();
        let Some(media) = self.media.as_mut() else {
            return false;
        };
        media.set_rate(self.dom, node, &base_url, rate)
    }

    fn mse_supported(&mut self) -> bool {
        self.media
            .as_ref()
            .is_some_and(|media| media.mse_supported())
    }

    fn mse_is_type_supported(&mut self, media_type: &str) -> bool {
        self.media
            .as_ref()
            .is_some_and(|media| media.mse_is_type_supported(media_type))
    }

    fn mse_create(&mut self) -> u64 {
        let Some(media) = self.media.as_mut() else {
            return 0;
        };
        media.mse_create()
    }

    fn mse_create_object_url(&mut self, source_id: u64) -> String {
        let Some(media) = self.media.as_mut() else {
            return String::new();
        };
        media.mse_create_object_url(source_id)
    }

    fn mse_revoke_object_url(&mut self, url: &str) {
        if let Some(media) = self.media.as_mut() {
            media.mse_revoke_object_url(url);
        }
    }

    fn mse_source_property(&mut self, source_id: u64, name: &str) -> Option<String> {
        self.media
            .as_ref()
            .and_then(|media| media.mse_source_property(source_id, name))
    }

    fn mse_set_duration(&mut self, source_id: u64, duration: f64) -> Result<(), String> {
        let Some(media) = self.media.as_mut() else {
            return Err("invalid_state".to_string());
        };
        media
            .mse_set_duration(source_id, duration)
            .map_err(|err| err.to_string())
    }

    fn mse_add_source_buffer(&mut self, source_id: u64, media_type: &str) -> Result<u64, String> {
        let Some(media) = self.media.as_mut() else {
            return Err("invalid_state".to_string());
        };
        media
            .mse_add_source_buffer(source_id, media_type)
            .map_err(|err| err.to_string())
    }

    fn mse_remove_source_buffer(&mut self, source_id: u64, sb_id: u64) -> bool {
        let Some(media) = self.media.as_mut() else {
            return false;
        };
        media.mse_remove_source_buffer(source_id, sb_id)
    }

    fn mse_end_of_stream(&mut self, source_id: u64, error: Option<String>) -> Result<(), String> {
        let Some(media) = self.media.as_mut() else {
            return Err("invalid_state".to_string());
        };
        media
            .mse_end_of_stream(source_id, error)
            .map_err(|err| err.to_string())
    }

    fn mse_sb_property(&mut self, sb_id: u64, name: &str) -> Option<String> {
        self.media
            .as_ref()
            .and_then(|media| media.mse_sb_property(sb_id, name))
    }

    fn mse_sb_set_mode(&mut self, sb_id: u64, mode: &str) -> Result<(), String> {
        let Some(media) = self.media.as_mut() else {
            return Err("invalid_state".to_string());
        };
        media
            .mse_sb_set_mode(sb_id, mode)
            .map_err(|err| err.to_string())
    }

    fn mse_sb_set_timestamp_offset(&mut self, sb_id: u64, offset: f64) -> Result<(), String> {
        let Some(media) = self.media.as_mut() else {
            return Err("invalid_state".to_string());
        };
        media
            .mse_sb_set_timestamp_offset(sb_id, offset)
            .map_err(|err| err.to_string())
    }

    fn mse_sb_set_append_window(&mut self, sb_id: u64, start: f64, end: f64) -> Result<(), String> {
        let Some(media) = self.media.as_mut() else {
            return Err("invalid_state".to_string());
        };
        media
            .mse_sb_set_append_window(sb_id, start, end)
            .map_err(|err| err.to_string())
    }

    fn mse_sb_append(&mut self, sb_id: u64, bytes: Vec<u8>) -> Result<(), String> {
        let Some(media) = self.media.as_mut() else {
            return Err("invalid_state".to_string());
        };
        media
            .mse_sb_append(sb_id, bytes)
            .map_err(|err| err.to_string())
    }

    fn mse_sb_abort(&mut self, sb_id: u64) -> Result<(), String> {
        let Some(media) = self.media.as_mut() else {
            return Err("invalid_state".to_string());
        };
        media.mse_sb_abort(sb_id).map_err(|err| err.to_string())
    }

    fn mse_sb_remove(&mut self, sb_id: u64, start: f64, end: f64) -> Result<(), String> {
        let Some(media) = self.media.as_mut() else {
            return Err("invalid_state".to_string());
        };
        media
            .mse_sb_remove(sb_id, start, end)
            .map_err(|err| err.to_string())
    }

    fn mse_sb_change_type(&mut self, sb_id: u64, media_type: &str) -> Result<(), String> {
        let Some(media) = self.media.as_mut() else {
            return Err("invalid_state".to_string());
        };
        media
            .mse_sb_change_type(sb_id, media_type)
            .map_err(|err| err.to_string())
    }

    fn mse_sb_buffered(&mut self, sb_id: u64) -> Vec<f64> {
        self.media
            .as_ref()
            .map(|media| media.mse_sb_buffered(sb_id))
            .unwrap_or_default()
    }

    fn set_attribute(&mut self, node: NodeId, name: &str, value: &str) -> bool {
        if !self.dom.is_element(node) {
            return false;
        }
        self.dom.set_attribute(node, name, value);
        if self.tag_is(node, "img")
            && (name.eq_ignore_ascii_case("src")
                || name.eq_ignore_ascii_case("srcset")
                || name.eq_ignore_ascii_case("sizes"))
        {
            self.clear_image_state_if_changed(node);
            // Queue both connected and detached images: `new Image()` preloaders
            // must load and fire `load`/`error` before sites swap in the visible src.
            self.dynamic_images.push(node);
        }
        if self.tag_is(node, "source")
            && (name.eq_ignore_ascii_case("srcset")
                || name.eq_ignore_ascii_case("src")
                || name.eq_ignore_ascii_case("sizes")
                || name.eq_ignore_ascii_case("media")
                || name.eq_ignore_ascii_case("type"))
        {
            self.queue_picture_images_for_source(node);
        }
        if name.eq_ignore_ascii_case("src")
            && self.tag_is(node, "script")
            && self.is_connected(node)
        {
            self.dynamic_scripts.push(node);
        }
        if self.tag_is(node, "link")
            && (name.eq_ignore_ascii_case("href")
                || name.eq_ignore_ascii_case("rel")
                || name.eq_ignore_ascii_case("media"))
            && self.is_connected(node)
            && self.link_is_stylesheet(node)
        {
            self.dynamic_stylesheets.push(node);
        }
        if self.tag_is(node, "canvas")
            && (name.eq_ignore_ascii_case("width") || name.eq_ignore_ascii_case("height"))
            && self.is_connected(node)
        {
            self.dynamic_images.push(node);
        }
        if self.tag_is(node, "video") || self.tag_is(node, "audio") {
            if name.eq_ignore_ascii_case("poster") {
                self.clear_image_state_if_changed(node);
                self.dynamic_images.push(node);
            }
            if let Some(media) = self.media.as_mut() {
                media.attribute_changed(self.dom, node, name);
            }
            if name.eq_ignore_ascii_case("src")
                || name.eq_ignore_ascii_case("poster")
                || name.eq_ignore_ascii_case("autoplay")
                || name.eq_ignore_ascii_case("controls")
            {
                self.dynamic_media.push(node);
            }
        }
        if self.tag_is(node, "source")
            && let Some(parent) = self.dom.parent(node)
            && (self.tag_is(parent, "video") || self.tag_is(parent, "audio"))
        {
            self.dynamic_media.push(parent);
        }
        true
    }

    fn remove_attribute(&mut self, node: NodeId, name: &str) -> bool {
        if !self.dom.is_element(node) {
            return false;
        }
        self.dom.remove_attribute(node, name);
        if self.tag_is(node, "img")
            && (name.eq_ignore_ascii_case("src")
                || name.eq_ignore_ascii_case("srcset")
                || name.eq_ignore_ascii_case("sizes"))
        {
            self.clear_image_state_if_changed(node);
            self.dynamic_images.push(node);
        }
        if self.tag_is(node, "source")
            && (name.eq_ignore_ascii_case("srcset")
                || name.eq_ignore_ascii_case("src")
                || name.eq_ignore_ascii_case("sizes")
                || name.eq_ignore_ascii_case("media")
                || name.eq_ignore_ascii_case("type"))
        {
            self.queue_picture_images_for_source(node);
        }
        if self.tag_is(node, "canvas")
            && (name.eq_ignore_ascii_case("width") || name.eq_ignore_ascii_case("height"))
            && self.is_connected(node)
        {
            self.dynamic_images.push(node);
        }
        if self.tag_is(node, "video") || self.tag_is(node, "audio") {
            if name.eq_ignore_ascii_case("poster") {
                self.clear_image_state_if_changed(node);
                self.dynamic_images.push(node);
            }
            if let Some(media) = self.media.as_mut() {
                media.attribute_changed(self.dom, node, name);
            }
            if name.eq_ignore_ascii_case("src")
                || name.eq_ignore_ascii_case("poster")
                || name.eq_ignore_ascii_case("autoplay")
                || name.eq_ignore_ascii_case("controls")
            {
                self.dynamic_media.push(node);
            }
        }
        if self.tag_is(node, "source")
            && let Some(parent) = self.dom.parent(node)
            && (self.tag_is(parent, "video") || self.tag_is(parent, "audio"))
        {
            self.dynamic_media.push(parent);
        }
        true
    }

    fn get_style(&mut self, node: NodeId, prop: &str) -> Option<String> {
        self.dom.node(node)?;
        let style = self.dom.get_attribute(node, "style").unwrap_or("");
        let want = prop.trim();
        style_declarations(style)
            .into_iter()
            .find_map(|(name, value)| {
                let matches = if want.starts_with("--") {
                    name == want
                } else {
                    name.eq_ignore_ascii_case(want)
                };
                matches.then_some(value)
            })
    }

    fn set_style(&mut self, node: NodeId, prop: &str, value: &str) -> bool {
        if !self.dom.is_element(node) {
            return false;
        }
        let prop = prop.trim();
        if prop.is_empty() {
            return false;
        }
        let value = value.trim();
        let existing = self
            .dom
            .get_attribute(node, "style")
            .unwrap_or("")
            .to_string();
        let mut declarations = style_declarations(&existing);
        let matches = |name: &str| {
            if prop.starts_with("--") {
                name == prop
            } else {
                name.eq_ignore_ascii_case(prop)
            }
        };
        if let Some(slot) = declarations.iter_mut().find(|(name, _)| matches(name)) {
            if value.is_empty() {
                declarations.retain(|(name, _)| !matches(name));
            } else {
                slot.1 = value.to_string();
            }
        } else if !value.is_empty() {
            declarations.push((prop.to_string(), value.to_string()));
        }
        write_style_attribute(self, node, &declarations);
        true
    }

    fn get_class_list(&mut self, node: NodeId) -> Option<String> {
        self.dom.get_attribute(node, "class").map(str::to_string)
    }

    fn set_class_list(&mut self, node: NodeId, classes: &str) -> bool {
        if !self.dom.is_element(node) {
            return false;
        }
        if classes.trim().is_empty() {
            self.dom.remove_attribute(node, "class");
        } else {
            self.dom.set_attribute(node, "class", classes);
        }
        true
    }

    fn event_parent(&mut self, node: NodeId) -> Option<NodeId> {
        self.dom.parent(node)
    }

    fn document_node(&mut self) -> NodeId {
        NodeId::ROOT
    }

    fn resolve_import_specifier(&mut self, specifier: &str, referrer: &str) -> Option<String> {
        let spec = specifier.trim();
        if spec.is_empty() {
            return None;
        }
        let referrer = if referrer.trim().is_empty() {
            self.current_url.as_str()
        } else {
            referrer
        };
        if let Some(mapped) = self.import_map.resolve(spec, referrer) {
            return Some(mapped);
        }
        let url_like = Url::parse(spec).is_ok()
            || spec.starts_with('/')
            || spec.starts_with('.')
            || spec.starts_with('#');
        if !url_like {
            return None;
        }
        let base = Url::parse(referrer)
            .ok()
            .unwrap_or_else(|| self.current_url.clone());
        base.join(spec).ok().map(|url| url.to_string())
    }

    fn get_document_cookie(&mut self) -> String {
        if self.opaque_origin {
            return String::new();
        }
        self.net.document_cookie(&self.current_url, unix_now_secs())
    }

    fn set_document_cookie(&mut self, cookie: &str) -> bool {
        if self.opaque_origin {
            return false;
        }
        self.net
            .set_document_cookie(&self.current_url, cookie, unix_now_secs())
    }

    fn computed_style_value(&mut self, node: NodeId, property: &str) -> Option<String> {
        if !self.dom.is_element(node) || self.dom.node(node).is_none() {
            return None;
        }
        let style = self.styles.get(node)?;
        let layout_rect = if self.is_connected(node) {
            if style.box_sizing() == BoxSizing::BorderBox {
                self.layout
                    .node_border_rect(node)
                    .or_else(|| self.layout.node_content_rect(node))
            } else {
                self.layout.node_content_rect(node)
            }
        } else {
            None
        };
        computed_style_value_for(style, layout_rect, property)
    }

    fn computed_style_value_with_pseudo(
        &mut self,
        node: NodeId,
        pseudo: Option<&str>,
        property: &str,
    ) -> Option<String> {
        let Some(pseudo) = pseudo else {
            return self.computed_style_value(node, property);
        };
        if !self.dom.is_element(node) || self.dom.node(node).is_none() {
            return None;
        }
        let pseudo_kind = match pseudo.trim().to_ascii_lowercase().as_str() {
            "::before" | ":before" => PseudoElement::Before,
            "::after" | ":after" => PseudoElement::After,
            _ => return None,
        };
        let style = self.styles.get_pseudo(node, pseudo_kind)?;
        computed_style_value_for(style, None, property)
    }

    fn fetch_module(&mut self, url: &str, source_url: &str) -> Result<FetchBridgeResponse, String> {
        let source = Url::parse(source_url)
            .ok()
            .unwrap_or_else(|| self.current_url.clone());
        let Some(target) = resolve_against(&source, url) else {
            return Err("invalid module URL".to_string());
        };
        if matches!(
            target.scheme(),
            "javascript" | "about" | "blob" | "filesystem"
        ) {
            return Err("blocked by same-origin policy".to_string());
        }
        if matches!(source.scheme(), "http" | "https")
            && !matches!(target.scheme(), "http" | "https" | "data")
        {
            return Err("blocked by same-origin policy".to_string());
        }
        if let Some(csp) = &self.csp
            && !csp.allows(ResourceType::Script, &target, &source)
        {
            return Err("blocked by Content-Security-Policy".to_string());
        }
        self.fetch_cors(
            target,
            source,
            HttpMethod::Get,
            Vec::new(),
            None,
            CorsMode::Cors,
            CredentialsMode::SameOrigin,
            "follow",
            ResourceType::Script,
        )
    }

    fn viewport_size(&mut self) -> (f32, f32) {
        let zoom = if self.zoom.is_finite() && self.zoom > 0.0 {
            self.zoom
        } else {
            1.0
        };
        (
            (self.viewport.width / zoom).max(1.0),
            (self.viewport.height / zoom).max(1.0),
        )
    }

    fn device_pixel_ratio(&mut self) -> f32 {
        let scale = if self.scale_factor.is_finite() && self.scale_factor > 0.0 {
            self.scale_factor
        } else {
            1.0
        };
        let zoom = if self.zoom.is_finite() && self.zoom > 0.0 {
            self.zoom
        } else {
            1.0
        };
        scale * zoom
    }

    fn prefers_dark(&mut self) -> bool {
        self.prefers_dark
    }

    fn prefers_reduced_motion(&mut self) -> bool {
        false
    }

    fn fetch(&mut self, req: &FetchBridgeRequest) -> Result<FetchBridgeResponse, String> {
        let source = req
            .source_url
            .as_deref()
            .and_then(|raw| Url::parse(raw).ok())
            .unwrap_or_else(|| self.current_url.clone());
        let Some(target) = resolve_against(&source, &req.url) else {
            return Err("invalid fetch URL".to_string());
        };
        if matches!(
            target.scheme(),
            "javascript" | "about" | "blob" | "filesystem"
        ) {
            return Err("blocked by same-origin policy".to_string());
        }
        if matches!(source.scheme(), "http" | "https")
            && !matches!(target.scheme(), "http" | "https" | "data")
        {
            return Err("blocked by same-origin policy".to_string());
        }
        if let Some(csp) = &self.csp
            && !csp.allows(ResourceType::Xhr, &target, &source)
        {
            return Err("blocked by Content-Security-Policy".to_string());
        }
        let Some(method) = parse_http_method(&req.method) else {
            return Err(format!("unsupported fetch method: {}", req.method));
        };
        let mut headers = req.headers.clone();
        if let Some(content_type) = &req.content_type
            && !headers
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        {
            headers.push(("content-type".to_string(), content_type.clone()));
        }
        self.fetch_cors(
            target,
            source,
            method,
            headers,
            req.body.clone(),
            parse_cors_mode(&req.mode),
            parse_credentials_mode(&req.credentials),
            &req.redirect,
            ResourceType::Xhr,
        )
    }

    fn send_beacon(&mut self, url: &str, body: &[u8], content_type: Option<&str>) -> bool {
        let source = Url::parse(&self.base_url).unwrap_or_else(|_| self.current_url.clone());
        let Some(target) = resolve_against(&source, url) else {
            return false;
        };
        if !matches!(target.scheme(), "http" | "https") {
            return false;
        }
        if matches!(source.scheme(), "http" | "https")
            && !matches!(target.scheme(), "http" | "https")
        {
            return false;
        }
        if let Some(csp) = &self.csp
            && !csp.allows(ResourceType::Xhr, &target, &source)
        {
            return false;
        }
        let headers = content_type
            .map(|value| vec![("content-type".to_string(), value.to_string())])
            .unwrap_or_default();
        self.fetch_cors(
            target,
            source,
            HttpMethod::Post,
            headers,
            Some(body.to_vec()),
            CorsMode::Cors,
            CredentialsMode::Include,
            "follow",
            ResourceType::Xhr,
        )
        .is_ok()
    }

    fn streaming_fetch_supported(&mut self) -> bool {
        self.stream.is_some()
    }

    fn fetch_start(&mut self, req: &FetchBridgeRequest) -> Result<u64, String> {
        let Some(stream) = self.stream.as_mut() else {
            return Err("streaming fetch unsupported".to_string());
        };
        let source = req
            .source_url
            .as_deref()
            .and_then(|raw| Url::parse(raw).ok())
            .unwrap_or_else(|| self.current_url.clone());
        let Some(target) = resolve_against(&source, &req.url) else {
            return Err("invalid fetch URL".to_string());
        };
        if matches!(
            target.scheme(),
            "javascript" | "about" | "blob" | "filesystem"
        ) {
            return Err("blocked by same-origin policy".to_string());
        }
        if matches!(source.scheme(), "http" | "https")
            && !matches!(target.scheme(), "http" | "https" | "data")
        {
            return Err("blocked by same-origin policy".to_string());
        }
        if let Some(csp) = &self.csp
            && !csp.allows(ResourceType::Xhr, &target, &source)
        {
            return Err("blocked by Content-Security-Policy".to_string());
        }
        let Some(method) = parse_http_method(&req.method) else {
            return Err(format!("unsupported fetch method: {}", req.method));
        };
        let mut headers = req.headers.clone();
        if let Some(content_type) = &req.content_type
            && !headers
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        {
            headers.push(("content-type".to_string(), content_type.clone()));
        }
        let mode = parse_cors_mode(&req.mode);
        let credentials = parse_credentials_mode(&req.credentials);
        let is_data = target.scheme() == "data";
        let origin = origin_of(&source).unwrap_or_else(|| "null".to_string());
        let cors = (!is_data).then(|| CorsRequest::new(mode, credentials, origin));
        let mut request = FetchRequest::get(target.clone())
            .with_method(method)
            .with_resource_type(ResourceType::Xhr)
            .with_source_url(source.clone())
            .with_credentials(true)
            .with_redirect_mode(parse_redirect_mode(&req.redirect));
        if let Some(body) = &req.body
            && method.allows_body()
        {
            request = request.with_body(body.clone());
        }
        for (name, value) in headers {
            if name.trim().is_empty() {
                continue;
            }
            request = request.with_header(name, value);
        }
        if let Some(cors) = cors {
            request = request.with_cors(cors);
        }
        if let Some(token) = &self.cancellation {
            request = request.with_cancellation(token.clone());
        }
        let net = self.net.clone();
        let queue = Arc::clone(stream.queue);
        let id = (*stream.next_id).max(1);
        *stream.next_id = id.wrapping_add(1).max(1);
        let sink = Arc::new(move |event| queue.push(id, event));
        let control = net.start_stream(request, sink).map_err(|e| e.to_string())?;
        stream.streams.insert(
            id,
            crate::stream::ActiveStream {
                control,
                redirect: req.redirect.clone(),
            },
        );
        Ok(id)
    }

    fn stream_cancel(&mut self, stream_id: u64) {
        if let Some(stream) = self.stream.as_mut()
            && let Some(active) = stream.streams.remove(&stream_id)
        {
            active.control.cancel();
        }
    }

    fn stream_pull(&mut self, stream_id: u64) {
        if let Some(stream) = self.stream.as_mut()
            && let Some(active) = stream.streams.get(&stream_id)
        {
            active.control.pull();
        }
    }

    fn navigate(&mut self, url: &str) -> bool {
        let Some(target) = resolve_against(&self.current_url, url) else {
            return false;
        };
        if matches!(target.scheme(), "javascript") {
            return false;
        }
        if matches!(self.current_url.scheme(), "http" | "https")
            && matches!(target.scheme(), "file" | "about")
        {
            return false;
        }
        if !matches!(
            target.scheme(),
            "http" | "https" | "file" | "about" | "data"
        ) {
            return false;
        }
        self.current_url = target.clone();
        self.nav_requests.push(NavRequest::Navigate(target));
        true
    }

    fn current_url(&mut self) -> String {
        self.current_url.to_string()
    }

    fn base_url(&mut self) -> String {
        self.base_url.clone()
    }

    fn current_script(&mut self) -> Option<NodeId> {
        self.current_script
    }

    fn history_state(&mut self) -> String {
        self.history_state.clone()
    }

    fn selection_text(&mut self) -> String {
        self.selection
            .as_ref()
            .map(|selection| {
                self.layout
                    .selection_text(selection.anchor, selection.focus)
            })
            .unwrap_or_default()
    }

    fn clear_selection(&mut self) -> bool {
        if self.selection.is_none() {
            return false;
        }
        *self.selection = None;
        self.dom.bump_generation();
        true
    }

    fn push_state(&mut self, state_json: &str, url: Option<&str>) -> bool {
        let target = match url {
            Some(raw) => match resolve_against(&self.current_url, raw) {
                Some(target) if same_origin(&self.current_url, &target) => target,
                _ => return false,
            },
            None => self.current_url.clone(),
        };
        self.current_url = target.clone();
        self.nav_requests
            .push(NavRequest::PushState(target, state_json.to_string()));
        true
    }

    fn replace_state(&mut self, state_json: &str, url: Option<&str>) -> bool {
        let target = match url {
            Some(raw) => match resolve_against(&self.current_url, raw) {
                Some(target) if same_origin(&self.current_url, &target) => target,
                _ => return false,
            },
            None => self.current_url.clone(),
        };
        self.current_url = target.clone();
        self.nav_requests
            .push(NavRequest::ReplaceState(target, state_json.to_string()));
        true
    }

    fn history_back(&mut self) -> bool {
        self.nav_requests.push(NavRequest::Back);
        true
    }

    fn history_forward(&mut self) -> bool {
        self.nav_requests.push(NavRequest::Forward);
        true
    }

    fn history_length(&mut self) -> usize {
        self.history_length.max(1)
    }

    fn reload_document(&mut self) -> bool {
        self.nav_requests.push(NavRequest::Reload);
        true
    }

    fn replace_location(&mut self, url: &str) -> bool {
        let Some(target) = resolve_against(&self.current_url, url) else {
            return false;
        };
        if matches!(target.scheme(), "javascript" | "blob" | "filesystem") {
            return false;
        }
        if matches!(self.current_url.scheme(), "http" | "https")
            && matches!(target.scheme(), "file" | "about")
        {
            return false;
        }
        if !matches!(
            target.scheme(),
            "http" | "https" | "file" | "about" | "data"
        ) {
            return false;
        }
        self.current_url = target.clone();
        self.nav_requests.push(NavRequest::Replace(target));
        true
    }

    fn open_new_tab(&mut self, url: &str) -> bool {
        let Some(target) = resolve_against(&self.current_url, url) else {
            return false;
        };
        if !matches!(
            target.scheme(),
            "http" | "https" | "file" | "about" | "data"
        ) {
            return false;
        }
        self.nav_requests.push(NavRequest::OpenTab(target));
        true
    }

    fn local_storage_get(&mut self, key: &str) -> Option<String> {
        if self.opaque_origin {
            return None;
        }
        self.local_storage.get(key).cloned()
    }

    fn local_storage_set(&mut self, key: &str, value: &str) -> bool {
        if self.opaque_origin {
            return false;
        }
        self.local_storage
            .insert(key.to_string(), value.to_string());
        true
    }

    fn local_storage_remove(&mut self, key: &str) -> bool {
        if self.opaque_origin {
            return false;
        }
        self.local_storage.remove(key);
        true
    }

    fn local_storage_clear(&mut self) -> bool {
        if self.opaque_origin {
            return false;
        }
        self.local_storage.clear();
        true
    }

    fn local_storage_keys(&mut self) -> Vec<String> {
        if self.opaque_origin {
            return Vec::new();
        }
        self.local_storage.keys().cloned().collect()
    }

    fn console_log(&mut self, level: &str, message: &str) {
        tracing::debug!(target: "browser_engine::js", level, message, "console");
    }

    fn set_document_title(&mut self, title: &str) -> bool {
        self.sync_title_element(title);
        self.title = Some(title.to_string());
        true
    }

    fn active_element(&mut self) -> Option<NodeId> {
        self.active
    }

    fn get_value(&mut self, node: NodeId) -> Option<String> {
        if let Some(state) = self.dom.form_state(node) {
            match state {
                FormControlState::Text { value, .. } | FormControlState::TextArea { value, .. } => {
                    return Some(value.clone());
                }
                FormControlState::Select {
                    selected_index,
                    options,
                    ..
                } => {
                    return Some(
                        options
                            .get(*selected_index)
                            .map(|option| option.value.clone())
                            .unwrap_or_default(),
                    );
                }
                FormControlState::Checkbox { .. } | FormControlState::Radio { .. } => {}
            }
        }
        self.dom.get_attribute(node, "value").map(str::to_string)
    }

    fn set_value(&mut self, node: NodeId, value: &str) -> bool {
        if let Some(state) = self.dom.form_state(node).cloned() {
            match state {
                FormControlState::Text {
                    placeholder,
                    input_type,
                    ..
                } => {
                    self.dom.set_form_state(
                        node,
                        FormControlState::Text {
                            value: value.to_string(),
                            cursor: value.chars().count(),
                            selection: None,
                            placeholder,
                            input_type,
                        },
                    );
                    return true;
                }
                FormControlState::TextArea { scroll_y, .. } => {
                    self.dom.set_form_state(
                        node,
                        FormControlState::TextArea {
                            value: value.to_string(),
                            cursor: value.chars().count(),
                            selection: None,
                            scroll_y,
                        },
                    );
                    return true;
                }
                FormControlState::Select { options, .. } => {
                    let selected_index = options
                        .iter()
                        .position(|option| option.value == value)
                        .unwrap_or(0);
                    let options = options
                        .into_iter()
                        .enumerate()
                        .map(|(i, mut option)| {
                            option.selected = i == selected_index;
                            option
                        })
                        .collect();
                    self.dom.set_form_state(
                        node,
                        FormControlState::Select {
                            selected_index,
                            is_open: false,
                            options,
                        },
                    );
                    return true;
                }
                FormControlState::Checkbox { .. } | FormControlState::Radio { .. } => {
                    if self.dom.is_element(node) {
                        self.dom.set_attribute(node, "value", value);
                        return true;
                    }
                    return false;
                }
            }
        }
        if self.dom.is_element(node) {
            self.dom.set_attribute(node, "value", value);
            return true;
        }
        false
    }

    fn element_click(&mut self, node: NodeId) -> bool {
        if !self.dom.is_connected(node) {
            return false;
        }
        let anchor = crate::forms::nearest_ancestor(self.dom, node, |dom, id| {
            dom.tag_name(id)
                .is_some_and(|tag| tag.eq_ignore_ascii_case("a"))
                && dom.has_attribute(id, "href")
        });
        if let Some(anchor) = anchor {
            let href = self
                .dom
                .get_attribute(anchor, "href")
                .map(str::to_string)
                .unwrap_or_default();
            let target = self
                .dom
                .get_attribute(anchor, "target")
                .map(str::to_string)
                .unwrap_or_default();
            let ok = if target.trim().eq_ignore_ascii_case("_blank") {
                self.open_new_tab(&href)
            } else {
                self.navigate(&href)
            };
            if ok {
                self.dom.bump_generation();
                return true;
            }
        }
        let tag = self.dom.tag_name(node).map(|tag| tag.to_ascii_lowercase());
        match tag.as_deref() {
            Some("input") => {
                let kind = self
                    .dom
                    .get_attribute(node, "type")
                    .map(|value| value.trim().to_ascii_lowercase())
                    .filter(|value| !value.is_empty())
                    .unwrap_or_else(|| "text".to_string());
                match kind.as_str() {
                    "checkbox" => {
                        crate::forms::toggle_checkbox(self.dom, node);
                        self.dom.bump_generation();
                        true
                    }
                    "radio" => {
                        crate::forms::select_radio(self.dom, node);
                        self.dom.bump_generation();
                        true
                    }
                    "submit" | "image" => {
                        if let Some(form) = crate::forms::owning_form(self.dom, node) {
                            self.form_submit(form, Some(node))
                        } else {
                            false
                        }
                    }
                    "reset" => {
                        if let Some(form) = crate::forms::owning_form(self.dom, node) {
                            self.form_reset(form)
                        } else {
                            false
                        }
                    }
                    _ => false,
                }
            }
            Some("button") => {
                let kind = self
                    .dom
                    .get_attribute(node, "type")
                    .map(|value| value.trim().to_ascii_lowercase())
                    .unwrap_or_default();
                if kind == "button" {
                    false
                } else if kind == "reset" {
                    if let Some(form) = crate::forms::owning_form(self.dom, node) {
                        self.form_reset(form)
                    } else {
                        false
                    }
                } else if let Some(form) = crate::forms::owning_form(self.dom, node) {
                    self.form_submit(form, Some(node))
                } else {
                    false
                }
            }
            Some("label") => {
                let scope = self.dom.tree_root(node).unwrap_or(NodeId::ROOT);
                let control = self
                    .dom
                    .get_attribute(node, "for")
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .and_then(|id| self.dom.get_element_by_id_in(scope, id))
                    .or_else(|| {
                        self.dom.descendants(node).into_iter().find(|candidate| {
                            self.dom.tag_name(*candidate).is_some_and(|tag| {
                                matches!(
                                    tag.to_ascii_lowercase().as_str(),
                                    "input" | "button" | "select" | "textarea"
                                )
                            })
                        })
                    });
                control.is_some_and(|control| self.element_click(control))
            }
            _ => false,
        }
    }

    fn form_submit(&mut self, form: NodeId, submitter: Option<NodeId>) -> bool {
        if !self
            .dom
            .tag_name(form)
            .is_some_and(|tag| tag.eq_ignore_ascii_case("form"))
        {
            return false;
        }
        if let Some(submitter) = submitter
            && !self.dom.is_element(submitter)
        {
            return false;
        }
        self.nav_requests
            .push(NavRequest::FormSubmit { form, submitter });
        true
    }

    fn form_reset(&mut self, form: NodeId) -> bool {
        if !self
            .dom
            .tag_name(form)
            .is_some_and(|tag| tag.eq_ignore_ascii_case("form"))
        {
            return false;
        }
        crate::forms::reset_form(self.dom, form);
        self.dom.bump_generation();
        true
    }

    fn get_checked(&mut self, node: NodeId) -> bool {
        match self.dom.form_state(node) {
            Some(FormControlState::Checkbox { checked })
            | Some(FormControlState::Radio { checked, .. }) => *checked,
            _ => self.dom.has_attribute(node, "checked"),
        }
    }

    fn set_checked(&mut self, node: NodeId, checked: bool) -> bool {
        match self.dom.form_state(node).cloned() {
            Some(FormControlState::Checkbox { .. }) => {
                self.dom
                    .set_form_state(node, FormControlState::Checkbox { checked });
                true
            }
            Some(FormControlState::Radio { name, .. }) => {
                self.dom
                    .set_form_state(node, FormControlState::Radio { checked, name });
                true
            }
            _ => {
                if !self.dom.is_element(node) {
                    return false;
                }
                if checked {
                    self.dom.set_attribute(node, "checked", "");
                } else {
                    self.dom.remove_attribute(node, "checked");
                }
                true
            }
        }
    }

    fn frame_op(&mut self, frame: u32, op: &str, args_json: &str) -> String {
        let args: Vec<serde_json::Value> = serde_json::from_str::<serde_json::Value>(args_json)
            .ok()
            .and_then(|value| value.as_array().cloned())
            .unwrap_or_default();
        let arg_u32 = |index: usize| -> Option<u32> {
            args.get(index)
                .and_then(serde_json::Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
        };
        let arg_str = |index: usize| -> String {
            args.get(index)
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        let target = FrameId(frame);
        let node = NodeId(arg_u32(0).unwrap_or(0));
        let result = match op {
            "currentFrameId" => {
                let value = self
                    .world
                    .as_ref()
                    .map_or(self.frame_id.raw(), |w| w.local_frame.raw());
                serde_json::json!(value)
            }
            "currentOrigin" => {
                let origin = if self.opaque_origin {
                    "null".to_string()
                } else if let Some(world) = self.world.as_ref() {
                    frame_origin_string(&world.local_origin)
                } else {
                    origin_of(&self.current_url).unwrap_or_else(|| "null".to_string())
                };
                serde_json::json!(origin)
            }
            "frameParent" => {
                let value = self
                    .world
                    .as_ref()
                    .map_or(-1, |world| world.frame_parent(target));
                serde_json::json!(value)
            }
            "frameChildren" => {
                let list: Vec<u32> = self
                    .world
                    .as_ref()
                    .map(|world| {
                        world
                            .frame_children(target)
                            .into_iter()
                            .map(FrameId::raw)
                            .collect()
                    })
                    .unwrap_or_default();
                serde_json::json!(list)
            }
            "frameName" => {
                let value = self
                    .world
                    .as_ref()
                    .map(|world| world.frame_name(target))
                    .unwrap_or_default();
                serde_json::json!(value)
            }
            "frameUrl" => {
                let value = self
                    .world
                    .as_ref()
                    .map(|world| world.frame_url(target))
                    .unwrap_or_else(|| self.current_url.to_string());
                serde_json::json!(value)
            }
            "frameOrigin" => {
                let value = self
                    .world
                    .as_ref()
                    .and_then(|world| world.frame_origin(target))
                    .map(|origin| frame_origin_string(&origin))
                    .unwrap_or_else(|| "null".to_string());
                serde_json::json!(value)
            }
            "frameOwner" => self
                .world
                .as_ref()
                .and_then(|world| world.frame_owner(target))
                .map(|(parent, owner)| serde_json::json!([parent.raw(), owner.raw()]))
                .unwrap_or(serde_json::Value::Null),
            "frameForOwner" => {
                let owner = NodeId(arg_u32(0).unwrap_or(0));
                let existing = self
                    .world
                    .as_ref()
                    .and_then(|world| world.frame_for_owner(target, owner));
                let value = existing
                    .or_else(|| self.materialize_frame_for_owner(target, owner))
                    .map_or(-1, |id| id.raw() as i64);
                serde_json::json!(value)
            }
            "frameHistoryState" => {
                let value = if let Some(world) = self.world.as_ref() {
                    if target == world.local_frame {
                        self.history_state.clone()
                    } else {
                        world
                            .frames
                            .get(target)
                            .map(|doc| doc.history_state.clone())
                            .unwrap_or_else(|| "null".to_string())
                    }
                } else {
                    "null".to_string()
                };
                serde_json::json!(value)
            }
            "frameHistoryLength" => {
                serde_json::json!(1u32)
            }
            "frameHistoryPushState" | "frameHistoryReplaceState" => {
                let state = arg_str(0);
                let raw_url = args
                    .get(1)
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string);
                let ok = if let Some(world) = self.world.as_mut() {
                    if target == world.local_frame || target == FrameId::ROOT {
                        false
                    } else {
                        let local_origin = world.local_origin.clone();
                        let target_origin = world.frame_origin(target);
                        let same = local_origin != FrameOrigin::Opaque
                            && target_origin.as_ref() == Some(&local_origin);
                        if !same {
                            false
                        } else {
                            let current_url = world.frames.get(target).map(|doc| doc.url.clone());
                            let base = world.frame_base_url(target);
                            match (current_url, base) {
                                (Some(current_url), Some(base)) => {
                                    let new_url = match raw_url {
                                        Some(raw) => match resolve_against(&base, &raw) {
                                            Some(url) => url,
                                            None => return "false".to_string(),
                                        },
                                        None => current_url,
                                    };
                                    let url_origin_ok = match &local_origin {
                                        FrameOrigin::Tuple(tuple) => origin_of(&new_url)
                                            .is_some_and(|origin| origin == *tuple),
                                        FrameOrigin::Opaque => false,
                                    };
                                    if url_origin_ok && let Some(doc) = world.frames.get_mut(target)
                                    {
                                        doc.url = new_url.clone();
                                        if !doc.has_base_element {
                                            doc.base_url = new_url;
                                        }
                                        doc.history_state = state;
                                        true
                                    } else {
                                        false
                                    }
                                }
                                _ => false,
                            }
                        }
                    }
                } else {
                    false
                };
                serde_json::json!(ok)
            }
            "frameChildByName" => {
                let name = arg_str(0);
                let value = self
                    .world
                    .as_ref()
                    .and_then(|world| world.frame_child_by_name(target, &name))
                    .map_or(-1, |id| id.raw() as i64);
                serde_json::json!(value)
            }
            "frameTitle" => {
                let value = self
                    .world
                    .as_ref()
                    .map(|world| world.frame_title(target))
                    .unwrap_or_default();
                serde_json::json!(value)
            }
            "setFrameTitle" => {
                let title = arg_str(0);
                let ok = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            let mut existing = None;
                            for node in doc.dom.descendants(NodeId::ROOT) {
                                if doc
                                    .dom
                                    .tag_name(node)
                                    .is_some_and(|tag| tag.eq_ignore_ascii_case("title"))
                                {
                                    existing = Some(node);
                                    break;
                                }
                            }
                            let title_node = match existing {
                                Some(node) => node,
                                None => {
                                    let mut head = None;
                                    let mut html = None;
                                    for node in doc.dom.descendants(NodeId::ROOT) {
                                        let Some(tag) = doc.dom.tag_name(node) else {
                                            continue;
                                        };
                                        if head.is_none() && tag.eq_ignore_ascii_case("head") {
                                            head = Some(node);
                                        }
                                        if html.is_none() && tag.eq_ignore_ascii_case("html") {
                                            html = Some(node);
                                        }
                                    }
                                    let head = match head {
                                        Some(head) => head,
                                        None => {
                                            let new_head =
                                                doc.dom.create_element_owned(NodeId::ROOT, "head");
                                            match html {
                                                Some(html) => doc.dom.append_child(html, new_head),
                                                None => {
                                                    let new_html = doc
                                                        .dom
                                                        .create_element_owned(NodeId::ROOT, "html");
                                                    doc.dom.append_child(NodeId::ROOT, new_html);
                                                    doc.dom.append_child(new_html, new_head);
                                                }
                                            }
                                            new_head
                                        }
                                    };
                                    let new_title =
                                        doc.dom.create_element_owned(NodeId::ROOT, "title");
                                    doc.dom.append_child(head, new_title);
                                    new_title
                                }
                            };
                            for child in doc.dom.child_ids(title_node) {
                                doc.dom.destroy_subtree(child);
                            }
                            if title.is_empty() {
                                doc.dom.bump_generation();
                            } else {
                                let text = doc.dom.create_text_owned(NodeId::ROOT, &title);
                                doc.dom.append_child(title_node, text);
                            }
                            *doc.title = title.clone();
                            (true, true)
                        })
                    })
                    .unwrap_or(false);
                serde_json::json!(ok)
            }
            "frameNavigate" => {
                let raw = arg_str(0);
                let replace = args
                    .get(1)
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                let ok = if let Some(world) = self.world.as_mut() {
                    let base = world.frame_base_url(target);
                    let Some(base) = base else {
                        return "false".to_string();
                    };
                    let Some(url) = resolve_against(&base, &raw) else {
                        return "false".to_string();
                    };
                    if matches!(url.scheme(), "javascript" | "blob" | "filesystem") {
                        return "false".to_string();
                    }
                    if matches!(base.scheme(), "http" | "https")
                        && !matches!(url.scheme(), "http" | "https" | "data" | "about")
                    {
                        return "false".to_string();
                    }
                    let source = world.local_frame;
                    world.remote_navs.push(RemoteFrameNav {
                        frame: target,
                        url,
                        replace,
                        source,
                    });
                    true
                } else {
                    false
                };
                serde_json::json!(ok)
            }
            "postMessage" => {
                let target_frame = target;
                let target_origin = arg_str(0);
                let data_json = arg_str(1);
                let ok = if let Some(world) = self.world.as_mut() {
                    let Some(target_origin_value) = world.frame_origin(target_frame) else {
                        return "false".to_string();
                    };
                    let target_origin_text = frame_origin_string(&target_origin_value);
                    let sender_origin = frame_origin_string(&world.local_origin);
                    let effective = if target_origin == "/" {
                        sender_origin.clone()
                    } else {
                        target_origin.clone()
                    };
                    let allowed = if effective == "*" {
                        true
                    } else if target_origin == "/" {
                        effective != "null" && effective == target_origin_text
                    } else {
                        let normalized =
                            Url::parse(&effective).ok().and_then(|url| origin_of(&url));
                        match (normalized, target_origin_value.tuple()) {
                            (Some(sent), Some(target)) => sent == *target,
                            _ => false,
                        }
                    };
                    if !allowed {
                        false
                    } else {
                        let from = world.local_frame;
                        let origin = if world.local_origin == FrameOrigin::Opaque {
                            "null".to_string()
                        } else {
                            sender_origin
                        };
                        world.messages.push(PendingFrameMessage {
                            from,
                            target: target_frame,
                            data_json,
                            origin,
                        });
                        true
                    }
                } else {
                    false
                };
                serde_json::json!(ok)
            }
            "frameCookie" => {
                let (url, origin) = if target == self.frame_id {
                    (
                        self.current_url.clone(),
                        if self.opaque_origin {
                            FrameOrigin::Opaque
                        } else {
                            FrameOrigin::from_url(&self.current_url)
                        },
                    )
                } else if let Some(world) = self.world.as_ref() {
                    let origin = world.frame_origin(target).unwrap_or(FrameOrigin::Opaque);
                    let url = world
                        .frame_url(target)
                        .parse::<Url>()
                        .unwrap_or_else(|_| self.current_url.clone());
                    (url, origin)
                } else {
                    (self.current_url.clone(), FrameOrigin::Opaque)
                };
                let value = if origin == FrameOrigin::Opaque {
                    String::new()
                } else {
                    self.net.document_cookie(&url, unix_now_secs())
                };
                serde_json::json!(value)
            }
            "setFrameCookie" => {
                let cookie = arg_str(0);
                let (url, origin) = if target == self.frame_id {
                    (
                        self.current_url.clone(),
                        if self.opaque_origin {
                            FrameOrigin::Opaque
                        } else {
                            FrameOrigin::from_url(&self.current_url)
                        },
                    )
                } else if let Some(world) = self.world.as_ref() {
                    let origin = world.frame_origin(target).unwrap_or(FrameOrigin::Opaque);
                    let url = world
                        .frame_url(target)
                        .parse::<Url>()
                        .unwrap_or_else(|_| self.current_url.clone());
                    (url, origin)
                } else {
                    (self.current_url.clone(), FrameOrigin::Opaque)
                };
                let ok = origin != FrameOrigin::Opaque
                    && self.net.set_document_cookie(&url, &cookie, unix_now_secs());
                serde_json::json!(ok)
            }
            "nodeKind" => {
                let value = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            let kind = if node == NodeId::ROOT {
                                9u8
                            } else if let Some(data) = doc.dom.node(node) {
                                match &data.data {
                                    NodeData::Document { .. } => 9,
                                    NodeData::Element(_) => 1,
                                    NodeData::Text(_) => 3,
                                    NodeData::Comment(_) => 8,
                                    NodeData::DocumentFragment | NodeData::ShadowRoot(_) => 11,
                                    NodeData::Doctype { .. } => 10,
                                }
                            } else {
                                0
                            };
                            (kind, false)
                        })
                    })
                    .unwrap_or(0);
                serde_json::json!(value)
            }
            "tagName" => {
                let value = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            (doc.dom.tag_name(node).map(str::to_string), false)
                        })
                    })
                    .flatten();
                serde_json::json!(value)
            }
            "namespaceURI" => {
                let value =
                    self.world
                        .as_mut()
                        .and_then(|world| {
                            world.with_parts(target, |doc| {
                                let ns = doc.dom.element_data(node).map(|element| {
                                    match element.namespace {
                                        Namespace::Html => {
                                            "http://www.w3.org/1999/xhtml".to_string()
                                        }
                                        Namespace::Svg => "http://www.w3.org/2000/svg".to_string(),
                                        Namespace::MathMl => {
                                            "http://www.w3.org/1998/Math/MathML".to_string()
                                        }
                                        Namespace::Xml => String::new(),
                                    }
                                });
                                (ns, false)
                            })
                        })
                        .flatten();
                serde_json::json!(value)
            }
            "ownerDocument" => {
                let value = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            (doc.dom.owner_document_of(node).map(|id| id.raw()), false)
                        })
                    })
                    .flatten();
                serde_json::json!(value)
            }
            "parentNode" => {
                let value = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            (doc.dom.parent(node).map(|id| id.raw()), false)
                        })
                    })
                    .flatten();
                serde_json::json!(value)
            }
            "childNodes" => {
                let value: Vec<u32> = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            (
                                doc.dom
                                    .child_ids(node)
                                    .into_iter()
                                    .map(|id| id.raw())
                                    .collect(),
                                false,
                            )
                        })
                    })
                    .unwrap_or_default();
                serde_json::json!(value)
            }
            "nextSibling" => {
                let value = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            (doc.dom.next_sibling(node).map(|id| id.raw()), false)
                        })
                    })
                    .flatten();
                serde_json::json!(value)
            }
            "previousSibling" => {
                let value = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            (doc.dom.prev_sibling(node).map(|id| id.raw()), false)
                        })
                    })
                    .flatten();
                serde_json::json!(value)
            }
            "textContent" => {
                let value = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            let text = doc.dom.node(node).map(|data| match &data.data {
                                NodeData::Text(value) | NodeData::Comment(value) => value.clone(),
                                _ => doc.dom.text_content(node),
                            });
                            (text, false)
                        })
                    })
                    .flatten();
                serde_json::json!(value)
            }
            "setTextContent" => {
                let text = arg_str(1);
                let ok = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            let ok = dom_set_text_content(doc.dom, node, &text);
                            (ok, ok)
                        })
                    })
                    .unwrap_or(false);
                serde_json::json!(ok)
            }
            "innerHTML" => {
                let value = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| (doc.dom.inner_html(node), false))
                    })
                    .flatten();
                serde_json::json!(value)
            }
            "setInnerHTML" => {
                let html = arg_str(1);
                let ok = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            if doc.dom.node(node).is_none() {
                                return (false, false);
                            }
                            browser_html::parse_fragment_into(doc.dom, node, &html);
                            (true, true)
                        })
                    })
                    .unwrap_or(false);
                serde_json::json!(ok)
            }
            "outerHTML" => {
                let value = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            (
                                doc.dom.node(node).map(|_| doc.dom.to_html_subtree(node)),
                                false,
                            )
                        })
                    })
                    .flatten();
                serde_json::json!(value)
            }
            "getAttribute" => {
                let name = arg_str(1);
                let value = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            (
                                doc.dom.get_attribute(node, &name).map(str::to_string),
                                false,
                            )
                        })
                    })
                    .flatten();
                serde_json::json!(value)
            }
            "setAttribute" => {
                let name = arg_str(1);
                let value = arg_str(2);
                let ok = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            if !doc.dom.is_element(node) {
                                return (false, false);
                            }
                            doc.dom.set_attribute(node, &name, &value);
                            (true, true)
                        })
                    })
                    .unwrap_or(false);
                serde_json::json!(ok)
            }
            "removeAttribute" => {
                let name = arg_str(1);
                let ok = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            if !doc.dom.is_element(node) {
                                return (false, false);
                            }
                            doc.dom.remove_attribute(node, &name);
                            (true, true)
                        })
                    })
                    .unwrap_or(false);
                serde_json::json!(ok)
            }
            "getAttributeNames" => {
                let value: Vec<String> = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            (
                                doc.dom
                                    .attributes(node)
                                    .iter()
                                    .map(|attr| doc.dom.resolve(attr.name).to_string())
                                    .collect(),
                                false,
                            )
                        })
                    })
                    .unwrap_or_default();
                serde_json::json!(value)
            }
            "getStyle" => {
                let prop = arg_str(1);
                let value =
                    self.world
                        .as_mut()
                        .and_then(|world| {
                            world.with_parts(target, |doc| {
                                if doc.dom.node(node).is_none() {
                                    return (None, false);
                                }
                                let style = doc.dom.get_attribute(node, "style").unwrap_or("");
                                let want = prop.trim();
                                let found = style_declarations(style).into_iter().find_map(
                                    |(name, value)| {
                                        let matches = if want.starts_with("--") {
                                            name == want
                                        } else {
                                            name.eq_ignore_ascii_case(want)
                                        };
                                        matches.then_some(value)
                                    },
                                );
                                (found, false)
                            })
                        })
                        .flatten();
                serde_json::json!(value)
            }
            "setStyle" => {
                let prop = arg_str(1);
                let value = arg_str(2);
                let ok = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            let ok = dom_set_style(doc.dom, node, &prop, &value);
                            (ok, ok)
                        })
                    })
                    .unwrap_or(false);
                serde_json::json!(ok)
            }
            "getClassList" => {
                let value = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            (
                                doc.dom.get_attribute(node, "class").map(str::to_string),
                                false,
                            )
                        })
                    })
                    .flatten();
                serde_json::json!(value)
            }
            "setClassList" => {
                let classes = arg_str(1);
                let ok = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            if !doc.dom.is_element(node) {
                                return (false, false);
                            }
                            if classes.trim().is_empty() {
                                doc.dom.remove_attribute(node, "class");
                            } else {
                                doc.dom.set_attribute(node, "class", &classes);
                            }
                            (true, true)
                        })
                    })
                    .unwrap_or(false);
                serde_json::json!(ok)
            }
            "querySelectorIn" => {
                let selector = arg_str(1);
                let value = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            (
                                browser_css::query_selector_in(doc.dom, node, &selector)
                                    .map(|id| id.raw()),
                                false,
                            )
                        })
                    })
                    .flatten();
                serde_json::json!(value)
            }
            "querySelectorAllIn" => {
                let selector = arg_str(1);
                let value: Vec<u32> = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            (
                                browser_css::query_selector_all_in(doc.dom, node, &selector)
                                    .into_iter()
                                    .map(|id| id.raw())
                                    .collect(),
                                false,
                            )
                        })
                    })
                    .unwrap_or_default();
                serde_json::json!(value)
            }
            "getElementByIdIn" => {
                let id = arg_str(1);
                let value = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            (
                                doc.dom.get_element_by_id_in(node, &id).map(|id| id.raw()),
                                false,
                            )
                        })
                    })
                    .flatten();
                serde_json::json!(value)
            }
            "getElementsByTagNameIn" => {
                let tag = arg_str(1);
                let value: Vec<u32> = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            let want = tag.trim();
                            (
                                doc.dom
                                    .descendants(node)
                                    .into_iter()
                                    .filter(|id| {
                                        doc.dom.tag_name(*id).is_some_and(|name| {
                                            want == "*" || name.eq_ignore_ascii_case(want)
                                        })
                                    })
                                    .map(|id| id.raw())
                                    .collect(),
                                false,
                            )
                        })
                    })
                    .unwrap_or_default();
                serde_json::json!(value)
            }
            "getElementsByClassNameIn" => {
                let class = arg_str(1);
                let value: Vec<u32> = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            let want = class.trim();
                            if want.is_empty() {
                                return (Vec::new(), false);
                            }
                            (
                                doc.dom
                                    .descendants(node)
                                    .into_iter()
                                    .filter(|id| {
                                        doc.dom.get_attribute(*id, "class").is_some_and(|value| {
                                            value.split_whitespace().any(|token| token == want)
                                        })
                                    })
                                    .map(|id| id.raw())
                                    .collect(),
                                false,
                            )
                        })
                    })
                    .unwrap_or_default();
                serde_json::json!(value)
            }
            "createElement" => {
                let tag = arg_str(0);
                let value = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            let id = doc.dom.create_element_owned(NodeId::ROOT, &tag);
                            (Some(id.raw()), true)
                        })
                    })
                    .flatten();
                serde_json::json!(value)
            }
            "createElementNS" => {
                let tag = arg_str(0);
                let namespace = arg_str(1);
                let value = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            let ns = namespace_from_str(&namespace);
                            let id = doc.dom.create_element_ns_owned(NodeId::ROOT, &tag, ns);
                            (Some(id.raw()), true)
                        })
                    })
                    .flatten();
                serde_json::json!(value)
            }
            "createTextNode" => {
                let text = arg_str(0);
                let value = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            let id = doc.dom.create_text_owned(NodeId::ROOT, &text);
                            (Some(id.raw()), true)
                        })
                    })
                    .flatten();
                serde_json::json!(value)
            }
            "createComment" => {
                let text = arg_str(0);
                let value = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            let id = doc.dom.create_comment_owned(NodeId::ROOT, &text);
                            (Some(id.raw()), true)
                        })
                    })
                    .flatten();
                serde_json::json!(value)
            }
            "createFragment" => {
                let value = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            let id = doc.dom.create_fragment_in(NodeId::ROOT);
                            (Some(id.raw()), true)
                        })
                    })
                    .flatten();
                serde_json::json!(value)
            }
            "appendChild" => {
                let child = NodeId(arg_u32(1).unwrap_or(0));
                let ok = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            if doc.dom.node(node).is_none()
                                || doc.dom.node(child).is_none()
                                || child == NodeId::ROOT
                            {
                                return (false, false);
                            }
                            doc.dom.append_child(node, child);
                            let ok = doc.dom.parent(child) == Some(node);
                            (ok, ok)
                        })
                    })
                    .unwrap_or(false);
                serde_json::json!(ok)
            }
            "insertBefore" => {
                let child = NodeId(arg_u32(1).unwrap_or(0));
                let reference = arg_u32(2).map(NodeId);
                let ok = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            if doc.dom.node(node).is_none()
                                || doc.dom.node(child).is_none()
                                || child == NodeId::ROOT
                            {
                                return (false, false);
                            }
                            doc.dom.insert_before(node, child, reference);
                            let ok = doc.dom.parent(child) == Some(node);
                            (ok, ok)
                        })
                    })
                    .unwrap_or(false);
                serde_json::json!(ok)
            }
            "removeChild" => {
                let child = NodeId(arg_u32(1).unwrap_or(0));
                let ok = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            if doc.dom.parent(child) != Some(node) {
                                return (false, false);
                            }
                            doc.dom.remove_child(node, child);
                            (true, true)
                        })
                    })
                    .unwrap_or(false);
                serde_json::json!(ok)
            }
            "removeNode" => {
                let ok = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            let Some(parent) = doc.dom.parent(node) else {
                                return (false, false);
                            };
                            doc.dom.remove_child(parent, node);
                            (true, true)
                        })
                    })
                    .unwrap_or(false);
                serde_json::json!(ok)
            }
            "nodeRectViewport" | "nodeContentRectViewport" => {
                let value = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            let rect = if op == "nodeRectViewport" {
                                doc.layout.node_rect(node)
                            } else {
                                doc.layout.node_content_rect(node)
                            };
                            let shift = doc.layout.node_scroll_shift(node);
                            (
                                rect.map(|rect| {
                                    vec![
                                        rect.x - shift.x - doc.scroll.x,
                                        rect.y - shift.y - doc.scroll.y,
                                        rect.width,
                                        rect.height,
                                    ]
                                }),
                                false,
                            )
                        })
                    })
                    .flatten();
                serde_json::json!(value)
            }
            "nodeClientRectsViewport" => {
                let value: Vec<Vec<f32>> = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            let shift = doc.layout.node_scroll_shift(node);
                            let mut fragments = doc.layout.node_fragments(node);
                            if fragments.is_empty() {
                                fragments = doc.layout.node_rect(node).into_iter().collect();
                            }
                            (
                                fragments
                                    .into_iter()
                                    .map(|rect| {
                                        vec![
                                            rect.x - shift.x - doc.scroll.x,
                                            rect.y - shift.y - doc.scroll.y,
                                            rect.width,
                                            rect.height,
                                        ]
                                    })
                                    .collect(),
                                false,
                            )
                        })
                    })
                    .unwrap_or_default();
                serde_json::json!(value)
            }
            "scrollOffset" => {
                let value = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| (vec![doc.scroll.x, doc.scroll.y], false))
                    })
                    .unwrap_or_else(|| vec![0.0, 0.0]);
                serde_json::json!(value)
            }
            "elementScrollOffset" => {
                let value = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            let offset = doc.layout.inner_scroll(node);
                            (vec![offset.x, offset.y], false)
                        })
                    })
                    .unwrap_or_else(|| vec![0.0, 0.0]);
                serde_json::json!(value)
            }
            "elementScrollTo" => {
                let x = args
                    .get(1)
                    .and_then(serde_json::Value::as_f64)
                    .map(|value| value as f32)
                    .filter(|value| value.is_finite());
                let y = args
                    .get(2)
                    .and_then(serde_json::Value::as_f64)
                    .map(|value| value as f32)
                    .filter(|value| value.is_finite());
                let mut changed = false;
                let value = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        let result = world.with_parts(target, |doc| {
                            let Some(max) = doc.layout.max_inner_scroll(node) else {
                                return (false, false);
                            };
                            let current = doc.layout.inner_scroll(node);
                            let x = x.unwrap_or(current.x).clamp(0.0, max.x);
                            let y = y.unwrap_or(current.y).clamp(0.0, max.y);
                            let next = Point::new(x, y);
                            if next == current {
                                return (true, false);
                            }
                            if next.x == 0.0 && next.y == 0.0 {
                                doc.inner_scroll.remove(&node);
                            } else {
                                doc.inner_scroll.insert(node, next);
                            }
                            doc.layout.set_inner_scroll_offset(node, next);
                            changed = true;
                            (true, false)
                        });
                        if changed {
                            world.inner_scroll_events.push((target, node));
                        }
                        result
                    })
                    .unwrap_or(false);
                serde_json::json!(value)
            }
            "elementScrollBy" => {
                let dx = args
                    .get(1)
                    .and_then(serde_json::Value::as_f64)
                    .map(|value| value as f32)
                    .filter(|value| value.is_finite())
                    .unwrap_or(0.0);
                let dy = args
                    .get(2)
                    .and_then(serde_json::Value::as_f64)
                    .map(|value| value as f32)
                    .filter(|value| value.is_finite())
                    .unwrap_or(0.0);
                let mut changed = false;
                let value = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        let result = world.with_parts(target, |doc| {
                            let Some(max) = doc.layout.max_inner_scroll(node) else {
                                return (false, false);
                            };
                            let current = doc.layout.inner_scroll(node);
                            let raw_x = current.x + dx;
                            let raw_y = current.y + dy;
                            let raw_x = if raw_x.is_finite() {
                                raw_x
                            } else if dx > 0.0 {
                                f32::MAX
                            } else {
                                0.0
                            };
                            let raw_y = if raw_y.is_finite() {
                                raw_y
                            } else if dy > 0.0 {
                                f32::MAX
                            } else {
                                0.0
                            };
                            let next = Point::new(raw_x.clamp(0.0, max.x), raw_y.clamp(0.0, max.y));
                            if next == current {
                                return (true, false);
                            }
                            if next.x == 0.0 && next.y == 0.0 {
                                doc.inner_scroll.remove(&node);
                            } else {
                                doc.inner_scroll.insert(node, next);
                            }
                            doc.layout.set_inner_scroll_offset(node, next);
                            changed = true;
                            (true, false)
                        });
                        if changed {
                            world.inner_scroll_events.push((target, node));
                        }
                        result
                    })
                    .unwrap_or(false);
                serde_json::json!(value)
            }
            "scrollIntoView" => {
                let block = ScrollAlign::parse(&arg_str(1));
                let inline = ScrollAlign::parse(&arg_str(2));
                let ok = self.world.as_ref().is_some_and(|world| {
                    if target == world.local_frame {
                        return false;
                    }
                    if target == FrameId::ROOT {
                        world.root.as_ref().is_some_and(|root| {
                            root.dom.is_connected(node) && root.dom.node(node).is_some()
                        })
                    } else {
                        world.frames.get(target).is_some_and(|doc| {
                            doc.dom.is_connected(node) && doc.dom.node(node).is_some()
                        })
                    }
                });
                if ok && let Some(world) = self.world.as_mut() {
                    world
                        .scroll_into_view_requests
                        .push((target, node, block, inline));
                }
                serde_json::json!(ok)
            }
            "isConnected" => {
                let value = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            let mut current = node;
                            let mut connected = false;
                            for _ in 0..100_000 {
                                if current == NodeId::ROOT {
                                    connected = true;
                                    break;
                                }
                                match doc.dom.parent(current) {
                                    Some(parent) => current = parent,
                                    None => break,
                                }
                            }
                            (connected, false)
                        })
                    })
                    .unwrap_or(false);
                serde_json::json!(value)
            }
            "activeElement" => {
                let value = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            (doc.focused.map_or(-1, |id| id.raw() as i64), false)
                        })
                    })
                    .unwrap_or(-1);
                serde_json::json!(value)
            }
            "matchesSelector" => {
                let selector = arg_str(1);
                let value = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            (
                                browser_css::matches_selector(doc.dom, node, &selector),
                                false,
                            )
                        })
                    })
                    .unwrap_or(false);
                serde_json::json!(value)
            }
            "computedStyle" => {
                let property = arg_str(1);
                let value = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            if !doc.dom.is_element(node) || doc.dom.node(node).is_none() {
                                return (None, false);
                            }
                            let Some(style) = doc.styles.get(node) else {
                                return (None, false);
                            };
                            let mut current = node;
                            let mut connected = false;
                            for _ in 0..100_000 {
                                if current == NodeId::ROOT {
                                    connected = true;
                                    break;
                                }
                                match doc.dom.parent(current) {
                                    Some(parent) => current = parent,
                                    None => break,
                                }
                            }
                            let layout_rect = if connected {
                                if style.box_sizing() == BoxSizing::BorderBox {
                                    doc.layout
                                        .node_border_rect(node)
                                        .or_else(|| doc.layout.node_content_rect(node))
                                } else {
                                    doc.layout.node_content_rect(node)
                                }
                            } else {
                                None
                            };
                            (
                                computed_style_value_for(style, layout_rect, &property),
                                false,
                            )
                        })
                    })
                    .flatten();
                serde_json::json!(value)
            }
            "getValue" => {
                let value = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            let value = if let Some(state) = doc.dom.form_state(node) {
                                match state {
                                    FormControlState::Text { value, .. }
                                    | FormControlState::TextArea { value, .. } => {
                                        Some(value.clone())
                                    }
                                    FormControlState::Select {
                                        selected_index,
                                        options,
                                        ..
                                    } => Some(
                                        options
                                            .get(*selected_index)
                                            .map(|option| option.value.clone())
                                            .unwrap_or_default(),
                                    ),
                                    FormControlState::Checkbox { .. }
                                    | FormControlState::Radio { .. } => None,
                                }
                            } else {
                                None
                            };
                            let value = value.or_else(|| {
                                doc.dom.get_attribute(node, "value").map(str::to_string)
                            });
                            (value, false)
                        })
                    })
                    .flatten();
                serde_json::json!(value)
            }
            "setValue" => {
                let value = arg_str(1);
                let ok = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            if let Some(state) = doc.dom.form_state(node).cloned() {
                                let changed = match state {
                                    FormControlState::Text {
                                        placeholder,
                                        input_type,
                                        ..
                                    } => {
                                        doc.dom.set_form_state(
                                            node,
                                            FormControlState::Text {
                                                value: value.clone(),
                                                cursor: value.chars().count(),
                                                selection: None,
                                                placeholder,
                                                input_type,
                                            },
                                        );
                                        true
                                    }
                                    FormControlState::TextArea { scroll_y, .. } => {
                                        doc.dom.set_form_state(
                                            node,
                                            FormControlState::TextArea {
                                                value: value.clone(),
                                                cursor: value.chars().count(),
                                                selection: None,
                                                scroll_y,
                                            },
                                        );
                                        true
                                    }
                                    FormControlState::Select { options, .. } => {
                                        let selected_index = options
                                            .iter()
                                            .position(|option| option.value == value)
                                            .unwrap_or(0);
                                        let options = options
                                            .into_iter()
                                            .enumerate()
                                            .map(|(i, mut option)| {
                                                option.selected = i == selected_index;
                                                option
                                            })
                                            .collect();
                                        doc.dom.set_form_state(
                                            node,
                                            FormControlState::Select {
                                                selected_index,
                                                is_open: false,
                                                options,
                                            },
                                        );
                                        true
                                    }
                                    FormControlState::Checkbox { .. }
                                    | FormControlState::Radio { .. } => false,
                                };
                                return (changed, changed);
                            }
                            if !doc.dom.is_element(node) {
                                return (false, false);
                            }
                            doc.dom.set_attribute(node, "value", &value);
                            (true, true)
                        })
                    })
                    .unwrap_or(false);
                serde_json::json!(ok)
            }
            "getChecked" => {
                let value = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| {
                            let checked = match doc.dom.form_state(node) {
                                Some(FormControlState::Checkbox { checked })
                                | Some(FormControlState::Radio { checked, .. }) => *checked,
                                _ => doc.dom.has_attribute(node, "checked"),
                            };
                            (checked, false)
                        })
                    })
                    .unwrap_or(false);
                serde_json::json!(value)
            }
            "setChecked" => {
                let checked = args
                    .get(1)
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                let ok = self
                    .world
                    .as_mut()
                    .and_then(|world| {
                        world.with_parts(target, |doc| match doc.dom.form_state(node).cloned() {
                            Some(FormControlState::Checkbox { .. }) => {
                                doc.dom
                                    .set_form_state(node, FormControlState::Checkbox { checked });
                                (true, true)
                            }
                            Some(FormControlState::Radio { name, .. }) => {
                                doc.dom.set_form_state(
                                    node,
                                    FormControlState::Radio { checked, name },
                                );
                                (true, true)
                            }
                            _ => {
                                if !doc.dom.is_element(node) {
                                    return (false, false);
                                }
                                if checked {
                                    doc.dom.set_attribute(node, "checked", "");
                                } else {
                                    doc.dom.remove_attribute(node, "checked");
                                }
                                (true, true)
                            }
                        })
                    })
                    .unwrap_or(false);
                serde_json::json!(ok)
            }
            "focus" => {
                let target_node = if args.first().is_none_or(serde_json::Value::is_null) {
                    None
                } else {
                    Some(NodeId(arg_u32(0).unwrap_or(0)))
                };
                let ok = if let Some(world) = self.world.as_mut() {
                    world.focus_requests.push((target, target_node));
                    true
                } else {
                    false
                };
                serde_json::json!(ok)
            }
            _ => serde_json::Value::Null,
        };
        serde_json::to_string(&result).unwrap_or_else(|_| "null".to_string())
    }
}
