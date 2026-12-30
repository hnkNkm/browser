#![forbid(unsafe_code)]
//! Arena-based DOM tree for the Browser engine.
//!
//! All nodes live in a single `Vec<Node>` owned by [`DomTree`]; relationships are
//! `NodeId` indices, so dropping a `DomTree` frees the whole document at once
//! with no reference cycles. `NodeId(0)` is always the document root.
//!
//! Inline styles are intentionally *not* parsed here: the raw `style` attribute
//! is exposed through [`ElementData::inline_style`] so `browser-css` can depend
//! on `browser-dom` without creating a dependency cycle.

use bitflags::bitflags;
use browser_common::memory::MemoryUsage;
use smallvec::SmallVec;

mod interner;
mod serialize;
#[cfg(test)]
mod tests;
mod tree;

pub use browser_common::{Atom, NodeId};
pub use interner::{
    BUTTON_ATOM, CLASS_ATOM, DISABLED_ATOM, EMPTY_ATOM, HREF_ATOM, ID_ATOM, INPUT_ATOM, LINK_ATOM,
    MEDIA_ATOM, NAME_ATOM, OPTION_ATOM, REL_ATOM, SELECT_ATOM, SLOT_ATOM, STYLE_ATOM,
    StringInterner, TEMPLATE_ATOM, TEXTAREA_ATOM,
};
pub use tree::{ChildIdIter, DomTree, ElementChildIter};

/// Hard default limit for the number of nodes in a document (DoS defence).
pub const MAX_NODES: usize = 500_000;
/// Hard default limit for element nesting depth (DoS defence).
pub const MAX_DEPTH: usize = 512;

/// Document quirks mode determined by the doctype.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum QuirksMode {
    /// Standards mode.
    #[default]
    NoQuirks,
    /// Quirks mode (no doctype, HTML 3.2, ...).
    Quirks,
    /// Limited quirks (almost standards) mode.
    LimitedQuirks,
}

/// Element namespace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Namespace {
    /// HTML namespace.
    #[default]
    Html,
    /// SVG namespace.
    Svg,
    /// MathML namespace.
    MathMl,
    /// Generic XML (no specific HTML/SVG/MathML namespace).
    Xml,
}

/// A DOM attribute: interned name plus string value.
#[derive(Debug, Clone, PartialEq)]
pub struct Attribute {
    /// Interned attribute name (lowercase ASCII for HTML elements).
    pub name: Atom,
    /// Attribute value.
    pub value: String,
}

bitflags! {
    /// Per-node dirty and interaction flags.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
    pub struct NodeFlags: u16 {
        /// Style needs to be recomputed for this node.
        const DIRTY_STYLE = 1 << 0;
        /// Layout needs to be recomputed for this node.
        const DIRTY_LAYOUT = 1 << 1;
        /// Pointer is hovering this node.
        const IS_HOVERED = 1 << 2;
        /// Node has keyboard focus.
        const IS_FOCUSED = 1 << 3;
        /// Pointer is actively pressing this node.
        const IS_ACTIVE = 1 << 4;
        /// Link has been visited.
        const IS_VISITED = 1 << 5;
        /// Custom element has been defined/upgraded (for `:defined`).
        const IS_DEFINED = 1 << 6;
    }
}

impl NodeFlags {
    /// Returns true when `DIRTY_STYLE` is set.
    pub fn dirty_style(self) -> bool {
        self.contains(Self::DIRTY_STYLE)
    }

    /// Sets or clears `DIRTY_STYLE`.
    pub fn set_dirty_style(&mut self, value: bool) {
        self.set(Self::DIRTY_STYLE, value);
    }

    /// Returns true when `DIRTY_LAYOUT` is set.
    pub fn dirty_layout(self) -> bool {
        self.contains(Self::DIRTY_LAYOUT)
    }

    /// Sets or clears `DIRTY_LAYOUT`.
    pub fn set_dirty_layout(&mut self, value: bool) {
        self.set(Self::DIRTY_LAYOUT, value);
    }

    /// Returns true when `IS_HOVERED` is set.
    pub fn hovered(self) -> bool {
        self.contains(Self::IS_HOVERED)
    }

    /// Sets or clears `IS_HOVERED`.
    pub fn set_hovered(&mut self, value: bool) {
        self.set(Self::IS_HOVERED, value);
    }

    /// Returns true when `IS_FOCUSED` is set.
    pub fn focused(self) -> bool {
        self.contains(Self::IS_FOCUSED)
    }

    /// Sets or clears `IS_FOCUSED`.
    pub fn set_focused(&mut self, value: bool) {
        self.set(Self::IS_FOCUSED, value);
    }

