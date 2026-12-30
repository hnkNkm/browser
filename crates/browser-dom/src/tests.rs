use browser_common::memory::MemoryUsage;
use browser_common::{Atom, NodeId};

use crate::{
    CLASS_ATOM, DomTree, FormControlState, ID_ATOM, MAX_DEPTH, Namespace, NodeData, NodeFlags,
    QuirksMode, STYLE_ATOM, SelectOption, StringInterner,
};

#[test]
fn new_tree_has_document_root() {
    let dom = DomTree::new();
    assert_eq!(dom.len(), 1);
    assert_eq!(dom.get_element_by_id("x"), None);
    assert!(matches!(
        dom.node(NodeId::ROOT).map(|n| &n.data),
        Some(NodeData::Document {
            quirks_mode: QuirksMode::NoQuirks
        })
    ));
    assert_eq!(dom.parent(NodeId::ROOT), None);
    let default_dom = DomTree::default();
    assert_eq!(default_dom.len(), 1);
}

#[test]
fn interner_is_deterministic_and_seeded() {
    let mut a = StringInterner::new();
    let mut b = StringInterner::new();
    assert_eq!(a.resolve(Atom(0)), "");
    assert_eq!(a.resolve(STYLE_ATOM), "style");
    assert_eq!(a.resolve(ID_ATOM), "id");
    assert_eq!(a.resolve(CLASS_ATOM), "class");
    assert_eq!(a.resolve(crate::BUTTON_ATOM), "button");
    assert_eq!(a.resolve(crate::DISABLED_ATOM), "disabled");
    assert_eq!(a.resolve(crate::HREF_ATOM), "href");
    assert_eq!(a.resolve(crate::INPUT_ATOM), "input");
    assert_eq!(a.resolve(crate::LINK_ATOM), "link");
    assert_eq!(a.resolve(crate::MEDIA_ATOM), "media");
    assert_eq!(a.resolve(crate::NAME_ATOM), "name");
    assert_eq!(a.resolve(crate::OPTION_ATOM), "option");
    assert_eq!(a.resolve(crate::REL_ATOM), "rel");
    assert_eq!(a.resolve(crate::SELECT_ATOM), "select");
    assert_eq!(a.resolve(crate::SLOT_ATOM), "slot");
    assert_eq!(a.resolve(crate::TEMPLATE_ATOM), "template");
    assert_eq!(a.resolve(crate::TEXTAREA_ATOM), "textarea");
    let base_len = a.len();
    let x1 = a.intern("custom-widget");
    let x2 = b.intern("custom-widget");
    assert_eq!(x1, x2);
    assert_eq!(a.intern("custom-widget"), x1);
    assert_eq!(a.resolve(x1), "custom-widget");
    assert_eq!(a.len(), base_len + 1);
    assert_eq!(a.resolve(Atom(9999)), "");
    assert_eq!(a.lookup("custom-widget"), Some(x1));
    assert_eq!(a.lookup("div"), b.lookup("div"));
    assert!(a.lookup("div").is_some());
    assert_eq!(a.lookup("missing"), None);
}

