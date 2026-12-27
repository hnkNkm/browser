#![forbid(unsafe_code)]
//! Scratch HTML5 tokenizer and tree builder.
//!
//! The parser is a full-scratch implementation of the WHATWG tokenizer state
//! machine and the main tree-construction insertion modes, hardened against
//! hostile input (node/depth caps, no panics on malformed markup).
//!
//! Entry points:
//! - [`parse_document`]: parse a full document with default options.
//! - [`parse_document_with_options`]: parse and return discovered subresources.
//! - [`parse_document_full`]: parse into an existing resource sink.
//! - [`parse_fragment_into`] / [`parse_fragment`]: `innerHTML`-style fragment
//!   parsing into an existing parent or a standalone tree.
//! - [`decode_html_bytes`]: charset sniffing + decoding via `encoding_rs`.

use browser_common::{NodeId, ResourceType};
use browser_dom::{DomTree, MAX_DEPTH, MAX_NODES, QuirksMode};

mod decode;
mod entities;
#[cfg(test)]
mod tests;
mod tokenizer;
mod treebuilder;
mod xml;

pub use decode::decode_html_bytes;
pub use xml::parse_xml_document;

/// Parser configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseOptions {
    /// When true, `<script>` is raw text and `<script src>` is discovered;
    /// when false (Stage 0), `<noscript>` children are parsed as normal HTML.
    pub scripting_enabled: bool,
    /// Maximum allocated DOM nodes (clamped to [`MAX_NODES`]).
    pub max_nodes: usize,
    /// Maximum element nesting depth (clamped to [`MAX_DEPTH`]).
    pub max_depth: usize,
    /// When true (default), parse `<frameset>` / `<frame>` browsing contexts
    /// and treat `<noframes>` as raw text; when false, ignore
    /// `frameset`/`frame` tokens and parse `<noframes>` children as normal
    /// HTML.
    pub frames_enabled: bool,
}

impl Default for ParseOptions {
    fn default() -> Self {
        Self {
            scripting_enabled: false,
            max_nodes: MAX_NODES,
            max_depth: MAX_DEPTH,
            frames_enabled: true,
        }
    }
}

/// A subresource discovered while parsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredResource {
    /// Raw URL string exactly as authored (the engine resolves it).
    pub url: String,
    /// Kind of resource for network/blocker policy.
    pub kind: ResourceType,
    /// `rel` attribute for `<link>` resources.
    pub rel: Option<String>,
    /// `media` attribute for `<link>` resources.
    pub media: Option<String>,
}

/// Parse result: DOM tree plus discovered subresources.
#[derive(Debug, Clone)]
pub struct ParseOutput {
    /// Parsed document tree.
    pub dom: DomTree,
    /// Subresources discovered during parsing, in source order.
    pub resources: Vec<DiscoveredResource>,
}

/// Parses a full HTML document with default [`ParseOptions`].
pub fn parse_document(html: &str) -> DomTree {
    parse_document_with_options(html, &ParseOptions::default()).dom
}

/// Parses a full HTML document and returns the DOM plus discovered resources.
pub fn parse_document_with_options(html: &str, opts: &ParseOptions) -> ParseOutput {
    let mut dom = DomTree::new();
    let mut resources = Vec::new();
    treebuilder::parse_document_into(&mut dom, NodeId::ROOT, html, opts, &mut resources);
    ParseOutput { dom, resources }
}

/// Parses a full HTML document, appending discovered resources to `discovered`.
pub fn parse_document_full(
    html: &str,
    opts: &ParseOptions,
    discovered: &mut Vec<DiscoveredResource>,
) -> DomTree {
    let mut dom = DomTree::new();
    treebuilder::parse_document_into(&mut dom, NodeId::ROOT, html, opts, discovered);
    dom
}

/// Parses an inert HTML document into a detached `Document` node inside `dom`
/// (used by `DOMParser`). Scripts are never executed by the caller; parsing
/// uses the non-scripting HTML rules and returns the new document node.
pub fn parse_inert_html_document(dom: &mut DomTree, html: &str) -> NodeId {
    let root = dom.create_document(QuirksMode::NoQuirks);
    let opts = ParseOptions::default();
    let mut resources = Vec::new();
    treebuilder::parse_document_into(dom, root, html, &opts, &mut resources);
    root
}

/// Parses `html` as a fragment and **replaces** the existing children of
/// `parent` with the parsed nodes (the `innerHTML` operation). The parent's
/// tag name determines the fragment parsing context.
pub fn parse_fragment_into(dom: &mut DomTree, parent: NodeId, html: &str) {
    let opts = ParseOptions::default();
    treebuilder::parse_fragment_into(dom, parent, html, &opts);
}

/// Parses `html` in the context of `context_tag` (e.g. `"div"`, `"table"`,
/// `"tbody"`, `"tr"`, `"select"`, `"textarea"`) and returns a tree whose
/// document root holds the parsed fragment nodes.
pub fn parse_fragment(html: &str, context_tag: &str) -> DomTree {
    let mut dom = DomTree::new();
    let opts = ParseOptions::default();
    treebuilder::parse_fragment_tree(&mut dom, context_tag, html, &opts);
    dom
}
