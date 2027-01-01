//! Host bridge between the JavaScript bindings and the browser engine's DOM,
//! networking, history and storage.

use crate::{FetchBridgeRequest, FetchBridgeResponse};
use browser_common::{NodeId, Rect};

/// Operations the JavaScript engine performs against the embedding browser.
///
/// All methods are synchronous and run on the engine's worker thread. The
/// node tree stays in `browser-dom`; the JS side only sees lightweight
/// `NodeId` handles and resolves them through this bridge on every access, so
/// detached or destroyed nodes are reported gracefully (`None` / `false`).
///
/// # Event dispatch semantics
/// Listeners live in the JS engine keyed by `(NodeId, event_type, capture)`.
/// [`crate::JsEngine::dispatch_event`] walks ancestors using
/// [`DomHostBridge::event_parent`] and [`DomHostBridge::parent_node`], stopping
/// at [`DomHostBridge::document_node`], then runs the capture, target and
/// bubble phases. `window` listeners are invoked before/after the document
/// phase. The bridge itself does not need to store listeners.
///
/// # Document mutations
/// `set_inner_html` is expected to use `browser_html::parse_fragment_into` so
/// the fragment is parsed with the browser's HTML5 parser. `set_style` is
/// expected to update the element's inline `style` attribute and `class_list`
/// helpers update the `class` attribute.
pub trait DomHostBridge {
    // ---------------------------------------------------------------------
    // DOM queries
    // ---------------------------------------------------------------------

    /// Returns the first connected element with the given `id` attribute.
    fn get_element_by_id(&mut self, id: &str) -> Option<NodeId>;

    /// Returns the first element matching a CSS selector (document root scope).
    fn query_selector(&mut self, selector: &str) -> Option<NodeId>;

    /// Returns every element matching a CSS selector in document order.
    fn query_selector_all(&mut self, selector: &str) -> Vec<NodeId>;

    /// Returns elements whose `class` token list contains `class`.
    fn get_elements_by_class_name(&mut self, class: &str) -> Vec<NodeId>;

    /// Returns elements with the given tag name; `"*"` matches every element.
    fn get_elements_by_tag_name(&mut self, tag: &str) -> Vec<NodeId>;

    // ---------------------------------------------------------------------
    // DOM construction and mutation
    // ---------------------------------------------------------------------

    /// Creates a detached element with the given tag name.
    fn create_element(&mut self, tag: &str) -> NodeId;

    /// Creates a detached element in a namespace (`namespace` is the
    /// namespace URI string, e.g. `http://www.w3.org/2000/svg`).
    ///
    /// Hosts that do not track namespaces fall back to HTML elements.
    fn create_element_ns(&mut self, tag: &str, _namespace: &str) -> NodeId {
        self.create_element(tag)
    }

    /// Returns the namespace URI of an element node, if tracked.
    fn namespace_uri(&mut self, _node: NodeId) -> Option<String> {
        None
    }

    /// Returns the doctype name of a doctype node, if available.
    fn doctype_name(&mut self, _node: NodeId) -> Option<String> {
        None
    }

    /// Creates a detached text node.
    fn create_text_node(&mut self, text: &str) -> NodeId;

    /// Creates a detached element owned by `owner` (a document node).
    fn create_element_in(&mut self, _owner: NodeId, tag: &str) -> NodeId {
        self.create_element(tag)
    }

    /// Creates a detached element in a namespace, owned by `owner`.
    fn create_element_ns_in(&mut self, _owner: NodeId, tag: &str, namespace: &str) -> NodeId {
        self.create_element_ns(tag, namespace)
    }

    /// Creates a detached text node owned by `owner`.
    fn create_text_in(&mut self, _owner: NodeId, text: &str) -> NodeId {
        self.create_text_node(text)
    }

    /// Creates a detached comment node owned by `owner`.
    fn create_comment_in(&mut self, _owner: NodeId, _text: &str) -> Option<NodeId> {
        None
    }

    /// Creates a detached document fragment owned by the main document.
    fn create_fragment(&mut self) -> Option<NodeId> {
        None
    }

    /// Creates a detached document fragment owned by `owner`.
    fn create_fragment_in(&mut self, _owner: NodeId) -> Option<NodeId> {
        self.create_fragment()
    }

    /// Creates a detached document node (inert document).
    fn create_document(&mut self) -> Option<NodeId> {
        None
    }

    /// Parses an inert HTML document (`DOMParser` `text/html`).
    fn parse_html_document(&mut self, _html: &str) -> Option<NodeId> {
        None
    }

