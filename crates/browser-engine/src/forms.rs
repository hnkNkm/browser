//! Form control state initialisation, draft capture/restore, focus order and
//! URL-encoded / multipart form submission encoding.

use std::sync::atomic::{AtomicU64, Ordering};

use browser_common::{FormDraftEntry, NodeId, Url};
use browser_dom::{DomTree, FormControlState, SelectOption};

static MULTIPART_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Initial state for a form control element, or `None` when the element needs
/// no interaction state (hidden inputs, buttons, non-controls).
pub(crate) fn initial_state_for(
    dom: &DomTree,
    node: NodeId,
    tag: &str,
) -> Option<FormControlState> {
    match tag {
        "input" => {
            let input_type = dom
                .get_attribute(node, "type")
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "text".to_string());
            match input_type.as_str() {
                "submit" | "button" | "reset" | "hidden" | "image" | "file" => None,
                "checkbox" => Some(FormControlState::Checkbox {
                    checked: dom.has_attribute(node, "checked"),
                }),
                "radio" => Some(FormControlState::Radio {
                    checked: dom.has_attribute(node, "checked"),
                    name: dom.get_attribute(node, "name").unwrap_or("").to_string(),
                }),
                _ => {
                    let value = dom.get_attribute(node, "value").unwrap_or("").to_string();
                    let cursor = value.chars().count();
                    let placeholder = dom
                        .get_attribute(node, "placeholder")
                        .unwrap_or("")
                        .to_string();
                    Some(FormControlState::Text {
                        value,
                        cursor,
                        selection: None,
                        placeholder,
                        input_type,
                    })
                }
            }
        }
        "textarea" => {
            let raw = dom.text_content(node);
            let value = raw.strip_prefix('\n').unwrap_or(&raw).to_string();
            let cursor = value.chars().count();
            Some(FormControlState::TextArea {
                value,
                cursor,
                selection: None,
                scroll_y: 0.0,
            })
        }
        "select" => {
            let mut options = Vec::new();
            let mut selected_index = 0usize;
            let mut found_selected = false;
            for desc in dom.descendants(node) {
                if dom
                    .tag_name(desc)
                    .is_some_and(|t| t.eq_ignore_ascii_case("option"))
                {
                    let label = dom.text_content(desc).trim().to_string();
                    let value = dom
                        .get_attribute(desc, "value")
                        .map(str::to_string)
                        .unwrap_or_else(|| label.clone());
                    let selected = dom.has_attribute(desc, "selected");
                    if selected && !found_selected {
                        selected_index = options.len();
                        found_selected = true;
                    }
                    options.push(SelectOption {
                        value,
                        label,
                        selected,
                    });
                }
            }
            Some(FormControlState::Select {
                selected_index,
                is_open: false,
                options,
            })
        }
        _ => None,
    }
}

/// Initialise `ElementData::form_state` for every input/textarea/select that
/// does not have state yet. Existing state is preserved.
pub(crate) fn ensure_form_states(dom: &mut DomTree) {
    let nodes = dom.descendants(NodeId::ROOT);
    for node in nodes {
        if !dom.is_element(node) || dom.form_state(node).is_some() {
            continue;
        }
        let Some(tag) = dom.tag_name(node).map(|t| t.to_ascii_lowercase()) else {
            continue;
        };
        if let Some(state) = initial_state_for(dom, node, &tag) {
            dom.set_form_state(node, state);
        }
    }
}

/// All form control elements (`input`, `textarea`, `select`) in document
/// order.
pub(crate) fn form_controls_in_order(dom: &DomTree) -> Vec<NodeId> {
    dom.descendants(NodeId::ROOT)
        .into_iter()
        .filter(|node| {
            dom.tag_name(*node).is_some_and(|tag| {
                tag.eq_ignore_ascii_case("input")
                    || tag.eq_ignore_ascii_case("textarea")
                    || tag.eq_ignore_ascii_case("select")
            })
        })
        .collect()
}

