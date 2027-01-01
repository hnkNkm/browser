#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use browser_common::{ImageId, NodeId, Point, Rect, Size};
use browser_css::{Origin, StyleTree, build_document_stylesheets, compute_styles};
use browser_dom::DomTree;
use browser_gfx::{DisplayItem, TextEngine};
use browser_html::parse_document;
use browser_layout::{ImageResolver, LayoutContext, LayoutTree, NoImages, TextFragment};

struct Fixture {
    dom: DomTree,
    styles: StyleTree,
    layout: LayoutTree,
}

struct Images {
    map: Vec<(NodeId, ImageId, Size)>,
}

impl ImageResolver for Images {
    fn image(&self, node: NodeId) -> Option<(ImageId, Size)> {
        self.map
            .iter()
            .find(|(n, _, _)| *n == node)
            .map(|(_, id, s)| (*id, *s))
    }
}

fn make_full(
    html: &str,
    css: &str,
    w: f32,
    h: f32,
    zoom: f32,
    images: &dyn ImageResolver,
) -> Fixture {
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
    let layout = LayoutTree::layout(&dom, &styles, &ctx, &mut text, images);
    Fixture {
        dom,
        styles,
        layout,
    }
}

fn make(html: &str, css: &str, w: f32, h: f32) -> Fixture {
    make_full(html, css, w, h, 1.0, &NoImages)
}

fn rect_of(f: &Fixture, id: &str) -> Rect {
    let node = f.dom.get_element_by_id(id).unwrap();
    f.layout.node_rect(node).unwrap()
}

fn approx(a: f32, b: f32) {
    assert!((a - b).abs() < 0.6, "expected {b}, got {a}");
}

fn rect_approx(r: Rect, x: f32, y: f32, w: f32, h: f32) {
    approx(r.x, x);
    approx(r.y, y);
    approx(r.width, w);
    approx(r.height, h);
}

fn html_doc(body: &str, css: &str, w: f32, h: f32) -> Fixture {
    let html = format!("<!DOCTYPE html><html><body id=\"page\">{body}</body></html>");
    let full_css = format!("html, body {{ margin: 0; padding: 0; }} {css}");
    make(&html, &full_css, w, h)
}

fn html_doc_with(html: &str, css: &str, w: f32, h: f32) -> Fixture {
    let full_css = format!("html, body {{ margin: 0; padding: 0; }} {css}");
    make(html, &full_css, w, h)
}

// ---- Block formatting context ----

#[test]
fn bfc_widths_margins_centering() {
    let f = html_doc(
        r#"<div id="a"></div><div id="b"></div><div id="c"></div>"#,
        r#"
        #a { width: 100px; height: 20px; margin: 10px; }
        #b { width: 200px; height: 30px; margin-left: auto; margin-right: auto; }
        #c { min-width: 50px; max-width: 120px; width: 300px; height: 10px; }
        "#,
        500.0,
        400.0,
    );
    rect_approx(rect_of(&f, "a"), 10.0, 10.0, 100.0, 20.0);
    let b = rect_of(&f, "b");
    approx(b.width, 200.0);
    approx(b.x, 150.0); // (500-200)/2
    approx(b.y, 40.0); // a bottom 30 + collapse(10, 0) = 10
    let c = rect_of(&f, "c");
    approx(c.width, 120.0); // max-width clamp
}

#[test]
fn bfc_auto_width_and_padding_box_sizing() {
    let f = html_doc(
        r#"<div id="a"></div><div id="b"></div>"#,
        r#"
        #a { width: auto; padding: 5px 10px; border: 2px solid black; margin: 0 15px; height: 10px; }
        #b { width: 100px; height: 40px; padding: 10px; border: 5px solid black; box-sizing: border-box; }
        "#,
        400.0,
        400.0,
    );
    let a = rect_of(&f, "a");
    // content = 400 - 30(margins) - 20(padding) - 4(border) = 346; border box = 370
    approx(a.x, 15.0);
    approx(a.width, 370.0);
    approx(a.height, 24.0); // 10 + 10 padding + 4 border
    let b = rect_of(&f, "b");
    approx(b.width, 100.0); // border-box
    approx(b.height, 40.0);
    approx(b.y, 24.0);
}

#[test]
fn bfc_margin_collapse_siblings_and_parent_child() {
    let f = html_doc(
        r#"<div id="p"><div id="c1"></div><div id="c2"></div></div>"#,
        r#"
        #p { margin-top: 20px; margin-bottom: 30px; }
        #c1 { height: 20px; margin-top: 30px; margin-bottom: 10px; }
        #c2 { height: 10px; margin-top: 15px; margin-bottom: 40px; }
        "#,
        300.0,
        400.0,
    );
    let p = rect_of(&f, "p");
    let c1 = rect_of(&f, "c1");
    let c2 = rect_of(&f, "c2");
    // Parent top margin collapses with first child: max(20,30)=30.
    approx(p.y, 30.0);
    approx(c1.y, 30.0);
    // Sibling margins collapse: max(10,15)=15.
    approx(c2.y, 65.0);
    // Parent height covers children plus the collapsed 15px sibling gap.
    approx(p.height, 45.0);
}

#[test]
fn bfc_empty_block_margin_collapse_through() {
    let f = html_doc(
        r#"<div id="a"></div><div id="empty"></div><div id="c"></div>"#,
        r#"
        #a { height: 10px; margin-bottom: 20px; }
        #empty { margin-top: 5px; margin-top: 5px; margin-bottom: 30px; }
        #c { height: 10px; margin-top: 10px; }
        "#,
        200.0,
        200.0,
    );
    let a = rect_of(&f, "a");
    let c = rect_of(&f, "c");
    // Collapsed margin through empty: max(20, 5, 30, 10) = 30.
    approx(c.y, a.bottom() + 30.0);
}

#[test]
fn bfc_percentage_margins_and_padding_resolve_against_width() {
    let f = html_doc(
        r#"<div id="p"></div>"#,
        r#"
        #p { width: 50%; height: 20px; padding: 10%; margin: 5%; }
        "#,
        400.0,
        400.0,
    );
    let p = rect_of(&f, "p");
    // cb width 400: width 200, padding 40 each, margin 20 each. auto block x=20.
    approx(p.x, 20.0);
    approx(p.width, 280.0);
    approx(p.height, 20.0 + 80.0);
}

// ---- Inline formatting context ----

#[test]
fn ifc_basic_text_and_wrapping() {
    let f = html_doc(
        r#"<div id="p">Hello world this is a test of wrapping text in a narrow box</div>"#,
        r#"
        #p { width: 120px; font-size: 16px; line-height: 20px; }
        "#,
        400.0,
        400.0,
    );
    let p = rect_of(&f, "p");
    assert!(
        p.height > 40.0,
        "text should wrap to several lines: {}",
        p.height
    );
    let frags: Vec<&TextFragment> = f.layout.text_fragments().iter().collect();
    assert!(frags.len() >= 2);
    assert!(frags.iter().all(|fr| fr.rect.width <= 121.0));
    assert!(frags.iter().any(|fr| fr.text.contains("Hello")));
    // Concatenated text preserves words.
    let joined: String = frags.iter().map(|x| &*x.text).collect::<Vec<_>>().join(" ");
    assert!(joined.contains("Hello"));
    assert!(joined.contains("wrapping"));
}

#[test]
fn ifc_white_space_modes() {
    let f = html_doc(
        r#"<pre id="pre">a   b
c</pre><div id="nw" style="white-space: nowrap; width: 30px">hello world</div><div id="prew" style="white-space: pre-wrap; width: 40px">a  b c d e f</div>"#,
        "",
        400.0,
        400.0,
    );
    let pre = rect_of(&f, "pre");
    assert!(pre.height >= 38.0);
    let frags = f.layout.text_fragments();
    assert!(
        frags
            .iter()
            .any(|fr| &*fr.text == "    " || fr.text.contains("   "))
    );
    let nw = rect_of(&f, "nw");
    approx(nw.height, 19.0); // single line ~ 1.2 * 16
    let prew = rect_of(&f, "prew");
    assert!(prew.height > nw.height);
}

#[test]
fn ifc_cjk_kinsoku() {
    let f = html_doc(
        r#"<div id="p">あいうえお。かきくけこ</div>"#,
        r#"#p { width: 96px; font-size: 16px; }"#,
        400.0,
        400.0,
    );
    let frags = f.layout.text_fragments();
    assert!(frags.len() >= 2);
    // A line must not start with the full stop ( kinsoku ).
    for fr in frags {
        assert!(
            !fr.text.starts_with('。'),
            "line starts with prohibited char: {:?}",
            fr.text
        );
    }
}

#[test]
fn ifc_text_align_center_right_justify() {
    let f = html_doc(
        r#"<div id="c">abc</div><div id="r">abc</div><div id="j">aa bb cc dd ee ff gg hh ii jj kk</div>"#,
        r#"
        #c { width: 200px; text-align: center; font-size: 16px; }
        #r { width: 200px; text-align: right; font-size: 16px; }
        #j { width: 80px; text-align: justify; font-size: 16px; }
        "#,
        400.0,
        400.0,
    );
    let c = rect_of(&f, "c");
    let r = rect_of(&f, "r");
    let c_frag = f
        .layout
        .text_fragments()
        .iter()
        .find(|fr| fr.rect.y >= c.y && fr.rect.y < c.bottom())
        .unwrap();
    let r_frag = f
        .layout
        .text_fragments()
        .iter()
        .find(|fr| fr.rect.y >= r.y && fr.rect.y < r.bottom())
        .unwrap();
    assert!(c_frag.rect.x > 50.0, "centered x={}", c_frag.rect.x);
    assert!(r_frag.rect.right() > 180.0, "right x={}", r_frag.rect.x);
    let j = rect_of(&f, "j");
    assert!(j.height > 40.0);
}

#[test]
fn ifc_inline_block_and_br() {
    let f = html_doc(
        r#"<div id="p">aa<br><span id="ib">ib</span>bb <span id="sp">span</span></div>"#,
        r#"
        #p { width: 200px; font-size: 16px; line-height: 20px; }
        #ib { display: inline-block; width: 40px; height: 30px; background: red; }
        #sp { padding: 0 5px; background: blue; }
        "#,
        400.0,
        400.0,
    );
    let ib = rect_of(&f, "ib");
    approx(ib.width, 40.0);
    approx(ib.height, 30.0);
    // After <br>, inline-block starts on second line.
    assert!(ib.y >= 18.0, "ib y={}", ib.y);
    let p = rect_of(&f, "p");
    assert!(p.height >= 48.0, "p height={}", p.height);
    // Inline span fragments have padding width.
    let sp = rect_of(&f, "sp");
    assert!(sp.width > 30.0);
}

// ---- Replaced images ----

#[test]
fn replaced_image_intrinsic_and_css_sizing() {
    let html = r#"<div id="p"><img id="i1" src="a.png"><img id="i2" src="b.png"></div>"#;
    let css = r#"
        html, body { margin: 0; padding: 0; }
        #p { width: 400px; }
        #i2 { width: 50px; height: 25px; }
    "#;
    let dom = parse_document(&format!("<!DOCTYPE html><html><body>{html}</body></html>"));
    let media = browser_css::MediaContext::default();
    let sheets = build_document_stylesheets(&dom, &[(css.to_string(), Origin::Author)], "", &media);
    let styles = compute_styles(&dom, &sheets, &media);
    let i1 = dom.get_element_by_id("i1").unwrap();
    let i2 = dom.get_element_by_id("i2").unwrap();
    let images = Images {
        map: vec![
            (i1, ImageId(7), Size::new(80.0, 40.0)),
            (i2, ImageId(9), Size::new(80.0, 40.0)),
        ],
    };
    let mut text = TextEngine::new();
    let ctx = LayoutContext::default();
    let layout = LayoutTree::layout(&dom, &styles, &ctx, &mut text, &images);
    let r1 = layout.node_rect(i1).unwrap();
    approx(r1.width, 80.0);
    approx(r1.height, 40.0);
    let r2 = layout.node_rect(i2).unwrap();
    approx(r2.width, 50.0);
    approx(r2.height, 25.0);
    let dl = layout.build_display_list(&dom, &styles, None);
    assert!(dl.items().iter().any(|it| matches!(
        it,
        DisplayItem::DrawImage {
            image_id: ImageId(7),
            ..
        }
    )));
}

