//! [`browser_js::DomHostBridge`] implementation over the real arena DOM,
//! network client, CSP and per-origin in-memory `localStorage`.

use browser_common::url::origin_of;
use browser_common::{NodeId, ResourceType, Size, Url};
use browser_dom::{DomTree, FormControlState, Namespace, NodeData};
use browser_js::{DomHostBridge, FetchBridgeRequest, FetchBridgeResponse};
use browser_net::{CspPolicy, FetchRequest, NetClient};
use rustc_hash::FxHashMap;

/// Navigation or history mutation requested by JavaScript, applied by the
/// engine after the script/event dispatch returns.
#[derive(Debug, Clone)]
pub(crate) enum NavRequest {
    Navigate(Url),
    PushState(Url),
    ReplaceState(Url),
    Back,
    Forward,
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
    pub csp: Option<CspPolicy>,
    pub cancellation: Option<browser_net::CancellationToken>,
    pub viewport: Size,
    pub scale_factor: f32,
    pub zoom: f32,
    pub prefers_dark: bool,
    /// Script elements that became connected during DOM mutations.
    pub dynamic_scripts: Vec<NodeId>,
    /// Image elements that became connected or had `src` updated.
    pub dynamic_images: Vec<NodeId>,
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

const VOID_ELEMENTS: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

const RAW_TEXT_ELEMENTS: &[&str] = &[
    "style",
    "script",
    "xmp",
    "iframe",
    "noembed",
    "noframes",
    "plaintext",
];

fn escape_html_text(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\u{a0}' => out.push_str("&nbsp;"),
            other => out.push(other),
        }
    }
}

fn escape_html_attr(out: &mut String, value: &str) {
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '\u{a0}' => out.push_str("&nbsp;"),
            other => out.push(other),
        }
    }
}

fn serialize_node(dom: &DomTree, id: NodeId, out: &mut String, raw_parent: bool, depth: u32) {
    if depth > 512 {
        return;
    }
    let Some(node) = dom.node(id) else {
        return;
    };
    match &node.data {
        NodeData::Document { .. } => {
            for child in dom.child_ids(id) {
                serialize_node(dom, child, out, false, depth + 1);
            }
        }
        NodeData::Doctype { name } => {
            out.push_str("<!DOCTYPE ");
            out.push_str(name);
            out.push('>');
        }
        NodeData::Comment(text) => {
            out.push_str("<!--");
            out.push_str(text);
            out.push_str("-->");
        }
        NodeData::Text(text) => {
            if raw_parent {
                out.push_str(text);
            } else {
                escape_html_text(out, text);
            }
        }
        NodeData::Element(el) => {
            let tag = dom.resolve(el.tag);
            out.push('<');
            out.push_str(tag);
            for attr in &el.attrs {
                out.push(' ');
                out.push_str(dom.resolve(attr.name));
                out.push_str("=\"");
                escape_html_attr(out, &attr.value);
                out.push('"');
            }
            out.push('>');
            if VOID_ELEMENTS.contains(&tag.to_ascii_lowercase().as_str()) {
                return;
            }
            let child_raw = RAW_TEXT_ELEMENTS.contains(&tag.to_ascii_lowercase().as_str());
            for child in dom.child_ids(id) {
                serialize_node(dom, child, out, child_raw, depth + 1);
            }
            out.push_str("</");
            out.push_str(tag);
            out.push('>');
        }
    }
}

