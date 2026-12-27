//! Arena tree storage and mutation.

use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use browser_common::{Atom, NodeId};

use crate::interner::{CLASS_ATOM, ID_ATOM, StringInterner};
use crate::{
    Attribute, ElementData, FormControlState, MAX_DEPTH, Namespace, Node, NodeData, NodeFlags,
    QuirksMode, ShadowRootData, ShadowRootMode,
};

/// Arena-backed DOM document.
///
/// `NodeId(0)` is always the document root (`NodeData::Document`). Removed
/// nodes are simply detached and keep their slots; [`DomTree::destroy_subtree`]
/// explicitly reclaims slots through `free_list` for programs that churn large
/// subtrees. All operations tolerate stale or invalid `NodeId`s by returning
/// `None` / doing nothing.
#[derive(Debug, Clone)]
pub struct DomTree {
    /// Node storage; index `n` stores `NodeId(n)`.
    pub nodes: Vec<Node>,
    /// Reusable slots of destroyed nodes.
    pub free_list: Vec<NodeId>,
    /// Tag/attribute/class string interner.
    pub atoms: StringInterner,
    /// `#id` -> element lookup index.
    pub id_index: FxHashMap<String, NodeId>,
    /// Monotonic DOM mutation counter.
    pub generation: u64,
    /// Tombstones for destroyed slots (true = slot is free).
    pub(crate) freed: Vec<bool>,
}

impl Default for DomTree {
    fn default() -> Self {
        Self::new()
    }
}

impl DomTree {
    /// Creates a document tree containing only the document root at `NodeId(0)`.
    pub fn new() -> Self {
        let root = Node::new(NodeData::Document {
            quirks_mode: QuirksMode::NoQuirks,
        });
        Self {
            nodes: vec![root],
            free_list: Vec::new(),
            atoms: StringInterner::new(),
            id_index: FxHashMap::default(),
            generation: 0,
            freed: vec![false],
        }
    }

    /// Returns the node for `id`, or `None` for invalid/destroyed ids.
    pub fn node(&self, id: NodeId) -> Option<&Node> {
        let idx = id.index();
        if *self.freed.get(idx)? {
            return None;
        }
        self.nodes.get(idx)
    }

    /// Mutable variant of [`DomTree::node`].
    pub fn node_mut(&mut self, id: NodeId) -> Option<&mut Node> {
        let idx = id.index();
        if *self.freed.get(idx)? {
            return None;
        }
        self.nodes.get_mut(idx)
    }

    /// Raw slice of all allocated node slots (including free tombstones).
    pub fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    /// Number of allocated node slots (including the document root and free slots).
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Returns true if the tree has no nodes (never true for a valid tree).
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Current DOM mutation generation.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Increments the DOM mutation generation (wrapping).
    pub fn bump_generation(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }

    /// Interns a string, returning its `Atom`.
    pub fn intern(&mut self, text: &str) -> Atom {
        self.atoms.intern(text)
    }

    /// Resolves an `Atom` to its string (unknown handles resolve to `""`).
    pub fn resolve(&self, atom: Atom) -> &str {
        self.atoms.resolve(atom)
    }

    fn alloc_node(&mut self, data: NodeData) -> NodeId {
        self.alloc_node_owned(data, None)
    }

    fn alloc_node_owned(&mut self, data: NodeData, owner: Option<NodeId>) -> NodeId {
        while let Some(id) = self.free_list.pop() {
            let idx = id.index();
            if let Some(slot) = self.nodes.get_mut(idx) {
                if self.freed.get(idx).copied().unwrap_or(false) {
                    *slot = Node::new(data);
                    slot.owner = owner;
                    if let Some(f) = self.freed.get_mut(idx) {
                        *f = false;
                    }
                    self.bump_generation();
                    return id;
                }
            }
        }
        let id = NodeId(self.nodes.len() as u32);
        let mut node = Node::new(data);
        node.owner = owner;
        self.nodes.push(node);
        self.freed.push(false);
        self.bump_generation();
        id
    }

    /// Creates a detached element in the HTML namespace, owned by the main
    /// document.
    pub fn create_element(&mut self, tag: &str) -> NodeId {
        self.create_element_ns(tag, Namespace::Html)
    }

    /// Creates a detached element in the given namespace, owned by the main
    /// document.
    pub fn create_element_ns(&mut self, tag: &str, ns: Namespace) -> NodeId {
        self.create_element_ns_owned(NodeId::ROOT, tag, ns)
    }

    /// Creates a detached element owned by `owner` (a document node or another
    /// node whose owner document should be inherited).
    pub fn create_element_ns_owned(&mut self, owner: NodeId, tag: &str, ns: Namespace) -> NodeId {
        let tag_atom = self.intern(tag);
        let id = self.alloc_node_owned(
            NodeData::Element(ElementData {
                tag: tag_atom,
                namespace: ns,
                id: None,
                classes: SmallVec::new(),
                attrs: Vec::new(),
                form_state: None,
                template_contents: None,
                shadow_root: None,
            }),
            Some(owner),
        );
        if ns == Namespace::Html && tag.eq_ignore_ascii_case("template") {
            let fragment = self.create_fragment_in(id);
            if let Some(NodeData::Element(el)) = self.node_mut(id).map(|n| &mut n.data) {
                el.template_contents = Some(fragment);
            }
            self.bump_generation();
        }
        id
    }