    /// Parses an inert XML document (`DOMParser` XML MIME types).
    fn parse_xml_document(&mut self, _text: &str, _content_type: &str) -> Option<NodeId> {
        None
    }

    /// Creates an inert HTML document with the standard skeleton and title.
    fn create_html_document(&mut self, _title: &str) -> Option<NodeId> {
        None
    }

    /// Returns the template contents fragment of a `<template>` element.
    fn template_content(&mut self, _node: NodeId) -> Option<NodeId> {
        None
    }

    /// Attaches a shadow root (`mode` is `"open"` or `"closed"`).
    fn attach_shadow(&mut self, _host: NodeId, _mode: &str) -> Option<NodeId> {
        None
    }

    /// Returns the open shadow root of `host` (closed roots are hidden from JS).
    fn shadow_root(&mut self, _host: NodeId) -> Option<NodeId> {
        None
    }

    /// Returns any attached shadow root of `host` (open or closed), for
    /// internal tree maintenance such as purging wrappers.
    fn shadow_root_of(&mut self, host: NodeId) -> Option<NodeId> {
        self.shadow_root(host)
    }

    /// Returns the host element of a shadow root.
    fn shadow_host(&mut self, _root: NodeId) -> Option<NodeId> {
        None
    }

    /// Returns `"open"` or `"closed"` for a shadow root.
    fn shadow_root_mode(&mut self, _root: NodeId) -> Option<String> {
        None
    }

    /// Returns all shadow roots (open and closed) for slotchange bookkeeping.
    fn shadow_roots(&mut self) -> Vec<NodeId> {
        Vec::new()
    }

    /// Whether `node` is a shadow root.
    fn is_shadow_root(&mut self, _node: NodeId) -> bool {
        false
    }

    /// Light-tree nodes assigned to a `<slot>` element.
    fn assigned_nodes(&mut self, _slot: NodeId) -> Vec<NodeId> {
        Vec::new()
    }

    /// Slot element in the shadow tree of `node`'s host, if any.
    fn assigned_slot(&mut self, _node: NodeId) -> Option<NodeId> {
        None
    }

    /// Replaces the constructable stylesheets adopted by a document or shadow
    /// root scope. `sheets` contains serialized CSS text.
    fn set_adopted_style_sheets(&mut self, _scope: NodeId, _sheets: Vec<String>) -> bool {
        false
    }

    /// Returns the node kind code: 1 element, 3 text, 8 comment, 9 document,
    /// 10 doctype, 11 document fragment / shadow root.
    fn node_kind(&mut self, node: NodeId) -> u8 {
        if node == self.document_node() {
            9
        } else if self.tag_name(node).is_some() {
            1
        } else {
            3
        }
    }

    /// Whether an element matches `:defined`.
    fn is_defined(&mut self, node: NodeId) -> bool {
        self.tag_name(node).is_some_and(|tag| !tag.contains('-'))
    }

    /// Marks a custom element as defined/upgraded (for `:defined`).
    fn mark_defined(&mut self, _node: NodeId) -> bool {
        false
    }

    /// Returns the owner document node of `node`.
    fn owner_document(&mut self, _node: NodeId) -> Option<NodeId> {
        None
    }

    /// Returns whether `node` is connected to the main document root.
    fn is_connected_node(&mut self, node: NodeId) -> bool {
        let document = self.document_node();
        let mut current = node;
        let mut guard = 0usize;
        while guard < 100_000 {
            if current == document {
                return true;
            }
            let Some(parent) = self.parent_node(current) else {
                return false;
            };
            current = parent;
            guard += 1;
        }
        false
    }

    /// Returns the top-most node of the tree containing `node`.
    fn tree_root(&mut self, node: NodeId) -> Option<NodeId> {
        let mut current = node;
        let mut guard = 0usize;
        while guard < 100_000 {
            match self.parent_node(current) {
                Some(parent) => {
                    current = parent;
                    guard += 1;
                }
                None => return Some(current),
            }
        }
        Some(current)
    }

    /// DOM `compareDocumentPosition` bitmask.
    fn compare_document_position(&mut self, _a: NodeId, _b: NodeId) -> i32 {
        0
    }

    /// Whether `node` matches a CSS selector.
    fn matches_selector(&mut self, _node: NodeId, _selector: &str) -> bool {
        false
    }

    /// First descendant of `root` matching a CSS selector.
    fn query_selector_in(&mut self, root: NodeId, selector: &str) -> Option<NodeId> {
        if root == self.document_node() {
            self.query_selector(selector)
        } else {
            None
        }
    }

