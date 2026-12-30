//! HTML5 tree construction (insertion modes, adoption agency, fostered content).

use std::collections::VecDeque;

use browser_common::{NodeId, ResourceType};
use browser_dom::{
    DomTree, FormControlState, MAX_DEPTH, MAX_NODES, Namespace, NodeData, QuirksMode, SelectOption,
    ShadowRootMode,
};

use crate::tokenizer::{RawKind, Token, Tokenizer};
use crate::{DiscoveredResource, ParseOptions};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InsertionMode {
    Initial,
    BeforeHtml,
    BeforeHead,
    InHead,
    InHeadNoscript,
    AfterHead,
    InBody,
    InFrameset,
    AfterFrameset,
    AfterAfterFrameset,
    Text,
    InTable,
    InTableText,
    InCaption,
    InColumnGroup,
    InTableBody,
    InRow,
    InCell,
    InSelect,
    InSelectInTable,
    InTemplate,
    AfterBody,
    AfterAfterBody,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    Default,
    ListItem,
    Button,
    Table,
    Select,
}

type CloneData = (String, Vec<(String, String)>, Namespace);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Afe {
    Element(NodeId),
    Marker,
}

const SPECIAL: &[&str] = &[
    "address",
    "applet",
    "area",
    "article",
    "aside",
    "base",
    "basefont",
    "bgsound",
    "blockquote",
    "body",
    "br",
    "button",
    "caption",
    "center",
    "col",
    "colgroup",
    "dd",
    "details",
    "dir",
    "div",
    "dl",
    "dt",
    "embed",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "frame",
    "frameset",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "head",
    "header",
    "hgroup",
    "hr",
    "html",
    "iframe",
    "img",
    "input",
    "keygen",
    "li",
    "link",
    "listing",
    "main",
    "marquee",
    "menu",
    "meta",
    "nav",
    "noembed",
    "noframes",
    "noscript",
    "object",
    "ol",
    "p",
    "param",
    "plaintext",
    "pre",
    "script",
    "section",
    "select",
    "source",
    "style",
    "summary",
    "table",
    "tbody",
    "td",
    "template",
    "textarea",
    "tfoot",
    "th",
    "thead",
    "title",
    "tr",
    "track",
    "ul",
    "wbr",
    "xmp",
];

const IMPLIED_END: &[&str] = &[
    "dd", "dt", "li", "optgroup", "option", "p", "rb", "rp", "rt", "rtc",
];

const FORMATTING: &[&str] = &[
    "a", "b", "big", "code", "em", "font", "i", "nobr", "s", "small", "strike", "strong", "tt", "u",
];

const P_CLOSERS: &[&str] = &[
    "address",
    "article",
    "aside",
    "blockquote",
    "center",
    "details",
    "dialog",
    "dir",
    "div",
    "dl",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "header",
    "hgroup",
    "main",
    "menu",
    "nav",
    "ol",
    "p",
    "section",
    "summary",
    "ul",
];

const HEADINGS: &[&str] = &["h1", "h2", "h3", "h4", "h5", "h6"];

const HEADINGS_END: &[&str] = &[
    "address",
    "article",
    "aside",
    "blockquote",
    "button",
    "center",
    "details",
    "dialog",
    "dir",
    "div",
    "dl",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "header",
    "hgroup",
    "listing",
    "main",
    "menu",
    "nav",
    "ol",
    "pre",
    "section",
    "summary",
    "ul",
];

const BREAKOUT: &[&str] = &[
    "b",
    "big",
    "blockquote",
    "body",
    "br",
    "center",
    "code",
    "dd",
    "div",
    "dl",
    "dt",
    "em",
    "embed",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "head",
    "hr",
    "i",
    "img",
    "li",
    "listing",
    "menu",
    "meta",
    "nobr",
    "ol",
    "p",
    "pre",
    "ruby",
    "s",
    "small",
    "span",
    "strong",
    "strike",
    "sub",
    "sup",
    "table",
    "tt",
    "u",
    "ul",
    "var",
];

fn is_implied(tag: &str) -> bool {
    IMPLIED_END.contains(&tag)
}

fn is_formatting(tag: &str) -> bool {
    FORMATTING.contains(&tag)
}

fn split_leading_ws(text: &str) -> (&str, &str) {
    let mut idx = 0usize;
    for (i, ch) in text.char_indices() {
        if ch.is_ascii_whitespace() {
            idx = i + ch.len_utf8();
        } else {
            break;
        }
    }
    (&text[..idx], &text[idx..])
}

fn attr_get<'a>(attrs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v.as_str())
}

fn first_srcset_url(srcset: &str) -> Option<&str> {
    let first = srcset.split(',').next()?;
    first.split_whitespace().next()
}

pub(crate) struct TreeBuilder<'d, 'h> {
    dom: &'d mut DomTree,
    tok: Tokenizer<'h>,
    opts: ParseOptions,
    resources: &'d mut Vec<DiscoveredResource>,
    mode: InsertionMode,
    original_mode: InsertionMode,
    open: Vec<NodeId>,
    formatting: Vec<Afe>,
    head: Option<NodeId>,
    form: Option<NodeId>,
    frameset_ok: bool,
    foster: bool,
    skip_next_newline: bool,
    pending: VecDeque<Token>,
    pending_table_text: String,
    table_text_mode: InsertionMode,
    template_modes: Vec<InsertionMode>,
    text_node: Option<NodeId>,
    fragment: bool,
    node_limit: bool,
    seen_doctype: bool,
    /// Document (or fragment) root this parse attaches to.
    root: NodeId,
    /// Arena length before this parse started (per-parse node budget base).
    start_len: usize,
    /// Recorded `<template>` elements created during this parse.
    templates: Vec<NodeId>,
    /// Recorded form control elements (`<input>`, `<textarea>`, `<select>`).
    form_controls: Vec<NodeId>,
}

impl<'d, 'h> TreeBuilder<'d, 'h> {
    fn new(
        dom: &'d mut DomTree,
        root: NodeId,
        html: &'h str,
        opts: &ParseOptions,
        resources: &'d mut Vec<DiscoveredResource>,
    ) -> Self {
        let clamped = ParseOptions {
            scripting_enabled: opts.scripting_enabled,
            max_nodes: opts.max_nodes.min(MAX_NODES),
            max_depth: opts.max_depth.min(MAX_DEPTH),
            frames_enabled: opts.frames_enabled,
        };
        let start_len = if root == NodeId::ROOT { 0 } else { dom.len() };
        Self {
            dom,
            tok: Tokenizer::new(html),
            opts: clamped,
            resources,
            mode: InsertionMode::Initial,
            original_mode: InsertionMode::InBody,
            open: Vec::new(),
            formatting: Vec::new(),
            head: None,
            form: None,
            frameset_ok: true,
            foster: false,
            skip_next_newline: false,
            pending: VecDeque::new(),
            pending_table_text: String::new(),
            table_text_mode: InsertionMode::InTable,
            template_modes: Vec::new(),
            text_node: None,
            fragment: false,
            node_limit: false,
            seen_doctype: false,
            root,
            start_len,
            templates: Vec::new(),
            form_controls: Vec::new(),
        }
    }

    fn run(&mut self) {
        loop {
            self.tok.set_foreign(self.foreign_context().is_some());
            let token = if let Some(tok) = self.pending.pop_front() {
                tok
            } else {
                match self.tok.next_token() {
                    Some(tok) => tok,
                    None => {
                        self.process_eof();
                        return;
                    }
                }
            };
            if self.skip_next_newline && !matches!(token, Token::Characters(_)) {
                self.skip_next_newline = false;
            }
            let mut reprocess = true;
            let mut guard = 0usize;
            while reprocess && guard < 64 {
                guard += 1;
                reprocess = self.process(&token);
            }
        }
    }

    fn process(&mut self, token: &Token) -> bool {
        match self.mode {
            InsertionMode::Initial => self.mode_initial(token),
            InsertionMode::BeforeHtml => self.mode_before_html(token),
            InsertionMode::BeforeHead => self.mode_before_head(token),
            InsertionMode::InHead => self.mode_in_head(token),
            InsertionMode::InHeadNoscript => self.mode_in_head_noscript(token),
            InsertionMode::AfterHead => self.mode_after_head(token),
            InsertionMode::InBody => self.mode_in_body(token),
            InsertionMode::InFrameset => self.mode_in_frameset(token),
            InsertionMode::AfterFrameset => self.mode_after_frameset(token),
            InsertionMode::AfterAfterFrameset => self.mode_after_after_frameset(token),
            InsertionMode::Text => self.mode_text(token),
            InsertionMode::InTable => self.mode_in_table(token),
            InsertionMode::InTableText => self.mode_in_table_text(token),
            InsertionMode::InCaption => self.mode_in_caption(token),
            InsertionMode::InColumnGroup => self.mode_in_column_group(token),
            InsertionMode::InTableBody => self.mode_in_table_body(token),
            InsertionMode::InRow => self.mode_in_row(token),
            InsertionMode::InCell => self.mode_in_cell(token),
            InsertionMode::InSelect => self.mode_in_select(token),
            InsertionMode::InSelectInTable => self.mode_in_select_in_table(token),
            InsertionMode::InTemplate => self.mode_in_template(token),
            InsertionMode::AfterBody => self.mode_after_body(token),
            InsertionMode::AfterAfterBody => self.mode_after_after_body(token),
        }
    }

    // ---- low-level DOM helpers ----

    fn can_create(&mut self) -> bool {
        if self.dom.len() >= self.start_len.saturating_add(self.opts.max_nodes) {
            self.node_limit = true;
            false
        } else {
            true
        }
    }

    fn owner_document_for(&self, node: NodeId) -> NodeId {
        self.dom.owner_document_of(node).unwrap_or(self.root)
    }

    fn current_node(&self) -> Option<NodeId> {
        self.open.last().copied()
    }

    fn node_tag_is(&self, id: NodeId, tag: &str) -> bool {
        self.dom.tag_name(id) == Some(tag)
    }

    fn current_is(&self, tag: &str) -> bool {
        match self.current_node() {
            Some(id) => self.node_tag_is(id, tag),
            None => false,
        }
    }

    fn quirks_mode(&self) -> QuirksMode {
        match self.dom.node(self.root).map(|n| &n.data) {
            Some(NodeData::Document { quirks_mode }) => *quirks_mode,
            _ => QuirksMode::NoQuirks,
        }
    }

    fn set_quirks_mode(&mut self, mode: QuirksMode) {
        if let Some(NodeData::Document { quirks_mode }) =
            self.dom.node_mut(self.root).map(|n| &mut n.data)
        {
            *quirks_mode = mode;
        }
    }

    fn is_special_node(&self, id: NodeId) -> bool {
        let Some(el) = self.dom.element_data(id) else {
            return false;
        };
        let tag = self.dom.resolve(el.tag);
        if el.namespace != Namespace::Html {
            let lower = tag.to_ascii_lowercase();
            return matches!(
                lower.as_str(),
                "mi" | "mo"
                    | "mn"
                    | "ms"
                    | "mtext"
                    | "annotation-xml"
                    | "foreignobject"
                    | "desc"
                    | "title"
            );
        }
        SPECIAL.contains(&tag)
    }

    fn is_table_related(&self, id: NodeId) -> bool {
        match self.dom.tag_name(id) {
            Some(t) => matches!(t, "table" | "tbody" | "tfoot" | "thead" | "tr"),
            None => false,
        }
    }

    fn appropriate_parent_and_ref(&self) -> Option<(NodeId, Option<NodeId>)> {
        let foster_target = self
            .current_node()
            .is_some_and(|c| self.is_table_related(c));
        if self.foster
            && foster_target
            && let Some(table) = self
                .open
                .iter()
                .rev()
                .copied()
                .find(|&n| self.node_tag_is(n, "table"))
        {
            if let Some(parent) = self.dom.parent(table) {
                return Some((parent, Some(table)));
            }
            if let Some(idx) = self.open.iter().position(|&n| n == table)
                && idx > 0
            {
                return Some((self.open[idx - 1], None));
            }
            return Some((table, None));
        }
        Some((self.current_node()?, None))
    }