    /// Creates a detached element owned by `owner`.
    pub fn create_element_owned(&mut self, owner: NodeId, tag: &str) -> NodeId {
        self.create_element_ns_owned(owner, tag, Namespace::Html)
    }

    /// Creates a detached text node owned by the main document.
    pub fn create_text(&mut self, text: &str) -> NodeId {
        self.create_text_owned(NodeId::ROOT, text)
    }

    /// Creates a detached text node owned by `owner`.
    pub fn create_text_owned(&mut self, owner: NodeId, text: &str) -> NodeId {
        self.alloc_node_owned(NodeData::Text(text.to_string()), Some(owner))
    }

    /// Creates a detached comment node owned by the main document.
    pub fn create_comment(&mut self, text: &str) -> NodeId {
        self.create_comment_owned(NodeId::ROOT, text)
    }

    /// Creates a detached comment node owned by `owner`.
    pub fn create_comment_owned(&mut self, owner: NodeId, text: &str) -> NodeId {
        self.alloc_node_owned(NodeData::Comment(text.to_string()), Some(owner))
    }

    /// Creates a detached doctype node.
    pub fn create_doctype(&mut self, name: &str) -> NodeId {
        self.alloc_node(NodeData::Doctype {
            name: name.to_string(),
        })
    }

    /// Creates a detached document node (for `DOMParser` and
    /// `document.implementation`).
    pub fn create_document(&mut self, quirks_mode: QuirksMode) -> NodeId {
        self.alloc_node(NodeData::Document { quirks_mode })
    }

    /// Creates an empty document fragment owned by the main document.
    pub fn create_fragment(&mut self) -> NodeId {
        self.create_fragment_in(NodeId::ROOT)
    }

    /// Creates an empty document fragment owned by `owner` (a document node or
    /// a template element).
    pub fn create_fragment_in(&mut self, owner: NodeId) -> NodeId {
        self.alloc_node_owned(NodeData::DocumentFragment, Some(owner))
    }

    /// Returns the template contents fragment of an HTML `<template>` element.
    pub fn template_content(&self, template: NodeId) -> Option<NodeId> {
        let fragment = self.element_data(template)?.template_contents?;
        matches!(
            self.node(fragment).map(|n| &n.data),
            Some(NodeData::DocumentFragment)
        )
        .then_some(fragment)
    }

    /// Associates `fragment` as the template contents of `template`.
    pub fn set_template_contents(&mut self, template: NodeId, fragment: NodeId) -> bool {
        let valid_fragment = matches!(
            self.node(fragment).map(|n| &n.data),
            Some(NodeData::DocumentFragment)
        );
        if !valid_fragment || !self.is_element(template) {
            return false;
        }
        if let Some(node) = self.node_mut(fragment) {
            node.owner = Some(template);
        }
        if let Some(NodeData::Element(el)) = self.node_mut(template).map(|n| &mut n.data) {
            el.template_contents = Some(fragment);
        }
        self.bump_generation();
        true
    }

    /// Attaches a new shadow root to `host`.
    ///
    /// Returns `None` when `host` is not a valid shadow host, already has a
    /// shadow root, or is not an element.
    pub fn attach_shadow(&mut self, host: NodeId, mode: ShadowRootMode) -> Option<NodeId> {
        let tag = {
            let el = self.element_data(host)?;
            if el.shadow_root.is_some() {
                return None;
            }
            if el.namespace != Namespace::Html {
                return None;
            }
            self.resolve(el.tag).to_ascii_lowercase()
        };
        let valid_host = tag.contains('-')
            || matches!(
                tag.as_str(),
                "article"
                    | "aside"
                    | "blockquote"
                    | "body"
                    | "div"
                    | "footer"
                    | "h1"
                    | "h2"
                    | "h3"
                    | "h4"
                    | "h5"
                    | "h6"
                    | "header"
                    | "main"
                    | "nav"
                    | "p"
                    | "section"
                    | "span"
            );
        if !valid_host {
            return None;
        }
        let doc = self.owner_document_of(host).unwrap_or(NodeId::ROOT);
        let root = self.alloc_node_owned(
            NodeData::ShadowRoot(ShadowRootData { host, mode }),
            Some(doc),
        );
        if let Some(NodeData::Element(el)) = self.node_mut(host).map(|n| &mut n.data) {
            el.shadow_root = Some(root);
        }
        self.bump_generation();
        Some(root)
    }

    /// Returns the shadow root attached to `host`, if any.
    pub fn shadow_root(&self, host: NodeId) -> Option<NodeId> {
        let root = self.element_data(host)?.shadow_root?;
        match self.node(root).map(|n| &n.data) {
            Some(NodeData::ShadowRoot(data)) if data.host == host => Some(root),
            _ => None,
        }
    }

    /// Returns the host element of a shadow root.
    pub fn shadow_host(&self, root: NodeId) -> Option<NodeId> {
        match self.node(root).map(|n| &n.data) {
            Some(NodeData::ShadowRoot(data)) => Some(data.host),
            _ => None,
        }
    }

    /// Returns the mode of a shadow root.
    pub fn shadow_root_mode(&self, root: NodeId) -> Option<ShadowRootMode> {
        match self.node(root).map(|n| &n.data) {
            Some(NodeData::ShadowRoot(data)) => Some(data.mode),
            _ => None,
        }
    }

