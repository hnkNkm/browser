//! Minimal well-formed XML parser used by `DOMParser` for XML MIME types.
//!
//! This is intentionally small: it parses elements (case-sensitive names and
//! attributes), text, comments, CDATA, processing instructions, doctypes and
//! the five predefined entities plus numeric character references. On any
//! well-formedness error the document is replaced with a `<parsererror>`
//! element, matching the observable behaviour frameworks rely on.

use browser_common::NodeId;
use browser_dom::{DomTree, MAX_DEPTH, MAX_NODES, Namespace, NodeData, QuirksMode};

/// Parses `text` as an XML document in `dom`, returning the detached document
/// node. Malformed input yields a document whose document element is
/// `<parsererror>`.
pub fn parse_xml_document(dom: &mut DomTree, text: &str, content_type: &str) -> NodeId {
    let doc = dom.create_document(QuirksMode::NoQuirks);
    let mut parser = XmlParser {
        dom,
        input: text,
        pos: 0,
        nodes: 0,
        error: None,
    };
    if parser.parse_document(doc, content_type).is_err() {
        let message = parser
            .error
            .take()
            .unwrap_or_else(|| "XML parsing error".to_string());
        build_parsererror(parser.dom, doc, &message);
    }
    doc
}

struct XmlParser<'d, 'i> {
    dom: &'d mut DomTree,
    input: &'i str,
    pos: usize,
    nodes: usize,
    error: Option<String>,
}

