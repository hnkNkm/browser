#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use browser_common::{Color, NodeId};
use browser_css::*;
use browser_dom::{DomTree, FormControlState};

struct Fixture {
    dom: DomTree,
    html: NodeId,
    body: NodeId,
    main: NodeId,
    h2: NodeId,
    p_one: NodeId,
    p_two: NodeId,
    span_mid: NodeId,
    ul: NodeId,
    li1: NodeId,
    li2: NodeId,
    li3: NodeId,
    a_link: NodeId,
    a_nolink: NodeId,
    check: NodeId,
    disabled: NodeId,
    button: NodeId,
    empty: NodeId,
    nonempty: NodeId,
    wrapper: NodeId,
    only_child: NodeId,
    text: NodeId,
}

fn build_fixture() -> Fixture {
    let mut dom = DomTree::new();
    let html = dom.create_element("html");
    let head = dom.create_element("head");
    let body = dom.create_element("body");
    dom.append_child(NodeId::ROOT, html);
    dom.append_child(html, head);
    dom.append_child(html, body);

    let main = dom.create_element("div");
    dom.set_attribute(main, "id", "main");
    dom.set_attribute(main, "class", "container wide");
    dom.set_attribute(main, "data-x", "AbC def");
    dom.append_child(body, main);

    let h2 = dom.create_element("h2");
    dom.append_child(main, h2);
    let p_one = dom.create_element("p");
    dom.set_attribute(p_one, "class", "one");
    dom.set_attribute(p_one, "data-x", "abc");
    dom.append_child(main, p_one);
    let p_two = dom.create_element("p");
    dom.set_attribute(p_two, "class", "two");
    dom.append_child(main, p_two);
    let span_mid = dom.create_element("span");
    dom.set_attribute(span_mid, "class", "mid");
    dom.append_child(main, span_mid);

    let ul = dom.create_element("ul");
    dom.append_child(main, ul);
    let li1 = dom.create_element("li");
    dom.set_attribute(li1, "class", "item first");
    dom.append_child(ul, li1);
    let li2 = dom.create_element("li");
    dom.set_attribute(li2, "class", "item middle");
    dom.append_child(ul, li2);
    let li3 = dom.create_element("li");
    dom.set_attribute(li3, "class", "item last");
    dom.append_child(ul, li3);

    let a_link = dom.create_element("a");
    dom.set_attribute(a_link, "href", "https://example.com");
    dom.append_child(main, a_link);
    let a_nolink = dom.create_element("a");
    dom.append_child(main, a_nolink);

    let check = dom.create_element("input");
    dom.set_attribute(check, "id", "check");
    dom.set_attribute(check, "type", "checkbox");
    dom.append_child(main, check);
    dom.set_form_state(check, Some(FormControlState::Checkbox { checked: true }));

    let disabled = dom.create_element("input");
    dom.set_attribute(disabled, "id", "dis");
    dom.set_attribute(disabled, "type", "text");
    dom.set_attribute(disabled, "disabled", "");
    dom.append_child(main, disabled);

    let button = dom.create_element("button");
    dom.set_attribute(button, "id", "btn");
    dom.append_child(main, button);

    let empty = dom.create_element("div");
    dom.set_attribute(empty, "class", "empty");
    dom.append_child(main, empty);
    let nonempty = dom.create_element("div");
    dom.set_attribute(nonempty, "class", "nonempty");
    dom.append_child(main, nonempty);
    let text = dom.create_text("hello");
    dom.append_child(nonempty, text);

    let wrapper = dom.create_element("section");
    dom.append_child(main, wrapper);
    let only_child = dom.create_element("p");
    dom.set_attribute(only_child, "class", "only");
    dom.append_child(wrapper, only_child);

    // State flags.
    if let Some(n) = dom.node_mut(span_mid) {
        n.flags.set_hovered(true);
    }
    if let Some(n) = dom.node_mut(disabled) {
        n.flags.set_focused(true);
    }
    if let Some(n) = dom.node_mut(button) {
        n.flags.set_active(true);
    }
    if let Some(n) = dom.node_mut(a_link) {
        n.flags.set_visited(true);
    }

    Fixture {
        dom,
        html,
        body,
        main,
        h2,
        p_one,
        p_two,
        span_mid,
        ul,
        li1,
        li2,
        li3,
        a_link,
        a_nolink,
        check,
        disabled,
        button,
        empty,
        nonempty,
        wrapper,
        only_child,
        text,
    }
}

