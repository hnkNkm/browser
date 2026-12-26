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

enum Step {
    Visit(NodeId, bool),
    Close(Atom),
}

impl DomTree {
    /// Serializes the document into an HTML string (suitable for `--dump-dom`).
    pub fn to_html(&self) -> String {
        let mut out = String::new();
        let mut stack = vec![Step::Visit(NodeId::ROOT, false)];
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
                        NodeData::Document { .. } => {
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
                            let mut children = self.child_ids(id);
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
            let mut children = self.child_ids(id);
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
