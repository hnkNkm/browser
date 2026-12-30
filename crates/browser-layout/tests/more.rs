#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use browser_common::{ImageId, NodeId, Point, Rect, Size};
use browser_css::{
    Origin, StyleTree, build_document_stylesheets, build_document_stylesheets_with_bases,
    compute_styles,
};
use browser_dom::DomTree;
use browser_gfx::{DisplayItem, GradientKind, TextEngine};
use browser_html::parse_document;
use browser_layout::{FindHighlight, ImageResolver, LayoutContext, LayoutTree, NoImages};

struct Fx {
    dom: DomTree,
    styles: StyleTree,
    layout: LayoutTree,
}

fn make(html: &str, css: &str, w: f32, h: f32, zoom: f32) -> Fx {
    let dom = parse_document(html);
    let media = browser_css::MediaContext {
        viewport_width: w / zoom,
        viewport_height: h / zoom,
        prefers_dark: false,
        prefers_reduced_motion: false,
    };
    let sheets = build_document_stylesheets(&dom, &[(css.to_string(), Origin::Author)], "", &media);
    let styles = compute_styles(&dom, &sheets, &media);
    let mut text = TextEngine::new();
    let ctx = LayoutContext {
        viewport: Size::new(w, h),
        zoom,
        media,
    };
    let layout = LayoutTree::layout(&dom, &styles, &ctx, &mut text, &NoImages);
    Fx {
        dom,
        styles,
        layout,
    }
}

fn doc(body: &str, css: &str, w: f32, h: f32) -> Fx {
    let html = format!("<!DOCTYPE html><html><body id=\"page\">{body}</body></html>");
    let full = format!("html, body {{ margin: 0; padding: 0; }} {css}");
    make(&html, &full, w, h, 1.0)
}

fn r(f: &Fx, id: &str) -> Rect {
    let n = f.dom.get_element_by_id(id).unwrap();
    f.layout.node_rect(n).unwrap()
}

fn ap(a: f32, b: f32) {
    assert!((a - b).abs() < 0.75, "expected {b}, got {a}");
}

fn draw_texts(f: &Fx) -> Vec<String> {
    f.layout
        .build_display_list(&f.dom, &f.styles, None)
        .items()
        .iter()
        .filter_map(|it| match it {
            DisplayItem::DrawText { text, .. } => Some(text.to_string()),
            _ => None,
        })
        .collect()
}

#[test]
fn min_max_height_and_percentage_height() {
    let f = doc(
        r#"<div id="box"><div id="c"></div></div><div id="a"></div><div id="b"></div>"#,
        r#"
        #box { height: 100px; }
        #c { height: 50%; }
        #a { height: 10px; min-height: 40px; }
        #b { height: 80px; max-height: 30px; }
        "#,
        300.0,
        300.0,
    );
    let c = r(&f, "c");
    ap(c.height, 50.0);
    ap(c.y, 0.0);
    let a = r(&f, "a");
    ap(a.height, 40.0);
    let b = r(&f, "b");
    ap(b.height, 30.0);
}

#[test]
fn negative_margin_collapse_overlap() {
    let f = doc(
        r#"<div id="a"></div><div id="b"></div><div id="c"></div>"#,
        r#"
        #a { height: 20px; margin-bottom: 10px; }
        #b { height: 20px; margin-top: -15px; margin-bottom: -5px; }
        #c { height: 20px; margin-top: 10px; }
        "#,
        200.0,
        200.0,
    );
    let a = r(&f, "a");
    let b = r(&f, "b");
    let c = r(&f, "c");
    ap(a.y, 0.0);
    // collapse(10, -15) = -5
    ap(b.y, 15.0);
    // collapse(-5, 10) = 5
    ap(c.y, b.bottom() + 5.0);
}

#[test]
fn inline_block_vertical_align_top_middle_bottom() {
    let f = doc(
        r#"<div id="l"><span id="tall"></span><span id="t"></span><span id="m"></span><span id="b"></span></div>"#,
        r#"
        #l { width: 300px; line-height: 20px; font-size: 16px; }
        span { display: inline-block; width: 10px; }
        #tall { height: 60px; }
        #t { height: 20px; vertical-align: top; }
        #m { height: 20px; vertical-align: middle; }
        #b { height: 20px; vertical-align: bottom; }
        "#,
        300.0,
        200.0,
    );
    let tall = r(&f, "tall");
    let t = r(&f, "t");
    let m = r(&f, "m");
    let b = r(&f, "b");
    ap(tall.height, 60.0);
    // tall baseline is its bottom (60). Line height 60, top=0.
    ap(t.y, tall.y);
    ap(m.y, tall.y + 20.0);
    ap(b.y, tall.y + 40.0);
    let l = r(&f, "l");
    assert!((l.height - 60.0).abs() < 2.0, "line height {}", l.height);
}

#[test]
fn inline_block_baseline_aligns_text() {
    let f = doc(
        r#"<div id="l">x<span id="ib">inner</span>y</div>"#,
        r#"
        #l { width: 300px; font-size: 16px; line-height: 20px; }
        #ib { display: inline-block; font-size: 16px; line-height: 20px; }
        "#,
        300.0,
        200.0,
    );
    let ib = r(&f, "ib");
    let frags = f.layout.text_fragments();
    let inner = frags.iter().find(|fr| fr.text.contains("inner")).unwrap();
    let outer = frags.iter().find(|fr| fr.text.contains('x')).unwrap();
    // Baselines align for baseline-aligned inline-block.
    ap(inner.baseline, outer.baseline);
    assert!(inner.rect.x >= ib.x - 0.5);
}

#[test]
fn white_space_pre_wrap_nowrap_and_tabs() {
    let f = doc(
        r#"<div id="nw" style="white-space:nowrap;width:30px">hello world</div><pre id="tab">a	b</pre><div id="pw" style="white-space:pre-wrap;width:50px">aa   bb   cc</div>"#,
        "",
        400.0,
        400.0,
    );
    let nw = r(&f, "nw");
    assert!(nw.height < 22.0, "nowrap height {}", nw.height);
    let tab = r(&f, "tab");
    assert!(tab.height < 40.0);
    let pw = r(&f, "pw");
    assert!(pw.height > 35.0, "pre-wrap should wrap: {}", pw.height);
    let frags = f.layout.text_fragments();
    assert!(frags.iter().any(|fr| fr.text.contains("   ")));
}

#[test]
fn text_decoration_and_font_mapping() {
    let f = doc(
        r#"<div id="u" style="text-decoration: underline; font-weight: bold; font-style: italic">abc</div>"#,
        "",
        200.0,
        100.0,
    );
    let dl = f.layout.build_display_list(&f.dom, &f.styles, None);
    let style = dl
        .items()
        .iter()
        .find_map(|it| match it {
            DisplayItem::DrawText { style, .. } => Some(style.clone()),
            _ => None,
        })
        .unwrap();
    assert!(
        style
            .decoration
            .contains(browser_gfx::TextDecorations::UNDERLINE)
    );
    assert_eq!(style.font_weight, 700);
    assert!(style.italic);
}

#[test]
fn flex_reverse_and_auto_margin() {
    let f1 = doc(
        r#"<div id="f"><div id="a"></div><div id="b"></div></div>"#,
        r#"
        #f { display: flex; flex-direction: row-reverse; width: 200px; height: 30px; }
        #a { width: 50px; height: 10px; }
        #b { width: 30px; height: 10px; }
        "#,
        300.0,
        100.0,
    );
    let a = r(&f1, "a");
    let b = r(&f1, "b");
    ap(a.x, 150.0);
    ap(b.x, 120.0);
    let f2 = doc(
        r#"<div id="f"><div id="a"></div><div id="b"></div></div>"#,
        r#"
        #f { display: flex; width: 200px; height: 30px; }
        #a { width: 50px; height: 10px; margin-left: auto; }
        #b { width: 30px; height: 10px; }
        "#,
        300.0,
        100.0,
    );
    let a2 = r(&f2, "a");
    let b2 = r(&f2, "b");
    ap(a2.x, 120.0);
    ap(b2.x, 170.0);
    let f3 = doc(
        r#"<div id="f"><div id="a"></div><div id="b"></div></div>"#,
        r#"
        #f { display: flex; flex-direction: column-reverse; width: 100px; height: 100px; }
        #a { height: 40px; }
        #b { height: 30px; }
        "#,
        200.0,
        200.0,
    );
    let a3 = r(&f3, "a");
    let b3 = r(&f3, "b");
    // column-reverse: a at bottom (100-40=60), b above (60-30=30).
    ap(a3.y, 60.0);
    ap(b3.y, 30.0);
}

