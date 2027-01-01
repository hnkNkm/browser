#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::Arc;

use browser_common::{Color, EdgeSizes, MemoryUsage, NodeId};
use browser_css::*;
use browser_dom::DomTree;

fn make_dom() -> (DomTree, NodeId, NodeId) {
    let mut dom = DomTree::new();
    let html = dom.create_element("html");
    let head = dom.create_element("head");
    let body = dom.create_element("body");
    dom.append_child(NodeId::ROOT, html);
    dom.append_child(html, head);
    dom.append_child(html, body);
    (dom, html, body)
}

fn add(dom: &mut DomTree, parent: NodeId, tag: &str, attrs: &[(&str, &str)]) -> NodeId {
    let id = dom.create_element(tag);
    for (k, v) in attrs {
        dom.set_attribute(id, k, v);
    }
    dom.append_child(parent, id);
    id
}

fn add_text(dom: &mut DomTree, parent: NodeId, text: &str) -> NodeId {
    let t = dom.create_text(text);
    dom.append_child(parent, t);
    t
}

fn compute(dom: &DomTree, css: &str) -> StyleTree {
    let sheet = parse_stylesheet(css, Origin::Author);
    let media = MediaContext::default();
    compute_styles(dom, &[sheet], &media)
}

fn compute_ctx(dom: &DomTree, css: &str, media: &MediaContext) -> StyleTree {
    let sheet = parse_stylesheet(css, Origin::Author);
    compute_styles(dom, &[sheet], media)
}

fn ua_only(dom: &DomTree) -> StyleTree {
    let media = MediaContext::default();
    build_doc_tree(dom, &media)
}

fn build_doc_tree(dom: &DomTree, media: &MediaContext) -> StyleTree {
    let sheets = build_document_stylesheets(dom, &[], "", media);
    compute_styles(dom, &sheets, media)
}

fn px(lv: &LengthValue) -> Option<f32> {
    match lv {
        LengthValue::Px(p) => Some(*p),
        _ => None,
    }
}

fn approx(a: f32, b: f32) {
    assert!((a - b).abs() < 0.01, "expected {b}, got {a}");
}

#[test]
fn shadow_host_slotted_cascade_inheritance_and_scope_isolation() {
    use browser_dom::ShadowRootMode;
    let (mut dom, _html, body) = make_dom();
    let host = add(
        &mut dom,
        body,
        "div",
        &[("class", "host"), ("style", "--accent: rgb(10, 20, 30)")],
    );
    let light = add(&mut dom, host, "span", &[("class", "light"), ("slot", "s")]);
    let plain = add(&mut dom, host, "span", &[("class", "plain")]);
    let custom_light = add(&mut dom, host, "span", &[("class", "custom")]);
    let root = dom.attach_shadow(host, ShadowRootMode::Open).unwrap();
    let slot = add(&mut dom, root, "slot", &[("name", "s")]);
    let _fallback = add(&mut dom, slot, "em", &[]);
    let default_slot = add(&mut dom, root, "slot", &[]);
    let _ = default_slot;
    let inner = add(&mut dom, root, "div", &[("class", "inner")]);
    let inherit = add(&mut dom, root, "div", &[("class", "inherit")]);
    let custom_shadow = add(&mut dom, root, "div", &[("class", "custom-shadow")]);

    let media = MediaContext::default();
    let doc_sheet = parse_stylesheet(
        "host { color: rgb(100, 0, 0); } .host { color: rgb(110, 0, 0); } .light { color: rgb(200, 100, 0); } .inner { color: rgb(255, 0, 255); }",
        Origin::Author,
    );
    let mut shadow_sheet = parse_stylesheet(
        ":host { color: rgb(0, 100, 0); } :host(.host) { background-color: rgb(1, 2, 3); } .inner { color: rgb(0, 128, 0); } ::slotted(.light) { font-weight: 700; color: rgb(0, 0, 255); } ::slotted(.custom) { color: var(--accent); } slot { color: rgb(4, 5, 6); } .inherit { color: inherit; } .custom-shadow { color: var(--accent); }",
        Origin::Author,
    );
    shadow_sheet.scope = Some(root);
    let mut sheets = vec![doc_sheet];
    sheets.extend(build_shadow_stylesheets(&dom, &media, None));
    sheets.push(shadow_sheet);
    let styles = compute_styles(&dom, &sheets, &media);

    let host_style = styles.get(host).unwrap();
    // Outer document normal rules win over shadow :host normal rules in the tree-context cascade.
    assert_eq!(host_style.color(), Color::rgb(110, 0, 0));
    assert_eq!(host_style.background_color(), Color::rgb(1, 2, 3));

    // Shadow child uses shadow styles only; document .inner cannot cross into shadow tree.
    let inner_style = styles.get(inner).unwrap();
    assert_eq!(inner_style.color(), Color::rgb(0, 128, 0));
    // Inheritance follows flat tree (host -> shadow child).
    assert_eq!(styles.get(inherit).unwrap().color(), host_style.color());
    assert_eq!(
        styles.get(custom_shadow).unwrap().color(),
        Color::rgb(10, 20, 30)
    );

    // Slotted light node gets outer document rules + shadow ::slotted rules;
    // outer normal rule wins color, shadow rule supplies font weight.
    let light_style = styles.get(light).unwrap();
    assert_eq!(light_style.color(), Color::rgb(200, 100, 0));
    assert_eq!(light_style.font_weight(), 700);
    let plain_style = styles.get(plain).unwrap();
    // Light node inherits color through the slot (slot color), not directly from host.
    assert_eq!(plain_style.color(), Color::rgb(4, 5, 6));
    // Custom property inherits through host -> slot -> slotted node.
    let custom_style = styles.get(custom_light).unwrap();
    assert_eq!(custom_style.color(), Color::rgb(10, 20, 30));

    // Shadow slot UA rule is display: contents.
    let slot_style = styles.get(slot).unwrap();
    assert_eq!(slot_style.display(), Display::Contents);
    let _ = (plain, inherit, custom_light, custom_shadow, body);
}

#[test]
fn shadow_host_context_cascade_and_specificity() {
    use browser_dom::ShadowRootMode;
    let (mut dom, _html, body) = make_dom();
    let article = add(&mut dom, body, "article", &[("class", "dark")]);
    let host = add(&mut dom, article, "div", &[("class", "host")]);
    let root = dom.attach_shadow(host, ShadowRootMode::Open).unwrap();
    let inner = add(&mut dom, root, "div", &[("class", "inner")]);
    let light_article = add(&mut dom, body, "article", &[]);
    let light_host = add(&mut dom, light_article, "div", &[("class", "host")]);
    let light_root = dom.attach_shadow(light_host, ShadowRootMode::Open).unwrap();

    let media = MediaContext::default();
    // Outer document rules (including :host-context) never match the shadow host.
    let doc_sheet = parse_stylesheet(
        ":host-context(.dark) { color: rgb(9, 9, 9); } .inner { color: rgb(8, 8, 8); }",
        Origin::Author,
    );
    // :host-context(article.dark) has specificity (0,2,1), beating the later
    // :host(.host) at (0,2,0), matching `:host(...)` scoring.
    let mut shadow_sheet = parse_stylesheet(
        ":host-context(article.dark) { color: rgb(10, 20, 30); } :host(.host) { color: rgb(40, 50, 60); } :host { color: rgb(1, 2, 3); } :host-context(.dark) { background-color: rgb(7, 8, 9); } .inner { color: rgb(0, 128, 0); }",
        Origin::Author,
    );
    shadow_sheet.scope = Some(root);
    let mut light_shadow_sheet = parse_stylesheet(
        ":host-context(article.dark) { color: rgb(10, 20, 30); } :host(.host) { color: rgb(40, 50, 60); } :host { color: rgb(1, 2, 3); }",
        Origin::Author,
    );
    light_shadow_sheet.scope = Some(light_root);
    let styles = compute_styles(&dom, &[doc_sheet, shadow_sheet, light_shadow_sheet], &media);

    let host_style = styles.get(host).unwrap();
    assert_eq!(host_style.color(), Color::rgb(10, 20, 30));
    assert_eq!(host_style.background_color(), Color::rgb(7, 8, 9));
    // Document :host-context / .inner rules do not leak into the shadow host or tree.
    let inner_style = styles.get(inner).unwrap();
    assert_eq!(inner_style.color(), Color::rgb(0, 128, 0));

    // Host without a matching outer ancestor falls back to :host(.host).
    let light_host_style = styles.get(light_host).unwrap();
    assert_eq!(light_host_style.color(), Color::rgb(40, 50, 60));
}

#[test]
fn ua_defaults_for_common_elements() {
    let (mut dom, html, body) = make_dom();
    let h1 = add(&mut dom, body, "h1", &[]);
    let p = add(&mut dom, body, "p", &[]);
    let ul = add(&mut dom, body, "ul", &[]);
    let li = add(&mut dom, ul, "li", &[]);
    let ol = add(&mut dom, body, "ol", &[]);
    let table = add(&mut dom, body, "table", &[]);
    let thead = add(&mut dom, table, "thead", &[]);
    let tbody = add(&mut dom, table, "tbody", &[]);
    let tr = add(&mut dom, tbody, "tr", &[]);
    let td = add(&mut dom, tr, "td", &[]);
    let th = add(&mut dom, tr, "th", &[]);
    let a = add(&mut dom, body, "a", &[("href", "https://x")]);
    let b = add(&mut dom, body, "b", &[]);
    let i = add(&mut dom, body, "i", &[]);
    let pre = add(&mut dom, body, "pre", &[]);
    let code = add(&mut dom, body, "code", &[]);
    let img = add(&mut dom, body, "img", &[]);
    let input = add(&mut dom, body, "input", &[("type", "text")]);
    let hidden_input = add(&mut dom, body, "input", &[("type", "hidden")]);
    let button = add(&mut dom, body, "button", &[]);
    let textarea = add(&mut dom, body, "textarea", &[]);
    let script = add(&mut dom, body, "script", &[]);
    let style = add(&mut dom, body, "style", &[]);
    let br = add(&mut dom, body, "br", &[]);
    let small = add(&mut dom, body, "small", &[]);
    let sub = add(&mut dom, body, "sub", &[]);

    let tree = ua_only(&dom);
    let st = |n: NodeId| tree.get(n).unwrap().as_ref();

    assert_eq!(st(html).display(), Display::Block);
    assert_eq!(st(body).display(), Display::Block);
    assert_eq!(px(&st(body).margin().top), Some(8.0));
    assert_eq!(px(&st(body).margin().left), Some(8.0));
    approx(st(body).font_size(), 16.0);

    assert_eq!(st(h1).display(), Display::Block);
    approx(st(h1).font_size(), 32.0);
    assert_eq!(st(h1).font_weight(), 700);
    approx(px(&st(h1).margin().top).unwrap(), 21.44);

    assert_eq!(st(p).display(), Display::Block);
    approx(px(&st(p).margin().top).unwrap(), 16.0);
    approx(px(&st(p).margin().bottom).unwrap(), 16.0);

    assert_eq!(st(ul).display(), Display::Block);
    approx(px(&st(ul).padding().left).unwrap(), 40.0);
    assert_eq!(st(ul).inherited.list_style_type, ListStyleType::Disc);
    assert_eq!(st(li).display(), Display::ListItem);
    assert_eq!(st(ol).inherited.list_style_type, ListStyleType::Decimal);

    assert_eq!(st(table).display(), Display::Table);
    assert_eq!(
        st(table).box_model.border_collapse,
        BorderCollapse::Separate
    );
    assert_eq!(st(table).box_model.border_spacing, (2.0, 2.0));
    assert_eq!(st(thead).display(), Display::TableHeaderGroup);
    assert_eq!(st(tbody).display(), Display::TableRowGroup);
    assert_eq!(st(tr).display(), Display::TableRow);
    assert_eq!(st(td).display(), Display::TableCell);
    assert_eq!(st(th).display(), Display::TableCell);
    assert_eq!(st(th).font_weight(), 700);
    assert_eq!(st(th).text_align(), TextAlign::Center);
    approx(px(&st(td).padding().top).unwrap(), 1.0);

    assert_eq!(st(a).color(), Color::rgb(0, 0, 0xee));
    assert!(st(a).text_decoration().underline);
    assert_eq!(st(b).font_weight(), 700);
    assert_eq!(st(i).font_style(), FontStyle::Italic);
    assert_eq!(st(pre).white_space(), WhiteSpace::Pre);
    assert!(st(pre).font_family().iter().any(|f| f == "monospace"));
    assert!(st(code).font_family().iter().any(|f| f == "monospace"));
    assert_eq!(st(img).display(), Display::InlineBlock);
    assert_eq!(st(br).display(), Display::Inline);

    assert_eq!(st(input).display(), Display::InlineBlock);
    assert_eq!(st(hidden_input).display(), Display::None);
    assert_eq!(st(input).box_model.border_width.top, 2.0);
    assert_eq!(st(input).box_model.border_style.top, BorderStyle::Inset);
    assert_eq!(st(input).background_color(), Color::WHITE);
    assert_eq!(st(button).background_color(), Color::rgb(0xef, 0xef, 0xef));
    assert_eq!(st(textarea).white_space(), WhiteSpace::PreWrap);
    assert!(st(textarea).font_family().iter().any(|f| f == "monospace"));
    assert_eq!(st(script).display(), Display::None);
    assert_eq!(st(style).display(), Display::None);

    approx(st(small).font_size(), 12.8);
    assert_eq!(st(sub).box_model.vertical_align, VerticalAlign::Sub);
    assert_eq!(st(sub).display(), Display::Inline);
}

