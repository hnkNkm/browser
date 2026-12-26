//! Arena tree storage and mutation.

use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use browser_common::{Atom, NodeId};

use crate::interner::{CLASS_ATOM, ID_ATOM, StringInterner};
use crate::{
    Attribute, ElementData, FormControlState, MAX_DEPTH, Namespace, Node, NodeData, NodeFlags,
    QuirksMode,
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
        while let Some(id) = self.free_list.pop() {
            let idx = id.index();
            if let Some(slot) = self.nodes.get_mut(idx) {
                if self.freed.get(idx).copied().unwrap_or(false) {
                    *slot = Node::new(data);
                    if let Some(f) = self.freed.get_mut(idx) {
                        *f = false;
                    }
                    self.bump_generation();
                    return id;
                }
            }
        }
        let id = NodeId(self.nodes.len() as u32);
        self.nodes.push(Node::new(data));
        self.freed.push(false);
        self.bump_generation();
        id
    }

    /// Creates a detached element in the HTML namespace.
    pub fn create_element(&mut self, tag: &str) -> NodeId {
        self.create_element_ns(tag, Namespace::Html)
    }

    /// Creates a detached element in the given namespace.
    pub fn create_element_ns(&mut self, tag: &str, ns: Namespace) -> NodeId {
        let tag_atom = self.intern(tag);
        self.alloc_node(NodeData::Element(ElementData {
            tag: tag_atom,
            namespace: ns,
            id: None,
            classes: SmallVec::new(),
            attrs: Vec::new(),
            form_state: None,
        }))
    }

    /// Creates a detached text node.
    pub fn create_text(&mut self, text: &str) -> NodeId {
        self.alloc_node(NodeData::Text(text.to_string()))
    }

    /// Creates a detached comment node.
    pub fn create_comment(&mut self, text: &str) -> NodeId {
        self.alloc_node(NodeData::Comment(text.to_string()))
    }

    /// Creates a detached doctype node.
    pub fn create_doctype(&mut self, name: &str) -> NodeId {
        self.alloc_node(NodeData::Doctype {
            name: name.to_string(),
        })
    }

    fn can_have_children(&self, id: NodeId) -> bool {
        matches!(
            self.node(id).map(|n| &n.data),
            Some(NodeData::Document { .. } | NodeData::Element(_))
        )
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
        if !self.can_have_children(parent) || self.is_ancestor_or_self(child, parent) {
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
        if !self.can_have_children(parent) || self.is_ancestor_or_self(child, parent) {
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
            if new_id_atom.is_some() {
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
            Some(NodeData::Document { .. } | NodeData::Element(_)) => {}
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

    fn is_connected(&self, mut id: NodeId) -> bool {
        let mut steps = 0usize;
        loop {
            if self.node(id).is_none() {
                return false;
            }
            if id == NodeId::ROOT {
                return true;
            }
            let Some(parent) = self.parent(id) else {
                return false;
            };
            id = parent;
            steps += 1;
            if steps > self.nodes.len() {
                return false;
            }
        }
    }

    /// Looks up the first connected element with the given `id` attribute.
    pub fn get_element_by_id(&self, id: &str) -> Option<NodeId> {
        if id.is_empty() {
            return None;
        }
        let &elem = self.id_index.get(id)?;
        let Some(NodeData::Element(el)) = self.node(elem).map(|n| &n.data) else {
            return None;
        };
        let cached = el.id?;
        if self.atoms.resolve(cached) != id {
            return None;
        }
        if self.is_connected(elem) {
            Some(elem)
        } else {
            None
        }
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