fn is_password_input(dom: &DomTree, node: NodeId) -> bool {
    dom.form_state(node).is_some_and(|state| {
        matches!(
            state,
            FormControlState::Text {
                input_type,
                ..
            } if input_type == "password"
        )
    }) || dom
        .get_attribute(node, "type")
        .is_some_and(|t| t.trim().eq_ignore_ascii_case("password"))
}

fn draft_value(state: &FormControlState) -> Option<String> {
    match state {
        FormControlState::Text { value, .. } | FormControlState::TextArea { value, .. } => {
            Some(value.clone())
        }
        FormControlState::Checkbox { checked } | FormControlState::Radio { checked, .. } => {
            Some(if *checked { "true" } else { "false" }.to_string())
        }
        FormControlState::Select {
            selected_index,
            options,
            ..
        } => Some(
            options
                .get(*selected_index)
                .map(|option| option.value.clone())
                .unwrap_or_else(|| selected_index.to_string()),
        ),
    }
}

/// Capture non-password form drafts in document order. `element_path` is the
/// control's 0-based document-order index among all form controls.
pub(crate) fn collect_form_drafts(dom: &DomTree) -> Vec<FormDraftEntry> {
    let mut out = Vec::new();
    for (index, node) in form_controls_in_order(dom).into_iter().enumerate() {
        if is_password_input(dom, node) {
            continue;
        }
        let Some(state) = dom.form_state(node) else {
            continue;
        };
        let Some(value) = draft_value(state) else {
            continue;
        };
        let name = dom
            .get_attribute(node, "name")
            .filter(|name| !name.is_empty())
            .map(str::to_string);
        out.push(FormDraftEntry::new(index.to_string(), name, value));
    }
    out
}

/// Re-apply captured non-password form drafts after a restore.
pub(crate) fn apply_form_drafts(dom: &mut DomTree, drafts: &[FormDraftEntry]) {
    if drafts.is_empty() {
        return;
    }
    ensure_form_states(dom);
    let mut by_path: rustc_hash::FxHashMap<&str, &FormDraftEntry> =
        rustc_hash::FxHashMap::default();
    let mut by_name: rustc_hash::FxHashMap<&str, &FormDraftEntry> =
        rustc_hash::FxHashMap::default();
    for draft in drafts {
        by_path.insert(draft.element_path.as_str(), draft);
        if let Some(name) = draft.name.as_deref() {
            by_name.entry(name).or_insert(draft);
        }
    }
    for (index, node) in form_controls_in_order(dom).into_iter().enumerate() {
        if is_password_input(dom, node) {
            continue;
        }
        let key = index.to_string();
        let draft = by_path.get(key.as_str()).copied().or_else(|| {
            dom.get_attribute(node, "name")
                .and_then(|name| by_name.get(name).copied())
        });
        let Some(draft) = draft else {
            continue;
        };
        let Some(state) = dom.form_state(node).cloned() else {
            continue;
        };
        let updated = match state {
            FormControlState::Text {
                placeholder,
                input_type,
                ..
            } => {
                let cursor = draft.value.chars().count();
                FormControlState::Text {
                    value: draft.value.clone(),
                    cursor,
                    selection: None,
                    placeholder,
                    input_type,
                }
            }
            FormControlState::TextArea { scroll_y, .. } => {
                let cursor = draft.value.chars().count();
                FormControlState::TextArea {
                    value: draft.value.clone(),
                    cursor,
                    selection: None,
                    scroll_y,
                }
            }
            FormControlState::Checkbox { .. } => FormControlState::Checkbox {
                checked: draft.value == "true",
            },
            FormControlState::Radio { name, .. } => FormControlState::Radio {
                checked: draft.value == "true",
                name,
            },
            FormControlState::Select { options, .. } => {
                let mut selected_index = options
                    .iter()
                    .position(|option| option.value == draft.value)
                    .or_else(|| draft.value.parse::<usize>().ok())
                    .unwrap_or(0);
                if selected_index >= options.len() {
                    selected_index = 0;
                }
                let options = options
                    .into_iter()
                    .enumerate()
                    .map(|(i, mut option)| {
                        option.selected = i == selected_index;
                        option
                    })
                    .collect();
                FormControlState::Select {
                    selected_index,
                    is_open: false,
                    options,
                }
            }
        };
        dom.set_form_state(node, updated);
    }
}

