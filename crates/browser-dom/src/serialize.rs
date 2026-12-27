//! HTML serialization and human-readable tree dumps.

use browser_common::{Atom, NodeId};

use crate::{DomTree, Namespace, NodeData, QuirksMode};

/// HTML elements serialized without a closing tag.
const VOID_ELEMENTS: &[&str] = &[
    "area", "base", "basefont", "bgsound", "br", "col", "embed", "frame", "hr", "img", "input",
    "keygen", "link", "meta", "param", "source", "track", "wbr",
];

/// Raw-text elements whose text children are serialized verbatim.
const RAW_TEXT_ELEMENTS: &[&str] = &[
    "style",
    "script",
    "xmp",
    "iframe",
    "noembed",
    "noframes",
    "plaintext",
];

fn is_void(tag: &str) -> bool {
    VOID_ELEMENTS.contains(&tag)
}

fn is_raw_text(tag: &str) -> bool {
    RAW_TEXT_ELEMENTS.contains(&tag)
}

pub(crate) fn escape_text(out: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\u{a0}' => out.push_str("&nbsp;"),
            other => out.push(other),
        }
    }
}

fn escape_attr(out: &mut String, value: &str) {
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '\u{a0}' => out.push_str("&nbsp;"),
            other => out.push(other),
        }
    }
}

fn escape_xml_attr(out: &mut String, value: &str) {
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            other => out.push(other),
        }
    }
}

fn escape_xml_text(out: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }
}

/// Maximum element/text nodes serialized for an inline SVG subtree.
pub const MAX_XML_SERIALIZE_NODES: usize = 20_000;
/// Maximum serialized inline SVG size in bytes (1 MiB).
pub const MAX_XML_SERIALIZE_BYTES: usize = 1024 * 1024;

enum XmlStep {
    Visit(NodeId, bool),
    Close(Atom),
}

enum Step {
    Visit(NodeId, bool),
    Close(Atom),
}

impl DomTree {
    /// Serialize an element subtree as XML (used for inline `<svg>`).
    ///
    /// Attribute names and case are preserved (for example `viewBox`), SVG
    /// namespaces get an `xmlns` attribute on the root, and output is bounded
    /// by [`MAX_XML_SERIALIZE_NODES`] / [`MAX_XML_SERIALIZE_BYTES`]. Returns
    /// `None` when `root` is not an element or a bound is exceeded.
    pub fn to_xml_subtree(&self, root: NodeId) -> Option<String> {
        self.to_xml_subtree_with_attrs(root, &[])
    }