fn matches(fx: &Fixture, node: NodeId, selector: &str) -> bool {
    let list = match parse_selector_list(selector) {
        Ok(l) => l,
        Err(e) => panic!("selector {selector:?} failed to parse: {e}"),
    };
    matches_selector_list(&fx.dom, node, &list)
}

#[test]
fn simple_type_class_id_universal() {
    let fx = build_fixture();
    assert!(matches(&fx, fx.main, "div"));
    assert!(matches(&fx, fx.main, "DIV"));
    assert!(matches(&fx, fx.main, "*"));
    assert!(matches(&fx, fx.main, ".container"));
    assert!(matches(&fx, fx.main, ".container.wide"));
    assert!(matches(&fx, fx.main, ".container.wide#main"));
    assert!(matches(&fx, fx.main, "#main"));
    assert!(matches(&fx, fx.main, "div#main.container.wide"));
    assert!(!matches(&fx, fx.main, "span"));
    assert!(!matches(&fx, fx.main, ".nope"));
    assert!(!matches(&fx, fx.main, "#other"));
    assert!(!matches(&fx, fx.text, "*"));
    assert!(!matches(&fx, fx.html, "body"));
    assert!(matches(&fx, fx.html, "html"));
}

#[test]
fn attribute_operators_and_flags() {
    let fx = build_fixture();
    assert!(matches(&fx, fx.main, "[data-x]"));
    assert!(!matches(&fx, fx.p_two, "[data-x]"));
    assert!(matches(&fx, fx.p_one, "[data-x=abc]"));
    assert!(matches(&fx, fx.p_one, "[data-x=\"abc\"]"));
    assert!(!matches(&fx, fx.main, "[data-x=abc]"));
    assert!(matches(&fx, fx.main, "[data-x~=AbC]"));
    assert!(matches(&fx, fx.main, "[data-x~=def]"));
    assert!(!matches(&fx, fx.main, "[data-x~=bc]"));
    assert!(matches(&fx, fx.main, "[data-x^=Ab]"));
    assert!(!matches(&fx, fx.main, "[data-x^=ab]"));
    assert!(matches(&fx, fx.main, "[data-x^=ab i]"));
    assert!(matches(&fx, fx.main, "[data-x$=ef]"));
    assert!(!matches(&fx, fx.main, "[data-x$=EF s]"));
    assert!(matches(&fx, fx.main, "[data-x*=\"C d\"]"));
    assert!(matches(&fx, fx.main, "[data-x*=\"c D\" i]"));
    // Dash match.
    let mut dom = DomTree::new();
    let n = dom.create_element("div");
    dom.append_child(NodeId::ROOT, n);
    dom.set_attribute(n, "lang", "en-US");
    dom.set_attribute(n, "rel", "stylesheet alternate");
    let list = |s: &str| parse_selector_list(s).unwrap();
    assert!(matches_selector_list(&dom, n, &list("[lang|=en]")));
    assert!(!matches_selector_list(&dom, n, &list("[lang|=us]")));
    assert!(matches_selector_list(&dom, n, &list("[rel~=stylesheet]")));
    assert!(matches_selector_list(&dom, n, &list("[rel~=alternate]")));
    assert!(!matches_selector_list(&dom, n, &list("[rel~=style]")));
    // HTML enumerated attribute values are case-insensitive by default.
    assert!(matches(&fx, fx.check, "input[type=\"CHECKBOX\"]"));
    assert!(matches(&fx, fx.disabled, "input[type=TEXT]"));
    // Explicit `s` flag forces case-sensitive comparison.
    assert!(!matches(&fx, fx.check, "input[type=\"CHECKBOX\" s]"));
    assert!(matches(&fx, fx.check, "input[type=\"checkbox\" s]"));
    // Attribute presence for boolean attributes.
    assert!(matches(&fx, fx.disabled, "[disabled]"));
    assert!(matches(&fx, fx.a_link, "[href]"));
    assert!(matches(&fx, fx.a_link, "a[href^=\"https://\"]"));
}