    /// Returns true when `IS_ACTIVE` is set.
    pub fn active(self) -> bool {
        self.contains(Self::IS_ACTIVE)
    }

    /// Sets or clears `IS_ACTIVE`.
    pub fn set_active(&mut self, value: bool) {
        self.set(Self::IS_ACTIVE, value);
    }

    /// Returns true when `IS_VISITED` is set.
    pub fn visited(self) -> bool {
        self.contains(Self::IS_VISITED)
    }

    /// Sets or clears `IS_VISITED`.
    pub fn set_visited(&mut self, value: bool) {
        self.set(Self::IS_VISITED, value);
    }

    /// Returns true when `IS_DEFINED` is set.
    pub fn defined(self) -> bool {
        self.contains(Self::IS_DEFINED)
    }

    /// Sets or clears `IS_DEFINED`.
    pub fn set_defined(&mut self, value: bool) {
        self.set(Self::IS_DEFINED, value);
    }
}

/// One entry of a `<select>` option list.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SelectOption {
    /// Submission value (`value` attribute or label fallback).
    pub value: String,
    /// Human readable label.
    pub label: String,
    /// Initially selected state.
    pub selected: bool,
}

/// Native form-control interaction state (see docs/05 forms).
#[derive(Debug, Clone, PartialEq)]
pub enum FormControlState {
    /// Single-line `<input>` (`text`, `search`, `url`, `email`, `number`, `password`, `hidden`, ...).
    Text {
        /// Current value.
        value: String,
        /// Caret byte/char offset into `value`.
        cursor: usize,
        /// Optional selection range `(start, end)`.
        selection: Option<(usize, usize)>,
        /// Placeholder text.
        placeholder: String,
        /// Lowercased input type (default `"text"`).
        input_type: String,
    },
    /// Multi-line `<textarea>`.
    TextArea {
        /// Current value.
        value: String,
        /// Caret offset.
        cursor: usize,
        /// Optional selection range `(start, end)`.
        selection: Option<(usize, usize)>,
        /// Vertical scroll offset in CSS pixels.
        scroll_y: f32,
    },
    /// `<input type="checkbox">`.
    Checkbox {
        /// Checked state.
        checked: bool,
    },
    /// `<input type="radio">`.
    Radio {
        /// Checked state.
        checked: bool,
        /// Radio group name.
        name: String,
    },
    /// `<select>` with its options.
    Select {
        /// Index of the currently selected option.
        selected_index: usize,
        /// Dropdown open state.
        is_open: bool,
        /// Options in document order.
        options: Vec<SelectOption>,
    },
}

impl Default for FormControlState {
    fn default() -> Self {
        Self::Text {
            value: String::new(),
            cursor: 0,
            selection: None,
            placeholder: String::new(),
            input_type: "text".to_string(),
        }
    }
}

/// Element-specific node payload.
#[derive(Debug, Clone, PartialEq)]
pub struct ElementData {
    /// Interned local tag name.
    pub tag: Atom,
    /// Element namespace.
    pub namespace: Namespace,
    /// Cached `id` attribute (empty ids are stored as `None`).
    pub id: Option<Atom>,
    /// Cached whitespace-separated `class` tokens.
    pub classes: SmallVec<[Atom; 4]>,
    /// Raw attributes in source order.
    pub attrs: Vec<Attribute>,
    /// Native form-control state for form elements.
    pub form_state: Option<Box<FormControlState>>,
    /// Template contents fragment for HTML `<template>` elements.
    pub template_contents: Option<NodeId>,
    /// Attached shadow root, if any.
    pub shadow_root: Option<NodeId>,
}

impl ElementData {
    /// Returns the raw inline `style` attribute value, if present.
    ///
    /// Every [`StringInterner`] seeds `"style"` at [`STYLE_ATOM`], so the cached
    /// attribute name can be matched without access to the owning tree.
    pub fn inline_style(&self) -> Option<&str> {
        self.attrs
            .iter()
            .find(|a| a.name == STYLE_ATOM)
            .map(|a| a.value.as_str())
    }
}

/// Shadow root mode (`attachShadow({ mode })`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ShadowRootMode {
    /// `mode: "open"` — `Element.shadowRoot` exposes the root.
    #[default]
    Open,
    /// `mode: "closed"` — `Element.shadowRoot` is `null`.
    Closed,
}

/// Shadow root payload.
#[derive(Debug, Clone, PartialEq)]
pub struct ShadowRootData {
    /// Host element this shadow root is attached to.
    pub host: NodeId,
    /// Open or closed visibility mode.
    pub mode: ShadowRootMode,
}