impl<'d, 'i> XmlParser<'d, 'i> {
    fn rest(&self) -> &'i str {
        &self.input[self.pos.min(self.input.len())..]
    }

    fn skip_ws(&mut self) {
        let rest = self.rest();
        let trimmed = rest.trim_start_matches(|c: char| c.is_whitespace());
        self.pos += rest.len() - trimmed.len();
    }

    fn starts_with(&self, pat: &str) -> bool {
        self.rest().starts_with(pat)
    }

    fn bump_nodes(&mut self) -> Result<(), String> {
        self.nodes += 1;
        if self.nodes > MAX_NODES {
            return Err("XML document exceeds node limit".to_string());
        }
        Ok(())
    }

    fn parse_document(&mut self, doc: NodeId, content_type: &str) -> Result<(), String> {
        if self.input.starts_with('\u{feff}') {
            self.pos += '\u{feff}'.len_utf8();
        }
        let mut root_seen = false;
        loop {
            self.skip_ws();
            if self.pos >= self.input.len() {
                break;
            }
            if self.starts_with("<?") {
                self.skip_until("?>")?;
                continue;
            }
            if self.starts_with("<!--") {
                self.parse_comment(doc)?;
                continue;
            }
            if self.starts_with("<!DOCTYPE") || self.starts_with("<!doctype") {
                self.skip_doctype()?;
                continue;
            }
            if self.starts_with("</") {
                return Err("unexpected closing tag".to_string());
            }
            if self.starts_with("<") {
                if root_seen {
                    return Err("junk after document element".to_string());
                }
                self.parse_element(doc, None, content_type)?;
                root_seen = true;
                continue;
            }
            return Err("text before document element".to_string());
        }
        if !root_seen {
            return Err("document is empty".to_string());
        }
        Ok(())
    }

    fn skip_until(&mut self, pat: &str) -> Result<(), String> {
        let rest = self.rest();
        if let Some(idx) = rest.find(pat) {
            self.pos += idx + pat.len();
            Ok(())
        } else {
            Err(format!("unterminated construct (expected {pat})"))
        }
    }

    fn skip_doctype(&mut self) -> Result<(), String> {
        let rest = self.rest();
        let mut depth = 0usize;
        let mut in_quote: Option<char> = None;
        for (idx, ch) in rest.char_indices() {
            if let Some(q) = in_quote {
                if ch == q {
                    in_quote = None;
                }
                continue;
            }
            match ch {
                '"' | '\'' => in_quote = Some(ch),
                '[' => depth += 1,
                ']' => depth = depth.saturating_sub(1),
                '>' if depth == 0 => {
                    self.pos += idx + 1;
                    return Ok(());
                }
                _ => {}
            }
        }
        Err("unterminated doctype".to_string())
    }

    fn parse_comment(&mut self, parent: NodeId) -> Result<(), String> {
        let rest = self.rest();
        let body_start = 4;
        let Some(end) = rest[body_start..].find("-->") else {
            return Err("unterminated comment".to_string());
        };
        let body = &rest[body_start..body_start + end];
        if body.contains("--") {
            return Err("invalid comment".to_string());
        }
        self.pos += body_start + end + 3;
        self.bump_nodes()?;
        let owner = self.owner(parent);
        let comment = self.dom.create_comment_owned(owner, body);
        self.dom.append_child(parent, comment);
        Ok(())
    }

    fn owner(&self, node: NodeId) -> NodeId {
        self.dom
            .owner_document_of(node)
            .unwrap_or_else(|| self.dom.tree_root(node).unwrap_or(NodeId::ROOT))
    }

    fn parse_element(
        &mut self,
        parent: NodeId,
        parent_ns: Option<Namespace>,
        content_type: &str,
    ) -> Result<(), String> {
        if self.pos >= self.input.len() || !self.starts_with("<") {
            return Err("expected element".to_string());
        }
        if self.dom.depth(parent) >= MAX_DEPTH {
            return Err("element depth limit exceeded".to_string());
        }
        self.pos += 1;
        let name = self.parse_name()?;
        let mut attrs: Vec<(String, String)> = Vec::new();
        let mut self_closing = false;
        loop {
            self.skip_ws();
            if self.starts_with("/>") {
                self.pos += 2;
                self_closing = true;
                break;
            }
            if self.starts_with(">") {
                self.pos += 1;
                break;
            }
            if self.pos >= self.input.len() {
                return Err("unterminated start tag".to_string());
            }
            let attr_name = self.parse_name()?;
            self.skip_ws();
            if !self.starts_with("=") {
                return Err(format!("attribute '{attr_name}' has no value"));
            }
            self.pos += 1;
            self.skip_ws();
            let quote = self
                .rest()
                .chars()
                .next()
                .ok_or_else(|| "unterminated attribute value".to_string())?;
            if quote != '"' && quote != '\'' {
                return Err("attribute value must be quoted".to_string());
            }
            self.pos += quote.len_utf8();
            let value = self.parse_attr_value(quote)?;
            if attrs.iter().any(|(n, _)| n == &attr_name) {
                return Err(format!("duplicate attribute '{attr_name}'"));
            }
            attrs.push((attr_name, value));
        }
        self.bump_nodes()?;
        let namespace = if let Some(ns) = parent_ns {
            ns
        } else {
            let lower = name.to_ascii_lowercase();
            let ct = content_type.to_ascii_lowercase();
            if ct.contains("svg")
                || lower == "svg"
                || has_xmlns(&attrs, "http://www.w3.org/2000/svg")
            {
                Namespace::Svg
            } else if ct.contains("xhtml") {
                Namespace::Html
            } else if ct.contains("mathml")
                || lower == "math"
                || has_xmlns(&attrs, "http://www.w3.org/1998/Math/MathML")
            {
                Namespace::MathMl
            } else {
                Namespace::Xml
            }
        };
        let owner = self.owner(parent);
        let elem = self.dom.create_element_ns_owned(owner, &name, namespace);
        for (attr_name, attr_value) in &attrs {
            self.dom.set_attribute(elem, attr_name, attr_value);
        }
        self.dom.append_child(parent, elem);
        if self_closing {
            return Ok(());
        }
        loop {
            if self.pos >= self.input.len() {
                return Err(format!("unclosed element <{name}>"));
            }
            if self.starts_with("</") {
                self.pos += 2;
                let end_name = self.parse_name()?;
                self.skip_ws();
                if !self.starts_with(">") {
                    return Err("unterminated end tag".to_string());
                }
                self.pos += 1;
                if end_name != name {
                    return Err(format!("mismatched closing tag </{end_name}> for <{name}>"));
                }
                return Ok(());
            }
            if self.starts_with("<!--") {
                self.parse_comment(elem)?;
                continue;
            }
            if self.starts_with("<![CDATA[") {
                let rest = self.rest();
                let body_start = 9;
                let Some(end) = rest[body_start..].find("]]>") else {
                    return Err("unterminated CDATA section".to_string());
                };
                let text = &rest[body_start..body_start + end];
                self.pos += body_start + end + 3;
                self.append_text(elem, text)?;
                continue;
            }
            if self.starts_with("<?") {
                self.skip_until("?>")?;
                continue;
            }
            if self.starts_with("<!") {
                // Entity declarations / other markup declarations are skipped.
                self.skip_doctype()?;
                continue;
            }
            if self.starts_with("<") {
                self.parse_element(elem, Some(namespace), content_type)?;
                continue;
            }
            let text = self.parse_text()?;
            if !text.is_empty() {
                self.append_text(elem, &text)?;
            }
        }
    }

    fn parse_name(&mut self) -> Result<String, String> {
        let rest = self.rest();
        let end = rest
            .char_indices()
            .find(|(_, c)| c.is_whitespace() || matches!(c, '/' | '>' | '=' | '<' | '"' | '\''))
            .map(|(idx, _)| idx)
            .unwrap_or(rest.len());
        if end == 0 {
            return Err("expected name".to_string());
        }
        let name = &rest[..end];
        if name.chars().any(|c| c == '&' || c == ';') {
            return Err("invalid name".to_string());
        }
        self.pos += end;
        Ok(name.to_string())
    }

    fn parse_attr_value(&mut self, quote: char) -> Result<String, String> {
        let rest = self.rest();
        let Some(end) = rest.find(quote) else {
            return Err("unterminated attribute value".to_string());
        };
        let raw = &rest[..end];
        let mut out = String::new();
        let mut i = 0usize;
        while i < raw.len() {
            let ch = raw[i..]
                .chars()
                .next()
                .ok_or_else(|| "invalid text".to_string())?;
            if ch == '<' {
                return Err("'<' not allowed in attribute value".to_string());
            }
            if ch == '&' {
                let (decoded, consumed) = decode_entity(&raw[i..])
                    .ok_or_else(|| "invalid character reference".to_string())?;
                out.push_str(&decoded);
                i += consumed;
            } else {
                out.push(ch);
                i += ch.len_utf8();
            }
        }
        self.pos += end + quote.len_utf8();
        Ok(out)
    }

    fn parse_text(&mut self) -> Result<String, String> {
        let rest = self.rest();
        let mut out = String::new();
        let mut consumed = 0usize;
        while consumed < rest.len() {
            let ch = rest[consumed..]
                .chars()
                .next()
                .ok_or_else(|| "invalid text".to_string())?;
            if ch == '<' {
                break;
            }
            if ch == '&' {
                let (decoded, used) = decode_entity(&rest[consumed..])
                    .ok_or_else(|| "invalid character reference".to_string())?;
                out.push_str(&decoded);
                consumed += used;
            } else {
                out.push(ch);
                consumed += ch.len_utf8();
            }
        }
        self.pos += consumed;
        Ok(out)
    }

    fn append_text(&mut self, parent: NodeId, text: &str) -> Result<(), String> {
        if text.is_empty() {
            return Ok(());
        }
        if let Some(last) = self.dom.last_child(parent) {
            if let Some(NodeData::Text(existing)) = self.dom.node_mut(last).map(|n| &mut n.data) {
                existing.push_str(text);
                self.dom.bump_generation();
                return Ok(());
            }
        }
        self.bump_nodes()?;
        let owner = self.owner(parent);
        let node = self.dom.create_text_owned(owner, text);
        self.dom.append_child(parent, node);
        Ok(())
    }
}