#[test]
fn combinators() {
    let fx = build_fixture();
    assert!(matches(&fx, fx.p_one, "div p"));
    assert!(matches(&fx, fx.li2, "body div ul li"));
    assert!(matches(&fx, fx.p_one, "body > div > p"));
    assert!(matches(&fx, fx.main, "body > div"));
    assert!(!matches(&fx, fx.p_one, "body > p"));
    assert!(!matches(&fx, fx.p_one, "ul > p"));
    assert!(matches(&fx, fx.p_two, "p + p"));
    assert!(matches(&fx, fx.p_two, "p.one + p.two"));
    assert!(!matches(&fx, fx.p_one, "p + p"));
    assert!(matches(&fx, fx.p_one, "h2 + p"));
    assert!(!matches(&fx, fx.p_two, "h2 + p"));
    assert!(matches(&fx, fx.span_mid, "p.one ~ span"));
    assert!(matches(&fx, fx.ul, "p.two ~ ul"));
    assert!(!matches(&fx, fx.li1, "p ~ li"));
    assert!(matches(&fx, fx.li3, "li + li + li"));
}

#[test]
fn structural_pseudo_classes() {
    let fx = build_fixture();
    let fx = &fx;
    assert!(matches(fx, fx.wrapper, "section"));
    assert!(matches(fx, fx.li1, "li:first-child"));
    assert!(!matches(fx, fx.li2, "li:first-child"));
    assert!(matches(fx, fx.li3, "li:last-child"));
    assert!(!matches(fx, fx.li1, "li:last-child"));
    assert!(matches(fx, fx.li2, "li:nth-child(2)"));
    assert!(matches(fx, fx.li1, "li:nth-child(odd)"));
    assert!(matches(fx, fx.li3, "li:nth-child(odd)"));
    assert!(!matches(fx, fx.li2, "li:nth-child(odd)"));
    assert!(matches(fx, fx.li2, "li:nth-child(even)"));
    assert!(matches(fx, fx.li1, "li:nth-child(2n+1)"));
    assert!(matches(fx, fx.li2, "li:nth-last-child(2)"));
    assert!(matches(fx, fx.li3, "li:nth-last-child(1)"));
    assert!(matches(fx, fx.li1, "li:first-of-type"));
    assert!(matches(fx, fx.li3, "li:last-of-type"));
    assert!(matches(fx, fx.li2, "li:nth-of-type(2)"));
    assert!(matches(fx, fx.li2, "li:nth-last-of-type(2)"));
    assert!(matches(fx, fx.h2, "h2:first-of-type"));
    assert!(matches(fx, fx.p_one, "p:first-of-type"));
    assert!(matches(fx, fx.p_two, "p:last-of-type"));
    assert!(matches(fx, fx.only_child, "p:only-child"));
    assert!(matches(fx, fx.only_child, "p:only-of-type"));
    assert!(!matches(fx, fx.li2, ":only-child"));
    assert!(matches(fx, fx.html, ":root"));
    assert!(!matches(fx, fx.body, ":root"));
    assert!(matches(fx, fx.empty, "div:empty"));
    assert!(!matches(fx, fx.nonempty, "div:empty"));
    assert!(matches(fx, fx.li1, "ul > li:nth-child(1)"));
}

#[test]
fn logical_pseudo_classes_and_unknown() {
    let fx = build_fixture();
    assert!(matches(&fx, fx.p_one, ":not(.two)"));
    assert!(!matches(&fx, fx.p_one, ":not(p)"));
    assert!(matches(&fx, fx.p_one, ":not(.two, .three)"));
    assert!(matches(&fx, fx.p_two, ":is(p.two, span)"));
    assert!(!matches(&fx, fx.p_one, ":is(p.two, span)"));
    assert!(matches(&fx, fx.p_one, ":where(p)"));
    assert!(matches(&fx, fx.li2, ":is(ul > li.middle)"));
    assert!(matches(&fx, fx.p_one, "p:not(:first-child)"));
    assert!(!matches(&fx, fx.li1, "li:not(:first-child)"));
    assert!(matches(&fx, fx.li2, "li:not(:first-child)"));
    // Unknown pseudo-class never matches, but only drops that complex selector.
    assert!(!matches(&fx, fx.p_one, "p:totally-unknown"));
    assert!(matches(&fx, fx.p_two, "p:totally-unknown, p.two"));
    let list = parse_selector_list("p:totally-unknown, p.two").unwrap();
    assert!(matches_selector_list(&fx.dom, fx.p_two, &list));
    // :target is always false.
    assert!(!matches(&fx, fx.main, ":target"));
}