#[test]
fn hidden_attribute_is_important() {
    let (mut dom, _, body) = make_dom();
    let d = add(&mut dom, body, "div", &[("hidden", "")]);
    let age = add(&mut dom, body, "div", &[("hidden", "")]);
    let normal = add(&mut dom, body, "div", &[]);
    let sheet_prop = parse_stylesheet(
        "div { display: block; } #age { display: grid; }",
        Origin::Author,
    );
    let sheet_blk = parse_stylesheet("#age { display: flex; }", Origin::Blocker);
    let media = MediaContext::default();
    let sheets = build_document_stylesheets(&dom, &[], "", &media);
    let mut all = sheets;
    all.push(sheet_prop);
    all.push(sheet_blk);
    let tree = compute_styles(&dom, &all, &media);
    assert_eq!(tree.get(d).unwrap().display(), Display::None);
    assert_eq!(tree.get(age).unwrap().display(), Display::None);
    assert_eq!(tree.get(normal).unwrap().display(), Display::Block);
}

#[test]
fn cascade_specificity_source_order_and_inline() {
    let (mut dom, _, body) = make_dom();
    let p = add(
        &mut dom,
        body,
        "p",
        &[("id", "id"), ("class", "x"), ("style", "color: purple")],
    );
    let p2 = add(&mut dom, body, "p", &[("class", "x")]);
    let p3 = add(&mut dom, body, "p", &[]);
    let css = "p { color: red; } .x { color: green; } #id { color: blue; } p { color: yellow; }";
    let tree = compute(&dom, css);
    // Inline normal beats all stylesheet normal rules.
    assert_eq!(tree.get(p).unwrap().color(), Color::hex(0x800080));
    assert_eq!(tree.get(p2).unwrap().color(), Color::rgb(0, 128, 0));
    assert_eq!(tree.get(p3).unwrap().color(), Color::rgb(255, 255, 0));
}

#[test]
fn important_vs_inline_and_origins_and_blocker() {
    let (mut dom, _, body) = make_dom();
    let inline_normal = add(
        &mut dom,
        body,
        "div",
        &[("id", "a"), ("style", "display: inline")],
    );
    let inline_imp = add(
        &mut dom,
        body,
        "div",
        &[("id", "b"), ("style", "display: inline !important")],
    );
    let blocker_target = add(&mut dom, body, "div", &[("id", "ad")]);
    let blocker_normal = add(
        &mut dom,
        body,
        "div",
        &[("id", "cosmetic"), ("class", "ad")],
    );
    let user_target = add(&mut dom, body, "div", &[("id", "u")]);

    let author = parse_stylesheet(
        "#a { display: block !important; } #b { display: flex !important; } \
         #ad { display: block !important; } #cosmetic { display: block; } #u { color: red; }",
        Origin::Author,
    );
    let blocker = parse_stylesheet(
        "#ad { display: none !important; } .ad { display: none; }",
        Origin::Blocker,
    );
    let user = parse_stylesheet("#u { color: blue; }", Origin::User);
    let media = MediaContext::default();
    let tree = compute_styles(&dom, &[user, author, blocker], &media);
    // Stylesheet important beats inline normal.
    assert_eq!(tree.get(inline_normal).unwrap().display(), Display::Block);
    // Inline important beats stylesheet important.
    assert_eq!(tree.get(inline_imp).unwrap().display(), Display::Inline);
    // Blocker !important beats author !important.
    assert_eq!(tree.get(blocker_target).unwrap().display(), Display::None);
    // Blocker normal beats author normal.
    assert_eq!(tree.get(blocker_normal).unwrap().display(), Display::None);
    // Author normal beats user normal.
    assert_eq!(
        tree.get(user_target).unwrap().color(),
        Color::rgb(255, 0, 0)
    );
}

#[test]
fn layers_cascade_order() {
    let (mut dom, _, body) = make_dom();
    let a = add(&mut dom, body, "div", &[("class", "a")]);
    let b = add(&mut dom, body, "div", &[("class", "b")]);
    let c = add(&mut dom, body, "div", &[("class", "c")]);
    let d = add(&mut dom, body, "div", &[("class", "d")]);

    // Layered normal loses to unlayered normal.
    let tree = compute(
        &dom,
        "@layer base { .a { color: red; } } .a { color: green; }",
    );
    assert_eq!(tree.get(a).unwrap().color(), Color::rgb(0, 128, 0));

    // Layer order beats specificity for normal rules (later layer wins).
    let css = "@layer base, theme; @layer base { #x { color: red; } } @layer theme { .b { color: blue; } }";
    let (mut dom2, _, body2) = make_dom();
    let bx = add(&mut dom2, body2, "div", &[("id", "x"), ("class", "b")]);
    let tree = compute(&dom2, css);
    assert_eq!(tree.get(bx).unwrap().color(), Color::rgb(0, 0, 255));

    // Important layer order is reversed; layered important beats unlayered important.
    let css = "@layer base, theme; @layer base { .c { color: red !important; } } \
               @layer theme { #y { color: blue !important; } } .c { color: green !important; }";
    let (mut dom3, _, body3) = make_dom();
    let cy = add(&mut dom3, body3, "div", &[("id", "y"), ("class", "c")]);
    let tree = compute(&dom3, css);
    assert_eq!(tree.get(cy).unwrap().color(), Color::rgb(255, 0, 0));

    // Nested layer registers a distinct layer after its parent.
    let css = "@layer outer { @layer inner { .d { color: teal; } } .d { color: orange; } }";
    let tree = compute(&dom, css);
    // outer.inner (rank 1) beats rules directly in outer (rank 0) under our order.
    assert_eq!(tree.get(d).unwrap().color(), Color::rgb(0, 128, 128));
    let _ = (b, c);
}

#[test]
fn inheritance_and_wide_keywords() {
    let (mut dom, _, body) = make_dom();
    let parent = add(&mut dom, body, "div", &[("class", "parent")]);
    let child = add(&mut dom, parent, "div", &[("class", "child")]);
    let grand = add(&mut dom, child, "span", &[("class", "grand")]);
    let inherit_display = add(&mut dom, parent, "span", &[("class", "disp-inherit")]);
    let initial_inh = add(&mut dom, child, "div", &[("class", "init")]);
    let unset_inh = add(&mut dom, child, "div", &[("class", "unset")]);

    let css = ".parent { color: rgb(1, 2, 3); text-align: center; display: flex; } \
               .child { text-align: initial; display: block; } \
               .grand { color: inherit; } \
               .disp-inherit { display: inherit; } \
               .init { text-align: initial; } \
               .unset { text-align: unset; }";

    let tree = compute(&dom, css);
    let pst = tree.get(parent).unwrap().as_ref();
    assert_eq!(pst.color(), Color::rgb(1, 2, 3));
    // Inherited from parent.
    assert_eq!(tree.get(child).unwrap().color(), Color::rgb(1, 2, 3));
    assert_eq!(tree.get(grand).unwrap().color(), Color::rgb(1, 2, 3));
    // text-align initial on child -> start; grand does not set it -> inherits start.
    assert_eq!(tree.get(child).unwrap().text_align(), TextAlign::Start);
    assert_eq!(tree.get(grand).unwrap().text_align(), TextAlign::Start);
    // Non-inherited property with inherit keyword copies parent's computed value.
    assert_eq!(tree.get(inherit_display).unwrap().display(), Display::Flex);
    // initial resets inherited property at parent level.
    assert_eq!(
        tree.get(initial_inh).unwrap().text_align(),
        TextAlign::Start
    );
    // unset on inherited property means inherit.
    assert_eq!(tree.get(unset_inh).unwrap().text_align(), TextAlign::Start);

    // Inherit of non-inherited property on child of block.
    let (mut dom2, _, body2) = make_dom();
    let blk = add(&mut dom2, body2, "div", &[]);
    let kid = add(&mut dom2, blk, "span", &[("style", "display: inherit")]);
    let init = add(&mut dom2, blk, "div", &[("style", "display: initial")]);
    let unset = add(&mut dom2, blk, "span", &[("style", "display: unset")]);
    let ua = parse_stylesheet(default_ua_css(), Origin::UserAgent);
    let tree = compute_styles(&dom2, &[ua], &MediaContext::default());
    assert_eq!(tree.get(kid).unwrap().display(), Display::Block);
    assert_eq!(tree.get(init).unwrap().display(), Display::Inline);
    assert_eq!(tree.get(unset).unwrap().display(), Display::Inline);
}

#[test]
fn units_em_rem_vw_vh_percent_calc() {
    let (mut dom, html, body) = make_dom();
    let div = add(&mut dom, body, "div", &[("id", "d")]);
    let kid = add(&mut dom, div, "div", &[("id", "k")]);
    let css = "html { font-size: 20px; } \
               body { font-size: 1.5rem; } \
               #d { font-size: 2em; margin-left: 2em; width: 50vw; height: 10vh; \
                    min-width: calc(2em + 10px); max-width: calc(100% - 20px); \
                    padding: 10%; } \
               #k { font-size: 150%; }";
    let tree = compute(&dom, css);
    let h = tree.get(html).unwrap();
    approx(h.font_size(), 20.0);
    approx(tree.get(body).unwrap().font_size(), 30.0);
    let d = tree.get(div).unwrap();
    approx(d.font_size(), 60.0);
    approx(px(&d.margin().left).unwrap(), 120.0);
    assert_eq!(px(d.width()), Some(400.0));
    assert_eq!(px(d.height()), Some(60.0));
    // min-width calc resolves against element's own font-size (60px).
    assert_eq!(px(&d.box_model.min_width), Some(130.0));
    assert_eq!(
        d.box_model.max_width,
        LengthValue::Calc(CalcValue {
            px: -20.0,
            percent: 100.0
        })
    );
    assert_eq!(d.padding().top, LengthValue::Percent(10.0));
    assert_eq!(d.padding().left, LengthValue::Percent(10.0));
    approx(tree.get(kid).unwrap().font_size(), 90.0);

    // rem on root font-size resolves against initial 16px.
    let (dom2, html2, _) = make_dom();
    let tree2 = compute(&dom2, "html { font-size: 2rem; } body { font-size: 1rem; }");
    approx(tree2.get(html2).unwrap().font_size(), 32.0);
}

#[test]
fn current_color_and_invalid_values_fallback() {
    let (mut dom, _, body) = make_dom();
    let parent = add(&mut dom, body, "div", &[("style", "color: blue")]);
    let child = add(&mut dom, parent, "div", &[("class", "c")]);
    let css = ".c { color: red; border: 2px solid currentColor; background-color: currentcolor; width: calc(10px + nope); display: nonsense; font-size: -5px; }";
    let tree = compute(&dom, css);
    let c = tree.get(child).unwrap();
    assert_eq!(c.color(), Color::rgb(255, 0, 0));
    assert_eq!(c.box_model.border_color.top, Color::rgb(255, 0, 0));
    assert_eq!(c.background_color(), Color::rgb(255, 0, 0));
    assert_eq!(c.box_model.border_width.top, 2.0);
    // Invalid values are ignored -> initial/inherited.
    assert_eq!(c.width(), &LengthValue::Auto);
    assert_eq!(c.display(), Display::Inline);
    approx(c.font_size(), 16.0);

    // Invalid color inherits parent color.
    let (mut dom2, _, body2) = make_dom();
    let p2 = add(&mut dom2, body2, "div", &[("style", "color: green")]);
    let c2 = add(&mut dom2, p2, "div", &[("style", "color: notacolor")]);
    let tree2 = compute(&dom2, "");
    assert_eq!(tree2.get(c2).unwrap().color(), Color::rgb(0, 128, 0));
}