    /// All descendants of `root` matching a CSS selector.
    fn query_selector_all_in(&mut self, root: NodeId, selector: &str) -> Vec<NodeId> {
        if root == self.document_node() {
            self.query_selector_all(selector)
        } else {
            Vec::new()
        }
    }

    /// First element with `id` inside `root`.
    fn get_element_by_id_in(&mut self, root: NodeId, id: &str) -> Option<NodeId> {
        if root == self.document_node() {
            self.get_element_by_id(id)
        } else {
            None
        }
    }

    /// Elements with tag name inside `root`.
    fn get_elements_by_tag_name_in(&mut self, root: NodeId, tag: &str) -> Vec<NodeId> {
        if root == self.document_node() {
            self.get_elements_by_tag_name(tag)
        } else {
            Vec::new()
        }
    }

    /// Elements with class token inside `root`.
    fn get_elements_by_class_name_in(&mut self, root: NodeId, class: &str) -> Vec<NodeId> {
        if root == self.document_node() {
            self.get_elements_by_class_name(class)
        } else {
            Vec::new()
        }
    }

    /// Serializes a node (element/document/fragment) as HTML (`outerHTML`).
    fn outer_html(&mut self, _node: NodeId) -> Option<String> {
        None
    }

    /// Conservative `CSS.supports(property, value)` check.
    fn css_supports(&mut self, _property: &str, _value: &str) -> bool {
        false
    }

    /// Increments the DOM mutation generation without mutating nodes.
    fn bump_generation(&mut self) {}

    /// Adopts `node` (and its subtree) into document `doc` (`adoptNode`).
    fn adopt_node(&mut self, _node: NodeId, _doc: NodeId) -> bool {
        false
    }

    /// Sets/clears the focused element (for `Element.focus()`/`blur()`).
    fn set_active_element(&mut self, _node: Option<NodeId>) -> bool {
        false
    }

    /// Commits a rendered canvas pixel buffer (`width * height * 4` RGBA8
    /// bytes) to the embedding engine for compositing.
    fn commit_canvas(
        &mut self,
        _node: NodeId,
        _width: u32,
        _height: u32,
        _pixels: Vec<u8>,
    ) -> bool {
        false
    }

    /// Fills `buf` with cryptographically-secure random bytes.
    fn fill_random_bytes(&mut self, buf: &mut [u8]) -> Result<(), String> {
        let _ = buf;
        Err("random bytes unavailable".to_string())
    }

    /// Returns the first child node of `node`, if any.
    fn first_child(&mut self, node: NodeId) -> Option<NodeId> {
        self.child_nodes(node).into_iter().next()
    }

    /// Returns the last child node of `node`, if any.
    fn last_child(&mut self, node: NodeId) -> Option<NodeId> {
        self.child_nodes(node).into_iter().next_back()
    }

    /// Compact `(node_kind, tag_name)` metadata for a node.
    fn node_meta(&mut self, node: NodeId) -> Option<(u8, String)> {
        let kind = self.node_kind(node);
        let tag = self.tag_name(node).unwrap_or_default();
        Some((kind, tag))
    }

    /// Batched box geometry & scroll metrics:
    /// `[rect_x, rect_y, rect_w, rect_h, client_w, client_h, scroll_w, scroll_h]`.
    fn node_metrics(&mut self, _node: NodeId) -> Option<[f32; 8]> {
        None
    }

    /// Encodes straight RGBA8 pixels as PNG bytes (for `canvas.toDataURL`).
    fn encode_png(&mut self, _width: u32, _height: u32, _pixels: &[u8]) -> Option<Vec<u8>> {
        None
    }

    /// Appends `child` to `parent`, detaching it from any previous parent.
    /// Returns `true` on success.
    fn append_child(&mut self, parent: NodeId, child: NodeId) -> bool;

    /// Inserts `child` before `reference` inside `parent`; `None` appends.
    /// Returns `true` on success.
    fn insert_before(&mut self, parent: NodeId, child: NodeId, reference: Option<NodeId>) -> bool;

    /// Removes `child` from `parent` when it really is a child. Returns `true`
    /// when the node was removed.
    fn remove_child(&mut self, parent: NodeId, child: NodeId) -> bool;

    /// Removes `node` from its parent. Returns `true` when the node was removed
    /// (a detached or invalid node returns `false`).
    fn remove_node(&mut self, node: NodeId) -> bool;

    /// Returns the parent node of `node`, if any.
    fn parent_node(&mut self, node: NodeId) -> Option<NodeId>;