#[test]
fn dynamic_pseudo_classes() {
    let fx = build_fixture();
    assert!(matches(&fx, fx.span_mid, "span:hover"));
    assert!(!matches(&fx, fx.p_one, "p:hover"));
    assert!(matches(&fx, fx.disabled, ":focus"));
    assert!(matches(&fx, fx.disabled, ":focus-visible"));
    assert!(!matches(&fx, fx.p_one, ":focus"));
    assert!(matches(&fx, fx.button, "button:active"));
    assert!(matches(&fx, fx.a_link, "a:link"));
    assert!(matches(&fx, fx.a_link, "a:visited"));
    assert!(matches(&fx, fx.a_link, "a:any-link"));
    assert!(!matches(&fx, fx.a_nolink, "a:link"));
    assert!(!matches(&fx, fx.a_nolink, ":any-link"));

    let sheet = parse_stylesheet(
        "span:hover { color: red } :focus { background-color: yellow } \
         input:checked { outline: none } :disabled { color: gray } \
         a:visited { color: purple } button:active { display: block }",
        Origin::Author,
    );
    let media = MediaContext::default();
    let tree = compute_styles(&fx.dom, &[sheet], &media);
    assert_eq!(
        tree.get(fx.span_mid).unwrap().color(),
        Color::rgb(255, 0, 0)
    );
    assert_eq!(
        tree.get(fx.disabled).unwrap().color(),
        Color::rgb(128, 128, 128)
    );
    assert_eq!(
        tree.get(fx.a_link).unwrap().color(),
        Color::rgb(128, 0, 128)
    );
    assert_eq!(tree.get(fx.button).unwrap().display(), Display::Block);

    // Checked via native form state; :enabled excludes disabled controls.
    let css = "input:checked { display: block } button:enabled { display: inline-block } \
               input:disabled { display: block }";
    let tree = compute(&fx.dom, css);
    assert_eq!(tree.get(fx.check).unwrap().display(), Display::Block);
    assert_eq!(tree.get(fx.disabled).unwrap().display(), Display::Block);
    assert_eq!(tree.get(fx.button).unwrap().display(), Display::InlineBlock);
    let css = "input:checked { display: block } input:enabled { display: inline-block }";
    let tree = compute(&fx.dom, css);
    // Later :enabled rule wins over :checked for a checked+enabled input.
    assert_eq!(tree.get(fx.check).unwrap().display(), Display::InlineBlock);
}

fn compute(dom: &DomTree, css: &str) -> StyleTree {
    let sheet = parse_stylesheet(css, Origin::Author);
    compute_styles(dom, &[sheet], &MediaContext::default())
}

#[test]
fn checked_attribute_and_selected_option() {
    let mut dom = DomTree::new();
    let input = dom.create_element("input");
    dom.set_attribute(input, "type", "checkbox");
    dom.set_attribute(input, "checked", "");
    let opt = dom.create_element("option");
    dom.set_attribute(opt, "selected", "");
    let radio = dom.create_element("input");
    dom.set_attribute(radio, "type", "radio");
    dom.append_child(NodeId::ROOT, input);
    dom.append_child(NodeId::ROOT, opt);
    dom.append_child(NodeId::ROOT, radio);
    dom.set_form_state(
        radio,
        Some(FormControlState::Radio {
            checked: true,
            name: "g".into(),
        }),
    );
    let list = parse_selector_list(":checked").unwrap();
    assert!(matches_selector_list(&dom, input, &list));
    assert!(matches_selector_list(&dom, opt, &list));
    assert!(matches_selector_list(&dom, radio, &list));
    // Checkbox state false with attribute still matches per simple rule.
    let mut dom2 = DomTree::new();
    let cb = dom2.create_element("input");
    dom2.set_form_state(cb, Some(FormControlState::Checkbox { checked: false }));
    dom2.append_child(NodeId::ROOT, cb);
    assert!(!matches_selector_list(&dom2, cb, &list));
}

#[test]
fn pseudo_elements_in_selectors() {
    let fx = build_fixture();
    let list = parse_selector_list("div::before").unwrap();
    assert_eq!(
        list.selectors[0].pseudo_element,
        Some(PseudoElement::Before)
    );
    assert!(!matches_selector_list(&fx.dom, fx.main, &list));
    let list = parse_selector_list("div:after, p.one").unwrap();
    assert_eq!(list.selectors[0].pseudo_element, Some(PseudoElement::After));
    assert!(matches_selector_list(&fx.dom, fx.p_one, &list));
    // Pseudo-element with trailing tokens is invalid.
    assert!(parse_selector_list("div::before.foo").is_err());
    assert!(parse_selector_list("div::unknown").is_err());
    // Unknown simple pseudo class is kept and non-matching.
    let l = parse_selector_list("div:unknown").unwrap();
    assert_eq!(l.selectors.len(), 1);
    assert!(!matches_selector_list(&fx.dom, fx.main, &l));
}