    fn create_element_attached(
        &mut self,
        tag: &str,
        attrs: &[(String, String)],
        ns: Namespace,
        parent: NodeId,
        reference: Option<NodeId>,
    ) -> Option<NodeId> {
        if !self.can_create() {
            return None;
        }
        let tag = if ns == Namespace::Svg {
            adjust_svg_tag(tag)
        } else {
            tag
        };
        let owner = if !self.fragment && self.root == NodeId::ROOT {
            NodeId::ROOT
        } else {
            self.owner_document_for(parent)
        };
        let id = if reference.is_none() {
            if ns == Namespace::Svg {
                let adjusted: Vec<(&str, &str)> = attrs
                    .iter()
                    .map(|(k, v)| (adjust_svg_attr(k), v.as_str()))
                    .collect();
                self.dom
                    .create_and_append_parsed_element_str(parent, owner, tag, ns, &adjusted)?
            } else {
                let refs: Vec<(&str, &str)> = attrs
                    .iter()
                    .map(|(k, v)| (k.as_str(), v.as_str()))
                    .collect();
                self.dom
                    .create_and_append_parsed_element_str(parent, owner, tag, ns, &refs)?
            }
        } else {
            let id = self.dom.create_element_ns_owned(owner, tag, ns);
            for (name, value) in attrs {
                let name = if ns == Namespace::Svg {
                    adjust_svg_attr(name)
                } else {
                    name.as_str()
                };
                self.dom.set_attribute(id, name, value);
            }
            if let Some(r) = reference {
                self.dom.insert_before(parent, id, Some(r));
            }
            id
        };
        if ns == Namespace::Html {
            if tag.eq_ignore_ascii_case("template") {
                self.templates.push(id);
            } else if tag.eq_ignore_ascii_case("input")
                || tag.eq_ignore_ascii_case("textarea")
                || tag.eq_ignore_ascii_case("select")
            {
                self.form_controls.push(id);
            }
        }
        Some(id)
    }

    fn insert_element_internal(
        &mut self,
        tag: &str,
        attrs: &[(String, String)],
        ns: Namespace,
    ) -> Option<NodeId> {
        let (parent0, reference0) = self.appropriate_parent_and_ref()?;
        let over =
            if reference0.is_none() && !self.fragment && self.open.len() < self.opts.max_depth {
                false
            } else {
                self.dom
                    .would_exceed_depth_limit(parent0, self.opts.max_depth)
            };
        let (parent, reference) = if over {
            (self.dom.clamped_parent(parent0, self.opts.max_depth), None)
        } else {
            (parent0, reference0)
        };
        let id = self.create_element_attached(tag, attrs, ns, parent, reference)?;
        if !over {
            self.open.push(id);
        }
        Some(id)
    }

    fn insert_html_element(&mut self, tag: &str, attrs: &[(String, String)]) -> Option<NodeId> {
        self.insert_element_internal(tag, attrs, Namespace::Html)
    }

    fn insert_void_element(&mut self, tag: &str, attrs: &[(String, String)]) -> Option<NodeId> {
        let (parent0, reference0) = self.appropriate_parent_and_ref()?;
        let over =
            if reference0.is_none() && !self.fragment && self.open.len() < self.opts.max_depth {
                false
            } else {
                self.dom
                    .would_exceed_depth_limit(parent0, self.opts.max_depth)
            };
        let (parent, reference) = if over {
            (self.dom.clamped_parent(parent0, self.opts.max_depth), None)
        } else {
            (parent0, reference0)
        };
        self.create_element_attached(tag, attrs, Namespace::Html, parent, reference)
    }

    fn insert_foreign_element(
        &mut self,
        tag: &str,
        attrs: &[(String, String)],
        ns: Namespace,
    ) -> Option<NodeId> {
        self.insert_element_internal(tag, attrs, ns)
    }

    fn append_text_to_node(&mut self, node: NodeId, text: &str) -> bool {
        if let Some(last) = self.dom.last_child(node) {
            let merged = match self.dom.node_mut(last).map(|n| &mut n.data) {
                Some(NodeData::Text(t)) => {
                    t.push_str(text);
                    true
                }
                _ => false,
            };
            if merged {
                self.dom.bump_generation();
                return true;
            }
        }
        if !self.can_create() {
            return false;
        }
        let owner = self.owner_document_for(node);
        let t = self.dom.create_text_owned(owner, text);
        self.dom.append_child(node, t);
        true
    }

    fn insert_text(&mut self, text: &str) {
        let cleaned: String;
        let text = if text.contains('\0') {
            cleaned = text.replace('\0', "");
            cleaned.as_str()
        } else {
            text
        };
        if text.is_empty() {
            return;
        }
        let foster_target = self
            .current_node()
            .is_some_and(|c| self.is_table_related(c));
        if self.foster
            && foster_target
            && let Some(table) = self
                .open
                .iter()
                .rev()
                .copied()
                .find(|&n| self.node_tag_is(n, "table"))
            && let Some(parent) = self.dom.parent(table)
        {
            if let Some(prev) = self.dom.prev_sibling(table) {
                let merged = match self.dom.node_mut(prev).map(|n| &mut n.data) {
                    Some(NodeData::Text(t)) => {
                        t.push_str(text);
                        true
                    }
                    _ => false,
                };
                if merged {
                    self.dom.bump_generation();
                    return;
                }
            }
            if !self.can_create() {
                return;
            }
            let owner = self.owner_document_for(parent);
            let t = self.dom.create_text_owned(owner, text);
            self.dom.insert_before(parent, t, Some(table));
            return;
        }
        let Some(current) = self.current_node() else {
            return;
        };
        self.append_text_to_node(current, text);
    }

    fn append_comment(&mut self, target: Option<NodeId>, text: &str) {
        let Some(parent) = target else {
            return;
        };
        if !self.can_create() {
            return;
        }
        let owner = self.owner_document_for(parent);
        let c = self.dom.create_comment_owned(owner, text);
        self.dom.append_child(parent, c);
    }

    fn merge_attributes(&mut self, elem: NodeId, attrs: &[(String, String)]) {
        for (name, value) in attrs {
            if !self.dom.has_attribute(elem, name) {
                self.dom.set_attribute(elem, name, value);
            }
        }
    }

    fn ensure_html(&mut self, attrs: &[(String, String)]) -> NodeId {
        if let Some(&first) = self.open.first()
            && self.node_tag_is(first, "html")
        {
            return first;
        }
        match self.create_element_attached("html", attrs, Namespace::Html, self.root, None) {
            Some(id) => {
                self.open.push(id);
                id
            }
            None => self.root,
        }
    }

    fn ensure_head(&mut self) -> Option<NodeId> {
        if let Some(head) = self.head {
            if !self.open.contains(&head) {
                self.open.push(head);
            }
            return Some(head);
        }
        let html = self.current_node()?;
        let head = self.insert_html_element("head", &[])?;
        let _ = html;
        if self.open.last() == Some(&head) {
            self.head = Some(head);
            Some(head)
        } else {
            // Depth-limited flattening: keep structural pointer so later
            // processing can still route head content.
            self.head = Some(head);
            Some(head)
        }
    }

    fn implied_body(&mut self) -> NodeId {
        if let Some(id) = self.insert_html_element("body", &[]) {
            // An implicitly created body leaves `frameset_ok` true so a later
            // `<frameset>` can replace it, per the HTML tree construction rules.
            id
        } else {
            self.current_node().unwrap_or(self.root)
        }
    }

    // ---- scope / stack helpers ----

    fn scope_boundary(&self, id: NodeId, scope: Scope) -> bool {
        let Some(el) = self.dom.element_data(id) else {
            return true;
        };
        let tag = self.dom.resolve(el.tag);
        match scope {
            Scope::Select => !matches!(tag, "optgroup" | "option"),
            Scope::Table => matches!(tag, "html" | "table" | "template"),
            Scope::Default | Scope::ListItem | Scope::Button => {
                if el.namespace != Namespace::Html {
                    let lower = tag.to_ascii_lowercase();
                    return matches!(
                        lower.as_str(),
                        "mi" | "mo"
                            | "mn"
                            | "ms"
                            | "mtext"
                            | "annotation-xml"
                            | "foreignobject"
                            | "desc"
                            | "title"
                    );
                }
                if matches!(
                    tag,
                    "applet"
                        | "caption"
                        | "html"
                        | "table"
                        | "td"
                        | "th"
                        | "marquee"
                        | "object"
                        | "template"
                ) {
                    return true;
                }
                if scope == Scope::ListItem && matches!(tag, "ol" | "ul") {
                    return true;
                }
                if scope == Scope::Button && tag == "button" {
                    return true;
                }
                false
            }
        }
    }

    fn has_in_scope(&self, tag: &str, scope: Scope) -> bool {
        for &id in self.open.iter().rev() {
            if self.node_tag_is(id, tag) {
                return true;
            }
            if self.scope_boundary(id, scope) {
                return false;
            }
        }
        false
    }

    fn has_any_in_scope(&self, tags: &[&str], scope: Scope) -> bool {
        for &id in self.open.iter().rev() {
            if let Some(tag) = self.dom.tag_name(id)
                && tags.contains(&tag)
            {
                return true;
            }
            if self.scope_boundary(id, scope) {
                return false;
            }
        }
        false
    }

    fn in_scope_node(&self, node: NodeId, scope: Scope) -> bool {
        for &id in self.open.iter().rev() {
            if id == node {
                return true;
            }
            if self.scope_boundary(id, scope) {
                return false;
            }
        }
        false
    }

    fn generate_implied_end_tags(&mut self, except: Option<&str>) {
        while let Some(top) = self.current_node() {
            let pop = match self.dom.tag_name(top) {
                Some(t) => is_implied(t) && Some(t) != except,
                None => false,
            };
            if pop {
                self.open.pop();
            } else {
                break;
            }
        }
    }

    fn pop_until_node(&mut self, node: NodeId) {
        let mut guard = 0usize;
        while let Some(top) = self.open.pop() {
            guard += 1;
            if top == node || guard > self.dom.len() + 2 {
                break;
            }
        }
    }

    fn pop_until_tag(&mut self, tag: &str) {
        let mut guard = 0usize;
        while let Some(top) = self.open.pop() {
            guard += 1;
            if self.node_tag_is(top, tag) || guard > self.dom.len() + 2 {
                break;
            }
        }
    }

    fn clear_stack_until(&mut self, tags: &[&str]) {
        while let Some(top) = self.current_node() {
            match self.dom.tag_name(top) {
                Some(t) if !tags.contains(&t) => {
                    self.open.pop();
                }
                _ => break,
            }
        }
    }

    fn clear_stack_back_to_table(&mut self) {
        self.clear_stack_until(&["table", "template", "html"]);
    }

    fn clear_stack_back_to_table_body(&mut self) {
        self.clear_stack_until(&["tbody", "tfoot", "thead", "template", "html"]);
    }

    fn clear_stack_back_to_row(&mut self) {
        self.clear_stack_until(&["tr", "template", "html"]);
    }

    fn remove_from_open(&mut self, node: NodeId) {
        if let Some(pos) = self.open.iter().position(|&n| n == node) {
            self.open.remove(pos);
        }
    }

    fn close_p(&mut self) {
        if self.has_in_scope("p", Scope::Button) {
            self.generate_implied_end_tags(Some("p"));
            self.pop_until_tag("p");
        }
    }

    fn close_cell(&mut self) {
        if self.has_in_scope("td", Scope::Table) {
            self.generate_implied_end_tags(None);
            self.pop_until_tag("td");
            self.clear_formatting_to_marker();
            self.mode = InsertionMode::InRow;
        } else if self.has_in_scope("th", Scope::Table) {
            self.generate_implied_end_tags(None);
            self.pop_until_tag("th");
            self.clear_formatting_to_marker();
            self.mode = InsertionMode::InRow;
        }
    }

    // ---- active formatting elements ----

    fn push_formatting(&mut self, id: NodeId) {
        if !self.open.contains(&id) {
            return;
        }
        // WHATWG Noah's Ark clause: keep at most 3 identical formatting elements
        // after the last marker.
        if let Some(el) = self.dom.element_data(id) {
            let tag = el.tag;
            let ns = el.namespace;
            let attr_len = el.attrs.len();
            let mut matches = 0usize;
            let mut idx = self.formatting.len();
            while idx > 0 {
                idx -= 1;
                match self.formatting[idx] {
                    Afe::Marker => break,
                    Afe::Element(existing) => {
                        if existing == id {
                            return;
                        }
                        if let (Some(a), Some(b)) =
                            (self.dom.element_data(id), self.dom.element_data(existing))
                            && b.tag == tag
                            && b.namespace == ns
                            && b.attrs.len() == attr_len
                            && a.attrs.len() == b.attrs.len()
                            && a.attrs.iter().all(|aa| {
                                b.attrs
                                    .iter()
                                    .any(|bb| aa.name == bb.name && aa.value == bb.value)
                            })
                        {
                            matches += 1;
                            if matches >= 3 {
                                self.formatting.remove(idx);
                                break;
                            }
                        }
                    }
                }
            }
        }
        self.formatting.push(Afe::Element(id));
    }

    fn clear_formatting_to_marker(&mut self) {
        while let Some(entry) = self.formatting.pop() {
            if entry == Afe::Marker {
                break;
            }
        }
    }

    fn find_formatting_after_marker(&self, tag: &str) -> Option<usize> {
        let mut idx = self.formatting.len();
        while idx > 0 {
            idx -= 1;
            match self.formatting[idx] {
                Afe::Marker => return None,
                Afe::Element(id) => {
                    if self.node_tag_is(id, tag) {
                        return Some(idx);
                    }
                }
            }
        }
        None
    }

    fn remove_formatting_tag(&mut self, tag: &str) {
        if let Some(idx) = self.find_formatting_after_marker(tag) {
            self.formatting.remove(idx);
        }
    }