    /// Returns true when `id` is a shadow root node.
    pub fn is_shadow_root(&self, id: NodeId) -> bool {
        matches!(
            self.node(id).map(|n| &n.data),
            Some(NodeData::ShadowRoot(_))
        )
    }

    /// Returns all attached shadow roots (open and closed), in allocation
    /// order. Detached/inert roots are included; callers can filter with
    /// [`DomTree::is_connected`].
    pub fn shadow_roots(&self) -> Vec<NodeId> {
        let mut out = Vec::new();
        for idx in 0..self.nodes.len() {
            let id = NodeId(idx as u32);
            if self.is_shadow_root(id) {
                out.push(id);
            }
        }
        out
    }

    /// Returns all `<slot>` elements in every tree, in allocation order.
    pub fn slot_elements(&self) -> Vec<NodeId> {
        let mut out = Vec::new();
        for idx in 0..self.nodes.len() {
            let id = NodeId(idx as u32);
            if self
                .tag_name(id)
                .is_some_and(|tag| tag.eq_ignore_ascii_case("slot"))
            {
                out.push(id);
            }
        }
        out
    }

    /// Returns true when `id` lives inside a shadow tree (including a shadow
    /// root itself).
    pub fn is_in_shadow_tree(&self, id: NodeId) -> bool {
        self.tree_root(id)
            .is_some_and(|root| self.is_shadow_root(root))
    }

    /// Flat-tree children of `node`.
    ///
    /// A host with a shadow root exposes its shadow root's children; a slot in
    /// a shadow tree exposes its assigned light nodes or its fallback children;
    /// all other nodes expose their regular DOM children.
    pub fn flat_child_ids(&self, node: NodeId) -> Vec<NodeId> {
        if let Some(el) = self.element_data(node) {
            if let Some(root) = el.shadow_root {
                if self.is_shadow_root(root) {
                    return self.child_ids(root);
                }
            }
        }
        if self
            .tag_name(node)
            .is_some_and(|tag| tag.eq_ignore_ascii_case("slot"))
            && self
                .tree_root(node)
                .is_some_and(|root| self.is_shadow_root(root))
        {
            let assigned = self.assigned_nodes(node);
            if !assigned.is_empty() {
                return assigned;
            }
        }
        self.child_ids(node)
    }

    /// Light-tree nodes assigned to a `<slot>` in a shadow tree.
    pub fn assigned_nodes(&self, slot: NodeId) -> Vec<NodeId> {
        if !self
            .tag_name(slot)
            .is_some_and(|tag| tag.eq_ignore_ascii_case("slot"))
        {
            return Vec::new();
        }
        let Some(root) = self.tree_root(slot) else {
            return Vec::new();
        };
        let Some(host) = self.shadow_host(root) else {
            return Vec::new();
        };
        let name = self.get_attribute(slot, "name").unwrap_or("");
        // Only the first slot in tree order with a given name receives
        // assignment; later same-named slots use their fallback content.
        let first_slot = self.descendants(root).into_iter().find(|&candidate| {
            self.tag_name(candidate)
                .is_some_and(|tag| tag.eq_ignore_ascii_case("slot"))
                && self.get_attribute(candidate, "name").unwrap_or("") == name
        });
        if first_slot != Some(slot) {
            return Vec::new();
        }
        let mut out = Vec::new();
        for child in self.child_ids(host) {
            match self.node(child).map(|n| &n.data) {
                Some(NodeData::Element(_)) => {
                    if self.get_attribute(child, "slot").unwrap_or("") == name {
                        out.push(child);
                    }
                }
                Some(NodeData::Text(_)) if name.is_empty() => out.push(child),
                _ => {}
            }
        }
        out
    }

    /// Slot in the shadow tree of `node`'s host to which `node` is assigned.
    pub fn assigned_slot(&self, node: NodeId) -> Option<NodeId> {
        let parent = self.parent(node)?;
        let root = self.shadow_root(parent)?;
        if !matches!(
            self.node(node).map(|n| &n.data),
            Some(NodeData::Element(_) | NodeData::Text(_))
        ) {
            return None;
        }
        self.descendants(root).into_iter().find(|&slot| {
            self.tag_name(slot)
                .is_some_and(|tag| tag.eq_ignore_ascii_case("slot"))
                && self.assigned_nodes(slot).contains(&node)
        })
    }

    /// Preorder traversal of the flat tree rooted at `root`.
    pub fn flat_descendants(&self, root: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        if self.node(root).is_none() {
            return out;
        }
        let mut stack = self.flat_child_ids(root);
        stack.reverse();
        let limit = self.nodes.len().saturating_mul(2).saturating_add(16);
        while let Some(node) = stack.pop() {
            if out.len() >= limit {
                break;
            }
            out.push(node);
            let mut children = self.flat_child_ids(node);
            children.reverse();
            stack.extend(children);
        }
        out
    }

    /// Whether an element is `:defined`: built-in HTML elements are always
    /// defined; hyphenated custom elements only after being marked.
    pub fn is_defined(&self, id: NodeId) -> bool {
        let Some(node) = self.node(id) else {
            return false;
        };
        let NodeData::Element(el) = &node.data else {
            return false;
        };
        if el.namespace == Namespace::Html && self.resolve(el.tag).contains('-') {
            node.flags.defined()
        } else {
            true
        }
    }