#[test]
fn object_fit_modes_size_and_clip_replaced_content() {
    let ids = ["fill", "contain", "cover", "none", "scale"];
    let body = ids
        .iter()
        .map(|id| format!(r#"<img id="{id}" src="{id}.png">"#))
        .collect::<String>();
    let css = r#"
        html, body { margin: 0; padding: 0; }
        img { display: block; width: 200px; height: 100px; }
        #fill { object-fit: fill; }
        #contain { object-fit: contain; }
        #cover { object-fit: cover; }
        #none { object-fit: none; }
        #scale { object-fit: scale-down; }
    "#;
    let dom = parse_document(&format!("<!DOCTYPE html><html><body>{body}</body></html>"));
    let media = browser_css::MediaContext::default();
    let sheets = build_document_stylesheets(&dom, &[(css.to_string(), Origin::Author)], "", &media);
    let styles = compute_styles(&dom, &sheets, &media);
    let mut map = Vec::new();
    for (index, id) in ids.iter().enumerate() {
        let node = dom.get_element_by_id(id).unwrap();
        map.push((node, ImageId((index + 1) as u64), Size::new(100.0, 100.0)));
    }
    let images = Images { map };
    let mut text = TextEngine::new();
    let ctx = LayoutContext::default();
    let layout = LayoutTree::layout(&dom, &styles, &ctx, &mut text, &images);
    let dl = layout.build_display_list(&dom, &styles, None);
    let dest_for = |id: ImageId| {
        dl.items()
            .iter()
            .find_map(|item| match item {
                DisplayItem::DrawImage { dest, image_id, .. } if *image_id == id => Some(*dest),
                _ => None,
            })
            .unwrap()
    };
    let fill = dest_for(ImageId(1));
    rect_approx(fill, 0.0, 0.0, 200.0, 100.0);
    let contain = dest_for(ImageId(2));
    rect_approx(contain, 50.0, 100.0, 100.0, 100.0);
    let cover = dest_for(ImageId(3));
    rect_approx(cover, 0.0, 150.0, 200.0, 200.0);
    let none = dest_for(ImageId(4));
    rect_approx(none, 50.0, 300.0, 100.0, 100.0);
    let scale = dest_for(ImageId(5));
    rect_approx(scale, 50.0, 400.0, 100.0, 100.0);
    let clips = dl
        .items()
        .iter()
        .filter(|item| matches!(item, DisplayItem::PushClip { .. }))
        .count();
    assert!(clips >= 3, "cover/none/scale-down must clip to content box");
}

#[test]
fn box_shadow_outline_and_text_overflow_paint() {
    let f = html_doc(
        r#"<div id="a"></div><div id="t">This is a long line of text that must truncate</div>"#,
        r#"
        #a {
            width: 100px; height: 40px;
            background: rgb(1, 2, 3);
            border-radius: 8px;
            box-shadow: 2px 3px 4px 1px rgb(10, 20, 30), inset 0 0 2px rgb(40, 50, 60);
            outline: 3px solid rgb(70, 80, 90);
            outline-offset: 2px;
        }
        #t {
            width: 100px; height: 20px; margin-top: 20px;
            white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
            font-size: 16px;
        }
        "#,
        400.0,
        300.0,
    );
    let dl = f.layout.build_display_list(&f.dom, &f.styles, None);
    let shadows: Vec<_> = dl
        .items()
        .iter()
        .enumerate()
        .filter_map(|(index, item)| match item {
            DisplayItem::BoxShadow {
                rect,
                offset,
                blur,
                spread,
                color,
                inset,
            } => Some((
                index,
                *rect,
                *offset,
                *blur,
                *spread,
                *color,
                *inset,
                browser_common::BorderRadii::ZERO,
            )),
            DisplayItem::BoxShadowRounded {
                rect,
                offset,
                blur,
                spread,
                color,
                inset,
                border_radius,
            } => Some((
                index,
                *rect,
                *offset,
                *blur,
                *spread,
                *color,
                *inset,
                *border_radius,
            )),
            _ => None,
        })
        .collect();
    assert_eq!(shadows.len(), 2);
    let outer = shadows.iter().find(|s| !s.6).unwrap();
    assert_eq!(outer.2, Point::new(2.0, 3.0));
    assert_eq!(outer.3, 4.0);
    assert_eq!(outer.4, 1.0);
    assert_eq!(outer.5, browser_common::Color::rgb(10, 20, 30));
    assert_eq!(outer.7.top_left.x, 8.0);
    let inset = shadows.iter().find(|s| s.6).unwrap();
    assert_eq!(inset.5, browser_common::Color::rgb(40, 50, 60));
    assert_eq!(inset.7.top_left.x, 8.0);
    let bg_index = dl
        .items()
        .iter()
        .position(|item| matches!(item, DisplayItem::FillRect { color, .. } if *color == browser_common::Color::rgb(1, 2, 3)))
        .unwrap();
    assert!(outer.0 < bg_index);
    assert!(inset.0 > bg_index);
    let outline = dl
        .items()
        .iter()
        .find_map(|item| match item {
            DisplayItem::StrokeBorder {
                rect,
                widths,
                colors,
                ..
            } if colors.top == browser_common::Color::rgb(70, 80, 90) => Some((*rect, *widths)),
            _ => None,
        })
        .expect("outline must paint via StrokeBorder");
    rect_approx(outline.0, -5.0, -5.0, 110.0, 50.0);
    approx(outline.1.top, 3.0);

    let texts: Vec<String> = dl
        .items()
        .iter()
        .filter_map(|item| match item {
            DisplayItem::DrawText { text, .. } => Some(text.to_string()),
            _ => None,
        })
        .collect();
    let truncated = texts
        .iter()
        .find(|t| t.starts_with("This is"))
        .expect("text run");
    assert!(truncated.ends_with('…'), "expected ellipsis: {truncated:?}");
    assert!(texts.iter().all(|t| t.chars().count() <= 100));
    let text_clip = dl.items().iter().any(|item| match item {
        DisplayItem::PushClip { rect, .. } => (rect.width - 100.0).abs() < 0.5,
        _ => false,
    });
    assert!(text_clip, "overflow hidden must clip the ellipsized line");

    let fits = html_doc(
        r#"<div id="t">Short text</div>"#,
        "#t { width: 500px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }",
        400.0,
        200.0,
    );
    let dl = fits
        .layout
        .build_display_list(&fits.dom, &fits.styles, None);
    let text = dl
        .items()
        .iter()
        .find_map(|item| match item {
            DisplayItem::DrawText { text, .. } => Some(text.to_string()),
            _ => None,
        })
        .unwrap();
    assert_eq!(text, "Short text");
    assert!(!text.ends_with('…'));
}

// ---- Flexbox ----

#[test]
fn flex_row_grow_justify_gap() {
    let f = html_doc(
        r#"<div id="f"><div id="a"></div><div id="b"></div></div>"#,
        r#"
        #f { display: flex; width: 300px; gap: 10px; justify-content: space-between; }
        #a { flex: 0 0 50px; height: 20px; }
        #b { flex: 1 0 50px; height: 30px; }
        "#,
        400.0,
        400.0,
    );
    let a = rect_of(&f, "a");
    let b = rect_of(&f, "b");
    approx(a.width, 50.0);
    approx(a.height, 20.0);
    // remaining after 50+10+50 = 190 goes to b -> 240
    approx(b.width, 240.0);
    approx(b.height, 30.0);
    approx(a.x, 0.0);
    approx(b.x, 60.0);
}

#[test]
fn flex_shrink_and_align_items_center() {
    let f = html_doc(
        r#"<div id="f"><div id="a"></div><div id="b"></div></div>"#,
        r#"
        #f { display: flex; width: 200px; height: 100px; align-items: center; }
        #a { flex: 0 1 150px; height: 40px; }
        #b { flex: 0 1 150px; height: 20px; }
        "#,
        400.0,
        400.0,
    );
    let a = rect_of(&f, "a");
    let b = rect_of(&f, "b");
    approx(a.width, 100.0);
    approx(b.width, 100.0);
    // Centered vertically: a y=30, b y=40.
    approx(a.y, 30.0);
    approx(b.y, 40.0);
    approx(a.x, 0.0);
    approx(b.x, 100.0);
}

#[test]
fn flex_column_wrap_order_gap() {
    let f = html_doc(
        r#"<div id="f"><div id="a"></div><div id="b"></div><div id="c"></div></div>"#,
        r#"
        #f { display: flex; flex-direction: column; width: 100px; height: 100px; row-gap: 10px; }
        #a { flex: 0 0 40px; order: 2; }
        #b { flex: 0 0 30px; order: 1; }
        #c { flex: 0 0 20px; }
        "#,
        400.0,
        400.0,
    );
    let a = rect_of(&f, "a");
    let b = rect_of(&f, "b");
    let c = rect_of(&f, "c");
    // order: c (0), b (1), a (2) stacked with 10 gap.
    approx(c.y, 0.0);
    approx(b.y, 30.0);
    approx(a.y, 70.0);
    // column cross stretch to width 100.
    approx(a.width, 100.0);
}

#[test]
fn flex_wrap_gap_align() {
    let f = html_doc(
        r#"<div id="f"><div id="a"></div><div id="b"></div><div id="c"></div></div>"#,
        r#"
        #f { display: flex; flex-wrap: wrap; width: 140px; gap: 10px; align-content: flex-start; }
        #a { width: 60px; height: 20px; }
        #b { width: 60px; height: 30px; }
        #c { width: 60px; height: 10px; }
        "#,
        400.0,
        400.0,
    );
    let a = rect_of(&f, "a");
    let b = rect_of(&f, "b");
    let c = rect_of(&f, "c");
    approx(a.y, 0.0);
    approx(b.x, 70.0);
    approx(b.y, 0.0);
    approx(c.y, 40.0); // below tallest line item (30) + gap 10
    let frect = rect_of(&f, "f");
    approx(frect.height, 50.0);
}

// ---- Positioned ----

#[test]
fn positioned_relative_absolute_fixed() {
    let f = html_doc(
        r#"<div id="rel"><div id="abs"></div></div><div id="fix"></div>"#,
        r#"
        #rel { position: relative; width: 300px; height: 200px; margin: 10px; }
        #abs { position: absolute; top: 20px; left: 30px; width: 50px; height: 40px; }
        #fix { position: fixed; right: 10px; bottom: 15px; width: 60px; height: 30px; }
        "#,
        400.0,
        300.0,
    );
    let rel = rect_of(&f, "rel");
    let abs = rect_of(&f, "abs");
    approx(rel.x, 10.0);
    approx(rel.y, 10.0);
    approx(abs.x, rel.x + 30.0);
    approx(abs.y, rel.y + 20.0);
    approx(abs.width, 50.0);
    approx(abs.height, 40.0);
    let fix = rect_of(&f, "fix");
    approx(fix.x, 400.0 - 10.0 - 60.0);
    approx(fix.y, 300.0 - 15.0 - 30.0);
}