    fn element_clone_data(&self, id: NodeId) -> Option<CloneData> {
        let el = self.dom.element_data(id)?;
        let tag = self.dom.resolve(el.tag).to_string();
        let attrs = el
            .attrs
            .iter()
            .map(|a| (self.dom.resolve(a.name).to_string(), a.value.clone()))
            .collect();
        Some((tag, attrs, el.namespace))
    }

    fn reconstruct_formatting(&mut self) {
        let Some(last) = self.formatting.last().copied() else {
            return;
        };
        match last {
            Afe::Marker => return,
            Afe::Element(id) if self.open.contains(&id) => return,
            _ => {}
        }
        let mut idx = self.formatting.len() - 1;
        while idx > 0 {
            idx -= 1;
            match self.formatting[idx] {
                Afe::Marker => {
                    idx += 1;
                    break;
                }
                Afe::Element(id) => {
                    if self.open.contains(&id) {
                        idx += 1;
                        break;
                    }
                }
            }
        }
        let entries: Vec<NodeId> = self.formatting[idx..]
            .iter()
            .filter_map(|e| match e {
                Afe::Element(id) => Some(*id),
                Afe::Marker => None,
            })
            .collect();
        for old in entries {
            let Some((tag, attrs, ns)) = self.element_clone_data(old) else {
                continue;
            };
            let Some(new_id) = self.insert_element_internal(&tag, &attrs, ns) else {
                break;
            };
            if !self.open.contains(&new_id) {
                break;
            }
            if let Some(pos) = self
                .formatting
                .iter()
                .rposition(|e| *e == Afe::Element(old))
            {
                self.formatting[pos] = Afe::Element(new_id);
            }
        }
    }

    fn any_other_end_tag(&mut self, tag: &str) {
        let mut idx = self.open.len();
        while idx > 0 {
            idx -= 1;
            let node = self.open[idx];
            if self.node_tag_is(node, tag) {
                self.generate_implied_end_tags(Some(tag));
                self.pop_until_node(node);
                return;
            }
            if self.is_special_node(node) {
                return;
            }
        }
    }

    fn adoption_agency(&mut self, subject: &str) {
        let Some(fe_idx) = self.find_formatting_after_marker(subject) else {
            self.any_other_end_tag(subject);
            return;
        };
        let fe = match self.formatting[fe_idx] {
            Afe::Element(id) => id,
            Afe::Marker => return,
        };
        let Some(stack_idx) = self.open.iter().position(|&n| n == fe) else {
            self.formatting.remove(fe_idx);
            return;
        };
        if !self.in_scope_node(fe, Scope::Default) {
            return;
        }
        if self.current_node() == Some(fe) {
            self.open.pop();
            self.formatting.remove(fe_idx);
            return;
        }
        let mut furthest: Option<(usize, NodeId)> = None;
        for (i, &node) in self.open.iter().enumerate().skip(stack_idx + 1) {
            if self.is_special_node(node) {
                furthest = Some((i, node));
                break;
            }
        }
        let Some((fb_idx, fb)) = furthest else {
            self.pop_until_node(fe);
            if let Some(pos) = self.formatting.iter().position(|e| *e == Afe::Element(fe)) {
                self.formatting.remove(pos);
            }
            return;
        };
        let common_ancestor = if stack_idx > 0 {
            Some(self.open[stack_idx - 1])
        } else {
            None
        };
        if let Some(ca) = common_ancestor {
            self.dom.detach(fb);
            if self.is_table_related(ca) {
                self.foster_append_node(ca, fb);
            } else {
                self.dom.append_child(ca, fb);
            }
        }
        // Remove intermediate non-special nodes between fe and fb.
        let mut i = fb_idx;
        while i > stack_idx + 1 {
            i -= 1;
            self.open.remove(i);
        }
        let clone_data = self.element_clone_data(fe);
        let new_el = clone_data
            .and_then(|(tag, attrs, ns)| self.create_element_attached(&tag, &attrs, ns, fb, None));
        if let Some(new_el) = new_el {
            let children = self.dom.child_ids(fb);
            for child in children {
                self.dom.append_child(new_el, child);
            }
            if let Some(pos) = self.formatting.iter().position(|e| *e == Afe::Element(fe)) {
                self.formatting[pos] = Afe::Element(new_el);
            }
            self.remove_from_open(fe);
            if let Some(fb_pos) = self.open.iter().position(|&n| n == fb) {
                self.open.insert(fb_pos + 1, new_el);
            } else {
                self.open.push(new_el);
            }
        } else {
            if let Some(pos) = self.formatting.iter().position(|e| *e == Afe::Element(fe)) {
                self.formatting.remove(pos);
            }
            self.remove_from_open(fe);
        }
    }

    fn foster_append_node(&mut self, ca: NodeId, node: NodeId) {
        if let Some(table) = self
            .open
            .iter()
            .rev()
            .copied()
            .find(|&n| self.node_tag_is(n, "table"))
            && let Some(parent) = self.dom.parent(table)
        {
            self.dom.insert_before(parent, node, Some(table));
            return;
        }
        self.dom.append_child(ca, node);
    }

    // ---- resource discovery ----

    fn discover(
        &mut self,
        url: &str,
        kind: ResourceType,
        rel: Option<String>,
        media: Option<String>,
    ) {
        if url.is_empty() {
            return;
        }
        self.resources.push(DiscoveredResource {
            url: url.to_string(),
            kind,
            rel,
            media,
        });
    }

    fn discover_link(&mut self, attrs: &[(String, String)]) {
        let Some(href) = attr_get(attrs, "href") else {
            return;
        };
        if href.is_empty() {
            return;
        }
        let rel_raw = attr_get(attrs, "rel").map(str::to_string);
        let media = attr_get(attrs, "media").map(str::to_string);
        let Some(rel) = rel_raw.as_deref() else {
            return;
        };
        let tokens: Vec<String> = rel
            .split_whitespace()
            .map(|t| t.to_ascii_lowercase())
            .collect();
        let has = |name: &str| tokens.iter().any(|t| t == name);
        if has("stylesheet") {
            self.discover(href, ResourceType::Stylesheet, rel_raw, media);
        } else if has("icon") || has("apple-touch-icon") {
            self.discover(href, ResourceType::Image, rel_raw, media);
        } else if has("preload") || has("modulepreload") {
            let kind = if has("style") {
                ResourceType::Stylesheet
            } else if has("script") {
                ResourceType::Script
            } else {
                ResourceType::Other
            };
            self.discover(href, kind, rel_raw, media);
        }
    }

    fn discover_img(&mut self, attrs: &[(String, String)]) {
        if let Some(src) = attr_get(attrs, "src")
            && !src.is_empty()
        {
            self.discover(src, ResourceType::Image, None, None);
            return;
        }
        if let Some(srcset) = attr_get(attrs, "srcset")
            && let Some(url) = first_srcset_url(srcset)
        {
            self.discover(url, ResourceType::Image, None, None);
        }
    }

    fn discover_source(&mut self, attrs: &[(String, String)]) {
        let kind = if self.current_is("picture") {
            ResourceType::Image
        } else {
            ResourceType::Other
        };
        if let Some(src) = attr_get(attrs, "src")
            && !src.is_empty()
        {
            self.discover(src, kind, None, None);
            return;
        }
        if let Some(srcset) = attr_get(attrs, "srcset")
            && let Some(url) = first_srcset_url(srcset)
        {
            self.discover(url, kind, None, None);
        }
    }

    fn discover_script(&mut self, attrs: &[(String, String)]) {
        if !self.opts.scripting_enabled {
            return;
        }
        if let Some(src) = attr_get(attrs, "src") {
            self.discover(src, ResourceType::Script, None, None);
        }
    }

    fn discover_iframe(&mut self, attrs: &[(String, String)]) {
        // `srcdoc` documents are generated locally; an empty `src` is not
        // fetched. Otherwise the iframe loads a nested browsing context doc.
        if attr_get(attrs, "srcdoc").is_some() {
            return;
        }
        if let Some(src) = attr_get(attrs, "src")
            && !src.is_empty()
        {
            self.discover(src, ResourceType::Frame, None, None);
        }
    }

    fn discover_frame(&mut self, attrs: &[(String, String)]) {
        if let Some(src) = attr_get(attrs, "src")
            && !src.is_empty()
        {
            self.discover(src, ResourceType::Frame, None, None);
        }
    }

    fn mode_initial(&mut self, token: &Token) -> bool {
        match token {
            Token::Characters(text) => {
                let (_, rest) = split_leading_ws(text);
                if rest.is_empty() {
                    return false;
                }
                let rest = rest.to_string();
                self.set_quirks_mode(QuirksMode::Quirks);
                self.mode = InsertionMode::BeforeHtml;
                self.pending.push_front(Token::Characters(rest));
                false
            }
            Token::Comment(text) => {
                self.append_comment(Some(self.root), text);
                false
            }
            Token::Doctype {
                name,
                public_id,
                system_id,
                force_quirks,
            } => {
                self.seen_doctype = true;
                if self.can_create() {
                    let dt = self.dom.create_doctype(name);
                    if let Some(node) = self.dom.node_mut(dt) {
                        node.owner = Some(self.root);
                    }
                    self.dom.append_child(self.root, dt);
                }
                let mode = classify_quirks(
                    name,
                    public_id.as_deref(),
                    system_id.as_deref(),
                    *force_quirks,
                );
                self.set_quirks_mode(mode);
                self.mode = InsertionMode::BeforeHtml;
                false
            }
            _ => {
                self.set_quirks_mode(QuirksMode::Quirks);
                self.mode = InsertionMode::BeforeHtml;
                true
            }
        }
    }

    fn mode_before_html(&mut self, token: &Token) -> bool {
        match token {
            Token::Characters(text) => {
                let (_, rest) = split_leading_ws(text);
                if rest.is_empty() {
                    return false;
                }
                let rest = rest.to_string();
                self.ensure_html(&[]);
                self.mode = InsertionMode::BeforeHead;
                self.pending.push_front(Token::Characters(rest));
                false
            }
            Token::Comment(text) => {
                self.append_comment(Some(self.root), text);
                false
            }
            Token::Doctype { .. } => false,
            Token::StartTag { name, attrs, .. } if name == "html" => {
                self.ensure_html(attrs);
                self.mode = InsertionMode::BeforeHead;
                false
            }
            Token::StartTag { .. } => {
                self.ensure_html(&[]);
                self.mode = InsertionMode::BeforeHead;
                true
            }
            Token::EndTag { name } if matches!(name.as_str(), "head" | "body" | "html" | "br") => {
                self.ensure_html(&[]);
                self.mode = InsertionMode::BeforeHead;
                true
            }
            Token::EndTag { .. } => false,
        }
    }

    fn mode_before_head(&mut self, token: &Token) -> bool {
        match token {
            Token::Characters(text) => {
                let (_, rest) = split_leading_ws(text);
                if rest.is_empty() {
                    return false;
                }
                let rest = rest.to_string();
                self.ensure_head();
                self.mode = InsertionMode::InHead;
                self.pending.push_front(Token::Characters(rest));
                false
            }
            Token::Comment(text) => {
                let target = self.current_node();
                self.append_comment(target, text);
                false
            }
            Token::Doctype { .. } => false,
            Token::StartTag { name, attrs, .. } if name == "html" => {
                self.in_body_rules(token);
                false
            }
            Token::StartTag { name, attrs, .. } if name == "head" => {
                self.ensure_head();
                let _ = attrs;
                self.mode = InsertionMode::InHead;
                false
            }
            Token::StartTag { .. } => {
                self.ensure_head();
                self.mode = InsertionMode::InHead;
                true
            }
            Token::EndTag { name } if matches!(name.as_str(), "head" | "body" | "html" | "br") => {
                self.ensure_head();
                self.mode = InsertionMode::InHead;
                true
            }
            Token::EndTag { .. } => false,
        }
    }