#[test]
fn flex_column_auto_height_and_stretch_and_intrinsic_basis() {
    let f = doc(
        r#"<div id="f"><div id="a">hello</div><div id="b"></div></div>"#,
        r#"
        #f { display: flex; flex-direction: column; width: 120px; }
        #a { font-size: 16px; }
        #b { flex: 0 0 20px; }
        "#,
        300.0,
        300.0,
    );
    let frect = r(&f, "f");
    let a = r(&f, "a");
    let b = r(&f, "b");
    ap(a.width, 120.0); // stretched cross axis
    ap(b.width, 120.0);
    ap(b.y, a.height);
    let h = a.height + 20.0;
    ap(frect.height, h);
    // Row flex auto basis from text content.
    let f2 = doc(
        r#"<div id="f"><span id="a">hello</span><span id="b"></span></div>"#,
        r#"
        #f { display: flex; width: 300px; height: 30px; }
        #a { font-size: 16px; }
        #b { flex: 1 0 40px; height: 10px; }
        "#,
        400.0,
        100.0,
    );
    let a2 = r(&f2, "a");
    let b2 = r(&f2, "b");
    assert!(
        a2.width > 20.0 && a2.width < 100.0,
        "intrinsic basis {}",
        a2.width
    );
    // b grows to fill the remainder.
    ap(a2.width + b2.width, 300.0);
}

#[test]
fn flex_nested_and_inline_flex() {
    let f = doc(
        r#"<div id="outer"><div id="inner"><div id="leaf"></div></div><div id="side"></div></div><span id="if">x</span>"#,
        r#"
        #outer { display: flex; width: 200px; height: 40px; }
        #inner { flex: 1 0 100px; display: flex; }
        #leaf { flex: 1 1 auto; height: 20px; }
        #side { flex: 0 0 50px; height: 10px; }
        #if { display: inline-flex; width: 30px; height: 12px; }
        "#,
        400.0,
        200.0,
    );
    let inner = r(&f, "inner");
    let leaf = r(&f, "leaf");
    let side = r(&f, "side");
    ap(side.width, 50.0);
    ap(inner.width, 150.0);
    ap(leaf.width, 150.0);
    let inf = r(&f, "if");
    ap(inf.width, 30.0);
    ap(inf.height, 12.0);
}

#[test]
fn positioned_abs_left_right_and_static_and_sticky() {
    let f = doc(
        r#"<div id="spacer"></div><div id="abs"></div>"#,
        r#"
        #spacer { height: 50px; }
        #abs { position: absolute; left: 10px; right: 20px; top: 5px; height: 10px; }
        "#,
        200.0,
        200.0,
    );
    let abs = r(&f, "abs");
    ap(abs.x, 10.0);
    ap(abs.width, 170.0);
    ap(abs.height, 10.0);
    ap(abs.y, 5.0);

    let f2 = doc(
        r#"<div id="rel"><div id="sticky"></div></div><div id="sp"></div>"#,
        r#"
        #rel { height: 40px; }
        #sticky { position: sticky; top: 5px; height: 10px; margin-top: 10px; }
        #sp { height: 300px; }
        "#,
        200.0,
        200.0,
    );
    let rel = r(&f2, "rel");
    let sticky = r(&f2, "sticky");
    // Sticky keeps normal-flow geometry; the top inset is applied at paint /
    // hit-test time for the current scroll rather than statically here.
    ap(sticky.y, rel.y);
    let meta = f2
        .layout
        .sticky_boxes()
        .into_iter()
        .find(|s| s.node == f2.dom.get_element_by_id("sticky").unwrap())
        .unwrap();
    ap(meta.rect.y, rel.y);
    ap(meta.containing_rect.y, rel.y);
    assert_eq!(meta.insets.top, Some(5.0));
    assert_eq!(meta.insets.bottom, None);
    assert_eq!(meta.insets.left, None);
    assert_eq!(meta.insets.right, None);
}

#[test]
fn sticky_layout_metadata_paint_markers_and_hit_test() {
    let f = doc(
        r##"<header id="hdr"><a id="hdr-link" href="#top">Home</a></header>
           <div id="main">
             <aside id="side"><div id="sticky-side"><a id="side-link" href="#top">Side</a></div></aside>
             <div id="content"><div id="filler" style="height:900px"></div></div>
             <aside id="toc-wrap"><div id="sticky-toc"><a id="toc-link" href="#top">TOC</a></div></aside>
           </div>"##,
        r#"
        body { display: flex; flex-direction: column; }
        #hdr { position: sticky; top: 0; z-index: 50; height: 40px; background: #cc0000; }
        #main { display: flex; flex-direction: row; align-items: flex-start; }
        #side { flex: 0 0 120px; height: 500px; padding-top: 110px; }
        #sticky-side { position: sticky; top: 100px; height: 60px; background: #00aa00; }
        #content { flex: 1 0 160px; height: 1000px; }
        #toc-wrap { flex: 0 0 120px; height: 600px; padding-top: 110px; }
        #sticky-toc { position: sticky; top: 100px; height: 150px; background: #0000cc; }
        "#,
        400.0,
        300.0,
    );
    let hdr = r(&f, "hdr");
    let side = r(&f, "sticky-side");
    let toc = r(&f, "sticky-toc");
    // Normal-flow layout positions (no static top-offset translation).
    ap(hdr.y, 0.0);
    ap(hdr.height, 40.0);
    ap(side.y, 150.0);
    ap(side.height, 60.0);
    ap(toc.y, 150.0);
    ap(toc.height, 150.0);

    let sticky = f.layout.sticky_boxes();
    let side_node = f.dom.get_element_by_id("sticky-side").unwrap();
    let side_meta = sticky.iter().find(|s| s.node == side_node).unwrap();
    assert_eq!(side_meta.rect, side);
    ap(side_meta.containing_rect.y, 150.0);
    ap(side_meta.containing_rect.height, 500.0);
    assert_eq!(side_meta.insets.top, Some(100.0));
    assert_eq!(side_meta.insets.bottom, None);
    assert_eq!(side_meta.z_index, None);
    let hdr_meta = sticky
        .iter()
        .find(|s| s.node == f.dom.get_element_by_id("hdr").unwrap())
        .unwrap();
    assert_eq!(hdr_meta.z_index, Some(50));
    assert_eq!(hdr_meta.insets.top, Some(0.0));

    // Display list wraps sticky boxes in overlay markers and leaves normal-flow
    // static content outside them.
    let list = f.layout.build_display_list(&f.dom, &f.styles, None);
    let push_count = list
        .items()
        .iter()
        .filter(|item| matches!(item, DisplayItem::PushSticky { .. }))
        .count();
    let pop_count = list
        .items()
        .iter()
        .filter(|item| matches!(item, DisplayItem::PopSticky))
        .count();
    assert_eq!(push_count, 3);
    assert_eq!(pop_count, 3);

    // At scroll 100 the sidebar sticks at viewport y = 100 (content y = 200)
    // while its normal-flow position is content y = 150.
    let side_node = f.dom.get_element_by_id("sticky-side").unwrap();
    let hit = f
        .layout
        .hit_test(Point::new(100.0, 120.0), Point::new(0.0, 100.0));
    assert_eq!(hit, Some(side_node));

    // At scroll 500 the containing-block bottom (650) clamps the sticky offset
    // to 440: visual content y = 590 -> viewport y = 90 (not 100).
    let hit_clamped = f
        .layout
        .hit_test(Point::new(100.0, 95.0), Point::new(0.0, 500.0));
    assert_eq!(hit_clamped, Some(side_node));
    let hit_below = f
        .layout
        .hit_test(Point::new(100.0, 155.0), Point::new(0.0, 500.0));
    assert_ne!(hit_below, Some(side_node));

    // Fixed boxes remain viewport anchored in hit testing.
    let fixed = doc(
        r#"<div id="body" style="height:1000px"></div><div id="fix" style="position:fixed;right:10px;bottom:15px;width:60px;height:30px"></div>"#,
        "",
        400.0,
        300.0,
    );
    let fix_node = fixed.dom.get_element_by_id("fix").unwrap();
    let hit_fixed = fixed
        .layout
        .hit_test(Point::new(360.0, 270.0), Point::new(0.0, 500.0));
    assert_eq!(hit_fixed, Some(fix_node));
}

