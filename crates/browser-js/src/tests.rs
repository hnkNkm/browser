use crate::*;
use browser_common::{KeyEvent, Modifiers, MouseButton, NodeId};
use browser_dom::{DomTree, FormControlState, NodeData};
use std::collections::HashMap;

// ---------------------------------------------------------------------------
// Mock host over a real arena DOM
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Compound {
    tag: Option<String>,
    id: Option<String>,
    classes: Vec<String>,
}

fn parse_compound(selector: &str) -> Option<Compound> {
    let sel = selector.trim();
    if sel.is_empty()
        || sel
            .chars()
            .any(|c| c.is_whitespace() || ">+~,[]:".contains(c))
    {
        return None;
    }
    let mut chars = sel.chars().peekable();
    let mut compound = Compound {
        tag: None,
        id: None,
        classes: Vec::new(),
    };
    let mut tag = String::new();
    while let Some(&c) = chars.peek() {
        if c == '#' || c == '.' {
            break;
        }
        tag.push(c.to_ascii_lowercase());
        chars.next();
    }
    if !tag.is_empty() && tag != "*" {
        compound.tag = Some(tag);
    }
    while let Some(c) = chars.next() {
        match c {
            '#' => {
                let mut id = String::new();
                while let Some(&n) = chars.peek() {
                    if n == '#' || n == '.' {
                        break;
                    }
                    id.push(n);
                    chars.next();
                }
                if id.is_empty() {
                    return None;
                }
                compound.id = Some(id);
            }
            '.' => {
                let mut class = String::new();
                while let Some(&n) = chars.peek() {
                    if n == '#' || n == '.' {
                        break;
                    }
                    class.push(n);
                    chars.next();
                }
                if class.is_empty() {
                    return None;
                }
                compound.classes.push(class);
            }
            _ => return None,
        }
    }
    Some(compound)
}

fn escape_text(out: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }
}

fn escape_attr(out: &mut String, value: &str) {
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            other => out.push(other),
        }
    }
}

fn is_void(tag: &str) -> bool {
    matches!(
        tag,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

fn serialize_node(dom: &DomTree, id: NodeId, out: &mut String) {
    let Some(node) = dom.node(id) else {
        return;
    };
    match &node.data {
        NodeData::Document { .. } => {
            for child in dom.child_ids(id) {
                serialize_node(dom, child, out);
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
        NodeData::Text(text) => escape_text(out, text),
        NodeData::Element(el) => {
            let tag = dom.resolve(el.tag);
            out.push('<');
            out.push_str(tag);
            for attr in &el.attrs {
                out.push(' ');
                out.push_str(dom.resolve(attr.name));
                out.push_str("=\"");
                escape_attr(out, &attr.value);
                out.push('"');
            }
            out.push('>');
            if !is_void(tag) {
                for child in dom.child_ids(id) {
                    serialize_node(dom, child, out);
                }
                out.push_str("</");
                out.push_str(tag);
                out.push('>');
            }
        }
    }
}

fn serialize_children(dom: &DomTree, node: NodeId) -> String {
    let mut out = String::new();
    for child in dom.child_ids(node) {
        serialize_node(dom, child, &mut out);
    }
    out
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

    fn matches(&self, node: NodeId, compound: &Compound) -> bool {
        if let Some(tag) = &compound.tag {
            match self.dom.tag_name(node) {
                Some(actual) if actual.eq_ignore_ascii_case(tag) => {}
                _ => return false,
            }
        }
        if let Some(id) = &compound.id {
            if self.dom.get_attribute(node, "id") != Some(id.as_str()) {
                return false;
            }
        }
        if !compound.classes.is_empty() {
            let class_attr = self.dom.get_attribute(node, "class").unwrap_or("");
            let tokens: Vec<&str> = class_attr.split_whitespace().collect();
            for wanted in &compound.classes {
                if !tokens.iter().any(|token| token == wanted) {
                    return false;
                }
            }
        }
        true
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
        let Some(compound) = parse_compound(selector) else {
            return Vec::new();
        };
        self.elements()
            .into_iter()
            .filter(|id| self.matches(*id, &compound))
            .collect()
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

    fn create_text_node(&mut self, text: &str) -> NodeId {
        self.dom.create_text(text)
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
        if let Some(reference) = reference {
            if self.dom.node(reference).is_none() {
                return false;
            }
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
        if self.dom.is_element(node) {
            for child in self.dom.child_ids(node) {
                self.dom.remove_child(node, child);
            }
            if !text.is_empty() {
                let text_node = self.dom.create_text(text);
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
        self.dom.node(node)?;
        Some(serialize_children(&self.dom, node))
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
            url: self.resolve_url(&req.url),
            content_type: Some("text/plain".to_string()),
            body: format!("echo:{}:{}", req.method, req.url).into_bytes(),
            ok: true,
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
    assert_eq!(limits.max_heap_bytes, 32 * 1024 * 1024);
    assert_eq!(limits.max_execution_ms, 100);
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
        engine.dispatch_event(NodeId(1), &DomEvent::new("click"), &mut host),
        Ok(false)
    );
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
        url: "/api".into(),
        content_type: Some("text/plain".into()),
        body: b"ok".to_vec(),
        ok: true,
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
    fn fetch_promises_text_json_and_rejection() {
        let mut host = MockHost::with_html("<body></body>");
        host.responses.insert(
            "/hello".into(),
            Ok(FetchBridgeResponse {
                status: 200,
                url: "https://example.test/hello".into(),
                content_type: Some("text/plain".into()),
                body: b"hello body".to_vec(),
                ok: true,
            }),
        );
        host.responses.insert(
            "/json".into(),
            Ok(FetchBridgeResponse {
                status: 201,
                url: "https://example.test/json".into(),
                content_type: Some("application/json".into()),
                body: br#"{"name":"browser","n":3}"#.to_vec(),
                ok: true,
            }),
        );
        host.responses
            .insert("/fail".into(), Err("blocked by policy".into()));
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
            .find(|req| req.url == "/hello")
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
console.log('ua', navigator.userAgent.indexOf('Browser') >= 0 ? 'has' : 'no');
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
}