    fn mode_in_head(&mut self, token: &Token) -> bool {
        match token {
            Token::Characters(text) => {
                let (ws, rest) = split_leading_ws(text);
                if !ws.is_empty() {
                    self.insert_text(ws);
                }
                if rest.is_empty() {
                    return false;
                }
                let rest = rest.to_string();
                if self.current_is("head") {
                    self.open.pop();
                }
                self.mode = InsertionMode::AfterHead;
                self.pending.push_front(Token::Characters(rest));
                false
            }
            Token::Comment(text) => {
                let target = self.current_node();
                self.append_comment(target, text);
                false
            }
            Token::Doctype { .. } => false,
            Token::StartTag { name, attrs, .. } => match name.as_str() {
                "html" => {
                    self.in_body_rules(token);
                    false
                }
                "base" | "basefont" | "bgsound" | "link" | "meta" => {
                    if name == "link" {
                        self.discover_link(attrs);
                    }
                    self.insert_void_element(name, attrs);
                    false
                }
                "title" => {
                    let orig = self.mode;
                    let id = self.insert_html_element("title", attrs);
                    self.text_node = id;
                    self.tok.set_raw_text("title", RawKind::RcData);
                    self.original_mode = orig;
                    self.mode = InsertionMode::Text;
                    false
                }
                "noscript" => {
                    if self.opts.scripting_enabled {
                        let orig = self.mode;
                        let id = self.insert_html_element("noscript", attrs);
                        self.text_node = id;
                        self.tok.set_raw_text("noscript", RawKind::RawText);
                        self.original_mode = orig;
                        self.mode = InsertionMode::Text;
                    } else {
                        self.insert_html_element("noscript", attrs);
                        self.mode = InsertionMode::InHeadNoscript;
                    }
                    false
                }
                "noframes" if !self.opts.frames_enabled => {
                    if self.current_is("head") {
                        self.open.pop();
                    }
                    self.mode = InsertionMode::AfterHead;
                    true
                }
                "noframes" | "style" => {
                    if name == "noframes" {
                        self.frameset_ok = false;
                    }
                    let orig = self.mode;
                    let id = self.insert_html_element(name, attrs);
                    self.text_node = id;
                    self.tok.set_raw_text(name, RawKind::RawText);
                    self.original_mode = orig;
                    self.mode = InsertionMode::Text;
                    false
                }
                "script" => {
                    self.discover_script(attrs);
                    let orig = self.mode;
                    let id = self.insert_html_element("script", attrs);
                    self.text_node = id;
                    self.tok.set_raw_text("script", RawKind::ScriptData);
                    self.original_mode = orig;
                    self.mode = InsertionMode::Text;
                    false
                }
                "template" => {
                    self.insert_html_element("template", attrs);
                    self.formatting.push(Afe::Marker);
                    self.frameset_ok = false;
                    self.template_modes.push(InsertionMode::InTemplate);
                    self.mode = InsertionMode::InTemplate;
                    false
                }
                _ => {
                    if self.current_is("head") {
                        self.open.pop();
                    }
                    self.mode = InsertionMode::AfterHead;
                    true
                }
            },
            Token::EndTag { name } => match name.as_str() {
                "head" => {
                    if self.current_is("head") {
                        self.open.pop();
                    }
                    self.mode = InsertionMode::AfterHead;
                    false
                }
                "body" | "html" | "br" => {
                    if self.current_is("head") {
                        self.open.pop();
                    }
                    self.mode = InsertionMode::AfterHead;
                    true
                }
                "template" => {
                    if self.has_in_scope("template", Scope::Default) {
                        self.generate_implied_end_tags(None);
                        self.pop_until_tag("template");
                        self.clear_formatting_to_marker();
                        self.template_modes.pop();
                        self.reset_insertion_mode();
                    }
                    false
                }
                _ => false,
            },
        }
    }

    fn mode_in_head_noscript(&mut self, token: &Token) -> bool {
        match token {
            Token::Characters(text) => {
                let (ws, rest) = split_leading_ws(text);
                if !ws.is_empty() {
                    self.insert_text(ws);
                }
                if rest.is_empty() {
                    return false;
                }
                let rest = rest.to_string();
                if self.current_is("noscript") {
                    self.open.pop();
                }
                self.mode = InsertionMode::InHead;
                self.pending.push_front(Token::Characters(rest));
                false
            }
            Token::Comment(text) => {
                let target = self.current_node();
                self.append_comment(target, text);
                false
            }
            Token::Doctype { .. } => false,
            Token::StartTag { name, .. } => match name.as_str() {
                "html" => {
                    self.in_body_rules(token);
                    false
                }
                "basefont" | "bgsound" | "link" | "meta" | "style" => {
                    self.mode_in_head(token);
                    false
                }
                "noframes" if self.opts.frames_enabled => {
                    self.mode_in_head(token);
                    false
                }
                "head" | "noscript" => false,
                _ => {
                    if self.current_is("noscript") {
                        self.open.pop();
                    }
                    self.mode = InsertionMode::InHead;
                    true
                }
            },
            Token::EndTag { name } if name == "noscript" => {
                if self.current_is("noscript") {
                    self.open.pop();
                }
                self.mode = InsertionMode::InHead;
                false
            }
            Token::EndTag { name } if name == "br" => {
                if self.current_is("noscript") {
                    self.open.pop();
                }
                self.mode = InsertionMode::InHead;
                true
            }
            Token::EndTag { .. } => false,
        }
    }

    fn mode_after_head(&mut self, token: &Token) -> bool {
        match token {
            Token::Characters(text) => {
                let (ws, rest) = split_leading_ws(text);
                if !ws.is_empty() {
                    self.insert_text(ws);
                }
                if rest.is_empty() {
                    return false;
                }
                let rest = rest.to_string();
                self.implied_body();
                self.mode = InsertionMode::InBody;
                self.pending.push_front(Token::Characters(rest));
                false
            }
            Token::Comment(text) => {
                let target = self.current_node();
                self.append_comment(target, text);
                false
            }
            Token::Doctype { .. } => false,
            Token::StartTag { name, attrs, .. } => match name.as_str() {
                "html" => {
                    self.in_body_rules(token);
                    false
                }
                "body" => {
                    self.insert_html_element("body", attrs);
                    self.frameset_ok = false;
                    self.mode = InsertionMode::InBody;
                    false
                }
                "frameset" => {
                    if self.opts.frames_enabled {
                        self.insert_html_element("frameset", attrs);
                        self.frameset_ok = false;
                        self.mode = InsertionMode::InFrameset;
                    }
                    false
                }
                "noframes" if !self.opts.frames_enabled => {
                    self.implied_body();
                    self.mode = InsertionMode::InBody;
                    true
                }
                "base" | "basefont" | "bgsound" | "link" | "meta" | "noframes" | "script"
                | "style" | "template" | "title" => {
                    if let Some(head) = self.head {
                        self.open.push(head);
                        self.mode_in_head(token);
                        self.remove_from_open(head);
                    } else {
                        self.mode_in_head(token);
                    }
                    false
                }
                "head" => false,
                _ => {
                    self.implied_body();
                    self.mode = InsertionMode::InBody;
                    true
                }
            },
            Token::EndTag { name } => match name.as_str() {
                "template" => {
                    self.mode_in_head(token);
                    false
                }
                "body" | "html" | "br" => {
                    self.implied_body();
                    self.mode = InsertionMode::InBody;
                    true
                }
                _ => false,
            },
        }
    }

    fn mode_text(&mut self, token: &Token) -> bool {
        match token {
            Token::Characters(text) => {
                let mut s = text.as_str();
                if self.skip_next_newline {
                    self.skip_next_newline = false;
                    if let Some(rest) = s.strip_prefix('\n') {
                        s = rest;
                    }
                }
                if !s.is_empty() {
                    self.insert_text(s);
                }
                false
            }
            Token::EndTag { .. } => {
                if let Some(node) = self.text_node
                    && self.open.last() == Some(&node)
                {
                    self.open.pop();
                }
                self.text_node = None;
                self.mode = self.original_mode;
                false
            }
            _ => false,
        }
    }

    fn foreign_context(&self) -> Option<Namespace> {
        let cur = self.current_node()?;
        let el = self.dom.element_data(cur)?;
        if el.namespace == Namespace::Html {
            return None;
        }
        let tag = self.dom.resolve(el.tag);
        if el.namespace == Namespace::Svg && matches!(tag, "foreignObject" | "desc" | "title") {
            return None;
        }
        if el.namespace == Namespace::MathMl && matches!(tag, "mi" | "mo" | "mn" | "ms" | "mtext") {
            return None;
        }
        if el.namespace == Namespace::MathMl
            && tag == "annotation-xml"
            && let Some(enc) = self.dom.get_attribute(cur, "encoding")
        {
            let lower = enc.to_ascii_lowercase();
            if lower == "text/html" || lower == "application/xhtml+xml" {
                return None;
            }
        }
        Some(el.namespace)
    }

    fn close_list_item(&mut self, targets: &[&str]) {
        let mut idx = self.open.len();
        while idx > 0 {
            idx -= 1;
            let node = self.open[idx];
            let matched = match self.dom.tag_name(node) {
                Some(tag) => {
                    if targets.contains(&tag) {
                        Some(tag.to_string())
                    } else {
                        None
                    }
                }
                None => None,
            };
            if let Some(tag) = matched {
                self.generate_implied_end_tags(Some(&tag));
                self.pop_until_node(node);
                return;
            }
            if self.is_special_node(node)
                && !self.node_tag_is(node, "address")
                && !self.node_tag_is(node, "div")
                && !self.node_tag_is(node, "p")
            {
                return;
            }
        }
    }

    fn mode_in_body(&mut self, token: &Token) -> bool {
        match token {
            Token::Characters(text) => {
                let mut s = text.as_str();
                if self.skip_next_newline {
                    self.skip_next_newline = false;
                    if let Some(rest) = s.strip_prefix('\n') {
                        s = rest;
                    }
                }
                if !s.trim().is_empty() {
                    self.frameset_ok = false;
                }
                if !s.is_empty() {
                    self.reconstruct_formatting();
                    self.insert_text(s);
                }
                false
            }
            Token::Comment(text) => {
                let target = self.current_node();
                self.append_comment(target, text);
                false
            }
            Token::Doctype { .. } => false,
            Token::StartTag {
                name,
                attrs,
                self_closing,
            } => self.in_body_start_tag(name, attrs, *self_closing),
            Token::EndTag { name } => self.in_body_end_tag(name),
        }
    }