#[test]
fn query_selector_helpers_document_order() {
    let fx = build_fixture();
    assert_eq!(query_selector(&fx.dom, "#main"), Some(fx.main));
    assert_eq!(query_selector(&fx.dom, "li"), Some(fx.li1));
    assert_eq!(query_selector(&fx.dom, "li.item.middle"), Some(fx.li2));
    assert_eq!(query_selector(&fx.dom, ".does-not-exist"), None);
    assert_eq!(query_selector(&fx.dom, ":::bad"), None);
    assert_eq!(query_selector(&fx.dom, ""), None);
    assert_eq!(query_selector(&fx.dom, "p.one, li"), Some(fx.p_one));

    let all = query_selector_all(&fx.dom, "li.item");
    assert_eq!(all, vec![fx.li1, fx.li2, fx.li3]);
    let all = query_selector_all(&fx.dom, "input");
    assert_eq!(all, vec![fx.check, fx.disabled]);
    let all = query_selector_all(&fx.dom, ":root");
    assert_eq!(all, vec![fx.html]);
    let all = query_selector_all(&fx.dom, "ul > li:nth-child(odd)");
    assert_eq!(all, vec![fx.li1, fx.li3]);
    let all = query_selector_all(&fx.dom, "p, span, a");
    assert_eq!(
        all,
        vec![
            fx.p_one,
            fx.p_two,
            fx.span_mid,
            fx.a_link,
            fx.a_nolink,
            fx.only_child
        ]
    );
    assert!(query_selector_all(&fx.dom, ":::bad").is_empty());
    assert!(query_selector_all(&fx.dom, "p:unknown").is_empty());
}

#[test]
fn selector_specificity_computation() {
    let s = parse_selector_list("#a.b[c]:hover::before").unwrap();
    assert_eq!(
        s.selectors[0].specificity,
        Specificity {
            id: 1,
            class: 3,
            tag: 1
        }
    );
    let s = parse_selector_list(":is(#a, .b.c, div) .d").unwrap();
    assert_eq!(
        s.selectors[0].specificity,
        Specificity {
            id: 1,
            class: 1,
            tag: 0
        }
    );
    let s = parse_selector_list(":where(#a, .b) #c").unwrap();
    assert_eq!(
        s.selectors[0].specificity,
        Specificity {
            id: 1,
            class: 0,
            tag: 0
        }
    );
    let s = parse_selector_list(":not(.a, #b)").unwrap();
    assert_eq!(
        s.selectors[0].specificity,
        Specificity {
            id: 1,
            class: 0,
            tag: 0
        }
    );
    let s = parse_selector_list("ul li > a").unwrap();
    assert_eq!(
        s.selectors[0].specificity,
        Specificity {
            id: 0,
            class: 0,
            tag: 3
        }
    );
    // :where does not contribute to cascade specificity.
    let fx = build_fixture();
    let sheet = parse_stylesheet(
        ":where(#main) { color: red; } .container { color: green; }",
        Origin::Author,
    );
    let tree = compute_styles(&fx.dom, &[sheet], &MediaContext::default());
    assert_eq!(tree.get(fx.main).unwrap().color(), Color::rgb(0, 128, 0));
}

#[test]
fn capability_buckets_still_correct() {
    // Rules bucketed under id/class/tag/universal all match correctly.
    let fx = build_fixture();
    let css = "#main { color: rgb(1, 2, 3); } \
               .one { color: rgb(4, 5, 6); } \
               p { color: rgb(7, 8, 9); } \
               * { display: block; } \
               .two { color: rgb(10, 11, 12); }";
    let tree = compute(&fx.dom, css);
    assert_eq!(tree.get(fx.main).unwrap().color(), Color::rgb(1, 2, 3));
    assert_eq!(tree.get(fx.p_one).unwrap().color(), Color::rgb(4, 5, 6));
    assert_eq!(tree.get(fx.p_two).unwrap().color(), Color::rgb(10, 11, 12));
    // li inherits color from #main.
    assert_eq!(tree.get(fx.li1).unwrap().color(), Color::rgb(1, 2, 3));
    assert_eq!(tree.get(fx.li1).unwrap().display(), Display::Block);
    assert_eq!(tree.get(fx.html).unwrap().color(), Color::BLACK);
}