fn has_xmlns(attrs: &[(String, String)], uri: &str) -> bool {
    attrs
        .iter()
        .any(|(name, value)| name == "xmlns" && value == uri)
}

fn decode_entity(input: &str) -> Option<(String, usize)> {
    if !input.starts_with('&') {
        return None;
    }
    let semi = input[1..].find(';')?;
    if semi == 0 || semi > 32 {
        return None;
    }
    let body = &input[1..1 + semi];
    let consumed = semi + 2;
    let value = match body {
        "amp" => "&".to_string(),
        "lt" => "<".to_string(),
        "gt" => ">".to_string(),
        "quot" => "\"".to_string(),
        "apos" => "'".to_string(),
        _ if body.starts_with("#x") || body.starts_with("#X") => {
            let code = u32::from_str_radix(&body[2..], 16).ok()?;
            char::from_u32(code)?.to_string()
        }
        _ if body.starts_with('#') => {
            let code = body[1..].parse::<u32>().ok()?;
            char::from_u32(code)?.to_string()
        }
        _ => return None,
    };
    Some((value, consumed))
}

fn build_parsererror(dom: &mut DomTree, doc: NodeId, message: &str) {
    for child in dom.child_ids(doc) {
        dom.remove_child(doc, child);
    }
    let element = dom.create_element_ns_owned(doc, "parsererror", Namespace::Html);
    let text = dom.create_text_owned(doc, message);
    dom.append_child(element, text);
    dom.append_child(doc, element);
}