    /// Returns all child nodes of `node` in order.
    fn child_nodes(&mut self, node: NodeId) -> Vec<NodeId>;

    /// Returns the next sibling of `node`, if any.
    fn next_sibling(&mut self, node: NodeId) -> Option<NodeId>;

    /// Returns the previous sibling of `node`, if any.
    fn previous_sibling(&mut self, node: NodeId) -> Option<NodeId>;

    /// Returns the text content of `node` (`None` for invalid nodes).
    fn text_content(&mut self, node: NodeId) -> Option<String>;

    /// Replaces the text content of `node`. Returns `true` on success.
    fn set_text_content(&mut self, node: NodeId, text: &str) -> bool;

    /// Returns the local tag name for element nodes (`None` for non-elements
    /// and invalid nodes).
    fn tag_name(&mut self, node: NodeId) -> Option<String>;

    /// Serializes the children of `node` as HTML (`None` for invalid nodes).
    fn inner_html(&mut self, node: NodeId) -> Option<String>;

    /// Replaces the children of `node` with parsed HTML. Uses
    /// `browser_html::parse_fragment_into`. Returns `true` on success.
    fn set_inner_html(&mut self, node: NodeId, html: &str) -> bool;

    /// Returns an attribute value (`None` when absent or invalid).
    fn get_attribute(&mut self, node: NodeId, name: &str) -> Option<String>;

    /// Returns all attribute names present on an element, in source order.
    fn get_attribute_names(&mut self, _node: NodeId) -> Vec<String> {
        Vec::new()
    }

    /// Returns whether an attribute exists.
    fn has_attribute(&mut self, node: NodeId, name: &str) -> bool {
        self.get_attribute(node, name).is_some()
    }

    /// Sets an attribute value. Returns `true` on success.
    fn set_attribute(&mut self, node: NodeId, name: &str, value: &str) -> bool;

    /// Removes an attribute. Returns `true` on success.
    fn remove_attribute(&mut self, node: NodeId, name: &str) -> bool;

    /// Intrinsic pixel dimensions of a loaded `<img>` element.
    fn image_dimensions(&mut self, _node: NodeId) -> Option<(u32, u32)> {
        None
    }

    /// Whether a node currently has a layout box (false for `display:none`,
    /// detached nodes, or nodes not yet laid out).
    fn node_has_box(&mut self, _node: NodeId) -> bool {
        true
    }

    /// Whether an `<img>` element's current source load attempt has finished
    /// (successfully or with an error), or the element has no source.
    fn image_complete(&mut self, _node: NodeId) -> bool {
        true
    }

    /// Absolute URL of the source most recently loaded/attempted for an
    /// `<img>` element.
    fn image_current_src(&mut self, _node: NodeId) -> Option<String> {
        None
    }

    /// HTML `canPlayType()` result (`""`, `"maybe"`, `"probably"`) for the
    /// platform media backend.
    fn media_can_play_type(&mut self, _media_type: &str) -> String {
        String::new()
    }

    /// Stringified media element property (`currentTime`, `duration`,
    /// `paused`, `ended`, `readyState`, `networkState`, `videoWidth`,
    /// `videoHeight`, `errorCode`, `errorMessage`, `currentSrc`, `volume`,
    /// `playbackRate`, `seeking`, `muted`, `loop`).
    fn media_property(&mut self, _node: NodeId, _property: &str) -> Option<String> {
        None
    }

    /// Requests playback. Returns `"ok"`, `"no_source"` or `"not_supported"`.
    fn media_play(&mut self, _node: NodeId) -> String {
        "not_supported".to_string()
    }

    /// Pauses playback; returns whether the paused state changed.
    fn media_pause(&mut self, _node: NodeId) -> bool {
        false
    }

    /// Runs the media element resource selection / load algorithm.
    fn media_load(&mut self, _node: NodeId) -> bool {
        false
    }

    /// Sets `currentTime` (seconds).
    fn media_set_current_time(&mut self, _node: NodeId, _time: f64) -> bool {
        false
    }

    /// Sets playback volume (0.0..=1.0).
    fn media_set_volume(&mut self, _node: NodeId, _volume: f64) -> bool {
        false
    }

    /// Sets `playbackRate` (> 0).
    fn media_set_rate(&mut self, _node: NodeId, _rate: f64) -> bool {
        false
    }

    // ---------------------------------------------------------------------
    // Media Source Extensions
    // ---------------------------------------------------------------------