#[test]
fn append_insert_remove_detach_and_reparent() {
    let mut dom = DomTree::new();
    let root = NodeId::ROOT;
    let html = dom.create_element("html");
    let head = dom.create_element("head");
    let body = dom.create_element("body");
    dom.append_child(root, html);
    dom.append_child(html, head);
    dom.append_child(html, body);

    assert_eq!(dom.first_child(root), Some(html));
    assert_eq!(dom.last_child(html), Some(body));
    assert_eq!(dom.parent(body), Some(html));
    assert_eq!(dom.prev_sibling(body), Some(head));
    assert_eq!(dom.next_sibling(head), Some(body));
    assert_eq!(dom.child_ids(html), vec![head, body]);

    // insert_before in the middle
    let div = dom.create_element("div");
    dom.insert_before(html, div, Some(body));
    assert_eq!(dom.child_ids(html), vec![head, div, body]);
    assert_eq!(dom.prev_sibling(div), Some(head));
    assert_eq!(dom.next_sibling(div), Some(body));
    assert_eq!(dom.prev_sibling(body), Some(div));

    // insert_before None appends
    let span = dom.create_element("span");
    dom.insert_before(html, span, None);
    assert_eq!(dom.child_ids(html), vec![head, div, body, span]);

    // detach middle
    dom.detach(div);
    assert_eq!(dom.parent(div), None);
    assert_eq!(dom.prev_sibling(div), None);
    assert_eq!(dom.next_sibling(div), None);
    assert_eq!(dom.child_ids(html), vec![head, body, span]);

    // remove_child ignores mismatched parent
    dom.remove_child(head, body);
    assert_eq!(dom.parent(body), Some(html));
    dom.remove_child(html, span);
    assert_eq!(dom.parent(span), None);
    assert_eq!(dom.child_ids(html), vec![head, body]);

    // detach first child updates head/last links
    dom.detach(head);
    assert_eq!(dom.first_child(html), Some(body));
    assert_eq!(dom.last_child(html), Some(body));
    dom.append_child(html, head);
    assert_eq!(dom.child_ids(html), vec![body, head]);

    // reparent children
    let from = dom.create_element("section");
    let to = dom.create_element("article");
    dom.append_child(body, from);
    dom.append_child(body, to);
    let a = dom.create_text("a");
    let b = dom.create_text("b");
    dom.append_child(from, a);
    dom.append_child(from, b);
    dom.reparent_children(from, to);
    assert_eq!(dom.child_ids(from), Vec::new());
    assert_eq!(dom.child_ids(to), vec![a, b]);

    // cycle prevention
    dom.append_child(a, to);
    assert_eq!(dom.parent(to), Some(body));
    dom.append_child(to, to);
    assert_eq!(dom.parent(to), Some(body));
    // document root cannot be appended anywhere
    dom.append_child(body, root);
    assert_eq!(dom.parent(root), None);
}

#[test]
fn invalid_ids_never_panic() {
    let mut dom = DomTree::new();
    let bad = NodeId(123_456);
    dom.append_child(bad, bad);
    dom.append_child(NodeId::ROOT, bad);
    dom.insert_before(bad, bad, Some(bad));
    dom.remove_child(bad, bad);
    dom.detach(bad);
    dom.reparent_children(bad, NodeId::ROOT);
    dom.set_attribute(bad, "id", "x");
    dom.remove_attribute(bad, "id");
    assert_eq!(dom.get_attribute(bad, "id"), None);
    assert_eq!(dom.attributes(bad).len(), 0);
    assert_eq!(dom.tag_name(bad), None);
    assert_eq!(dom.element_data(bad), None);
    assert_eq!(dom.parent(bad), None);
    assert_eq!(dom.first_child(bad), None);
    assert_eq!(dom.child_ids(bad), Vec::new());
    assert_eq!(dom.descendants(bad), Vec::new());
    assert_eq!(dom.text_content(bad), "");
    assert!(!dom.is_element(bad));
    assert_eq!(dom.form_state(bad), None);
    assert_eq!(dom.destroy_subtree(bad), 0);
    assert_eq!(dom.node(bad), None);
}