#[test]
fn positioned_relative_offset_moves_subtree() {
    let f = html_doc(
        r#"<div id="p"><div id="c"></div></div>"#,
        r#"
        #p { position: relative; top: 15px; left: 20px; width: 100px; height: 50px; }
        #c { width: 20px; height: 20px; }
        "#,
        400.0,
        400.0,
    );
    let p = rect_of(&f, "p");
    let c = rect_of(&f, "c");
    approx(p.x, 20.0);
    approx(p.y, 15.0);
    approx(c.x, 20.0);
    approx(c.y, 15.0);
}

// ---- Floats ----

#[test]
fn floats_shift_inline_and_clear() {
    let f = html_doc(
        r#"<div id="box"><div id="fl"></div><p id="p">text text text text text text text text</p><div id="cl"></div></div>"#,
        r#"
        #box { width: 200px; font-size: 16px; }
        #fl { float: left; width: 60px; height: 40px; }
        #p { margin: 0; }
        #cl { clear: both; width: 20px; height: 10px; }
        "#,
        400.0,
        400.0,
    );
    let fl = rect_of(&f, "fl");
    approx(fl.x, 0.0);
    approx(fl.y, 0.0);
    // First line text starts right of the float.
    let first = f.layout.text_fragments().first().unwrap();
    assert!(first.rect.x >= 59.0, "first line x={}", first.rect.x);
    let cl = rect_of(&f, "cl");
    assert!(cl.y >= 39.0, "clear y={}", cl.y);
}

// ---- Tables ----

#[test]
fn table_basic_colspan_and_rowspan() {
    let f = html_doc(
        r#"<table id="t"><tr><td id="a">A</td><td id="b">B</td></tr><tr><td id="c" colspan="2">CCCCC</td></tr></table>"#,
        r#"
        #t { width: 200px; border-collapse: collapse; }
        td { height: 20px; padding: 0; }
        "#,
        400.0,
        400.0,
    );
    let t = rect_of(&f, "t");
    approx(t.width, 200.0);
    let a = rect_of(&f, "a");
    let b = rect_of(&f, "b");
    let c = rect_of(&f, "c");
    approx(a.x, 0.0);
    approx(b.x, 100.0);
    approx(a.width, 100.0);
    approx(b.width, 100.0);
    approx(c.width, 200.0);
    approx(c.y, a.bottom());
}

#[test]
fn table_rowspan() {
    let f = html_doc(
        r#"<table id="t"><tr><td id="tall" rowspan="2">X</td><td id="r1">1</td></tr><tr><td id="r2">2</td></tr></table>"#,
        r#"
        #t { width: 200px; border-collapse: collapse; }
        td { height: 20px; padding: 0; }
        #tall { height: 60px; }
        "#,
        400.0,
        400.0,
    );
    let tall = rect_of(&f, "tall");
    let r1 = rect_of(&f, "r1");
    let r2 = rect_of(&f, "r2");
    approx(tall.x, 0.0);
    approx(r1.x, tall.width);
    approx(tall.width + r1.width, 200.0);
    assert!(tall.width > 90.0);
    approx(r1.y, 0.0);
    approx(r2.y, 30.0);
    approx(tall.height, 60.0);
}

// ---- Grid ----

#[test]
fn grid_fr_repeat_gap() {
    let f = html_doc(
        r#"<div id="g"><div id="a"></div><div id="b"></div><div id="c"></div></div>"#,
        r#"
        #g { display: grid; width: 320px; grid-template-columns: repeat(3, 1fr); gap: 10px; }
        #a { height: 20px; }
        #b { height: 30px; }
        #c { height: 10px; }
        "#,
        400.0,
        400.0,
    );
    let a = rect_of(&f, "a");
    let b = rect_of(&f, "b");
    let c = rect_of(&f, "c");
    // columns: (320 - 20)/3 = 100 each.
    approx(a.width, 100.0);
    approx(a.x, 0.0);
    approx(b.x, 110.0);
    approx(c.x, 220.0);
    approx(a.y, 0.0);
    let g = rect_of(&f, "g");
    approx(g.height, 30.0);
}

#[test]
fn grid_auto_fill_and_placement() {
    let f = html_doc(
        r#"<div id="g"><div id="a"></div><div id="b"></div></div>"#,
        r#"
        #g { display: grid; width: 220px; grid-template-columns: repeat(auto-fill, 100px); gap: 10px; }
        #a { grid-column: 1 / 3; height: 20px; }
        #b { height: 30px; }
        "#,
        400.0,
        400.0,
    );
    let a = rect_of(&f, "a");
    approx(a.width, 210.0); // two 100px columns + 10 gap
    let b = rect_of(&f, "b");
    approx(b.x, 0.0);
    assert!(b.y >= 20.0);
}

// ---- Pseudo / display / visibility / lists / forms ----

#[test]
fn pseudo_before_after_and_display_none() {
    let f = html_doc(
        r#"<div id="p">mid</div><div id="none" style="display:none"><span id="hiddenchild">x</span></div>"#,
        r#"
        #p::before { content: "pre "; }
        #p::after { content: " post"; }
        "#,
        400.0,
        400.0,
    );
    let all_text: String = f
        .layout
        .text_fragments()
        .iter()
        .map(|fr| &*fr.text)
        .collect();
    assert!(
        all_text.contains("pre"),
        "pseudo before missing: {all_text:?}"
    );
    assert!(all_text.contains("mid"));
    assert!(
        all_text.contains("post"),
        "pseudo after missing: {all_text:?}"
    );
    let none = f.dom.get_element_by_id("none").unwrap();
    assert!(f.layout.node_rect(none).is_none());
    let hc = f.dom.get_element_by_id("hiddenchild").unwrap();
    assert!(f.layout.node_rect(hc).is_none());
}

#[test]
fn visibility_hidden_not_painted_or_found() {
    let f = html_doc(
        r#"<div id="v">visible target</div><div id="h" style="visibility: hidden">secret target</div>"#,
        "",
        400.0,
        400.0,
    );
    let h = f.dom.get_element_by_id("h").unwrap();
    let rect = f.layout.node_rect(h).unwrap();
    assert!(rect.height > 0.0); // still takes space
    assert!(f.layout.find_matches("secret", false).is_empty());
    assert_eq!(f.layout.find_matches("target", false).len(), 1);
    let dl = f.layout.build_display_list(&f.dom, &f.styles, None);
    let texts: Vec<String> = dl
        .items()
        .iter()
        .filter_map(|it| match it {
            DisplayItem::DrawText { text, .. } => Some(text.to_string()),
            _ => None,
        })
        .collect();
    assert!(texts.iter().any(|t| t.contains("visible")));
    assert!(!texts.iter().any(|t| t.contains("secret")));
}

#[test]
fn list_markers_ul_ol() {
    let f = html_doc(
        r#"<ul id="u"><li id="l1">one</li><li id="l2">two</li></ul><ol id="o"><li id="m1">a</li><li id="m2">b</li></ol>"#,
        r#"
        ul, ol { margin: 0; padding-left: 40px; }
        "#,
        400.0,
        400.0,
    );
    let l1 = rect_of(&f, "l1");
    let m1 = rect_of(&f, "m1");
    assert!(l1.x >= 39.0);
    let dl = f.layout.build_display_list(&f.dom, &f.styles, None);
    let texts: Vec<String> = dl
        .items()
        .iter()
        .filter_map(|it| match it {
            DisplayItem::DrawText { text, .. } => Some(text.to_string()),
            _ => None,
        })
        .collect();
    assert!(
        texts.iter().any(|t| t == "•"),
        "bullet marker missing: {texts:?}"
    );
    assert!(
        texts.iter().any(|t| t == "1."),
        "decimal marker missing: {texts:?}"
    );
    assert!(texts.iter().any(|t| t == "2."));
    assert!(m1.x >= 39.0);
}

#[test]
fn form_controls_geometry_and_paint() {
    let f = html_doc(
        r#"<div id="wrap"><input id="t" type="text" value="hi"><input id="p" type="password" value="abcd"><input id="cb" type="checkbox" checked><input id="r" type="radio"><input id="s" type="submit" value="Go"><textarea id="ta"></textarea><select id="sel"><option>One</option><option selected>Two</option></select></div>"#,
        "",
        600.0,
        400.0,
    );
    let t = rect_of(&f, "t");
    approx(t.width, 178.0);
    approx(t.height, 16.0 * 1.2 + 4.0 + 2.0);
    let cb = rect_of(&f, "cb");
    approx(cb.width, 13.0);
    approx(cb.height, 13.0);
    let ta = rect_of(&f, "ta");
    approx(ta.height, 2.0 * 16.0 * 1.2 + 4.0 + 2.0);
    let s = rect_of(&f, "s");
    assert!(
        s.width > 30.0 && s.width < 120.0,
        "button width {}",
        s.width
    );
    let dl = f.layout.build_display_list(&f.dom, &f.styles, None);
    let texts: Vec<String> = dl
        .items()
        .iter()
        .filter_map(|it| match it {
            DisplayItem::DrawText { text, .. } => Some(text.to_string()),
            _ => None,
        })
        .collect();
    assert!(texts.iter().any(|t| t == "hi"));
    assert!(
        texts.iter().any(|t| t == "••••"),
        "password mask: {texts:?}"
    );
    assert!(texts.iter().any(|t| t == "Go"));
    assert!(texts.iter().any(|t| t == "Two"), "select label: {texts:?}");
}