    fn in_body_start_tag(
        &mut self,
        name: &str,
        attrs: &[(String, String)],
        self_closing: bool,
    ) -> bool {
        match name {
            "html" => {
                if let Some(&first) = self.open.first()
                    && self.node_tag_is(first, "html")
                {
                    self.merge_attributes(first, attrs);
                }
                false
            }
            "base" | "basefont" | "bgsound" | "link" | "meta" | "script" | "style" | "template"
            | "title" => {
                let tok = Token::StartTag {
                    name: name.to_string(),
                    attrs: attrs.to_vec(),
                    self_closing,
                };
                self.mode_in_head(&tok);
                false
            }
            "noframes" => {
                if self.opts.frames_enabled {
                    let tok = Token::StartTag {
                        name: name.to_string(),
                        attrs: attrs.to_vec(),
                        self_closing,
                    };
                    self.mode_in_head(&tok);
                } else {
                    self.reconstruct_formatting();
                    self.insert_html_element("noframes", attrs);
                    self.frameset_ok = false;
                }
                false
            }
            "body" => {
                if self.template_modes.is_empty()
                    && let Some(body) = self
                        .open
                        .iter()
                        .copied()
                        .find(|&n| self.node_tag_is(n, "body"))
                {
                    self.frameset_ok = false;
                    self.merge_attributes(body, attrs);
                }
                false
            }
            "frameset" => {
                if self.opts.frames_enabled
                    && self.frameset_ok
                    && self.template_modes.is_empty()
                    && self.open.len() >= 2
                    && self.node_tag_is(self.open[1], "body")
                {
                    let body = self.open[1];
                    if let Some(parent) = self.dom.parent(body) {
                        self.dom.remove_child(parent, body);
                    }
                    self.open.truncate(1);
                    self.insert_html_element("frameset", attrs);
                    self.mode = InsertionMode::InFrameset;
                }
                false
            }
            "frame" => false,
            "head" => false,
            "address" | "article" | "aside" | "blockquote" | "center" | "details" | "dialog"
            | "dir" | "div" | "dl" | "fieldset" | "figcaption" | "figure" | "footer" | "header"
            | "hgroup" | "main" | "menu" | "nav" | "ol" | "p" | "section" | "summary" | "ul" => {
                if P_CLOSERS.contains(&name) {
                    self.close_p();
                }
                self.insert_html_element(name, attrs);
                false
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.close_p();
                if let Some(top) = self.current_node() {
                    let is_heading = self
                        .dom
                        .tag_name(top)
                        .is_some_and(|t| HEADINGS.contains(&t));
                    if is_heading {
                        self.open.pop();
                    }
                }
                self.insert_html_element(name, attrs);
                false
            }
            "pre" | "listing" => {
                self.close_p();
                self.insert_html_element(name, attrs);
                self.skip_next_newline = true;
                self.frameset_ok = false;
                false
            }
            "form" => {
                let has_template = !self.template_modes.is_empty();
                if self.form.is_some() && !has_template {
                    return false;
                }
                self.close_p();
                let id = self.insert_html_element("form", attrs);
                if !has_template {
                    self.form = id;
                }
                false
            }
            "li" => {
                self.frameset_ok = false;
                self.close_list_item(&["li"]);
                self.close_p();
                self.insert_html_element("li", attrs);
                false
            }
            "dd" | "dt" => {
                self.frameset_ok = false;
                self.close_list_item(&["dd", "dt"]);
                self.close_p();
                self.insert_html_element(name, attrs);
                false
            }
            "plaintext" => {
                self.close_p();
                let id = self.insert_html_element("plaintext", attrs);
                self.text_node = id;
                self.original_mode = self.mode;
                self.tok.set_raw_text("plaintext", RawKind::PlainText);
                self.mode = InsertionMode::Text;
                false
            }
            "button" => {
                if self.has_in_scope("button", Scope::Default) {
                    self.generate_implied_end_tags(None);
                    self.pop_until_tag("button");
                }
                self.reconstruct_formatting();
                self.insert_html_element("button", attrs);
                self.frameset_ok = false;
                false
            }
            "a" => {
                if self.find_formatting_after_marker("a").is_some() {
                    self.adoption_agency("a");
                    self.remove_formatting_tag("a");
                    if let Some(a_id) = self
                        .open
                        .iter()
                        .copied()
                        .find(|&n| self.node_tag_is(n, "a"))
                    {
                        self.remove_from_open(a_id);
                    }
                }
                self.reconstruct_formatting();
                if let Some(id) = self.insert_html_element("a", attrs) {
                    self.push_formatting(id);
                }
                false
            }
            "b" | "big" | "code" | "em" | "font" | "i" | "s" | "small" | "strike" | "strong"
            | "tt" | "u" => {
                self.reconstruct_formatting();
                if let Some(id) = self.insert_html_element(name, attrs) {
                    self.push_formatting(id);
                }
                false
            }
            "nobr" => {
                self.reconstruct_formatting();
                if self.has_in_scope("nobr", Scope::Default) {
                    self.adoption_agency("nobr");
                    self.reconstruct_formatting();
                }
                if let Some(id) = self.insert_html_element("nobr", attrs) {
                    self.push_formatting(id);
                }
                false
            }
            "applet" | "marquee" | "object" => {
                self.reconstruct_formatting();
                self.insert_html_element(name, attrs);
                self.formatting.push(Afe::Marker);
                self.frameset_ok = false;
                false
            }
            "table" => {
                if self.quirks_mode() != QuirksMode::Quirks && self.has_in_scope("p", Scope::Button)
                {
                    self.close_p();
                }
                self.insert_html_element("table", attrs);
                self.frameset_ok = false;
                self.mode = InsertionMode::InTable;
                false
            }
            "area" | "br" | "embed" | "img" | "keygen" | "wbr" => {
                self.reconstruct_formatting();
                if name == "img" {
                    self.discover_img(attrs);
                }
                self.insert_void_element(name, attrs);
                self.frameset_ok = false;
                false
            }
            "image" => {
                self.reconstruct_formatting();
                self.discover_img(attrs);
                self.insert_void_element("img", attrs);
                self.frameset_ok = false;
                false
            }
            "input" => {
                let hidden =
                    attr_get(attrs, "type").is_some_and(|t| t.eq_ignore_ascii_case("hidden"));
                self.reconstruct_formatting();
                if attr_get(attrs, "type").is_some_and(|t| t.eq_ignore_ascii_case("image"))
                    && let Some(src) = attr_get(attrs, "src")
                {
                    self.discover(src, ResourceType::Image, None, None);
                }
                self.insert_void_element("input", attrs);
                if !hidden {
                    self.frameset_ok = false;
                }
                false
            }
            "param" | "source" | "track" => {
                if name == "source" {
                    self.discover_source(attrs);
                }
                self.insert_void_element(name, attrs);
                false
            }
            "hr" => {
                self.close_p();
                self.insert_void_element("hr", attrs);
                self.frameset_ok = false;
                false
            }
            "textarea" => {
                let id = self.insert_html_element("textarea", attrs);
                self.text_node = id;
                self.skip_next_newline = true;
                self.original_mode = self.mode;
                self.tok.set_raw_text("textarea", RawKind::RcData);
                self.mode = InsertionMode::Text;
                self.frameset_ok = false;
                false
            }
            "xmp" => {
                self.close_p();
                self.reconstruct_formatting();
                self.frameset_ok = false;
                let id = self.insert_html_element("xmp", attrs);
                self.text_node = id;
                self.original_mode = self.mode;
                self.tok.set_raw_text("xmp", RawKind::RawText);
                self.mode = InsertionMode::Text;
                false
            }
            "iframe" => {
                self.frameset_ok = false;
                self.discover_iframe(attrs);
                let id = self.insert_html_element("iframe", attrs);
                self.text_node = id;
                self.original_mode = self.mode;
                self.tok.set_raw_text("iframe", RawKind::RawText);
                self.mode = InsertionMode::Text;
                false
            }
            "noembed" => {
                let id = self.insert_html_element("noembed", attrs);
                self.text_node = id;
                self.original_mode = self.mode;
                self.tok.set_raw_text("noembed", RawKind::RawText);
                self.mode = InsertionMode::Text;
                false
            }
            "noscript" => {
                if self.opts.scripting_enabled {
                    let id = self.insert_html_element("noscript", attrs);
                    self.text_node = id;
                    self.original_mode = self.mode;
                    self.tok.set_raw_text("noscript", RawKind::RawText);
                    self.mode = InsertionMode::Text;
                } else {
                    self.reconstruct_formatting();
                    self.insert_html_element("noscript", attrs);
                }
                false
            }
            "select" => {
                self.reconstruct_formatting();
                self.insert_html_element("select", attrs);
                self.frameset_ok = false;
                self.mode = match self.mode {
                    InsertionMode::InTable
                    | InsertionMode::InCaption
                    | InsertionMode::InTableBody
                    | InsertionMode::InRow
                    | InsertionMode::InCell => InsertionMode::InSelectInTable,
                    _ => InsertionMode::InSelect,
                };
                false
            }
            "optgroup" | "option" => {
                if self.current_is("option") {
                    self.open.pop();
                }
                self.reconstruct_formatting();
                self.insert_html_element(name, attrs);
                false
            }
            "rb" | "rtc" => {
                if self.has_in_scope("ruby", Scope::Default) {
                    self.generate_implied_end_tags(None);
                }
                self.insert_html_element(name, attrs);
                false
            }
            "rp" | "rt" => {
                if self.has_in_scope("ruby", Scope::Default) {
                    self.generate_implied_end_tags(Some("rtc"));
                }
                self.insert_html_element(name, attrs);
                false
            }
            "math" => {
                self.reconstruct_formatting();
                let id = self.insert_foreign_element("math", attrs, Namespace::MathMl);
                if self_closing
                    && let Some(id) = id
                    && self.open.last() == Some(&id)
                {
                    self.open.pop();
                }
                false
            }
            "svg" => {
                self.reconstruct_formatting();
                let id = self.insert_foreign_element("svg", attrs, Namespace::Svg);
                if self_closing
                    && let Some(id) = id
                    && self.open.last() == Some(&id)
                {
                    self.open.pop();
                }
                false
            }
            _ => {
                if let Some(ns) = self.foreign_context() {
                    let breakout = BREAKOUT.contains(&name)
                        || (name == "font"
                            && ["color", "face", "size"]
                                .iter()
                                .any(|a| attr_get(attrs, a).is_some()));
                    if breakout {
                        while self.foreign_context().is_some() {
                            self.open.pop();
                        }
                        return true;
                    }
                    let id = self.insert_foreign_element(name, attrs, ns);
                    if self_closing
                        && let Some(id) = id
                        && self.open.last() == Some(&id)
                    {
                        self.open.pop();
                    }
                    return false;
                }
                self.reconstruct_formatting();
                self.insert_html_element(name, attrs);
                false
            }
        }
    }

    fn pop_until_any(&mut self, tags: &[&str]) {
        let mut guard = 0usize;
        while let Some(top) = self.open.pop() {
            guard += 1;
            let hit = self.dom.tag_name(top).is_some_and(|t| tags.contains(&t));
            if hit || guard > self.dom.len() + 2 {
                break;
            }
        }
    }

    fn try_foreign_end(&mut self, name: &str) -> Option<bool> {
        let cur = self.current_node()?;
        let cur_is_foreign = self
            .dom
            .element_data(cur)
            .is_some_and(|el| el.namespace != Namespace::Html);
        if !cur_is_foreign {
            return None;
        }
        let mut idx = self.open.len();
        while idx > 0 {
            idx -= 1;
            let node = self.open[idx];
            let Some(el) = self.dom.element_data(node) else {
                break;
            };
            let matched = self.dom.resolve(el.tag).eq_ignore_ascii_case(name);
            let is_html = el.namespace == Namespace::Html;
            if matched {
                self.open.truncate(idx);
                return Some(false);
            }
            if is_html {
                return None;
            }
        }
        None
    }

    fn in_body_end_tag(&mut self, name: &str) -> bool {
        if let Some(handled) = self.try_foreign_end(name) {
            return handled;
        }
        match name {
            "template" => {
                let tok = Token::EndTag {
                    name: "template".to_string(),
                };
                self.mode_in_head(&tok);
                false
            }
            "body" => {
                if self.has_in_scope("body", Scope::Default) {
                    self.mode = InsertionMode::AfterBody;
                }
                false
            }
            "html" => {
                if self.has_in_scope("body", Scope::Default) {
                    self.mode = InsertionMode::AfterBody;
                    return true;
                }
                false
            }
            n if HEADINGS_END.contains(&n) => {
                if self.has_in_scope(n, Scope::Default) {
                    self.generate_implied_end_tags(None);
                    self.pop_until_tag(n);
                }
                false
            }
            "form" => {
                if self.template_modes.is_empty() {
                    if let Some(node) = self.form.take()
                        && self.in_scope_node(node, Scope::Default)
                    {
                        self.generate_implied_end_tags(None);
                        self.remove_from_open(node);
                    }
                } else if self.has_in_scope("form", Scope::Default) {
                    self.generate_implied_end_tags(None);
                    self.pop_until_tag("form");
                }
                false
            }
            "p" => {
                if !self.has_in_scope("p", Scope::Button) {
                    self.insert_html_element("p", &[]);
                }
                self.generate_implied_end_tags(Some("p"));
                self.pop_until_tag("p");
                false
            }
            "li" => {
                if self.has_in_scope("li", Scope::ListItem) {
                    self.generate_implied_end_tags(Some("li"));
                    self.pop_until_tag("li");
                }
                false
            }
            "dd" | "dt" => {
                if self.has_in_scope(name, Scope::Default) {
                    self.generate_implied_end_tags(Some(name));
                    self.pop_until_tag(name);
                }
                false
            }
            n if HEADINGS.contains(&n) => {
                if self.has_any_in_scope(HEADINGS, Scope::Default) {
                    self.generate_implied_end_tags(None);
                    self.pop_until_any(HEADINGS);
                }
                false
            }
            n if is_formatting(n) => {
                self.adoption_agency(n);
                false
            }
            "applet" | "marquee" | "object" => {
                if self.has_in_scope(name, Scope::Default) {
                    self.generate_implied_end_tags(None);
                    self.pop_until_tag(name);
                    self.clear_formatting_to_marker();
                }
                false
            }
            "br" => {
                self.reconstruct_formatting();
                self.insert_void_element("br", &[]);
                self.frameset_ok = false;
                false
            }
            _ => {
                self.any_other_end_tag(name);
                false
            }
        }
    }

    fn flush_table_text(&mut self) {
        let text = std::mem::take(&mut self.pending_table_text);
        if text.is_empty() {
            return;
        }
        let all_ws = text.chars().all(|c| c.is_ascii_whitespace());
        let old = self.foster;
        self.foster = !all_ws;
        self.insert_text(&text);
        self.foster = old;
    }