#[test]
fn custom_properties_var_and_fallbacks() {
    let (mut dom, _, body) = make_dom();
    let div = add(&mut dom, body, "div", &[("id", "d")]);
    let parent = add(&mut dom, body, "div", &[("class", "p")]);
    let child = add(&mut dom, parent, "div", &[("class", "c")]);
    let css = ":root { --main: #ff0000; --gap: 10px; } \
               #d { color: var(--main); padding: var(--gap) calc(var(--gap) * 2); \
                    border: var(--bw, 3px) solid var(--main); display: var(--display, block); } \
               .p { --c: rgb(1, 2, 3); } .c { color: var(--c); }";
    let tree = compute(&dom, css);
    let d = tree.get(div).unwrap();
    assert_eq!(d.color(), Color::rgb(255, 0, 0));
    assert_eq!(px(&d.padding().top), Some(10.0));
    assert_eq!(px(&d.padding().right), Some(20.0));
    assert_eq!(px(&d.padding().bottom), Some(10.0));
    assert_eq!(px(&d.padding().left), Some(20.0));
    assert_eq!(d.box_model.border_width.top, 3.0);
    assert_eq!(d.box_model.border_color.top, Color::rgb(255, 0, 0));
    assert_eq!(d.display(), Display::Block);
    // Inherited custom property.
    assert_eq!(tree.get(child).unwrap().color(), Color::rgb(1, 2, 3));
    assert_eq!(
        tree.get(parent).unwrap().custom_property("--c").as_deref(),
        Some("rgb(1, 2, 3)")
    );
}

#[test]
fn custom_property_nested_fallback_and_cycles() {
    let (mut dom, _, body) = make_dom();
    let parent = add(&mut dom, body, "div", &[("style", "color: blue")]);
    let d = add(&mut dom, parent, "div", &[("id", "d")]);
    let e = add(&mut dom, parent, "div", &[("id", "e")]);
    let f = add(&mut dom, parent, "div", &[("id", "f")]);
    let g = add(&mut dom, parent, "div", &[("id", "g")]);
    let css = ":root { --a: var(--b, var(--c, purple)); --x: red; --X: blue; } \
               #d { color: var(--a); } \
               #e { --p: var(--q); --q: var(--p); color: var(--p, orange); } \
               #f { --p: var(--q); --q: var(--p); color: var(--p); } \
               #g { color: var(--x); padding: var(--missing); background-color: var(--X, yellow); background-color: var(--X); }";
    let tree = compute(&dom, css);
    // Nested fallback resolves to purple.
    assert_eq!(tree.get(d).unwrap().color(), Color::rgb(128, 0, 128));
    // Cycle with fallback -> fallback.
    assert_eq!(tree.get(e).unwrap().color(), Color::rgb(255, 165, 0));
    // Cycle without fallback -> invalid at computed-value time -> inherit parent.
    assert_eq!(tree.get(f).unwrap().color(), Color::rgb(0, 0, 255));
    // Custom property names are case-sensitive.
    assert_eq!(tree.get(g).unwrap().color(), Color::rgb(255, 0, 0));
    assert_eq!(
        tree.get(g).unwrap().background_color(),
        Color::rgb(0, 0, 255)
    );
    // Missing custom property without fallback leaves padding at initial 0.
    assert_eq!(px(&tree.get(g).unwrap().padding().top), Some(0.0));
}

#[test]
fn custom_property_depth_cap_is_bounded() {
    let (mut dom, _, body) = make_dom();
    let d = add(&mut dom, body, "div", &[("id", "d")]);
    let mut css = String::from(":root {");
    for i in 0..40 {
        css.push_str(&format!("--v{i}: var(--v{});", i + 1));
    }
    css.push_str("--v40: red; } #d { color: var(--v0, teal); }");
    let tree = compute(&dom, &css);
    assert_eq!(tree.get(d).unwrap().color(), Color::rgb(0, 128, 128));
    assert_eq!(StyleTree::estimated_bytes(&tree), tree.estimated_bytes());
}

#[test]
fn pseudo_elements_are_separate_styles() {
    let (mut dom, _, body) = make_dom();
    let div = add(&mut dom, body, "div", &[("class", "box")]);
    let plain = add(&mut dom, body, "div", &[]);
    let css = ".box { color: green; display: flex; }                .box::before { content: \"hello\"; color: red; display: block; }                .box:after { content: \"!\"; font-weight: bold; }";
    let tree = compute(&dom, css);
    let el = tree.get(div).unwrap();
    assert_eq!(el.display(), Display::Flex);
    assert_eq!(el.color(), Color::rgb(0, 128, 0));
    // Pseudo-element rules do not apply to the element itself.
    assert_eq!(el.content(), &Content::Normal);

    let before = tree.get_pseudo(div, PseudoElement::Before).unwrap();
    assert_eq!(before.color(), Color::rgb(255, 0, 0));
    assert_eq!(before.display(), Display::Block);
    assert_eq!(before.content(), &Content::Text("hello".into()));
    assert_eq!(before.pseudo, Some(PseudoElement::Before));
    // Inherits font-size and other inherited values from the element.
    approx(before.font_size(), 16.0);

    let after = tree.get_pseudo(div, PseudoElement::After).unwrap();
    assert_eq!(after.content(), &Content::Text("!".into()));
    assert_eq!(after.font_weight(), 700);
    assert_eq!(after.display(), Display::Inline);

    assert!(tree.get_pseudo(plain, PseudoElement::Before).is_none());
    assert_eq!(tree.pseudo_len(), 2);
}

#[test]
fn presentational_hints_low_priority() {
    let (mut dom, _, body) = make_dom();
    dom.set_attribute(body, "bgcolor", "#ff0000");
    dom.set_attribute(body, "align", "center");
    let img = add(
        &mut dom,
        body,
        "img",
        &[("width", "120"), ("height", "50%")],
    );
    let img2 = add(&mut dom, body, "img", &[("width", "80")]);
    let table = add(
        &mut dom,
        body,
        "table",
        &[("bgcolor", "blue"), ("border", "2")],
    );
    let td = add(&mut dom, table, "tr", &[]);
    let cell = add(&mut dom, td, "td", &[("align", "right")]);

    let author = parse_stylesheet(
        "#override { width: 10px; } img { width: auto; }",
        Origin::Author,
    );
    let media = MediaContext::default();
    let ua = parse_stylesheet(default_ua_css(), Origin::UserAgent);
    let tree = compute_styles(&dom, &[ua, author], &media);
    assert_eq!(
        tree.get(body).unwrap().background_color(),
        Color::rgb(255, 0, 0)
    );
    assert_eq!(
        tree.get(body).unwrap().text_align(),
        TextAlign::WebkitCenter
    );
    // Author `img { width: auto }` overrides the width attribute hint.
    assert_eq!(tree.get(img).unwrap().width(), &LengthValue::Auto);
    assert_eq!(tree.get(img).unwrap().height(), &LengthValue::Percent(50.0));
    assert_eq!(tree.get(img2).unwrap().width(), &LengthValue::Auto);
    // Without overriding author rule, hint applies.
    let tree2 = compute_styles_with_hints(&dom);
    assert_eq!(px(tree2.get(img).unwrap().width()), Some(120.0));
    assert_eq!(px(tree2.get(img2).unwrap().width()), Some(80.0));
    assert_eq!(
        tree2.get(table).unwrap().background_color(),
        Color::rgb(0, 0, 255)
    );
    assert_eq!(tree2.get(table).unwrap().box_model.border_width.top, 2.0);
    assert_eq!(
        tree2.get(table).unwrap().box_model.border_style.top,
        BorderStyle::Solid
    );
    assert_eq!(tree2.get(cell).unwrap().text_align(), TextAlign::Right);
}

#[test]
fn frameset_frame_noframes_and_iframe_ua_rules() {
    let (mut dom, _html, body) = make_dom();
    let frameset = add(&mut dom, body, "frameset", &[]);
    let frame = add(&mut dom, frameset, "frame", &[]);
    let noframes = add(&mut dom, frameset, "noframes", &[]);
    let iframe = add(&mut dom, body, "iframe", &[]);

    let tree = ua_only(&dom);
    assert_eq!(tree.get(frameset).unwrap().display(), Display::Block);
    assert_eq!(tree.get(frame).unwrap().display(), Display::Block);
    assert_eq!(tree.get(noframes).unwrap().display(), Display::None);
    let iframe_style = tree.get(iframe).unwrap();
    assert_eq!(iframe_style.display(), Display::InlineBlock);
    assert_eq!(iframe_style.box_model.border_width.top, 2.0);
    assert_eq!(iframe_style.box_model.border_width.left, 2.0);
    assert_eq!(iframe_style.box_model.border_style.top, BorderStyle::Inset);
    assert_eq!(
        iframe_style.box_model.border_color.top,
        Color::rgb(0x76, 0x76, 0x76)
    );
    assert_eq!(iframe_style.overflow_x(), Overflow::Hidden);
    assert_eq!(iframe_style.overflow_y(), Overflow::Hidden);
}

#[test]
fn body_background_attribute_maps_to_background_image_hint() {
    let (mut dom, _html, body) = make_dom();
    dom.set_attribute(body, "background", " images/bg.png ");
    dom.set_attribute(body, "bgcolor", "#112233");
    let tree = compute_styles_with_hints(&dom);
    let style = tree.get(body).unwrap();
    assert_eq!(
        style.box_model.background_image.as_deref(),
        Some("url(images/bg.png)")
    );
    assert_eq!(style.background_color(), Color::rgb(0x11, 0x22, 0x33));
    assert_eq!(
        style.box_model.background_layers,
        vec![BackgroundImage::Url {
            url: "images/bg.png".to_string(),
            base: None,
        }]
    );

    // Empty background attribute is ignored.
    let (mut dom2, _html2, body2) = make_dom();
    dom2.set_attribute(body2, "background", "   ");
    let tree2 = compute_styles_with_hints(&dom2);
    assert!(
        tree2
            .get(body2)
            .unwrap()
            .box_model
            .background_image
            .is_none()
    );

    // Author declarations still override the presentational hint.
    let (mut dom3, _html3, body3) = make_dom();
    dom3.set_attribute(body3, "background", "hint.png");
    let sheet = parse_stylesheet(
        "body { background-image: url(author.png); }",
        Origin::Author,
    );
    let tree3 = compute_styles(&dom3, &[sheet], &MediaContext::default());
    assert_eq!(
        tree3
            .get(body3)
            .unwrap()
            .box_model
            .background_image
            .as_deref(),
        Some("url(author.png)")
    );
}

fn compute_styles_with_hints(dom: &DomTree) -> StyleTree {
    let media = MediaContext::default();
    let ua = parse_stylesheet(default_ua_css(), Origin::UserAgent);
    compute_styles(dom, &[ua], &media)
}

#[test]
fn prefixed_text_align_and_table_attribute_hints() {
    let (mut dom, _, body) = make_dom();
    let center = add(&mut dom, body, "center", &[]);
    let table = add(
        &mut dom,
        center,
        "table",
        &[("cellpadding", "0"), ("cellspacing", "3")],
    );
    let tr = add(&mut dom, table, "tr", &[("valign", "top")]);
    let td = add(
        &mut dom,
        tr,
        "td",
        &[("align", "center"), ("nowrap", ""), ("width", "25%")],
    );
    let centered_table = add(&mut dom, body, "table", &[("align", "center")]);

    let tree = compute_styles_with_hints(&dom);
    assert_eq!(
        tree.get(center).unwrap().text_align(),
        TextAlign::WebkitCenter
    );
    let table_style = tree.get(table).unwrap();
    assert_eq!(table_style.box_model.border_spacing, (3.0, 3.0));
    let td_style = tree.get(td).unwrap();
    assert_eq!(px(&td_style.padding().top), Some(0.0));
    assert_eq!(px(&td_style.padding().left), Some(0.0));
    assert_eq!(td_style.white_space(), WhiteSpace::Nowrap);
    assert_eq!(td_style.text_align(), TextAlign::WebkitCenter);
    assert_eq!(td_style.width(), &LengthValue::Percent(25.0));
    assert_eq!(
        tree.get(tr).unwrap().box_model.vertical_align,
        VerticalAlign::Top
    );
    let centered_style = tree.get(centered_table).unwrap();
    assert_eq!(centered_style.margin().left, LengthValue::Auto);
    assert_eq!(centered_style.margin().right, LengthValue::Auto);
}

#[test]
fn text_align_webkit_center_is_distinct_from_plain_center() {
    let (mut dom, _, body) = make_dom();
    let plain = add(&mut dom, body, "div", &[("id", "plain")]);
    let prefixed = add(&mut dom, body, "div", &[("id", "prefixed")]);
    let css = "#plain { text-align: center; } #prefixed { text-align: -webkit-center; }";
    let tree = compute(&dom, css);
    assert_eq!(tree.get(plain).unwrap().text_align(), TextAlign::Center);
    assert_eq!(
        tree.get(prefixed).unwrap().text_align(),
        TextAlign::WebkitCenter
    );
}