    /// Like [`DomTree::to_xml_subtree`], adding or overriding attributes on
    /// the root element (`root_attrs`). Existing root attributes with the same
    /// name are replaced rather than duplicated.
    pub fn to_xml_subtree_with_attrs(
        &self,
        root: NodeId,
        root_attrs: &[(&str, &str)],
    ) -> Option<String> {
        let root_node = self.node(root)?;
        let NodeData::Element(root_el) = &root_node.data else {
            return None;
        };
        let mut out = String::new();
        let mut stack = vec![XmlStep::Visit(root, true)];
        let mut nodes = 0usize;
        while let Some(step) = stack.pop() {
            if out.len() > MAX_XML_SERIALIZE_BYTES {
                return None;
            }
            match step {
                XmlStep::Close(atom) => {
                    out.push_str("</");
                    out.push_str(self.resolve(atom));
                    out.push('>');
                }
                XmlStep::Visit(id, is_root) => {
                    nodes += 1;
                    if nodes > MAX_XML_SERIALIZE_NODES {
                        return None;
                    }
                    let Some(node) = self.node(id) else {
                        continue;
                    };
                    match &node.data {
                        NodeData::Element(el) => {
                            let tag = self.resolve(el.tag);
                            // Scripts inside inline SVG are never executed and
                            // cannot contribute to static rendering.
                            if el.namespace == Namespace::Svg && tag.eq_ignore_ascii_case("script")
                            {
                                continue;
                            }
                            out.push('<');
                            out.push_str(tag);
                            let mut has_xmlns = false;
                            let mut wrote_extra = vec![false; root_attrs.len()];
                            if is_root {
                                for attr in &el.attrs {
                                    let name = self.resolve(attr.name);
                                    if name.eq_ignore_ascii_case("xmlns") {
                                        has_xmlns = true;
                                    }
                                    if let Some(pos) = root_attrs
                                        .iter()
                                        .position(|(n, _)| n.eq_ignore_ascii_case(name))
                                    {
                                        wrote_extra[pos] = true;
                                        let value = root_attrs[pos].1;
                                        if value.is_empty() && name.eq_ignore_ascii_case("xmlns") {
                                            continue;
                                        }
                                        out.push(' ');
                                        out.push_str(root_attrs[pos].0);
                                        out.push_str("=\"");
                                        escape_xml_attr(&mut out, value);
                                        out.push('"');
                                    } else {
                                        out.push(' ');
                                        out.push_str(name);
                                        out.push_str("=\"");
                                        escape_xml_attr(&mut out, &attr.value);
                                        out.push('"');
                                    }
                                }
                                if el.namespace == Namespace::Svg && !has_xmlns {
                                    out.push_str(" xmlns=\"http://www.w3.org/2000/svg\"");
                                    has_xmlns = true;
                                }
                                for (pos, (name, value)) in root_attrs.iter().enumerate() {
                                    if wrote_extra[pos] || value.is_empty() {
                                        continue;
                                    }
                                    if name.eq_ignore_ascii_case("xmlns") && has_xmlns {
                                        continue;
                                    }
                                    out.push(' ');
                                    out.push_str(name);
                                    out.push_str("=\"");
                                    escape_xml_attr(&mut out, value);
                                    out.push('"');
                                }
                            } else {
                                for attr in &el.attrs {
                                    out.push(' ');
                                    out.push_str(self.resolve(attr.name));
                                    out.push_str("=\"");
                                    escape_xml_attr(&mut out, &attr.value);
                                    out.push('"');
                                }
                            }
                            if el.namespace == Namespace::Html && is_void(tag) {
                                out.push_str("/>");
                                continue;
                            }
                            out.push('>');
                            if out.len() > MAX_XML_SERIALIZE_BYTES {
                                return None;
                            }
                            stack.push(XmlStep::Close(el.tag));
                            let mut children = if el.namespace == Namespace::Html
                                && tag.eq_ignore_ascii_case("template")
                            {
                                el.template_contents
                                    .map(|fragment| self.child_ids(fragment))
                                    .unwrap_or_default()
                            } else {
                                self.child_ids(id)
                            };
                            children.reverse();
                            for child in children {
                                stack.push(XmlStep::Visit(child, false));
                            }
                        }
                        NodeData::Text(text) => {
                            escape_xml_text(&mut out, text);
                        }
                        NodeData::Comment(text) => {
                            out.push_str("<!--");
                            out.push_str(text);
                            out.push_str("-->");
                        }
                        NodeData::DocumentFragment | NodeData::ShadowRoot(_) => {
                            let mut children = self.child_ids(id);
                            children.reverse();
                            for child in children {
                                stack.push(XmlStep::Visit(child, false));
                            }
                        }
                        NodeData::Document { .. } | NodeData::Doctype { .. } => {}
                    }
                }
            }
        }
        let _ = root_el;
        if out.len() > MAX_XML_SERIALIZE_BYTES {
            return None;
        }
        Some(out)
    }

    /// Serializes the document into an HTML string (suitable for `--dump-dom`).
    pub fn to_html(&self) -> String {
        self.to_html_subtree(NodeId::ROOT)
    }

    /// Serializes a node subtree as HTML.
    pub fn to_html_subtree(&self, root: NodeId) -> String {
        let mut stack = vec![Step::Visit(root, false)];
        self.serialize_html_stack(&mut stack)
    }