#[test]
fn attributes_sync_id_classes_and_index() {
    let mut dom = DomTree::new();
    let root = NodeId::ROOT;
    let div = dom.create_element("div");
    dom.append_child(root, div);

    dom.set_attribute(div, "ID", "main");
    dom.set_attribute(div, "class", "alpha  beta\tgamma");
    dom.set_attribute(div, "style", "color: red;");

    assert_eq!(dom.get_attribute(div, "id"), Some("main"));
    assert_eq!(dom.get_attribute(div, "CLASS"), Some("alpha  beta\tgamma"));
    assert!(dom.has_attribute(div, "style"));
    assert!(dom.element_data(div).is_some());
    if let Some(el) = dom.element_data(div) {
        assert_eq!(el.id, Some(dom.atoms.lookup("main").unwrap_or(Atom(0))));
        assert_eq!(el.classes.len(), 3);
        assert_eq!(
            dom.resolve(el.classes.get(1).copied().unwrap_or(Atom(0))),
            "beta"
        );
        assert_eq!(el.inline_style(), Some("color: red;"));
    }
    assert_eq!(dom.get_element_by_id("main"), Some(div));
    assert_eq!(dom.tag_name(div), Some("div"));
    assert_eq!(dom.attributes(div).len(), 3);

    // changing id removes old index entry
    dom.set_attribute(div, "id", "other");
    assert_eq!(dom.get_element_by_id("main"), None);
    assert_eq!(dom.get_element_by_id("other"), Some(div));

    // updating existing attribute does not duplicate
    dom.set_attribute(div, "class", "solo");
    assert_eq!(dom.attributes(div).len(), 3);
    assert_eq!(dom.element_data(div).map(|e| e.classes.len()), Some(1));
    let solo = dom
        .element_data(div)
        .and_then(|e| e.classes.first().copied())
        .unwrap_or(Atom(0));
    assert_eq!(dom.resolve(solo), "solo");

    // removing id clears cache + index
    dom.remove_attribute(div, "id");
    assert_eq!(dom.get_attribute(div, "id"), None);
    assert_eq!(dom.get_element_by_id("other"), None);
    assert_eq!(dom.element_data(div).and_then(|e| e.id), None);
    dom.remove_attribute(div, "class");
    assert_eq!(dom.element_data(div).map(|e| e.classes.len()), Some(0));
    dom.remove_attribute(div, "missing");

    // id lookup after removal from tree, restored on reattach
    dom.set_attribute(div, "id", "temp");
    assert_eq!(dom.get_element_by_id("temp"), Some(div));
    dom.remove_child(root, div);
    assert_eq!(dom.get_element_by_id("temp"), None);
    dom.append_child(root, div);
    assert_eq!(dom.get_element_by_id("temp"), Some(div));

    // detached element with id can be indexed then attached
    let p = dom.create_element("p");
    dom.set_attribute(p, "id", "para");
    assert_eq!(dom.get_element_by_id("para"), None);
    dom.append_child(root, p);
    assert_eq!(dom.get_element_by_id("para"), Some(p));
    assert_eq!(dom.get_element_by_id(""), None);

    // non-HTML namespaces preserve attribute case
    let svg = dom.create_element_ns("svg", Namespace::Svg);
    dom.set_attribute(svg, "viewBox", "0 0 10 10");
    assert_eq!(dom.get_attribute(svg, "viewBox"), Some("0 0 10 10"));
    assert_eq!(dom.get_attribute(svg, "viewbox"), None);

    // attributes() on non-elements is empty
    let text = dom.create_text("x");
    assert_eq!(dom.attributes(text).len(), 0);
    dom.set_attribute(text, "id", "nope");
    assert_eq!(dom.attributes(text).len(), 0);
}

#[test]
fn text_content_and_descendants() {
    let mut dom = DomTree::new();
    let root = NodeId::ROOT;
    let div = dom.create_element("div");
    let t1 = dom.create_text("Hello ");
    let span = dom.create_element("span");
    let t2 = dom.create_text("world");
    let cm = dom.create_comment("not text");
    dom.append_child(root, div);
    dom.append_child(div, t1);
    dom.append_child(div, span);
    dom.append_child(div, cm);
    dom.append_child(span, t2);

    assert_eq!(dom.text_content(root), "Hello world");
    assert_eq!(dom.text_content(div), "Hello world");
    assert_eq!(dom.text_content(span), "world");
    assert_eq!(dom.text_content(t1), "Hello ");
    assert_eq!(dom.text_content(cm), "");
    assert_eq!(dom.descendants(div), vec![t1, span, t2, cm]);
    assert_eq!(dom.element_children(div), vec![span]);
    assert_eq!(dom.children(div), vec![t1, span, cm]);
}

