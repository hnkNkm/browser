use crate::*;
use browser_common::{KeyEvent, Modifiers, MouseButton, NodeId};
use browser_dom::{DomTree, FormControlState, Namespace, NodeData};
use std::collections::HashMap;

// ---------------------------------------------------------------------------
// Mock host over a real arena DOM
// ---------------------------------------------------------------------------

fn simple_match_compound(dom: &DomTree, node: NodeId, compound: &str) -> bool {
    if !dom.is_element(node) {
        return false;
    }
    let mut rest = compound.trim();
    if rest.is_empty() {
        return false;
    }
    if rest == "*" {
        return true;
    }
    let tag_end = rest.find(['#', '.', '[']).unwrap_or(rest.len());
    let tag = &rest[..tag_end];
    if !tag.is_empty() && tag != "*" {
        let ok = dom
            .tag_name(node)
            .is_some_and(|actual| actual.eq_ignore_ascii_case(tag));
        if !ok {
            return false;
        }
    }
    rest = &rest[tag_end..];
    while !rest.is_empty() {
        let ch = rest.as_bytes()[0] as char;
        if ch == '#' || ch == '.' {
            let end = rest[1..]
                .find(['#', '.', '['])
                .map(|i| i + 1)
                .unwrap_or(rest.len());
            let value = &rest[1..end];
            if value.is_empty() {
                return false;
            }
            if ch == '#' {
                if dom.get_attribute(node, "id") != Some(value) {
                    return false;
                }
            } else {
                let classes = dom.get_attribute(node, "class").unwrap_or("");
                if !classes.split_whitespace().any(|token| token == value) {
                    return false;
                }
            }
            rest = &rest[end..];
        } else if ch == '[' {
            let Some(end) = rest.find(']') else {
                return false;
            };
            let inner = rest[1..end].trim();
            if let Some((name, value)) = inner.split_once('=') {
                let value = value.trim().trim_matches(|c| c == '"' || c == '\'');
                if dom.get_attribute(node, name.trim()) != Some(value) {
                    return false;
                }
            } else if !dom.has_attribute(node, inner) {
                return false;
            }
            rest = &rest[end + 1..];
        } else {
            return false;
        }
    }
    true
}

fn simple_selector_matches(dom: &DomTree, node: NodeId, selector: &str) -> bool {
    selector
        .split(',')
        .any(|part| simple_match_compound(dom, node, part.trim()))
}

fn simple_query_all(dom: &DomTree, root: NodeId, selector: &str) -> Vec<NodeId> {
    if selector.trim().is_empty() {
        return Vec::new();
    }
    dom.descendants(root)
        .into_iter()
        .filter(|id| dom.is_element(*id) && simple_selector_matches(dom, *id, selector))
        .collect()
}