    /// Marks a custom element as defined/upgraded. Bumps the DOM generation
    /// when the flag changes so `:defined` styles are recomputed.
    pub fn mark_defined(&mut self, id: NodeId) -> bool {
        let Some(node) = self.node_mut(id) else {
            return false;
        };
        if !matches!(node.data, NodeData::Element(_)) {
            return false;
        }
        if !node.flags.defined() {
            node.flags.set_defined(true);
            self.bump_generation();
        }
        true
    }

    fn can_have_children(&self, id: NodeId) -> bool {
        matches!(
            self.node(id).map(|n| &n.data),
            Some(
                NodeData::Document { .. }
                    | NodeData::Element(_)
                    | NodeData::DocumentFragment
                    | NodeData::ShadowRoot(_)
            )
        )
    }

    fn would_create_shadow_cycle(&self, parent: NodeId, child: NodeId) -> bool {
        if self.is_shadow_root(child) {
            return true;
        }
        let Some(root) = self.tree_root(parent) else {
            return false;
        };
        let Some(host) = self.shadow_host(root) else {
            return false;
        };
        self.is_ancestor_or_self(child, host)
    }

    fn is_ancestor_or_self(&self, ancestor: NodeId, mut node: NodeId) -> bool {
        let mut steps = 0usize;
        loop {
            if node == ancestor {
                return true;
            }
            let Some(parent) = self.parent(node) else {
                return false;
            };
            node = parent;
            steps += 1;
            if steps > self.nodes.len() {
                return false;
            }
        }
    }

    /// Appends `child` as the last child of `parent` (detaching it from any old
    /// parent first). No-op when either id is invalid, `child` is the document
    /// root, the move would create a cycle, or `parent` cannot contain children.
    pub fn append_child(&mut self, parent: NodeId, child: NodeId) {
        if parent == child || child == NodeId::ROOT {
            return;
        }
        if self.node(parent).is_none() || self.node(child).is_none() {
            return;
        }
        if !self.can_have_children(parent)
            || self.is_ancestor_or_self(child, parent)
            || self.would_create_shadow_cycle(parent, child)
        {
            return;
        }
        self.detach(child);
        let last = self.node(parent).and_then(|n| n.last_child);
        if let Some(n) = self.node_mut(child) {
            n.parent = Some(parent);
            n.prev_sibling = last;
            n.next_sibling = None;
        }
        if let Some(p) = self.node_mut(parent) {
            p.last_child = Some(child);
            if p.first_child.is_none() {
                p.first_child = Some(child);
            }
        }
        if let Some(last) = last {
            if let Some(n) = self.node_mut(last) {
                n.next_sibling = Some(child);
            }
        }
        self.bump_generation();
    }

    /// Inserts `child` before `reference` inside `parent`. `None` appends.
    /// Falls back to appending when `reference` is not a child of `parent`.
    pub fn insert_before(&mut self, parent: NodeId, child: NodeId, reference: Option<NodeId>) {
        let Some(reference) = reference else {
            self.append_child(parent, child);
            return;
        };
        if reference == child {
            return;
        }
        if parent == child
            || child == NodeId::ROOT
            || self.node(parent).is_none()
            || self.node(child).is_none()
            || self.node(reference).is_none()
        {
            return;
        }
        if !self.can_have_children(parent)
            || self.is_ancestor_or_self(child, parent)
            || self.would_create_shadow_cycle(parent, child)
        {
            return;
        }
        if self.parent(reference) != Some(parent) {
            self.append_child(parent, child);
            return;
        }
        self.detach(child);
        let prev = self.prev_sibling(reference);
        if let Some(n) = self.node_mut(child) {
            n.parent = Some(parent);
            n.prev_sibling = prev;
            n.next_sibling = Some(reference);
        }
        if let Some(p) = self.node_mut(reference) {
            p.prev_sibling = Some(child);
        }
        match prev {
            Some(prev) => {
                if let Some(n) = self.node_mut(prev) {
                    n.next_sibling = Some(child);
                }
            }
            None => {
                if let Some(p) = self.node_mut(parent) {
                    p.first_child = Some(child);
                }
            }
        }
        self.bump_generation();
    }

    /// Detaches `child` from its parent. No-op if `child` has no parent.
    pub fn detach(&mut self, child: NodeId) {
        let Some(node) = self.node(child) else {
            return;
        };
        if matches!(node.data, NodeData::ShadowRoot(_)) {
            return;
        }
        let Some(parent) = node.parent else {
            return;
        };
        let prev = node.prev_sibling;
        let next = node.next_sibling;
        if let Some(p) = self.node_mut(parent) {
            if p.first_child == Some(child) {
                p.first_child = next;
            }
            if p.last_child == Some(child) {
                p.last_child = prev;
            }
        }
        if let Some(prev) = prev {
            if let Some(n) = self.node_mut(prev) {
                n.next_sibling = next;
            }
        }
        if let Some(next) = next {
            if let Some(n) = self.node_mut(next) {
                n.prev_sibling = prev;
            }
        }
        if let Some(n) = self.node_mut(child) {
            n.parent = None;
            n.prev_sibling = None;
            n.next_sibling = None;
        }
        self.bump_generation();
    }