/// Reset every control inside `form` to its initial HTML state.
pub(crate) fn reset_form(dom: &mut DomTree, form: NodeId) {
    let mut controls = Vec::new();
    for desc in dom.descendants(form) {
        if let Some(tag) = dom.tag_name(desc).map(|t| t.to_ascii_lowercase()) {
            if matches!(tag.as_str(), "input" | "textarea" | "select") {
                controls.push((desc, tag));
            }
        }
    }
    for (node, tag) in controls {
        if let Some(state) = initial_state_for(dom, node, &tag) {
            dom.set_form_state(node, state);
        } else {
            dom.set_form_state(node, None);
        }
    }
}

/// Toggle a checkbox's checked state. Returns the new state.
pub(crate) fn toggle_checkbox(dom: &mut DomTree, node: NodeId) -> bool {
    let checked = match dom.form_state(node) {
        Some(FormControlState::Checkbox { checked }) => *checked,
        _ => dom.has_attribute(node, "checked"),
    };
    let next = !checked;
    dom.set_form_state(node, FormControlState::Checkbox { checked: next });
    next
}

/// Select a radio button, unchecking other radios with the same `name` inside
/// the same form (or document, when the radio has no form owner).
pub(crate) fn select_radio(dom: &mut DomTree, node: NodeId) {
    let name = dom.get_attribute(node, "name").unwrap_or("").to_string();
    let scope = owning_form(dom, node).unwrap_or(NodeId::ROOT);
    let scope_nodes = if scope == NodeId::ROOT {
        dom.descendants(NodeId::ROOT)
    } else {
        dom.descendants(scope)
    };
    for other in scope_nodes {
        if other == node || !dom.is_element(other) {
            continue;
        }
        let is_radio = dom
            .tag_name(other)
            .is_some_and(|t| t.eq_ignore_ascii_case("input"))
            && dom
                .get_attribute(other, "type")
                .is_some_and(|t| t.trim().eq_ignore_ascii_case("radio"));
        if !is_radio {
            continue;
        }
        let other_name = dom.get_attribute(other, "name").unwrap_or("");
        if other_name == name {
            dom.set_form_state(
                other,
                FormControlState::Radio {
                    checked: false,
                    name: other_name.to_string(),
                },
            );
        }
    }
    dom.set_form_state(
        node,
        FormControlState::Radio {
            checked: true,
            name,
        },
    );
}

/// Walk up from `node` (inclusive) until `pred` matches.
pub(crate) fn nearest_ancestor(
    dom: &DomTree,
    node: NodeId,
    pred: impl Fn(&DomTree, NodeId) -> bool,
) -> Option<NodeId> {
    let mut current = Some(node);
    let mut steps = 0usize;
    let limit = dom.len().saturating_add(1);
    while let Some(id) = current {
        dom.node(id)?;
        if pred(dom, id) {
            return Some(id);
        }
        current = dom.parent(id);
        steps += 1;
        if steps > limit {
            return None;
        }
    }
    None
}

/// Nearest enclosing `<form>` (or `node` itself when it is a form).
pub(crate) fn owning_form(dom: &DomTree, node: NodeId) -> Option<NodeId> {
    nearest_ancestor(dom, node, |dom, id| {
        dom.tag_name(id)
            .is_some_and(|tag| tag.eq_ignore_ascii_case("form"))
    })
}

fn input_type(dom: &DomTree, node: NodeId) -> String {
    dom.get_attribute(node, "type")
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "text".to_string())
}