#[test]
fn float_right_clear_and_bfc_containment() {
    let f = doc(
        r#"<div id="b"><div id="fr"></div><p id="p">some text here in a narrow block</p><div id="cl"></div></div>"#,
        r#"
        #b { width: 200px; overflow: hidden; font-size: 16px; }
        #fr { float: right; width: 60px; height: 40px; }
        #p { margin: 0; }
        #cl { clear: right; height: 10px; width: 10px; }
        "#,
        300.0,
        300.0,
    );
    let fr = r(&f, "fr");
    ap(fr.x, 140.0);
    ap(fr.y, 0.0);
    let first = f.layout.text_fragments().first().unwrap();
    assert!(
        first.rect.right() <= 140.5,
        "text overlaps float: {:?}",
        first.rect
    );
    let cl = r(&f, "cl");
    assert!(cl.y >= 39.0, "clear right y={}", cl.y);
    // overflow:hidden BFC contains the float.
    let b = r(&f, "b");
    assert!(b.height >= 40.0, "bfc height {}", b.height);
}

#[test]
fn table_spacing_caption_and_vertical_align() {
    let f = doc(
        r#"<table id="t"><caption id="cap">Title</caption><tr><td id="a"></td><td id="b">text</td></tr></table>"#,
        r#"
        #t { width: 220px; border-collapse: separate; border-spacing: 5px; }
        #a { height: 60px; padding: 0; width: 100px; }
        #b { padding: 0; width: 100px; vertical-align: middle; font-size: 16px; }
        #cap { padding: 0; }
        "#,
        400.0,
        300.0,
    );
    let cap = r(&f, "cap");
    let t = r(&f, "t");
    let a = r(&f, "a");
    let b = r(&f, "b");
    assert!(cap.height > 5.0);
    assert!(cap.y < a.y);
    ap(t.width, 220.0);
    // border-spacing 5px around cells: a.x = 5, a.y = caption + 5.
    ap(a.x, 5.0);
    ap(b.x, a.right() + 5.0);
    ap(a.y + 0.0, b.y);
    // Available for columns is 220 - 3*5 = 205, distributed across equal columns.
    ap(a.width + b.width, 205.0);
    assert!(a.width > 95.0 && b.width > 95.0);
    // b vertically centered: its text baseline should sit below the top of the 60px row.
    let frag = f
        .layout
        .text_fragments()
        .iter()
        .find(|fr| fr.text.contains("text"))
        .unwrap();
    assert!(
        frag.baseline > b.y + 20.0,
        "vertically centered text baseline {}",
        frag.baseline
    );
}

#[test]
fn table_auto_width_shrinks() {
    let f = doc(
        r#"<table id="t"><tr><td id="a">A</td><td id="b">B</td></tr></table>"#,
        "",
        400.0,
        200.0,
    );
    let t = r(&f, "t");
    assert!(
        t.width > 10.0 && t.width < 200.0,
        "auto table width {}",
        t.width
    );
    let a = r(&f, "a");
    let b = r(&f, "b");
    assert!(b.x >= a.right());
}

#[test]
fn webkit_center_centers_block_children_but_plain_center_does_not() {
    let f = doc(
        r#"<div id="plain"><table id="pt" style="width:100px"><tr><td>x</td></tr></table></div>
           <div id="webkit"><table id="wt" style="width:100px"><tr><td>x</td></tr></table></div>
           <center><div id="cd" style="width:100px;height:10px"></div></center>
           <table id="at" align="center" style="width:100px"><tr><td>x</td></tr></table>"#,
        r#"
        #plain { text-align: center; }
        #webkit { text-align: -webkit-center; }
        "#,
        600.0,
        300.0,
    );
    ap(r(&f, "pt").x, 0.0);
    ap(r(&f, "wt").x, 250.0);
    ap(r(&f, "cd").x, 250.0);
    ap(r(&f, "at").x, 250.0);
}