    /// Whether this host supports MSE (MediaSource/SourceBuffer).
    fn mse_supported(&mut self) -> bool {
        false
    }

    /// `MediaSource.isTypeSupported()` — real codec validation.
    fn mse_is_type_supported(&mut self, _media_type: &str) -> bool {
        false
    }

    /// Creates a MediaSource object in the host; returns its id (0 on error).
    fn mse_create(&mut self) -> u64 {
        0
    }

    /// Registers and returns a `blob:` URL for a MediaSource.
    fn mse_create_object_url(&mut self, _source_id: u64) -> String {
        String::new()
    }

    /// Revokes a previously created MediaSource object URL.
    fn mse_revoke_object_url(&mut self, _url: &str) {}

    /// Reads a MediaSource property (`readyState`, `duration`).
    fn mse_source_property(&mut self, _source_id: u64, _name: &str) -> Option<String> {
        None
    }

    /// Sets `MediaSource.duration` (seconds).
    fn mse_set_duration(&mut self, _source_id: u64, _duration: f64) -> Result<(), String> {
        Err("invalid_state".to_string())
    }

    /// Adds a SourceBuffer; returns its id.
    fn mse_add_source_buffer(&mut self, _source_id: u64, _media_type: &str) -> Result<u64, String> {
        Err("not_supported".to_string())
    }

    /// Removes a SourceBuffer.
    fn mse_remove_source_buffer(&mut self, _source_id: u64, _sb_id: u64) -> bool {
        false
    }

    /// Ends the MediaSource stream.
    fn mse_end_of_stream(&mut self, _source_id: u64, _error: Option<String>) -> Result<(), String> {
        Err("invalid_state".to_string())
    }

    /// Reads a SourceBuffer property (`updating`, `mode`, `type`).
    fn mse_sb_property(&mut self, _sb_id: u64, _name: &str) -> Option<String> {
        None
    }

    /// Sets `SourceBuffer.mode`.
    fn mse_sb_set_mode(&mut self, _sb_id: u64, _mode: &str) -> Result<(), String> {
        Err("invalid_state".to_string())
    }

    /// Sets `SourceBuffer.timestampOffset` (seconds).
    fn mse_sb_set_timestamp_offset(&mut self, _sb_id: u64, _offset: f64) -> Result<(), String> {
        Err("invalid_state".to_string())
    }

    /// Sets `SourceBuffer.appendWindowStart` / `appendWindowEnd` (seconds).
    fn mse_sb_set_append_window(
        &mut self,
        _sb_id: u64,
        _start: f64,
        _end: f64,
    ) -> Result<(), String> {
        Err("invalid_state".to_string())
    }

    /// Copies appended bytes into the host and queues them for processing.
    fn mse_sb_append(&mut self, _sb_id: u64, _bytes: Vec<u8>) -> Result<(), String> {
        Err("invalid_state".to_string())
    }

    /// Aborts the current SourceBuffer append.
    fn mse_sb_abort(&mut self, _sb_id: u64) -> Result<(), String> {
        Err("invalid_state".to_string())
    }

    /// Removes buffered media in `[start, end]` seconds.
    fn mse_sb_remove(&mut self, _sb_id: u64, _start: f64, _end: f64) -> Result<(), String> {
        Err("invalid_state".to_string())
    }

    /// Changes the SourceBuffer MIME type.
    fn mse_sb_change_type(&mut self, _sb_id: u64, _media_type: &str) -> Result<(), String> {
        Err("not_supported".to_string())
    }

    /// Returns buffered ranges as a flat `[start, end, ...]` array (seconds).
    fn mse_sb_buffered(&mut self, _sb_id: u64) -> Vec<f64> {
        Vec::new()
    }

    /// Reads a single inline style declaration (`None` when unset/invalid).
    fn get_style(&mut self, node: NodeId, prop: &str) -> Option<String>;

    /// Sets (or, with an empty value, removes) a single inline style
    /// declaration in the element's `style` attribute. Returns `true` on
    /// success.
    fn set_style(&mut self, node: NodeId, prop: &str, value: &str) -> bool;

    /// Returns the element's `class` attribute value, if any.
    fn get_class_list(&mut self, node: NodeId) -> Option<String>;

    /// Replaces the element's `class` attribute with `classes`.
    fn set_class_list(&mut self, node: NodeId, classes: &str) -> bool;

    // ---------------------------------------------------------------------
    // Event path helpers
    // ---------------------------------------------------------------------