    /// Removes `child` from `parent`, only when `child` really is a child of
    /// `parent`.
    pub fn remove_child(&mut self, parent: NodeId, child: NodeId) {
        if self.parent(child) != Some(parent) {
            return;
        }
        self.detach(child);
    }

    /// Moves every child of `from` to `to`, preserving order.
    pub fn reparent_children(&mut self, from: NodeId, to: NodeId) {
        if from == to || self.node(from).is_none() || self.node(to).is_none() {
            return;
        }
        if !self.can_have_children(to) {
            return;
        }
        let children = self.child_ids(from);
        for child in children {
            self.append_child(to, child);
        }
    }

    /// Detaches and destroys the subtree rooted at `root`, reclaiming slots into
    /// `free_list` and purging its entries from `id_index`. Returns the number of
    /// nodes freed.
    pub fn destroy_subtree(&mut self, root: NodeId) -> usize {
        if root == NodeId::ROOT || self.node(root).is_none() {
            return 0;
        }
        self.detach(root);
        let mut stack = vec![root];
        let mut ids = Vec::new();
        while let Some(id) = stack.pop() {
            if self.node(id).is_none() {
                continue;
            }
            ids.push(id);
            let mut children = self.child_ids(id);
            children.reverse();
            stack.extend(children);
            if let Some(host) = self.shadow_host(id) {
                if let Some(NodeData::Element(el)) = self.node_mut(host).map(|n| &mut n.data) {
                    if el.shadow_root == Some(id) {
                        el.shadow_root = None;
                    }
                }
            }
            if let Some(NodeData::Element(el)) = self.node(id).map(|n| &n.data) {
                if let Some(fragment) = el.template_contents {
                    stack.push(fragment);
                }
                if let Some(shadow) = el.shadow_root {
                    stack.push(shadow);
                }
            }
        }
        let mut freed_count = 0usize;
        for id in ids {
            if let Some(node) = self.node(id).cloned() {
                if let NodeData::Element(el) = &node.data {
                    if let Some(atom) = el.id {
                        let text = self.atoms.resolve(atom).to_string();
                        if self.id_index.get(&text) == Some(&id) {
                            self.id_index.remove(&text);
                        }
                    }
                }
            }
            let idx = id.index();
            if let Some(slot) = self.nodes.get_mut(idx) {
                *slot = Node::new(NodeData::Comment(String::new()));
            }
            if let Some(f) = self.freed.get_mut(idx) {
                *f = true;
            }
            self.free_list.push(id);
            freed_count += 1;
        }
        if freed_count > 0 {
            self.bump_generation();
        }
        freed_count
    }

    fn normalize_attr_name(&self, elem: NodeId, name: &str) -> Option<String> {
        let ns = match self.node(elem).map(|n| &n.data) {
            Some(NodeData::Element(el)) => el.namespace,
            _ => return None,
        };
        if ns == Namespace::Html {
            Some(name.to_ascii_lowercase())
        } else {
            Some(name.to_string())
        }
    }

    /// Sets (or adds) an attribute, keeping `id`, `classes` and `id_index` in sync.
    pub fn set_attribute(&mut self, elem: NodeId, name: &str, value: &str) {
        let Some(norm_name) = self.normalize_attr_name(elem, name) else {
            return;
        };
        let index_global_id =
            self.owner_document_of(elem) == Some(NodeId::ROOT) && !self.is_in_shadow_tree(elem);
        let atom = self.intern(&norm_name);
        let new_id_atom = if atom == ID_ATOM && !value.is_empty() {
            Some(self.intern(value))
        } else {
            None
        };
        let new_classes: Option<SmallVec<[Atom; 4]>> = if atom == CLASS_ATOM {
            Some(
                value
                    .split_whitespace()
                    .map(|c| self.atoms.intern(c))
                    .collect(),
            )
        } else {
            None
        };
        let old_id_text = if atom == ID_ATOM {
            match self.node(elem).map(|n| &n.data) {
                Some(NodeData::Element(el)) => el
                    .id
                    .map(|a| self.atoms.resolve(a).to_string())
                    .filter(|s| !s.is_empty()),
                _ => None,
            }
        } else {
            None
        };
        let Some(NodeData::Element(el)) = self.node_mut(elem).map(|n| &mut n.data) else {
            return;
        };
        if let Some(existing) = el.attrs.iter_mut().find(|a| a.name == atom) {
            existing.value.clear();
            existing.value.push_str(value);
        } else {
            el.attrs.push(Attribute {
                name: atom,
                value: value.to_string(),
            });
        }
        if atom == ID_ATOM {
            el.id = new_id_atom;
        }
        if let Some(classes) = new_classes {
            el.classes = classes;
        }
        if atom == ID_ATOM {
            if let Some(old) = old_id_text {
                if self.id_index.get(&old) == Some(&elem) {
                    self.id_index.remove(&old);
                }
            }
            if new_id_atom.is_some() && index_global_id {
                self.id_index.insert(value.to_string(), elem);
            }
        }
        self.bump_generation();
    }

    /// Returns an attribute value, matching case-insensitively for HTML elements.
    pub fn get_attribute(&self, elem: NodeId, name: &str) -> Option<&str> {
        let Some(NodeData::Element(el)) = self.node(elem).map(|n| &n.data) else {
            return None;
        };
        let lookup_name = if el.namespace == Namespace::Html {
            name.to_ascii_lowercase()
        } else {
            name.to_string()
        };
        let atom = self.atoms.lookup(&lookup_name)?;
        el.attrs
            .iter()
            .find(|a| a.name == atom)
            .map(|a| a.value.as_str())
    }