#[test]
fn centered_table_form_percent_columns_keep_options_link_outside_input() {
    let f = doc(
        r#"<center><form id="f" action="/search"><table id="t" cellpadding="0" cellspacing="0"><tr valign="top"><td width="25%">&nbsp;</td><td id="mid" align="center" nowrap=""><div class="ds" style="height:32px;margin:4px 0"><input id="q" class="lst" style="margin:0;padding:5px 8px 0 6px;vertical-align:top" size="57"></div><br style="line-height:0"><span class="ds"><span class="lsbb"><input id="b1" class="lsb" value="Google 検索" type="submit"></span></span><span class="ds"><span class="lsbb"><input id="b2" class="lsb" value="I'm Feeling Lucky" type="submit"></span></span></td><td class="fl sblc" align="left" nowrap="" width="25%"><a id="opt" href="/advanced_search">検索オプション</a></td></tr></table></form></center>"#,
        r#"
        body { margin: 0; }
        td { line-height: .8em; }
        form { margin-bottom: 20px; }
        .lst { height: 25px; width: 496px; font: 18px sans-serif; }
        .ds { display: inline-block; margin: 3px 0 4px; margin-left: 4px; }
        .sblc { padding-top: 5px; }
        .sblc a { display: block; margin: 2px 0; margin-left: 13px; font-size: 11px; }
        .lsbb { background: #f3f5f6; border: solid 1px; border-color: #d2d2d2 #70757a #70757a #d2d2d2; height: 30px; display: block; }
        .lsb { color: #1f1f1f; border: none; cursor: pointer; height: 30px; margin: 0; outline: 0; font: 15px sans-serif; vertical-align: top; }
        "#,
        1280.0,
        800.0,
    );
    let t = r(&f, "t");
    let mid = r(&f, "mid");
    let q = r(&f, "q");
    let opt = r(&f, "opt");
    let b1 = r(&f, "b1");
    let b2 = r(&f, "b2");
    // The 25%/50%/25% columns keep the middle column under the centered logo.
    ap(t.x + t.width / 2.0, 640.0);
    ap(t.width, 1028.0);
    ap(mid.x + mid.width / 2.0, 640.0);
    ap(q.x + q.width / 2.0, 640.0);
    // Content-box input: 496 content + 14 padding + 4 border.
    ap(q.width, 514.0);
    ap(q.height, 34.0);
    // The options link lives in the right column, clear of the input.
    assert!(
        opt.x >= q.right(),
        "options link {:?} overlaps search input {:?}",
        opt,
        q
    );
    let buttons_center = (b1.x + b2.right()) / 2.0;
    assert!(
        (buttons_center - 640.0).abs() < 3.0,
        "buttons should be centered under the input, center={buttons_center}"
    );
    // A forced <br> must not make the table as wide as both lines combined.
    assert!(t.width < 1100.0, "table width {}", t.width);
}

#[test]
fn grid_explicit_placement_auto_rows_and_column_flow() {
    let f = doc(
        r#"<div id="g"><div id="a"></div><div id="b"></div><div id="c"></div></div>"#,
        r#"
        #g { display: grid; width: 220px; grid-template-columns: 100px 100px; gap: 10px; }
        #a { grid-column: 2; grid-row: 1; height: 20px; }
        #b { grid-column: 1; grid-row: 2; height: 30px; }
        #c { height: 15px; }
        "#,
        400.0,
        300.0,
    );
    let a = r(&f, "a");
    let b = r(&f, "b");
    let c = r(&f, "c");
    ap(a.x, 110.0);
    ap(a.y, 0.0);
    ap(b.x, 0.0);
    ap(b.y, 30.0); // row1 height 20 + gap 10
    // c auto-placed in first free cell (row 1, col 1).
    ap(c.x, 0.0);
    ap(c.y, 0.0);
    // Explicit placement stretch width 100.
    ap(a.width, 100.0);

    let f2 = doc(
        r#"<div id="g"><div id="a"></div><div id="b"></div><div id="c"></div></div>"#,
        r#"
        #g { display: grid; grid-auto-flow: column; width: 220px; grid-template-rows: 20px 20px; grid-template-columns: 50px 50px; gap: 10px; }
        #a, #b, #c { height: 10px; }
        "#,
        400.0,
        300.0,
    );
    let a2 = r(&f2, "a");
    let b2 = r(&f2, "b");
    let c2 = r(&f2, "c");
    ap(a2.x, 0.0);
    ap(a2.y, 0.0);
    ap(b2.x, 0.0);
    ap(b2.y, 30.0);
    // c goes to the next column (column-flow): col 1 x = 50 + 10.
    ap(c2.x, 60.0);
    ap(c2.y, 0.0);
}

#[test]
fn grid_minmax_fr_and_auto_row_height() {
    let f = doc(
        r#"<div id="g"><div id="a"></div><div id="b"></div></div>"#,
        r#"
        #g { display: grid; width: 320px; grid-template-columns: minmax(100px, 1fr) 2fr; gap: 20px; }
        #a { height: 20px; }
        #b { height: 40px; }
        "#,
        400.0,
        300.0,
    );
    let a = r(&f, "a");
    let b = r(&f, "b");
    // remaining after gap = 300; 1:2 => 100 and 200.
    ap(a.width, 100.0);
    ap(b.width, 200.0);
    ap(b.x, 120.0);
    let g = r(&f, "g");
    ap(g.height, 40.0);

    // fr row with auto container height sizes to content.
    let f2 = doc(
        r#"<div id="g"><div id="a"></div></div>"#,
        r#"
        #g { display: grid; width: 100px; grid-template-rows: 1fr; }
        #a { height: 25px; }
        "#,
        200.0,
        200.0,
    );
    let g2 = r(&f2, "g");
    let a2 = r(&f2, "a");
    ap(g2.height, 25.0);
    ap(a2.height, 25.0);
}

#[test]
fn grid_align_items_center_and_default_stretch() {
    let f = doc(
        r#"<div id="g"><div id="a"></div><div id="b"></div><div id="c"></div></div>"#,
        r#"
        #g { display: grid; width: 200px; grid-template-columns: 100px 100px; align-items: center; }
        #a { height: 60px; }
        #b { height: 20px; }
        #c { height: 20px; }
        "#,
        300.0,
        200.0,
    );
    let a = r(&f, "a");
    let b = r(&f, "b");
    let c = r(&f, "c");
    // row height 60 from a; b centered -> y = 20.
    ap(a.y, 0.0);
    ap(b.y, 20.0);
    // c auto-placed row 2 (y=60), row height from c=20 -> y=60.
    ap(c.y, 60.0);
    ap(c.width, 100.0);
}

#[test]
fn calc_vw_vh_units_in_layout() {
    let f = doc(
        r#"<div id="a"></div><div id="b"></div><div id="c"></div>"#,
        r#"
        #a { width: calc(100% - 20px); height: 10px; }
        #b { width: 50vw; height: 10vh; }
        #c { width: 2em; height: 10px; font-size: 20px; }
        "#,
        400.0,
        300.0,
    );
    let a = r(&f, "a");
    ap(a.width, 380.0);
    let b = r(&f, "b");
    ap(b.width, 200.0);
    ap(b.height, 30.0);
    let c = r(&f, "c");
    ap(c.width, 40.0);
}

#[test]
fn display_contents_promotes_children() {
    let f = doc(
        r#"<div id="wrap" style="display: contents"><span id="x">hi</span></div>"#,
        "",
        200.0,
        100.0,
    );
    let wrap = f.dom.get_element_by_id("wrap").unwrap();
    assert!(f.layout.node_rect(wrap).is_none());
    let x = r(&f, "x");
    assert!(x.width > 0.0);
    assert!(draw_texts(&f).iter().any(|t| t.contains("hi")));
}

#[test]
fn long_word_overflow_splits_across_lines() {
    let f = doc(
        r#"<div id="p">supercalifragilisticexpialidocious</div>"#,
        r#"#p { width: 60px; font-size: 16px; }"#,
        200.0,
        200.0,
    );
    let p = r(&f, "p");
    assert!(
        p.height > 60.0,
        "long word should wrap over lines: {}",
        p.height
    );
    assert!(f.layout.text_fragments().len() >= 3);
    for fr in f.layout.text_fragments() {
        assert!(fr.rect.width <= 62.0 || fr.text.chars().count() == 1);
    }
}

#[test]
fn find_across_wrap_and_highlight_before_zoom_pop() {
    let html = r#"<!DOCTYPE html><html><body id="page"><div id="p" style="width:60px;font-size:16px">hello world</div></body></html>"#;
    let css = "html, body { margin: 0; padding: 0; }";
    let f = make(html, css, 200.0, 200.0, 2.0);
    let m = f.layout.find_matches("hello world", false);
    assert_eq!(m.len(), 1, "match across wrap: {:?}", m);
    assert_eq!(m[0].rects.len(), 2);
    let hl = FindHighlight {
        matches: m,
        current: Some(0),
    };
    let dl = f.layout.build_display_list(&f.dom, &f.styles, Some(&hl));
    let items = dl.items();
    assert!(matches!(
        items.first(),
        Some(DisplayItem::PushTransform { .. })
    ));
    assert!(matches!(items.last(), Some(DisplayItem::PopTransform)));
    // Highlight fill must come before PopTransform.
    let hl_idx = items
        .iter()
        .position(|it| matches!(it, DisplayItem::FillRect { color, .. } if color.r == 255 && color.g == 140))
        .unwrap();
    let pop_idx = items
        .iter()
        .rposition(|it| matches!(it, DisplayItem::PopTransform))
        .unwrap();
    assert!(hl_idx < pop_idx);
}

#[test]
fn hit_test_text_returns_element_and_z_order() {
    let f = doc(
        r#"<div id="under"><span id="s">clickable text</span></div><div id="neg"></div><div id="pos"></div>"#,
        r#"
        #under { width: 200px; height: 50px; }
        #neg { position: absolute; left: 0; top: 0; width: 200px; height: 50px; z-index: -1; }
        #pos { position: absolute; left: 100px; top: 0; width: 50px; height: 50px; z-index: 10; }
        "#,
        300.0,
        200.0,
    );
    let under = f.dom.get_element_by_id("under").unwrap();
    let s = f.dom.get_element_by_id("s").unwrap();
    let pos = f.dom.get_element_by_id("pos").unwrap();
    // Click on text within span returns the span element (not text node).
    let hit = f
        .layout
        .hit_test(Point::new(5.0, 5.0), Point::new(0.0, 0.0));
    assert_eq!(hit, Some(s));
    // Click inside under but outside span text area still returns under, not negative z.
    let hit2 = f
        .layout
        .hit_test(Point::new(5.0, 40.0), Point::new(0.0, 0.0));
    assert_eq!(hit2, Some(under));
    // Positive z abs overlays.
    let hit3 = f
        .layout
        .hit_test(Point::new(110.0, 20.0), Point::new(0.0, 0.0));
    assert_eq!(hit3, Some(pos));
}

#[test]
fn scroll_into_view_helper() {
    let f = doc(
        r#"<div id="tall"></div><div id="target" style="height: 50px; margin-top: 400px"></div>"#,
        "#tall { height: 10px; }",
        200.0,
        200.0,
    );
    let target = f.dom.get_element_by_id("target").unwrap();
    assert!(f.layout.content_size().height >= 450.0);
    let t = f.layout.node_rect(target).unwrap();
    let p0 = f
        .layout
        .scroll_into_view(target, Size::new(200.0, 200.0), Point::new(0.0, 0.0));
    assert!((p0.y - (t.bottom() - 200.0)).abs() < 1.0, "scroll {:?}", p0);
    // Already visible: unchanged.
    let t_visible = f.dom.get_element_by_id("tall").unwrap();
    let p1 = f
        .layout
        .scroll_into_view(t_visible, Size::new(200.0, 200.0), Point::new(0.0, 0.0));
    ap(p1.y, 0.0);
}

#[test]
fn forms_placeholder_disabled_textarea_and_size() {
    let f = doc(
        r#"<input id="ph" placeholder="Search here"><input id="dis" value="off" disabled><input id="sz" size="10"><textarea id="ta">line1
line2</textarea><input id="ck" type="checkbox" checked>"#,
        "",
        600.0,
        300.0,
    );
    let sz = r(&f, "sz");
    ap(sz.width, 88.0);
    let texts = draw_texts(&f);
    assert!(
        texts.iter().any(|t| t == "Search here"),
        "placeholder missing: {texts:?}"
    );
    assert!(texts.iter().any(|t| t == "off"));
    assert!(texts.iter().any(|t| t == "line1"));
    assert!(texts.iter().any(|t| t == "line2"));
    // Checked checkbox draws tick bars (extra FillRect inside content).
    let dl = f.layout.build_display_list(&f.dom, &f.styles, None);
    let ck = f.dom.get_element_by_id("ck").unwrap();
    let ck_rect = f.layout.node_rect(ck).unwrap();
    let check_bars = dl
        .items()
        .iter()
        .filter(|it| match it {
            DisplayItem::FillRect { rect, color, .. } => {
                *color == browser_common::Color::rgb(0x22, 0x22, 0x22)
                    && rect.x >= ck_rect.x
                    && rect.right() <= ck_rect.right()
            }
            _ => false,
        })
        .count();
    assert!(check_bars >= 2, "checkbox check mark missing");

    // Disabled input text is painted gray.
    let off_node = f.dom.get_element_by_id("dis").unwrap();
    let off_rect = f.layout.node_rect(off_node).unwrap();
    let gray = dl.items().iter().any(|it| match it {
        DisplayItem::DrawText {
            style,
            origin,
            text,
        } => {
            &**text == "off"
                && style.color == browser_common::Color::rgb(0x88, 0x88, 0x88)
                && origin.x >= off_rect.x
        }
        _ => false,
    });
    assert!(gray, "disabled text not gray");
}

#[test]
fn content_size_includes_overflow_and_abs() {
    let f = doc(
        r#"<div id="clip" style="width:50px;height:50px;overflow:auto"><div id="big" style="width:300px;height:400px"></div></div><div id="abs" style="position:absolute;left:500px;top:450px;width:20px;height:20px"></div>"#,
        "",
        200.0,
        200.0,
    );
    let cs = f.layout.content_size();
    assert!(cs.width >= 520.0, "content width {}", cs.width);
    assert!(cs.height >= 470.0, "content height {}", cs.height);
    let vp = f.layout.viewport();
    ap(vp.width, 200.0);
    ap(vp.height, 200.0);
}

#[test]
fn deep_nesting_no_stack_overflow() {
    let mut body = String::new();
    for _ in 0..300 {
        body.push_str("<div>");
    }
    body.push_str("deep");
    for _ in 0..300 {
        body.push_str("</div>");
    }
    // Override UA div margins by zeroing every div.
    let f = doc(&body, "div { margin: 0; }", 200.0, 200.0);
    assert!(f.layout.box_count() > 300);
    assert!(f.layout.content_size().height.is_finite());
    let _ = f.layout.dump_json();
    let _ = f.layout.build_display_list(&f.dom, &f.styles, None);
}

#[test]
fn list_style_none_and_ol_start() {
    let f = doc(
        r#"<ol id="o" start="5"><li id="a">A</li><li id="b">B</li></ol><ul id="u" style="list-style-type: none"><li id="c">C</li></ul>"#,
        "",
        300.0,
        200.0,
    );
    let texts = draw_texts(&f);
    assert!(texts.iter().any(|t| t == "5."), "{texts:?}");
    assert!(texts.iter().any(|t| t == "6."), "{texts:?}");
    assert!(!texts.iter().any(|t| t == "•" || t == "7."));
}

#[test]
fn dump_json_contains_real_tags() {
    let f = doc(r#"<div id="a"><span>hi</span></div>"#, "", 200.0, 200.0);
    let v: serde_json::Value = serde_json::from_str(&f.layout.dump_json()).unwrap();
    let arr = v.as_array().unwrap();
    assert_eq!(arr[0]["tag"], "html");
    let node = f.dom.get_element_by_id("a").unwrap();
    let vd = find_json_node(&arr[0], node.raw()).unwrap();
    assert_eq!(vd["tag"], "div");
    assert!(vd["rect"].is_array());
    let _ = NodeId::ROOT;
}

fn find_json_node(val: &serde_json::Value, n: u32) -> Option<serde_json::Value> {
    if val["node"] == n {
        return Some(val.clone());
    }
    for c in val["children"].as_array()? {
        if let Some(found) = find_json_node(c, n) {
            return Some(found);
        }
    }
    None
}

#[test]
fn content_rect_and_inline_fragments() {
    let f = doc(
        r#"<div id="p"></div><div id="q"><span id="s">one two three</span></div>"#,
        r#"
        #p { width: 100px; height: 50px; padding: 10px; border: 2px solid black; }
        #q { width: 80px; font-size: 16px; }
        #s { background: yellow; padding: 0 3px; }
        "#,
        300.0,
        200.0,
    );
    let p = f.dom.get_element_by_id("p").unwrap();
    let border = f.layout.node_rect(p).unwrap();
    ap(border.x, 0.0);
    ap(border.width, 124.0);
    ap(border.height, 74.0);
    let content = f.layout.node_content_rect(p).unwrap();
    ap(content.x, 12.0);
    ap(content.y, 12.0);
    ap(content.width, 100.0);
    ap(content.height, 50.0);
    // An inline span wrapping over lines has multiple fragments whose union is node_rect.
    let s = f.dom.get_element_by_id("s").unwrap();
    let frags = f.layout.node_fragments(s);
    assert!(
        frags.len() >= 2,
        "expected wrapped fragments, got {frags:?}"
    );
    let union = f.layout.node_rect(s).unwrap();
    assert!(union.width >= 49.0);
    assert!(union.height >= 30.0);
}

#[test]
fn flex_margins_and_wrap_reverse() {
    let f = doc(
        r#"<div id="f"><div id="a"></div><div id="b"></div></div>"#,
        r#"
        #f { display: flex; width: 200px; height: 40px; gap: 4px; }
        #a { width: 50px; height: 10px; margin: 5px 10px; }
        #b { width: 30px; height: 10px; margin-left: 10px; }
        "#,
        300.0,
        100.0,
    );
    let a = r(&f, "a");
    let b = r(&f, "b");
    ap(a.x, 10.0);
    ap(b.x, 84.0);

    let f2 = doc(
        r#"<div id="f"><div id="a"></div><div id="b"></div></div>"#,
        r#"
        #f { display: flex; flex-wrap: wrap-reverse; width: 100px; height: 100px; align-content: flex-start; align-items: flex-start; }
        #a { width: 60px; height: 20px; }
        #b { width: 60px; height: 10px; }
        "#,
        200.0,
        200.0,
    );
    let a2 = r(&f2, "a");
    let b2 = r(&f2, "b");
    // wrap-reverse stacks lines from the cross-end (bottom).
    ap(a2.y, 80.0);
    ap(b2.y, 70.0);
}

#[test]
fn closure_image_resolver_and_hit_test_zoom_scroll() {
    let html = r#"<!DOCTYPE html><html><body style="margin:0"><img id="img" src="x.png"><div id="box" style="height:20px;margin-top:50px"></div></body></html>"#;
    let dom = parse_document(html);
    let media = browser_css::MediaContext::default();
    let sheets = build_document_stylesheets(&dom, &[], "", &media);
    let styles = compute_styles(&dom, &sheets, &media);
    let img_node = dom.get_element_by_id("img").unwrap();
    let resolver = move |node: browser_common::NodeId| -> Option<(browser_common::ImageId, Size)> {
        if node == img_node {
            Some((browser_common::ImageId(42), Size::new(30.0, 15.0)))
        } else {
            None
        }
    };
    let mut text = TextEngine::new();
    let ctx = LayoutContext {
        viewport: Size::new(200.0, 200.0),
        zoom: 2.0,
        media,
    };
    let layout = LayoutTree::layout(&dom, &styles, &ctx, &mut text, &resolver);
    let img = layout.node_rect(img_node).unwrap();
    ap(img.width, 30.0);
    ap(img.height, 15.0);
    let boxn = dom.get_element_by_id("box").unwrap();
    let boxr = layout.node_rect(boxn).unwrap();
    ap(boxr.y, 65.0); // 15px image line + 50px margin
    // Viewport point is logical px at zoom 2; content = point/2 + scroll.
    let hit = layout.hit_test(
        Point::new(10.0, 2.0 * (boxr.y + 10.0)),
        Point::new(0.0, 0.0),
    );
    assert_eq!(hit, Some(boxn));
    // Scroll 5 content px down: point y must be 5 lower content -> viewport 2*(y-5).
    let hit2 = layout.hit_test(
        Point::new(10.0, 2.0 * (boxr.y - 5.0 + 10.0 - 10.0)),
        Point::new(0.0, 0.0),
    );
    // At content y = boxr.y - 5 + 0? Point maps to boxr.y - 5 (above box), so miss.
    assert_ne!(hit2, Some(boxn));
    // With scroll=5, the same viewport point maps into the box.
    let hit3 = layout.hit_test(
        Point::new(10.0, 2.0 * (boxr.y - 5.0 + 10.0 - 10.0)),
        Point::new(0.0, 5.0),
    );
    assert_eq!(hit3, Some(boxn));
}

#[test]
fn find_skips_visibility_hidden_inline_text() {
    let f = doc(
        r#"<div id="p">a<span style="visibility:hidden">SECRET</span>b</div>"#,
        "",
        200.0,
        100.0,
    );
    assert!(f.layout.find_matches("SECRET", false).is_empty());
    // Visible parts concatenate without the hidden text.
    let m = f.layout.find_matches("ab", false);
    assert_eq!(m.len(), 1, "matches: {m:?}");
}

#[test]
fn text_node_rect_union() {
    let f = doc(
        r#"<div id="p" style="width:50px">one two three four</div>"#,
        "",
        200.0,
        200.0,
    );
    let text_node = f
        .dom
        .children(f.dom.get_element_by_id("p").unwrap())
        .into_iter()
        .find(|&n| f.dom.tag_name(n).is_none())
        .unwrap();
    let rect = f.layout.node_rect(text_node).unwrap();
    assert!(
        rect.height > 30.0,
        "wrapped text union height {}",
        rect.height
    );
    assert!(f.layout.node_border_rect(text_node).is_some());
}

#[test]
fn flex_align_items_baseline() {
    let f = doc(
        r#"<div id="f"><div id="a">A</div><div id="b">B</div></div>"#,
        r#"
        #f { display: flex; align-items: baseline; width: 300px; height: 80px; }
        #a { font-size: 32px; line-height: 40px; }
        #b { font-size: 16px; line-height: 20px; }
        "#,
        300.0,
        200.0,
    );
    let frags = f.layout.text_fragments();
    let fa = frags.iter().find(|fr| &*fr.text == "A").unwrap();
    let fb = frags.iter().find(|fr| &*fr.text == "B").unwrap();
    ap(fa.baseline, fb.baseline);
    // The smaller item is shifted down so its line sits on the same baseline.
    let b = r(&f, "b");
    let a = r(&f, "a");
    assert!(b.y > a.y + 5.0, "b.y={} a.y={}", b.y, a.y);
}

#[test]
fn grid_row_definite_auto_column() {
    let f = doc(
        r#"<div id="g"><div id="a"></div></div>"#,
        r#"
        #g { display: grid; width: 220px; grid-template-columns: 100px 100px; row-gap: 10px; }
        #a { grid-row: 2; height: 20px; }
        "#,
        300.0,
        200.0,
    );
    let a = r(&f, "a");
    ap(a.x, 0.0);
    // Row 1 is empty (height 0), row-gap 10 pushes row 2 down.
    ap(a.y, 10.0);
    ap(a.width, 100.0);
}

#[test]
fn flex_column_auto_height_tracks_final_row_heights() {
    let f = doc(
        r#"
        <header id="header"></header>
        <main id="main">
            <aside id="aside"></aside>
            <div id="book"><div class="cell" id="c1"></div><div class="cell" id="c2"></div></div>
            <aside id="toc"></aside>
        </main>
        <footer id="footer"></footer>
        "#,
        r#"
        body { display: flex; flex-direction: column; }
        #header { height: 30px; }
        #main { display: flex; width: 100%; max-width: 300px; margin: 0 auto; }
        #aside, #toc { flex: 0 0 50px; }
        #book {
            flex: 1 1 auto; width: 100%; max-width: 200px; min-width: 0;
            padding: 0 10px; display: flex; flex-wrap: wrap; align-content: flex-start;
        }
        #book .cell { width: 100px; height: 40px; }
        #footer { margin-top: 10px; height: 20px; }
        "#,
        400.0,
        400.0,
    );
    let header = r(&f, "header");
    let main = r(&f, "main");
    let aside = r(&f, "aside");
    let book = r(&f, "book");
    let toc = r(&f, "toc");
    let footer = r(&f, "footer");
    ap(header.height, 30.0);
    // max-width on the column flex item clamps and auto margins center it.
    ap(main.width, 300.0);
    ap(main.x, 50.0);
    // Row flex shrink with padding: main 300 - aside 50 - toc 50 = 200
    // border box for book (content 180 after 20px padding).
    ap(book.width, 200.0);
    // Two 100px cells wrap into two rows: final height 80, not an estimate.
    ap(book.height, 80.0);
    ap(main.height, 80.0);
    // Stretched row siblings match the final line height.
    ap(aside.height, 80.0);
    ap(toc.height, 80.0);
    // Column auto height includes main's final laid-out height.
    ap(footer.y, header.bottom() + main.height + 10.0);
    ap(footer.width, 400.0);
}

#[test]
fn flex_row_item_max_width_clamps_with_grow() {
    let f = doc(
        r#"
        <main id="main">
            <aside id="aside"></aside>
            <div id="book"></div>
            <aside id="toc"></aside>
        </main>
        "#,
        r#"
        #main { display: flex; width: 100%; max-width: 400px; margin: 0 auto; }
        #aside, #toc { flex: 0 0 50px; }
        #book {
            flex-grow: 1; width: 600px; max-width: 200px; min-width: 0;
            padding: 0 10px;
        }
        "#,
        600.0,
        300.0,
    );
    let main = r(&f, "main");
    let book = r(&f, "book");
    ap(main.width, 400.0);
    ap(main.x, 100.0);
    // max-width is 200px content-box; padding adds 20px to the border box.
    ap(book.width, 220.0);
    ap(book.x, 150.0);
}

#[test]
fn flex_header_logo_and_donate_geometry() {
    let html = r#"<!DOCTYPE html><html><body>
        <header id="header"><div id="hc">
            <div id="lmb"><a id="logo"><img id="logoimg" src="logo.svg" width="160" height="50"></a></div>
            <div id="menu"><span id="menuitem">About</span></div>
            <div id="sd">
                <form id="search"><input id="q" type="text" size="20"></form>
                <div id="donate"><a id="dlink"><span id="heart">♥</span>
Donate</a></div>
            </div>
        </div></header>
    </body></html>"#;
    let css = r#"
        html, body { margin: 0; padding: 0; }
        body { display: flex; flex-direction: column; }
        #header { padding: 8px 32px; }
        #hc { display: flex; width: 100%; max-width: 1450px; margin: 0 auto; align-items: center; }
        #lmb { display: flex; align-items: center; }
        #logo { display: flex; align-items: center; margin-right: 16px; }
        img { width: 100%; max-width: 100%; }
        #menu { display: flex; }
        #menuitem { display: block; padding: 16px 0; line-height: 24px; }
        #sd { display: flex; align-items: center; margin-left: auto; }
        #search { display: flex; }
        #donate { margin-left: 8px; }
        #dlink { display: inline-block; padding: 8px 16px; line-height: 1.5; }
        #heart { font-size: 19.2px; }
    "#;
    let dom = parse_document(html);
    let media = browser_css::MediaContext {
        viewport_width: 1280.0,
        viewport_height: 800.0,
        prefers_dark: false,
        prefers_reduced_motion: false,
    };
    let sheets = build_document_stylesheets(&dom, &[(css.to_string(), Origin::Author)], "", &media);
    let styles = compute_styles(&dom, &sheets, &media);
    let img_node = dom.get_element_by_id("logoimg").unwrap();
    let images = move |node: NodeId| -> Option<(browser_common::ImageId, Size)> {
        if node == img_node {
            Some((browser_common::ImageId(1), Size::new(746.16, 200.64)))
        } else {
            None
        }
    };
    let mut text = TextEngine::new();
    let ctx = LayoutContext {
        viewport: Size::new(1280.0, 800.0),
        zoom: 1.0,
        media,
    };
    let layout = LayoutTree::layout(&dom, &styles, &ctx, &mut text, &images);
    let rect = |id: &str| {
        let n = dom.get_element_by_id(id).unwrap();
        layout.node_rect(n).unwrap()
    };
    let header = rect("header");
    let hc = rect("hc");
    let logo = rect("logo");
    let logoimg = rect("logoimg");
    let dlink = rect("dlink");
    let sd = rect("sd");
    // Height attribute (50px) plus intrinsic aspect ratio gives the logo width.
    ap(logoimg.height, 50.0);
    ap(logoimg.width, 50.0 * 746.16 / 200.64);
    ap(logo.width, logoimg.width);
    ap(logo.x, 32.0);
    ap(logo.y, 11.0);
    // Menu item height 56 drives header-container height; header padding 8px.
    ap(hc.height, 56.0);
    ap(header.height, 72.0);
    ap(sd.height, 44.8);
    ap(dlink.height, 44.8);
    assert!(dlink.width > 80.0, "donate link width {}", dlink.width);
    // "Donate" stays on one line.
    let frags = layout.text_fragments();
    assert!(
        frags.iter().any(|fr| fr.text.contains("Donate")),
        "donate text wrapped: {frags:?}"
    );
}

#[test]
fn grid_template_areas_span_columns_and_rows() {
    let f = doc(
        r#"<div id="g"><div id="a"></div><div id="b"></div><div id="c"></div></div>"#,
        r#"
        #g {
            display: grid; width: 200px; gap: 10px;
            grid-template-columns: 50px 50px;
            grid-template-areas: "a a" "b c";
        }
        #a { grid-area: a; height: 20px; }
        #b { grid-area: b; height: 30px; }
        #c { grid-area: c; height: 40px; }
        "#,
        300.0,
        300.0,
    );
    let g = r(&f, "g");
    let a = r(&f, "a");
    let b = r(&f, "b");
    let c = r(&f, "c");
    ap(a.width, 110.0);
    ap(a.y, 0.0);
    ap(b.y, 30.0);
    ap(c.y, 30.0);
    ap(b.x, 0.0);
    ap(c.x, 60.0);
    ap(g.height, 70.0);
}