    /// Returns the next node in the event propagation path (parent element,
    /// and finally the document node), or `None` for the document root or a
    /// detached node. Returning only element parents is also supported: the
    /// engine bridges the final element-to-document step with
    /// [`DomHostBridge::parent_node`].
    fn event_parent(&mut self, node: NodeId) -> Option<NodeId>;

    /// Returns the document root node (`NodeId::ROOT` in the arena DOM).
    fn document_node(&mut self) -> NodeId;

    // ---------------------------------------------------------------------
    // Window / Web APIs
    // ---------------------------------------------------------------------

    /// Performs a blocking network request on behalf of `fetch`.
    ///
    /// The host resolves relative URLs against `req.source_url` and enforces
    /// same-origin/CORS rules; errors are returned as human-readable messages
    /// which reject the JavaScript promise.
    fn fetch(&mut self, req: &FetchBridgeRequest) -> Result<FetchBridgeResponse, String>;

    /// Performs the default activation for `HTMLElement.click()` after the
    /// synthetic click event was not prevented (anchor navigation, form
    /// control activation, form submit/reset). Returns `true` when an action
    /// was queued.
    fn element_click(&mut self, _node: NodeId) -> bool {
        false
    }

    /// Sends a `navigator.sendBeacon` request. The host resolves `url`,
    /// applies CORS/credentials/CSP rules and performs the POST. Returns
    /// `true` when the request was accepted.
    fn send_beacon(&mut self, _url: &str, _body: &[u8], _content_type: Option<&str>) -> bool {
        false
    }

    /// Whether the host supports asynchronous streaming `fetch()`.
    fn streaming_fetch_supported(&mut self) -> bool {
        false
    }

    /// Starts an asynchronous streaming request and returns its stream id.
    /// Response metadata/chunks/end/error are delivered later through
    /// [`crate::JsEngine::stream_event`].
    fn fetch_start(&mut self, _req: &FetchBridgeRequest) -> Result<u64, String> {
        Err("streaming fetch unsupported".to_string())
    }

    /// Cancels an in-flight streaming request/response body.
    fn stream_cancel(&mut self, _stream_id: u64) {}

    /// Grants one chunk of backpressure budget to a streaming response.
    fn stream_pull(&mut self, _stream_id: u64) {}

    /// Fetches an ES module graph dependency (`import "..."`).
    ///
    /// `url` is already resolved to an absolute URL by the module resolver and
    /// `source_url` is the document URL used for CSP/origin checks. The
    /// default falls back to [`DomHostBridge::fetch`].
    fn fetch_module(&mut self, url: &str, source_url: &str) -> Result<FetchBridgeResponse, String> {
        self.fetch(&FetchBridgeRequest::get(url, Some(source_url.to_string())))
    }

    /// Returns the CSS-pixel viewport size `(width, height)`.
    fn viewport_size(&mut self) -> (f32, f32) {
        (1024.0, 768.0)
    }

    /// Returns the device pixel ratio (device scale factor times page zoom).
    fn device_pixel_ratio(&mut self) -> f32 {
        1.0
    }

    /// Whether the user prefers a dark color scheme.
    fn prefers_dark(&mut self) -> bool {
        false
    }

    /// Whether the user prefers reduced motion.
    fn prefers_reduced_motion(&mut self) -> bool {
        false
    }

    /// Navigates the tab to `url` (resolved by the host). Returns `true` when
    /// navigation was accepted.
    fn navigate(&mut self, url: &str) -> bool;

    /// Returns the current document URL.
    fn current_url(&mut self) -> String;

    /// Returns the current document base URL (after `<base href>`).
    fn base_url(&mut self) -> String {
        self.current_url()
    }

    /// Returns the classic script currently executing, if any.
    fn current_script(&mut self) -> Option<NodeId> {
        None
    }

    /// Returns the current page text selection.
    fn selection_text(&mut self) -> String {
        String::new()
    }

    /// Clears the engine page text selection, returning whether it changed.
    fn clear_selection(&mut self) -> bool {
        false
    }

    /// Returns the serialized `history.state` JSON for the active entry.
    fn history_state(&mut self) -> String {
        "null".to_string()
    }

    /// Pushes a history entry. `state_json` is a JSON string; `url` is the
    /// optional new URL. Returns `true` on success.
    fn push_state(&mut self, state_json: &str, url: Option<&str>) -> bool;

    /// Replaces the current history entry. Returns `true` on success.
    fn replace_state(&mut self, state_json: &str, url: Option<&str>) -> bool;

    /// Navigates one entry back in session history.
    fn history_back(&mut self) -> bool;