    fn mode_in_table(&mut self, token: &Token) -> bool {
        match token {
            Token::Characters(text) => {
                let table_target = self.current_node().is_some_and(|c| {
                    self.dom
                        .tag_name(c)
                        .is_some_and(|t| matches!(t, "table" | "tbody" | "tfoot" | "thead" | "tr"))
                });
                if table_target {
                    if !text.is_empty() {
                        self.table_text_mode = self.mode;
                        self.pending_table_text.push_str(text);
                        self.mode = InsertionMode::InTableText;
                    }
                    false
                } else {
                    let old = self.foster;
                    self.foster = true;
                    let res = self.in_body_rules(token);
                    self.foster = old;
                    res
                }
            }
            Token::Comment(text) => {
                let target = self.current_node();
                self.append_comment(target, text);
                false
            }
            Token::Doctype { .. } => false,
            Token::StartTag {
                name,
                attrs,
                self_closing,
            } => match name.as_str() {
                "caption" => {
                    self.clear_stack_back_to_table();
                    self.insert_html_element("caption", attrs);
                    self.formatting.push(Afe::Marker);
                    self.mode = InsertionMode::InCaption;
                    false
                }
                "colgroup" => {
                    self.clear_stack_back_to_table();
                    self.insert_html_element("colgroup", attrs);
                    self.mode = InsertionMode::InColumnGroup;
                    false
                }
                "col" => {
                    self.clear_stack_back_to_table();
                    self.insert_html_element("colgroup", &[]);
                    self.mode = InsertionMode::InColumnGroup;
                    true
                }
                "tbody" | "tfoot" | "thead" => {
                    self.clear_stack_back_to_table();
                    self.insert_html_element(name, attrs);
                    self.mode = InsertionMode::InTableBody;
                    false
                }
                "td" | "th" | "tr" => {
                    self.clear_stack_back_to_table();
                    self.insert_html_element("tbody", &[]);
                    self.mode = InsertionMode::InTableBody;
                    true
                }
                "table" => {
                    if self.has_in_scope("table", Scope::Table) {
                        self.pop_until_tag("table");
                        self.reset_insertion_mode();
                        return true;
                    }
                    false
                }
                "style" | "script" | "template" => {
                    let tok = Token::StartTag {
                        name: name.clone(),
                        attrs: attrs.clone(),
                        self_closing: *self_closing,
                    };
                    self.mode_in_head(&tok);
                    false
                }
                "input" => {
                    if attr_get(attrs, "type").is_some_and(|t| t.eq_ignore_ascii_case("hidden")) {
                        self.insert_void_element("input", attrs);
                        false
                    } else {
                        let old = self.foster;
                        self.foster = true;
                        let res = self.in_body_start_tag(name, attrs, *self_closing);
                        self.foster = old;
                        res
                    }
                }
                "form" => {
                    if self.form.is_none()
                        && self.template_modes.is_empty()
                        && let Some(id) = self.insert_html_element("form", attrs)
                    {
                        self.form = Some(id);
                        self.remove_from_open(id);
                    }
                    false
                }
                _ => {
                    let old = self.foster;
                    self.foster = true;
                    let res = self.in_body_start_tag(name, attrs, *self_closing);
                    self.foster = old;
                    res
                }
            },
            Token::EndTag { name } => match name.as_str() {
                "table" => {
                    if self.has_in_scope("table", Scope::Table) {
                        self.pop_until_tag("table");
                        self.reset_insertion_mode();
                    }
                    false
                }
                "body" | "caption" | "col" | "colgroup" | "html" | "tbody" | "td" | "tfoot"
                | "th" | "thead" | "tr" => false,
                "template" => {
                    let tok = Token::EndTag {
                        name: "template".to_string(),
                    };
                    self.mode_in_head(&tok);
                    false
                }
                _ => {
                    let old = self.foster;
                    self.foster = true;
                    let res = self.in_body_end_tag(name);
                    self.foster = old;
                    res
                }
            },
        }
    }

    fn mode_in_table_text(&mut self, token: &Token) -> bool {
        match token {
            Token::Characters(text) => {
                self.pending_table_text.push_str(text);
                false
            }
            _ => {
                self.flush_table_text();
                self.mode = self.table_text_mode;
                true
            }
        }
    }

    fn mode_in_caption(&mut self, token: &Token) -> bool {
        match token {
            Token::EndTag { name } if name == "caption" => {
                if self.has_in_scope("caption", Scope::Table) {
                    self.generate_implied_end_tags(None);
                    self.pop_until_tag("caption");
                    self.clear_formatting_to_marker();
                    self.mode = InsertionMode::InTable;
                }
                false
            }
            Token::StartTag { name, .. }
                if matches!(
                    name.as_str(),
                    "caption"
                        | "col"
                        | "colgroup"
                        | "tbody"
                        | "td"
                        | "tfoot"
                        | "th"
                        | "thead"
                        | "tr"
                ) =>
            {
                if self.has_in_scope("caption", Scope::Table) {
                    self.generate_implied_end_tags(None);
                    self.pop_until_tag("caption");
                    self.clear_formatting_to_marker();
                    self.mode = InsertionMode::InTable;
                    return true;
                }
                false
            }
            Token::EndTag { name } if name == "table" => {
                if self.has_in_scope("caption", Scope::Table) {
                    self.generate_implied_end_tags(None);
                    self.pop_until_tag("caption");
                    self.clear_formatting_to_marker();
                    self.mode = InsertionMode::InTable;
                    return true;
                }
                false
            }
            Token::EndTag { name }
                if matches!(
                    name.as_str(),
                    "body"
                        | "col"
                        | "colgroup"
                        | "html"
                        | "tbody"
                        | "td"
                        | "tfoot"
                        | "th"
                        | "thead"
                        | "tr"
                ) =>
            {
                false
            }
            _ => self.mode_in_body(token),
        }
    }

    fn mode_in_column_group(&mut self, token: &Token) -> bool {
        match token {
            Token::Characters(text) => {
                let (ws, rest) = split_leading_ws(text);
                if !ws.is_empty() {
                    self.insert_text(ws);
                }
                if rest.is_empty() {
                    return false;
                }
                let rest = rest.to_string();
                if self.current_is("colgroup") {
                    self.open.pop();
                }
                self.mode = InsertionMode::InTable;
                self.pending.push_front(Token::Characters(rest));
                false
            }
            Token::Comment(text) => {
                let target = self.current_node();
                self.append_comment(target, text);
                false
            }
            Token::Doctype { .. } => false,
            Token::StartTag { name, attrs, .. } => match name.as_str() {
                "html" => {
                    self.in_body_rules(token);
                    false
                }
                "col" => {
                    self.insert_void_element("col", attrs);
                    false
                }
                "template" => {
                    self.mode_in_head(token);
                    false
                }
                _ => {
                    if self.current_is("colgroup") {
                        self.open.pop();
                    }
                    self.mode = InsertionMode::InTable;
                    true
                }
            },
            Token::EndTag { name } => match name.as_str() {
                "colgroup" => {
                    if self.current_is("colgroup") {
                        self.open.pop();
                        self.mode = InsertionMode::InTable;
                    }
                    false
                }
                "col" => false,
                "template" => {
                    self.mode_in_head(token);
                    false
                }
                _ => {
                    if self.current_is("colgroup") {
                        self.open.pop();
                        self.mode = InsertionMode::InTable;
                        return true;
                    }
                    false
                }
            },
        }
    }

    fn mode_in_table_body(&mut self, token: &Token) -> bool {
        match token {
            Token::StartTag { name, attrs, .. } => match name.as_str() {
                "tr" => {
                    self.clear_stack_back_to_table_body();
                    self.insert_html_element("tr", attrs);
                    self.mode = InsertionMode::InRow;
                    false
                }
                "th" | "td" => {
                    self.clear_stack_back_to_table_body();
                    self.insert_html_element("tr", &[]);
                    self.mode = InsertionMode::InRow;
                    true
                }
                "caption" | "col" | "colgroup" | "tbody" | "tfoot" | "thead" => {
                    if self.has_any_in_scope(&["tbody", "tfoot", "thead"], Scope::Table) {
                        self.clear_stack_back_to_table_body();
                        self.pop_until_any(&["tbody", "tfoot", "thead"]);
                        self.mode = InsertionMode::InTable;
                        return true;
                    }
                    false
                }
                _ => self.mode_in_table(token),
            },
            Token::EndTag { name } => match name.as_str() {
                "tbody" | "tfoot" | "thead" => {
                    if self.has_in_scope(name, Scope::Table) {
                        self.clear_stack_back_to_table_body();
                        self.pop_until_tag(name);
                        self.mode = InsertionMode::InTable;
                    }
                    false
                }
                "table" => {
                    if self.has_any_in_scope(&["tbody", "tfoot", "thead"], Scope::Table) {
                        self.clear_stack_back_to_table_body();
                        self.pop_until_any(&["tbody", "tfoot", "thead"]);
                        self.mode = InsertionMode::InTable;
                        return true;
                    }
                    false
                }
                "body" | "caption" | "col" | "colgroup" | "html" | "td" | "th" | "tr" => false,
                _ => self.mode_in_table(token),
            },
            _ => self.mode_in_table(token),
        }
    }

    fn mode_in_row(&mut self, token: &Token) -> bool {
        match token {
            Token::StartTag { name, attrs, .. } => match name.as_str() {
                "th" | "td" => {
                    self.clear_stack_back_to_row();
                    self.insert_html_element(name, attrs);
                    self.mode = InsertionMode::InCell;
                    self.formatting.push(Afe::Marker);
                    false
                }
                "caption" | "col" | "colgroup" | "tbody" | "tfoot" | "thead" | "tr" => {
                    if self.has_in_scope("tr", Scope::Table) {
                        self.clear_stack_back_to_row();
                        self.pop_until_tag("tr");
                        self.mode = InsertionMode::InTableBody;
                        return true;
                    }
                    false
                }
                _ => self.mode_in_table(token),
            },
            Token::EndTag { name } => match name.as_str() {
                "tr" => {
                    if self.has_in_scope("tr", Scope::Table) {
                        self.clear_stack_back_to_row();
                        self.pop_until_tag("tr");
                        self.mode = InsertionMode::InTableBody;
                    }
                    false
                }
                "table" => {
                    if self.has_in_scope("tr", Scope::Table) {
                        self.clear_stack_back_to_row();
                        self.pop_until_tag("tr");
                        self.mode = InsertionMode::InTableBody;
                        return true;
                    }
                    false
                }
                "tbody" | "tfoot" | "thead" => {
                    if self.has_in_scope(name, Scope::Table) {
                        if !self.has_in_scope("tr", Scope::Table) {
                            return false;
                        }
                        self.clear_stack_back_to_row();
                        self.pop_until_tag("tr");
                        self.mode = InsertionMode::InTableBody;
                        return true;
                    }
                    false
                }
                "body" | "caption" | "col" | "colgroup" | "html" | "td" | "th" => false,
                _ => self.mode_in_table(token),
            },
            _ => self.mode_in_table(token),
        }
    }

    fn mode_in_cell(&mut self, token: &Token) -> bool {
        match token {
            Token::EndTag { name } if name == "td" || name == "th" => {
                if self.has_in_scope(name, Scope::Table) {
                    self.generate_implied_end_tags(None);
                    self.pop_until_tag(name);
                    self.clear_formatting_to_marker();
                    self.mode = InsertionMode::InRow;
                }
                false
            }
            Token::StartTag { name, .. }
                if matches!(
                    name.as_str(),
                    "caption"
                        | "col"
                        | "colgroup"
                        | "tbody"
                        | "td"
                        | "tfoot"
                        | "th"
                        | "thead"
                        | "tr"
                ) =>
            {
                if self.has_any_in_scope(&["td", "th"], Scope::Table) {
                    self.close_cell();
                    return true;
                }
                false
            }
            Token::EndTag { name }
                if matches!(name.as_str(), "table" | "tbody" | "tfoot" | "thead" | "tr") =>
            {
                if self.has_in_scope(name, Scope::Table) {
                    self.close_cell();
                    return true;
                }
                false
            }
            Token::EndTag { name }
                if matches!(
                    name.as_str(),
                    "body" | "caption" | "col" | "colgroup" | "html"
                ) =>
            {
                false
            }
            _ => self.mode_in_body(token),
        }
    }

    fn in_body_rules(&mut self, token: &Token) -> bool {
        self.mode_in_body(token)
    }

    fn mode_in_select(&mut self, token: &Token) -> bool {
        match token {
            Token::Characters(text) => {
                self.insert_text(text);
                false
            }
            Token::Comment(text) => {
                let target = self.current_node();
                self.append_comment(target, text);
                false
            }
            Token::Doctype { .. } => false,
            Token::StartTag { name, attrs, .. } => match name.as_str() {
                "html" => {
                    self.in_body_rules(token);
                    false
                }
                "option" => {
                    if self.current_is("option") {
                        self.open.pop();
                    }
                    self.insert_html_element("option", attrs);
                    false
                }
                "optgroup" => {
                    if self.current_is("option") {
                        self.open.pop();
                    }
                    if self.current_is("optgroup") {
                        self.open.pop();
                    }
                    self.insert_html_element("optgroup", attrs);
                    false
                }
                "hr" => {
                    if self.current_is("option") {
                        self.open.pop();
                    }
                    if self.current_is("optgroup") {
                        self.open.pop();
                    }
                    self.insert_void_element("hr", attrs);
                    false
                }
                "select" => {
                    if self.has_in_scope("select", Scope::Select) {
                        self.pop_until_tag("select");
                        self.reset_insertion_mode();
                    }
                    false
                }
                "input" | "keygen" | "textarea" => {
                    if self.has_in_scope("select", Scope::Select) {
                        self.pop_until_tag("select");
                        self.reset_insertion_mode();
                        return true;
                    }
                    false
                }
                "script" | "template" => {
                    self.mode_in_head(token);
                    false
                }
                _ => false,
            },
            Token::EndTag { name } => match name.as_str() {
                "optgroup" => {
                    if self.current_is("option") && self.open.len() >= 2 {
                        let prev = self.open[self.open.len() - 2];
                        if self.node_tag_is(prev, "optgroup") {
                            self.open.pop();
                        }
                    }
                    if self.current_is("optgroup") {
                        self.open.pop();
                    }
                    false
                }
                "option" => {
                    if self.current_is("option") {
                        self.open.pop();
                    }
                    false
                }
                "select" => {
                    if self.has_in_scope("select", Scope::Select) {
                        self.pop_until_tag("select");
                        self.reset_insertion_mode();
                    }
                    false
                }
                "template" => {
                    self.mode_in_head(token);
                    false
                }
                _ => false,
            },
        }
    }