    /// Returns true when the element carries the attribute.
    pub fn has_attribute(&self, elem: NodeId, name: &str) -> bool {
        self.get_attribute(elem, name).is_some()
    }

    /// Removes an attribute, updating cached `id`/`classes` and `id_index`.
    pub fn remove_attribute(&mut self, elem: NodeId, name: &str) {
        let Some(norm_name) = self.normalize_attr_name(elem, name) else {
            return;
        };
        let Some(atom) = self.atoms.lookup(&norm_name) else {
            return;
        };
        let old_id_text = if atom == ID_ATOM {
            match self.node(elem).map(|n| &n.data) {
                Some(NodeData::Element(el)) => el
                    .id
                    .map(|a| self.atoms.resolve(a).to_string())
                    .filter(|s| !s.is_empty()),
                _ => None,
            }
        } else {
            None
        };
        let Some(NodeData::Element(el)) = self.node_mut(elem).map(|n| &mut n.data) else {
            return;
        };
        let Some(pos) = el.attrs.iter().position(|a| a.name == atom) else {
            return;
        };
        el.attrs.remove(pos);
        if atom == ID_ATOM {
            el.id = None;
        } else if atom == CLASS_ATOM {
            el.classes.clear();
        }
        if let Some(old) = old_id_text {
            if self.id_index.get(&old) == Some(&elem) {
                self.id_index.remove(&old);
            }
        }
        self.bump_generation();
    }

    /// Returns the attributes slice (empty for non-elements).
    pub fn attributes(&self, elem: NodeId) -> &[Attribute] {
        match self.node(elem).map(|n| &n.data) {
            Some(NodeData::Element(el)) => &el.attrs,
            _ => &[],
        }
    }

    /// Returns the element's local tag name, or `None` for non-elements.
    pub fn tag_name(&self, id: NodeId) -> Option<&str> {
        match self.node(id).map(|n| &n.data) {
            Some(NodeData::Element(el)) => Some(self.resolve(el.tag)),
            _ => None,
        }
    }

    /// Returns the element payload.
    pub fn element_data(&self, id: NodeId) -> Option<&ElementData> {
        match self.node(id).map(|n| &n.data) {
            Some(NodeData::Element(el)) => Some(el),
            _ => None,
        }
    }

    /// Returns a mutable element payload.
    pub fn element_data_mut(&mut self, id: NodeId) -> Option<&mut ElementData> {
        match self.node_mut(id).map(|n| &mut n.data) {
            Some(NodeData::Element(el)) => Some(el),
            _ => None,
        }
    }