/// Whether an element can receive keyboard focus / participate in tab order.
pub(crate) fn is_focusable(dom: &DomTree, node: NodeId) -> bool {
    let Some(tag) = dom.tag_name(node) else {
        return false;
    };
    if dom.has_attribute(node, "disabled") {
        return false;
    }
    let tag = tag.to_ascii_lowercase();
    match tag.as_str() {
        "a" | "area" => dom.has_attribute(node, "href"),
        "button" | "select" | "textarea" => true,
        "input" => input_type(dom, node) != "hidden",
        _ => dom.has_attribute(node, "tabindex"),
    }
}

/// Focusable elements in document (tab) order.
pub(crate) fn focusable_elements(dom: &DomTree) -> Vec<NodeId> {
    dom.descendants(NodeId::ROOT)
        .into_iter()
        .filter(|node| is_focusable(dom, *node))
        .collect()
}

/// How a form submits its data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FormMethod {
    Get,
    Post,
}

/// Prepared form submission ready to be handed to the navigation pipeline.
#[derive(Debug)]
pub(crate) struct FormSubmission {
    pub url: Url,
    pub method: FormMethod,
    pub body: Option<Vec<u8>>,
    pub content_type: Option<String>,
}

/// Control value used during form submission (falls back to HTML attributes
/// when state is missing).
fn submission_control_pairs(
    dom: &DomTree,
    form: NodeId,
    submitter: Option<NodeId>,
) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    for node in dom.descendants(form) {
        if !dom.is_element(node) || dom.has_attribute(node, "disabled") {
            continue;
        }
        let Some(tag) = dom.tag_name(node).map(|t| t.to_ascii_lowercase()) else {
            continue;
        };
        let name = dom.get_attribute(node, "name").unwrap_or("");
        let is_submitter = submitter == Some(node);
        match tag.as_str() {
            "input" => {
                let kind = input_type(dom, node);
                match kind.as_str() {
                    "submit" | "image" => {
                        if is_submitter && kind == "submit" && !name.is_empty() {
                            let value = dom.get_attribute(node, "value").unwrap_or("Submit");
                            pairs.push((name.to_string(), value.to_string()));
                        }
                    }
                    "button" | "reset" | "file" => {}
                    "checkbox" | "radio" => {
                        if name.is_empty() {
                            continue;
                        }
                        let checked = match dom.form_state(node) {
                            Some(FormControlState::Checkbox { checked })
                            | Some(FormControlState::Radio { checked, .. }) => *checked,
                            _ => dom.has_attribute(node, "checked"),
                        };
                        if checked {
                            let value = dom.get_attribute(node, "value").unwrap_or("on");
                            pairs.push((name.to_string(), value.to_string()));
                        }
                    }
                    _ => {
                        if name.is_empty() {
                            continue;
                        }
                        let value = match dom.form_state(node) {
                            Some(FormControlState::Text { value, .. }) => value.clone(),
                            _ => dom.get_attribute(node, "value").unwrap_or("").to_string(),
                        };
                        pairs.push((name.to_string(), value));
                    }
                }
            }
            "textarea" => {
                if name.is_empty() {
                    continue;
                }
                let value = match dom.form_state(node) {
                    Some(FormControlState::TextArea { value, .. }) => value.clone(),
                    _ => {
                        let raw = dom.text_content(node);
                        raw.strip_prefix('\n').unwrap_or(&raw).to_string()
                    }
                };
                pairs.push((name.to_string(), value));
            }
            "select" => {
                if name.is_empty() {
                    continue;
                }
                let value = match dom.form_state(node) {
                    Some(FormControlState::Select {
                        selected_index,
                        options,
                        ..
                    }) => options
                        .get(*selected_index)
                        .map(|option| option.value.clone())
                        .unwrap_or_default(),
                    _ => String::new(),
                };
                pairs.push((name.to_string(), value));
            }
            "button" => {
                if !is_submitter {
                    continue;
                }
                let kind = dom
                    .get_attribute(node, "type")
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "submit".to_string());
                if kind == "submit" && !name.is_empty() {
                    let value = dom.get_attribute(node, "value").unwrap_or("");
                    pairs.push((name.to_string(), value.to_string()));
                }
            }
            _ => {}
        }
    }
    pairs
}