#[test]
fn to_html_serialization_escapes_and_void_raw() {
    let mut dom = DomTree::new();
    let root = NodeId::ROOT;
    let doctype = dom.create_doctype("html");
    let html = dom.create_element("html");
    let head = dom.create_element("head");
    let style = dom.create_element("style");
    let css = dom.create_text("body > p { color: red; }");
    let body = dom.create_element("body");
    let div = dom.create_element("div");
    let txt = dom.create_text("a < b & c > d \u{a0}");
    let comment = dom.create_comment(" hi ");
    let img = dom.create_element("img");
    let br = dom.create_element("br");
    let script = dom.create_element("script");
    let js = dom.create_text("if (a < b && c > d) { x = \"<tag>\"; }");
    dom.append_child(root, doctype);
    dom.append_child(root, html);
    dom.append_child(html, head);
    dom.append_child(head, style);
    dom.append_child(style, css);
    dom.append_child(html, body);
    dom.append_child(body, div);
    dom.set_attribute(div, "id", "hero");
    dom.set_attribute(div, "class", "big red");
    dom.set_attribute(div, "title", "say \"hi\" & <bye>");
    dom.set_attribute(div, "style", "display: none");
    dom.append_child(div, txt);
    dom.append_child(div, comment);
    dom.append_child(body, img);
    dom.set_attribute(img, "src", "a.png");
    dom.set_attribute(img, "alt", "A & B");
    dom.append_child(body, br);
    dom.append_child(body, script);
    dom.append_child(script, js);

    let html_out = dom.to_html();
    assert!(
        html_out.starts_with(
            "<!DOCTYPE html><html><head><style>body > p { color: red; }</style></head>"
        )
    );
    assert!(html_out.contains("<div id=\"hero\" class=\"big red\" title=\"say &quot;hi&quot; &amp; <bye>\" style=\"display: none\">"), "{html_out}");
    assert!(html_out.contains("a &lt; b &amp; c &gt; d &nbsp;<!-- hi -->"));
    assert!(html_out.contains("<img src=\"a.png\" alt=\"A &amp; B\"><br>"));
    assert!(html_out.contains("<script>if (a < b && c > d) { x = \"<tag>\"; }</script>"));
    assert!(html_out.ends_with("</body></html>"));

    let dump = dom.dump_indented(1000);
    assert!(dump.contains("Document"));
    assert!(dump.contains("<div#hero.big.red"));
    assert!(dump.contains("\"a < b & c > d"));
    let truncated = dom.dump_indented(2);
    assert!(truncated.contains("truncated"));
}

#[test]
fn depth_limits_and_clamping() {
    let mut dom = DomTree::new();
    let mut parent = NodeId::ROOT;
    for _ in 0..10 {
        let child = dom.create_element("div");
        dom.append_child(parent, child);
        parent = child;
    }
    assert_eq!(dom.depth(NodeId::ROOT), 0);
    assert_eq!(dom.depth(parent), 10);
    assert!(dom.would_exceed_depth_limit(parent, 10));
    assert!(!dom.would_exceed_depth_limit(parent, 11));
    assert!(!dom.would_exceed_depth(parent));
    assert_eq!(dom.clamped_parent(parent, 5), {
        let mut p = parent;
        while dom.depth(p) > 4 {
            let Some(parent_of_p) = dom.parent(p) else {
                break;
            };
            p = parent_of_p;
        }
        p
    });
    assert_eq!(dom.depth(dom.clamped_parent(parent, 5)), 4);

    // Default limit: attaching at MAX_DEPTH is tolerated, one deeper is not.
    let mut chain_parent = NodeId::ROOT;
    for _ in 0..MAX_DEPTH {
        let child = dom.create_element("span");
        dom.append_child(chain_parent, child);
        chain_parent = child;
    }
    assert_eq!(dom.depth(chain_parent), MAX_DEPTH);
    assert!(dom.would_exceed_depth(chain_parent));
    assert!(!dom.would_exceed_depth(dom.clamped_parent(chain_parent, MAX_DEPTH)));
    assert!(dom.can_allocate(MAX_DEPTH * 2));
    assert!(!dom.can_allocate(dom.len()));
}