    fn mode_in_select_in_table(&mut self, token: &Token) -> bool {
        match token {
            Token::StartTag { name, .. }
                if matches!(
                    name.as_str(),
                    "caption" | "table" | "tbody" | "tfoot" | "thead" | "tr" | "td" | "th"
                ) =>
            {
                if self.has_in_scope("select", Scope::Select) {
                    self.pop_until_tag("select");
                    self.reset_insertion_mode();
                    return true;
                }
                false
            }
            Token::EndTag { name }
                if matches!(
                    name.as_str(),
                    "caption" | "table" | "tbody" | "tfoot" | "thead" | "tr" | "td" | "th"
                ) =>
            {
                if self.has_in_scope(name, Scope::Table) {
                    if self.has_in_scope("select", Scope::Select) {
                        self.pop_until_tag("select");
                        self.reset_insertion_mode();
                    }
                    return true;
                }
                false
            }
            _ => self.mode_in_select(token),
        }
    }

    fn pop_template_mode(&mut self, mode: InsertionMode) {
        self.template_modes.pop();
        self.template_modes.push(mode);
    }

    fn mode_in_template(&mut self, token: &Token) -> bool {
        match token {
            Token::StartTag { name, .. } => match name.as_str() {
                "base" | "basefont" | "bgsound" | "link" | "meta" | "script" | "style"
                | "template" | "title" => {
                    self.mode_in_head(token);
                    false
                }
                "noframes" if self.opts.frames_enabled => {
                    self.mode_in_head(token);
                    false
                }
                "caption" | "colgroup" | "tbody" | "tfoot" | "thead" => {
                    self.pop_template_mode(InsertionMode::InTable);
                    self.mode = InsertionMode::InTable;
                    true
                }
                "col" => {
                    self.pop_template_mode(InsertionMode::InColumnGroup);
                    self.mode = InsertionMode::InColumnGroup;
                    true
                }
                "tr" => {
                    self.pop_template_mode(InsertionMode::InTableBody);
                    self.mode = InsertionMode::InTableBody;
                    true
                }
                "td" | "th" => {
                    self.pop_template_mode(InsertionMode::InRow);
                    self.mode = InsertionMode::InRow;
                    true
                }
                _ => {
                    self.pop_template_mode(InsertionMode::InBody);
                    self.mode = InsertionMode::InBody;
                    true
                }
            },
            Token::EndTag { name } if name == "template" => {
                self.mode_in_head(token);
                false
            }
            Token::EndTag { .. } => false,
            _ => self.mode_in_body(token),
        }
    }

    fn mode_after_body(&mut self, token: &Token) -> bool {
        match token {
            Token::Characters(text) => {
                let (ws, rest) = split_leading_ws(text);
                if !ws.is_empty() {
                    self.reconstruct_formatting();
                    self.insert_text(ws);
                }
                if rest.is_empty() {
                    return false;
                }
                let rest = rest.to_string();
                self.mode = InsertionMode::InBody;
                self.pending.push_front(Token::Characters(rest));
                false
            }
            Token::Comment(text) => {
                let target = self.open.first().copied().unwrap_or(self.root);
                self.append_comment(Some(target), text);
                false
            }
            Token::Doctype { .. } => false,
            Token::StartTag { name, .. } if name == "html" => {
                self.in_body_rules(token);
                false
            }
            Token::EndTag { name } if name == "html" => {
                self.mode = InsertionMode::AfterAfterBody;
                false
            }
            _ => {
                self.mode = InsertionMode::InBody;
                true
            }
        }
    }

    fn mode_after_after_body(&mut self, token: &Token) -> bool {
        match token {
            Token::Comment(text) => {
                self.append_comment(Some(self.root), text);
                false
            }
            Token::Doctype { .. } => false,
            Token::Characters(text) if text.chars().all(|c| c.is_ascii_whitespace()) => {
                self.mode_in_body(token)
            }
            Token::StartTag { name, .. } if name == "html" => {
                self.in_body_rules(token);
                false
            }
            _ => {
                self.mode = InsertionMode::InBody;
                true
            }
        }
    }

    fn mode_in_frameset(&mut self, token: &Token) -> bool {
        match token {
            Token::Characters(text) => {
                let (ws, _) = split_leading_ws(text);
                if !ws.is_empty() {
                    self.insert_text(ws);
                }
                false
            }
            Token::Comment(text) => {
                let target = self.current_node();
                self.append_comment(target, text);
                false
            }
            Token::Doctype { .. } => false,
            Token::StartTag { name, attrs, .. } => match name.as_str() {
                "html" => {
                    self.in_body_rules(token);
                    false
                }
                "frameset" => {
                    self.insert_html_element("frameset", attrs);
                    false
                }
                "frame" => {
                    self.discover_frame(attrs);
                    self.insert_void_element("frame", attrs);
                    false
                }
                "noframes" | "template" => {
                    self.mode_in_head(token);
                    false
                }
                _ => false,
            },
            Token::EndTag { name } => match name.as_str() {
                "frameset" => {
                    if !self.current_is("html") {
                        self.open.pop();
                        if !self.fragment && !self.current_is("frameset") {
                            self.mode = InsertionMode::AfterFrameset;
                        }
                    }
                    false
                }
                "template" => {
                    self.mode_in_head(token);
                    false
                }
                _ => false,
            },
        }
    }

    fn mode_after_frameset(&mut self, token: &Token) -> bool {
        match token {
            Token::Characters(text) => {
                let (ws, _) = split_leading_ws(text);
                if !ws.is_empty() {
                    self.insert_text(ws);
                }
                false
            }
            Token::Comment(text) => {
                let target = self.current_node();
                self.append_comment(target, text);
                false
            }
            Token::Doctype { .. } => false,
            Token::StartTag { name, .. } if name == "html" => {
                self.in_body_rules(token);
                false
            }
            Token::StartTag { name, .. } if name == "noframes" => {
                self.mode_in_head(token);
                false
            }
            Token::EndTag { name } if name == "noframes" => {
                self.mode_in_head(token);
                false
            }
            Token::EndTag { name } if name == "html" => {
                self.mode = InsertionMode::AfterAfterFrameset;
                false
            }
            _ => false,
        }
    }

    fn mode_after_after_frameset(&mut self, token: &Token) -> bool {
        match token {
            Token::Comment(text) => {
                self.append_comment(Some(self.root), text);
                false
            }
            Token::Doctype { .. } => false,
            Token::Characters(text) if text.chars().all(|c| c.is_ascii_whitespace()) => {
                self.mode_in_body(token)
            }
            Token::StartTag { name, .. } if name == "html" => {
                self.in_body_rules(token);
                false
            }
            Token::StartTag { name, .. } if name == "noframes" => {
                self.mode_in_head(token);
                false
            }
            Token::EndTag { name } if name == "noframes" => {
                self.mode_in_head(token);
                false
            }
            _ => false,
        }
    }

    fn reset_insertion_mode(&mut self) {
        for &node in self.open.iter().rev() {
            let Some(tag) = self.dom.tag_name(node) else {
                continue;
            };
            let tag = tag.to_string();
            match tag.as_str() {
                "td" | "th" => {
                    self.mode = InsertionMode::InCell;
                    return;
                }
                "tr" => {
                    self.mode = InsertionMode::InRow;
                    return;
                }
                "tbody" | "tfoot" | "thead" => {
                    self.mode = InsertionMode::InTableBody;
                    return;
                }
                "caption" => {
                    self.mode = InsertionMode::InCaption;
                    return;
                }
                "colgroup" => {
                    self.mode = InsertionMode::InColumnGroup;
                    return;
                }
                "table" => {
                    self.mode = InsertionMode::InTable;
                    return;
                }
                "template" => {
                    self.mode = self
                        .template_modes
                        .last()
                        .copied()
                        .unwrap_or(InsertionMode::InTemplate);
                    return;
                }
                "head" => {
                    self.mode = InsertionMode::InHead;
                    return;
                }
                "body" => {
                    self.mode = InsertionMode::InBody;
                    return;
                }
                "frameset" => {
                    self.mode = InsertionMode::InFrameset;
                    return;
                }
                "html" => {
                    self.mode = if self.head.is_none() {
                        InsertionMode::BeforeHead
                    } else {
                        InsertionMode::AfterHead
                    };
                    return;
                }
                _ => {}
            }
        }
        self.mode = InsertionMode::InBody;
    }

    fn process_eof(&mut self) {
        if self.fragment {
            if self.mode == InsertionMode::InTableText {
                self.flush_table_text();
            }
            return;
        }
        for _ in 0..16 {
            match self.mode {
                InsertionMode::Initial => {
                    if !self.seen_doctype {
                        self.set_quirks_mode(QuirksMode::Quirks);
                    }
                    self.mode = InsertionMode::BeforeHtml;
                }
                InsertionMode::BeforeHtml => {
                    self.ensure_html(&[]);
                    self.mode = InsertionMode::BeforeHead;
                }
                InsertionMode::BeforeHead => {
                    self.ensure_head();
                    self.mode = InsertionMode::InHead;
                }
                InsertionMode::InHead => {
                    if self.current_is("head") {
                        self.open.pop();
                    }
                    self.mode = InsertionMode::AfterHead;
                }
                InsertionMode::InHeadNoscript => {
                    if self.current_is("noscript") {
                        self.open.pop();
                    }
                    self.mode = InsertionMode::InHead;
                }
                InsertionMode::AfterHead => {
                    self.implied_body();
                    self.mode = InsertionMode::InBody;
                }
                InsertionMode::Text => {
                    if let Some(node) = self.text_node
                        && self.open.last() == Some(&node)
                    {
                        self.open.pop();
                    }
                    self.text_node = None;
                    self.mode = self.original_mode;
                }
                InsertionMode::InTableText => {
                    self.flush_table_text();
                    self.mode = self.table_text_mode;
                }
                InsertionMode::InTemplate => {
                    if self.open.iter().any(|&n| self.node_tag_is(n, "template")) {
                        self.pop_until_tag("template");
                        self.clear_formatting_to_marker();
                        self.template_modes.pop();
                        self.reset_insertion_mode();
                    } else {
                        break;
                    }
                }
                InsertionMode::InBody => {
                    if !self.template_modes.is_empty()
                        && self.open.iter().any(|&n| self.node_tag_is(n, "template"))
                    {
                        self.mode = InsertionMode::InTemplate;
                    } else {
                        break;
                    }
                }
                _ => break,
            }
        }
    }

    fn configure_fragment_context(&mut self, context: &str) {
        match context {
            "title" | "textarea" => {
                self.tok.set_raw_text(context, RawKind::RcData);
                self.text_node = None;
                self.original_mode = InsertionMode::InBody;
                self.mode = InsertionMode::Text;
            }
            "style" | "xmp" | "iframe" | "noembed" => {
                self.tok.set_raw_text(context, RawKind::RawText);
                self.text_node = None;
                self.original_mode = InsertionMode::InBody;
                self.mode = InsertionMode::Text;
            }
            "noframes" if self.opts.frames_enabled => {
                self.tok.set_raw_text(context, RawKind::RawText);
                self.text_node = None;
                self.original_mode = InsertionMode::InBody;
                self.mode = InsertionMode::Text;
            }
            "script" => {
                self.tok.set_raw_text(context, RawKind::ScriptData);
                self.text_node = None;
                self.original_mode = InsertionMode::InBody;
                self.mode = InsertionMode::Text;
            }
            "plaintext" => {
                self.tok.set_raw_text("plaintext", RawKind::PlainText);
                self.text_node = None;
                self.original_mode = InsertionMode::InBody;
                self.mode = InsertionMode::Text;
            }
            "noscript" if self.opts.scripting_enabled => {
                self.tok.set_raw_text("noscript", RawKind::RawText);
                self.text_node = None;
                self.original_mode = InsertionMode::InBody;
                self.mode = InsertionMode::Text;
            }
            "table" => self.mode = InsertionMode::InTable,
            "tbody" | "tfoot" | "thead" => self.mode = InsertionMode::InTableBody,
            "tr" => self.mode = InsertionMode::InRow,
            "caption" => self.mode = InsertionMode::InCaption,
            "colgroup" => self.mode = InsertionMode::InColumnGroup,
            "select" => self.mode = InsertionMode::InSelect,
            "td" | "th" => {
                self.formatting.push(Afe::Marker);
                self.mode = InsertionMode::InCell;
            }
            _ => self.mode = InsertionMode::InBody,
        }
    }

    // __APPEND_MODES__
}