#[test]
fn media_queries_evaluate_against_context() {
    let (mut dom, _, body) = make_dom();
    let wide = add(&mut dom, body, "div", &[("id", "wide")]);
    let dark = add(&mut dom, body, "div", &[("id", "dark")]);
    let screen = add(&mut dom, body, "div", &[("id", "screen")]);
    let print = add(&mut dom, body, "div", &[("id", "print")]);
    let unknown = add(&mut dom, body, "div", &[("id", "unknown")]);
    let list = add(&mut dom, body, "div", &[("id", "list")]);
    let css = "@media screen and (min-width: 600px) and (max-width: 1000px) { #wide { color: red } }                @media (prefers-color-scheme: dark) { #dark { color: white } }                @media screen { #screen { display: block } }                @media print { #print { display: block } }                @media (unknown-feature: 1) { #unknown { display: block } }                @media print, (min-height: 500px) { #list { display: block } }                @media not print { #dark { display: block } }";
    let light = MediaContext::default();
    let tree = compute_ctx(&dom, css, &light);
    assert_eq!(tree.get(wide).unwrap().color(), Color::rgb(255, 0, 0));
    assert_eq!(tree.get(dark).unwrap().color(), Color::BLACK);
    assert_eq!(tree.get(screen).unwrap().display(), Display::Block);
    assert_eq!(tree.get(print).unwrap().display(), Display::Inline);
    assert_eq!(tree.get(unknown).unwrap().display(), Display::Inline);
    assert_eq!(tree.get(list).unwrap().display(), Display::Block);
    assert_eq!(tree.get(dark).unwrap().display(), Display::Block);

    let dark_ctx = MediaContext {
        viewport_width: 500.0,
        viewport_height: 600.0,
        prefers_dark: true,
        prefers_reduced_motion: true,
    };
    let tree = compute_ctx(&dom, css, &dark_ctx);
    assert_eq!(tree.get(wide).unwrap().color(), Color::BLACK);
    assert_eq!(tree.get(dark).unwrap().color(), Color::WHITE);

    let tiny = MediaContext {
        viewport_width: 400.0,
        viewport_height: 400.0,
        ..MediaContext::default()
    };
    let tree = compute_ctx(&dom, css, &tiny);
    assert_eq!(tree.get(list).unwrap().display(), Display::Inline);

    // @media print rules are preserved by parsing and can be evaluated later.
    let sheet = parse_stylesheet("@media print { p { color: red } }", Origin::Author);
    assert_eq!(sheet.rules.len(), 1);
    assert!(!sheet.rules[0].media.as_ref().unwrap().matches(&light));
}

#[test]
fn supports_rules() {
    let (mut dom, _, body) = make_dom();
    let grid = add(&mut dom, body, "div", &[("id", "grid")]);
    let bad = add(&mut dom, body, "div", &[("id", "bad")]);
    let notbad = add(&mut dom, body, "div", &[("id", "notbad")]);
    let combo = add(&mut dom, body, "div", &[("id", "combo")]);
    let selector = add(&mut dom, body, "div", &[("id", "selector")]);
    let mix = add(&mut dom, body, "div", &[("id", "mix")]);
    let css = "@supports (display: grid) { #grid { display: grid } }                @supports (display: bogus) { #bad { display: block } }                @supports not (display: bogus) { #notbad { display: block } }                @supports (display: grid) and (color: red) { #combo { display: flex } }                @supports selector(div > p) { #selector { display: block } }                @supports (color: color-mix(in srgb, red, blue)) { #mix { display: block } }";
    let tree = compute(&dom, css);
    assert_eq!(tree.get(grid).unwrap().display(), Display::Grid);
    assert_eq!(tree.get(bad).unwrap().display(), Display::Inline);
    assert_eq!(tree.get(notbad).unwrap().display(), Display::Block);
    assert_eq!(tree.get(combo).unwrap().display(), Display::Flex);
    assert_eq!(tree.get(selector).unwrap().display(), Display::Block);
    assert_eq!(tree.get(mix).unwrap().display(), Display::Block);
}

#[test]
fn flex_and_grid_properties() {
    let (mut dom, _, body) = make_dom();
    let f1 = add(&mut dom, body, "div", &[("id", "f1")]);
    let f2 = add(&mut dom, body, "div", &[("id", "f2")]);
    let g = add(&mut dom, body, "div", &[("id", "g")]);
    let css = "#f1 { display: flex; flex-direction: column-reverse; flex-wrap: wrap;                     justify-content: space-between; align-items: center; align-self: flex-end;                     align-content: space-around; flex: 1; order: 3; gap: 10px 20px; }                #f2 { flex: 2 3 100px; }                #g { display: grid; grid-template-columns: 1fr minmax(100px, 1fr) repeat(3, 20px 1fr) auto;                     grid-template-rows: repeat(auto-fit, 40px); grid-column: 1 / 3;                     grid-row: span 2; grid-auto-flow: column dense; }";
    let tree = compute(&dom, css);
    let st = tree.get(f1).unwrap();
    assert_eq!(st.flex.direction, FlexDirection::ColumnReverse);
    assert_eq!(st.flex.wrap, FlexWrap::Wrap);
    assert_eq!(st.flex.justify_content, JustifyContent::SpaceBetween);
    assert_eq!(st.flex.align_items, AlignItems::Center);
    assert_eq!(st.flex.align_self, AlignSelf::FlexEnd);
    assert_eq!(st.flex.grow, 1.0);
    assert_eq!(st.flex.shrink, 1.0);
    assert_eq!(st.flex.basis, LengthValue::Percent(0.0));
    assert_eq!(st.flex.order, 3);
    assert_eq!(px(&st.flex.row_gap), Some(10.0));
    assert_eq!(px(&st.flex.column_gap), Some(20.0));

    let st2 = tree.get(f2).unwrap();
    assert_eq!(st2.flex.grow, 2.0);
    assert_eq!(st2.flex.shrink, 3.0);
    assert_eq!(px(&st2.flex.basis), Some(100.0));

    let gs = tree.get(g).unwrap();
    assert_eq!(gs.display(), Display::Grid);
    assert_eq!(gs.grid.template_columns.len(), 4);
    assert!(matches!(gs.grid.template_columns[0], GridTrack::Fr(_)));
    assert!(matches!(
        gs.grid.template_columns[1],
        GridTrack::MinMax(_, _)
    ));
    assert!(matches!(
        gs.grid.template_columns[2],
        GridTrack::Repeat {
            count: RepeatCount::Count(3),
            ..
        }
    ));
    assert!(matches!(gs.grid.template_columns[3], GridTrack::Auto));
    assert_eq!(gs.grid.column_start, Some(GridLine::Line(1)));
    assert_eq!(gs.grid.column_end, Some(GridLine::Line(3)));
    assert_eq!(gs.grid.row_start, Some(GridLine::Span(2)));
    assert_eq!(gs.grid.auto_flow, GridAutoFlow::ColumnDense);

    // Defaults.
    let (mut d2, _, b2) = make_dom();
    let plain = add(&mut d2, b2, "div", &[]);
    let t2 = compute(&d2, "");
    let p = t2.get(plain).unwrap();
    assert_eq!(p.flex.direction, FlexDirection::Row);
    assert_eq!(p.flex.wrap, FlexWrap::Nowrap);
    assert_eq!(p.flex.grow, 0.0);
    assert_eq!(p.flex.shrink, 1.0);
    assert_eq!(p.flex.basis, LengthValue::Auto);
    assert_eq!(p.z_index(), None);
    assert_eq!(p.opacity(), 1.0);
    assert_eq!(p.box_sizing(), BoxSizing::ContentBox);
    assert_eq!(p.box_model.border_width, EdgeSizes::ZERO);
}

#[test]
fn flex_flow_shorthand_sets_and_resets_direction_and_wrap() {
    let (mut dom, _, body) = make_dom();
    let a = add(&mut dom, body, "div", &[("id", "a")]);
    let b = add(&mut dom, body, "div", &[("id", "b")]);
    let c = add(&mut dom, body, "div", &[("id", "c")]);
    let d = add(&mut dom, body, "div", &[("id", "d")]);
    let e = add(&mut dom, body, "div", &[("id", "e")]);
    let css = "\
        #a { flex-direction: row; flex-wrap: wrap; flex-flow: column; } \
        #b { flex-flow: wrap column-reverse; } \
        #c { flex-flow: row wrap-reverse; } \
        #d { flex-flow: column nowrap; } \
        #e { flex-flow: wrap; }";
    let tree = compute(&dom, css);
    let sa = tree.get(a).unwrap();
    assert_eq!(sa.flex.direction, FlexDirection::Column);
    assert_eq!(sa.flex.wrap, FlexWrap::Nowrap);
    let sb = tree.get(b).unwrap();
    assert_eq!(sb.flex.direction, FlexDirection::ColumnReverse);
    assert_eq!(sb.flex.wrap, FlexWrap::Wrap);
    let sc = tree.get(c).unwrap();
    assert_eq!(sc.flex.direction, FlexDirection::Row);
    assert_eq!(sc.flex.wrap, FlexWrap::WrapReverse);
    let sd = tree.get(d).unwrap();
    assert_eq!(sd.flex.direction, FlexDirection::Column);
    assert_eq!(sd.flex.wrap, FlexWrap::Nowrap);
    let se = tree.get(e).unwrap();
    assert_eq!(se.flex.direction, FlexDirection::Row);
    assert_eq!(se.flex.wrap, FlexWrap::Wrap);
    assert!(is_supported_property("flex-flow"));
}

#[test]
fn grid_template_shorthand_parses_areas_rows_and_columns() {
    let (mut dom, _, body) = make_dom();
    let a = add(&mut dom, body, "div", &[("id", "a")]);
    let b = add(&mut dom, body, "div", &[("id", "b")]);
    let c = add(&mut dom, body, "div", &[("id", "c")]);
    let none = add(&mut dom, body, "div", &[("id", "none")]);
    let css = "\
        #a { display: grid; grid-template: \"head head\" 30px \"left right\" 40px / 1fr 2fr; } \
        #b { grid-template: \"only\" / 100px; } \
        #c { grid-template: 20px 30px / 10px 20px; } \
        #none { grid-template: \"x y\" / 1fr 1fr; grid-template: none; }";
    let tree = compute(&dom, css);
    let sa = tree.get(a).unwrap();
    assert_eq!(sa.grid.template_areas.len(), 2);
    assert_eq!(sa.grid.template_areas[0][0].as_deref(), Some("head"));
    assert_eq!(sa.grid.template_areas[0][1].as_deref(), Some("head"));
    assert_eq!(sa.grid.template_areas[1][0].as_deref(), Some("left"));
    assert_eq!(sa.grid.template_areas[1][1].as_deref(), Some("right"));
    assert_eq!(sa.grid.template_rows.len(), 2);
    assert!(matches!(sa.grid.template_rows[0], GridTrack::Px(v) if (v - 30.0).abs() < 0.01));
    assert!(matches!(sa.grid.template_rows[1], GridTrack::Px(v) if (v - 40.0).abs() < 0.01));
    assert_eq!(sa.grid.template_columns.len(), 2);
    assert!(matches!(sa.grid.template_columns[0], GridTrack::Fr(v) if (v - 1.0).abs() < 0.01));
    assert!(matches!(sa.grid.template_columns[1], GridTrack::Fr(v) if (v - 2.0).abs() < 0.01));

    let sb = tree.get(b).unwrap();
    assert_eq!(sb.grid.template_areas.len(), 1);
    assert_eq!(sb.grid.template_rows, vec![GridTrack::Auto]);
    assert!(
        matches!(sb.grid.template_columns.as_slice(), [GridTrack::Px(v)] if (v - 100.0).abs() < 0.01)
    );

    let sc = tree.get(c).unwrap();
    assert_eq!(sc.grid.template_areas.len(), 0);
    assert!(
        matches!(sc.grid.template_rows.as_slice(), [GridTrack::Px(a), GridTrack::Px(b)] if (a - 20.0).abs() < 0.01 && (b - 30.0).abs() < 0.01)
    );
    assert!(
        matches!(sc.grid.template_columns.as_slice(), [GridTrack::Px(a), GridTrack::Px(b)] if (a - 10.0).abs() < 0.01 && (b - 20.0).abs() < 0.01)
    );

    let sn = tree.get(none).unwrap();
    assert!(sn.grid.template_areas.is_empty());
    assert!(sn.grid.template_rows.is_empty());
    assert!(sn.grid.template_columns.is_empty());
    assert!(is_supported_property("grid-template"));
}

#[test]
fn border_width_keywords_and_default_medium() {
    let (mut dom, _, body) = make_dom();
    let solid = add(&mut dom, body, "div", &[("id", "solid")]);
    let thin = add(&mut dom, body, "div", &[("id", "thin")]);
    let thick = add(&mut dom, body, "div", &[("id", "thick")]);
    let none = add(&mut dom, body, "div", &[("id", "none")]);
    let css = "#solid { border-style: solid; }                #thin { border: thin solid red; }                #thick { border-style: solid; border-width: thick; }                #none { border: 5px solid red; border-top-style: none; border-left-style: hidden; }";
    let tree = compute(&dom, css);
    // Initial border-width is medium = 3px once a style is present.
    assert_eq!(tree.get(solid).unwrap().box_model.border_width.top, 3.0);
    assert_eq!(tree.get(solid).unwrap().box_model.border_width.left, 3.0);
    assert_eq!(tree.get(thin).unwrap().box_model.border_width.top, 1.0);
    assert_eq!(tree.get(thick).unwrap().box_model.border_width.bottom, 5.0);
    let n = tree.get(none).unwrap();
    assert_eq!(n.box_model.border_width.right, 5.0);
    assert_eq!(n.box_model.border_width.bottom, 5.0);
    assert_eq!(n.box_model.border_width.top, 0.0);
    assert_eq!(n.box_model.border_width.left, 0.0);
}