    /// Navigates one entry forward in session history.
    fn history_forward(&mut self) -> bool;

    /// Number of entries in the current tab's session history (at least 1).
    fn history_length(&mut self) -> usize {
        1
    }

    /// Reloads the current document without pushing a new history entry.
    fn reload_document(&mut self) -> bool {
        false
    }

    /// Navigates to `url`, replacing the current history entry.
    fn replace_location(&mut self, _url: &str) -> bool {
        false
    }

    /// Opens `url` in a new tab.
    fn open_new_tab(&mut self, _url: &str) -> bool {
        false
    }

    /// Reads a persistent `localStorage` value.
    fn local_storage_get(&mut self, key: &str) -> Option<String>;

    /// Writes a persistent `localStorage` value.
    fn local_storage_set(&mut self, key: &str, value: &str) -> bool;

    /// Removes a persistent `localStorage` entry.
    fn local_storage_remove(&mut self, key: &str) -> bool;

    /// Clears all persistent `localStorage` entries for the origin.
    fn local_storage_clear(&mut self) -> bool;

    /// Returns all keys currently stored in `localStorage` for the origin.
    fn local_storage_keys(&mut self) -> Vec<String> {
        Vec::new()
    }

    /// Receives a `console.*` message. `level` is `"log"`, `"info"`,
    /// `"debug"`, `"warn"` or `"error"`.
    fn console_log(&mut self, level: &str, message: &str);

    /// Updates the document title. Returns `true` on success.
    fn set_document_title(&mut self, title: &str) -> bool;

    /// Returns the currently focused element, if available.
    fn active_element(&mut self) -> Option<NodeId> {
        None
    }

    /// Returns the current value of a form control.
    ///
    /// The default falls back to the `value` attribute. Hosts with
    /// `FormControlState` should override this to expose live edit state.
    fn get_value(&mut self, node: NodeId) -> Option<String> {
        self.get_attribute(node, "value")
    }

    /// Updates the value of a form control.
    ///
    /// The default writes the `value` attribute. Hosts with
    /// `FormControlState` should override this.
    fn set_value(&mut self, node: NodeId, value: &str) -> bool {
        self.set_attribute(node, "value", value)
    }

    /// Returns whether a checkbox/radio control is checked.
    ///
    /// The default falls back to the presence of the `checked` attribute.
    fn get_checked(&mut self, node: NodeId) -> bool {
        self.get_attribute(node, "checked").is_some()
    }

    /// Updates the checked state of a checkbox/radio control.
    fn set_checked(&mut self, node: NodeId, checked: bool) -> bool {
        if checked {
            self.set_attribute(node, "checked", "")
        } else {
            self.remove_attribute(node, "checked")
        }
    }

    /// Requests form submission (validation/events are handled by the caller).
    fn form_submit(&mut self, _form: NodeId, _submitter: Option<NodeId>) -> bool {
        false
    }

    /// Resets the form controls of `form` to their initial HTML state.
    fn form_reset(&mut self, _form: NodeId) -> bool {
        false
    }

    // ---------------------------------------------------------------------
    // Layout geometry / scrolling
    // ---------------------------------------------------------------------

    /// Returns the border-box rectangle of `node` in unzoomed content CSS
    /// pixels (the same coordinate space as `LayoutTree::node_rect`), or
    /// `None` when the node is detached or has no layout box.
    ///
    /// The JS bootstrap converts this to viewport-relative coordinates by
    /// subtracting [`DomHostBridge::scroll_offset`].
    fn node_rect(&mut self, _node: NodeId) -> Option<Rect> {
        None
    }

    /// Returns the content-box rectangle of `node` in unzoomed content CSS
    /// pixels, or `None` when the node is detached or has no layout box.
    ///
    /// The default falls back to [`Self::node_rect`].
    fn node_content_rect(&mut self, node: NodeId) -> Option<Rect> {
        self.node_rect(node)
    }

    /// Returns the border-box fragments of `node` in unzoomed content CSS
    /// pixels. Inline elements may produce multiple line fragments. The
    /// default exposes at most the single box from [`Self::node_rect`].
    fn node_client_rects(&mut self, node: NodeId) -> Vec<Rect> {
        self.node_rect(node).into_iter().collect()
    }

    /// Returns the current page scroll offset in unzoomed CSS pixels.
    fn scroll_offset(&mut self) -> (f32, f32) {
        (0.0, 0.0)
    }