#[test]
fn has_relative_selector_matching_specificity_and_cascade() {
    let mut dom = DomTree::new();
    let body = dom.create_element("body");
    dom.append_child(NodeId::ROOT, body);
    let card = dom.create_element("div");
    dom.set_attribute(card, "class", "card");
    dom.append_child(body, card);
    let img = dom.create_element("img");
    dom.append_child(card, img);
    let section = dom.create_element("section");
    dom.append_child(card, section);
    let label = dom.create_element("span");
    dom.set_attribute(label, "class", "label");
    dom.append_child(section, label);
    let after = dom.create_element("p");
    dom.set_attribute(after, "class", "after");
    dom.append_child(body, after);
    let later = dom.create_element("div");
    dom.set_attribute(later, "class", "later");
    dom.append_child(body, later);

    let list = parse_selector_list(".card:has(> img)").unwrap();
    assert!(matches_selector_list(&dom, card, &list));
    let list = parse_selector_list(".card:has(img)").unwrap();
    assert!(matches_selector_list(&dom, card, &list));
    let list = parse_selector_list(".card:has(> .label)").unwrap();
    assert!(!matches_selector_list(&dom, card, &list));
    let list = parse_selector_list(".card:has(section > .label)").unwrap();
    assert!(matches_selector_list(&dom, card, &list));
    let list = parse_selector_list(".card:has(> img, > video)").unwrap();
    assert!(matches_selector_list(&dom, card, &list));
    let list = parse_selector_list(".card:has(+ .after)").unwrap();
    assert!(matches_selector_list(&dom, card, &list));
    let list = parse_selector_list(".card:has(~ .later)").unwrap();
    assert!(matches_selector_list(&dom, card, &list));
    let list = parse_selector_list(".after:has(+ .later)").unwrap();
    assert!(matches_selector_list(&dom, after, &list));
    let list = parse_selector_list(".after:has(~ .later)").unwrap();
    assert!(matches_selector_list(&dom, after, &list));
    let list = parse_selector_list(".after:has(+ .missing)").unwrap();
    assert!(!matches_selector_list(&dom, after, &list));
    let list = parse_selector_list(".card:not(:has(> video))").unwrap();
    assert!(matches_selector_list(&dom, card, &list));
    dom.node_mut(img).unwrap().flags.set_hovered(true);
    let list = parse_selector_list(".card:has(img:hover)").unwrap();
    assert!(matches_selector_list(&dom, card, &list));
    dom.node_mut(img).unwrap().flags.set_hovered(false);

    let specificity = parse_selector_list(".card:has(> #x, .y)")
        .unwrap()
        .selectors[0]
        .specificity;
    assert_eq!(
        specificity,
        Specificity {
            id: 1,
            class: 1,
            tag: 0
        }
    );
    assert!(parse_selector_list(":has(:has(img))").is_err());
    assert!(parse_selector_list(":has(::before)").is_err());
    assert!(parse_selector_list(":has()").is_err());
    assert!(parse_selector_list(":has(> )").is_err());

    let sheet = parse_stylesheet(
        ".card:has(> img) { color: rgb(1, 2, 3); } \
         .card:has(> .label) { color: rgb(4, 5, 6); }",
        Origin::Author,
    );
    let tree = compute_styles(&dom, &[sheet], &MediaContext::default());
    assert_eq!(tree.get(card).unwrap().color(), Color::rgb(1, 2, 3));
}

#[test]
fn has_budget_is_bounded_on_deep_dom() {
    let mut dom = DomTree::new();
    let body = dom.create_element("body");
    dom.append_child(NodeId::ROOT, body);
    let root = dom.create_element("div");
    dom.set_attribute(root, "class", "root");
    dom.append_child(body, root);
    let mut parent = root;
    for _ in 0..2000 {
        let child = dom.create_element("div");
        dom.append_child(parent, child);
        parent = child;
    }
    let needle = dom.create_element("span");
    dom.set_attribute(needle, "class", "needle");
    dom.append_child(parent, needle);
    let list = parse_selector_list(".root:has(.needle)").unwrap();
    assert!(matches_selector_list(&dom, root, &list));
    let list = parse_selector_list(".root:has(.missing)").unwrap();
    assert!(!matches_selector_list(&dom, root, &list));
}