#[test]
fn text_and_table_properties_and_shorthands() {
    let (mut dom, _, body) = make_dom();
    let d = add(&mut dom, body, "div", &[("id", "d")]);
    let css = "#d { font: italic bold 20px/1.5 \"DejaVu Sans\", sans-serif;                     text-decoration: underline line-through; text-transform: uppercase;                     letter-spacing: 0.1em; word-spacing: 4px;                     visibility: hidden; cursor: pointer; pointer-events: none;                     list-style: square; vertical-align: middle;                     border-collapse: collapse; border-spacing: 3px 5px; table-layout: fixed;                     text-align: justify; white-space: pre-wrap;                     background: #112233 url(bg.png) no-repeat; }";
    let tree = compute(&dom, css);
    let s = tree.get(d).unwrap();
    assert_eq!(s.font_style(), FontStyle::Italic);
    assert_eq!(s.font_weight(), 700);
    approx(s.font_size(), 20.0);
    assert_eq!(s.line_height(), LineHeight::Number(1.5));
    assert_eq!(
        s.font_family(),
        &["DejaVu Sans".to_string(), "sans-serif".to_string()]
    );
    assert!(s.text_decoration().underline);
    assert!(s.text_decoration().line_through);
    assert!(!s.text_decoration().overline);
    assert_eq!(s.inherited.text_transform, TextTransform::Uppercase);
    approx(s.inherited.letter_spacing, 2.0);
    approx(s.inherited.word_spacing, 4.0);
    assert_eq!(s.visibility(), Visibility::Hidden);
    assert_eq!(s.cursor(), Cursor::Pointer);
    assert_eq!(s.pointer_events(), PointerEvents::None);
    assert_eq!(s.inherited.list_style_type, ListStyleType::Square);
    assert_eq!(s.box_model.vertical_align, VerticalAlign::Middle);
    assert_eq!(s.box_model.border_collapse, BorderCollapse::Collapse);
    assert_eq!(s.box_model.border_spacing, (3.0, 5.0));
    assert_eq!(s.box_model.table_layout, TableLayout::Fixed);
    assert_eq!(s.text_align(), TextAlign::Justify);
    assert_eq!(s.white_space(), WhiteSpace::PreWrap);
    assert_eq!(s.background_color(), Color::hex(0x112233));
    assert_eq!(s.box_model.background_image.as_deref(), Some("url(bg.png)"));

    // line-height percent and px, and shorthand/longhand ordering.
    let (mut d2, _, b2) = make_dom();
    let p = add(&mut d2, b2, "p", &[("id", "p")]);
    let css = "#p { font-size: 20px; line-height: 150%; margin: 5px; margin-top: 12px; border: 1px solid red; border-top-width: 4px; }";
    let t2 = compute(&d2, css);
    let s2 = t2.get(p).unwrap();
    assert_eq!(s2.line_height(), LineHeight::Px(30.0));
    assert_eq!(px(&s2.margin().top), Some(12.0));
    assert_eq!(px(&s2.margin().right), Some(5.0));
    assert_eq!(s2.box_model.border_width.top, 4.0);
    assert_eq!(s2.box_model.border_width.right, 1.0);
}

#[test]
fn pointer_events_inherits_and_supports_wide_keywords() {
    let (mut dom, _, body) = make_dom();
    let parent = add(&mut dom, body, "div", &[("id", "parent")]);
    let child = add(&mut dom, parent, "div", &[("id", "child")]);
    let auto = add(&mut dom, parent, "div", &[("id", "auto")]);
    let reset = add(&mut dom, auto, "div", &[("id", "reset")]);
    let inherited = add(&mut dom, parent, "div", &[("id", "inherited")]);
    let css = "#parent { pointer-events: none; }
        #auto { pointer-events: auto; }
        #reset { pointer-events: initial; }
        #inherited { pointer-events: inherit; }";
    let tree = compute(&dom, css);
    assert_eq!(
        tree.get(parent).unwrap().pointer_events(),
        PointerEvents::None
    );
    // Unspecified child inherits `none` from its parent.
    assert_eq!(
        tree.get(child).unwrap().pointer_events(),
        PointerEvents::None
    );
    // Explicit `auto` overrides inheritance; `initial` resets to auto.
    assert_eq!(
        tree.get(auto).unwrap().pointer_events(),
        PointerEvents::Auto
    );
    assert_eq!(
        tree.get(reset).unwrap().pointer_events(),
        PointerEvents::Auto
    );
    assert_eq!(
        tree.get(inherited).unwrap().pointer_events(),
        PointerEvents::None
    );
    let (fresh_dom, _, fresh_body) = make_dom();
    let fresh = compute(&fresh_dom, "");
    assert_eq!(
        fresh.get(fresh_body).unwrap().pointer_events(),
        PointerEvents::Auto
    );
}

#[test]
fn presentational_ua_sheet_is_cached_and_exposed() {
    assert!(default_ua_css().contains("display: block"));
    let (dom, _, _) = make_dom();
    let media = MediaContext::default();
    let s1 = build_document_stylesheets(&dom, &[], "", &media);
    let s2 = build_document_stylesheets(&dom, &[], "", &media);
    assert_eq!(s1.len(), 1);
    assert_eq!(s2.len(), 1);
    assert_eq!(s1[0].origin, Origin::UserAgent);
    assert_eq!(s1[0].rules.len(), s2[0].rules.len());
}

#[test]
fn build_document_stylesheets_order_and_style_media() {
    let (mut dom, html, body) = make_dom();
    let _ = html;
    let normal = add(&mut dom, body, "style", &[]);
    add_text(&mut dom, normal, "p { color: red }");
    let printed = add(&mut dom, body, "style", &[("media", "print")]);
    add_text(&mut dom, printed, "p { color: green }");
    let matching = add(
        &mut dom,
        body,
        "style",
        &[("media", "screen and (min-width: 100px)")],
    );
    add_text(&mut dom, matching, "p { color: blue }");
    let media = MediaContext::default();
    let sheets = build_document_stylesheets(
        &dom,
        &[
            (".ext { display: block }".to_string(), Origin::Author),
            (".ext2 { display: flex }".to_string(), Origin::Author),
        ],
        ".ad { display: none !important }",
        &media,
    );
    let origins: Vec<Origin> = sheets.iter().map(|s| s.origin).collect();
    assert_eq!(
        origins,
        vec![
            Origin::UserAgent,
            Origin::Blocker,
            Origin::Author,
            Origin::Author,
            Origin::Author,
            Origin::Author,
        ]
    );
    let p = add(&mut dom, body, "p", &[]);
    let tree = compute_styles(&dom, &sheets, &media);
    // Later style element matching media wins over earlier style element.
    assert_eq!(tree.get(p).unwrap().color(), Color::rgb(0, 0, 255));
}

#[test]
fn arc_sharing_and_memory_estimate() {
    let (mut dom, _, body) = make_dom();
    let mut divs = Vec::new();
    for _ in 0..200 {
        divs.push(add(&mut dom, body, "div", &[]));
    }
    let tree = compute(&dom, "body { color: rgb(1, 2, 3); }");
    assert_eq!(
        tree.len(),
        dom.nodes()
            .iter()
            .filter(|n| { matches!(n.data, browser_dom::NodeData::Element(_)) })
            .count()
    );
    assert_eq!(tree.iter().count(), tree.len());
    assert!(!tree.is_empty());

    let first = tree.get(divs[0]).unwrap();
    let mut distinct_inh = std::collections::HashSet::new();
    let mut distinct_box = std::collections::HashSet::new();
    let mut distinct_flex = std::collections::HashSet::new();
    let mut distinct_grid = std::collections::HashSet::new();
    for d in &divs {
        let s = tree.get(*d).unwrap();
        distinct_inh.insert(Arc::as_ptr(&s.inherited) as usize);
        distinct_box.insert(Arc::as_ptr(&s.box_model) as usize);
        distinct_flex.insert(Arc::as_ptr(&s.flex) as usize);
        distinct_grid.insert(Arc::as_ptr(&s.grid) as usize);
    }
    assert_eq!(distinct_inh.len(), 1);
    assert_eq!(tree.get(divs[0]).unwrap().color(), Color::rgb(1, 2, 3));
    assert_eq!(distinct_box.len(), 1);
    assert_eq!(
        Arc::as_ptr(&tree.get(body).unwrap().inherited),
        Arc::as_ptr(&tree.get(divs[0]).unwrap().inherited)
    );
    assert_eq!(distinct_flex.len(), 1);
    assert_eq!(distinct_grid.len(), 1);

    // Style sharing: same box arc pointer across siblings.
    assert!(Arc::ptr_eq(
        &tree.get(divs[0]).unwrap().box_model,
        &first.box_model
    ));

    let bytes = tree.estimated_bytes();
    assert!(bytes > 0);
    assert!(
        bytes < dom.nodes().len() * 600 + 4096,
        "estimate too large: {bytes}"
    );
    assert_eq!(MemoryUsage::estimated_bytes(&tree), bytes);
    assert!(MemoryUsage::estimated_bytes(first.as_ref()) > 0);

    // Fallback for unknown node.
    assert!(tree.get(NodeId(999_999)).is_none());
    let fallback = tree.style_for(NodeId(999_999));
    assert_eq!(fallback.display(), Display::Inline);
}

#[test]
fn inline_style_attribute_parsing() {
    let (mut dom, _, body) = make_dom();
    let d = add(
        &mut dom,
        body,
        "div",
        &[(
            "style",
            "color: red; display: grid; broken; margin: 1px 2px",
        )],
    );
    let tree = compute(&dom, "div { color: blue; display: block; margin: 9px; }");
    let s = tree.get(d).unwrap();
    assert_eq!(s.color(), Color::rgb(255, 0, 0));
    assert_eq!(s.display(), Display::Grid);
    assert_eq!(px(&s.margin().top), Some(1.0));
    assert_eq!(px(&s.margin().right), Some(2.0));
}

#[test]
fn rule_count_cap_does_not_panic() {
    let mut css = String::with_capacity(1_400_000);
    for _ in 0..100_050 {
        css.push_str("a{color:red}\n");
    }
    let sheet = parse_stylesheet(&css, Origin::Author);
    assert_eq!(sheet.rules.len(), MAX_RULES);
}

#[test]
fn content_attr_and_logical_box_properties() {
    let (mut dom, _, body) = make_dom();
    let el = add(&mut dom, body, "div", &[("class", "x"), ("title", "Note")]);
    let css = "\
        .x { \
            margin-inline-start: -16rem; margin-inline-end: 2px; \
            margin-block-start: 3px; margin-block-end: 4px; \
            padding-inline-start: 5px; padding-inline-end: 6px; \
            padding-block-start: 7px; padding-block-end: 8px; \
        } \
        .x::after { content: attr(title); } \
        .x::before { content: \"[\" attr(\"title\") \"]\"; }";
    let tree = compute(&dom, css);
    let s = tree.get(el).unwrap();
    approx(px(&s.margin().left).unwrap(), -256.0);
    approx(px(&s.margin().right).unwrap(), 2.0);
    approx(px(&s.margin().top).unwrap(), 3.0);
    approx(px(&s.margin().bottom).unwrap(), 4.0);
    approx(px(&s.padding().left).unwrap(), 5.0);
    approx(px(&s.padding().right).unwrap(), 6.0);
    approx(px(&s.padding().top).unwrap(), 7.0);
    approx(px(&s.padding().bottom).unwrap(), 8.0);

    let after = tree.get_pseudo(el, PseudoElement::After).unwrap();
    assert_eq!(after.content(), &Content::Attr("title".into()));
    let before = tree.get_pseudo(el, PseudoElement::Before).unwrap();
    assert_eq!(
        before.content(),
        &Content::Parts(vec![
            ContentItem::Text("[".into()),
            ContentItem::Attr("title".into()),
            ContentItem::Text("]".into()),
        ])
    );
    assert!(is_supported_property("margin-inline-start"));
    assert!(is_supported_property("padding-block-end"));
}