#[test]
fn destroy_subtree_recycles_slots_and_cleans_index() {
    let mut dom = DomTree::new();
    let root = NodeId::ROOT;
    let a = dom.create_element("div");
    let b = dom.create_element("span");
    dom.set_attribute(a, "id", "a");
    dom.set_attribute(b, "id", "b");
    dom.append_child(root, a);
    dom.append_child(a, b);
    let len_before = dom.len();
    let freed = dom.destroy_subtree(a);
    assert_eq!(freed, 2);
    assert_eq!(dom.get_element_by_id("a"), None);
    assert_eq!(dom.get_element_by_id("b"), None);
    assert!(dom.node(a).is_none());
    assert!(dom.node(b).is_none());
    assert_eq!(dom.free_list.len(), 2);
    assert_eq!(dom.len(), len_before);

    // Free slots are reused by new allocations.
    let c = dom.create_element("p");
    let d = dom.create_element("p");
    assert_eq!(dom.len(), len_before);
    assert!(c == a || c == b);
    assert!(d == a || d == b);
    assert!(c != d);
    assert!(dom.node(c).is_some());
    assert!(dom.node(d).is_some());
    // Destroyed root cannot be freed.
    assert_eq!(dom.destroy_subtree(NodeId::ROOT), 0);
}

#[test]
fn form_state_and_flags_and_generation() {
    let mut dom = DomTree::new();
    let input = dom.create_element("input");
    assert_eq!(dom.form_state(input), None);
    dom.set_form_state(input, FormControlState::Checkbox { checked: true });
    assert_eq!(
        dom.form_state(input),
        Some(&FormControlState::Checkbox { checked: true })
    );
    if let Some(FormControlState::Checkbox { checked }) = dom.form_state_mut(input) {
        *checked = false;
    }
    assert_eq!(
        dom.form_state(input),
        Some(&FormControlState::Checkbox { checked: false })
    );
    dom.set_form_state(
        input,
        Some(FormControlState::Select {
            selected_index: 1,
            is_open: false,
            options: vec![
                SelectOption {
                    value: "a".into(),
                    label: "A".into(),
                    selected: false,
                },
                SelectOption {
                    value: "b".into(),
                    label: "B".into(),
                    selected: true,
                },
            ],
        }),
    );
    assert!(matches!(
        dom.form_state(input),
        Some(FormControlState::Select {
            selected_index: 1,
            ..
        })
    ));
    dom.set_form_state(input, None);
    assert_eq!(dom.form_state(input), None);
    // Non-element ignores set_form_state.
    let text = dom.create_text("x");
    dom.set_form_state(text, FormControlState::default());
    assert_eq!(dom.form_state(text), None);

    let g0 = dom.generation();
    dom.set_attribute(input, "disabled", "");
    assert!(dom.generation() > g0);
    dom.bump_generation();
    assert_ne!(dom.generation(), g0);

    let mut flags = NodeFlags::default();
    assert!(!flags.dirty_style());
    flags.set_dirty_style(true);
    flags.set_hovered(true);
    flags.set_focused(true);
    flags.set_active(true);
    flags.set_visited(true);
    flags.set_dirty_layout(true);
    assert!(flags.dirty_style() && flags.dirty_layout() && flags.hovered());
    assert!(flags.focused() && flags.active() && flags.visited());
    flags.set_hovered(false);
    assert!(!flags.contains(NodeFlags::IS_HOVERED));
    assert!(
        dom.node(input)
            .is_some_and(|n| n.flags.contains(NodeFlags::DIRTY_STYLE))
    );
}

#[test]
fn memory_usage_is_positive_and_grows() {
    let mut dom = DomTree::new();
    let base = dom.estimated_bytes();
    assert!(base > 0);
    let div = dom.create_element("div");
    dom.set_attribute(div, "class", "one two three four five six");
    let text = dom.create_text("some long text value");
    dom.append_child(NodeId::ROOT, div);
    dom.append_child(div, text);
    let grown = dom.estimated_bytes();
    assert!(grown > base);
}