fn classify_quirks(
    name: &str,
    public_id: Option<&str>,
    system_id: Option<&str>,
    force_quirks: bool,
) -> QuirksMode {
    if force_quirks || name != "html" {
        return QuirksMode::Quirks;
    }
    let public_lower = public_id.map(|p| p.to_ascii_lowercase());
    let public = public_lower.as_deref();
    if let Some(pub_id) = public {
        if pub_id.starts_with("-//w3c//dtd xhtml 1.0 frameset//")
            || pub_id.starts_with("-//w3c//dtd xhtml 1.0 transitional//")
        {
            return QuirksMode::LimitedQuirks;
        }
        if pub_id.starts_with("-//w3c//dtd html 4.01 frameset//")
            || pub_id.starts_with("-//w3c//dtd html 4.01 transitional//")
            || pub_id.starts_with("-//w3c//dtd html 4.0 frameset//")
            || pub_id.starts_with("-//w3c//dtd html 4.0 transitional//")
        {
            return QuirksMode::LimitedQuirks;
        }
        if pub_id.starts_with("-//w3o//dtd w3 html strict 3.0//en//")
            || pub_id == "-/w3c/dtd html 4.0 transitional/en"
            || pub_id == "html"
        {
            return QuirksMode::Quirks;
        }
    }
    if let Some(sys) = system_id {
        if sys.eq_ignore_ascii_case("http://www.ibm.com/data/dtd/v11/ibmxhtml1-transitional.dtd") {
            return QuirksMode::Quirks;
        }
        let sys_lower = sys.to_ascii_lowercase();
        if let Some(pub_id) = public
            && (pub_id == "-//w3c//dtd html 4.01 frameset//"
                || pub_id == "-//w3c//dtd html 4.01 transitional//")
            && !sys_lower.starts_with("http://www.w3.org/tr/html4/")
        {
            return QuirksMode::Quirks;
        }
    }
    QuirksMode::NoQuirks
}

fn adjust_svg_tag(tag: &str) -> &str {
    match tag {
        "altglyph" => "altGlyph",
        "altglyphdef" => "altGlyphDef",
        "altglyphitem" => "altGlyphItem",
        "animatecolor" => "animateColor",
        "animatemotion" => "animateMotion",
        "animatetransform" => "animateTransform",
        "clippath" => "clipPath",
        "feblend" => "feBlend",
        "fecolormatrix" => "feColorMatrix",
        "fecomponenttransfer" => "feComponentTransfer",
        "fecomposite" => "feComposite",
        "feconvolvematrix" => "feConvolveMatrix",
        "fediffuselighting" => "feDiffuseLighting",
        "fedisplacementmap" => "feDisplacementMap",
        "fedistantlight" => "feDistantLight",
        "fedropshadow" => "feDropShadow",
        "feflood" => "feFlood",
        "fefunca" => "feFuncA",
        "fefuncb" => "feFuncB",
        "fefuncg" => "feFuncG",
        "fefuncr" => "feFuncR",
        "fegaussianblur" => "feGaussianBlur",
        "feimage" => "feImage",
        "femerge" => "feMerge",
        "femergenode" => "feMergeNode",
        "femorphology" => "feMorphology",
        "feoffset" => "feOffset",
        "fepointlight" => "fePointLight",
        "fespecularlighting" => "feSpecularLighting",
        "fespotlight" => "feSpotLight",
        "fetile" => "feTile",
        "feturbulence" => "feTurbulence",
        "foreignobject" => "foreignObject",
        "glyphref" => "glyphRef",
        "lineargradient" => "linearGradient",
        "radialgradient" => "radialGradient",
        "textpath" => "textPath",
        _ => tag,
    }
}

fn adjust_svg_attr(name: &str) -> &str {
    match name {
        "attributename" => "attributeName",
        "attributetype" => "attributeType",
        "basefrequency" => "baseFrequency",
        "baseprofile" => "baseProfile",
        "calcmode" => "calcMode",
        "clippathunits" => "clipPathUnits",
        "diffuseconstant" => "diffuseConstant",
        "edgemode" => "edgeMode",
        "filterunits" => "filterUnits",
        "gradienttransform" => "gradientTransform",
        "gradientunits" => "gradientUnits",
        "kernelmatrix" => "kernelMatrix",
        "kernelunitlength" => "kernelUnitLength",
        "keypoints" => "keyPoints",
        "keysplines" => "keySplines",
        "keytimes" => "keyTimes",
        "lengthadjust" => "lengthAdjust",
        "limitingconeangle" => "limitingConeAngle",
        "markerheight" => "markerHeight",
        "markerunits" => "markerUnits",
        "markerwidth" => "markerWidth",
        "maskcontentunits" => "maskContentUnits",
        "maskunits" => "maskUnits",
        "numoctaves" => "numOctaves",
        "pathlength" => "pathLength",
        "patterncontentunits" => "patternContentUnits",
        "patterntransform" => "patternTransform",
        "patternunits" => "patternUnits",
        "preservealpha" => "preserveAlpha",
        "preserveaspectratio" => "preserveAspectRatio",
        "primitiveunits" => "primitiveUnits",
        "refx" => "refX",
        "refy" => "refY",
        "repeatcount" => "repeatCount",
        "repeatdur" => "repeatDur",
        "requiredextensions" => "requiredExtensions",
        "requiredfeatures" => "requiredFeatures",
        "specularconstant" => "specularConstant",
        "specularexponent" => "specularExponent",
        "spreadmethod" => "spreadMethod",
        "startoffset" => "startOffset",
        "stddeviation" => "stdDeviation",
        "stitchtiles" => "stitchTiles",
        "surfacescale" => "surfaceScale",
        "systemlanguage" => "systemLanguage",
        "tablevalues" => "tableValues",
        "targetx" => "targetX",
        "targety" => "targetY",
        "textlength" => "textLength",
        "viewbox" => "viewBox",
        "viewtarget" => "viewTarget",
        "xchannelselector" => "xChannelSelector",
        "ychannelselector" => "yChannelSelector",
        "zoomandpan" => "zoomAndPan",
        _ => name,
    }
}

pub(crate) fn parse_document_into(
    dom: &mut DomTree,
    root: NodeId,
    html: &str,
    opts: &ParseOptions,
    resources: &mut Vec<DiscoveredResource>,
) {
    let (templates, form_controls) = {
        let mut b = TreeBuilder::new(dom, root, html, opts, resources);
        b.fragment = false;
        b.mode = InsertionMode::Initial;
        b.run();
        let controls = std::mem::take(&mut b.form_controls);
        let templates = std::mem::take(&mut b.templates);
        finalize_form_states_for(b.dom, &controls, None);
        (templates, controls)
    };
    let _ = form_controls;
    if !templates.is_empty() {
        extract_template_contents_for(dom, &templates);
        attach_declarative_shadow_roots_for(dom, &templates);
    }
}

pub(crate) fn parse_fragment_into(
    dom: &mut DomTree,
    parent: NodeId,
    html: &str,
    opts: &ParseOptions,
) {
    let parent = if dom
        .tag_name(parent)
        .is_some_and(|tag| tag.eq_ignore_ascii_case("template"))
    {
        dom.template_content(parent).unwrap_or(parent)
    } else {
        parent
    };
    let context = dom
        .tag_name(parent)
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| "body".to_string());
    let old_children = dom.child_ids(parent);
    for child in old_children {
        dom.remove_child(parent, child);
    }
    let select_parent = if dom.tag_name(parent) == Some("select") {
        Some(parent)
    } else {
        None
    };
    let mut resources = Vec::new();
    let templates = {
        let mut b = TreeBuilder::new(dom, parent, html, opts, &mut resources);
        b.fragment = true;
        b.open.push(parent);
        b.configure_fragment_context(&context);
        b.run();
        let controls = std::mem::take(&mut b.form_controls);
        let templates = std::mem::take(&mut b.templates);
        finalize_form_states_for(b.dom, &controls, select_parent);
        templates
    };
    if !templates.is_empty() {
        extract_template_contents_for(dom, &templates);
    }
}

fn extract_template_contents_for(dom: &mut DomTree, templates: &[NodeId]) {
    let mut sorted: Vec<NodeId> = templates.to_vec();
    sorted.sort_by_key(|id| std::cmp::Reverse(id.index()));
    for id in sorted {
        let is_template = dom.element_data(id).is_some_and(|el| {
            el.namespace == Namespace::Html && dom.resolve(el.tag).eq_ignore_ascii_case("template")
        });
        if !is_template {
            continue;
        }
        let fragment = match dom.template_content(id) {
            Some(fragment) => fragment,
            None => {
                let fragment = dom.create_fragment_in(id);
                dom.set_template_contents(id, fragment);
                fragment
            }
        };
        for child in dom.child_ids(id) {
            dom.append_child(fragment, child);
        }
    }
}

/// Attaches declarative shadow roots declared by
/// `<template shadowrootmode="open|closed">` and removes the template element
/// from the light DOM. Templates are processed in reverse allocation order so
/// nested declarative shadow trees are finalized inside-out.
fn attach_declarative_shadow_roots_for(dom: &mut DomTree, templates: &[NodeId]) {
    let mut sorted: Vec<NodeId> = templates.to_vec();
    sorted.sort_by_key(|id| std::cmp::Reverse(id.index()));
    for id in sorted {
        let is_template = dom.element_data(id).is_some_and(|el| {
            el.namespace == Namespace::Html && dom.resolve(el.tag).eq_ignore_ascii_case("template")
        });
        if !is_template {
            continue;
        }
        let mode = match dom
            .get_attribute(id, "shadowrootmode")
            .map(|value| value.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("open") => ShadowRootMode::Open,
            Some("closed") => ShadowRootMode::Closed,
            _ => continue,
        };
        let Some(parent) = dom.parent(id) else {
            continue;
        };
        if !dom.is_element(parent) {
            continue;
        }
        let Some(shadow) = dom.attach_shadow(parent, mode) else {
            continue;
        };
        if let Some(content) = dom.template_content(id) {
            for child in dom.child_ids(content) {
                dom.append_child(shadow, child);
            }
        }
        dom.remove_child(parent, id);
        dom.destroy_subtree(id);
    }
}

pub(crate) fn parse_fragment_tree(
    dom: &mut DomTree,
    context_tag: &str,
    html: &str,
    opts: &ParseOptions,
) {
    let context = if context_tag.trim().is_empty() {
        "body".to_string()
    } else {
        context_tag.trim().to_ascii_lowercase()
    };
    let ctx_elem = dom.create_element(&context);
    dom.append_child(NodeId::ROOT, ctx_elem);
    parse_fragment_into(dom, ctx_elem, html, opts);
    dom.reparent_children(ctx_elem, NodeId::ROOT);
    dom.remove_child(NodeId::ROOT, ctx_elem);
    dom.destroy_subtree(ctx_elem);
}

fn finalize_form_states_for(dom: &mut DomTree, controls: &[NodeId], extra_select: Option<NodeId>) {
    let mut ids: Vec<NodeId> = controls.to_vec();
    if let Some(sel) = extra_select
        && !ids.contains(&sel)
    {
        ids.push(sel);
    }
    for id in ids {
        let Some(el) = dom.element_data(id) else {
            continue;
        };
        let tag_atom = el.tag;
        let is_select = tag_atom == browser_dom::SELECT_ATOM;
        if el.form_state.is_some() && !is_select {
            continue;
        }
        match tag_atom {
            browser_dom::INPUT_ATOM => {
                let input_type = dom
                    .get_attribute(id, "type")
                    .unwrap_or("text")
                    .trim()
                    .to_ascii_lowercase();
                let state = match input_type.as_str() {
                    "checkbox" => FormControlState::Checkbox {
                        checked: dom.has_attribute(id, "checked"),
                    },
                    "radio" => FormControlState::Radio {
                        checked: dom.has_attribute(id, "checked"),
                        name: dom.get_attribute(id, "name").unwrap_or("").to_string(),
                    },
                    _ => FormControlState::Text {
                        value: dom.get_attribute(id, "value").unwrap_or("").to_string(),
                        cursor: 0,
                        selection: None,
                        placeholder: dom
                            .get_attribute(id, "placeholder")
                            .unwrap_or("")
                            .to_string(),
                        input_type: if input_type.is_empty() {
                            "text".to_string()
                        } else {
                            input_type
                        },
                    },
                };
                dom.set_form_state(id, state);
            }
            browser_dom::TEXTAREA_ATOM => {
                let value = dom.text_content(id);
                dom.set_form_state(
                    id,
                    FormControlState::TextArea {
                        value,
                        cursor: 0,
                        selection: None,
                        scroll_y: 0.0,
                    },
                );
            }
            browser_dom::SELECT_ATOM => {
                let previous_open = matches!(
                    dom.form_state(id),
                    Some(FormControlState::Select { is_open: true, .. })
                );
                let mut options = Vec::new();
                let mut selected_index = 0usize;
                let mut found_selected = false;
                for desc in dom.descendants(id) {
                    if dom.tag_name(desc) != Some("option") {
                        continue;
                    }
                    let text = dom.text_content(desc);
                    let label = dom
                        .get_attribute(desc, "label")
                        .map(str::to_string)
                        .unwrap_or_else(|| text.trim().to_string());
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
                dom.set_form_state(
                    id,
                    FormControlState::Select {
                        selected_index,
                        is_open: previous_open,
                        options,
                    },
                );
            }
            _ => {}
        }
    }
}