#[test]
fn transform_and_origin_parsing() {
    let (mut dom, _, body) = make_dom();
    let el = add(&mut dom, body, "div", &[("class", "x")]);
    let css = "\
        .x { \
            transform: translateX(16rem) translateY(-5px) translate(10%, 20px) \
                scale(2) scaleX(0.5) scaleY(3) rotate(90deg) rotate(0.5rad) \
                translate3d(1px, 2px, 3px); \
            transform-origin: left bottom; \
        }";
    let tree = compute(&dom, css);
    let s = tree.get(el).unwrap();
    assert_eq!(
        s.transform(),
        &[
            TransformFunction::TranslateX(LengthValue::Px(256.0)),
            TransformFunction::TranslateY(LengthValue::Px(-5.0)),
            TransformFunction::Translate(LengthValue::Percent(10.0), LengthValue::Px(20.0)),
            TransformFunction::Scale(2.0, 2.0),
            TransformFunction::Scale(0.5, 1.0),
            TransformFunction::Scale(1.0, 3.0),
            TransformFunction::Rotate(std::f32::consts::FRAC_PI_2),
            TransformFunction::Rotate(0.5),
            TransformFunction::Translate(LengthValue::Px(1.0), LengthValue::Px(2.0)),
        ]
    );
    assert_eq!(s.transform_origin().x, LengthValue::Px(0.0));
    assert_eq!(s.transform_origin().y, LengthValue::Percent(100.0));

    let tree = compute(
        &dom,
        ".x { transform: translateX(5px); } .x { transform: none; }",
    );
    assert!(tree.get(el).unwrap().transform().is_empty());

    let tree = compute(
        &dom,
        ".x { font-size: 20px; transform: translateX(2em); transform-origin: 10px 25%; }",
    );
    let s = tree.get(el).unwrap();
    assert_eq!(
        s.transform(),
        &[TransformFunction::TranslateX(LengthValue::Px(40.0))]
    );
    assert_eq!(s.transform_origin().x, LengthValue::Px(10.0));
    assert_eq!(s.transform_origin().y, LengthValue::Percent(25.0));

    assert!(is_supported_property("transform-origin"));
}

#[test]
fn individual_transform_properties_parse_and_reset() {
    let (mut dom, _, body) = make_dom();
    let el = add(&mut dom, body, "div", &[("class", "x")]);
    let tree = compute(
        &dom,
        ".x { translate: 10% 20px; rotate: 90deg; scale: 2 3; }",
    );
    let s = tree.get(el).unwrap();
    assert_eq!(
        s.translate(),
        Some(&(LengthValue::Percent(10.0), LengthValue::Px(20.0)))
    );
    assert_eq!(s.rotate(), Some(std::f32::consts::FRAC_PI_2));
    assert_eq!(s.scale(), Some((2.0, 3.0)));
    assert!(s.has_transform());
    assert!(is_supported_property("translate"));
    assert!(is_supported_property("rotate"));
    assert!(is_supported_property("scale"));

    let tree = compute(
        &dom,
        ".x { translate: 10px; rotate: 0.5turn; scale: 150%; }",
    );
    let s = tree.get(el).unwrap();
    assert_eq!(
        s.translate(),
        Some(&(LengthValue::Px(10.0), LengthValue::Px(0.0)))
    );
    assert_eq!(s.rotate(), Some(std::f32::consts::PI));
    assert_eq!(s.scale(), Some((1.5, 1.5)));

    let tree = compute(
        &dom,
        ".x { translate: 10px; rotate: 45deg; scale: 2; } \
         .x { translate: none; rotate: none; scale: none; }",
    );
    let s = tree.get(el).unwrap();
    assert_eq!(s.translate(), None);
    assert_eq!(s.rotate(), None);
    assert_eq!(s.scale(), None);
    assert!(!s.has_transform());
}

#[test]
fn custom_properties_are_copy_on_write_shared() {
    let (mut dom, _, body) = make_dom();
    let root = add(&mut dom, body, "div", &[("id", "root")]);
    let child = add(&mut dom, root, "div", &[("id", "child")]);
    let grandchild = add(&mut dom, child, "div", &[("id", "grandchild")]);
    let sibling = add(&mut dom, root, "div", &[("id", "sibling")]);
    let plain = add(&mut dom, sibling, "div", &[("id", "plain")]);
    let mut css = String::from("#root {");
    for i in 0..200 {
        css.push_str(&format!("--p{i}: {i}px;"));
    }
    css.push_str(
        "} #child { --p0: 99px; --own: 3px; --p2: inherit; --p3: unset; --p4: initial; } \
         #grandchild { color: red; } #sibling { }",
    );
    let tree = compute(&dom, &css);
    let rs = tree.get(root).unwrap();
    let cs = tree.get(child).unwrap();
    let gs = tree.get(grandchild).unwrap();
    let ss = tree.get(sibling).unwrap();
    let ps = tree.get(plain).unwrap();

    assert!(Arc::ptr_eq(
        &rs.inherited.custom_props,
        &ss.inherited.custom_props
    ));
    assert!(Arc::ptr_eq(
        &rs.inherited.custom_props,
        &ps.inherited.custom_props
    ));
    assert!(!Arc::ptr_eq(
        &rs.inherited.custom_props,
        &cs.inherited.custom_props
    ));
    assert!(Arc::ptr_eq(
        &cs.inherited.custom_props,
        &gs.inherited.custom_props
    ));

    assert_eq!(rs.custom_property("--p0").as_deref(), Some("0px"));
    assert_eq!(cs.custom_property("--p0").as_deref(), Some("99px"));
    assert_eq!(cs.custom_property("--own").as_deref(), Some("3px"));
    assert_eq!(ss.custom_property("--p0").as_deref(), Some("0px"));
    assert_eq!(gs.custom_property("--p0").as_deref(), Some("99px"));
    // initial/inherit/unset semantics on custom properties.
    assert_eq!(cs.custom_property("--p2").as_deref(), Some("2px"));
    assert_eq!(cs.custom_property("--p3").as_deref(), Some("3px"));
    assert_eq!(cs.custom_property("--p4"), None);
    assert_eq!(rs.custom_property("--p4").as_deref(), Some("4px"));
    // Sharing preserves equality without deep map comparison.
    assert_eq!(*ps.inherited, *ss.inherited);
}

#[test]
fn many_elements_share_custom_property_map() {
    let (mut dom, _, body) = make_dom();
    let mut css = String::from("body {");
    for i in 0..300 {
        css.push_str(&format!("--v{i}: {i}px;"));
    }
    css.push('}');
    let mut nodes = Vec::new();
    for _ in 0..1200 {
        nodes.push(add(&mut dom, body, "div", &[]));
    }
    let tree = compute(&dom, &css);
    let body_style = tree.get(body).unwrap();
    let root_map = body_style.inherited.custom_props.clone();
    for n in &nodes {
        let st = tree.get(*n).unwrap();
        assert!(Arc::ptr_eq(&st.inherited.custom_props, &root_map));
        assert!(Arc::ptr_eq(&st.inherited, &body_style.inherited));
    }
    let bytes = tree.estimated_bytes();
    // The map is counted once rather than cloned per element.
    assert!(
        bytes < 1_500_000,
        "unexpected custom-property cloning: {bytes} bytes"
    );
}

#[test]
fn inset_aspect_ratio_text_indent_and_math_properties() {
    let (mut dom, _, body) = make_dom();
    let a = add(&mut dom, body, "div", &[("id", "a")]);
    let b = add(&mut dom, body, "div", &[("id", "b")]);
    let c = add(&mut dom, body, "div", &[("id", "c")]);
    let d = add(&mut dom, body, "div", &[("id", "d")]);
    let child = add(&mut dom, c, "div", &[]);
    let css = "\
        #a { font-size: 16px; inset: 1px 2px 3px; } \
        #b { aspect-ratio: 16 / 9; } \
        #c { --w: 800; aspect-ratio: var(--w, 500) / 352; text-indent: 10%; } \
        #d { aspect-ratio: 2; width: min(100%, 400px); padding: clamp(1px, 2vw, 3px); }";
    let tree = compute(&dom, css);
    let sa = tree.get(a).unwrap();
    assert_eq!(sa.box_model.top, LengthValue::Px(1.0));
    assert_eq!(sa.box_model.right, LengthValue::Px(2.0));
    assert_eq!(sa.box_model.bottom, LengthValue::Px(3.0));
    assert_eq!(sa.box_model.left, LengthValue::Px(2.0));

    let sb = tree.get(b).unwrap();
    assert!((sb.box_model.aspect_ratio.unwrap() - 16.0 / 9.0).abs() < 1e-5);
    let sc = tree.get(c).unwrap();
    assert!((sc.box_model.aspect_ratio.unwrap() - 800.0 / 352.0).abs() < 1e-5);
    assert_eq!(sc.text_indent(), &LengthValue::Percent(10.0));
    assert_eq!(
        tree.get(child).unwrap().text_indent(),
        &LengthValue::Percent(10.0)
    );
    let sd = tree.get(d).unwrap();
    assert_eq!(sd.box_model.aspect_ratio, Some(2.0));
    assert_eq!(sd.width().resolve_px(300.0), Some(300.0));
    assert_eq!(sd.width().resolve_px(500.0), Some(400.0));
    assert_eq!(sd.padding().top.resolve_px(0.0), Some(3.0));

    let tree2 = compute(
        &dom,
        "#a { inset: 1px 2px 3px 4px; } #b { inset: auto 5px; aspect-ratio: auto; }",
    );
    let sa2 = tree2.get(a).unwrap();
    assert_eq!(sa2.box_model.top, LengthValue::Px(1.0));
    assert_eq!(sa2.box_model.right, LengthValue::Px(2.0));
    assert_eq!(sa2.box_model.bottom, LengthValue::Px(3.0));
    assert_eq!(sa2.box_model.left, LengthValue::Px(4.0));
    let sb2 = tree2.get(b).unwrap();
    assert_eq!(sb2.box_model.top, LengthValue::Auto);
    assert_eq!(sb2.box_model.right, LengthValue::Px(5.0));
    assert_eq!(sb2.box_model.bottom, LengthValue::Auto);
    assert_eq!(sb2.box_model.left, LengthValue::Px(5.0));
    assert_eq!(sb2.box_model.aspect_ratio, None);
    assert!(is_supported_property("inset"));
    assert!(is_supported_property("text-indent"));
}

#[test]
fn rule_bucketing_attribute_root_is_and_media_cascade() {
    let (mut dom, html, body) = make_dom();
    let a = add(
        &mut dom,
        body,
        "div",
        &[("id", "a"), ("class", "foo"), ("data-x", "1")],
    );
    let child = add(&mut dom, a, "span", &[("id", "child")]);
    let b = add(&mut dom, body, "div", &[("id", "b"), ("data-y", "")]);
    let css = "\
        :root { color: red; } \
        [data-x] { display: flex; } \
        [data-x=\"1\"] { width: 50px; } \
        :is(.foo, .bar) { height: 20px; } \
        :where([data-x]) { padding-top: 3px; } \
        .foo[data-x] { color: green; } \
        :is(.foo, .bar) span { color: blue; } \
        .foo, .foo { border-top-style: solid; border-top-width: 2px; } \
        @media print { [data-x] { color: pink; } }";
    let tree = compute(&dom, css);
    assert_eq!(tree.get(html).unwrap().color(), Color::rgb(255, 0, 0));
    let sa = tree.get(a).unwrap();
    assert_eq!(sa.display(), Display::Flex);
    assert_eq!(px(sa.width()), Some(50.0));
    assert_eq!(px(sa.height()), Some(20.0));
    assert_eq!(px(&sa.padding().top), Some(3.0));
    assert_eq!(sa.color(), Color::rgb(0, 128, 0));
    approx(sa.box_model.border_width.top, 2.0);
    assert_eq!(tree.get(child).unwrap().color(), Color::rgb(0, 0, 255));
    assert_ne!(tree.get(b).unwrap().color(), Color::rgb(255, 192, 203));
}

#[test]
fn media_range_queries_cascade() {
    let (mut dom, _, body) = make_dom();
    let b = add(&mut dom, body, "div", &[("id", "b")]);
    let css = "\
        #b { color: red; } \
        @media (width>=768px) { #b { color: green; } } \
        @media (width <= 500px) { #b { color: blue; } } \
        @media (height<=500px) { #b { color: purple; } }";
    let media = MediaContext {
        viewport_width: 800.0,
        viewport_height: 600.0,
        prefers_dark: false,
        prefers_reduced_motion: false,
    };
    let tree = compute_ctx(&dom, css, &media);
    assert_eq!(tree.get(b).unwrap().color(), Color::rgb(0, 128, 0));

    let narrow = MediaContext {
        viewport_width: 400.0,
        viewport_height: 400.0,
        ..media
    };
    let tree = compute_ctx(&dom, css, &narrow);
    // The later matching rule wins.
    assert_eq!(tree.get(b).unwrap().color(), Color::rgb(128, 0, 128));
}