#[test]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
fn template_contents_fragments_owner_defined_and_compare() {
    let mut dom = DomTree::new();
    let tpl = dom.create_element("template");
    let content = dom
        .template_content(tpl)
        .expect("template content fragment");
    let div = dom.create_element("div");
    dom.set_attribute(div, "id", "x");
    dom.append_child(content, div);
    dom.append_child(NodeId::ROOT, tpl);
    assert!(dom.children(tpl).is_empty());
    assert_eq!(dom.parent(div), Some(content));
    assert_eq!(dom.tree_root(div), Some(content));
    assert_eq!(dom.owner_document_of(div), Some(NodeId::ROOT));
    assert_eq!(dom.owner_document_of(content), Some(NodeId::ROOT));
    assert!(dom.inner_html(tpl).unwrap().contains("<div id=\"x\">"));
    assert!(
        dom.to_html()
            .contains("<template><div id=\"x\"></div></template>")
    );
    assert_eq!(dom.get_element_by_id("x"), None);

    // Detached document nodes are scoped and owned by that document.
    let doc = dom.create_document(QuirksMode::NoQuirks);
    let p = dom.create_element_owned(doc, "p");
    dom.set_attribute(p, "id", "x");
    dom.append_child(doc, p);
    assert_eq!(dom.owner_document_of(p), Some(doc));
    assert_eq!(dom.get_element_by_id_in(doc, "x"), Some(p));
    assert_eq!(dom.get_element_by_id("x"), None);

    // :defined state.
    let custom = dom.create_element("my-el");
    dom.append_child(NodeId::ROOT, custom);
    assert!(!dom.is_defined(custom));
    assert!(dom.is_defined(div));
    let generation = dom.generation();
    assert!(dom.mark_defined(custom));
    assert!(dom.is_defined(custom));
    assert!(dom.generation() > generation);

    // Fragments move children and expose text.
    let frag = dom.create_fragment();
    let text = dom.create_text("abc");
    dom.append_child(frag, text);
    assert_eq!(dom.text_content(frag), "abc");
    assert_eq!(dom.tree_root(text), Some(frag));

    // Document positions.
    let body = dom.create_element("body");
    let a = dom.create_element("a");
    let b = dom.create_element("b");
    dom.append_child(body, a);
    dom.append_child(body, b);
    dom.append_child(NodeId::ROOT, body);
    assert_eq!(dom.compare_document_position(a, b), 4);
    assert_eq!(dom.compare_document_position(b, a), 2);
    assert_eq!(dom.compare_document_position(body, a), 20);
    assert_eq!(dom.compare_document_position(a, body), 10);

    // Destroying a template also reclaims its contents fragment.
    let tpl2 = dom.create_element("template");
    let content2 = dom.template_content(tpl2).expect("content");
    let span = dom.create_element("span");
    dom.append_child(content2, span);
    dom.destroy_subtree(tpl2);
    assert!(dom.node(tpl2).is_none());
    assert!(dom.node(content2).is_none());
    assert!(dom.node(span).is_none());
}