pub(crate) fn serialize_children(dom: &DomTree, node: NodeId) -> String {
    let mut out = String::new();
    let raw = dom
        .tag_name(node)
        .is_some_and(|tag| RAW_TEXT_ELEMENTS.contains(&tag.to_ascii_lowercase().as_str()));
    for child in dom.child_ids(node) {
        serialize_node(dom, child, &mut out, raw, 0);
    }
    out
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

impl JsHost<'_> {
    fn is_connected(&self, node: NodeId) -> bool {
        let mut current = node;
        let mut guard = 0usize;
        while guard < 512 {
            if current == NodeId::ROOT {
                return true;
            }
            match self.dom.parent(current) {
                Some(parent) => current = parent,
                None => return false,
            }
            guard += 1;
        }
        false
    }

    fn tag_is(&self, node: NodeId, want: &str) -> bool {
        self.dom
            .tag_name(node)
            .is_some_and(|tag| tag.eq_ignore_ascii_case(want))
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
        let mut stack = vec![root];
        let mut guard = 0usize;
        while let Some(node) = stack.pop() {
            if guard >= 200_000 {
                break;
            }
            guard += 1;
            if self.tag_is(node, "script") {
                scripts.push(node);
            } else if self.tag_is(node, "img") || self.tag_is(node, "svg") {
                images.push(node);
            }
            for child in self.dom.child_ids(node) {
                stack.push(child);
            }
        }
        self.dynamic_scripts.extend(scripts);
        self.dynamic_images.extend(images);
    }

    fn note_dynamic_images_in_subtree(&mut self, root: NodeId) {
        if !self.is_connected(root) || self.dom.node(root).is_none() {
            return;
        }
        let mut images = Vec::new();
        let mut stack = vec![root];
        let mut guard = 0usize;
        while let Some(node) = stack.pop() {
            if guard >= 200_000 {
                break;
            }
            guard += 1;
            if self.tag_is(node, "img") || self.tag_is(node, "svg") {
                images.push(node);
            }
            for child in self.dom.child_ids(node) {
                stack.push(child);
            }
        }
        self.dynamic_images.extend(images);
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
        self.dom.create_element(tag)
    }

    fn create_element_ns(&mut self, tag: &str, namespace: &str) -> NodeId {
        let ns = match namespace {
            "http://www.w3.org/2000/svg" => Namespace::Svg,
            "http://www.w3.org/1998/Math/MathML" => Namespace::MathMl,
            _ => Namespace::Html,
        };
        self.dom.create_element_ns(tag, ns)
    }

    fn namespace_uri(&mut self, node: NodeId) -> Option<String> {
        self.dom
            .element_data(node)
            .map(|element| match element.namespace {
                Namespace::Html => "http://www.w3.org/1999/xhtml".to_string(),
                Namespace::Svg => "http://www.w3.org/2000/svg".to_string(),
                Namespace::MathMl => "http://www.w3.org/1998/Math/MathML".to_string(),
            })
    }

    fn create_text_node(&mut self, text: &str) -> NodeId {
        self.dom.create_text(text)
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
        }
        attached
    }

    fn remove_child(&mut self, parent: NodeId, child: NodeId) -> bool {
        if self.dom.parent(child) != Some(parent) {
            return false;
        }
        self.dom.remove_child(parent, child);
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
            NodeData::Document { .. } | NodeData::Element(_) => 2,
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
            }
            2 => {
                for child in self.dom.child_ids(node) {
                    self.dom.destroy_subtree(child);
                }
                if !text.is_empty() {
                    let text_node = self.dom.create_text(text);
                    self.dom.append_child(node, text_node);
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
        self.dom.node(node)?;
        Some(serialize_children(self.dom, node))
    }

    fn set_inner_html(&mut self, node: NodeId, html: &str) -> bool {
        if self.dom.node(node).is_none() {
            return false;
        }
        browser_html::parse_fragment_into(self.dom, node, html);
        self.note_dynamic_images_in_subtree(node);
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

    fn set_attribute(&mut self, node: NodeId, name: &str, value: &str) -> bool {
        if !self.dom.is_element(node) {
            return false;
        }
        self.dom.set_attribute(node, name, value);
        if name.eq_ignore_ascii_case("src") && self.tag_is(node, "img") && self.is_connected(node) {
            self.dynamic_images.push(node);
        }
        true
    }

    fn remove_attribute(&mut self, node: NodeId, name: &str) -> bool {
        if !self.dom.is_element(node) {
            return false;
        }
        self.dom.remove_attribute(node, name);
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
        if matches!(source.scheme(), "http" | "https") {
            if !matches!(target.scheme(), "http" | "https" | "data") {
                return Err("blocked by same-origin policy".to_string());
            }
            if matches!(target.scheme(), "http" | "https")
                && origin_of(&source) != origin_of(&target)
            {
                return Err("blocked by same-origin policy".to_string());
            }
        }
        if let Some(csp) = &self.csp {
            if !csp.allows(ResourceType::Script, &target, &source) {
                return Err("blocked by Content-Security-Policy".to_string());
            }
        }
        let mut request = FetchRequest::document(target.clone())
            .with_resource_type(ResourceType::Script)
            .with_source_url(source);
        if let Some(token) = &self.cancellation {
            request = request.with_cancellation(token.clone());
        }
        match self.net.fetch_blocking(request) {
            Ok(response) => Ok(FetchBridgeResponse {
                status: response.status,
                url: response.url.to_string(),
                content_type: response.header("content-type").map(str::to_string),
                body: response.body,
                ok: (200..300).contains(&response.status),
            }),
            Err(error) => Err(error.to_string()),
        }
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
        if matches!(source.scheme(), "http" | "https") {
            if !matches!(target.scheme(), "http" | "https" | "data") {
                return Err("blocked by same-origin policy".to_string());
            }
            if matches!(target.scheme(), "http" | "https")
                && origin_of(&source) != origin_of(&target)
            {
                return Err("blocked by same-origin policy".to_string());
            }
        }
        if let Some(csp) = &self.csp {
            if !csp.allows(ResourceType::Xhr, &target, &source) {
                return Err("blocked by Content-Security-Policy".to_string());
            }
        }
        let method = req.method.trim().to_ascii_uppercase();
        let mut request = match method.as_str() {
            "GET" | "HEAD" => FetchRequest::get(target.clone()),
            "POST" => FetchRequest::post(
                target.clone(),
                req.body.clone().unwrap_or_default(),
                req.content_type
                    .as_deref()
                    .unwrap_or("application/x-www-form-urlencoded"),
            ),
            other => return Err(format!("unsupported fetch method: {other}")),
        }
        .with_resource_type(ResourceType::Xhr)
        .with_source_url(source);
        if let Some(token) = &self.cancellation {
            request = request.with_cancellation(token.clone());
        }
        match self.net.fetch_blocking(request) {
            Ok(response) => Ok(FetchBridgeResponse {
                status: response.status,
                url: response.url.to_string(),
                content_type: response.header("content-type").map(str::to_string),
                body: response.body,
                ok: (200..300).contains(&response.status),
            }),
            Err(error) => Err(error.to_string()),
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

    fn push_state(&mut self, _state_json: &str, url: Option<&str>) -> bool {
        let target = match url {
            Some(raw) => match resolve_against(&self.current_url, raw) {
                Some(target) if same_origin(&self.current_url, &target) => target,
                _ => return false,
            },
            None => self.current_url.clone(),
        };
        self.current_url = target.clone();
        self.nav_requests.push(NavRequest::PushState(target));
        true
    }

    fn replace_state(&mut self, _state_json: &str, url: Option<&str>) -> bool {
        let target = match url {
            Some(raw) => match resolve_against(&self.current_url, raw) {
                Some(target) if same_origin(&self.current_url, &target) => target,
                _ => return false,
            },
            None => self.current_url.clone(),
        };
        self.current_url = target.clone();
        self.nav_requests.push(NavRequest::ReplaceState(target));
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

    fn local_storage_get(&mut self, key: &str) -> Option<String> {
        self.local_storage.get(key).cloned()
    }

    fn local_storage_set(&mut self, key: &str, value: &str) -> bool {
        self.local_storage
            .insert(key.to_string(), value.to_string());
        true
    }

    fn local_storage_remove(&mut self, key: &str) -> bool {
        self.local_storage.remove(key);
        true
    }

    fn local_storage_clear(&mut self) -> bool {
        self.local_storage.clear();
        true
    }

    fn local_storage_keys(&mut self) -> Vec<String> {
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
}