#[test]
fn property_rule_initial_values_inherits_false_and_sharing() {
    let (mut dom, html, body) = make_dom();
    let parent = add(&mut dom, body, "div", &[("id", "parent")]);
    let child = add(&mut dom, parent, "div", &[("id", "child")]);
    let grand = add(&mut dom, child, "div", &[("id", "grand")]);
    let inherited = add(&mut dom, body, "div", &[("id", "inherited")]);
    let inherited_child = add(&mut dom, inherited, "div", &[("id", "inherited-child")]);
    let css = r#"
        @property --brand {
            syntax: "<color>";
            inherits: false;
            initial-value: rgb(1, 2, 3);
        }
        @property --theme {
            syntax: "<color>";
            inherits: true;
            initial-value: rgb(4, 5, 6);
        }
        @property --size {
            syntax: "<length>";
            inherits: false;
            initial-value: 12px;
        }
        #parent { --brand: rgb(255, 0, 0); --theme: rgb(0, 255, 0); }
        #child { color: var(--brand); }
        #grand { --brand: inherit; --size: initial; }
        #inherited { --theme: rgb(0, 0, 255); }
    "#;
    let tree = compute(&dom, css);
    let parent_style = tree.get(parent).unwrap();
    assert_eq!(
        parent_style.custom_property("--brand").as_deref(),
        Some("rgb(255, 0, 0)")
    );
    assert_eq!(
        parent_style.custom_property("--theme").as_deref(),
        Some("rgb(0, 255, 0)")
    );
    let child_style = tree.get(child).unwrap();
    // inherits:false resets to the registered initial value on the child.
    assert_eq!(child_style.color(), Color::rgb(1, 2, 3));
    assert_eq!(
        child_style.custom_property("--brand").as_deref(),
        Some("rgb(1, 2, 3)")
    );
    assert_eq!(
        child_style.custom_property("--theme").as_deref(),
        Some("rgb(0, 255, 0)")
    );
    assert_eq!(
        child_style.custom_property("--size").as_deref(),
        Some("12px")
    );
    let grand_style = tree.get(grand).unwrap();
    assert_eq!(
        grand_style.custom_property("--brand").as_deref(),
        Some("rgb(1, 2, 3)")
    );
    assert_eq!(
        grand_style.custom_property("--size").as_deref(),
        Some("12px")
    );
    let inherited_style = tree.get(inherited).unwrap();
    let inherited_child_style = tree.get(inherited_child).unwrap();
    assert_eq!(
        inherited_style.custom_property("--theme").as_deref(),
        Some("rgb(0, 0, 255)")
    );
    assert_eq!(
        inherited_child_style.custom_property("--theme").as_deref(),
        Some("rgb(0, 0, 255)")
    );
    assert!(Arc::ptr_eq(
        &inherited_style.inherited.custom_props,
        &inherited_child_style.inherited.custom_props
    ));
    // Non-inherited reset map is shared by descendants whose value stays initial.
    assert!(Arc::ptr_eq(
        &child_style.inherited.custom_props,
        &grand_style.inherited.custom_props
    ));
    assert!(!Arc::ptr_eq(
        &parent_style.inherited.custom_props,
        &child_style.inherited.custom_props
    ));
    // Root/body receive registered initial values.
    let body_style = tree.get(body).unwrap();
    assert_eq!(
        body_style.custom_property("--brand").as_deref(),
        Some("rgb(1, 2, 3)")
    );
    assert_eq!(
        body_style.custom_property("--theme").as_deref(),
        Some("rgb(4, 5, 6)")
    );
    let html_style = tree.get(html).unwrap();
    assert_eq!(
        html_style.custom_property("--theme").as_deref(),
        Some("rgb(4, 5, 6)")
    );
}

#[test]
fn property_rule_unset_initial_validation_and_media() {
    let (mut dom, _, body) = make_dom();
    let el = add(&mut dom, body, "div", &[("id", "el")]);
    let kid = add(&mut dom, el, "div", &[("id", "kid")]);
    let css = r#"
        @property --flag {
            syntax: "*";
            inherits: false;
            initial-value: 10px;
        }
        @property --flag-inherit {
            syntax: "*";
            inherits: true;
            initial-value: 20px;
        }
        #el {
            --flag: 30px;
            --flag-inherit: 40px;
            --flag-unset: unset;
        }
        #el > div { --flag: unset; --flag-inherit: unset; }
        @media (min-width: 1000px) {
            @property --wide {
                syntax: "<number>";
                inherits: false;
                initial-value: 7;
            }
        }
    "#;
    let narrow = MediaContext::default();
    let tree = compute_ctx(&dom, css, &narrow);
    let style = tree.get(el).unwrap();
    assert_eq!(style.custom_property("--flag").as_deref(), Some("30px"));
    assert_eq!(
        style.custom_property("--flag-inherit").as_deref(),
        Some("40px")
    );
    assert_eq!(style.custom_property("--wide"), None);
    let kid_style = tree.get(kid).unwrap();
    assert_eq!(kid_style.custom_property("--flag").as_deref(), Some("10px"));
    assert_eq!(
        kid_style.custom_property("--flag-inherit").as_deref(),
        Some("40px")
    );

    let wide = MediaContext {
        viewport_width: 1200.0,
        ..narrow
    };
    let tree = compute_ctx(&dom, css, &wide);
    assert_eq!(
        tree.get(el).unwrap().custom_property("--wide").as_deref(),
        Some("7")
    );

    // Invalid registrations are ignored: var(), currentColor, bad syntax,
    // and a mismatched initial value type.
    let invalid = parse_stylesheet(
        r#"
        @property --bad-var { syntax: "<color>"; inherits: false; initial-value: var(--x); }
        @property --bad-current { syntax: "<color>"; inherits: false; initial-value: currentColor; }
        @property --bad-type { syntax: "<length>"; inherits: false; initial-value: red; }
        @property --bad-syntax { syntax: "<transform-list>"; inherits: false; initial-value: none; }
        @property --no-inherits { syntax: "*"; initial-value: red; }
        "#,
        Origin::Author,
    );
    assert!(invalid.properties.is_empty());
}