#[test]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
fn shadow_roots_flat_tree_slots_and_destruction() {
    use crate::ShadowRootMode;
    let mut dom = DomTree::new();
    let host = dom.create_element("div");
    dom.append_child(NodeId::ROOT, host);
    let root = dom
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow root");
    assert_eq!(dom.shadow_root(host), Some(root));
    assert_eq!(dom.shadow_host(root), Some(host));
    assert_eq!(dom.shadow_root_mode(root), Some(ShadowRootMode::Open));
    assert!(dom.attach_shadow(host, ShadowRootMode::Closed).is_none());
    let img = dom.create_element("img");
    assert!(dom.attach_shadow(img, ShadowRootMode::Open).is_none());
    assert!(dom.is_shadow_root(root));
    assert!(dom.is_connected(root));
    assert_eq!(dom.tree_root(root), Some(root));
    assert_eq!(dom.owner_document_of(root), Some(NodeId::ROOT));
    assert!(dom.to_html().contains("<div></div>"));

    let slot = dom.create_element("slot");
    dom.append_child(root, slot);
    let fallback = dom.create_element("em");
    dom.append_child(slot, fallback);
    assert!(dom.is_connected(slot));
    assert_eq!(dom.tree_root(slot), Some(root));
    assert_eq!(dom.flat_child_ids(host), vec![slot]);
    assert_eq!(dom.flat_child_ids(slot), vec![fallback]);

    let light_a = dom.create_element("span");
    dom.set_attribute(light_a, "slot", "title");
    let light_b = dom.create_element("b");
    dom.set_attribute(light_b, "slot", "body");
    let light_c = dom.create_text("default text");
    dom.append_child(host, light_a);
    dom.append_child(host, light_b);
    dom.append_child(host, light_c);
    let slot_title = dom.create_element("slot");
    dom.set_attribute(slot_title, "name", "title");
    let slot_body = dom.create_element("slot");
    dom.set_attribute(slot_body, "name", "body");
    let slot_default = dom.create_element("slot");
    dom.append_child(root, slot_title);
    dom.append_child(root, slot_body);
    dom.append_child(root, slot_default);
    assert_eq!(dom.assigned_nodes(slot_title), vec![light_a]);
    assert_eq!(dom.assigned_nodes(slot_body), vec![light_b]);
    assert!(dom.assigned_nodes(slot_default).is_empty());
    assert_eq!(dom.assigned_nodes(slot), vec![light_c]);
    assert_eq!(dom.assigned_slot(light_a), Some(slot_title));
    assert_eq!(dom.assigned_slot(light_b), Some(slot_body));
    assert_eq!(dom.assigned_slot(light_c), Some(slot));
    assert_eq!(dom.flat_child_ids(slot_title), vec![light_a]);
    assert_eq!(dom.flat_child_ids(slot), vec![light_c]);
    assert!(dom.flat_child_ids(slot_default).is_empty());

    // Duplicate named slots: only the first receives assignment.
    let slot_title2 = dom.create_element("slot");
    dom.set_attribute(slot_title2, "name", "title");
    let fallback2 = dom.create_element("i");
    dom.append_child(slot_title2, fallback2);
    dom.append_child(root, slot_title2);
    assert!(dom.assigned_nodes(slot_title2).is_empty());
    assert_eq!(dom.flat_child_ids(slot_title2), vec![fallback2]);

    // Changing slot attribute updates assignment dynamically.
    dom.set_attribute(light_a, "slot", "body");
    assert!(dom.assigned_nodes(slot_title).is_empty());
    assert_eq!(dom.assigned_nodes(slot_body), vec![light_a, light_b]);

    // Shadow IDs are scoped, not in the main document index.
    dom.set_attribute(slot_title, "id", "dup");
    let light_dup = dom.create_element("span");
    dom.set_attribute(light_dup, "id", "dup");
    dom.append_child(NodeId::ROOT, light_dup);
    assert_eq!(dom.get_element_by_id("dup"), Some(light_dup));
    assert_eq!(dom.get_element_by_id_in(root, "dup"), Some(slot_title));

    // Shadow subtree is serialized by innerHTML/dump and reclaimed on destroy.
    assert!(
        dom.inner_html(root)
            .unwrap()
            .contains("<slot name=\"title\">")
    );
    let dump = dom.dump_indented(1000);
    assert!(dump.contains("#shadow-root (open)"));
    let count_before = dom.len();
    dom.destroy_subtree(host);
    assert!(dom.node(host).is_none());
    assert!(dom.node(root).is_none());
    assert!(dom.node(slot_title2).is_none());
    assert!(dom.node(light_a).is_none() || dom.parent(light_a).is_none());
    assert!(dom.len() >= count_before);

    // Closed mode is retained internally.
    let host2 = dom.create_element("span");
    dom.append_child(NodeId::ROOT, host2);
    let closed = dom.attach_shadow(host2, ShadowRootMode::Closed).unwrap();
    assert_eq!(dom.shadow_root_mode(closed), Some(ShadowRootMode::Closed));
    assert!(dom.shadow_root(host2).is_some());
}