    /// Parent accessor.
    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        self.node(id)?.parent
    }

    /// First child accessor.
    pub fn first_child(&self, id: NodeId) -> Option<NodeId> {
        self.node(id)?.first_child
    }

    /// Last child accessor.
    pub fn last_child(&self, id: NodeId) -> Option<NodeId> {
        self.node(id)?.last_child
    }

    /// Previous sibling accessor.
    pub fn prev_sibling(&self, id: NodeId) -> Option<NodeId> {
        self.node(id)?.prev_sibling
    }

    /// Next sibling accessor.
    pub fn next_sibling(&self, id: NodeId) -> Option<NodeId> {
        self.node(id)?.next_sibling
    }

    /// Collects all child ids in order.
    pub fn child_ids(&self, id: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let Some(node) = self.node(id) else {
            return out;
        };
        let mut cur = node.first_child;
        let mut steps = 0usize;
        let limit = self.nodes.len() + 1;
        while let Some(child) = cur {
            if steps >= limit {
                break;
            }
            out.push(child);
            steps += 1;
            cur = self.next_sibling(child);
        }
        out
    }

    /// Alias of [`DomTree::child_ids`].
    pub fn children(&self, id: NodeId) -> Vec<NodeId> {
        self.child_ids(id)
    }

    /// Collects child ids that are elements.
    pub fn element_children(&self, id: NodeId) -> Vec<NodeId> {
        self.child_ids(id)
            .into_iter()
            .filter(|c| self.is_element(*c))
            .collect()
    }

    /// Collects descendants of `id` in preorder (excluding `id` itself).
    pub fn descendants(&self, id: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        if self.node(id).is_none() {
            return out;
        }
        let mut stack: Vec<NodeId> = self.child_ids(id);
        stack.reverse();
        let max = self.nodes.len() + 1;
        while let Some(cur) = stack.pop() {
            if out.len() >= max {
                break;
            }
            out.push(cur);
            let mut children = self.child_ids(cur);
            children.reverse();
            stack.extend(children);
        }
        out
    }

    /// Concatenates descendant text nodes (returns own text for a text node).
    pub fn text_content(&self, id: NodeId) -> String {
        match self.node(id).map(|n| &n.data) {
            Some(NodeData::Text(t)) => return t.clone(),
            Some(
                NodeData::Document { .. }
                | NodeData::Element(_)
                | NodeData::DocumentFragment
                | NodeData::ShadowRoot(_),
            ) => {}
            _ => return String::new(),
        }
        let mut out = String::new();
        for desc in self.descendants(id) {
            if let Some(NodeData::Text(t)) = self.node(desc).map(|n| &n.data) {
                out.push_str(t);
            }
        }
        out
    }

    /// Returns true when `id` refers to an element node.
    pub fn is_element(&self, id: NodeId) -> bool {
        matches!(self.node(id).map(|n| &n.data), Some(NodeData::Element(_)))
    }

    /// Returns true when `id` is connected to the main document root,
    /// including nodes inside connected shadow trees.
    pub fn is_connected(&self, mut id: NodeId) -> bool {
        let mut steps = 0usize;
        loop {
            let Some(node) = self.node(id) else {
                return false;
            };
            if id == NodeId::ROOT {
                return true;
            }
            if let NodeData::ShadowRoot(data) = &node.data {
                id = data.host;
            } else if let Some(parent) = node.parent {
                id = parent;
            } else {
                return false;
            }
            steps += 1;
            if steps > self.nodes.len().saturating_mul(2).saturating_add(16) {
                return false;
            }
        }
    }

    /// Whether `id` is in a document tree (including connected shadow trees).
    pub fn is_in_document_tree(&self, id: NodeId) -> bool {
        self.is_connected(id)
    }

    /// Returns the top-most node of the tree containing `id` (the document
    /// root, a detached document, a fragment, or a detached element).
    pub fn tree_root(&self, mut id: NodeId) -> Option<NodeId> {
        self.node(id)?;
        let mut steps = 0usize;
        while let Some(parent) = self.parent(id) {
            if self.node(parent).is_none() {
                break;
            }
            id = parent;
            steps += 1;
            if steps > self.nodes.len() {
                break;
            }
        }
        Some(id)
    }

    /// Resolves the owner document of a node (main document root or a detached
    /// document node). Returns `None` for invalid nodes.
    pub fn owner_document_of(&self, id: NodeId) -> Option<NodeId> {
        self.resolve_owner_document(id, 0)
    }

    fn resolve_owner_document(&self, id: NodeId, depth: usize) -> Option<NodeId> {
        if depth > 1024 {
            return None;
        }
        let node = self.node(id)?;
        if matches!(node.data, NodeData::Document { .. }) {
            return Some(id);
        }
        if let NodeData::ShadowRoot(data) = &node.data {
            if let Some(doc) = self.resolve_owner_document(data.host, depth + 1) {
                return Some(doc);
            }
        }
        if let Some(owner) = node.owner {
            if let Some(doc) = self.resolve_owner_document(owner, depth + 1) {
                return Some(doc);
            }
        }
        if let Some(parent) = node.parent {
            return self.resolve_owner_document(parent, depth + 1);
        }
        None
    }

    /// Updates the owner document of `root` and its descendants (including
    /// template contents) for `adoptNode`/`importNode`.
    pub fn set_owner_document_recursive(&mut self, root: NodeId, doc: NodeId) -> bool {
        if self.node(root).is_none()
            || !matches!(
                self.node(doc).map(|n| &n.data),
                Some(NodeData::Document { .. })
            )
        {
            return false;
        }
        let mut stack = vec![root];
        let mut guard = 0usize;
        let limit = self.nodes.len().saturating_add(1);
        while let Some(id) = stack.pop() {
            if guard >= limit {
                break;
            }
            guard += 1;
            let template_fragment = match self.node_mut(id) {
                Some(node) => {
                    node.owner = Some(doc);
                    if let NodeData::Element(el) = &node.data {
                        el.template_contents
                    } else {
                        None
                    }
                }
                None => None,
            };
            if let Some(fragment) = template_fragment {
                if let Some(node) = self.node_mut(fragment) {
                    node.owner = Some(doc);
                }
                stack.extend(self.child_ids(fragment));
            }
            let shadow_root = self.element_data(id).and_then(|el| el.shadow_root);
            if let Some(root) = shadow_root {
                stack.push(root);
            }
            stack.extend(self.child_ids(id));
        }
        self.bump_generation();
        true
    }

    /// Looks up the first connected element with the given `id` attribute.
    pub fn get_element_by_id(&self, id: &str) -> Option<NodeId> {
        if id.is_empty() {
            return None;
        }
        if let Some(&elem) = self.id_index.get(id) {
            if self.tree_root(elem) == Some(NodeId::ROOT)
                && self.is_connected(elem)
                && self.get_attribute(elem, "id") == Some(id)
            {
                return Some(elem);
            }
        }
        // The global index can be clobbered by detached/inert documents or
        // stale after subtree moves; fall back to a bounded document scan.
        self.descendants(NodeId::ROOT)
            .into_iter()
            .find(|&node| self.is_element(node) && self.get_attribute(node, "id") == Some(id))
    }

    /// Looks up the first element with the given `id` inside `root`
    /// (document, fragment, or detached subtree).
    pub fn get_element_by_id_in(&self, root: NodeId, id: &str) -> Option<NodeId> {
        if id.is_empty() || self.node(root).is_none() {
            return None;
        }
        if root == NodeId::ROOT {
            return self.get_element_by_id(id);
        }
        self.descendants(root)
            .into_iter()
            .find(|&node| self.is_element(node) && self.get_attribute(node, "id") == Some(id))
    }

    /// Compares the tree positions of two nodes using DOM
    /// `compareDocumentPosition` bits.
    pub fn compare_document_position(&self, a: NodeId, b: NodeId) -> u16 {
        const DISCONNECTED: u16 = 0x01;
        const PRECEDING: u16 = 0x02;
        const FOLLOWING: u16 = 0x04;
        const CONTAINS: u16 = 0x08;
        const CONTAINED_BY: u16 = 0x10;
        const IMPLEMENTATION_SPECIFIC: u16 = 0x20;
        if a == b {
            return 0;
        }
        let (Some(root_a), Some(root_b)) = (self.tree_root(a), self.tree_root(b)) else {
            return DISCONNECTED | IMPLEMENTATION_SPECIFIC;
        };
        if root_a != root_b {
            return DISCONNECTED | IMPLEMENTATION_SPECIFIC | FOLLOWING;
        }
        let is_ancestor = |ancestor: NodeId, mut node: NodeId| -> bool {
            let mut steps = 0usize;
            loop {
                if node == ancestor {
                    return true;
                }
                let Some(parent) = self.parent(node) else {
                    return false;
                };
                node = parent;
                steps += 1;
                if steps > self.nodes.len() {
                    return false;
                }
            }
        };
        if is_ancestor(a, b) {
            return CONTAINED_BY | FOLLOWING;
        }
        if is_ancestor(b, a) {
            return CONTAINS | PRECEDING;
        }
        let path = |mut node: NodeId| -> Vec<NodeId> {
            let mut out = Vec::new();
            let mut steps = 0usize;
            while node != root_a {
                out.push(node);
                let Some(parent) = self.parent(node) else {
                    break;
                };
                node = parent;
                steps += 1;
                if steps > self.nodes.len() {
                    break;
                }
            }
            out.reverse();
            out
        };
        let pa = path(a);
        let pb = path(b);
        let mut i = 0usize;
        while i < pa.len() && i < pb.len() && pa[i] == pb[i] {
            i += 1;
        }
        let (Some(&ca), Some(&cb)) = (pa.get(i), pb.get(i)) else {
            return DISCONNECTED | IMPLEMENTATION_SPECIFIC;
        };
        // Find sibling order at the divergence level.
        let parent = self.parent(ca);
        let mut cur = parent.and_then(|p| self.first_child(p));
        let mut steps = 0usize;
        while let Some(sibling) = cur {
            if sibling == ca {
                return FOLLOWING;
            }
            if sibling == cb {
                return PRECEDING;
            }
            cur = self.next_sibling(sibling);
            steps += 1;
            if steps > self.nodes.len() {
                break;
            }
        }
        FOLLOWING
    }

    /// Borrows a form control state.
    pub fn form_state(&self, id: NodeId) -> Option<&FormControlState> {
        self.element_data(id)?.form_state.as_deref()
    }

    /// Mutably borrows a form control state.
    pub fn form_state_mut(&mut self, id: NodeId) -> Option<&mut FormControlState> {
        self.element_data_mut(id)?.form_state.as_deref_mut()
    }

    /// Replaces or clears a form control state. Accepts either a
    /// `FormControlState` or an `Option<FormControlState>`.
    pub fn set_form_state(&mut self, id: NodeId, state: impl Into<Option<FormControlState>>) {
        let Some(el) = self.element_data_mut(id) else {
            return;
        };
        el.form_state = state.into().map(Box::new);
        self.bump_generation();
    }

    /// Number of edges from the tree root to `id` (document root has depth 0).
    /// Detached nodes measure depth relative to their detached root.
    pub fn depth(&self, id: NodeId) -> usize {
        if self.node(id).is_none() {
            return 0;
        }
        let mut depth = 0usize;
        let mut cur = id;
        let mut steps = 0usize;
        while let Some(parent) = self.parent(cur) {
            depth += 1;
            cur = parent;
            steps += 1;
            if steps > self.nodes.len() {
                break;
            }
        }
        depth
    }

    /// Returns true if appending a child to `parent` would exceed `max_depth`.
    pub fn would_exceed_depth_limit(&self, parent: NodeId, max_depth: usize) -> bool {
        self.depth(parent).saturating_add(1) > max_depth
    }

    /// Returns true if appending a child to `parent` would exceed [`MAX_DEPTH`].
    pub fn would_exceed_depth(&self, parent: NodeId) -> bool {
        self.would_exceed_depth_limit(parent, MAX_DEPTH)
    }

    /// Walks up from `parent` until an attach point is found whose child depth
    /// would not exceed `max_depth`.
    pub fn clamped_parent(&self, parent: NodeId, max_depth: usize) -> NodeId {
        let mut cur = parent;
        let mut depth = self.depth(cur);
        let mut steps = 0usize;
        while depth >= max_depth && depth > 0 {
            match self.parent(cur) {
                Some(p) => {
                    cur = p;
                    depth -= 1;
                }
                None => break,
            }
            steps += 1;
            if steps > self.nodes.len() {
                break;
            }
        }
        cur
    }

    /// Returns true when fewer than `max_nodes` slots are allocated.
    pub fn can_allocate(&self, max_nodes: usize) -> bool {
        self.len() < max_nodes
    }

    /// Returns the flags of a node, or `None` when the id is invalid.
    pub fn flags(&self, id: NodeId) -> Option<NodeFlags> {
        self.node(id).map(|n| n.flags)
    }
}