    /// Hit-tests a viewport point (CSS pixels relative to the viewport
    /// top-left) and returns the deepest hit DOM node. Used by
    /// `document.elementFromPoint`/`elementsFromPoint`.
    fn element_from_point(&mut self, _x: f32, _y: f32) -> Option<NodeId> {
        None
    }

    /// Queues a request to scroll the page to `(x, y)` in CSS pixels.
    ///
    /// The embedding engine applies the request after the current JS callback
    /// returns so the bridge remains synchronous and non-reentrant. Returns
    /// `true` when the request was accepted.
    fn scroll_to(&mut self, _x: f32, _y: f32) -> bool {
        false
    }

    /// Queues a relative scroll request in CSS pixels. Returns `true` when the
    /// request was accepted.
    fn scroll_by(&mut self, _dx: f32, _dy: f32) -> bool {
        false
    }

    /// Returns the current inner scroll offset of an `overflow: auto/scroll`
    /// element in unzoomed CSS pixels (`(0, 0)` when not scrollable or not
    /// scrolled).
    fn element_scroll_offset(&mut self, _node: NodeId) -> (f32, f32) {
        (0.0, 0.0)
    }

    /// Queues a request to scroll the inner container `node` to `(x, y)` in
    /// CSS pixels, clamped to the container's scrollable overflow. Returns
    /// `true` when the request was accepted.
    fn element_scroll_to(&mut self, _node: NodeId, _x: f32, _y: f32) -> bool {
        false
    }

    /// Queues a relative inner scroll request for `node` in CSS pixels.
    /// Returns `true` when the request was accepted.
    fn element_scroll_by(&mut self, _node: NodeId, _dx: f32, _dy: f32) -> bool {
        false
    }

    /// Queues an `Element.scrollIntoView()` request for `node`.
    ///
    /// `block` and `inline` are the requested axis alignments
    /// (`"start"`, `"center"`, `"end"`, `"nearest"`). The embedding engine
    /// scrolls enclosing inner containers and the page after the current JS
    /// callback returns so the bridge remains synchronous and non-reentrant.
    /// Returns `true` when the request was accepted.
    fn element_scroll_into_view(&mut self, _node: NodeId, _block: &str, _inline: &str) -> bool {
        false
    }

    /// Returns the maximum inner scroll offsets of `node` in unzoomed CSS
    /// pixels, or `None` when `node` is not a scroll container.
    fn element_max_scroll(&mut self, _node: NodeId) -> Option<(f32, f32)> {
        None
    }

    /// Returns the document's laid-out content size in unzoomed CSS pixels.
    fn content_size(&mut self) -> (f32, f32) {
        (0.0, 0.0)
    }

    // ---------------------------------------------------------------------
    // Module resolution / cookies / computed style
    // ---------------------------------------------------------------------

    /// Resolves a module specifier for `import` / `import.meta.resolve`.
    ///
    /// `referrer` is the importing module URL. Implementations consult the
    /// document's import map first, then resolve URL-like/relative specifiers
    /// against `referrer`. Returning `None` lets the engine's default resolver
    /// handle the specifier (which rejects unmapped bare specifiers).
    fn resolve_import_specifier(&mut self, _specifier: &str, _referrer: &str) -> Option<String> {
        None
    }

    /// Returns the `document.cookie` string for the current document URL
    /// (non-HttpOnly, non-expired cookies matching domain/path/secure rules).
    fn get_document_cookie(&mut self) -> String {
        String::new()
    }

    /// Applies a `document.cookie` assignment for the current document URL.
    /// Returns `true` when the cookie was accepted or expired/deleted.
    fn set_document_cookie(&mut self, _cookie: &str) -> bool {
        false
    }

    /// Returns a computed CSS property value for `node` (for
    /// `getComputedStyle`). Property names are lowercase CSS names, including
    /// custom properties. Returns `None` when no computed style exists.
    fn computed_style_value(&mut self, _node: NodeId, _property: &str) -> Option<String> {
        None
    }

    /// Computed value for an element or a `::before`/`::after` pseudo-element.
    fn computed_style_value_with_pseudo(
        &mut self,
        node: NodeId,
        pseudo: Option<&str>,
        property: &str,
    ) -> Option<String> {
        if pseudo.is_some() {
            None
        } else {
            self.computed_style_value(node, property)
        }
    }

    /// Frame-scoped bridge operation used by the bootstrap WindowProxy and
    /// same-origin cross-frame DOM proxies. `args_json` and the return value
    /// are JSON. The default returns `"null"` (no frame support).
    fn frame_op(&mut self, _frame: u32, _op: &str, _args_json: &str) -> String {
        "null".to_string()
    }
}