#[test]
fn container_queries_and_units_resolve_against_sizes() {
    let (mut dom, _, body) = make_dom();
    let wrap = add(&mut dom, body, "div", &[("id", "wrap")]);
    let inner = add(&mut dom, wrap, "div", &[("id", "inner")]);
    let child = add(&mut dom, inner, "div", &[("id", "child")]);
    let css = r#"
        #wrap { container: card / inline-size; }
        #inner { container: small / inline-size; }
        @container card (min-width: 500px) { #child { color: rgb(1, 2, 3); width: 50cqw; } }
        @container small (max-width: 400px) { #child { height: 25cqh; } }
        @container card (height > 100px) { #child { background-color: rgb(9, 9, 9); } }
        @container (width >= 100px) { #child { padding-left: 10px; } }
    "#;
    let sheet = parse_stylesheet(css, Origin::Author);
    let media = MediaContext::default();
    let mut sizes = ContainerSizeMap::default();
    sizes.insert(
        wrap,
        ContainerSize {
            width: 600.0,
            height: None,
        },
    );
    sizes.insert(
        inner,
        ContainerSize {
            width: 300.0,
            height: None,
        },
    );
    let tree = compute_styles_with_container_sizes(
        &dom,
        std::slice::from_ref(&sheet),
        &media,
        Some(&sizes),
    );
    let style = tree.get(child).unwrap();
    assert_eq!(style.color(), Color::rgb(1, 2, 3));
    assert_eq!(style.width(), &LengthValue::Px(150.0));
    assert_eq!(style.padding().left, LengthValue::Px(10.0));
    // Inline-size containers have no queryable height.
    assert_eq!(style.background_color(), Color::TRANSPARENT);
    assert_eq!(style.height(), &LengthValue::Px(150.0)); // 25% of viewport fallback height 600

    let mut small = sizes.clone();
    small.insert(
        wrap,
        ContainerSize {
            width: 300.0,
            height: None,
        },
    );
    let tree = compute_styles_with_container_sizes(&dom, &[sheet], &media, Some(&small));
    let style = tree.get(child).unwrap();
    assert_eq!(style.color(), Color::BLACK);
    assert_eq!(style.width(), &LengthValue::Auto);

    let size_css = r#"
        #wrap { container-type: size; container-name: box; }
        @container box (height > 100px) { #child { background-color: rgb(7, 8, 9); } }
        @container box (aspect-ratio <= 4/1) { #child { color: rgb(4, 5, 6); } }
    "#;
    let size_sheet = parse_stylesheet(size_css, Origin::Author);
    let mut size_map = ContainerSizeMap::default();
    size_map.insert(
        wrap,
        ContainerSize {
            width: 600.0,
            height: Some(200.0),
        },
    );
    let tree = compute_styles_with_container_sizes(
        &dom,
        std::slice::from_ref(&size_sheet),
        &media,
        Some(&size_map),
    );
    let style = tree.get(child).unwrap();
    assert_eq!(style.background_color(), Color::rgb(7, 8, 9));
    assert_eq!(style.color(), Color::rgb(4, 5, 6));
    let wrap_style = tree.get(wrap).unwrap();
    assert_eq!(wrap_style.container_type(), ContainerType::Size);
    assert_eq!(wrap_style.container_name(), &["box".to_string()]);

    size_map.insert(
        wrap,
        ContainerSize {
            width: 600.0,
            height: Some(50.0),
        },
    );
    let tree = compute_styles_with_container_sizes(&dom, &[size_sheet], &media, Some(&size_map));
    let style = tree.get(child).unwrap();
    assert_eq!(style.background_color(), Color::TRANSPARENT);
    assert_eq!(style.color(), Color::BLACK);
}

#[test]
fn style_index_metadata_and_indexed_compute_parity() {
    let (mut dom, _, body) = make_dom();
    let el = add(&mut dom, body, "div", &[("id", "el"), ("class", "card")]);
    let child = add(&mut dom, el, "div", &[("id", "child")]);
    let css = r#"
        @property --x { syntax: "*"; inherits: false; initial-value: 1; }
        .card:hover { color: rgb(1, 2, 3); }
        .card:has(> #child) { width: 20px; }
        .card { container-type: inline-size; }
        @container (width >= 10px) { #child { height: 10px; } }
    "#;
    let sheet = parse_stylesheet(css, Origin::Author);
    let index = StyleIndex::new(std::slice::from_ref(&sheet));
    assert!(index.uses_hover());
    assert!(index.uses_has());
    assert!(index.uses_container());
    let media = MediaContext::default();
    let full = compute_styles(&dom, std::slice::from_ref(&sheet), &media);
    let indexed = compute_styles_with_index(&dom, std::slice::from_ref(&sheet), &media, &index);
    for node in [el, child] {
        let a = full.get(node).unwrap();
        let b = indexed.get(node).unwrap();
        assert_eq!(a.color(), b.color());
        assert_eq!(a.width(), b.width());
        assert_eq!(a.height(), b.height());
        assert_eq!(a.custom_property("--x"), b.custom_property("--x"));
    }
    let plain = StyleIndex::new(std::slice::from_ref(&parse_stylesheet(
        "#el { color: red; }",
        Origin::Author,
    )));
    assert!(!plain.uses_hover());
    assert!(!plain.uses_has());
    assert!(!plain.uses_container());
}

#[test]
fn container_shorthand_and_media_wrapped_container_rule() {
    let (mut dom, _, body) = make_dom();
    let wrap = add(&mut dom, body, "div", &[("id", "wrap")]);
    let child = add(&mut dom, wrap, "div", &[("id", "child")]);
    let css = r#"
        #wrap { container: card / size; }
        @media (min-width: 1000px) {
            @container card (width >= 500px) { #child { color: rgb(1, 2, 3); } }
        }
    "#;
    let sheet = parse_stylesheet(css, Origin::Author);
    assert!(sheet.rules[1].media.is_some());
    assert_eq!(sheet.rules[1].container_queries.len(), 1);
    let media = MediaContext::default();
    let mut sizes = ContainerSizeMap::default();
    sizes.insert(
        wrap,
        ContainerSize {
            width: 600.0,
            height: Some(300.0),
        },
    );
    let tree = compute_styles_with_container_sizes(
        &dom,
        std::slice::from_ref(&sheet),
        &media,
        Some(&sizes),
    );
    assert_eq!(tree.get(child).unwrap().color(), Color::BLACK);
    let wide = MediaContext {
        viewport_width: 1200.0,
        ..media
    };
    let tree = compute_styles_with_container_sizes(&dom, &[sheet], &wide, Some(&sizes));
    assert_eq!(tree.get(child).unwrap().color(), Color::rgb(1, 2, 3));
}

#[test]
fn persistent_custom_props_bound_memory_and_preserve_semantics() {
    let (mut dom, _, body) = make_dom();
    let mut css = String::from("body {");
    for i in 0..800 {
        css.push_str(&format!("--p{i}: {i}px;"));
    }
    css.push('}');
    let plain = add(&mut dom, body, "div", &[("id", "plain")]);
    let mut overridden = Vec::new();
    for i in 0..250 {
        let style = format!("--own-{i}: {i}px; --p0: {i}px");
        overridden.push(add(&mut dom, body, "div", &[("style", style.as_str())]));
    }
    let tombstone = add(
        &mut dom,
        body,
        "div",
        &[("style", "--p1: initial; --own-t: 5px")],
    );
    let tombstone_child = add(&mut dom, tombstone, "div", &[]);
    let restore = add(&mut dom, tombstone_child, "div", &[("style", "--p1: 77px")]);
    let tree = compute(&dom, &css);
    let body_style = tree.get(body).unwrap();
    let root_map = body_style.inherited.custom_props.clone();

    let plain_style = tree.get(plain).unwrap();
    assert!(Arc::ptr_eq(&plain_style.inherited.custom_props, &root_map));

    for (i, node) in overridden.iter().enumerate() {
        let style = tree.get(*node).unwrap();
        assert!(!Arc::ptr_eq(&style.inherited.custom_props, &root_map));
        let parent = style
            .inherited
            .custom_props
            .parent()
            .expect("override node must chain to parent");
        assert!(Arc::ptr_eq(parent, &root_map));
        assert_eq!(
            style.custom_property("--p0").as_deref(),
            Some(format!("{i}px").as_str())
        );
        assert_eq!(
            style.custom_property(&format!("--own-{i}")).as_deref(),
            Some(format!("{i}px").as_str())
        );
        assert_eq!(style.custom_property("--p1").as_deref(), Some("1px"));
        assert_eq!(style.custom_property("--p799").as_deref(), Some("799px"));
    }

    let tomb_style = tree.get(tombstone).unwrap();
    assert_eq!(tomb_style.custom_property("--p1"), None);
    assert_eq!(tomb_style.custom_property("--p0").as_deref(), Some("0px"));
    let tomb_child_style = tree.get(tombstone_child).unwrap();
    assert!(Arc::ptr_eq(
        &tomb_style.inherited.custom_props,
        &tomb_child_style.inherited.custom_props
    ));
    assert_eq!(tomb_child_style.custom_property("--p1"), None);
    assert_eq!(
        tomb_child_style.custom_property("--own-t").as_deref(),
        Some("5px")
    );
    let restore_style = tree.get(restore).unwrap();
    assert_eq!(
        restore_style.custom_property("--p1").as_deref(),
        Some("77px")
    );
    assert_eq!(
        restore_style.custom_property("--p2").as_deref(),
        Some("2px")
    );

    let bytes = tree.estimated_bytes();
    assert!(
        bytes < 4_000_000,
        "persistent custom properties cloned the inherited map: {bytes} bytes"
    );
}

#[test]
fn persistent_custom_props_structural_equality_across_chains() {
    let (mut dom, _, body) = make_dom();
    let a = add(&mut dom, body, "div", &[("id", "a")]);
    let b = add(&mut dom, body, "div", &[("id", "b")]);
    let tree = compute(
        &dom,
        "#a { --x: 1px; --y: 2px; } #b { --y: 2px; --x: 1px; }",
    );
    let sa = tree.get(a).unwrap();
    let sb = tree.get(b).unwrap();
    assert_eq!(*sa.inherited, *sb.inherited);
    assert_eq!(sa.custom_property("--x"), sb.custom_property("--x"));
    assert_eq!(sa.custom_property("--y"), sb.custom_property("--y"));
}

#[test]
fn calc_nested_math_minified_padding_and_invalid_fallback() {
    let (mut dom, _, body) = make_dom();
    let full = add(&mut dom, body, "div", &[("class", "bs-full")]);
    let main = add(&mut dom, full, "main", &[("class", "bs-wide-main")]);
    let field = add(&mut dom, main, "div", &[("class", "ink-field")]);
    let fallback = add(&mut dom, body, "div", &[("id", "fallback")]);
    let inline_bad = add(
        &mut dom,
        body,
        "div",
        &[
            ("id", "inline-bad"),
            ("style", "padding: 1px 2px 3px 4px 5px; width: 1px 2px"),
        ],
    );
    let css = r#"
        .bs-full {
            --bs-gutter: clamp(16px, 4vw, 48px);
            --bs-page: calc(1200px + 2*var(--bs-gutter));
            --bs-offset: max(0px, (100vw - var(--bs-page))/2);
        }
        .bs-wide-main {
            box-sizing: border-box; width: 100%; max-width: var(--bs-page);
            padding: 22px max(var(--bs-gutter), env(safe-area-inset-right, 0px))0 max(var(--bs-gutter), env(safe-area-inset-left, 0px));
            margin: 0 auto;
        }
        .ink-field {
            position: absolute;
            left: calc(-1*(var(--bs-offset) + var(--bs-gutter)));
            width: 100vw;
        }
        #fallback { padding: 10px 11px 12px 13px; }
        #fallback {
            padding: 1px 2px 3px 4px 5px;
            margin: 4px 5px 6px 7px;
            background: rgb(1, 2, 3);
            background: nonsense;
            flex: 1;
            flex: 1px 2px;
            text-decoration: underline;
            text-decoration: bogus;
            cursor: pointer;
            cursor: bogus;
            grid-auto-flow: column;
            grid-auto-flow: bogus;
        }
        #inline-bad { padding: 10px 11px 12px 13px; width: 50px; }
    "#;

    let media = MediaContext {
        viewport_width: 1280.0,
        viewport_height: 800.0,
        prefers_dark: false,
        prefers_reduced_motion: false,
    };
    let tree = compute_ctx(&dom, css, &media);
    let main_style = tree.get(main).unwrap();
    assert_eq!(px(&main_style.padding().top), Some(22.0));
    assert_eq!(px(&main_style.padding().right), Some(48.0));
    assert_eq!(px(&main_style.padding().bottom), Some(0.0));
    assert_eq!(px(&main_style.padding().left), Some(48.0));
    let field_style = tree.get(field).unwrap();
    assert_eq!(field_style.box_model.left, LengthValue::Px(-48.0));
    assert_eq!(
        field_style.custom_property("--bs-offset").as_deref(),
        Some("max(0px, (100vw - calc(1200px + 2*clamp(16px, 4vw, 48px)))/2)")
    );

    let wide = MediaContext {
        viewport_width: 1920.0,
        viewport_height: 1080.0,
        ..media
    };
    let tree_wide = compute_ctx(&dom, css, &wide);
    let main_wide = tree_wide.get(main).unwrap();
    assert_eq!(px(&main_wide.padding().top), Some(22.0));
    assert_eq!(px(&main_wide.padding().right), Some(48.0));
    assert_eq!(px(&main_wide.padding().bottom), Some(0.0));
    assert_eq!(px(&main_wide.padding().left), Some(48.0));
    let field_wide = tree_wide.get(field).unwrap();
    // At 1920px: offset=(1920-(1200+96))/2=312, left=-(312+48)=-360.
    assert_eq!(field_wide.box_model.left, LengthValue::Px(-360.0));

    let fb = tree.get(fallback).unwrap();
    assert_eq!(px(&fb.padding().top), Some(10.0));
    assert_eq!(px(&fb.padding().right), Some(11.0));
    assert_eq!(px(&fb.padding().bottom), Some(12.0));
    assert_eq!(px(&fb.padding().left), Some(13.0));
    assert_eq!(px(&fb.margin().top), Some(4.0));
    assert_eq!(fb.background_color(), Color::rgb(1, 2, 3));
    assert_eq!(fb.flex.grow, 1.0);
    assert_eq!(fb.flex.basis, LengthValue::Percent(0.0));
    assert!(fb.text_decoration().underline);
    assert_eq!(fb.cursor(), Cursor::Pointer);
    assert_eq!(fb.grid.auto_flow, GridAutoFlow::Column);

    let inline_bad_style = tree.get(inline_bad).unwrap();
    assert_eq!(px(&inline_bad_style.padding().top), Some(10.0));
    assert_eq!(px(inline_bad_style.width()), Some(50.0));
}

#[test]
fn numeric_grid_area_and_axis_shorthands_parse() {
    let (mut dom, _, body) = make_dom();
    let a = add(&mut dom, body, "div", &[("id", "a")]);
    let b = add(&mut dom, body, "div", &[("id", "b")]);
    let c = add(&mut dom, body, "div", &[("id", "c")]);
    let d = add(&mut dom, body, "div", &[("id", "d")]);
    let e = add(&mut dom, body, "div", &[("id", "e")]);
    let css = r#"
        #a { grid-area: 1/1; }
        #b { grid-area: 1/1/2/-1; }
        #c { grid-area: 2/1; }
        #d { grid-row: 1/2; grid-column: 2/3; }
        #e { grid-row: 2 / span 2; grid-column: 1 / -1; }
    "#;
    let tree = compute(&dom, css);
    let sa = tree.get(a).unwrap();
    assert_eq!(sa.grid.area, None);
    assert_eq!(sa.grid.row_start, Some(GridLine::Line(1)));
    assert_eq!(sa.grid.column_start, Some(GridLine::Line(1)));
    assert_eq!(sa.grid.row_end, Some(GridLine::Auto));
    assert_eq!(sa.grid.column_end, Some(GridLine::Auto));

    let sb = tree.get(b).unwrap();
    assert_eq!(sb.grid.row_start, Some(GridLine::Line(1)));
    assert_eq!(sb.grid.column_start, Some(GridLine::Line(1)));
    assert_eq!(sb.grid.row_end, Some(GridLine::Line(2)));
    assert_eq!(sb.grid.column_end, Some(GridLine::Line(-1)));

    let sc = tree.get(c).unwrap();
    assert_eq!(sc.grid.row_start, Some(GridLine::Line(2)));
    assert_eq!(sc.grid.column_start, Some(GridLine::Line(1)));

    let sd = tree.get(d).unwrap();
    assert_eq!(sd.grid.row_start, Some(GridLine::Line(1)));
    assert_eq!(sd.grid.row_end, Some(GridLine::Line(2)));
    assert_eq!(sd.grid.column_start, Some(GridLine::Line(2)));
    assert_eq!(sd.grid.column_end, Some(GridLine::Line(3)));

    let se = tree.get(e).unwrap();
    assert_eq!(se.grid.row_start, Some(GridLine::Line(2)));
    assert_eq!(se.grid.row_end, Some(GridLine::Span(2)));
    assert_eq!(se.grid.column_start, Some(GridLine::Line(1)));
    assert_eq!(se.grid.column_end, Some(GridLine::Line(-1)));
}

#[test]
fn defined_pseudo_class_drives_computed_display() {
    let (mut dom, _html, body) = make_dom();
    let custom = add(&mut dom, body, "x-hide", &[]);
    let css = "x-hide:not(:defined) { display: none; } x-hide:defined { display: block; }";
    let styles = compute(&dom, css);
    assert_eq!(styles.style_for(custom).display(), Display::None);
    assert!(dom.mark_defined(custom));
    let styles = compute(&dom, css);
    assert_eq!(styles.style_for(custom).display(), Display::Block);
    assert!(supports_declaration("display", "flex"));
    assert!(!supports_declaration("not-a-property", "x"));
    assert!(supports_declaration("--custom", "1"));
}

#[test]
fn mask_shorthand_and_webkit_aliases_parse() {
    let (mut dom, _html, body) = make_dom();
    let icon = add(&mut dom, body, "div", &[("class", "icon")]);
    let css = ".icon { color: rgb(6, 95, 212); background-color: currentcolor; \
               -webkit-mask: url(menu.svg) no-repeat center / cover; \
               mask: url(menu.svg) no-repeat center / cover; }";
    let tree = compute(&dom, css);
    let style = tree.get(icon).unwrap();
    assert_eq!(style.background_color(), Color::rgb(6, 95, 212));
    assert_eq!(style.box_model.mask_layers.len(), 1);
    match &style.box_model.mask_layers[0] {
        BackgroundImage::Url { url, .. } => assert_eq!(url, "menu.svg"),
        other => panic!("expected mask URL layer, got {other:?}"),
    }
    assert_eq!(style.box_model.mask_repeat, BackgroundRepeat::NoRepeat);
    assert_eq!(style.box_model.mask_size, BackgroundSize::Cover);
    assert_eq!(
        style.box_model.mask_position,
        BackgroundPosition {
            x: LengthValue::Percent(50.0),
            y: LengthValue::Percent(50.0),
        }
    );

    // Longhands and vendor-prefixed longhands override the shorthand.
    let css = ".icon { -webkit-mask-image: url(a.svg); mask-image: url(b.svg); \
               -webkit-mask-repeat: repeat-x; mask-repeat: repeat-y; \
               mask-size: 10px 20px; mask-position: 1px 2px; }";
    let tree = compute(&dom, css);
    let style = tree.get(icon).unwrap();
    match &style.box_model.mask_layers[0] {
        BackgroundImage::Url { url, .. } => assert_eq!(url, "b.svg"),
        other => panic!("expected mask URL layer, got {other:?}"),
    }
    assert_eq!(style.box_model.mask_repeat, BackgroundRepeat::RepeatY);
    assert_eq!(
        style.box_model.mask_size,
        BackgroundSize::Explicit(LengthValue::Px(10.0), LengthValue::Px(20.0))
    );
    assert_eq!(
        style.box_model.mask_position,
        BackgroundPosition {
            x: LengthValue::Px(1.0),
            y: LengthValue::Px(2.0),
        }
    );

    assert!(supports_declaration("mask-image", "url(a.svg)"));
    assert!(supports_declaration(
        "-webkit-mask",
        "url(a.svg) no-repeat center / cover"
    ));
}