#[test]
fn malformed_selectors_are_lenient() {
    assert!(parse_selector_list("div >").is_err());
    assert!(parse_selector_list("> div").is_err());
    assert!(parse_selector_list("div,").is_ok());
    let l = parse_selector_list("div, p..x, span").unwrap();
    assert_eq!(l.selectors.len(), 2);
    // No panic on hostile input.
    let hostile = ">+~#.:[((([[[::::::*";
    let _ = parse_selector_list(hostile);
}

#[test]
fn shadow_host_slotted_and_scope_isolation_selectors() {
    use browser_dom::ShadowRootMode;
    let mut dom = DomTree::new();
    let host = dom.create_element("div");
    dom.set_attribute(host, "class", "host");
    dom.append_child(NodeId::ROOT, host);
    let light = dom.create_element("span");
    dom.set_attribute(light, "class", "light");
    dom.set_attribute(light, "slot", "s");
    dom.append_child(host, light);
    let root = dom.attach_shadow(host, ShadowRootMode::Open).unwrap();
    let slot = dom.create_element("slot");
    dom.set_attribute(slot, "name", "s");
    dom.append_child(root, slot);
    let inner = dom.create_element("div");
    dom.set_attribute(inner, "class", "inner");
    dom.append_child(root, inner);
    let deep = dom.create_element("span");
    dom.set_attribute(deep, "class", "deep");
    dom.append_child(inner, deep);

    // Shadow scope normal selectors match shadow tree only.
    assert!(matches_selector_scoped(&dom, inner, ".inner", Some(root)));
    assert!(!matches_selector_scoped(&dom, inner, ".inner", None));
    assert!(!matches_selector(&dom, inner, ".inner"));
    assert!(matches_selector_scoped(
        &dom,
        deep,
        ".inner .deep",
        Some(root)
    ));
    assert!(!matches_selector_scoped(
        &dom,
        deep,
        ".host .deep",
        Some(root)
    ));

    // :host matches the shadow host; outer document scope cannot use :host.
    assert!(matches_selector_scoped(&dom, host, ":host", Some(root)));
    assert!(matches_selector_scoped(
        &dom,
        host,
        ":host(.host)",
        Some(root)
    ));
    assert!(!matches_selector_scoped(
        &dom,
        host,
        ":host(.missing)",
        Some(root)
    ));
    assert!(!matches_selector(&dom, host, ":host"));
    assert!(matches_selector_scoped(
        &dom,
        deep,
        ":host .deep",
        Some(root)
    ));
    assert!(matches_selector_scoped(
        &dom,
        inner,
        ":host > .inner",
        Some(root)
    ));
    assert!(!matches_selector_scoped(&dom, host, ".inner", Some(root)));

    // ::slotted matches assigned light nodes only in the owning shadow scope.
    assert!(matches_selector_scoped(
        &dom,
        light,
        "::slotted(.light)",
        Some(root)
    ));
    assert!(matches_selector_scoped(
        &dom,
        light,
        "::slotted(span)",
        Some(root)
    ));
    assert!(matches_selector_scoped(
        &dom,
        light,
        "slot::slotted(.light)",
        Some(root)
    ));
    assert!(!matches_selector_scoped(
        &dom,
        light,
        "::slotted(.missing)",
        Some(root)
    ));
    assert!(!matches_selector_scoped(&dom, light, ".light", Some(root)));
    assert!(!matches_selector_scoped(
        &dom,
        light,
        "::slotted(.light)",
        None
    ));

    // Scoped queries.
    assert_eq!(query_selector_in(&dom, root, ".inner"), Some(inner));
    assert_eq!(query_selector_in(&dom, root, ".deep"), Some(deep));
    assert_eq!(query_selector_in(&dom, root, ".light"), None);
    assert_eq!(query_selector(&dom, ".inner"), None);
    assert_eq!(query_selector(&dom, ".host"), Some(host));
    assert_eq!(query_selector_in(&dom, host, ".inner"), None);
    assert_eq!(query_selector_all_in(&dom, root, ".inner, .deep").len(), 2);
}