fn encode_pairs(pairs: &[(String, String)]) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    serializer.extend_pairs(pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    serializer.finish()
}

fn sanitize_multipart_name(name: &str) -> String {
    name.chars()
        .map(|c| match c {
            '"' => '%',
            '\r' | '\n' => ' ',
            other => other,
        })
        .collect()
}

/// Prepare a form submission from `form`, optionally using `submitter`
/// (`<input type=submit>` / `<button>`) to override action/method/enctype.
pub(crate) fn prepare_form_submission(
    dom: &DomTree,
    form: NodeId,
    submitter: Option<NodeId>,
    base_url: &Url,
    current_url: &Url,
) -> Option<FormSubmission> {
    let override_attr = |name: &str| -> Option<String> {
        submitter
            .and_then(|node| dom.get_attribute(node, name))
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    };
    let action = override_attr("formaction")
        .or_else(|| {
            dom.get_attribute(form, "action")
                .map(|value| value.trim().to_string())
        })
        .unwrap_or_default();
    let mut url = if action.is_empty() {
        current_url.clone()
    } else {
        base_url
            .join(&action)
            .or_else(|_| current_url.join(&action))
            .unwrap_or_else(|_| current_url.clone())
    };
    url.set_fragment(None);

    let method_attr = override_attr("formmethod")
        .or_else(|| {
            dom.get_attribute(form, "method")
                .map(|value| value.trim().to_string())
        })
        .unwrap_or_default();
    let method = if method_attr.eq_ignore_ascii_case("post") {
        FormMethod::Post
    } else {
        FormMethod::Get
    };

    let enctype_attr = override_attr("formenctype")
        .or_else(|| {
            dom.get_attribute(form, "enctype")
                .map(|value| value.trim().to_string())
        })
        .unwrap_or_default()
        .to_ascii_lowercase();

    let pairs = submission_control_pairs(dom, form, submitter);

    match method {
        FormMethod::Get => {
            let encoded = encode_pairs(&pairs);
            if encoded.is_empty() {
                url.set_query(None);
            } else {
                url.set_query(Some(&encoded));
            }
            Some(FormSubmission {
                url,
                method,
                body: None,
                content_type: None,
            })
        }
        FormMethod::Post => {
            if enctype_attr.starts_with("multipart/form-data") {
                let counter = MULTIPART_COUNTER.fetch_add(1, Ordering::Relaxed);
                let boundary = format!(
                    "----BrowserBoundary{}{}",
                    std::process::id(),
                    counter.wrapping_add(unix_millis())
                );
                let mut body = String::new();
                for (name, value) in &pairs {
                    body.push_str("--");
                    body.push_str(&boundary);
                    body.push_str("\r\nContent-Disposition: form-data; name=\"");
                    body.push_str(&sanitize_multipart_name(name));
                    body.push_str("\"\r\n\r\n");
                    body.push_str(value);
                    body.push_str("\r\n");
                }
                body.push_str("--");
                body.push_str(&boundary);
                body.push_str("--\r\n");
                Some(FormSubmission {
                    url,
                    method,
                    body: Some(body.into_bytes()),
                    content_type: Some(format!("multipart/form-data; boundary={boundary}")),
                })
            } else if enctype_attr.starts_with("text/plain") {
                let mut body = String::new();
                for (name, value) in &pairs {
                    body.push_str(name);
                    body.push('=');
                    body.push_str(value);
                    body.push_str("\r\n");
                }
                Some(FormSubmission {
                    url,
                    method,
                    body: Some(body.into_bytes()),
                    content_type: Some("text/plain".to_string()),
                })
            } else {
                let encoded = encode_pairs(&pairs);
                Some(FormSubmission {
                    url,
                    method,
                    body: Some(encoded.into_bytes()),
                    content_type: Some("application/x-www-form-urlencoded".to_string()),
                })
            }
        }
    }
}

fn unix_millis() -> u64 {
    crate::util::unix_now_ms()
}