    /// Serializes the children of `node` as HTML (`innerHTML`). For an HTML
    /// `<template>` element this serializes the template contents.
    pub fn inner_html(&self, node: NodeId) -> Option<String> {
        let n = self.node(node)?;
        let target = match &n.data {
            NodeData::Element(el)
                if el.namespace == Namespace::Html
                    && self.resolve(el.tag).eq_ignore_ascii_case("template") =>
            {
                el.template_contents?
            }
            _ => node,
        };
        let raw = self.tag_name(target).is_some_and(is_raw_text);
        let mut stack: Vec<Step> = self
            .child_ids(target)
            .into_iter()
            .rev()
            .map(|child| Step::Visit(child, raw))
            .collect();
        Some(self.serialize_html_stack(&mut stack))
    }

    fn serialize_html_stack(&self, stack: &mut Vec<Step>) -> String {
        let mut out = String::new();
        let max_steps = self.nodes.len().saturating_mul(4).saturating_add(16);
        let mut steps = 0usize;
        while let Some(step) = stack.pop() {
            steps += 1;
            if steps > max_steps {
                break;
            }
            match step {
                Step::Close(atom) => {
                    out.push_str("</");
                    out.push_str(self.resolve(atom));
                    out.push('>');
                }
                Step::Visit(id, raw_parent) => {
                    let Some(node) = self.node(id) else {
                        continue;
                    };
                    match &node.data {
                        NodeData::Document { .. }
                        | NodeData::DocumentFragment
                        | NodeData::ShadowRoot(_) => {
                            let mut children = self.child_ids(id);
                            children.reverse();
                            for child in children {
                                stack.push(Step::Visit(child, false));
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
                                escape_text(&mut out, text);
                            }
                        }
                        NodeData::Element(el) => {
                            let tag = self.resolve(el.tag);
                            out.push('<');
                            out.push_str(tag);
                            for attr in &el.attrs {
                                out.push(' ');
                                out.push_str(self.resolve(attr.name));
                                out.push('=');
                                out.push('"');
                                escape_attr(&mut out, &attr.value);
                                out.push('"');
                            }
                            out.push('>');
                            if el.namespace == Namespace::Html && is_void(tag) {
                                continue;
                            }
                            stack.push(Step::Close(el.tag));
                            let child_raw = el.namespace == Namespace::Html && is_raw_text(tag);
                            let mut children = if el.namespace == Namespace::Html
                                && tag.eq_ignore_ascii_case("template")
                            {
                                el.template_contents
                                    .map(|fragment| self.child_ids(fragment))
                                    .unwrap_or_default()
                            } else {
                                self.child_ids(id)
                            };
                            children.reverse();
                            for child in children {
                                stack.push(Step::Visit(child, child_raw));
                            }
                        }
                    }
                }
            }
        }
        out
    }