#[test]
fn gradient_backgrounds_paint_fill_gradient_items() {
    let f = doc(
        r#"<div id="l"></div><div id="r"></div><div id="e"></div>"#,
        r#"
        html, body { margin: 0; padding: 0; }
        #l {
            width: 200px; height: 100px;
            background-image: linear-gradient(to right, rgb(255, 0, 0), rgb(0, 0, 255));
        }
        #r {
            width: 120px; height: 80px;
            background-image: radial-gradient(circle at center, rgb(1, 2, 3), rgb(4, 5, 6));
        }
        #e {
            width: 120px; height: 80px;
            background-image: radial-gradient(ellipse 40px 10px at center, rgb(1, 2, 3), rgb(4, 5, 6));
        }
        "#,
        400.0,
        300.0,
    );
    let dl = f.layout.build_display_list(&f.dom, &f.styles, None);
    let gradients: Vec<_> = dl
        .items()
        .iter()
        .filter_map(|it| match it {
            DisplayItem::FillGradient { rect, gradient, .. } => Some((*rect, gradient.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(gradients.len(), 3);
    let (lrect, lgrad) = &gradients[0];
    ap(lrect.width, 200.0);
    ap(lrect.height, 100.0);
    match &lgrad.kind {
        GradientKind::Linear { start, end } => {
            assert!(end.x > start.x + 190.0);
            ap(start.y, end.y);
        }
        other => panic!("expected linear gradient, got {other:?}"),
    }
    assert_eq!(lgrad.stops.len(), 2);
    assert_eq!(lgrad.stops[0].color, browser_common::Color::rgb(255, 0, 0));
    assert_eq!(lgrad.stops[1].color, browser_common::Color::rgb(0, 0, 255));
    let (_, rgrad) = &gradients[1];
    match &rgrad.kind {
        GradientKind::Radial {
            radius_x, radius_y, ..
        } => {
            assert!(*radius_x > 0.0);
            assert!(*radius_y > 0.0);
        }
        other => panic!("expected radial gradient, got {other:?}"),
    }
    let (_, egrad) = &gradients[2];
    match &egrad.kind {
        GradientKind::Radial {
            radius_x, radius_y, ..
        } => {
            ap(*radius_x, 40.0);
            ap(*radius_y, 10.0);
        }
        other => panic!("expected explicit elliptical gradient, got {other:?}"),
    }
}

struct BackgroundResolver;

impl ImageResolver for BackgroundResolver {
    fn image(&self, _node: NodeId) -> Option<(ImageId, Size)> {
        None
    }

    fn background_image(
        &self,
        _node: NodeId,
        url: &str,
        base: Option<&str>,
    ) -> Option<(ImageId, Size)> {
        if url == "tile.png" && base == Some("https://example.com/css/app.css") {
            Some((ImageId(7), Size::new(10.0, 20.0)))
        } else {
            None
        }
    }
}

fn layout_with_background_resolver(html: &str, css: &str) -> (DomTree, StyleTree, LayoutTree) {
    let dom = parse_document(html);
    let media = browser_css::MediaContext {
        viewport_width: 400.0,
        viewport_height: 300.0,
        prefers_dark: false,
        prefers_reduced_motion: false,
    };
    let sheets = build_document_stylesheets_with_bases(
        &dom,
        &[(
            css.to_string(),
            Origin::Author,
            Some("https://example.com/css/app.css".to_string()),
        )],
        "",
        &media,
        None,
    );
    let styles = compute_styles(&dom, &sheets, &media);
    let mut text = TextEngine::new();
    let ctx = LayoutContext {
        viewport: Size::new(400.0, 300.0),
        zoom: 1.0,
        media,
    };
    let layout = LayoutTree::layout(&dom, &styles, &ctx, &mut text, &BackgroundResolver);
    (dom, styles, layout)
}

#[test]
fn url_background_resolves_and_paints_with_size_position_and_tiling() {
    let html =
        "<!DOCTYPE html><html><body><div id=\"one\"></div><div id=\"tile\"></div></body></html>";
    let css = r#"
        html, body { margin: 0; padding: 0; }
        #one {
            width: 100px; height: 100px;
            background-image: url(tile.png);
            background-repeat: no-repeat;
            background-position: 10px 20px;
            background-size: 30px 40px;
        }
        #tile {
            width: 100px; height: 100px;
            background-image: url(tile.png);
            background-repeat: repeat;
            background-position: 0 0;
            background-size: 40px 40px;
        }
    "#;
    let (dom, styles, layout) = layout_with_background_resolver(html, css);
    let dl = layout.build_display_list(&dom, &styles, None);
    let draws: Vec<Rect> = dl
        .items()
        .iter()
        .filter_map(|it| match it {
            DisplayItem::DrawImage { dest, image_id, .. } if *image_id == ImageId(7) => Some(*dest),
            _ => None,
        })
        .collect();
    let positioned = draws
        .iter()
        .find(|d| (d.x - 10.0).abs() < 0.5 && (d.y - 20.0).abs() < 0.5)
        .expect("positioned non-repeating background tile must be drawn");
    ap(positioned.width, 30.0);
    ap(positioned.height, 40.0);
    let tiled = draws.iter().filter(|d| d.y >= 100.0 && d.x < 100.0).count();
    assert_eq!(
        tiled, 9,
        "100x100 box with 40x40 repeating tile draws 3x3 tiles"
    );
    assert!(
        dl.items()
            .iter()
            .any(|it| matches!(it, DisplayItem::PushClip { .. }))
    );
}

#[test]
fn inline_svg_is_replaced_leaf_and_does_not_layout_children() {
    let f = doc(
        r#"<svg id="icon" viewBox="0 0 24 24" width="24" height="24" style="width: 48px; height: 48px"><g id="group"><rect width="24" height="24"/></g></svg>"#,
        "html, body { margin: 0; padding: 0; }",
        400.0,
        300.0,
    );
    let svg_node = f.dom.get_element_by_id("icon").unwrap();
    let r = f.layout.node_rect(svg_node).unwrap();
    ap(r.width, 48.0);
    ap(r.height, 48.0);
    let group = f.dom.get_element_by_id("group").unwrap();
    assert!(
        f.layout.node_rect(group).is_none(),
        "inline SVG children must not create layout boxes"
    );
}

#[test]
fn html_root_contains_body_margin() {
    let f = make(
        "<!DOCTYPE html><html><body><div id=\"d\" style=\"height:20px\"></div></body></html>",
        "",
        400.0,
        400.0,
        1.0,
    );
    let html = f.dom.get_element_by_id("d").unwrap();
    let _ = html;
    let html_node = f
        .dom
        .children(NodeId::ROOT)
        .into_iter()
        .find(|&n| f.dom.tag_name(n) == Some("html"))
        .unwrap();
    let hr = f.layout.node_rect(html_node).unwrap();
    ap(hr.y, 0.0);
    let body = f
        .dom
        .element_children(html_node)
        .into_iter()
        .find(|&n| f.dom.tag_name(n) == Some("body"))
        .unwrap();
    let br = f.layout.node_rect(body).unwrap();
    ap(br.x, 8.0);
    ap(br.y, 8.0);
    let d = f.dom.get_element_by_id("d").unwrap();
    let dr = f.layout.node_rect(d).unwrap();
    ap(dr.x, 8.0);
    ap(dr.y, 8.0);
    assert!(f.layout.content_size().height >= 35.0);
}

#[test]
fn numeric_grid_area_overlays_items_and_spans_tracks() {
    let f = doc(
        r#"<div id="g"><div id="a"></div><div id="b"></div><div id="c"></div></div>
           <div id="h"><div id="d"></div><div id="e"></div><div id="f"></div></div>"#,
        r#"
        #g { display: grid; width: 240px; grid-template-columns: minmax(0, 1fr); }
        #a { grid-area: 1/1; height: 20px; }
        #b { grid-area: 1/1; height: 50px; }
        #c { grid-area: 1/1/2/-1; height: 10px; }
        #h { display: grid; width: 150px; grid-template-columns: 50px 50px 50px; grid-template-rows: 30px 30px; }
        #d { grid-area: 1/1/2/-1; height: 10px; }
        #e { grid-row: 1/2; grid-column: 2/3; height: 10px; }
        #f { grid-area: 2/1; height: 10px; }
        "#,
        400.0,
        400.0,
    );
    let g = r(&f, "g");
    let a = r(&f, "a");
    let b = r(&f, "b");
    let c = r(&f, "c");
    ap(a.y, 0.0);
    ap(b.y, 0.0);
    ap(c.y, 0.0);
    ap(a.width, 240.0);
    ap(b.width, 240.0);
    ap(c.width, 240.0);
    ap(g.height, 50.0);

    let h = r(&f, "h");
    let d = r(&f, "d");
    let e = r(&f, "e");
    let item_f = r(&f, "f");
    ap(d.x, 0.0);
    ap(d.y, h.y);
    ap(d.width, 150.0);
    ap(e.x, 50.0);
    ap(e.y, h.y);
    ap(item_f.x, 0.0);
    ap(item_f.y, h.y + 30.0);
}

#[test]
fn positioned_inline_pseudo_absolute_uses_inline_fragment_rect() {
    let f = doc(
        r##"<div id="host"><a id="stamp" href="#">BLOOD</a><span id="after"> after</span></div>"##,
        r#"
        #host { width: 500px; font-size: 24px; line-height: 30px; }
        #stamp { position: relative; text-decoration: none; color: rgb(10, 10, 10); }
        #stamp::before {
            content: "";
            position: absolute;
            z-index: -1;
            inset: -1px 0;
            background: rgb(255, 0, 0);
        }
        "#,
        800.0,
        300.0,
    );
    let dl = f.layout.build_display_list(&f.dom, &f.styles, None);
    let highlight = dl
        .items()
        .iter()
        .find_map(|item| match item {
            DisplayItem::FillRect { rect, color, .. }
                if *color == browser_common::Color::rgb(255, 0, 0) =>
            {
                Some(*rect)
            }
            _ => None,
        })
        .expect("positioned inline pseudo highlight must paint");
    assert!(
        highlight.width > 20.0 && highlight.width < 300.0,
        "highlight should hug the inline word, not the 500px block: {highlight:?}"
    );
    ap(highlight.height, 32.0);
    ap(highlight.x, 0.0);
    ap(highlight.y, -1.0);

    let stamp_node = f.dom.get_element_by_id("stamp").unwrap();
    let stamp = r(&f, "stamp");
    assert!(stamp.width > 20.0 && stamp.width < 300.0);
    let hit = f
        .layout
        .hit_test(Point::new(stamp.x + 5.0, stamp.y + 10.0), Point::ZERO);
    assert_eq!(hit, Some(stamp_node));
}