fn parse_style_decls(style: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for decl in style.split(';') {
        let Some((name, value)) = decl.split_once(':') else {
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

struct MockHost {
    dom: DomTree,
    current_url: String,
    local_storage: HashMap<String, String>,
    logs: Vec<(String, String)>,
    navigations: Vec<String>,
    pushes: Vec<(String, Option<String>)>,
    replaces: Vec<(String, Option<String>)>,
    backs: usize,
    forwards: usize,
    fetches: Vec<FetchBridgeRequest>,
    responses: HashMap<String, Result<FetchBridgeResponse, String>>,
    title: String,
    active: Option<NodeId>,
}

#[allow(dead_code)]
impl MockHost {
    fn with_html(html: &str) -> Self {
        Self {
            dom: browser_html::parse_document(html),
            current_url: "https://example.test/page".to_string(),
            local_storage: HashMap::new(),
            logs: Vec::new(),
            navigations: Vec::new(),
            pushes: Vec::new(),
            replaces: Vec::new(),
            backs: 0,
            forwards: 0,
            fetches: Vec::new(),
            responses: HashMap::new(),
            title: String::new(),
            active: None,
        }
    }

    fn messages(&self) -> Vec<&str> {
        self.logs
            .iter()
            .map(|(_, message)| message.as_str())
            .collect()
    }

    fn resolve_url(&self, url: &str) -> String {
        if url.starts_with("http://")
            || url.starts_with("https://")
            || url.starts_with("about:")
            || url.starts_with("file:")
        {
            url.to_string()
        } else if url.starts_with('/') {
            format!("https://example.test{url}")
        } else {
            format!("https://example.test/{url}")
        }
    }

    fn elements(&self) -> Vec<NodeId> {
        self.dom
            .descendants(NodeId::ROOT)
            .into_iter()
            .filter(|id| self.dom.is_element(*id))
            .collect()
    }
}

impl DomHostBridge for MockHost {
    fn get_element_by_id(&mut self, id: &str) -> Option<NodeId> {
        self.dom.get_element_by_id(id)
    }

    fn query_selector(&mut self, selector: &str) -> Option<NodeId> {
        self.query_selector_all(selector).into_iter().next()
    }

    fn query_selector_all(&mut self, selector: &str) -> Vec<NodeId> {
        simple_query_all(&self.dom, NodeId::ROOT, selector)
    }

    fn get_elements_by_class_name(&mut self, class: &str) -> Vec<NodeId> {
        let want = class.trim();
        if want.is_empty() {
            return Vec::new();
        }
        self.elements()
            .into_iter()
            .filter(|id| {
                self.dom
                    .get_attribute(*id, "class")
                    .is_some_and(|attr| attr.split_whitespace().any(|token| token == want))
            })
            .collect()
    }

    fn get_elements_by_tag_name(&mut self, tag: &str) -> Vec<NodeId> {
        let want = tag.trim();
        let all = want == "*";
        self.elements()
            .into_iter()
            .filter(|id| {
                all || self
                    .dom
                    .tag_name(*id)
                    .is_some_and(|actual| actual.eq_ignore_ascii_case(want))
            })
            .collect()
    }

    fn create_element(&mut self, tag: &str) -> NodeId {
        self.dom.create_element(&tag.to_ascii_lowercase())
    }

    fn create_element_ns(&mut self, tag: &str, namespace: &str) -> NodeId {
        let ns = match namespace {
            "http://www.w3.org/2000/svg" => Namespace::Svg,
            "http://www.w3.org/1998/Math/MathML" => Namespace::MathMl,
            _ => Namespace::Html,
        };
        self.dom.create_element_ns(&tag.to_ascii_lowercase(), ns)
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
        let ns = match namespace {
            "http://www.w3.org/2000/svg" => Namespace::Svg,
            "http://www.w3.org/1998/Math/MathML" => Namespace::MathMl,
            "http://www.w3.org/1999/xhtml" | "" => Namespace::Html,
            _ => Namespace::Xml,
        };
        self.dom
            .create_element_ns_owned(owner, &tag.to_ascii_lowercase(), ns)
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
        Some(self.dom.create_document(browser_dom::QuirksMode::NoQuirks))
    }

    fn parse_html_document(&mut self, html: &str) -> Option<NodeId> {
        Some(browser_html::parse_inert_html_document(&mut self.dom, html))
    }

    fn parse_xml_document(&mut self, text: &str, content_type: &str) -> Option<NodeId> {
        Some(browser_html::parse_xml_document(
            &mut self.dom,
            text,
            content_type,
        ))
    }

    fn create_html_document(&mut self, title: &str) -> Option<NodeId> {
        let doc = self.dom.create_document(browser_dom::QuirksMode::NoQuirks);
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

    fn doctype_name(&mut self, node: NodeId) -> Option<String> {
        match self.dom.node(node).map(|node| &node.data) {
            Some(NodeData::Doctype { name }) => Some(name.clone()),
            _ => None,
        }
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
        simple_selector_matches(&self.dom, node, selector)
    }

    fn query_selector_in(&mut self, root: NodeId, selector: &str) -> Option<NodeId> {
        simple_query_all(&self.dom, root, selector)
            .into_iter()
            .next()
    }

    fn query_selector_all_in(&mut self, root: NodeId, selector: &str) -> Vec<NodeId> {
        simple_query_all(&self.dom, root, selector)
    }

    fn get_element_by_id_in(&mut self, root: NodeId, id: &str) -> Option<NodeId> {
        self.dom.get_element_by_id_in(root, id)
    }

    fn get_elements_by_tag_name_in(&mut self, root: NodeId, tag: &str) -> Vec<NodeId> {
        let want = tag.trim();
        self.dom
            .descendants(root)
            .into_iter()
            .filter(|id| {
                self.dom
                    .tag_name(*id)
                    .is_some_and(|actual| want == "*" || actual.eq_ignore_ascii_case(want))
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
            .filter(|id| {
                self.dom
                    .get_attribute(*id, "class")
                    .is_some_and(|attr| attr.split_whitespace().any(|token| token == want))
            })
            .collect()
    }

    fn outer_html(&mut self, node: NodeId) -> Option<String> {
        self.dom.node(node)?;
        Some(self.dom.to_html_subtree(node))
    }

    fn css_supports(&mut self, property: &str, value: &str) -> bool {
        let prop = property.trim();
        let value = value.trim();
        !prop.is_empty() && !value.is_empty() && !prop.contains([';', '{', '}'])
    }

    fn bump_generation(&mut self) {
        self.dom.bump_generation();
    }

    fn adopt_node(&mut self, node: NodeId, doc: NodeId) -> bool {
        self.dom.set_owner_document_recursive(node, doc)
    }

    fn set_active_element(&mut self, node: Option<NodeId>) -> bool {
        if let Some(target) = node
            && (!self.dom.is_element(target) || !self.dom.is_connected(target))
        {
            return false;
        }
        if let Some(prev) = self.active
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
        if self.dom.node(parent).is_none() || self.dom.node(child).is_none() {
            return false;
        }
        self.dom.append_child(parent, child);
        self.dom.parent(child) == Some(parent)
    }

    fn insert_before(&mut self, parent: NodeId, child: NodeId, reference: Option<NodeId>) -> bool {
        if self.dom.node(parent).is_none() || self.dom.node(child).is_none() {
            return false;
        }
        if let Some(reference) = reference
            && self.dom.node(reference).is_none()
        {
            return false;
        }
        self.dom.insert_before(parent, child, reference);
        self.dom.parent(child) == Some(parent)
    }

    fn remove_child(&mut self, parent: NodeId, child: NodeId) -> bool {
        if self.dom.parent(child) != Some(parent) {
            return false;
        }
        self.dom.remove_child(parent, child);
        true
    }

    fn remove_node(&mut self, node: NodeId) -> bool {
        if node == NodeId::ROOT || self.dom.node(node).is_none() {
            return false;
        }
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
        self.dom.node(node)?;
        Some(self.dom.text_content(node))
    }

    fn set_text_content(&mut self, node: NodeId, text: &str) -> bool {
        if self.dom.node(node).is_none() {
            return false;
        }
        if self.dom.is_element(node)
            || matches!(
                self.dom.node(node).map(|n| &n.data),
                Some(NodeData::DocumentFragment)
            )
        {
            for child in self.dom.child_ids(node) {
                self.dom.remove_child(node, child);
            }
            if !text.is_empty() {
                let owner = self.dom.owner_document_of(node).unwrap_or(NodeId::ROOT);
                let text_node = self.dom.create_text_owned(owner, text);
                self.dom.append_child(node, text_node);
            }
            return true;
        }
        let changed = if let Some(n) = self.dom.node_mut(node) {
            match &mut n.data {
                NodeData::Text(value) | NodeData::Comment(value) => {
                    *value = text.to_string();
                    true
                }
                _ => false,
            }
        } else {
            false
        };
        if changed {
            self.dom.bump_generation();
        }
        changed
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
        browser_html::parse_fragment_into(&mut self.dom, node, html);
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
        parse_style_decls(style)
            .into_iter()
            .find_map(|(name, value)| {
                let matches = if prop.starts_with("--") {
                    name == prop
                } else {
                    name.eq_ignore_ascii_case(prop)
                };
                if matches && !value.is_empty() {
                    Some(value)
                } else {
                    None
                }
            })
    }

    fn set_style(&mut self, node: NodeId, prop: &str, value: &str) -> bool {
        if !self.dom.is_element(node) {
            return false;
        }
        let prop = prop.trim();
        let value = value.trim();
        let existing = self
            .dom
            .get_attribute(node, "style")
            .unwrap_or("")
            .to_string();
        let mut decls = parse_style_decls(&existing);
        let is_custom = prop.starts_with("--");
        decls.retain(|(name, _)| {
            if is_custom {
                name != prop
            } else {
                !name.eq_ignore_ascii_case(prop)
            }
        });
        if !prop.is_empty() && !value.is_empty() {
            decls.push((prop.to_string(), value.to_string()));
        }
        if decls.is_empty() {
            self.dom.remove_attribute(node, "style");
        } else {
            let joined = decls
                .iter()
                .map(|(name, value)| format!("{name}: {value}"))
                .collect::<Vec<_>>()
                .join("; ");
            self.dom.set_attribute(node, "style", &joined);
        }
        true
    }

    fn get_class_list(&mut self, node: NodeId) -> Option<String> {
        self.dom.get_attribute(node, "class").map(str::to_string)
    }

    fn set_class_list(&mut self, node: NodeId, classes: &str) -> bool {
        if !self.dom.is_element(node) {
            return false;
        }
        self.dom.set_attribute(node, "class", classes);
        true
    }

    fn event_parent(&mut self, node: NodeId) -> Option<NodeId> {
        self.dom.parent(node)
    }

    fn document_node(&mut self) -> NodeId {
        NodeId::ROOT
    }

    fn fetch(&mut self, req: &FetchBridgeRequest) -> Result<FetchBridgeResponse, String> {
        self.fetches.push(req.clone());
        if let Some(response) = self.responses.get(&req.url) {
            return response.clone();
        }
        Ok(FetchBridgeResponse {
            status: 200,
            status_text: "OK".to_string(),
            url: self.resolve_url(&req.url),
            content_type: Some("text/plain".to_string()),
            headers: vec![("content-type".to_string(), "text/plain".to_string())],
            body: format!("echo:{}:{}", req.method, req.url).into_bytes(),
            ok: true,
            response_type: "basic".to_string(),
            redirected: false,
        })
    }

    fn navigate(&mut self, url: &str) -> bool {
        self.navigations.push(url.to_string());
        self.current_url = self.resolve_url(url);
        true
    }

    fn current_url(&mut self) -> String {
        self.current_url.clone()
    }

    fn push_state(&mut self, state_json: &str, url: Option<&str>) -> bool {
        self.pushes
            .push((state_json.to_string(), url.map(str::to_string)));
        if let Some(url) = url {
            self.current_url = self.resolve_url(url);
        }
        true
    }

    fn replace_state(&mut self, state_json: &str, url: Option<&str>) -> bool {
        self.replaces
            .push((state_json.to_string(), url.map(str::to_string)));
        if let Some(url) = url {
            self.current_url = self.resolve_url(url);
        }
        true
    }

    fn history_back(&mut self) -> bool {
        self.backs += 1;
        true
    }

    fn history_forward(&mut self) -> bool {
        self.forwards += 1;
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
        self.logs.push((level.to_string(), message.to_string()));
    }

    fn set_document_title(&mut self, title: &str) -> bool {
        self.title = title.to_string();
        if let Some(title_element) = self.query_selector("title") {
            self.set_text_content(title_element, title);
        }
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
                    if let Some(option) = options.get(*selected_index) {
                        return Some(option.value.clone());
                    }
                }
                FormControlState::Checkbox { .. } | FormControlState::Radio { .. } => {}
            }
        }
        self.dom.get_attribute(node, "value").map(str::to_string)
    }

    fn set_value(&mut self, node: NodeId, value: &str) -> bool {
        let mut handled = false;
        if let Some(state) = self.dom.form_state_mut(node) {
            match state {
                FormControlState::Text { value: current, .. }
                | FormControlState::TextArea { value: current, .. } => {
                    *current = value.to_string();
                    handled = true;
                }
                FormControlState::Select { .. }
                | FormControlState::Checkbox { .. }
                | FormControlState::Radio { .. } => {}
            }
        }
        if handled {
            return true;
        }
        if self.dom.is_element(node) {
            self.dom.set_attribute(node, "value", value);
            true
        } else {
            false
        }
    }

    fn get_checked(&mut self, node: NodeId) -> bool {
        if let Some(
            FormControlState::Checkbox { checked } | FormControlState::Radio { checked, .. },
        ) = self.dom.form_state(node)
        {
            return *checked;
        }
        self.dom.get_attribute(node, "checked").is_some()
    }

    fn set_checked(&mut self, node: NodeId, checked: bool) -> bool {
        if let Some(
            FormControlState::Checkbox { checked: current }
            | FormControlState::Radio {
                checked: current, ..
            },
        ) = self.dom.form_state_mut(node)
        {
            *current = checked;
            return true;
        }
        if self.dom.is_element(node) {
            if checked {
                self.dom.set_attribute(node, "checked", "");
            } else {
                self.dom.remove_attribute(node, "checked");
            }
            true
        } else {
            false
        }
    }
}

// ---------------------------------------------------------------------------
// Always-on tests (default no-op build)
// ---------------------------------------------------------------------------

#[test]
fn limits_defaults_and_builders() {
    let limits = JsLimits::default();
    assert_eq!(limits.max_heap_bytes, 0);
    assert_eq!(limits.max_execution_ms, 2_000);
    assert_eq!(limits.max_call_stack_depth, 256);
    let custom = JsLimits::new()
        .with_max_heap_bytes(1024)
        .with_max_execution_ms(25)
        .with_max_call_stack_depth(32);
    assert_eq!(custom.max_heap_bytes, 1024);
    assert_eq!(custom.max_execution_ms, 25);
    assert_eq!(custom.max_call_stack_depth, 32);
}

#[test]
fn dom_event_constructors_and_flags() {
    let generic = DomEvent::new("custom");
    assert_eq!(generic.event_type, "custom");
    assert!(generic.bubbles && generic.cancelable);
    assert_eq!(generic.target, NodeId::ROOT);
    assert!(generic.mouse.is_none() && generic.key.is_none());

    let mut click = DomEvent::click(12.5, 34.25, MouseButton::Right);
    assert_eq!(click.event_type, "click");
    assert!(click.bubbles && click.cancelable);
    let mouse = click.mouse.expect("click carries mouse data");
    assert!((mouse.x - 12.5).abs() < f32::EPSILON);
    assert!((mouse.y - 34.25).abs() < f32::EPSILON);
    assert_eq!(mouse.button, MouseButton::Right);
    click.prevent_default();
    assert!(click.default_prevented);
    assert!(!click.propagation_stopped);
    click.stop_propagation();
    assert!(click.propagation_stopped);

    let mut input = DomEvent::input();
    assert_eq!(input.event_type, "input");
    assert!(input.bubbles);
    assert!(!input.cancelable);
    input.prevent_default();
    assert!(
        !input.default_prevented,
        "non-cancelable events ignore preventDefault"
    );

    let key = KeyEvent::new("Enter", "Enter", Some("\n".into()), Modifiers::NONE);
    let keydown = DomEvent::keydown(key.clone());
    assert_eq!(keydown.event_type, "keydown");
    assert_eq!(keydown.key, Some(key.clone()));
    assert!(keydown.bubbles && keydown.cancelable);
    let keyup = DomEvent::keyup(key.clone());
    assert_eq!(keyup.event_type, "keyup");
    assert_eq!(keyup.key, Some(key));
    assert!(keyup.bubbles && keyup.cancelable);

    let quiet = DomEvent::new("focus")
        .with_bubbles(false)
        .with_cancelable(false);
    assert!(!quiet.bubbles && !quiet.cancelable);
}

#[test]
fn js_error_display_and_error_trait() {
    let err = JsError::Syntax("bad token".into());
    assert!(err.to_string().contains("bad token"));
    let _: &dyn std::error::Error = &err;
    assert!(JsError::Timeout.to_string().contains("timed out"));
    assert_eq!(
        JsError::Unsupported("x".into()),
        JsError::Unsupported("x".into())
    );
}

#[test]
fn noop_engine_is_inert() {
    let mut host = MockHost::with_html("<p>x</p>");
    let mut engine = NoopJsEngine::new();
    assert_eq!(engine.limits(), &JsLimits::default());
    assert_eq!(JS_ENGINE_AVAILABLE, cfg!(feature = "js-engine"));
    assert_eq!(engine.eval_script("throw 1", "x.js", &mut host), Ok(()));
    assert_eq!(
        engine.eval_module("export const x = 1;", "m.js", &mut host),
        Ok(())
    );
    assert_eq!(
        engine.dispatch_event(NodeId(1), &DomEvent::new("click"), &mut host),
        Ok(false)
    );
    assert_eq!(
        engine.dispatch_lifecycle(LifecyclePhase::Interactive, &mut host),
        Ok(())
    );
    assert!(!engine.has_pending_work());
    assert_eq!(engine.run_microtasks(&mut host), Ok(()));
    assert_eq!(engine.run_due_timers(100, &mut host), Ok(()));
    assert_eq!(engine.memory_usage_bytes(), 0);
    engine.trigger_gc();
    assert!(host.logs.is_empty());
    let boxed = create_engine(JsLimits::default()).expect("factory engine");
    if JS_ENGINE_AVAILABLE {
        assert!(boxed.memory_usage_bytes() > 0);
    } else {
        assert_eq!(boxed.memory_usage_bytes(), 0);
    }
}

#[test]
fn fetch_bridge_types_and_timer_kind() {
    let req = FetchBridgeRequest::get("/api", Some("https://example.test/".into()));
    assert_eq!(req.method, "GET");
    assert!(req.body.is_none());
    let post =
        FetchBridgeRequest::post("/submit", b"abc".to_vec(), Some("text/plain".into()), None);
    assert_eq!(post.method, "POST");
    assert_eq!(post.body.as_deref(), Some(&b"abc"[..]));
    let resp = FetchBridgeResponse {
        status: 200,
        status_text: "OK".into(),
        url: "/api".into(),
        content_type: Some("text/plain".into()),
        headers: vec![("content-type".into(), "text/plain".into())],
        body: b"ok".to_vec(),
        ok: true,
        response_type: "basic".into(),
        redirected: false,
    };
    assert!(resp.ok);
    assert_ne!(TimerKind::Timeout, TimerKind::Interval);
    assert_ne!(TimerKind::AnimationFrame, TimerKind::Timeout);
}

// ---------------------------------------------------------------------------
// QuickJS feature tests
// ---------------------------------------------------------------------------

#[cfg(feature = "js-engine")]
mod quickjs_tests {
    use super::*;
    use crate::QuickJsEngine;
    use std::time::{Duration, Instant};

    fn new_engine(limits: JsLimits) -> QuickJsEngine {
        QuickJsEngine::new(limits).expect("QuickJS engine")
    }

    #[test]
    fn eval_basic_variables_and_console() {
        let mut host = MockHost::with_html("<body></body>");
        let mut engine = new_engine(JsLimits::default());
        engine.eval_script("1 + 2;", "basic.js", &mut host).unwrap();
        engine
            .eval_script("var counter = 40;", "a.js", &mut host)
            .unwrap();
        engine
            .eval_script(
                "counter = counter + 2; console.log('value', counter); console.warn('careful'); console.error('bad');",
                "b.js",
                &mut host,
            )
            .unwrap();
        assert!(
            host.logs
                .contains(&("log".to_string(), "value 42".to_string()))
        );
        assert!(
            host.logs
                .contains(&("warn".to_string(), "careful".to_string()))
        );
        assert!(
            host.logs
                .contains(&("error".to_string(), "bad".to_string()))
        );
        assert_eq!(host.logs.len(), 3);
    }

    #[test]
    fn dom_queries_traversal_and_form_values() {
        let html = r#"<!DOCTYPE html><html><head><title>Query Page</title></head><body><div id="app" class="main"><p id="p1">Hello</p><span class="note">A</span><span class="note">B</span></div><input id="inp" value="start"><button id="btn">B</button></body></html>"#;
        let mut host = MockHost::with_html(html);
        host.active = host.dom.get_element_by_id("btn");
        let mut engine = new_engine(JsLimits::default());
        engine
            .eval_script(
                r#"
const p = document.getElementById('p1');
console.log('id', p.tagName, p.textContent);
console.log('missing', document.getElementById('nope') === null ? 'null' : 'bad');
const note = document.querySelector('.note');
console.log('qs', note.textContent, document.querySelector('#app').id, document.querySelector('p.note') === null ? 'null' : 'bad');
const notes = document.querySelectorAll('.note');
console.log('qsa', notes.length, notes[0].textContent, notes[1].textContent);
console.log('tags', document.getElementsByTagName('span').length, document.getElementsByTagName('*').length > 0 ? 'some' : 'none');
console.log('classes', document.getElementsByClassName('note').length);
console.log('body', document.body.tagName, document.documentElement.tagName);
console.log('title', document.title);
document.title = 'Changed';
console.log('title2', document.title);
const inp = document.getElementById('inp');
console.log('value', inp.value);
inp.value = 'changed';
console.log('value2', inp.value);
console.log('active', document.activeElement ? document.activeElement.id : 'none');
"#,
                "query.js",
                &mut host,
            )
            .unwrap();
        assert_eq!(
            host.messages(),
            vec![
                "id P Hello",
                "missing null",
                "qs A app null",
                "qsa 2 A B",
                "tags 2 some",
                "classes 2",
                "body BODY HTML",
                "title Query Page",
                "title2 Changed",
                "value start",
                "value2 changed",
                "active btn",
            ]
        );
    }

    #[test]
    fn dom_mutation_attributes_class_style_inner_html() {
        let mut host = MockHost::with_html(r#"<div id="app"></div>"#);
        let mut engine = new_engine(JsLimits::default());
        engine
            .eval_script(
                r#"
const app = document.getElementById('app');
const d = document.createElement('div');
d.setAttribute('data-x', '1');
console.log('attr', d.getAttribute('data-x'), d.hasAttribute('data-x'), d.getAttribute('nope') === null ? 'null' : 'bad');
d.className = 'a b';
d.classList.add('c');
d.classList.remove('a');
console.log('cls', d.className, d.classList.contains('b'), d.classList.contains('a'), d.classList.toggle('b'), d.classList.contains('b'));
d.style.color = 'red';
d.style.setProperty('background-color', 'blue');
console.log('style', d.style.color, d.style.getPropertyValue('background-color'), d.style.backgroundColor);
d.textContent = 'hello';
app.appendChild(d);
console.log('text', d.tagName, d.textContent, d.parentNode.id, app.firstElementChild === d, app.children.length);
const s = document.createElement('section');
s.innerHTML = '<span class="inner">ok</span>';
app.appendChild(s);
const inner = s.firstElementChild;
console.log('inner', inner.tagName, inner.className, inner.textContent, s.children.length, s.innerHTML);
d.removeAttribute('data-x');
console.log('removed-attr', d.hasAttribute('data-x'));
d.remove();
console.log('detached', d.parentNode === null ? 'null' : 'bad', app.children.length);
"#,
                "mutate.js",
                &mut host,
            )
            .unwrap();
        assert_eq!(
            host.messages(),
            vec![
                "attr 1 true null",
                "cls b c true false false false",
                "style red blue blue",
                "text DIV hello app true 1",
                "inner SPAN inner ok 1 <span class=\"inner\">ok</span>",
                "removed-attr false",
                "detached null 1",
            ]
        );
    }

    #[test]
    fn dom_insert_before_and_remove_child() {
        let mut host = MockHost::with_html("<body></body>");
        let mut engine = new_engine(JsLimits::default());
        engine
            .eval_script(
                r#"
const box = document.createElement('div');
const a = document.createElement('span'); a.textContent = 'a';
const b = document.createElement('span'); b.textContent = 'b';
box.appendChild(a);
box.insertBefore(b, a);
console.log('order', box.children[0].textContent, box.children[1].textContent, b.nextSibling === a ? 'next' : 'bad', a.previousSibling === b ? 'prev' : 'bad');
box.removeChild(b);
console.log('after-remove', box.children.length, b.parentNode === null ? 'null' : 'bad');
document.body.appendChild(box);
console.log('appended', box.parentNode === document.body ? 'body' : 'bad', document.body.children.length);
"#,
                "dom2.js",
                &mut host,
            )
            .unwrap();
        assert_eq!(
            host.messages(),
            vec![
                "order b a next prev",
                "after-remove 1 null",
                "appended body 1"
            ]
        );
    }

    #[test]
    fn event_dispatch_capture_bubble_and_details() {
        let html = r#"<!DOCTYPE html><html><head></head><body><div id="parent"><button id="btn">Go</button></div></body></html>"#;
        let mut host = MockHost::with_html(html);
        let mut engine = new_engine(JsLimits::default());
        engine
            .eval_script(
                r#"
globalThis.order = [];
window.addEventListener('click', () => order.push('window-capture'), true);
document.addEventListener('click', () => order.push('doc-capture'), true);
const parent = document.getElementById('parent');
const btn = document.getElementById('btn');
parent.addEventListener('click', () => order.push('parent-capture'), true);
btn.addEventListener('click', () => order.push('btn-capture'), true);
btn.addEventListener('click', e => { order.push('btn'); console.log('target', e.target.id, e.clientX, e.clientY, e.button); });
parent.addEventListener('click', e => { order.push('parent'); console.log('parent-current', e.currentTarget.id); });
document.addEventListener('click', () => order.push('doc-bubble'));
window.addEventListener('click', () => order.push('window-bubble'));
btn.addEventListener('keydown', e => console.log('key', e.key, e.code, e.ctrlKey ? 'ctrl' : 'none'));
"#,
                "events.js",
                &mut host,
            )
            .unwrap();
        let btn = host.dom.get_element_by_id("btn").unwrap();
        let prevented = engine
            .dispatch_event(
                btn,
                &DomEvent::click(10.0, 20.0, MouseButton::Left),
                &mut host,
            )
            .unwrap();
        assert!(!prevented);
        engine
            .eval_script(
                "console.log('order', order.join(','));",
                "report.js",
                &mut host,
            )
            .unwrap();
        assert_eq!(
            host.messages(),
            vec![
                "target btn 10 20 0",
                "parent-current parent",
                "order window-capture,doc-capture,parent-capture,btn-capture,btn,parent,doc-bubble,window-bubble",
            ]
        );

        let key = KeyEvent::new(
            "Enter",
            "Enter",
            Some("\n".into()),
            Modifiers::new(false, true, false, false),
        );
        let prevented = engine
            .dispatch_event(btn, &DomEvent::keydown(key), &mut host)
            .unwrap();
        assert!(!prevented);
        assert!(
            host.logs
                .iter()
                .any(|(_, msg)| msg == "key Enter Enter ctrl")
        );

        let missing = engine
            .dispatch_event(
                NodeId(9999),
                &DomEvent::click(1.0, 2.0, MouseButton::Left),
                &mut host,
            )
            .unwrap();
        assert!(!missing);
    }

    #[test]
    fn event_prevent_default_stop_propagation_remove_and_click_method() {
        let html = r#"<!DOCTYPE html><html><head></head><body><div id="parent"><button id="btn">Go</button></div></body></html>"#;
        let mut host = MockHost::with_html(html);
        let mut engine = new_engine(JsLimits::default());
        engine
            .eval_script(
                r#"
const parent = document.getElementById('parent');
const btn = document.getElementById('btn');
globalThis.flow = [];
btn.addEventListener('click', e => { flow.push('btn-capture'); e.stopPropagation(); }, true);
btn.addEventListener('click', e => { flow.push('btn-bubble'); e.preventDefault(); });
parent.addEventListener('click', () => flow.push('parent'));
function removed() { flow.push('removed'); }
btn.addEventListener('click', removed);
btn.removeEventListener('click', removed);
"#,
                "events2.js",
                &mut host,
            )
            .unwrap();
        let btn = host.dom.get_element_by_id("btn").unwrap();
        let prevented = engine
            .dispatch_event(
                btn,
                &DomEvent::click(1.0, 2.0, MouseButton::Left),
                &mut host,
            )
            .unwrap();
        assert!(prevented);
        engine
            .eval_script(
                "console.log('flow', flow.join(',')); btn.click(); console.log('after-click', flow.length);",
                "report.js",
                &mut host,
            )
            .unwrap();
        assert_eq!(
            host.messages(),
            vec!["flow btn-capture,btn-bubble", "after-click 4"]
        );
    }

    #[test]
    fn timers_ordering_intervals_and_clear() {
        let mut host = MockHost::with_html("<body></body>");
        let mut engine = new_engine(JsLimits::default());
        engine
            .eval_script(
                r#"
globalThis.seen = [];
setTimeout(() => seen.push('a'), 20);
const b = setTimeout(() => seen.push('b'), 10);
setTimeout(() => seen.push('c'), 10);
clearTimeout(b);
setTimeout(() => seen.push('d'), 0);
let count = 0;
const iv = setInterval(() => { count++; seen.push('iv' + count); if (count >= 2) clearInterval(iv); }, 5);
requestAnimationFrame(t => seen.push('raf' + t));
"#,
                "timers.js",
                &mut host,
            )
            .unwrap();
        engine.run_due_timers(0, &mut host).unwrap();
        engine.run_due_timers(5, &mut host).unwrap();
        engine.run_due_timers(9, &mut host).unwrap();
        engine.run_due_timers(10, &mut host).unwrap();
        engine.run_due_timers(16, &mut host).unwrap();
        engine.run_due_timers(20, &mut host).unwrap();
        engine
            .eval_script(
                "console.log('timers', seen.join(','), String(count));",
                "report.js",
                &mut host,
            )
            .unwrap();
        assert_eq!(host.messages(), vec!["timers d,iv1,c,iv2,raf16,a 2"]);
    }

    #[test]
    fn timer_promise_jobs_wait_for_run_microtasks() {
        let mut host = MockHost::with_html("<body></body>");
        let mut engine = new_engine(JsLimits::default());
        engine
            .eval_script(
                "setTimeout(() => { Promise.resolve().then(() => { document.body.setAttribute('data-micro', 'yes'); }); }, 10);",
                "micro.js",
                &mut host,
            )
            .unwrap();
        engine.run_due_timers(10, &mut host).unwrap();
        let body = host.query_selector("body").unwrap();
        assert_eq!(host.get_attribute(body, "data-micro"), None);
        engine.run_microtasks(&mut host).unwrap();
        assert_eq!(
            host.get_attribute(body, "data-micro").as_deref(),
            Some("yes")
        );
    }

    #[test]
    fn infinite_loop_times_out_and_engine_recovers() {
        let mut host = MockHost::with_html("<body></body>");
        let mut engine = new_engine(JsLimits::default().with_max_execution_ms(50));
        let started = Instant::now();
        let result = engine.eval_script("while (true) {}", "loop.js", &mut host);
        assert_eq!(result, Err(JsError::Timeout));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "watchdog took too long: {:?}",
            started.elapsed()
        );
        engine
            .eval_script("console.log('recovered');", "ok.js", &mut host)
            .unwrap();
        assert_eq!(host.messages(), vec!["recovered"]);
    }

    #[test]
    fn memory_limit_reports_out_of_memory() {
        let mut host = MockHost::with_html("<body></body>");
        let mut engine = new_engine(
            JsLimits::default()
                .with_max_heap_bytes(1024 * 1024)
                .with_max_execution_ms(3000),
        );
        let result = engine.eval_script(
            "const a = []; while (true) { a.push(new Array(200).fill('xxxxxxxxxx')); }",
            "oom.js",
            &mut host,
        );
        assert_eq!(result, Err(JsError::OutOfMemory));
    }

    #[test]
    fn default_heap_limit_is_unlimited_and_can_be_cleared() {
        let mut host = MockHost::with_html("<body></body>");
        let engine = new_engine(JsLimits::default());
        assert_eq!(engine.max_heap_bytes(), 0);
        let mut capped = new_engine(
            JsLimits::default()
                .with_max_heap_bytes(1024 * 1024)
                .with_max_execution_ms(3000),
        );
        assert_eq!(capped.max_heap_bytes(), 1024 * 1024);
        capped.set_max_heap_bytes(0);
        assert_eq!(capped.max_heap_bytes(), 0);
        let result = capped.eval_script(
            "var big = new Uint8Array(8 * 1024 * 1024); big[0] = 1; big[big.length - 1] = 2; big[0] + big[big.length - 1];",
            "unlimited.js",
            &mut host,
        );
        assert!(
            result.is_ok(),
            "unlimited heap rejected allocation: {result:?}"
        );
    }

    #[test]
    fn fetch_promises_text_json_and_rejection() {
        let mut host = MockHost::with_html("<body></body>");
        host.responses.insert(
            "https://example.test/hello".into(),
            Ok(FetchBridgeResponse {
                status: 200,
                status_text: "OK".into(),
                url: "https://example.test/hello".into(),
                content_type: Some("text/plain".into()),
                headers: vec![("content-type".into(), "text/plain".into())],
                body: b"hello body".to_vec(),
                ok: true,
                response_type: "basic".into(),
                redirected: false,
            }),
        );
        host.responses.insert(
            "https://example.test/json".into(),
            Ok(FetchBridgeResponse {
                status: 201,
                status_text: "Created".into(),
                url: "https://example.test/json".into(),
                content_type: Some("application/json".into()),
                headers: vec![("content-type".into(), "application/json".into())],
                body: br#"{"name":"browser","n":3}"#.to_vec(),
                ok: true,
                response_type: "basic".into(),
                redirected: false,
            }),
        );
        host.responses.insert(
            "https://example.test/fail".into(),
            Err("blocked by policy".into()),
        );
        let mut engine = new_engine(JsLimits::default());
        engine
            .eval_script(
                r#"
fetch('/hello', { method: 'POST', body: 'ping', headers: { 'Content-Type': 'text/plain' } })
  .then(r => { console.log('resp', r.ok, r.status, r.url, r.headers.get('content-type')); return r.text(); })
  .then(t => console.log('text', t));
fetch('/json').then(r => r.json()).then(j => console.log('json', j.name, j.n));
fetch('/fail').then(() => console.log('bad')).catch(e => console.log('caught', e.message));
"#,
                "fetch.js",
                &mut host,
            )
            .unwrap();
        let messages = host.messages();
        for expected in [
            "resp true 200 https://example.test/hello text/plain",
            "text hello body",
            "json browser 3",
            "caught blocked by policy",
        ] {
            assert!(
                messages.contains(&expected),
                "missing {expected:?} in {messages:?}"
            );
        }
        assert!(!messages.contains(&"bad"));
        let hello = host
            .fetches
            .iter()
            .find(|req| req.url == "https://example.test/hello")
            .expect("hello request recorded");
        assert_eq!(hello.method, "POST");
        assert_eq!(hello.body.as_deref(), Some(&b"ping"[..]));
        assert_eq!(hello.content_type.as_deref(), Some("text/plain"));
        assert_eq!(
            hello.source_url.as_deref(),
            Some("https://example.test/page")
        );
    }

    #[test]
    fn storage_location_history() {
        let html = r#"<!DOCTYPE html><html><head><title>Stor</title></head><body></body></html>"#;
        let mut host = MockHost::with_html(html);
        let mut engine = new_engine(JsLimits::default());
        engine
            .eval_script(
                r#"
localStorage.setItem('k', 'v');
console.log('ls1', localStorage.getItem('k'));
console.log('ls2', localStorage.getItem('missing') === null ? 'null' : 'bad');
localStorage.foo = 'bar';
console.log('ls3', localStorage.foo);
localStorage.removeItem('k');
console.log('ls4', localStorage.getItem('k') === null ? 'gone' : 'still');
localStorage.clear();
console.log('ls5', localStorage.getItem('foo') === null ? 'cleared' : 'bad');
sessionStorage.setItem('s', '1');
console.log('ss', sessionStorage.getItem('s'), sessionStorage.getItem('none') === null ? 'null' : 'bad');
console.log('ua', navigator.userAgent.indexOf('Chrome') >= 0 ? 'has' : 'no');
location.href = '/next';
console.log('path', location.pathname, location.hostname);
history.pushState({a:1}, '', '/pushed');
console.log('state', history.state.a);
history.replaceState({b:2}, '', '/replaced');
console.log('state2', history.state.b);
history.back();
history.forward();
"#,
                "web.js",
                &mut host,
            )
            .unwrap();
        engine
            .eval_script(
                "console.log('ss2', sessionStorage.getItem('s'));",
                "web2.js",
                &mut host,
            )
            .unwrap();
        assert_eq!(
            host.messages(),
            vec![
                "ls1 v",
                "ls2 null",
                "ls3 bar",
                "ls4 gone",
                "ls5 cleared",
                "ss 1 null",
                "ua has",
                "path /next example.test",
                "state 1",
                "state2 2",
                "ss2 1",
            ]
        );
        assert!(host.local_storage.is_empty());
        assert_eq!(host.navigations, vec!["/next".to_string()]);
        assert_eq!(
            host.pushes,
            vec![("{\"a\":1}".to_string(), Some("/pushed".to_string()))]
        );
        assert_eq!(
            host.replaces,
            vec![("{\"b\":2}".to_string(), Some("/replaced".to_string()))]
        );
        assert_eq!(host.backs, 1);
        assert_eq!(host.forwards, 1);
    }

    #[test]
    fn script_errors_do_not_panic_and_engine_recovers() {
        let mut host = MockHost::with_html("<body></body>");
        let mut engine = new_engine(JsLimits::default());
        match engine.eval_script("function (", "syntax.js", &mut host) {
            Err(JsError::Syntax(message)) => {
                assert!(
                    message.to_ascii_lowercase().contains("syntax"),
                    "unexpected syntax message: {message}"
                );
            }
            other => panic!("expected Syntax error, got {other:?}"),
        }
        match engine.eval_script("throw new Error('boom')", "throw.js", &mut host) {
            Err(JsError::Runtime(message)) => assert!(message.contains("boom")),
            other => panic!("expected Runtime error, got {other:?}"),
        }
        match engine.eval_script("missingFunction()", "ref.js", &mut host) {
            Err(JsError::Runtime(message)) => {
                assert!(message.contains("ReferenceError") || message.contains("missingFunction"));
            }
            other => panic!("expected Runtime error, got {other:?}"),
        }
        engine
            .eval_script("console.log('alive');", "ok.js", &mut host)
            .unwrap();
        assert_eq!(host.messages(), vec!["alive"]);
    }

    #[test]
    fn detached_and_destroyed_nodes_are_safe() {
        let mut host = MockHost::with_html(r#"<div id="gone">G</div>"#);
        let mut engine = new_engine(JsLimits::default());
        engine
            .eval_script(
                "globalThis.g = document.getElementById('gone'); console.log('before', g.textContent, g.tagName);",
                "before.js",
                &mut host,
            )
            .unwrap();
        let gone = host.dom.get_element_by_id("gone").unwrap();
        assert!(host.dom.destroy_subtree(gone) > 0);
        engine
            .eval_script(
                r#"
console.log('destroyed', g.textContent === null ? 'null' : g.textContent);
g.setAttribute('a', 'b');
console.log('destroyed2', g.hasAttribute('a'), g.getAttribute('a') === null ? 'null' : 'bad');
console.log('destroyed3', g.parentNode === null ? 'null' : 'bad', g.appendChild(g) === null ? 'null' : 'bad', g.tagName === null ? 'null' : 'bad');
"#,
                "after.js",
                &mut host,
            )
            .unwrap();
        assert_eq!(
            host.messages(),
            vec![
                "before G DIV",
                "destroyed null",
                "destroyed2 false null",
                "destroyed3 null null null",
            ]
        );
    }

    #[test]
    fn module_eval_supports_import_meta_and_relative_imports() {
        let mut host = MockHost::with_html("<body></body>");
        host.responses.insert(
            "https://example.test/dep.js".into(),
            Ok(FetchBridgeResponse {
                status: 200,
                status_text: "OK".into(),
                url: "https://example.test/dep.js".into(),
                content_type: Some("text/javascript".into()),
                headers: vec![("content-type".into(), "text/javascript".into())],
                body: b"export const value = 41; export const depUrl = import.meta.url;".to_vec(),
                ok: true,
                response_type: "basic".into(),
                redirected: false,
            }),
        );
        let mut engine = new_engine(JsLimits::default());
        engine
            .eval_module(
                r#"
import { value, depUrl } from './dep.js';
console.log('meta', import.meta.url, import.meta.resolve('./dep.js'));
console.log('dep', value, depUrl);
export const answer = value + 1;
"#,
                "https://example.test/app.js",
                &mut host,
            )
            .unwrap();
        assert_eq!(
            host.messages(),
            vec![
                "meta https://example.test/app.js https://example.test/dep.js",
                "dep 41 https://example.test/dep.js",
            ]
        );
        let dep = host
            .fetches
            .iter()
            .find(|req| req.url == "https://example.test/dep.js")
            .expect("dependency module fetched");
        assert_eq!(dep.source_url.as_deref(), Some("https://example.test/page"));
        let bare = engine.eval_module(
            "import x from 'bare-specifier';",
            "https://example.test/app.js",
            &mut host,
        );
        assert!(bare.is_err(), "bare specifier must fail: {bare:?}");
    }

    #[test]
    fn media_api_fallback_without_host_backend() {
        let mut host = MockHost::with_html("<body><video id='v' src='movie.mp4'></video></body>");
        let mut engine = new_engine(JsLimits::default());
        engine
            .eval_script(
                r#"
const v = document.getElementById('v');
console.log('canplay', JSON.stringify(v.canPlayType('video/mp4')), JSON.stringify(v.canPlayType('video/webm')), typeof MediaSource, typeof SourceBuffer, MediaSource.isTypeSupported('video/mp4; codecs="avc1.42E01E"'));
let msErr = 'none';
try { new MediaSource(); } catch (e) { msErr = e.name; }
console.log('mse', msErr);
console.log('state', v.paused, v.ended, v.readyState, v.networkState, Number.isNaN(v.duration), v.videoWidth, v.videoHeight, v.currentSrc, v.error);
console.log('types', v instanceof HTMLMediaElement, typeof MediaError, MediaError.MEDIA_ERR_SRC_NOT_SUPPORTED, HTMLMediaElement.HAVE_ENOUGH_DATA);
v.play().then(function () { console.log('play ok'); }, function (e) { console.log('play rejected', e.name); });
v.load();
v.pause();
"#,
                "media.js",
                &mut host,
            )
            .unwrap();
        engine.run_microtasks(&mut host).unwrap();
        assert_eq!(
            host.messages(),
            vec![
                "canplay \"\" \"\" function function false",
                "mse NotSupportedError",
                "state true false 0 0 true 0 0 https://example.test/movie.mp4 null",
                "types true function 4 4",
                "play rejected NotSupportedError",
            ]
        );
    }

    #[test]
    fn promise_rejection_event_and_prototype_chain() {
        let mut host = MockHost::with_html("<body><button id='b'>B</button></body>");
        let mut engine = new_engine(JsLimits::default());
        engine
            .eval_script(
                r#"
console.log('ctors', typeof PromiseRejectionEvent, typeof Event, typeof CustomEvent, typeof MouseEvent, typeof KeyboardEvent, typeof ErrorEvent);
const reason = { code: 42 };
const pre = new PromiseRejectionEvent('unhandledrejection', { promise: Promise.resolve(1), reason: reason, cancelable: true });
console.log('pre', pre.type, pre.reason.code, pre.cancelable, pre instanceof Event);
console.log('chain', window instanceof EventTarget, document instanceof Document, document instanceof Node, document.body instanceof HTMLElement, document.body instanceof Element, document.body instanceof Node, document.body instanceof EventTarget);
const t = new EventTarget();
let got = 0;
t.addEventListener('x', function (e) { got = e.detail; });
const ev = new CustomEvent('x', { detail: 9 });
console.log('dispatch', t.dispatchEvent(ev), got, ev.target === t);
console.log('nativePromise', Promise.resolve(5).then ? 'ok' : 'no');
"#,
                "web.js",
                &mut host,
            )
            .unwrap();
        assert_eq!(
            host.messages(),
            vec![
                "ctors function function function function function function",
                "pre unhandledrejection 42 true true",
                "chain true true true true true true true",
                "dispatch true 9 true",
                "nativePromise ok",
            ]
        );
    }

    #[test]
    fn event_constructors_bubbling_cancel_and_create_event() {
        let mut host = MockHost::with_html(r#"<div id="parent"><button id="btn">B</button></div>"#);
        let mut engine = new_engine(JsLimits::default());
        engine
            .eval_script(
                r#"
const order = [];
const parent = document.getElementById('parent');
const btn = document.getElementById('btn');
parent.addEventListener('ping', function (e) { order.push('parent:' + e.eventPhase + ':' + (e.currentTarget === parent)); });
btn.addEventListener('ping', function (e) { order.push('btn:' + e.eventPhase + ':' + (e.currentTarget === btn) + ':' + e.detail); e.preventDefault(); });
const ev = new CustomEvent('ping', { bubbles: true, cancelable: true, detail: 7 });
const result = btn.dispatchEvent(ev);
console.log('ping', result, ev.defaultPrevented, ev.target === btn, order.join(','), ev.composedPath().length >= 3);
const mouse = new MouseEvent('click', { bubbles: true, cancelable: true, clientX: 5, clientY: 6, button: 1, ctrlKey: true });
let mouseSeen = '';
btn.addEventListener('click', function (e) { mouseSeen = [e.clientX, e.clientY, e.button, e.ctrlKey, e instanceof MouseEvent, e instanceof Event].join('|'); });
btn.dispatchEvent(mouse);
console.log('mouse', mouseSeen);
let keySeen = '';
btn.addEventListener('keydown', function (e) { keySeen = [e.key, e.code, e.shiftKey, e instanceof KeyboardEvent].join('|'); });
btn.dispatchEvent(new KeyboardEvent('keydown', { key: 'A', code: 'KeyA', shiftKey: true, bubbles: true }));
console.log('key', keySeen);
const legacy = document.createEvent('MouseEvents');
legacy.initMouseEvent('click', true, true, window, 0, 0, 0, 11, 12, false, false, false, false, 2, null);
let legacySeen = '';
btn.addEventListener('click', function (e) { if (e !== mouse) legacySeen = [e.clientX, e.clientY, e.button].join('|'); });
btn.dispatchEvent(legacy);
console.log('legacy', legacySeen);
const err = new ErrorEvent('error', { message: 'boom', filename: 'a.js', lineno: 3 });
console.log('error', err.message, err.filename, err.lineno);
"#,
                "events.js",
                &mut host,
            )
            .unwrap();
        assert_eq!(
            host.messages(),
            vec![
                "ping false true true btn:2:true:7,parent:3:true true",
                "mouse 5|6|1|true|true|true",
                "key A|KeyA|true|true",
                "legacy 11|12|2",
                "error boom a.js 3",
            ]
        );
    }

    #[test]
    fn web_apis_lifecycle_performance_fragment_image() {
        let mut host = MockHost::with_html(
            r#"<html><head><script id="s1"></script></head><body><p id="p">x</p></body></html>"#,
        );
        let mut engine = new_engine(JsLimits::default());
        engine
            .eval_script(
                r#"
globalThis.events = [];
console.log('initial', document.readyState, document.scripts.length);
document.addEventListener('DOMContentLoaded', function (e) { events.push('dcl:' + document.readyState + ':' + (e.target === document)); });
window.addEventListener('load', function (e) { events.push('load:' + document.readyState + ':' + (e.target === window)); });
const frag = document.createDocumentFragment();
const span = document.createElement('span');
span.textContent = 'frag';
frag.appendChild(span);
const fragClone = frag.cloneNode(true);
document.body.appendChild(fragClone);
console.log('frag', frag.childNodes.length, fragClone.childNodes.length, document.body.querySelector('span').textContent, span.parentNode === frag);
const img = new Image(10, 20);
img.setAttribute('src', '/pic.png');
console.log('img', img.tagName, img.width, img.height, img.src, img instanceof Image, img instanceof HTMLElement);
const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
console.log('ns', svg.namespaceURI, document.body.namespaceURI);
console.log('perf', typeof performance.now, performance.now() >= 0, typeof performance.timeOrigin, typeof performance.timing.navigationStart, performance.timing.responseStart > 0);
performance.mark('a');
performance.mark('b');
const m = performance.measure('m', 'a', 'b');
const nav = performance.measure('nav', 'navigationStart', 'b');
const po = new PerformanceObserver(function () {});
po.observe({ type: 'mark' });
po.disconnect();
console.log('perf2', nav.startTime === 0, typeof PerformanceObserver, po.takeRecords().length);
console.log('marks', performance.getEntriesByName('a').length, performance.getEntriesByType('measure').length, m.name, m.duration >= 0);
performance.clearMarks('a');
console.log('cleared', performance.getEntriesByName('a').length, performance.getEntriesByName('b').length);
console.log('impl', document.implementation.hasFeature('HTML', '1.0'), document.fonts.status);
"#,
                "web.js",
                &mut host,
            )
            .unwrap();
        engine
            .dispatch_lifecycle(LifecyclePhase::Interactive, &mut host)
            .unwrap();
        engine
            .dispatch_lifecycle(LifecyclePhase::Complete, &mut host)
            .unwrap();
        engine
            .eval_script(
                "console.log('events', events.join(','), document.readyState, typeof performance.timing.domContentLoadedEventStart, performance.timing.loadEventEnd >= performance.timing.loadEventStart);",
                "after.js",
                &mut host,
            )
            .unwrap();
        assert_eq!(
            host.messages(),
            vec![
                "initial loading 1",
                "frag 1 0 frag true",
                "img IMG 10 20 https://example.test/pic.png true true",
                "ns http://www.w3.org/2000/svg http://www.w3.org/1999/xhtml",
                "perf function true number number true",
                "perf2 true function 0",
                "marks 1 2 m true",
                "cleared 0 1",
                "impl true loaded",
                "events dcl:interactive:true,load:complete:true complete number true",
            ]
        );
    }

    #[test]
    fn web_apis_url_encoding_blob_headers_abort_crypto_match_media() {
        let mut host = MockHost::with_html("<body></body>");
        let mut engine = new_engine(JsLimits::default());
        engine
            .eval_script(
                r#"
const u = new URL('/a/b?x=1#h', 'https://example.test/base');
console.log('url', u.href, u.protocol, u.host, u.hostname, u.pathname, u.search, u.hash, u.origin);
u.pathname = '/changed';
u.searchParams.append('y', '2');
console.log('url2', u.pathname, u.search, u.searchParams.get('x'), u.searchParams.get('y'), u.searchParams.toString());
const sp = new URLSearchParams('a=1&a=2&b=hello+world');
sp.set('a', '3');
sp.delete('b');
sp.append('c', 'x y');
console.log('sp', sp.get('a'), sp.getAll('a').length, sp.has('b'), sp.toString());
const enc = new TextEncoder();
const bytes = enc.encode('hé😀');
const dec = new TextDecoder();
console.log('enc', bytes.length, dec.decode(bytes), dec.decode(bytes.buffer));
const blob = new Blob(['hi', new Uint8Array([33])], { type: 'TEXT/Plain' });
console.log('blob', blob.size, blob.type);
blob.text().then(function (t) { console.log('blobtext', t); });
blob.arrayBuffer().then(function (b) { console.log('blobbuf', new Uint8Array(b).length, new Uint8Array(b)[2]); });
const h = new Headers({ 'Content-Type': 'text/plain', 'X-Test': '1' });
h.append('x-test', '2');
console.log('headers', h.get('content-type'), h.get('X-TEST'), h.has('missing'));
const controller = new AbortController();
let aborted = false;
controller.signal.addEventListener('abort', function () { aborted = true; });
controller.abort();
console.log('abort', controller.signal.aborted, aborted, controller.signal.reason.name);
console.log('b64', btoa('hello'), atob('aGVsbG8='));
const rnd = new Uint8Array(8);
crypto.getRandomValues(rnd);
let nonzero = false;
for (let i = 0; i < rnd.length; i++) if (rnd[i] !== 0) nonzero = true;
console.log('crypto', nonzero, crypto.randomUUID().length);
console.log('match', matchMedia('(min-width: 800px)').matches, matchMedia('(orientation: landscape)').matches, matchMedia('(prefers-color-scheme: dark)').matches);
console.log('navigator', navigator.language, navigator.onLine, navigator.platform.length > 0);
"#,
                "apis.js",
                &mut host,
            )
            .unwrap();
        assert_eq!(
            host.messages(),
            vec![
                "url https://example.test/a/b?x=1#h https: example.test example.test /a/b ?x=1 #h https://example.test",
                "url2 /changed ?x=1&y=2 1 2 x=1&y=2",
                "sp 3 1 false a=3&c=x+y",
                "enc 7 hé😀 hé😀",
                "blob 3 text/plain",
                "headers text/plain 1, 2 false",
                "abort true true AbortError",
                "b64 aGVsbG8= hello",
                "crypto true 36",
                "match true true false",
                "navigator en-US true true",
                "blobtext hi!",
                "blobbuf 3 33",
            ]
        );
    }

    #[test]
    fn web_apis_fetch_response_message_channel_idle_xhr() {
        let mut host = MockHost::with_html("<body></body>");
        host.responses.insert(
            "https://example.test/data".into(),
            Ok(FetchBridgeResponse {
                status: 200,
                status_text: "OK".into(),
                url: "https://example.test/data".into(),
                content_type: Some("application/json".into()),
                headers: vec![("content-type".into(), "application/json".into())],
                body: br#"{"n":5}"#.to_vec(),
                ok: true,
                response_type: "basic".into(),
                redirected: false,
            }),
        );
        host.responses.insert(
            "https://example.test/text".into(),
            Ok(FetchBridgeResponse {
                status: 200,
                status_text: "OK".into(),
                url: "https://example.test/text".into(),
                content_type: Some("text/plain".into()),
                headers: vec![("content-type".into(), "text/plain".into())],
                body: b"hello xhr".to_vec(),
                ok: true,
                response_type: "basic".into(),
                redirected: false,
            }),
        );
        host.responses.insert(
            "https://example.test/fail".into(),
            Err("blocked by policy".into()),
        );
        let mut engine = new_engine(JsLimits::default());
        engine
            .eval_script(
                r#"
fetch('/data').then(function (r) { console.log('fetch', r.ok, r.status, r.url, r.headers.get('content-type')); return r.json(); }).then(function (j) { console.log('fetchJson', j.n); });
fetch('/fail').then(function () { console.log('fetchBad'); }).catch(function (e) { console.log('fetchErr', e instanceof TypeError, e.message); });
const ch = new MessageChannel();
let got = null;
ch.port2.onmessage = function (e) { got = e.data; };
ch.port1.postMessage('ping');
let idleRan = false;
requestIdleCallback(function (deadline) { idleRan = deadline.timeRemaining() >= 0; });
const sync = new XMLHttpRequest();
let syncEvents = [];
sync.onreadystatechange = function () { syncEvents.push(sync.readyState); };
sync.onload = function () { syncEvents.push('load'); };
sync.open('GET', '/text', false);
sync.send();
console.log('xhrSync', sync.status, sync.responseText, sync.getResponseHeader('Content-Type'), syncEvents.join(','));
const xhr = new XMLHttpRequest();
let asyncEvents = [];
xhr.onreadystatechange = function () { asyncEvents.push(xhr.readyState); };
xhr.onload = function () { asyncEvents.push('load:' + xhr.responseType); };
xhr.open('GET', '/data', true);
xhr.responseType = 'json';
xhr.send();
console.log('xhrAsyncPending', xhr.readyState);
globalThis.__report = function () { console.log('afterTick', got, idleRan, xhr.readyState, xhr.response.n, asyncEvents.join(',')); };
"#,
                "xhr.js",
                &mut host,
            )
            .unwrap();
        engine.run_due_timers(1, &mut host).unwrap();
        engine.run_microtasks(&mut host).unwrap();
        engine
            .eval_script("__report();", "report.js", &mut host)
            .unwrap();
        assert_eq!(
            host.messages(),
            vec![
                "xhrSync 200 hello xhr text/plain 1,2,3,4,load",
                "xhrAsyncPending 1",
                "fetch true 200 https://example.test/data application/json",
                "fetchErr true blocked by policy",
                "fetchJson 5",
                "afterTick ping true 4 5 1,2,3,4,load:json",
            ]
        );
    }

    #[test]
    fn report_error_events_console_and_rejections() {
        let mut host = MockHost::with_html("<body></body>");
        let mut engine = new_engine(JsLimits::default());
        engine
            .eval_script(
                r#"
const checks = [];
let lastEvent = null;
window.addEventListener('error', function (e) { lastEvent = e; });
window.onerror = function (msg, src, line, col, err) {
  checks.push('onerror:' + msg + ':' + (typeof line) + ':' + (err === window.__err));
  return true;
};
const err = new Error('boom');
window.__err = err;
window.reportError(err);
checks.push('err:' + lastEvent.message + ':' + (lastEvent.error === err) + ':' + lastEvent.cancelable + ':' + lastEvent.bubbles);
window.reportError('plain');
checks.push('str:' + lastEvent.message + ':' + lastEvent.error);
window.reportError(null);
checks.push('null:' + lastEvent.message + ':' + lastEvent.error);
window.reportError({ code: 1 });
checks.push('obj:' + lastEvent.message + ':' + lastEvent.cancelable);
console.log('report', checks.join('|'));
let rejection = null;
let handled = null;
window.addEventListener('unhandledrejection', function (e) { rejection = e; });
window.addEventListener('rejectionhandled', function (e) { handled = e; });
globalThis.p = Promise.reject(new Error('rej'));
"#,
                "report.js",
                &mut host,
            )
            .unwrap();
        let error_logs: Vec<&str> = host
            .logs
            .iter()
            .filter(|(level, _)| level == "error")
            .map(|(_, message)| message.as_str())
            .collect();
        assert!(error_logs.len() >= 4, "error logs: {error_logs:?}");
        assert!(error_logs[0].starts_with("Uncaught boom"), "{error_logs:?}");
        assert!(
            error_logs[1].starts_with("Uncaught plain"),
            "{error_logs:?}"
        );
        assert!(error_logs[2].starts_with("Uncaught null"), "{error_logs:?}");
        assert!(
            error_logs[3].starts_with("Uncaught {\"code\":1}"),
            "{error_logs:?}"
        );
        let report_message = host
            .messages()
            .into_iter()
            .find(|message| message.starts_with("report "))
            .expect("report log");
        assert_eq!(
            report_message,
            "report onerror:boom:number:true|err:boom:true:true:false|onerror:plain:number:false|str:plain:plain|onerror:null:number:false|null:null:null|onerror:{\"code\":1}:number:false|obj:{\"code\":1}:true"
        );
        engine.run_microtasks(&mut host).unwrap();
        assert!(
            host.logs.iter().any(|(level, message)| level == "error"
                && message.starts_with("Uncaught (in promise) rej")),
            "rejection log: {:?}",
            host.logs
        );
        engine
            .eval_script(
                "console.log('unhandled', !!rejection, rejection && rejection.reason.message, rejection && rejection.cancelable, rejection && rejection.promise === p); p.catch(function () {});",
                "rej.js",
                &mut host,
            )
            .unwrap();
        engine.run_microtasks(&mut host).unwrap();
        engine
            .eval_script(
                "console.log('handled', !!handled, handled && handled.reason.message, handled && handled.promise === p);",
                "handled.js",
                &mut host,
            )
            .unwrap();
        let messages = host.messages();
        assert!(
            messages.contains(&"unhandled true rej true true"),
            "{messages:?}"
        );
        assert!(messages.contains(&"handled true rej true"), "{messages:?}");
    }

    #[test]
    fn console_error_formatting_includes_name_message_and_stack() {
        let mut host = MockHost::with_html("<body></body>");
        let mut engine = new_engine(JsLimits::default());
        engine
            .eval_script(
                "console.error(new Error('boom')); console.error(new DOMException('bad', 'NotSupportedError'));",
                "err.js",
                &mut host,
            )
            .unwrap();
        assert_eq!(host.logs.len(), 2);
        assert_eq_error(&host.logs[0].1, "Error: boom");
        assert_eq_error(&host.logs[1].1, "NotSupportedError: bad");
    }

    fn assert_eq_error(message: &str, expected_prefix: &str) {
        assert!(
            message.starts_with(expected_prefix),
            "expected {expected_prefix:?} in {message:?}"
        );
        assert!(
            message.contains("\n"),
            "formatted error should include a stack trace: {message:?}"
        );
    }

    #[test]
    fn canvas_2d_pixel_ops_and_gradients() {
        let mut host = MockHost::with_html("<body></body>");
        let mut engine = new_engine(JsLimits::default());
        engine
            .eval_script(
                r#"
const canvas = document.createElement('canvas');
canvas.width = 4;
canvas.height = 4;
const ctx = canvas.getContext('2d');
const is2d = ctx instanceof CanvasRenderingContext2D && ctx.canvas === canvas;
const noWebgl = canvas.getContext('webgl2') === null;
ctx.fillStyle = '#ff0000';
ctx.fillRect(0, 0, 2, 2);
const img = ctx.getImageData(0, 0, 4, 4);
const red = [img.data[0], img.data[1], img.data[2], img.data[3]].join(',');
const transparent = img.data[(0 * 4 + 3) * 4 + 3];
ctx.clearRect(0, 0, 1, 1);
const cleared = ctx.getImageData(0, 0, 1, 1).data[3];
const grad = ctx.createLinearGradient(0, 0, 4, 0);
grad.addColorStop(0, '#000000');
grad.addColorStop(1, '#ffffff');
ctx.fillStyle = grad;
ctx.fillRect(0, 3, 4, 1);
const mid = ctx.getImageData(2, 3, 1, 1).data[0];
const data = ctx.createImageData(1, 1);
data.data[0] = 255; data.data[1] = 255; data.data[2] = 0; data.data[3] = 255;
ctx.putImageData(data, 3, 2);
const yellow = ctx.getImageData(3, 2, 1, 1).data;
const off = document.createElement('canvas');
off.width = 2; off.height = 2;
const octx = off.getContext('2d');
octx.fillStyle = '#123456'; octx.fillRect(0, 0, 2, 2);
ctx.drawImage(off, 2, 0);
const copied = ctx.getImageData(2, 0, 1, 1).data;
ctx.fillStyle = '#00ff00';
ctx.beginPath(); ctx.moveTo(0, 0); ctx.lineTo(4, 0); ctx.lineTo(0, 4); ctx.closePath(); ctx.fill();
const pathPixel = ctx.getImageData(1, 1, 1, 1).data;
const width = ctx.measureText('Hello').width;
const beforeText = ctx.getImageData(0, 0, 4, 4).data;
ctx.fillStyle = '#ffffff'; ctx.fillText('A', 0, 4);
const afterText = ctx.getImageData(0, 0, 4, 4).data;
let changedByText = false;
for (let i = 0; i < beforeText.length; i++) if (beforeText[i] !== afterText[i]) { changedByText = true; break; }
console.log('canvas', is2d, noWebgl, red, transparent, cleared, mid > 80 && mid < 180, yellow[0], yellow[1], yellow[2], yellow[3], copied[0], copied[1], copied[2], copied[3], pathPixel[0], pathPixel[1], pathPixel[3], width > 0, changedByText);
"#,
                "canvas.js",
                &mut host,
            )
            .unwrap();
        assert_eq!(
            host.messages(),
            vec![
                "canvas true true 255,0,0,255 0 0 true 255 255 0 255 18 52 86 255 0 255 255 true true"
            ]
        );
    }

    #[test]
    fn node_iterator_filters_and_traverses_dom() {
        let mut host = MockHost::with_html(
            "<div id='root'><p class='a'>one</p><span class='b'>two</span></div>",
        );
        let mut engine = new_engine(JsLimits::default());
        engine
            .eval_script(
                r#"
const root = document.getElementById('root');
const iter = document.createNodeIterator(root, NodeFilter.SHOW_ELEMENT, {
  acceptNode: function (n) { return n.tagName === 'SPAN' ? NodeFilter.FILTER_ACCEPT : NodeFilter.FILTER_SKIP; }
});
const first = iter.nextNode();
const second = iter.nextNode();
const back = iter.previousNode();
const textIter = document.createNodeIterator(root, NodeFilter.SHOW_TEXT, null);
const t1 = textIter.nextNode();
const t2 = textIter.nextNode();
console.log('iter', first && first.tagName, second === null, back === first, t1 && t1.textContent, t2 && t2.textContent, NodeFilter.FILTER_ACCEPT, NodeFilter.SHOW_TEXT);
"#,
                "iter.js",
                &mut host,
            )
            .unwrap();
        assert_eq!(host.messages(), vec!["iter SPAN true true one two 1 4"]);
    }

    #[test]
    fn web_apis_reflection_prototypes_treewalker_and_missing_globals() {
        let mut host = MockHost::with_html(
            "<body><div id='root'><p id='p1'>one</p><span id='s1'>two</span></div><a id='a1' href='/path/x?q=1#h'>link</a></body>",
        );
        let mut engine = new_engine(JsLimits::default());
        engine
            .eval_script(
                r#"
const out = [];
const div = document.createElement('div');
const script = document.createElement('script');
const link = document.createElement('link');
const img = document.createElement('img');
out.push('refl', typeof div.async, typeof div.as, typeof div.src, typeof script.async, typeof link.as, typeof img.src);
script.async = true; script.src = '/a.js';
link.as = 'script'; link.href = '/a.css';
img.src = '/x.png';
out.push('attrs', script.getAttribute('async'), script.getAttribute('src'), link.getAttribute('as'), img.getAttribute('src'));
const styled = document.createElement('div');
styled.style = 'color: red';
out.push('style', styled.getAttribute('style'));
out.push('own', Element.prototype.hasOwnProperty('setAttribute'), DocumentFragmentCheck(), HTMLTemplateElement.prototype.hasOwnProperty('innerHTML'));
function DocumentFragmentCheck() { return DocumentFragment.prototype.hasOwnProperty('append'); }
const ns = document.createElement('svg');
ns.setAttributeNS('http://www.w3.org/1999/xlink', 'href', '#icon');
out.push('ns', ns.getAttributeNS('http://www.w3.org/1999/xlink', 'href'), ns.hasAttributeNS('http://www.w3.org/1999/xlink', 'href'));
ns.removeAttributeNS('http://www.w3.org/1999/xlink', 'href');
out.push('ns2', ns.hasAttributeNS('http://www.w3.org/1999/xlink', 'href'));
const attrs = document.createElement('div'); attrs.setAttribute('data-x', '1');
out.push('hasAttrs', div.hasAttributes(), attrs.hasAttributes());
const a = document.getElementById('a1');
out.push('anchor', a.pathname, a.search, a.hash, a.hostname, a.protocol, a.origin);
const root = document.getElementById('root');
const walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT, {
  acceptNode: function (n) { return n.id === 's1' ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT; }
});
const n1 = walker.nextNode();
const n2 = walker.nextNode();
const n3 = walker.nextNode();
out.push('walker', n1 && n1.id, n2 && n2.id, n3 === null, walker.currentNode === root, walker.root === root);
walker.currentNode = document.getElementById('s1');
out.push('walkerCurrent', walker.currentNode.id);
try { walker.currentNode = document.createElement('div'); out.push('walkerBad', 'no'); } catch (e) { out.push('walkerBad', e.name); }
const filtered = document.createTreeWalker(root, NodeFilter.SHOW_TEXT, null);
const t1 = filtered.nextNode();
const t2 = filtered.nextNode();
out.push('walkerText', t1 && t1.textContent, t2 && t2.textContent);
out.push('globals', typeof Window, window instanceof Window, typeof DocumentType, typeof FocusEvent, typeof WheelEvent, typeof AnimationEvent, typeof Audio, typeof Option, typeof Intl, typeof Intl.NumberFormat, typeof Intl.DateTimeFormat);
out.push('events', new FocusEvent('focus', { bubbles: false }).type, WheelEvent.DOM_DELTA_LINE, new WheelEvent('wheel', { deltaY: 3 }).deltaY, new AnimationEvent('animationend', { animationName: 'a' }).animationName);
out.push('intl', new Intl.NumberFormat('en-u-nu-latn').format(1234), Intl.NumberFormat.supportedLocalesOf(['en-US']).length, new Intl.DateTimeFormat().resolvedOptions().timeZone);
const opt = new Option('Label', 'v');
const audio = new Audio('/x.mp3');
const video = document.createElement('video');
out.push('constructors', opt.tagName, opt.getAttribute('value'), audio.tagName, audio.getAttribute('src'), typeof video.canPlayType, video.canPlayType('video/mp4'), typeof video.play, typeof video.load);
out.push('doc', document.scrollingElement === document.documentElement, typeof document.elementFromPoint, document.execCommand('bold'), document.queryCommandSupported('copy'));
console.log(out.join('|'));
"#,
                "apis.js",
                &mut host,
            )
            .unwrap();
        let expected = "refl|undefined|undefined|undefined|boolean|string|string|attrs||/a.js|script|/x.png|style|color: red|own|true|true|true|ns|#icon|true|ns2|false|hasAttrs|false|true|anchor|/path/x|?q=1|#h|example.test|https:|https://example.test|walker|p1||true|false|true|walkerCurrent|s1|walkerBad|InvalidStateError|walkerText|one|two|globals|function|true|function|function|function|function|function|function|object|function|function|events|focus|1|3|a|intl|1,234|1|UTC|constructors|OPTION|v|AUDIO|/x.mp3|function||function|function|doc|true|function|false|false";
        assert_eq!(host.messages(), vec![expected]);
    }

    #[test]
    fn treewalker_traversal_semantics() {
        let mut host = MockHost::with_html(
            "<body><div id='root'><p id='a'><span id='a1'>A1</span><b id='a2'>A2</b></p><div id='b'><i id='b1'>B1</i></div><p id='c'>C</p></div></body>",
        );
        let mut engine = new_engine(JsLimits::default());
        engine
            .eval_script(
                r#"
const root = document.getElementById('root');
function mk1() {
  return document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT, { acceptNode(n) {
    if (n.id === 'a') return NodeFilter.FILTER_SKIP;
    if (n.id === 'b') return NodeFilter.FILTER_REJECT;
    if (n.id === 'a1') return NodeFilter.FILTER_REJECT;
    return NodeFilter.FILTER_ACCEPT;
  }});
}
function mk2() {
  return document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT, { acceptNode(n) {
    return n.id === 'b' ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT;
  }});
}
const w1 = mk1();
const next = [];
let n;
while ((n = w1.nextNode())) next.push(n.id);
const w2 = mk1();
w2.currentNode = document.getElementById('c');
const prev = [];
while ((n = w2.previousNode())) prev.push(n.id);
const w3 = mk1();
w3.currentNode = document.getElementById('a2');
const nsNode = w3.nextSibling();
const nsSkip = nsNode && nsNode.id;
const w4 = mk1();
const fcNode = w4.firstChild();
const fc = fcNode && fcNode.id;
const w5 = mk1();
w5.currentNode = document.getElementById('root');
const lcNode = w5.lastChild();
const lc = lcNode && lcNode.id;
const w6 = mk2();
w6.currentNode = document.getElementById('a2');
const nsAcceptedParent = w6.nextSibling();
const w7 = mk2();
w7.currentNode = document.getElementById('b1');
const psNode = w7.previousSibling();
const psRejectedParent = psNode && psNode.id;
const w8 = mk2();
w8.currentNode = document.getElementById('a2');
const parentNode = w8.parentNode();
const parent = parentNode && parentNode.id;
const w9 = mk2();
w9.currentNode = document.getElementById('a');
const rootParentNode = w9.parentNode();
const rootParent = rootParentNode && rootParentNode.id;
const w10 = mk2();
w10.currentNode = document.getElementById('a');
const rootPrevNode = w10.previousNode();
const rootPrev = rootPrevNode && rootPrevNode.id;
console.log('tw', next.join(','), prev.join(','), nsSkip, nsAcceptedParent === null, fc, lc,
  psRejectedParent, parent, rootParent, rootPrev);
"#,
                "treewalker.js",
                &mut host,
            )
            .unwrap();
        assert_eq!(
            host.messages(),
            vec!["tw a2,c a2,root c true a2 c a a root root"]
        );
    }

    #[test]
    fn document_doctype_point_stub_and_callable_intl() {
        let mut host = MockHost::with_html("<!doctype html><body><div id='box'>box</div></body>");
        let mut engine = new_engine(JsLimits::default());
        engine
            .eval_script(
                r#"
const dt = document.doctype;
console.log('doc',
  dt && dt.nodeType,
  dt && dt.name,
  dt instanceof DocumentType,
  document.elementFromPoint(1, 2),
  document.elementsFromPoint(1, 2).length,
  document.scrollingElement === document.documentElement);
console.log('child', document.body.hasChildNodes(), document.createElement('div').hasChildNodes());
const eqA = document.createElement('div'); eqA.setAttribute('class', 'x'); eqA.appendChild(document.createElement('span'));
const eqB = document.createElement('div'); eqB.setAttribute('class', 'x'); eqB.appendChild(document.createElement('span'));
const eqC = document.createElement('div'); eqC.setAttribute('class', 'y'); eqC.appendChild(document.createElement('span'));
console.log('eq', eqA.isSameNode(eqA), eqA.isSameNode(eqB), eqA.isEqualNode(eqB), eqA.isEqualNode(eqC));
console.log('intl',
  Intl.NumberFormat('en-US', { minimumIntegerDigits: 2 }).format(5),
  Intl.DateTimeFormat('en-US').format(0));
"#,
                "doc.js",
                &mut host,
            )
            .unwrap();
        assert_eq!(
            host.messages(),
            vec![
                "doc 10 html true null 0 true",
                "child true false",
                "eq true false true false",
                "intl 05 1970-01-01T00:00:00.000Z"
            ]
        );
    }

    #[test]
    fn template_content_fragments_and_serialization() {
        let mut host = MockHost::with_html(
            "<body><div id='host'><template id='t'><p class='x'>hi</p><template id='inner'><b>in</b></template></template></div></body>",
        );
        let mut engine = new_engine(JsLimits::default());
        engine
            .eval_script(
                r#"
const t = document.getElementById('t');
const c = t.content;
const inner = c.querySelector('template');
const p = c.querySelector('p.x');
const clone = t.cloneNode(true);
const frag = document.createDocumentFragment();
const a = document.createElement('a'); a.textContent = 'A';
frag.appendChild(a);
const b = document.createElement('b');
frag.appendChild(b);
const host = document.getElementById('host');
host.appendChild(frag);
const before = [
  t.children.length, c.nodeType, c.nodeName, c.parentNode === null,
  p.textContent, c.querySelector('p.x') === p,
  inner.content.querySelector('b').textContent,
  clone.content.querySelector('p.x') !== null,
  frag.nodeType, frag.childNodes.length, a.parentNode === host,
  host.lastChild === b, host.querySelectorAll('a, b').length,
  host.innerHTML.indexOf('<template id="t">') >= 0,
  document.documentElement.outerHTML.indexOf('<template id="t">') >= 0,
  c.ownerDocument === document,
];
t.innerHTML = '<span class="n">new</span><i>i</i>';
console.log('template',
  before.join(','),
  t.innerHTML.indexOf('<span class="n">') >= 0,
  c.querySelector('span.n') !== null,
  t.children.length);
"#,
                "template.js",
                &mut host,
            )
            .unwrap();
        assert_eq!(
            host.messages(),
            vec![
                "template 0,11,#document-fragment,true,hi,true,in,true,11,0,true,true,2,true,true,true true true 0"
            ]
        );
    }

    #[test]
    fn custom_elements_lifecycle_attributes_and_registry() {
        let mut host = MockHost::with_html(
            "<body><x-widget id='w' data-x='1'></x-widget><div id='out'></div></body>",
        );
        let mut engine = new_engine(JsLimits::default());
        engine
            .eval_script(
                r#"
window.log = [];
class XWidget extends HTMLElement {
  static get observedAttributes() { return ['data-x']; }
  constructor() { super(); window.log.push('ctor:' + this.getAttribute('data-x')); }
  connectedCallback() { window.log.push('connected:' + this.getAttribute('data-x')); }
  disconnectedCallback() { window.log.push('disconnected:' + this.getAttribute('data-x')); }
  attributeChangedCallback(name, oldValue, newValue) {
    window.log.push('attr:' + name + ':' + oldValue + ':' + newValue);
  }
}
customElements.define('x-widget', XWidget);
const w = document.getElementById('w');
const flags = [];
flags.push('instance:' + (w instanceof XWidget) + ':' + (customElements.get('x-widget') === XWidget));
w.setAttribute('data-x', '2');
w.setAttribute('data-y', 'ignored');
w.removeAttribute('data-x');
w.remove();
w.setAttribute('data-x', '3');
document.body.appendChild(w);
const out = document.getElementById('out');
out.innerHTML = '<x-widget data-x="9"></x-widget>';
out.innerHTML = '';
const el = document.createElement('x-widget');
flags.push('created:' + (el instanceof XWidget) + ':' + el.isConnected);
document.body.appendChild(el);
el.remove();
let dup = 'no';
try { customElements.define('x-widget', class extends HTMLElement {}); } catch (e) { dup = e.name; }
let bad = 'no';
try { customElements.define('BadName', class extends HTMLElement {}); } catch (e) { bad = e.name; }
let ext = 'no';
try { customElements.define('x-ext', class extends HTMLElement {}, { extends: 'button' }); } catch (e) { ext = e.name; }
const p = new XWidget();
flags.push('new:' + (p instanceof XWidget) + ':' + p.localName);
console.log('log', window.log.join('|'));
console.log('flags', flags.join(','), dup, bad, ext);
customElements.whenDefined('x-widget').then(function (c) { console.log('when', c === XWidget); });
"#,
                "ce.js",
                &mut host,
            )
            .unwrap();
        assert_eq!(
            host.messages(),
            vec![
                "log ctor:1|attr:data-x:null:1|connected:1|attr:data-x:1:2|attr:data-x:2:null|disconnected:null|attr:data-x:null:3|connected:3|ctor:9|attr:data-x:null:9|connected:9|disconnected:9|ctor:null|connected:null|disconnected:null|ctor:null",
                "flags instance:true:true,created:true:false,new:true:x-widget NotSupportedError SyntaxError NotSupportedError",
                "when true",
            ]
        );
    }

    #[test]
    fn dom_parser_html_xml_implementation_and_adoption() {
        let mut host =
            MockHost::with_html("<body><div id='a'>main</div><div id='mounted'></div></body>");
        let mut engine = new_engine(JsLimits::default());
        engine
            .eval_script(
                r#"
const parser = new DOMParser();
const doc = parser.parseFromString(
  '<!DOCTYPE html><html><head><title>T</title></head><body><div id="a" class="x"><script>window.__bad = 1;<\/script></div></body></html>',
  'text/html');
const flags = [];
flags.push(doc !== document, doc.nodeType, doc.defaultView === null, doc.readyState);
flags.push(doc.documentElement.tagName, doc.head.tagName, doc.body.tagName, doc.title);
flags.push(doc.getElementById('a') === doc.querySelector('div.x'), doc.getElementById('a').textContent);
flags.push(document.getElementById('a').textContent, doc.URL, doc.documentURI, doc.contentType);
flags.push(typeof window.__bad, doc.scripts.length, doc.createElement('p').ownerDocument === doc, doc.createTextNode('x').ownerDocument === doc);
const imported = document.importNode(doc.body, true);
flags.push(imported.ownerDocument === document, imported.querySelector('div.x') !== null);
const adopted = document.adoptNode(doc.getElementById('a'));
flags.push(adopted.ownerDocument === document, doc.getElementById('a') === null);
const xml = parser.parseFromString('<root><item id="a">hi &amp; bye</item></root>', 'application/xml');
flags.push(xml.documentElement.localName, xml.querySelector('item').textContent, xml.getElementById('a').getAttribute('id'));
const svg = parser.parseFromString('<svg xmlns="http://www.w3.org/2000/svg"><rect/></svg>', 'image/svg+xml');
flags.push(svg.documentElement.namespaceURI, svg.documentElement.localName);
const bad = parser.parseFromString('<root><a></root>', 'text/xml');
flags.push(bad.querySelector('parsererror') !== null);
const created = document.implementation.createHTMLDocument('Title');
flags.push(created.title, created.head.tagName, created.body.tagName, created.documentElement.tagName);
console.log('domparser', flags.join(','));
"#,
                "parser.js",
                &mut host,
            )
            .unwrap();
        assert_eq!(
            host.messages(),
            vec![
                "domparser true,9,true,complete,HTML,HEAD,BODY,T,true,window.__bad = 1;,main,about:blank,about:blank,text/html,undefined,1,true,true,true,true,true,true,root,hi & bye,a,http://www.w3.org/2000/svg,svg,true,Title,HEAD,BODY,HTML"
            ]
        );
    }

    #[test]
    fn dom_essentials_selectors_outerhtml_positions_css_and_observer() {
        let mut host = MockHost::with_html(
            "<body><div id='root' class='a b' data-x='hello world'><p id='p1' class='one' data-k='foo'>1</p><p id='p2' class='two'>2</p><span id='s1'>3</span></div></body>",
        );
        let mut engine = new_engine(JsLimits::default());
        engine
            .eval_script(
                r#"
const root = document.getElementById('root');
const p1 = document.getElementById('p1');
const p2 = document.getElementById('p2');
const s1 = document.getElementById('s1');
const flags = [];
flags.push(document.querySelectorAll('p.one').length);
flags.push(document.querySelector('[data-x="hello world"]') === root);
flags.push(document.querySelector('div.a') === root);
flags.push(p1.matches('p.one'), p1.matches('p.two'), p1.closest('div.a') === root);
flags.push(p1.compareDocumentPosition(p2) & Node.DOCUMENT_POSITION_FOLLOWING);
flags.push(p2.compareDocumentPosition(p1) & Node.DOCUMENT_POSITION_PRECEDING);
flags.push((root.compareDocumentPosition(p1) & Node.DOCUMENT_POSITION_CONTAINED_BY) !== 0);
flags.push(root.contains(p1), p1.contains(root), p1.getRootNode() === document, p1.isConnected);
const detached = document.createElement('div');
flags.push(detached.isConnected, detached.getRootNode() === detached);
flags.push(p1.outerHTML);
p1.outerHTML = '<em id="e1">new</em>';
flags.push(document.getElementById('p1') === null, document.getElementById('e1').textContent, root.children.length);
const e1 = document.getElementById('e1');
e1.after('tail');
e1.before('head');
e1.replaceWith('<strong id="st">S</strong>');
flags.push(root.children.length, root.firstElementChild.tagName, root.lastElementChild.tagName);
flags.push(CSS.escape('a.b#c'), CSS.supports('display', 'flex'), CSS.supports('', ''), CSS.supports({ display: 'grid', color: 'red' }));
const records = [];
const obs = new MutationObserver(function (list) {
  for (let i = 0; i < list.length; i++) records.push(list[i].attributeName + ':' + list[i].oldValue);
});
obs.observe(root, { attributes: true, attributeOldValue: true });
root.style.setProperty('color', 'red');
root.dataset.foo = 'bar';
root.classList.add('c');
root.id = 'renamed';
Promise.resolve().then(function () {
  console.log('essentials', flags.join(','));
  console.log('observed', records.join(','));
});
"#,
                "essentials.js",
                &mut host,
            )
            .unwrap();
        assert_eq!(
            host.messages(),
            vec![
                "essentials 1,true,true,true,false,true,4,2,true,true,false,true,true,false,true,<p id=\"p1\" class=\"one\" data-k=\"foo\">1</p>,true,new,3,2,P,SPAN,a\\.b\\#c,true,false,true",
                "observed style:null,data-foo:null,class:a b,id:root",
            ]
        );
    }

    #[test]
    fn readable_stream_textdecoder_and_response_body_streams() {
        let mut host = MockHost::with_html("<body></body>");
        host.responses.insert(
            "https://example.test/data".into(),
            Ok(FetchBridgeResponse {
                status: 200,
                status_text: "OK".into(),
                url: "https://example.test/data".into(),
                content_type: Some("text/plain".into()),
                headers: vec![("content-type".into(), "text/plain".into())],
                body: b"hello-fetch".to_vec(),
                ok: true,
                response_type: "basic".into(),
                redirected: false,
            }),
        );
        let mut engine = new_engine(JsLimits::default());
        engine
            .eval_script(
                r#"
const dec = new TextDecoder();
const d1 = dec.decode(new Uint8Array([0x68, 0xC3]), { stream: true });
const d2 = dec.decode(new Uint8Array([0xA9]), { stream: true });
const d3 = dec.decode();
console.log('utf8', JSON.stringify(d1), JSON.stringify(d2), JSON.stringify(d3));

const s = new ReadableStream({
  start(c) { c.enqueue('a'); c.enqueue('b'); c.close(); },
});
const r = s.getReader();
r.read()
  .then(function (a) { console.log('read1', a.value, a.done); return r.read(); })
  .then(function (b) { console.log('read2', b.value, b.done); return r.read(); })
  .then(function (c) {
    console.log('read3', c.value, c.done);
    r.releaseLock();
    console.log('unlocked', s.locked);
    let cancelled = null;
    const live = new ReadableStream({ cancel(reason) { cancelled = reason; } });
    return live.getReader().cancel('why').then(function () { console.log('cancel', cancelled); });
  });

const t = new ReadableStream({
  start(c) { c.enqueue('x'); c.enqueue('y'); c.close(); },
});
const branches = t.tee();
const ra = branches[0].getReader();
const rb = branches[1].getReader();
Promise.all([
  ra.read().then(function (v) { return v.value; }),
  rb.read().then(function (v) { return v.value; }),
]).then(function (first) {
  return Promise.all([
    ra.read().then(function (v) { return v.value; }),
    rb.read().then(function (v) { return v.value; }),
  ]).then(function (second) {
    return Promise.all([ra.read(), rb.read()]).then(function (ends) {
      console.log('tee', first.join(''), second.join(''), ends[0].done, ends[1].done);
    });
  });
});

fetch('/data').then(function (resp) {
  const stream = resp.body;
  const reader = stream.getReader();
  const usedBefore = resp.bodyUsed;
  return reader.read().then(function (first) {
    const usedAfter = resp.bodyUsed;
    const text = new TextDecoder().decode(first.value);
    return reader.read().then(function (rest) {
      console.log('respbody', stream instanceof ReadableStream, usedBefore, usedAfter, first.done, rest.done, text);
      return resp.text().then(function () { console.log('consumedBad'); }, function (e) {
        console.log('consumed', e instanceof TypeError);
      });
    });
  });
});
"#,
                "streams.js",
                &mut host,
            )
            .unwrap();
        engine.run_microtasks(&mut host).unwrap();
        let messages = host.messages();
        for expected in [
            "utf8 \"h\" \"é\" \"\"",
            "read1 a false",
            "read2 b false",
            "read3 undefined true",
        ] {
            assert!(messages.contains(&expected), "{messages:?}");
        }
        assert!(messages.contains(&"unlocked false"), "{messages:?}");
        assert!(messages.contains(&"cancel why"), "{messages:?}");
        assert!(messages.contains(&"tee xx yy true true"), "{messages:?}");
        assert!(
            messages.contains(&"respbody true false true false true hello-fetch"),
            "{messages:?}"
        );
        assert!(messages.contains(&"consumed true"), "{messages:?}");
    }

    #[test]
    fn focus_events_adopted_callbacks_and_template_observer() {
        let mut host = MockHost::with_html(
            "<body><input id='i'><template id='t'><p>old</p></template><div id='out'></div></body>",
        );
        let mut engine = new_engine(JsLimits::default());
        engine
            .eval_script(
                r#"
const i = document.getElementById('i');
const events = [];
i.addEventListener('focus', function () { events.push('focus'); });
i.addEventListener('focusin', function () { events.push('focusin'); });
i.addEventListener('blur', function () { events.push('blur'); });
i.addEventListener('focusout', function () { events.push('focusout'); });
i.focus();
const focused = document.activeElement === i;
i.blur();
const blurred = document.activeElement === document.body;

const tpl = document.getElementById('t');
const observed = [];
const obs = new MutationObserver(function (list) {
  for (let k = 0; k < list.length; k++) observed.push(list[k].type + ':' + list[k].target.nodeName);
});
obs.observe(tpl.content, { childList: true });
tpl.innerHTML = '<span>new</span>';

window.__adopted = [];
class XMove extends HTMLElement {
  adoptedCallback(oldDoc, newDoc) { window.__adopted.push((oldDoc === document) + ':' + (newDoc !== document)); }
}
customElements.define('x-move', XMove);
const moved = document.createElement('x-move');
const other = document.implementation.createHTMLDocument('other');
other.adoptNode(moved);
const adoptedOnce = moved.ownerDocument === other;
document.adoptNode(moved);
const adoptedTwice = moved.ownerDocument === document;
console.log('focus', events.join('|'), focused, blurred);
console.log('adopt', adoptedOnce, adoptedTwice, window.__adopted.join('|'));
Promise.resolve().then(function () { console.log('tplobs', observed.join(',')); });
"#,
                "focus.js",
                &mut host,
            )
            .unwrap();
        assert_eq!(
            host.messages(),
            vec![
                "focus focus|focusin|blur|focusout true true",
                "adopt true true true:true|false:false",
                "tplobs childList:#document-fragment",
            ]
        );
    }
}