/// Node payload.
#[derive(Debug, Clone, PartialEq)]
pub enum NodeData {
    /// Document root node.
    Document {
        /// Quirks mode of the document.
        quirks_mode: QuirksMode,
    },
    /// `<!DOCTYPE name>`.
    Doctype {
        /// Doctype name (lowercase for HTML).
        name: String,
    },
    /// Element node (boxed so text/comment/document nodes stay compact).
    Element(Box<ElementData>),
    /// Text node.
    Text(String),
    /// Comment node (content without `<!--` / `-->`).
    Comment(String),
    /// Document fragment (template contents, `createDocumentFragment`, ...).
    DocumentFragment,
    /// Shadow root attached to an element.
    ShadowRoot(ShadowRootData),
}

/// Arena node.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    /// Owner document id (or owning template element for a template-content
    /// fragment). Used when the node is detached from its tree root.
    pub owner: Option<NodeId>,
    /// Parent node id.
    pub parent: Option<NodeId>,
    /// First child node id.
    pub first_child: Option<NodeId>,
    /// Last child node id.
    pub last_child: Option<NodeId>,
    /// Previous sibling node id.
    pub prev_sibling: Option<NodeId>,
    /// Next sibling node id.
    pub next_sibling: Option<NodeId>,
    /// Dirty/interaction flags.
    pub flags: NodeFlags,
    /// Node payload.
    pub data: NodeData,
}

impl Node {
    fn new(data: NodeData) -> Self {
        Self {
            owner: None,
            parent: None,
            first_child: None,
            last_child: None,
            prev_sibling: None,
            next_sibling: None,
            flags: NodeFlags::DIRTY_STYLE | NodeFlags::DIRTY_LAYOUT,
            data,
        }
    }
}

/// Estimated heap bytes of a string's buffer.
pub(crate) fn string_bytes(s: &str) -> usize {
    s.len()
}

/// Estimate retained bytes for a form control state.
pub(crate) fn form_state_bytes(state: &FormControlState) -> usize {
    std::mem::size_of::<FormControlState>()
        + match state {
            FormControlState::Text {
                value,
                placeholder,
                input_type,
                ..
            } => string_bytes(value) + string_bytes(placeholder) + string_bytes(input_type),
            FormControlState::TextArea { value, .. } => string_bytes(value),
            FormControlState::Checkbox { .. } => 0,
            FormControlState::Radio { name, .. } => string_bytes(name),
            FormControlState::Select { options, .. } => {
                options.capacity() * std::mem::size_of::<SelectOption>()
                    + options
                        .iter()
                        .map(|o| string_bytes(&o.value) + string_bytes(&o.label))
                        .sum::<usize>()
            }
        }
}

/// Estimate retained bytes of one node's payload (excluding `Node` itself).
pub(crate) fn node_payload_bytes(node: &Node) -> usize {
    match &node.data {
        NodeData::Document { .. } | NodeData::DocumentFragment => 0,
        NodeData::ShadowRoot(_) => std::mem::size_of::<ShadowRootData>(),
        NodeData::Doctype { name } => string_bytes(name),
        NodeData::Text(t) | NodeData::Comment(t) => string_bytes(t),
        NodeData::Element(el) => {
            std::mem::size_of::<ElementData>()
                + el.attrs.capacity() * std::mem::size_of::<Attribute>()
                + el.attrs
                    .iter()
                    .map(|a| string_bytes(&a.value))
                    .sum::<usize>()
                + if el.classes.spilled() {
                    el.classes.capacity() * std::mem::size_of::<Atom>()
                } else {
                    0
                }
                + el.form_state.as_deref().map_or(0, form_state_bytes)
        }
    }
}

impl MemoryUsage for DomTree {
    fn estimated_bytes(&self) -> usize {
        let nodes = self.nodes.capacity() * std::mem::size_of::<Node>()
            + self.nodes.iter().map(node_payload_bytes).sum::<usize>();
        let free = self.free_list.capacity() * std::mem::size_of::<NodeId>();
        let freed = self.freed.capacity().div_ceil(8);
        let atoms = self.atoms.estimated_bytes();
        let id_index = self.id_index.capacity()
            * (std::mem::size_of::<Atom>() + std::mem::size_of::<SmallVec<[NodeId; 1]>>() + 8)
            + self
                .id_index
                .values()
                .filter(|v| v.spilled())
                .map(|v| v.capacity() * std::mem::size_of::<NodeId>())
                .sum::<usize>();
        let shadow_roots = self.shadow_root_nodes.capacity() * std::mem::size_of::<NodeId>();
        std::mem::size_of::<Self>() + nodes + free + freed + atoms + id_index + shadow_roots
    }
}