#[test]
fn content_size_respects_overflow_clips_and_ignores_fixed() {
    let hidden = doc(
        r#"<div id="hidden" style="width:100px;height:40px;overflow:hidden"><div id="track" style="width:7413px;height:20px"></div></div>
           <div id="fixed" style="position:fixed;left:5000px;top:0;width:100px;height:20px"></div>"#,
        "",
        1280.0,
        400.0,
    );
    let cs = hidden.layout.content_size();
    assert!(
        cs.width <= 1280.5,
        "overflow:hidden descendant and fixed box must not expand root scroll width: {cs:?}"
    );

    let auto = doc(
        r#"<div style="width:100px;height:40px;overflow:auto"><div style="width:7413px;height:20px"></div></div>"#,
        "",
        1280.0,
        400.0,
    );
    assert!(
        auto.layout.content_size().width <= 1280.5,
        "overflow:auto container contributes its own box, not its unbounded child"
    );

    let visible = doc(
        r#"<div style="width:100px;height:40px;overflow:visible"><div style="width:7413px;height:20px"></div></div>"#,
        "",
        1280.0,
        400.0,
    );
    assert!(
        visible.layout.content_size().width >= 7413.0,
        "overflow:visible child must still expand root scroll width"
    );
}

#[test]
fn blood_hero_math_and_minified_padding_layout() {
    let css = r#"
        .bs-full {
            --bs-gutter: clamp(16px, 4vw, 48px);
            --bs-page: calc(1200px + 2*var(--bs-gutter));
            --bs-offset: max(0px, (100vw - var(--bs-page))/2);
        }
        .bs-wide-main {
            box-sizing: border-box;
            width: 100%;
            max-width: var(--bs-page);
            padding: 22px max(var(--bs-gutter), env(safe-area-inset-right, 0px))0 max(var(--bs-gutter), env(safe-area-inset-left, 0px));
            margin: 0 auto;
        }
        .hero { position: relative; }
        .ink-field {
            position: absolute;
            top: -160px;
            bottom: 0;
            left: calc(-1*(var(--bs-offset) + var(--bs-gutter)));
            width: 100vw;
        }
    "#;
    let body = r#"<div class="bs-full"><main id="main" class="bs-wide-main"><div class="hero"><div id="ink" class="ink-field"></div></div></main></div>"#;
    for (viewport_w, expected_left) in [(1280.0f32, -48.0f32), (1920.0, -360.0)] {
        let f = doc(body, css, viewport_w, 800.0);
        let main_node = f.dom.get_element_by_id("main").unwrap();
        let main_style = f.styles.get(main_node).unwrap();
        ap(main_style.padding().top.resolve_px(0.0).unwrap(), 22.0);
        ap(main_style.padding().right.resolve_px(0.0).unwrap(), 48.0);
        ap(main_style.padding().bottom.resolve_px(0.0).unwrap(), 0.0);
        ap(main_style.padding().left.resolve_px(0.0).unwrap(), 48.0);

        let ink_node = f.dom.get_element_by_id("ink").unwrap();
        let ink_style = f.styles.get(ink_node).unwrap();
        assert_eq!(
            ink_style.box_model.left,
            browser_css::LengthValue::Px(expected_left)
        );
        let ink = r(&f, "ink");
        ap(ink.x, 0.0);
        ap(ink.width, viewport_w);
    }
}