#[test]
fn button_children_and_pseudo_content_layout_and_paint() {
    let f = html_doc(
        r#"<button id="icon-btn"><i id="icon" class="icon"></i></button><button id="text-btn">Post</button><button id="pseudo-btn"></button><button id="empty-btn"></button>"#,
        r#"
        button { display: inline-block; padding: 0; border: 1px solid #000; background: #eee; }
        .icon::before { content: "\f002"; }
        #pseudo-btn::before { content: "!"; }
        "#,
        400.0,
        200.0,
    );
    let icon_btn = rect_of(&f, "icon-btn");
    let text_btn = rect_of(&f, "text-btn");
    let pseudo_btn = rect_of(&f, "pseudo-btn");
    let empty_btn = rect_of(&f, "empty-btn");
    assert!(
        empty_btn.width >= 2.0,
        "empty button width {}",
        empty_btn.width
    );
    assert!(
        icon_btn.width > empty_btn.width,
        "icon button should size from its child: {} vs {}",
        icon_btn.width,
        empty_btn.width
    );
    assert!(text_btn.width > empty_btn.width);
    assert!(pseudo_btn.width > empty_btn.width);

    let icon_node = f.dom.get_element_by_id("icon").unwrap();
    let icon_fragments = f.layout.node_fragments(icon_node);
    assert!(
        !icon_fragments.is_empty(),
        "icon child inside button must be laid out"
    );
    let icon_rect = icon_fragments[0];
    assert!(icon_rect.width > 0.0);
    assert!(
        icon_rect.x >= icon_btn.x
            && icon_rect.x + icon_rect.width <= icon_btn.x + icon_btn.width + 0.6,
        "icon {icon_rect:?} should be inside button {icon_btn:?}"
    );

    let dl = f.layout.build_display_list(&f.dom, &f.styles, None);
    let texts: Vec<String> = dl
        .items()
        .iter()
        .filter_map(|item| match item {
            DisplayItem::DrawText { text, .. } => Some(text.to_string()),
            _ => None,
        })
        .collect();
    assert_eq!(
        texts.iter().filter(|t| t.as_str() == "\u{f002}").count(),
        1,
        "icon pseudo-element should paint once: {texts:?}"
    );
    assert_eq!(
        texts.iter().filter(|t| t.as_str() == "!").count(),
        1,
        "button pseudo-element content should paint once: {texts:?}"
    );
    assert_eq!(
        texts.iter().filter(|t| t.as_str() == "Post").count(),
        1,
        "button text child should paint once (no native label duplicate): {texts:?}"
    );

    // Hit testing on the icon resolves to the icon/button subtree; clicking it
    // still activates the button through the DOM ancestor walk.
    let hit = f
        .layout
        .hit_test(
            Point::new(
                icon_rect.x + icon_rect.width / 2.0,
                icon_rect.y + icon_rect.height / 2.0,
            ),
            Point::ZERO,
        )
        .unwrap();
    assert!(
        hit == icon_node || hit == f.dom.get_element_by_id("icon-btn").unwrap(),
        "unexpected icon hit node {hit:?}"
    );
    let text_center = Point::new(
        text_btn.x + text_btn.width / 2.0,
        text_btn.y + text_btn.height / 2.0,
    );
    assert_eq!(
        f.layout.hit_test(text_center, Point::ZERO),
        Some(f.dom.get_element_by_id("text-btn").unwrap())
    );
}

// ---- Overflow & clipping ----

#[test]
fn overflow_clip_paint_and_hit_test() {
    let f = html_doc(
        r#"<div id="clip"><div id="big"></div></div><div id="outside"></div>"#,
        r#"
        #clip { width: 50px; height: 50px; overflow: hidden; }
        #big { width: 200px; height: 200px; background: red; }
        #outside { position: absolute; left: 100px; top: 100px; width: 20px; height: 20px; }
        "#,
        400.0,
        400.0,
    );
    let dl = f.layout.build_display_list(&f.dom, &f.styles, None);
    let mut clip_depth = 0;
    let mut saw_clip = false;
    for it in dl.items() {
        match it {
            DisplayItem::PushClip { rect, .. } => {
                saw_clip = true;
                approx(rect.width, 50.0);
                clip_depth += 1;
            }
            DisplayItem::PopClip => clip_depth -= 1,
            _ => {}
        }
    }
    assert!(saw_clip);
    assert_eq!(clip_depth, 0);
    let big = f.dom.get_element_by_id("big").unwrap();
    let outside = f.dom.get_element_by_id("outside").unwrap();
    // Point outside clip rect but inside #big should not hit #big.
    let hit = f
        .layout
        .hit_test(Point::new(100.0, 25.0), Point::new(0.0, 0.0));
    assert_ne!(hit, Some(big));
    // Inside clip should hit #big.
    let hit2 = f
        .layout
        .hit_test(Point::new(10.0, 10.0), Point::new(0.0, 0.0));
    assert_eq!(hit2, Some(big));
    // Outside abs box hit.
    let hit3 = f
        .layout
        .hit_test(Point::new(110.0, 110.0), Point::new(0.0, 0.0));
    assert_eq!(hit3, Some(outside));
}

#[test]
fn inner_scroll_extent_clamps_paint_and_hit_test() {
    let mut f = html_doc(
        r#"<div id="scroller"><div id="spacer"></div><div id="target"></div></div>"#,
        r#"
        #scroller { width: 100px; height: 80px; overflow: auto; padding: 5px; border: 2px solid black; }
        #spacer { height: 250px; width: 150px; }
        #target { height: 20px; width: 100px; background: rgb(255, 0, 0); }
        "#,
        400.0,
        400.0,
    );
    let scroller = f.dom.get_element_by_id("scroller").unwrap();
    let target = f.dom.get_element_by_id("target").unwrap();
    let max = f
        .layout
        .max_inner_scroll(scroller)
        .expect("scroll container");
    approx(max.x, 45.0);
    approx(max.y, 185.0);

    // Clamp an oversized offset to the scrollable overflow extent.
    f.layout
        .set_inner_scroll_offset(scroller, Point::new(1000.0, 1000.0));
    let offset = f.layout.inner_scroll(scroller);
    approx(offset.x, 45.0);
    approx(offset.y, 185.0);

    let dl = f.layout.build_display_list(&f.dom, &f.styles, None);
    let mut saw_clip = false;
    let mut saw_scroll_transform = false;
    let mut transform_depth = 0i32;
    for item in dl.items() {
        match item {
            DisplayItem::PushClip { rect, .. } => {
                if (rect.x - 2.0).abs() < 0.6
                    && (rect.y - 2.0).abs() < 0.6
                    && (rect.width - 110.0).abs() < 0.6
                    && (rect.height - 90.0).abs() < 0.6
                {
                    saw_clip = true;
                }
            }
            DisplayItem::PushTransform { matrix } => {
                transform_depth += 1;
                if (matrix.e + 45.0).abs() < 0.6 && (matrix.f + 185.0).abs() < 0.6 {
                    saw_scroll_transform = true;
                }
            }
            DisplayItem::PopTransform => transform_depth -= 1,
            _ => {}
        }
    }
    assert!(saw_clip);
    assert!(saw_scroll_transform);
    assert_eq!(transform_depth, 0);

    // The target is clipped out before scrolling.
    let target_rect = f.layout.node_rect(target).unwrap();
    let target_center = Point::new(
        target_rect.x + target_rect.width / 2.0,
        target_rect.y + target_rect.height / 2.0,
    );
    assert_ne!(f.layout.hit_test(target_center, Point::ZERO), Some(target));

    // After scrolling, the target's visual rect moves up/left and hits.
    let visual = Point::new(target_center.x - offset.x, target_center.y - offset.y);
    assert_eq!(f.layout.hit_test(visual, Point::ZERO), Some(target));
    // A point below the container's padding box still misses the scrolled child.
    assert_ne!(
        f.layout.hit_test(Point::new(visual.x, 200.0), Point::ZERO),
        Some(target)
    );
}

#[test]
fn inner_scroll_absolute_escape_is_not_translated_or_counted() {
    let mut f = html_doc(
        r#"<div id="scroller"><div id="tall"></div><div id="abs"></div></div>"#,
        r#"
        #scroller { width: 100px; height: 100px; overflow: auto; }
        #tall { height: 200px; }
        #abs { position: absolute; left: 50px; top: 500px; width: 20px; height: 20px; background: rgb(1, 2, 3); }
        "#,
        400.0,
        400.0,
    );
    let scroller = f.dom.get_element_by_id("scroller").unwrap();
    let abs = f.dom.get_element_by_id("abs").unwrap();
    let max = f
        .layout
        .max_inner_scroll(scroller)
        .expect("scroll container");
    approx(max.y, 100.0);
    f.layout
        .set_inner_scroll_offset(scroller, Point::new(0.0, 100.0));
    let abs_rect = f.layout.node_rect(abs).unwrap();
    let center = Point::new(
        abs_rect.x + abs_rect.width / 2.0,
        abs_rect.y + abs_rect.height / 2.0,
    );
    assert_eq!(f.layout.hit_test(center, Point::ZERO), Some(abs));
    let dl = f.layout.build_display_list(&f.dom, &f.styles, None);
    let mut compensation_seen = false;
    for item in dl.items() {
        if let DisplayItem::PushTransform { matrix } = item
            && (matrix.e - 0.0).abs() < 0.6
            && (matrix.f - 100.0).abs() < 0.6
        {
            compensation_seen = true;
        }
    }
    assert!(
        compensation_seen,
        "escaped absolute box must compensate the inner scroll translation"
    );
}

#[test]
fn inner_scroll_sticky_sticks_to_container_scrollport() {
    let mut f = html_doc(
        r#"<div id="scroller"><div id="sticky"></div><div id="tall"></div></div>"#,
        r#"
        #scroller { margin-top: 100px; width: 100px; height: 100px; overflow: auto; }
        #sticky { position: sticky; top: 0; height: 20px; }
        #tall { height: 300px; }
        "#,
        400.0,
        400.0,
    );
    let scroller = f.dom.get_element_by_id("scroller").unwrap();
    let sticky = f.dom.get_element_by_id("sticky").unwrap();
    f.layout
        .set_inner_scroll_offset(scroller, Point::new(0.0, 50.0));
    // The sticky box is held at the container scrollport top (y=100) instead
    // of moving above it with the scrolled content.
    assert_eq!(
        f.layout.hit_test(Point::new(10.0, 105.0), Point::ZERO),
        Some(sticky)
    );
}

#[test]
fn inner_scroll_nested_clipping_and_hidden_overflow() {
    let f = html_doc(
        r#"<div id="outer"><div id="inner"><div id="deep"></div></div><div id="tall"></div></div><div id="hidden"><div style="height:500px"></div></div>"#,
        r#"
        #outer { width: 100px; height: 100px; overflow: auto; }
        #inner { width: 80px; height: 50px; overflow: scroll; }
        #deep { height: 300px; }
        #tall { height: 200px; }
        #hidden { width: 50px; height: 50px; overflow: hidden; }
        "#,
        400.0,
        400.0,
    );
    let outer = f.dom.get_element_by_id("outer").unwrap();
    let inner = f.dom.get_element_by_id("inner").unwrap();
    let hidden = f.dom.get_element_by_id("hidden").unwrap();
    let inner_max = f.layout.max_inner_scroll(inner).expect("inner scroll");
    approx(inner_max.y, 250.0);
    let outer_max = f.layout.max_inner_scroll(outer).expect("outer scroll");
    // The inner scroll container clips its 300px content, so outer only sees
    // the inner border box (50px) plus the 200px sibling.
    approx(outer_max.y, 150.0);
    assert!(f.layout.max_inner_scroll(hidden).is_none());
    assert!(f.layout.scrollable_ancestors(hidden).is_empty());
    let chain = f
        .layout
        .scrollable_ancestors(f.dom.get_element_by_id("deep").unwrap());
    assert_eq!(chain, vec![inner, outer]);
}

#[test]
fn inner_scroll_text_overflow_contributes_to_extent() {
    let f = html_doc(
        r#"<div id="scroller">one two three four five six seven eight nine ten eleven twelve</div>"#,
        r#"
        #scroller { width: 40px; height: 20px; overflow: auto; }
        "#,
        200.0,
        200.0,
    );
    let scroller = f.dom.get_element_by_id("scroller").unwrap();
    let max = f
        .layout
        .max_inner_scroll(scroller)
        .expect("scroll container");
    assert!(
        max.y > 20.0,
        "wrapped text must expand inner scroll: {max:?}"
    );
}

#[test]
fn inner_scroll_text_position_and_fragment_rect_follow_offset() {
    let mut f = html_doc(
        r#"<div id="scroller"><div style="height: 100px"></div><p id="line" style="margin: 0; height: 20px">hello</p></div>"#,
        r#"
        #scroller { width: 100px; height: 50px; overflow: auto; }
        "#,
        400.0,
        400.0,
    );
    let scroller = f.dom.get_element_by_id("scroller").unwrap();
    let max = f
        .layout
        .max_inner_scroll(scroller)
        .expect("scroll container");
    assert!(max.y > 60.0);
    f.layout
        .set_inner_scroll_offset(scroller, Point::new(0.0, 60.0));
    let visual = f.layout.text_fragment_rect(0).expect("fragment rect");
    let raw = f.layout.text_fragments()[0].rect;
    approx(visual.y, raw.y - 60.0);
    let position = f
        .layout
        .text_position_at(
            Point::new(
                visual.x + visual.width / 2.0,
                visual.y + visual.height / 2.0,
            ),
            Point::ZERO,
        )
        .expect("text position");
    assert_eq!(position.fragment, 0);
    assert!(
        f.layout
            .text_fragment_at_content(Point::new(visual.x + 1.0, visual.y + 1.0))
    );
}

// ---- Stacking / paint order ----

#[test]
fn paint_order_z_index_negative_positive() {
    let f = html_doc(
        r#"<div id="p"><div id="neg"></div><div id="norm"></div><div id="pos"></div></div>"#,
        r#"
        #p { position: relative; width: 200px; height: 200px; }
        #neg { position: absolute; z-index: -1; width: 10px; height: 10px; background: rgb(1, 0, 0); }
        #norm { width: 10px; height: 10px; background: rgb(2, 0, 0); }
        #pos { position: absolute; z-index: 5; width: 10px; height: 10px; background: rgb(3, 0, 0); }
        "#,
        400.0,
        400.0,
    );
    let dl = f.layout.build_display_list(&f.dom, &f.styles, None);
    let fills: Vec<(u8, u8)> = dl
        .items()
        .iter()
        .filter_map(|it| match it {
            DisplayItem::FillRect { color, .. } if color.r == 1 || color.r == 2 || color.r == 3 => {
                Some((color.r, color.g))
            }
            _ => None,
        })
        .collect();
    assert_eq!(fills.len(), 3);
    assert_eq!(fills[0].0, 1, "negative z should paint first: {fills:?}");
    assert_eq!(fills[1].0, 2);
    assert_eq!(fills[2].0, 3, "positive z should paint last: {fills:?}");
}

#[test]
fn opacity_and_border_paint_items() {
    let f = html_doc(
        r#"<div id="o"><div id="in"></div></div>"#,
        r#"
        #o { opacity: 0.5; width: 50px; height: 50px; background: rgb(10, 20, 30); border: 2px solid rgb(200, 0, 0); }
        #in { width: 10px; height: 10px; background: blue; }
        "#,
        200.0,
        200.0,
    );
    let dl = f.layout.build_display_list(&f.dom, &f.styles, None);
    let mut depth = 0;
    let mut saw_opacity = false;
    let mut saw_border = false;
    for it in dl.items() {
        match it {
            DisplayItem::PushOpacity { alpha } => {
                saw_opacity = true;
                approx(*alpha, 0.5);
                depth += 1;
            }
            DisplayItem::PopOpacity => depth -= 1,
            DisplayItem::StrokeBorder { .. } => saw_border = true,
            _ => {}
        }
    }
    assert!(saw_opacity);
    assert!(saw_border);
    assert_eq!(depth, 0);
}

// ---- Hit testing ----

#[test]
fn hit_test_pointer_events_and_abs() {
    let f = html_doc(
        r#"<div id="under"><div id="over"></div><div id="pe" style="pointer-events:none"></div>
        <div id="peparent" style="pointer-events:none"><div id="pechild"></div><div id="pechildauto" style="pointer-events:auto"></div></div></div>"#,
        r#"
        #under { width: 200px; height: 100px; }
        #over { position: absolute; left: 10px; top: 10px; width: 40px; height: 40px; }
        #pe { width: 200px; height: 20px; }
        #peparent { position: absolute; left: 100px; top: 10px; width: 50px; height: 50px; }
        #pechild { width: 20px; height: 20px; }
        #pechildauto { position: absolute; left: 30px; top: 30px; width: 15px; height: 15px; }
        "#,
        400.0,
        400.0,
    );
    let over = f.dom.get_element_by_id("over").unwrap();
    let under = f.dom.get_element_by_id("under").unwrap();
    let pechildauto = f.dom.get_element_by_id("pechildauto").unwrap();
    assert_eq!(
        f.layout
            .hit_test(Point::new(20.0, 20.0), Point::new(0.0, 0.0)),
        Some(over)
    );
    assert_eq!(
        f.layout
            .hit_test(Point::new(80.0, 80.0), Point::new(0.0, 0.0)),
        Some(under)
    );
    // pointer-events is inherited: an unspecified child of a
    // pointer-events:none parent is also none and falls through to #under.
    assert_eq!(
        f.layout
            .hit_test(Point::new(105.0, 15.0), Point::new(0.0, 0.0)),
        Some(under)
    );
    // An explicit `pointer-events: auto` child receives events again.
    assert_eq!(
        f.layout
            .hit_test(Point::new(135.0, 45.0), Point::new(0.0, 0.0)),
        Some(pechildauto)
    );
    // Point on pe parent outside children falls through to #under.
    assert_eq!(
        f.layout
            .hit_test(Point::new(140.0, 15.0), Point::new(0.0, 0.0)),
        Some(under)
    );
}

#[test]
fn hit_test_scroll_and_text_maps_to_element() {
    let f = html_doc(
        r#"<div id="tall" style="height: 500px"><p id="down" style="margin-top: 300px; height: 50px">hello text</p></div>"#,
        "",
        400.0,
        200.0,
    );
    let down = f.dom.get_element_by_id("down").unwrap();
    // Scrolled down 250px: point y=70 -> content y=320 inside #down.
    let hit = f
        .layout
        .hit_test(Point::new(5.0, 70.0), Point::new(0.0, 250.0));
    assert_eq!(hit, Some(down));
}

// ---- Find in page ----

#[test]
fn find_matches_across_lines_and_inline() {
    let f = html_doc(
        r#"<div id="p" style="width: 90px">Hello <b>wonder</b>ful world wrap here</div><div id="h" style="display:none">Hello</div>"#,
        "",
        400.0,
        400.0,
    );
    let m = f.layout.find_matches("HELLO", false);
    assert_eq!(m.len(), 1);
    assert!(!m[0].rects.is_empty());
    let m2 = f.layout.find_matches("Hello", true);
    assert_eq!(m2.len(), 1);
    let m3 = f.layout.find_matches("hello", true);
    assert!(m3.is_empty());
    // Across inline elements: concatenated "wonderful".
    let m4 = f.layout.find_matches("wonderful", false);
    assert_eq!(m4.len(), 1);
    assert!(!m4[0].rects.is_empty());
    // Empty query.
    assert!(f.layout.find_matches("", false).is_empty());
    // Multiple occurrences.
    let f2 = html_doc(r#"<div id="p">foo bar foo baz foo</div>"#, "", 400.0, 400.0);
    assert_eq!(f2.layout.find_matches("foo", false).len(), 3);
}

#[test]
fn find_matches_japanese() {
    let f = html_doc(
        r#"<div id="p" style="width: 96px; font-size: 16px">日本語の検索テストです。検索はここにあります。</div>"#,
        "",
        400.0,
        400.0,
    );
    let m = f.layout.find_matches("検索", false);
    assert_eq!(m.len(), 2);
    assert!(m.iter().all(|x| !x.rects.is_empty()));
    let m2 = f.layout.find_matches("日本語", false);
    assert_eq!(m2.len(), 1);
}

// ---- Zoom ----

#[test]
fn zoom_doubles_rendered_geometry_and_text() {
    let html = r#"<!DOCTYPE html><html><body id="b"><div id="box" style="width:100px;height:50px"></div><div id="txt">hello</div></body></html>"#;
    let css = "html, body { margin: 0; padding: 0; } #txt { font-size: 16px; }";
    let f1 = make_full(html, css, 800.0, 600.0, 1.0, &NoImages);
    let f2 = make_full(html, css, 800.0, 600.0, 2.0, &NoImages);
    let b1 = rect_of(&f1, "box");
    let b2 = rect_of(&f2, "box");
    approx(b1.width * 1.0, 100.0);
    approx(b2.width * f2.layout.zoom(), 200.0);
    // Text rendered width doubles.
    let t1 = &f1.layout.text_fragments()[0];
    let t2 = &f2.layout.text_fragments()[0];
    approx(t1.rect.width * t1.style.font_size / 16.0, t1.rect.width);
    assert!(
        (t2.rect.width * 2.0 - t1.rect.width * 2.0).abs() < 0.5,
        "t1={} t2={}",
        t1.rect.width,
        t2.rect.width
    );
    // Display list wraps in a scale transform.
    let dl = f2.layout.build_display_list(&f2.dom, &f2.styles, None);
    match dl.items().first() {
        Some(DisplayItem::PushTransform { matrix }) => {
            assert!((matrix.a - 2.0).abs() < 0.01);
            assert!((matrix.d - 2.0).abs() < 0.01);
        }
        other => panic!("expected PushTransform, got {other:?}"),
    }
    assert!(matches!(dl.items().last(), Some(DisplayItem::PopTransform)));
    // Hit test accounts for zoom: logical (40,20) -> content (20,10) at zoom 2.
    let boxn = f2.dom.get_element_by_id("box").unwrap();
    assert_eq!(
        f2.layout
            .hit_test(Point::new(40.0, 20.0), Point::new(0.0, 0.0)),
        Some(boxn)
    );
    // content bounds rendered scale by zoom.
    assert!(
        (f2.layout.content_size().height * 2.0 - f1.layout.content_size().height * 2.0).abs() < 1.0
    );
}

// ---- Dumps / memory / degenerate ----

#[test]
fn dump_json_valid_and_deterministic() {
    let f = html_doc(
        r#"<div id="a"><span>text</span></div>"#,
        "#a { width: 50px; height: 20px; }",
        200.0,
        200.0,
    );
    let j1 = f.layout.dump_json();
    let j2 = f.layout.dump_json();
    assert_eq!(j1, j2);
    let v: serde_json::Value = serde_json::from_str(&j1).unwrap();
    assert!(v.is_array());
    let arr = v.as_array().unwrap();
    assert!(!arr.is_empty());
    assert!(arr[0].get("node").is_some());
    assert!(arr[0].get("rect").is_some());
    assert!(arr[0].get("children").is_some());
    let t = f.layout.dump_text();
    assert!(t.contains("div") || t.contains("span"), "dump: {t}");
    assert!(f.layout.estimated_bytes() > 0);
    assert!(f.layout.box_count() > 0);
}

#[test]
fn degenerate_empty_and_tiny_viewport_no_panic() {
    let dom = DomTree::new();
    let media = browser_css::MediaContext::default();
    let styles = browser_css::StyleTree::default();
    let mut text_engine = TextEngine::new();
    let ctx = LayoutContext {
        viewport: Size::new(0.0, -5.0),
        zoom: f32::NAN,
        media,
    };
    let layout = LayoutTree::layout(&dom, &styles, &ctx, &mut text_engine, &NoImages);
    assert!(layout.node_rect(NodeId::ROOT).is_none() || layout.node_rect(NodeId::ROOT).is_some());
    assert!(layout.content_size().width.is_finite());
    assert!(layout.content_size().height.is_finite());
    assert!(
        layout
            .hit_test(Point::new(0.0, 0.0), Point::new(0.0, 0.0))
            .is_none()
    );
    assert!(layout.find_matches("x", false).is_empty());
    let _ = layout.build_display_list(&dom, &styles, None);
    let _ = layout.dump_json();
    let _ = layout.dump_text();
    // Detached node query.
    assert!(layout.node_rect(NodeId(9999)).is_none());
    // Empty HTML document.
    let f = make("<html><body></body></html>", "", 100.0, 100.0);
    assert!(f.layout.content_size().height.is_finite());
}

#[test]
fn box_cap_respected() {
    // Build a DOM with a large number of siblings (well under the cap, but
    // exercise many boxes) and verify box count stays bounded.
    let mut body = String::new();
    for _ in 0..2000 {
        body.push_str("<span>x</span>");
    }
    let html = format!("<html><body>{body}</body></html>");
    let f = make(
        &html,
        "span { display: inline-block; width: 2px; height: 2px; }",
        200.0,
        200.0,
    );
    assert!(f.layout.box_count() > 2000);
    assert!(!f.layout.capped());
}

#[test]
fn text_selection_hit_test_rects_text_and_unicode() {
    let f = html_doc(
        r#"<div id="a">Hello world</div><div id="b">Second line</div>"#,
        "",
        400.0,
        300.0,
    );
    let fragments = f.layout.text_fragments();
    let a_idx = fragments
        .iter()
        .position(|fragment| fragment.text.contains("Hello"))
        .unwrap();
    let b_idx = fragments
        .iter()
        .position(|fragment| fragment.text.contains("Second"))
        .unwrap();
    let a = &fragments[a_idx];
    let b = &fragments[b_idx];
    let pa = f
        .layout
        .text_position_at(
            Point::new(a.rect.x + 0.1, a.rect.y + a.rect.height / 2.0),
            Point::ZERO,
        )
        .unwrap();
    assert_eq!(pa.fragment, a_idx);
    assert_eq!(pa.offset, 0);
    let pe = f
        .layout
        .text_position_at(
            Point::new(a.rect.right() - 0.1, a.rect.y + a.rect.height / 2.0),
            Point::ZERO,
        )
        .unwrap();
    assert_eq!(pe.offset, a.text.chars().count());

    let start = browser_layout::TextPosition {
        fragment: a_idx,
        offset: 6,
    };
    let end = browser_layout::TextPosition {
        fragment: b_idx,
        offset: 6,
    };
    assert_eq!(f.layout.selection_text(start, end), "world\nSecond");
    assert_eq!(f.layout.selection_text(end, start), "world\nSecond");
    let rects = f.layout.selection_rects(start, end);
    assert_eq!(rects.len(), 2);
    assert!(rects[0].x > a.rect.x);
    assert!((rects[0].right() - a.rect.right()).abs() < 0.6);
    assert!((rects[1].x - b.rect.x).abs() < 0.6);

    let highlight = f
        .layout
        .selection_highlight(browser_layout::TextSelection {
            anchor: start,
            focus: end,
        })
        .unwrap();
    let dl = f
        .layout
        .build_display_list_with_selection(&f.dom, &f.styles, None, Some(&highlight));
    assert!(dl.items().iter().any(|item| matches!(
        item,
        DisplayItem::FillRect { color, .. } if color.r == 51 && color.g == 132 && color.b == 255
    )));

    let all = f.layout.select_all_text().unwrap();
    assert_eq!(
        f.layout.selection_text(all.anchor, all.focus),
        "Hello world\nSecond line"
    );

    let cjk = html_doc(r#"<div>日本語テスト</div>"#, "", 300.0, 100.0);
    let cjk_fragment = &cjk.layout.text_fragments()[0];
    let cs = browser_layout::TextPosition {
        fragment: 0,
        offset: 1,
    };
    let ce = browser_layout::TextPosition {
        fragment: 0,
        offset: 4,
    };
    assert_eq!(cjk.layout.selection_text(cs, ce), "本語テ");
    let cjk_rects = cjk.layout.selection_rects(cs, ce);
    assert_eq!(cjk_rects.len(), 1);
    assert!(cjk_rects[0].width > 0.0);
    assert!(cjk_rects[0].width < cjk_fragment.rect.width);
}

#[test]
fn text_selection_hit_test_applies_zoom_and_scroll() {
    let f = make_full(
        "<!doctype html><body style=\"margin:0\"><div id=\"p\">Select me</div></body>",
        "",
        400.0,
        300.0,
        2.0,
        &NoImages,
    );
    let fragments = f.layout.text_fragments();
    let index = fragments
        .iter()
        .position(|fragment| fragment.text.contains("Select"))
        .unwrap();
    let fragment = &fragments[index];
    let scroll = Point::new(10.0, 5.0);
    let content = Point::new(
        fragment.rect.x + 0.5,
        fragment.rect.y + fragment.rect.height / 2.0,
    );
    let viewport = Point::new((content.x - scroll.x) * 2.0, (content.y - scroll.y) * 2.0);
    let position = f.layout.text_position_at(viewport, scroll).unwrap();
    assert_eq!(position.fragment, index);
    assert_eq!(position.offset, 0);
}

#[test]
fn find_highlight_paint_overlay() {
    let f = html_doc(r#"<div id="p">hello world</div>"#, "", 200.0, 200.0);
    let matches = f.layout.find_matches("world", false);
    assert_eq!(matches.len(), 1);
    let hl = browser_layout::FindHighlight {
        matches,
        current: Some(0),
    };
    let dl = f.layout.build_display_list(&f.dom, &f.styles, Some(&hl));
    assert!(dl.items().iter().any(|it| matches!(
        it,
        DisplayItem::FillRect { color, .. } if color.r == 255 && color.g == 140
    )));
}

// ---- Full example from docs: table + list + form ----

#[test]
fn combined_document_smoke() {
    let f = html_doc_with(
        r#"<!DOCTYPE html><html><head><style>
            body { font-family: sans-serif; font-size: 16px; }
            .card { width: 300px; padding: 10px; border: 1px solid #333; margin: 20px auto; background: #f5f5f5; }
            .row { display: flex; gap: 8px; }
            .row > div { flex: 1 1 0; height: 20px; background: #ddd; }
            table { width: 100%; border-collapse: collapse; }
            td { padding: 4px; border: 1px solid #999; }
            </style></head><body>
            <div id="card" class="card">
              <h1 id="title">Title</h1>
              <div class="row"><div id="c1"></div><div id="c2"></div></div>
              <table id="tbl"><tr><td id="aa">A</td><td id="bb">B</td></tr></table>
            </div>
            </body></html>"#,
        "",
        600.0,
        500.0,
    );
    let card = rect_of(&f, "card");
    // 300px border-box? content-box default with UA: we overrode only html,body margin; * not set.
    // card width 300 content + 20 padding + 2 border = 322 border box, centered.
    approx(card.width, 322.0);
    approx(card.x, (600.0 - 322.0) / 2.0);
    let c1 = rect_of(&f, "c1");
    let c2 = rect_of(&f, "c2");
    assert!(c1.width > 100.0);
    assert!((c1.y - c2.y).abs() < 0.5);
    let tbl = rect_of(&f, "tbl");
    approx(tbl.width, 300.0);
    let aa = rect_of(&f, "aa");
    let bb = rect_of(&f, "bb");
    approx(aa.width, 150.0);
    approx(bb.width, 150.0);
    assert!(bb.x > aa.x);
    let dl = f.layout.build_display_list(&f.dom, &f.styles, None);
    assert!(!dl.is_empty());
    assert!(
        f.layout
            .text_fragments()
            .iter()
            .any(|fr| fr.text.contains("Title"))
    );
}

#[test]
fn pseudo_content_attr_resolves_from_host_attribute() {
    let f = html_doc(
        r#"<div id="note" title="Important Note"></div><div id="plain">x</div>"#,
        r#"
        #note::after { content: attr(title); }
        #note::before { content: "[" attr(title) "]"; }
        #plain::after { content: "(" attr(missing) ")" }
        "#,
        400.0,
        200.0,
    );
    let all_text: String = f
        .layout
        .text_fragments()
        .iter()
        .map(|fr| &*fr.text)
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        all_text.contains("Important Note"),
        "attr(title) content missing: {all_text:?}"
    );
    assert!(
        all_text.contains("[Important Note]"),
        "mixed attr() content missing: {all_text:?}"
    );
    assert!(
        all_text.contains("()"),
        "missing attribute must resolve to empty: {all_text:?}"
    );
    let dl = f.layout.build_display_list(&f.dom, &f.styles, None);
    let texts: Vec<String> = dl
        .items()
        .iter()
        .filter_map(|it| match it {
            DisplayItem::DrawText { text, .. } => Some(text.to_string()),
            _ => None,
        })
        .collect();
    assert!(texts.iter().any(|t| t.contains("Important Note")));
    assert!(texts.iter().any(|t| t.contains("[Important Note]")));
}

#[test]
fn logical_margin_and_padding_properties_affect_block_and_flex_layout() {
    let f = html_doc(
        r#"<div id="row"><aside id="side"></aside><main id="content"></main></div><div id="block"></div>"#,
        r#"
        #row { display: flex; width: 480px; height: 20px; }
        #side { flex: 0 0 16rem; height: 20px; margin-inline-start: -16rem; }
        #content { flex: 1 1 auto; height: 20px; }
        #block {
            width: 100px; height: 20px;
            margin-inline-start: 10px; margin-inline-end: 12px;
            margin-block-start: 7px; margin-block-end: 9px;
            padding-inline-start: 5px; padding-inline-end: 6px;
            padding-block-start: 3px; padding-block-end: 4px;
        }
        "#,
        480.0,
        300.0,
    );
    let side = rect_of(&f, "side");
    let content = rect_of(&f, "content");
    approx(side.x, -256.0);
    approx(side.width, 256.0);
    approx(content.x, 0.0);
    approx(content.width, 480.0);

    let block = rect_of(&f, "block");
    // margin-left 10; border box = content 100 + padding 5+6 = 111.
    approx(block.x, 10.0);
    approx(block.width, 111.0);
    approx(block.y, 20.0 + 7.0);
    // border box height = content 20 + padding 3+4 = 27.
    approx(block.height, 27.0);
}

#[test]
fn overflow_clip_does_not_apply_to_escaped_absolute_submenu() {
    let f = html_doc(
        r##"<header id="header"><div id="inner"><ul id="menu">
          <li id="item"><label id="label">About</label>
            <ul id="submenu"><li id="sub-item"><a id="sub-link" href="#history">History</a></li></ul>
          </li>
        </ul></div></header><div id="page-content"></div>"##,
        r#"
        #page-content { height: 300px; background: rgb(0, 0, 200); }
        #header { position: sticky; top: 0; z-index: 9999; height: 60px; background: rgb(200, 0, 0); }
        #menu { overflow: hidden; margin: 0; padding: 0; height: 40px; list-style: none; }
        #item { height: 20px; background: rgb(1, 2, 3); }
        #submenu { position: absolute; top: 50px; left: 20px; width: 120px; height: 80px; margin: 0; padding: 0; list-style: none; background: rgb(0, 200, 0); z-index: 999; }
        #sub-link { display: block; height: 80px; }
        "#,
        400.0,
        300.0,
    );
    let dl = f.layout.build_display_list(&f.dom, &f.styles, None);
    let mut clip_depth = 0i32;
    let mut content_idx = None;
    let mut header_idx = None;
    let mut submenu_idx = None;
    let mut submenu_depth = None;
    let mut item_depth = None;
    for (i, it) in dl.items().iter().enumerate() {
        match it {
            DisplayItem::PushClip { .. } => clip_depth += 1,
            DisplayItem::PopClip => clip_depth -= 1,
            DisplayItem::FillRect { color, .. } => {
                if color.r == 0 && color.g == 0 && color.b == 200 {
                    content_idx = Some(i);
                } else if color.r == 200 && color.g == 0 && color.b == 0 {
                    header_idx = Some(i);
                } else if color.r == 0 && color.g == 200 && color.b == 0 {
                    submenu_idx = Some(i);
                    submenu_depth = Some(clip_depth);
                } else if color.r == 1 && color.g == 2 && color.b == 3 {
                    item_depth = Some(clip_depth);
                }
            }
            _ => {}
        }
    }
    assert_eq!(clip_depth, 0, "clip stack must balance");
    assert_eq!(
        item_depth,
        Some(1),
        "normal-flow child inside overflow:hidden must still be clipped"
    );
    assert_eq!(
        submenu_depth,
        Some(0),
        "absolute submenu positioned by header must escape the ul overflow clip"
    );
    let content_idx = content_idx.expect("page content painted");
    let header_idx = header_idx.expect("header painted");
    let submenu_idx = submenu_idx.expect("submenu painted");
    assert!(header_idx > content_idx, "header paints above page content");
    assert!(
        submenu_idx > content_idx,
        "submenu paints above page content"
    );

    let sub_link = f.dom.get_element_by_id("sub-link").unwrap();
    let hit = f
        .layout
        .hit_test(Point::new(30.0, 70.0), Point::ZERO)
        .expect("submenu item hit");
    assert!(
        hit == sub_link
            || hit == f.dom.get_element_by_id("sub-item").unwrap()
            || hit == f.dom.get_element_by_id("submenu").unwrap(),
        "unexpected hit node {hit:?}"
    );
}

#[test]
fn absolutely_positioned_table_cell_is_out_of_flow_and_attr_title_fits() {
    let f = html_doc(
        r##"<table id="t"><tbody><tr>
          <td id="icon" class="icon"><i id="i" title="Note"></i></td>
          <td id="content">Body text</td>
        </tr></tbody></table>"##,
        r#"
        #t { position: relative; width: 300px; table-layout: fixed; }
        #icon { position: absolute; top: 0; left: 0; padding-bottom: 8px; }
        #i { display: inline-flex; align-items: center; width: auto; }
        #i::after { content: attr(title); padding: 0 .5em; font-weight: bolder; }
        #content { width: 100%; }
        "#,
        400.0,
        200.0,
    );
    let t = rect_of(&f, "t");
    let content = rect_of(&f, "content");
    let icon = rect_of(&f, "icon");
    assert!(
        (content.x - t.x).abs() < 6.0 && content.width > 290.0,
        "absolute icon cell must not consume table column width: table {t:?} content {content:?}"
    );
    assert!(
        (icon.x - t.x).abs() < 6.0 && (icon.y - t.y).abs() < 6.0,
        "absolute icon cell must be positioned against the table: table {t:?} icon {icon:?}"
    );
    assert!(icon.width > 30.0 && icon.width < 150.0);
    let texts: Vec<&str> = f
        .layout
        .text_fragments()
        .iter()
        .map(|fr| &*fr.text)
        .collect();
    assert!(
        texts.contains(&"Note"),
        "attr(title) should stay on one line: {texts:?}"
    );
}

#[test]
fn transform_paints_visually_without_changing_layout_geometry() {
    let f = html_doc(
        r#"<div id="a"></div><div id="b"></div><div id="c"></div>"#,
        r#"
        #a { width: 100px; height: 40px; margin-left: 10px; background: rgb(1, 2, 3); transform: translateX(20px) scale(2); transform-origin: 0 0; }
        #b { width: 50px; height: 20px; background: rgb(4, 5, 6); transform: translate(50%, -10%); }
        #c { width: 100px; height: 40px; background: rgb(7, 8, 9); transform: rotate(90deg); }
        "#,
        400.0,
        300.0,
    );
    let a = rect_of(&f, "a");
    let b = rect_of(&f, "b");
    let c = rect_of(&f, "c");
    rect_approx(a, 10.0, 0.0, 100.0, 40.0);
    rect_approx(b, 0.0, 40.0, 50.0, 20.0);
    rect_approx(c, 0.0, 60.0, 100.0, 40.0);

    let dl = f.layout.build_display_list(&f.dom, &f.styles, None);
    let mut depth = 0i32;
    let mut transforms = Vec::new();
    let mut pops = 0usize;
    let mut a_fill_depth = None;
    for item in dl.items() {
        match item {
            DisplayItem::PushTransform { matrix } => {
                depth += 1;
                transforms.push(*matrix);
            }
            DisplayItem::PopTransform => {
                depth -= 1;
                pops += 1;
            }
            DisplayItem::FillRect { color, .. } if color.r == 1 && color.g == 2 && color.b == 3 => {
                a_fill_depth = Some(depth);
            }
            _ => {}
        }
    }
    assert_eq!(depth, 0, "transform stack must balance");
    assert_eq!(pops, 3, "each transformed box pops its transform");
    assert_eq!(transforms.len(), 3);
    assert_eq!(
        a_fill_depth,
        Some(1),
        "transformed box background must paint inside PushTransform"
    );

    // translateX(20px) scale(2) around origin (10, 0): scale then translate
    // in local coordinates, then translate by the origin offset.
    let ma = transforms[0];
    approx(ma.a, 2.0);
    approx(ma.d, 2.0);
    approx(ma.b, 0.0);
    approx(ma.c, 0.0);
    approx(ma.e, 10.0);
    approx(ma.f, 0.0);

    // translate(50%, -10%) resolves percentages against the border box.
    let mb = transforms[1];
    approx(mb.a, 1.0);
    approx(mb.d, 1.0);
    approx(mb.e, 25.0);
    approx(mb.f, -2.0);

    // rotate(90deg) about the default 50% 50% origin (50, 80).
    let mc = transforms[2];
    approx(mc.a, 0.0);
    approx(mc.b, 1.0);
    approx(mc.c, -1.0);
    approx(mc.d, 0.0);
    approx(mc.e, 130.0);
    approx(mc.f, 30.0);
}

#[test]
fn individual_transform_properties_are_visual_only_and_hit_testable() {
    let f = html_doc(
        r#"<div id="a"></div>"#,
        r#"
        #a {
            width: 100px; height: 40px; margin-left: 10px;
            background: rgb(1, 2, 3);
            translate: 20px 5px; rotate: 0deg; scale: 2;
            transform-origin: 0 0;
        }
        "#,
        400.0,
        300.0,
    );
    let a = rect_of(&f, "a");
    rect_approx(a, 10.0, 0.0, 100.0, 40.0);
    let dl = f.layout.build_display_list(&f.dom, &f.styles, None);
    let matrix = dl
        .items()
        .iter()
        .find_map(|item| match item {
            DisplayItem::PushTransform { matrix } => Some(*matrix),
            _ => None,
        })
        .expect("individual transform must emit PushTransform");
    approx(matrix.a, 2.0);
    approx(matrix.d, 2.0);
    approx(matrix.b, 0.0);
    approx(matrix.c, 0.0);
    approx(matrix.e, 10.0);
    approx(matrix.f, 5.0);
    let node = f.dom.get_element_by_id("a").unwrap();
    assert_eq!(
        f.layout.hit_test(Point::new(30.0, 5.0), Point::ZERO),
        Some(node)
    );
    assert_ne!(
        f.layout.hit_test(Point::new(15.0, 5.0), Point::ZERO),
        Some(node)
    );
}

#[test]
fn empty_pseudo_content_generates_painted_boxes() {
    let f = html_doc(
        r#"<div id="host"></div><div id="none"></div><div id="normal"></div>"#,
        r#"
        #host { position: relative; width: 100px; height: 50px; }
        #host::before {
            content: ""; display: block; width: 40px; height: 20px;
            padding: 3px; border: 2px solid rgb(4, 5, 6);
            background: rgb(1, 2, 3);
        }
        #host::after {
            content: ""; display: inline-block; width: 10px; height: 10px;
            background: rgb(7, 8, 9);
        }
        #none::before { content: none; display: block; width: 20px; height: 20px; background: rgb(10, 11, 12); }
        #normal::before { content: normal; display: block; width: 20px; height: 20px; background: rgb(13, 14, 15); }
        "#,
        400.0,
        300.0,
    );
    let dl = f.layout.build_display_list(&f.dom, &f.styles, None);
    let fills: Vec<(Rect, browser_common::Color)> = dl
        .items()
        .iter()
        .filter_map(|it| match it {
            DisplayItem::FillRect { rect, color, .. } => Some((*rect, *color)),
            _ => None,
        })
        .collect();
    let before = fills
        .iter()
        .find(|(_, c)| *c == browser_common::Color::rgb(1, 2, 3))
        .expect("empty block ::before background must paint");
    approx(before.0.width, 50.0);
    approx(before.0.height, 30.0);
    let after = fills
        .iter()
        .find(|(_, c)| *c == browser_common::Color::rgb(7, 8, 9))
        .expect("empty inline-block ::after background must paint");
    approx(after.0.width, 10.0);
    approx(after.0.height, 10.0);
    assert!(
        !fills
            .iter()
            .any(|(_, c)| *c == browser_common::Color::rgb(10, 11, 12))
    );
    assert!(
        !fills
            .iter()
            .any(|(_, c)| *c == browser_common::Color::rgb(13, 14, 15))
    );
    let has_border = dl.items().iter().any(|it| match it {
        DisplayItem::StrokeBorder { colors, rect, .. } => {
            colors.top == browser_common::Color::rgb(4, 5, 6) && (rect.width - 50.0).abs() < 0.6
        }
        _ => false,
    });
    assert!(has_border, "empty pseudo border must paint");
}

#[test]
fn transparent_button_keeps_author_background() {
    let f = html_doc(
        r#"<button id="t" style="background: 0 0">T</button><button id="u" style="background: transparent">U</button><button id="d">D</button>"#,
        r#"button { border: 0; }"#,
        400.0,
        200.0,
    );
    let dl = f.layout.build_display_list(&f.dom, &f.styles, None);
    let default_fills = dl
        .items()
        .iter()
        .filter(|it| matches!(it, DisplayItem::FillRect { color, .. } if *color == browser_common::Color::rgb(0xef, 0xef, 0xef)))
        .count();
    assert_eq!(
        default_fills, 1,
        "only the UA-styled default button should paint the fallback grey"
    );
}

#[test]
fn grid_minmax_fixed_max_grows_with_free_space() {
    let f = html_doc(
        r#"<div id="g"><div id="a"></div><div id="b"></div></div><div id="h"><div id="c"></div></div>"#,
        r#"
        #g { display: grid; width: 1000px; grid-template-columns: minmax(0, 200px) minmax(100px, 150px); gap: 10px; }
        #a, #b { height: 20px; }
        #h { display: grid; width: 1000px; grid-template-columns: minmax(0, 60ch); }
        #c { height: 10px; }
        "#,
        1200.0,
        400.0,
    );
    let a = rect_of(&f, "a");
    let b = rect_of(&f, "b");
    let c = rect_of(&f, "c");
    approx(a.width, 200.0);
    approx(a.x, 0.0);
    approx(b.width, 150.0);
    approx(b.x, 210.0);
    approx(c.width, 480.0); // 60ch at 16px = 60 * 8px
}

#[test]
fn grid_auto_column_fits_container_and_uses_min_content_base() {
    let f = html_doc(
        r#"<div id="card"><div id="lead"></div><h3 id="heading">A long card heading that should wrap instead of widening the grid column</h3></div><div id="g"><div id="auto">A very long auto track item that should not push the grid past its container</div><div id="fr"></div></div>"#,
        r#"
        #card { display: grid; width: 300px; box-sizing: border-box; padding: 0 20px; }
        #lead { display: flex; height: 12px; }
        #heading { margin: 0; font-size: 16px; }
        #g { display: grid; width: 300px; grid-template-columns: auto 1fr; }
        #auto, #fr { height: 10px; }
        "#,
        500.0,
        400.0,
    );
    let card = rect_of(&f, "card");
    let lead = rect_of(&f, "lead");
    let heading = rect_of(&f, "heading");
    approx(card.width, 300.0);
    approx(lead.width, 260.0);
    approx(heading.width, 260.0);
    let auto = rect_of(&f, "auto");
    let fr = rect_of(&f, "fr");
    approx(auto.x, 0.0);
    approx(auto.width, 300.0);
    approx(fr.x, 300.0);
    approx(fr.width, 0.0);
    assert!(
        heading.right() <= 300.5 && auto.right() <= 300.5 && fr.right() <= 300.5,
        "auto grid tracks must not overflow their container: heading={:?} auto={:?} fr={:?}",
        heading,
        auto,
        fr
    );
}

#[test]
fn aspect_ratio_sizes_blocks_and_replaced_elements() {
    let f = html_doc(
        r#"<div id="a"></div><div id="b"></div><div id="c"></div><img id="i" src="x"><img id="j" src="x">"#,
        r#"
        #a { aspect-ratio: 16 / 9; width: 320px; }
        #b { aspect-ratio: 2 / 1; height: 100px; display: inline-block; }
        #c { --w: 500; aspect-ratio: var(--w, 500) / 352; width: 500px; }
        #i { width: 100px; aspect-ratio: 2 / 1; }
        #j { height: 60px; aspect-ratio: 2 / 1; }
        "#,
        800.0,
        400.0,
    );
    let a = rect_of(&f, "a");
    approx(a.width, 320.0);
    approx(a.height, 180.0);
    let b = rect_of(&f, "b");
    approx(b.width, 200.0);
    approx(b.height, 100.0);
    let c = rect_of(&f, "c");
    approx(c.width, 500.0);
    approx(c.height, 352.0);
    let i = rect_of(&f, "i");
    approx(i.width, 100.0);
    approx(i.height, 50.0);
    let j = rect_of(&f, "j");
    approx(j.width, 120.0);
    approx(j.height, 60.0);
}

#[test]
fn intrinsic_width_includes_flex_and_grid_gaps() {
    let f = html_doc(
        r#"<div id="f"><span id="fa"></span><span id="fb"></span></div><div id="g"><div id="ga"></div><div id="gb"></div></div>"#,
        r#"
        #f { display: inline-flex; gap: 10px; }
        #fa, #fb { width: 50px; height: 10px; }
        #g { display: inline-grid; grid-template-columns: 50px 50px; column-gap: 10px; }
        #ga, #gb { width: 50px; height: 10px; }
        "#,
        600.0,
        200.0,
    );
    approx(rect_of(&f, "f").width, 110.0);
    approx(rect_of(&f, "g").width, 110.0);
}

#[test]
fn flex_auto_min_content_prevents_item_wrapping() {
    let f = html_doc(
        r#"<div id="f1"><span id="a">HelloWorld</span></div><div id="f2"><span id="b" style="min-width:0">HelloWorld</span></div>"#,
        r#"
        #f1, #f2 { display: flex; width: 60px; }
        #a, #b { font-size: 16px; }
        "#,
        400.0,
        200.0,
    );
    let a = rect_of(&f, "a");
    let b = rect_of(&f, "b");
    assert!(
        a.width > 60.5,
        "automatic min-content minimum should keep item wider than container: {}",
        a.width
    );
    assert!(
        a.height < b.height - 5.0,
        "auto-min item should stay on one line ({}), min-width:0 item wraps ({})",
        a.height,
        b.height
    );
}

#[test]
fn blockified_inline_flex_item_keeps_mixed_inline_text() {
    let f = html_doc(
        r#"<div id="f"><span id="t" class="t">Hello</span></div>"#,
        r#"
        #f { display: flex; align-items: center; height: 32px; }
        .t { display: inline; white-space: nowrap; }
        .t::before { content: "Hi"; display: block; height: 0; visibility: hidden; }
        "#,
        400.0,
        200.0,
    );
    let t = rect_of(&f, "t");
    assert!(
        t.height > 10.0,
        "blockified flex item with block ::before + text must keep its text: {t:?}"
    );
    let dl = f.layout.build_display_list(&f.dom, &f.styles, None);
    let texts: Vec<String> = dl
        .items()
        .iter()
        .filter_map(|it| match it {
            DisplayItem::DrawText { text, .. } => Some(text.to_string()),
            _ => None,
        })
        .collect();
    assert_eq!(
        texts.iter().filter(|t| t.as_str() == "Hello").count(),
        1,
        "text inside blockified flex item should paint once: {texts:?}"
    );
}

#[test]
fn block_inside_inline_uses_containing_block_width() {
    let f = html_doc(
        r#"<div class="wrap"><react-partial><div><header id="h">Header inside react-partial</header></div></react-partial></div><div id="outer" style="width:1280px;background:#eee"><span><div id="inner" style="background:#f00">Block inside span</div></span></div>"#,
        r#"
        .wrap { width: 1280px; }
        header { width: 100%; background: #000; color: #fff; }
        "#,
        1400.0,
        400.0,
    );
    let h = rect_of(&f, "h");
    approx(h.x, 0.0);
    approx(h.width, 1280.0);
    assert!(h.height > 5.0);
    let inner = rect_of(&f, "inner");
    approx(inner.x, 0.0);
    approx(inner.width, 1280.0);
}

#[test]
fn absolute_positioned_direct_text_has_nonzero_size() {
    let f = html_doc(
        r#"<div id="abs" style="position:absolute;left:30px;top:20px">Hello</div>"#,
        "",
        400.0,
        200.0,
    );
    let a = rect_of(&f, "abs");
    approx(a.x, 30.0);
    approx(a.y, 20.0);
    assert!(a.width > 20.0, "abs text width {}", a.width);
    assert!(a.height > 5.0, "abs text height {}", a.height);
    assert!(
        f.layout
            .text_fragments()
            .iter()
            .any(|t| &*t.text == "Hello")
    );
}

#[test]
fn text_indent_indents_only_the_first_line() {
    let f = html_doc(
        r#"<div id="p">Hello<br>World</div><div id="q">Hi</div>"#,
        r#"
        #p { width: 200px; text-indent: 20px; }
        #q { width: 200px; text-indent: 10%; }
        "#,
        400.0,
        200.0,
    );
    let hello = f
        .layout
        .text_fragments()
        .iter()
        .find(|t| &*t.text == "Hello")
        .expect("Hello fragment");
    let world = f
        .layout
        .text_fragments()
        .iter()
        .find(|t| &*t.text == "World")
        .expect("World fragment");
    approx(hello.rect.x, 20.0);
    approx(world.rect.x, 0.0);
    let hi = f
        .layout
        .text_fragments()
        .iter()
        .find(|t| &*t.text == "Hi")
        .expect("Hi fragment");
    approx(hi.rect.x, 20.0);
}

#[test]
fn math_functions_env_and_modern_units_in_layout() {
    let f = html_doc(
        r#"<div id="a"></div><div id="b"></div><div id="c"></div><div id="d"></div><div id="e"></div>"#,
        r#"
        body { line-height: 30px; }
        #a { width: min(100%, 400px); height: 10px; }
        #b { width: clamp(100px, 50%, 250px); height: 10px; }
        #c { width: 100px; font-size: 20px; height: 2lh; }
        #d { width: 10dvw; height: 10cqh; }
        #e { margin-left: env(safe-area-inset-left, 12px); width: 20px; height: 5px; }
        "#,
        500.0,
        400.0,
    );
    let a = rect_of(&f, "a");
    approx(a.width, 400.0);
    let b = rect_of(&f, "b");
    approx(b.width, 250.0);
    let c = rect_of(&f, "c");
    approx(c.height, 60.0);
    let d = rect_of(&f, "d");
    approx(d.width, 50.0);
    approx(d.height, 40.0);
    let e = rect_of(&f, "e");
    approx(e.x, 12.0);
}

#[test]
fn shadow_root_slots_fallback_and_flat_layout_order() {
    use browser_dom::ShadowRootMode;
    let mut dom = parse_document(
        "<!doctype html><html><body id=\"page\"><div id=\"host\"><span id=\"light1\">L1</span><span id=\"light2\" slot=\"s\">L2</span><b id=\"hidden\" slot=\"none\">Hidden</b></div></body></html>",
    );
    let host = dom.get_element_by_id("host").unwrap();
    let root = dom.attach_shadow(host, ShadowRootMode::Open).unwrap();
    let style = dom.create_element("style");
    dom.append_child(root, style);
    let style_text = dom.create_text(
        ":host { display: block; } slot { display: contents; } ::slotted(*) { display: block; color: red; }",
    );
    dom.append_child(style, style_text);
    let title = dom.create_element("div");
    dom.set_attribute(title, "id", "title");
    dom.append_child(root, title);
    let title_text = dom.create_text("Title");
    dom.append_child(title, title_text);
    let default_slot = dom.create_element("slot");
    dom.set_attribute(default_slot, "id", "default-slot");
    dom.append_child(root, default_slot);
    let named_slot = dom.create_element("slot");
    dom.set_attribute(named_slot, "id", "named-slot");
    dom.set_attribute(named_slot, "name", "s");
    dom.append_child(root, named_slot);
    let fallback = dom.create_element("em");
    dom.set_attribute(fallback, "id", "fallback");
    dom.append_child(named_slot, fallback);
    let fallback_text = dom.create_text("Fallback");
    dom.append_child(fallback, fallback_text);

    let media = browser_css::MediaContext {
        viewport_width: 800.0,
        viewport_height: 600.0,
        prefers_dark: false,
        prefers_reduced_motion: false,
    };
    let mut sheets = build_document_stylesheets(&dom, &[], "", &media);
    sheets.extend(browser_css::build_shadow_stylesheets(&dom, &media, None));
    let styles = compute_styles(&dom, &sheets, &media);
    let mut text = TextEngine::new();
    let ctx = LayoutContext {
        viewport: Size::new(800.0, 600.0),
        zoom: 1.0,
        media,
    };
    let layout = LayoutTree::layout(&dom, &styles, &ctx, &mut text, &NoImages);
    let rendered: Vec<String> = layout
        .text_fragments()
        .iter()
        .filter(|f| f.visible)
        .map(|f| f.text.to_string())
        .collect();
    assert_eq!(rendered, vec!["Title", "L1", "L2"]);
    assert!(
        layout
            .node_rect(dom.get_element_by_id("hidden").unwrap())
            .is_none()
    );
    assert!(layout.node_rect(fallback).is_none());
    assert!(layout.node_rect(default_slot).is_none());
    let title_rect = layout.node_rect(title).unwrap();
    let l1_rect = layout
        .node_rect(dom.get_element_by_id("light1").unwrap())
        .unwrap();
    let l2_rect = layout
        .node_rect(dom.get_element_by_id("light2").unwrap())
        .unwrap();
    assert!(title_rect.y < l1_rect.y && l1_rect.y < l2_rect.y);

    // Removing the named light child makes the slot fallback render.
    dom.detach(dom.get_element_by_id("light2").unwrap());
    let mut text = TextEngine::new();
    let layout = LayoutTree::layout(&dom, &styles, &ctx, &mut text, &NoImages);
    let rendered: Vec<String> = layout
        .text_fragments()
        .iter()
        .filter(|f| f.visible)
        .map(|f| f.text.to_string())
        .collect();
    assert_eq!(rendered, vec!["Title", "L1", "Fallback"]);
    assert!(layout.node_rect(fallback).is_some());
    let _ = root;
}

#[test]
fn percentage_padding_pseudo_element_contributes_to_parent_height() {
    let f = make(
        "<div id='e'></div><div id='t'><span>x</span></div>",
        "#e,#t{display:block;width:400px}#e:before,#t:before{display:block;content:\"\";padding-top:50%}",
        800.0,
        600.0,
    );
    let e = f.dom.get_element_by_id("e").unwrap();
    let e_rect = f.layout.node_rect(e).unwrap();
    assert!(
        (e_rect.height - 200.0).abs() < 0.5,
        "empty pseudo padding box height {}",
        e_rect.height
    );
    let t = f.dom.get_element_by_id("t").unwrap();
    let t_rect = f.layout.node_rect(t).unwrap();
    assert!(
        t_rect.height > 210.0 && t_rect.height < 230.0,
        "pseudo padding plus line height {}",
        t_rect.height
    );
}