    /// Human-readable indented dump for debugging (`--dump-dom`), emitting at
    /// most `max_nodes` nodes.
    pub fn dump_indented(&self, max_nodes: usize) -> String {
        let mut out = String::new();
        let mut stack: Vec<(NodeId, usize)> = vec![(NodeId::ROOT, 0)];
        let mut count = 0usize;
        while let Some((id, depth)) = stack.pop() {
            if count >= max_nodes {
                out.push_str("... (truncated)\n");
                break;
            }
            let Some(node) = self.node(id) else {
                continue;
            };
            count += 1;
            let indent = "  ".repeat(depth.min(32));
            out.push_str(&indent);
            match &node.data {
                NodeData::Document { quirks_mode } => {
                    out.push_str("Document");
                    match quirks_mode {
                        QuirksMode::NoQuirks => {}
                        QuirksMode::Quirks => out.push_str(" (quirks)"),
                        QuirksMode::LimitedQuirks => out.push_str(" (limited-quirks)"),
                    }
                }
                NodeData::Doctype { name } => {
                    out.push_str("<!DOCTYPE ");
                    out.push_str(name);
                    out.push('>');
                }
                NodeData::Comment(text) => {
                    out.push_str("<!-- ");
                    push_debug_text(&mut out, text);
                    out.push_str(" -->");
                }
                NodeData::Text(text) => {
                    out.push('"');
                    push_debug_text(&mut out, text);
                    out.push('"');
                }
                NodeData::DocumentFragment => {
                    out.push_str("#document-fragment");
                }
                NodeData::ShadowRoot(data) => {
                    out.push_str("#shadow-root (");
                    out.push_str(match data.mode {
                        crate::ShadowRootMode::Open => "open",
                        crate::ShadowRootMode::Closed => "closed",
                    });
                    out.push(')');
                }
                NodeData::Element(el) => {
                    out.push('<');
                    out.push_str(self.resolve(el.tag));
                    if let Some(id_atom) = el.id {
                        out.push('#');
                        out.push_str(self.resolve(id_atom));
                    }
                    for class in &el.classes {
                        out.push('.');
                        out.push_str(self.resolve(*class));
                    }
                    for attr in &el.attrs {
                        out.push(' ');
                        out.push_str(self.resolve(attr.name));
                        out.push('=');
                        out.push('"');
                        push_debug_text(&mut out, &attr.value);
                        out.push('"');
                    }
                    out.push('>');
                }
            }
            out.push('\n');
            let mut children = match &node.data {
                NodeData::Element(el)
                    if el.namespace == Namespace::Html
                        && self.resolve(el.tag).eq_ignore_ascii_case("template") =>
                {
                    el.template_contents
                        .map(|fragment| self.child_ids(fragment))
                        .unwrap_or_default()
                }
                NodeData::Element(el) => {
                    let mut out = self.child_ids(id);
                    if let Some(root) = el.shadow_root {
                        out.push(root);
                    }
                    out
                }
                _ => self.child_ids(id),
            };
            children.reverse();
            for child in children {
                stack.push((child, depth + 1));
            }
        }
        out
    }
}

fn push_debug_text(out: &mut String, text: &str) {
    let mut chars = text.chars();
    for _ in 0..120 {
        let Some(c) = chars.next() else {
            return;
        };
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            other if other.is_control() => out.push('?'),
            other => out.push(other),
        }
    }
    out.push_str("...");
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod xml_tests {
    use super::*;
    use crate::DomTree;
    use browser_common::NodeId;

    #[test]
    fn xml_subtree_preserves_svg_attrs_namespace_and_escapes() {
        let mut dom = DomTree::new();
        let svg = dom.create_element_ns("svg", Namespace::Svg);
        dom.set_attribute(svg, "viewBox", "0 0 24 24");
        dom.set_attribute(svg, "style", "color:red");
        let path = dom.create_element_ns("path", Namespace::Svg);
        dom.set_attribute(path, "d", "M0 0 L10 10");
        dom.append_child(svg, path);
        let text = dom.create_text("a < b & c");
        dom.append_child(svg, text);
        let xml = dom
            .to_xml_subtree_with_attrs(svg, &[("width", "48"), ("style", "color:blue")])
            .unwrap();
        assert!(xml.contains("xmlns=\"http://www.w3.org/2000/svg\""));
        assert!(xml.contains("viewBox=\"0 0 24 24\""));
        assert!(xml.contains("width=\"48\""));
        assert!(xml.contains("style=\"color:blue\""));
        assert!(!xml.contains("color:red"));
        assert!(xml.contains("a &lt; b &amp; c"));
        assert!(xml.contains("<path"));
        let none = dom.to_xml_subtree(NodeId::ROOT);
        assert!(none.is_none());
    }

    #[test]
    fn xml_subtree_respects_size_caps() {
        let mut dom = DomTree::new();
        let svg = dom.create_element_ns("svg", Namespace::Svg);
        dom.append_child(NodeId::ROOT, svg);
        // A single oversized text node exceeds the 1 MiB cap.
        let big = dom.create_text(&"x".repeat(MAX_XML_SERIALIZE_BYTES + 16));
        dom.append_child(svg, big);
        assert!(dom.to_xml_subtree(svg).is_none());
    }
}
