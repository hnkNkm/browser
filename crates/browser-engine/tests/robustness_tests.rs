#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use browser_common::{EngineToUi, NodeId, Size, Url};
use browser_css::{
    MediaContext, Origin, build_document_stylesheets, compute_styles, parse_stylesheet,
};
use browser_gfx::TextEngine;
use browser_html::parse_document;
use browser_layout::{LayoutContext, LayoutTree, NoImages};
use browser_storage::Config;
use support::{last_frame, make_engine};

struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0
    }

    fn pick<'a>(&mut self, items: &'a [&'a str]) -> &'a str {
        let index = ((self.next() >> 32) as usize) % items.len();
        items[index]
    }

    fn range(&mut self, low: usize, high: usize) -> usize {
        low + ((self.next() >> 32) as usize) % (high - low + 1)
    }
}

const HTML_FRAGMENTS: &[&str] = &[
    "<!DOCTYPE html>",
    "<html>",
    "</html>",
    "<head>",
    "</head>",
    "<body>",
    "</body>",
    "<title>乱れたページ</title>",
    "<meta charset=\"utf-8\">",
    "<style>p{color:#123;margin:4px}</style>",
    "<div>",
    "</div>",
    "<p class=\"x\">",
    "</p>",
    "<span id='s'>",
    "</span>",
    "<table><tr><td>",
    "</td></tr></table>",
    "<ul><li>",
    "</li></ul>",
    "<ol><li>one<li>two",
    "</ol>",
    "<h1>Heading</h1>",
    "<h2 data-jp=\"見出し\0\">",
    "<a href=\"#frag\">リンク</a>",
    "<a href='data:text/html,<b>x</b>'>data</a>",
    "<img src=\"data:image/png;base64,AAAA\" alt=\"日本語\">",
    "<img src=\"/missing.png\"",
    "<input type=\"text\" name=\"q\" value=\"値\">",
    "<input type=\"checkbox\" checked",
    "<input type=\"submit\" value=\"Go\">",
    "<textarea>",
    "</textarea>",
    "<select><option>a<option selected>b",
    "</select>",
    "<form action=\"#\" method=\"post\">",
    "</form>",
    "<button type=\"submit\" data-jp=\"ボタン\">Send</button>",
    "<script>var x = 1; if (x < 2) { x++; }</script>",
    "<script>if(1){",
    "<noscript><p>no script</p></noscript>",
    "<template><div>",
    "</template>",
    "<svg><path d=\"M0 0\"/>",
    "</svg>",
    "<b><i>cross</b></i>",
    "<!-- 日本語 \0 unclosed comment",
    "-->",
    "<!-broken",
    "<div",
    ">",
    "\"",
    "'",
    "&amp;&lt;&#x1F600;",
    "\n\t ",
    "\0",
    "<br/>",
    "<hr>",
    "<x-custom data-a=\"1\" data-b=' 2 ' data-jp=\"日本語\">",
    "</x-custom>",
];

const TEXT_FRAGMENTS: &[&str] = &[
    "text with spaces",
    "日本語のテキスト",
    "&amp;&lt;&#x1F600;",
    "\n\t ",
    "\0",
    "見出し",
];

const CSS_FRAGMENTS: &[&str] = &[
    "body { color: #123456; margin: 8px; font-size: 16px; }",
    "h1, h2 > p { font-weight: bold; padding: 4px 8px; }",
    "@media (max-width: 500px) { .a { display: flex; flex-direction: column; } }",
    "@import \"other.css\";",
    "div:nth-child(2n+1) { background-color: rgba(10, 20, 30, 0.5); }",
    ".x { width: calc(100% - 10px); color: var(--missing, #abc); }",
    "/* unclosed comment",
    "p { margin: ",
    "}}}))))",
    "a::before { content: \"日本語\"; }",
    "\0\0 { color: red }",
    ".y { background-image: url(\"data:image/png;base64,AAAA\"); }",
    "table { border-collapse: collapse; } td, th { border: 1px solid #ccc; padding: 2px; }",
    "pre { white-space: pre-wrap; font-family: monospace; overflow: auto; }",
    "@supports (display: flex) { .z { display: flex; } }",
    "@layer base { p { color: blue; } }",
    "@font-face { font-family: X; src: url(x.woff2); }",
    "div { --x: 10px; width: var(--x); }",
    "body { display: grid; grid-template-columns: repeat(2, 1fr); gap: 4px; }",
    "??? unclosed [attr",
    "日本語 { color: red; }",
    "@media screen and (min-width: 9999px) { .never { display: none; } }",
    "p { color: rgb(1 2 3 / 50%); }",
    ".a { position: absolute; top: -9999px; left: 50%; z-index: 99; }",
    "table { display: table; } tr { display: table-row; } td { display: table-cell; }",
];