#[test]
fn host_context_matches_host_or_outer_ancestor_in_shadow_scope() {
    use browser_dom::ShadowRootMode;
    let mut dom = DomTree::new();
    let body = dom.create_element("body");
    dom.append_child(NodeId::ROOT, body);
    let article = dom.create_element("article");
    dom.set_attribute(article, "class", "dark");
    dom.append_child(body, article);
    let host = dom.create_element("div");
    dom.set_attribute(host, "class", "host");
    dom.append_child(article, host);
    let root = dom.attach_shadow(host, ShadowRootMode::Open).unwrap();
    let inner = dom.create_element("div");
    dom.set_attribute(inner, "class", "inner");
    dom.append_child(root, inner);
    let other_article = dom.create_element("article");
    dom.append_child(body, other_article);
    let other_host = dom.create_element("div");
    dom.set_attribute(other_host, "class", "host");
    dom.append_child(other_article, other_host);
    let other_root = dom.attach_shadow(other_host, ShadowRootMode::Open).unwrap();

    // Host itself matches.
    assert!(matches_selector_scoped(
        &dom,
        host,
        ":host-context(.host)",
        Some(root)
    ));
    // Ancestor in the outer tree matches.
    assert!(matches_selector_scoped(
        &dom,
        host,
        ":host-context(.dark)",
        Some(root)
    ));
    assert!(matches_selector_scoped(
        &dom,
        host,
        ":host-context(article.dark)",
        Some(root)
    ));
    assert!(matches_selector_scoped(
        &dom,
        host,
        ":host-context(.a, .dark)",
        Some(root)
    ));
    // Descendants of the host work through the shadow root boundary.
    assert!(matches_selector_scoped(
        &dom,
        inner,
        ":host-context(.dark) .inner",
        Some(root)
    ));
    assert!(matches_selector_scoped(
        &dom,
        inner,
        ":host-context(.dark) > .inner",
        Some(root)
    ));

    // No matching host/ancestor.
    assert!(!matches_selector_scoped(
        &dom,
        other_host,
        ":host-context(.dark)",
        Some(other_root)
    ));
    assert!(!matches_selector_scoped(
        &dom,
        host,
        ":host-context(.missing)",
        Some(root)
    ));
    // Non-host elements never match, even with a matching ancestor.
    assert!(!matches_selector_scoped(
        &dom,
        inner,
        ":host-context(.dark)",
        Some(root)
    ));
    assert!(!matches_selector_scoped(
        &dom,
        article,
        ":host-context(.dark)",
        Some(root)
    ));
    // Outer document scope cannot use :host-context.
    assert!(!matches_selector(&dom, host, ":host-context(.dark)"));
    assert!(!matches_selector_scoped(
        &dom,
        host,
        ":host-context(.dark)",
        None
    ));
    // Wrong shadow scope cannot match another host.
    assert!(!matches_selector_scoped(
        &dom,
        host,
        ":host-context(.dark)",
        Some(other_root)
    ));
}

#[test]
fn defined_pseudo_class_and_scoped_queries() {
    let mut dom = DomTree::new();
    let div = dom.create_element("div");
    let custom = dom.create_element("x-widget");
    dom.append_child(NodeId::ROOT, div);
    dom.append_child(NodeId::ROOT, custom);
    assert!(matches_selector(&dom, div, ":defined"));
    assert!(matches_selector(&dom, div, "div:defined"));
    assert!(!matches_selector(&dom, custom, ":defined"));
    assert!(matches_selector(&dom, custom, "x-widget:not(:defined)"));
    assert!(dom.mark_defined(custom));
    assert!(matches_selector(&dom, custom, ":defined"));
    assert!(!matches_selector(&dom, custom, ":not(:defined)"));
    assert_eq!(
        query_selector_all_in(&dom, NodeId::ROOT, ":defined").len(),
        2
    );

    // Scoped queries on fragments and detached documents.
    let frag = dom.create_fragment();
    let span = dom.create_element("span");
    dom.set_attribute(span, "class", "hit");
    dom.append_child(frag, span);
    assert_eq!(query_selector_in(&dom, frag, "span.hit"), Some(span));
    assert_eq!(query_selector_all_in(&dom, frag, "span").len(), 1);
    assert_eq!(query_selector_in(&dom, frag, "div"), None);
    assert_eq!(query_selector_in(&dom, NodeId::ROOT, "span.hit"), None);

    let doc = dom.create_document(browser_dom::QuirksMode::NoQuirks);
    let p = dom.create_element_owned(doc, "p");
    dom.set_attribute(p, "id", "only");
    dom.append_child(doc, p);
    assert_eq!(query_selector_in(&dom, doc, "p#only"), Some(p));
    assert_eq!(query_selector_in(&dom, NodeId::ROOT, "p#only"), None);
    assert!(matches_selector(&dom, p, "p:defined"));
}
