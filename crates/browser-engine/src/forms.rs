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

/// Preorder traversal of the document plus connected/disconnected shadow
/// trees (shadow root children before the host's light children).
pub(crate) fn shadow_including_descendants(dom: &DomTree) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut stack = dom.child_ids(NodeId::ROOT);
    stack.reverse();
    let mut guard = 0usize;
    let limit = dom.len().saturating_mul(2).saturating_add(16);
    while let Some(id) = stack.pop() {
        if guard >= limit {
            break;
        }
        guard += 1;
        out.push(id);
        let kids = dom.child_ids(id);
        for child in kids.into_iter().rev() {
            stack.push(child);
        }
        if let Some(shadow) = dom.shadow_root(id) {
            let shadow_kids = dom.child_ids(shadow);
            for child in shadow_kids.into_iter().rev() {
                stack.push(child);
            }
        }
    }
    out
}

/// Initialise `ElementData::form_state` for every input/textarea/select that
/// does not have state yet. Existing state is preserved.
pub(crate) fn ensure_form_states(dom: &mut DomTree) {
    let nodes = shadow_including_descendants(dom);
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
    shadow_including_descendants(dom)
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

fn is_file_input(dom: &DomTree, node: NodeId) -> bool {
    dom.form_state(node).is_some_and(|state| {
        matches!(
            state,
            FormControlState::Text { input_type, .. } if input_type == "file"
        )
    }) || dom
        .get_attribute(node, "type")
        .is_some_and(|t| t.trim().eq_ignore_ascii_case("file"))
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
        if is_password_input(dom, node) || is_file_input(dom, node) {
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
        if is_password_input(dom, node) || is_file_input(dom, node) {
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

/// Reset every control associated with `form` to its initial HTML state.
pub(crate) fn reset_form(dom: &mut DomTree, form: NodeId) {
    let controls: Vec<(NodeId, String)> = form_associated_elements(dom, form)
        .into_iter()
        .filter(|(_, tag)| matches!(tag.as_str(), "input" | "textarea" | "select"))
        .collect();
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

/// Select a radio button, unchecking other radios in the same group: same
/// non-empty `name` and same form owner (or document scope when both have no
/// form owner). Unnamed radios are independent.
pub(crate) fn select_radio(dom: &mut DomTree, node: NodeId) {
    let name = dom.get_attribute(node, "name").unwrap_or("").to_string();
    if !name.is_empty() {
        let owner = owning_form(dom, node);
        for other in form_controls_in_order(dom) {
            if other == node {
                continue;
            }
            let is_radio = dom
                .tag_name(other)
                .is_some_and(|t| t.eq_ignore_ascii_case("input"))
                && input_type(dom, other) == "radio";
            if !is_radio {
                continue;
            }
            if dom.get_attribute(other, "name").unwrap_or("") != name.as_str() {
                continue;
            }
            if owning_form(dom, other) != owner {
                continue;
            }
            dom.set_form_state(
                other,
                FormControlState::Radio {
                    checked: false,
                    name: name.clone(),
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

fn is_form_associated(tag: &str) -> bool {
    matches!(
        tag.to_ascii_lowercase().as_str(),
        "input" | "button" | "select" | "textarea" | "fieldset" | "object" | "output"
    )
}

/// Form owner of a form-associated element: a `form="id"` attribute pointing
/// at a `<form>` element overrides the nearest ancestor form; otherwise the
/// nearest ancestor `<form>` applies. Returns `node` itself when it is a form.
pub(crate) fn owning_form(dom: &DomTree, node: NodeId) -> Option<NodeId> {
    if let Some(tag) = dom.tag_name(node) {
        if tag.eq_ignore_ascii_case("form") {
            return Some(node);
        }
        if is_form_associated(tag) {
            if let Some(form_id) = dom.get_attribute(node, "form") {
                let scope = dom.tree_root(node).unwrap_or(NodeId::ROOT);
                return dom.get_element_by_id_in(scope, form_id).filter(|target| {
                    dom.tag_name(*target)
                        .is_some_and(|tag| tag.eq_ignore_ascii_case("form"))
                });
            }
        }
    }
    nearest_ancestor(dom, node, |dom, id| {
        dom.tag_name(id)
            .is_some_and(|tag| tag.eq_ignore_ascii_case("form"))
    })
}

/// Form controls (`input`, `textarea`, `select`, `button`) whose form owner is
/// `form`, in document order, with lowercased tag names.
fn form_associated_elements(dom: &DomTree, form: NodeId) -> Vec<(NodeId, String)> {
    shadow_including_descendants(dom)
        .into_iter()
        .filter_map(|node| {
            if !dom.is_element(node) {
                return None;
            }
            let tag = dom.tag_name(node)?.to_ascii_lowercase();
            if !matches!(tag.as_str(), "input" | "textarea" | "select" | "button") {
                return None;
            }
            (owning_form(dom, node) == Some(form)).then_some((node, tag))
        })
        .collect()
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
        "a" | "area" => dom.has_attribute(node, "href") || dom.has_attribute(node, "tabindex"),
        "button" | "select" | "textarea" => true,
        "input" => input_type(dom, node) != "hidden",
        _ => dom.has_attribute(node, "tabindex"),
    }
}

fn tabindex_value(dom: &DomTree, node: NodeId) -> Option<i32> {
    dom.get_attribute(node, "tabindex")
        .and_then(|value| value.trim().parse::<i32>().ok())
}

/// Focusable elements in sequential (tab) order: positive `tabindex` values
/// ascending with document order for ties, then `tabindex=0` and natural tab
/// order in document order. Negative `tabindex` elements are excluded.
pub(crate) fn focusable_elements(dom: &DomTree) -> Vec<NodeId> {
    let mut positive: Vec<(i32, NodeId)> = Vec::new();
    let mut natural: Vec<NodeId> = Vec::new();
    for node in shadow_including_descendants(dom) {
        if !is_focusable(dom, node) {
            continue;
        }
        match tabindex_value(dom, node) {
            Some(value) if value > 0 => positive.push((value, node)),
            Some(value) if value < 0 => {}
            _ => natural.push(node),
        }
    }
    positive.sort_by_key(|(value, _)| *value);
    positive
        .into_iter()
        .map(|(_, node)| node)
        .chain(natural)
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
    for (node, tag) in form_associated_elements(dom, form) {
        if dom.has_attribute(node, "disabled") {
            continue;
        }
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

fn file_input_path(dom: &DomTree, node: NodeId) -> Option<String> {
    match dom.form_state(node) {
        Some(FormControlState::Text {
            value, input_type, ..
        }) if input_type == "file" && !value.is_empty() => Some(value.clone()),
        _ => None,
    }
}

fn collect_file_parts(dom: &DomTree, form: NodeId) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (node, tag) in form_associated_elements(dom, form) {
        if dom.has_attribute(node, "disabled") || tag != "input" {
            continue;
        }
        if input_type(dom, node) != "file" {
            continue;
        }
        let name = dom.get_attribute(node, "name").unwrap_or("");
        if name.is_empty() {
            continue;
        }
        if let Some(path) = file_input_path(dom, node) {
            out.push((name.to_string(), path));
        }
    }
    out
}

fn guess_content_type(filename: &str) -> &'static str {
    let extension = filename
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "txt" => "text/plain",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "js" => "text/javascript",
        "json" => "application/json",
        "xml" => "application/xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

fn multipart_file_part(boundary: &str, name: &str, path: &str) -> Option<Vec<u8>> {
    let bytes = std::fs::read(path).ok()?;
    let filename = std::path::Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("file");
    let content_type = guess_content_type(filename);
    let mut part = Vec::with_capacity(bytes.len() + 256);
    part.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"; filename=\"{}\"\r\nContent-Type: {content_type}\r\n\r\n",
            sanitize_multipart_name(name),
            sanitize_multipart_name(filename)
        )
        .as_bytes(),
    );
    part.extend_from_slice(&bytes);
    part.extend_from_slice(b"\r\n");
    Some(part)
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
                let mut body: Vec<u8> = Vec::new();
                for (name, value) in &pairs {
                    body.extend_from_slice(
                        format!(
                            "--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"\r\n\r\n",
                            sanitize_multipart_name(name)
                        )
                        .as_bytes(),
                    );
                    body.extend_from_slice(value.as_bytes());
                    body.extend_from_slice(b"\r\n");
                }
                for (name, path) in collect_file_parts(dom, form) {
                    if let Some(part) = multipart_file_part(&boundary, &name, &path) {
                        body.extend_from_slice(&part);
                    }
                }
                body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
                Some(FormSubmission {
                    url,
                    method,
                    body: Some(body),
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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use browser_html::parse_document;

    fn id(dom: &DomTree, id: &str) -> NodeId {
        dom.get_element_by_id(id).unwrap()
    }

    fn radio_checked(dom: &DomTree, node: NodeId) -> bool {
        match dom.form_state(node).unwrap() {
            FormControlState::Radio { checked, .. } => *checked,
            other => panic!("expected radio state, got {other:?}"),
        }
    }

    fn text_value(dom: &DomTree, node: NodeId) -> String {
        match dom.form_state(node).unwrap() {
            FormControlState::Text { value, .. } | FormControlState::TextArea { value, .. } => {
                value.clone()
            }
            other => panic!("expected text state, got {other:?}"),
        }
    }

    fn set_text_value(dom: &mut DomTree, node: NodeId, value: &str) {
        let updated = match dom.form_state(node).cloned() {
            Some(FormControlState::Text {
                placeholder,
                input_type,
                ..
            }) => FormControlState::Text {
                value: value.to_string(),
                cursor: value.chars().count(),
                selection: None,
                placeholder,
                input_type,
            },
            Some(FormControlState::TextArea { scroll_y, .. }) => FormControlState::TextArea {
                value: value.to_string(),
                cursor: value.chars().count(),
                selection: None,
                scroll_y,
            },
            other => panic!("expected text state, got {other:?}"),
        };
        dom.set_form_state(node, updated);
    }

    #[test]
    fn radio_groups_require_non_empty_name_and_same_form_owner() {
        let mut dom = parse_document(
            r#"<form id="f1">
                <input id="f1_a" type="radio" name="g" checked>
                <input id="f1_b" type="radio" name="g">
                <input id="f1_un1" type="radio" checked>
                <input id="f1_un2" type="radio" checked>
                <input id="f1_empty1" type="radio" name="" checked>
                <input id="f1_empty2" type="radio" name="" checked>
            </form>
            <form id="f2">
                <input id="f2_a" type="radio" name="g" checked>
                <input id="f2_b" type="radio" name="g">
            </form>
            <input id="loose_a" type="radio" name="g" checked>
            <input id="loose_b" type="radio" name="g">
            <input id="ext_f1" type="radio" name="g" form="f1" checked>
            <input id="ext_f2" type="radio" name="g" form="f2" checked>"#,
        );
        ensure_form_states(&mut dom);

        // Selecting in f1 unchecks all same-name radios owned by f1, including
        // external `form="f1"` radios, but not f2 or ownerless radios.
        let f1_b = id(&dom, "f1_b");
        select_radio(&mut dom, f1_b);
        assert!(!radio_checked(&dom, id(&dom, "f1_a")));
        assert!(radio_checked(&dom, id(&dom, "f1_b")));
        assert!(!radio_checked(&dom, id(&dom, "ext_f1")));
        assert!(radio_checked(&dom, id(&dom, "f2_a")));
        assert!(radio_checked(&dom, id(&dom, "loose_a")));
        assert!(radio_checked(&dom, id(&dom, "ext_f2")));

        // Selecting an external radio owned by f2 only affects f2's group.
        let ext_f2 = id(&dom, "ext_f2");
        select_radio(&mut dom, ext_f2);
        assert!(!radio_checked(&dom, id(&dom, "f2_a")));
        assert!(radio_checked(&dom, id(&dom, "ext_f2")));
        assert!(radio_checked(&dom, id(&dom, "f1_b")));

        // Ownerless radios group with each other in document scope.
        let loose_b = id(&dom, "loose_b");
        select_radio(&mut dom, loose_b);
        assert!(!radio_checked(&dom, id(&dom, "loose_a")));
        assert!(radio_checked(&dom, id(&dom, "loose_b")));
        assert!(radio_checked(&dom, id(&dom, "f1_b")));

        // Missing and empty names are independent radios.
        let f1_un2 = id(&dom, "f1_un2");
        select_radio(&mut dom, f1_un2);
        assert!(radio_checked(&dom, id(&dom, "f1_un1")));
        assert!(radio_checked(&dom, id(&dom, "f1_un2")));
        let f1_empty2 = id(&dom, "f1_empty2");
        select_radio(&mut dom, f1_empty2);
        assert!(radio_checked(&dom, id(&dom, "f1_empty1")));
        assert!(radio_checked(&dom, id(&dom, "f1_empty2")));
    }

    #[test]
    fn form_attribute_overrides_ancestor_form() {
        let dom = parse_document(
            r#"<form id="outer">
                <input id="inside" name="x">
                <input id="redirected" name="x" form="other">
                <input id="dangling" name="x" form="missing">
                <input id="empty_form" name="x" form="">
                <input id="non_form_target" name="x" form="not_a_form">
                <button id="redirected_button" form="other"></button>
                <textarea id="redirected_textarea" form="other"></textarea>
                <select id="redirected_select" form="other"></select>
                <div id="plain"></div>
            </form>
            <form id="other"></form>
            <div id="not_a_form"></div>
            <input id="external" name="x" form="other">
            <textarea id="external_textarea" form="outer"></textarea>
            <button id="external_button" form="outer"></button>
            <select id="external_select" form="outer"></select>"#,
        );
        let outer = id(&dom, "outer");
        let other = id(&dom, "other");

        assert_eq!(owning_form(&dom, id(&dom, "inside")), Some(outer));
        assert_eq!(owning_form(&dom, id(&dom, "redirected")), Some(other));
        assert_eq!(owning_form(&dom, id(&dom, "dangling")), None);
        assert_eq!(owning_form(&dom, id(&dom, "empty_form")), None);
        assert_eq!(owning_form(&dom, id(&dom, "non_form_target")), None);
        assert_eq!(
            owning_form(&dom, id(&dom, "redirected_button")),
            Some(other)
        );
        assert_eq!(
            owning_form(&dom, id(&dom, "redirected_textarea")),
            Some(other)
        );
        assert_eq!(
            owning_form(&dom, id(&dom, "redirected_select")),
            Some(other)
        );
        assert_eq!(owning_form(&dom, id(&dom, "external")), Some(other));
        assert_eq!(
            owning_form(&dom, id(&dom, "external_textarea")),
            Some(outer)
        );
        assert_eq!(owning_form(&dom, id(&dom, "external_button")), Some(outer));
        assert_eq!(owning_form(&dom, id(&dom, "external_select")), Some(outer));
        assert_eq!(owning_form(&dom, outer), Some(outer));
        assert_eq!(owning_form(&dom, other), Some(other));
        assert_eq!(owning_form(&dom, id(&dom, "plain")), Some(outer));
    }

    #[test]
    fn reset_form_resets_only_controls_owned_by_that_form() {
        let mut dom = parse_document(
            r#"<form id="f1">
                <input id="a" value="init-a">
                <textarea id="ta">init-ta</textarea>
                <input id="redirected" value="init-redir" form="f2">
            </form>
            <form id="f2">
                <input id="b" value="init-b">
            </form>
            <input id="external" value="init-ext" form="f1">"#,
        );
        ensure_form_states(&mut dom);
        for (node_id, value) in [
            ("a", "changed-a"),
            ("ta", "changed-ta"),
            ("redirected", "changed-redir"),
            ("b", "changed-b"),
            ("external", "changed-ext"),
        ] {
            let node = id(&dom, node_id);
            set_text_value(&mut dom, node, value);
        }

        let f1 = id(&dom, "f1");
        reset_form(&mut dom, f1);
        assert_eq!(text_value(&dom, id(&dom, "a")), "init-a");
        assert_eq!(text_value(&dom, id(&dom, "ta")), "init-ta");
        assert_eq!(text_value(&dom, id(&dom, "external")), "init-ext");
        assert_eq!(text_value(&dom, id(&dom, "redirected")), "changed-redir");
        assert_eq!(text_value(&dom, id(&dom, "b")), "changed-b");

        let f2 = id(&dom, "f2");
        reset_form(&mut dom, f2);
        assert_eq!(text_value(&dom, id(&dom, "redirected")), "init-redir");
        assert_eq!(text_value(&dom, id(&dom, "b")), "init-b");
        assert_eq!(text_value(&dom, id(&dom, "external")), "init-ext");
    }

    #[test]
    fn form_submission_includes_associated_external_controls() {
        let dom = parse_document(
            r#"<form id="f" action="/submit" method="get">
                <input name="inside" value="1">
                <input name="redirected" value="2" form="other">
                <input name="disabled" value="3" disabled>
            </form>
            <form id="other"></form>
            <input name="external" value="4" form="f">
            <button id="submitter" name="extbtn" value="go" form="f" type="submit"></button>"#,
        );
        let form = id(&dom, "f");
        let submitter = id(&dom, "submitter");
        let base = Url::parse("https://example.com/page").unwrap();
        let submission =
            prepare_form_submission(&dom, form, Some(submitter), &base, &base).unwrap();
        assert_eq!(
            submission.url.as_str(),
            "https://example.com/submit?inside=1&external=4&extbtn=go"
        );
    }

    #[test]
    fn tab_focus_order_uses_positive_tabindex_then_natural_order() {
        let dom = parse_document(
            r##"<a id="link" href="#"></a>
            <button id="pos2a" tabindex="2"></button>
            <div id="pos1" tabindex="1"></div>
            <input id="input">
            <button id="pos2b" tabindex="2"></button>
            <a id="anchor_no_href" tabindex="3"></a>
            <a id="explicit_zero" href="#" tabindex="0"></a>
            <div id="negative" tabindex="-1"></div>
            <button id="negative_button" tabindex="-2"></button>
            <input id="disabled" tabindex="1" disabled>
            <textarea id="textarea"></textarea>
            <div id="no_tabindex"></div>
            <button id="invalid" tabindex="nope"></button>"##,
        );
        let ids: Vec<&str> = focusable_elements(&dom)
            .into_iter()
            .map(|node| dom.get_attribute(node, "id").unwrap())
            .collect();
        assert_eq!(
            ids,
            vec![
                "pos1",
                "pos2a",
                "pos2b",
                "anchor_no_href",
                "link",
                "input",
                "explicit_zero",
                "textarea",
                "invalid",
            ]
        );
    }
}