fn build_random_html(rng: &mut Lcg, iteration: usize) -> String {
    let mut html = String::new();
    let count = rng.range(6, 14);
    for _ in 0..count {
        html.push_str(rng.pick(HTML_FRAGMENTS));
    }
    if iteration % 5 == 0 {
        html.push_str(rng.pick(TEXT_FRAGMENTS));
    }
    if iteration % 25 == 0 {
        // Huge (and unbalanced) nesting fragment mixed into malformed input.
        html.push_str(&"<div>".repeat(40));
        html.push_str("<p>deep");
        html.push_str(&"</div>".repeat(10));
    }
    if iteration % 7 == 0 {
        html.push('\0');
        html.push_str("日本語のマルチバイト断片");
    }
    html
}

fn build_random_css(rng: &mut Lcg, iteration: usize) -> String {
    let mut css = String::new();
    let count = rng.range(4, 12);
    for _ in 0..count {
        css.push_str(rng.pick(CSS_FRAGMENTS));
    }
    if iteration % 11 == 0 {
        css.push_str("\0日本語");
    }
    css
}

#[test]
fn deterministic_malformed_html_css_parse_style_layout_never_panics() {
    let mut rng = Lcg(0x5eed_cafe_1234_5678);
    let mut text = TextEngine::new();
    let media = MediaContext::default();
    let ctx = LayoutContext {
        viewport: Size::new(800.0, 600.0),
        zoom: 1.0,
        media,
    };
    for iteration in 0..300 {
        let html = build_random_html(&mut rng, iteration);
        let css = build_random_css(&mut rng, iteration);

        let dom = parse_document(&html);
        let direct = parse_stylesheet(&css, Origin::Author);
        assert!(direct.len() <= 10_000);
        let sheets = build_document_stylesheets(&dom, &[(css.clone(), Origin::Author)], "", &media);
        let styles = compute_styles(&dom, &sheets, &media);
        let layout = LayoutTree::layout(&dom, &styles, &ctx, &mut text, &NoImages);
        let _ = (layout.box_count(), layout.content_size());
        if iteration % 50 == 0 {
            let dump = layout.dump_json();
            assert!(dump.starts_with('['), "layout dump should be a JSON array");
        }
    }
}

fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push_str(&format!("{byte:02X}"));
        }
    }
    out
}

fn data_html_url(html: &str) -> Url {
    let encoded = percent_encode(html);
    Url::parse(&format!("data:text/html;charset=utf-8,{encoded}")).unwrap()
}

fn max_element_depth(dom: &browser_dom::DomTree) -> usize {
    dom.descendants(NodeId::ROOT)
        .into_iter()
        .filter(|node| dom.is_element(*node))
        .map(|node| dom.depth(node))
        .max()
        .unwrap_or(0)
}

#[test]
fn deeply_nested_document_is_depth_limited_in_dom_and_layout() {
    let mut html = String::from(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>Deep</title></head><body>",
    );
    html.push_str(&"<div>".repeat(600));
    html.push_str("<p id=\"leaf\">deep leaf text</p>");
    html.push_str(&"</div>".repeat(600));
    html.push_str("</body></html>");

    let dom = parse_document(&html);
    let max_depth = max_element_depth(&dom);
    assert!(
        max_depth <= 520,
        "DOM depth should be limited near MAX_DEPTH, got {max_depth}"
    );
    assert!(max_depth < 600, "parser did not flatten deep nesting");

    let media = MediaContext::default();
    let mut text = TextEngine::new();
    let sheets = build_document_stylesheets(&dom, &[], "", &media);
    let styles = compute_styles(&dom, &sheets, &media);
    let layout = LayoutTree::layout(
        &dom,
        &styles,
        &LayoutContext {
            viewport: Size::new(800.0, 600.0),
            zoom: 1.0,
            media,
        },
        &mut text,
        &NoImages,
    );
    assert!(layout.box_count() > 0, "deep document produced no boxes");

    let mut engine = make_engine(Config::default());
    let events = engine.navigate(data_html_url(&html), None);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, EngineToUi::LoadFinished { .. })),
        "deep data URL did not finish: {events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, EngineToUi::LoadFailed { .. }))
    );
    assert!(engine.layout().box_count() > 0);
    assert!(max_element_depth(engine.dom()) <= 520);
    assert!(engine.content_size().height > 0.0);
    let frame = last_frame(&events).unwrap();
    assert!(frame.is_valid());
}

#[test]
fn malformed_data_html_with_nul_and_multibyte_loads_via_page_engine() {
    let html = "<!DOCTYPE html><title>乱れ</title><div>\0<p>日本語<svg><b><</div>\
<style>p { color: \0red; } .x { margin: </style>\
<script>if (1) {</script><textarea>unclosed 日本語\0";
    let mut engine = make_engine(Config::default());
    let events = engine.navigate(data_html_url(html), None);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, EngineToUi::LoadFinished { .. })),
        "malformed data page did not load: {events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, EngineToUi::LoadFailed { .. }))
    );
    assert!(!engine.dump_dom().is_empty());
    assert!(engine.layout().box_count() > 0);
    let frame = last_frame(&events).unwrap();
    assert!(frame.is_valid());
    assert!(engine.memory_stats().total_bytes() > 0);
}
