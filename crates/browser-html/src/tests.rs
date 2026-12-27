use browser_common::{NodeId, ResourceType};
use browser_dom::{DomTree, FormControlState, Namespace, NodeData, QuirksMode, ShadowRootMode};

use crate::entities;
use crate::{
    ParseOptions, decode_html_bytes, parse_document, parse_document_full,
    parse_document_with_options, parse_fragment, parse_fragment_into, parse_inert_html_document,
    parse_xml_document,
};

fn find_tag(dom: &DomTree, root: NodeId, tag: &str) -> Option<NodeId> {
    dom.descendants(root)
        .into_iter()
        .find(|&n| dom.tag_name(n) == Some(tag))
}

fn find_all(dom: &DomTree, root: NodeId, tag: &str) -> Vec<NodeId> {
    dom.descendants(root)
        .into_iter()
        .filter(|&n| dom.tag_name(n) == Some(tag))
        .collect()
}

fn child_tags(dom: &DomTree, id: NodeId) -> Vec<String> {
    dom.element_children(id)
        .into_iter()
        .filter_map(|c| dom.tag_name(c).map(str::to_string))
        .collect()
}

fn body(dom: &DomTree) -> NodeId {
    find_tag(dom, NodeId::ROOT, "body").unwrap_or(NodeId::ROOT)
}

fn head(dom: &DomTree) -> NodeId {
    find_tag(dom, NodeId::ROOT, "head").unwrap_or(NodeId::ROOT)
}

fn text_of(dom: &DomTree, tag: &str) -> String {
    find_tag(dom, NodeId::ROOT, tag)
        .map(|id| dom.text_content(id))
        .unwrap_or_default()
}

#[test]
fn entity_tables_are_sorted_and_complete() {
    assert!(entities::is_sorted());
    assert!(entities::legacy_sorted());
    assert!(entities::legacy_values_exist());
    assert!(entities::named_table_size() > 200);
}

#[test]
fn basic_document_autostructure() {
    let dom = parse_document("<p>Hello</p>");
    assert_eq!(child_tags(&dom, NodeId::ROOT), vec!["html"]);
    let html = find_tag(&dom, NodeId::ROOT, "html").unwrap_or(NodeId::ROOT);
    assert_eq!(child_tags(&dom, html), vec!["head", "body"]);
    let p = find_tag(&dom, NodeId::ROOT, "p").unwrap_or(NodeId::ROOT);
    assert_eq!(dom.text_content(p), "Hello");
    assert!(matches!(
        dom.node(NodeId::ROOT).map(|n| &n.data),
        Some(NodeData::Document {
            quirks_mode: QuirksMode::Quirks
        })
    ));

    let empty = parse_document("");
    assert_eq!(child_tags(&empty, NodeId::ROOT), vec!["html"]);
    assert_eq!(
        child_tags(
            &empty,
            find_tag(&empty, NodeId::ROOT, "html").unwrap_or(NodeId::ROOT)
        ),
        vec!["head", "body"]
    );

    // Whitelisted whitespace between head and body does not create bogus elements.
    let spaced = parse_document(
        "<!DOCTYPE html>\n<html>\n<head>\n<title>T</title>\n</head>\n<body>\n<p>x</p>\n</body>\n</html>\n",
    );
    assert_eq!(child_tags(&spaced, NodeId::ROOT), vec!["html"]);
    assert_eq!(text_of(&spaced, "title"), "T");
    assert_eq!(text_of(&spaced, "p"), "x");
}

#[test]
fn head_elements_title_style_meta_link_base() {
    let html = "<!DOCTYPE html><html><head><meta charset=utf-8><link rel=\"stylesheet\" href=\"a.css\" media=\"screen\"><title>A &amp; B <i>x</i></title><style>body > p { color: red; }</style><base href=\"/\"></head><body>b</body></html>";
    let out = parse_document_with_options(html, &ParseOptions::default());
    let dom = &out.dom;
    let head_id = head(dom);
    assert_eq!(
        child_tags(dom, head_id),
        vec!["meta", "link", "title", "style", "base"]
    );
    assert_eq!(
        dom.get_attribute(
            find_tag(dom, head_id, "meta").unwrap_or(NodeId::ROOT),
            "charset"
        ),
        Some("utf-8")
    );
    assert_eq!(text_of(dom, "title"), "A & B <i>x</i>");
    assert_eq!(text_of(dom, "style"), "body > p { color: red; }");
    // RCDATA title does not create element nodes
    assert!(find_tag(dom, NodeId::ROOT, "i").is_none());
    assert_eq!(out.resources.len(), 1);
    assert_eq!(out.resources.first().map(|r| r.url.as_str()), Some("a.css"));
    assert_eq!(
        out.resources.first().map(|r| r.kind),
        Some(ResourceType::Stylesheet)
    );
    assert_eq!(
        out.resources.first().and_then(|r| r.rel.as_deref()),
        Some("stylesheet")
    );
    assert_eq!(
        out.resources.first().and_then(|r| r.media.as_deref()),
        Some("screen")
    );
}

#[test]
fn script_raw_and_noscript_modes() {
    let html = "<!DOCTYPE html><body><script>if (a < b && c > d) { document.write('<p>x</p>'); }</script><noscript><p>no js</p></noscript></body>";
    let out = parse_document_with_options(html, &ParseOptions::default());
    let dom = &out.dom;
    let script = find_tag(dom, NodeId::ROOT, "script").unwrap_or(NodeId::ROOT);
    assert_eq_text(
        dom,
        script,
        "if (a < b && c > d) { document.write('<p>x</p>'); }",
    );
    assert!(find_tag(dom, NodeId::ROOT, "p").is_some());
    assert_eq!(text_of(dom, "p"), "no js");
    let ns = find_tag(dom, NodeId::ROOT, "noscript").unwrap_or(NodeId::ROOT);
    assert_eq!(child_tags(dom, ns), vec!["p"]);

    let js_opts = ParseOptions {
        scripting_enabled: true,
        ..ParseOptions::default()
    };
    let js_out = parse_document_with_options(
        "<!DOCTYPE html><body><noscript><p>hidden</p></noscript><script src=\"app.js\"></script></body>",
        &js_opts,
    );
    assert_eq!(js_out.resources.len(), 1);
    assert_eq!(
        js_out.resources.first().map(|r| r.kind),
        Some(ResourceType::Script)
    );
    let ns_js = find_tag(&js_out.dom, NodeId::ROOT, "noscript").unwrap_or(NodeId::ROOT);
    assert_eq!(js_out.dom.element_children(ns_js).len(), 0);
    assert_eq!(js_out.dom.text_content(ns_js), "<p>hidden</p>");

    // Scripting disabled: script src is not requested.
    let no_js =
        parse_document_with_options("<script src=\"app.js\"></script>", &ParseOptions::default());
    assert!(no_js.resources.is_empty());
}

fn assert_eq_text(dom: &DomTree, id: NodeId, expected: &str) {
    assert_eq!(dom.text_content(id), expected);
}

#[test]
fn comments_doctype_and_malformed_comments() {
    let dom = parse_document(
        "<!-- top --><!DOCTYPE html><!-- inner --><html><body><!--a--><!-- multi\nline --><!-- --!> <!-- unterminated",
    );
    let html = dom.to_html();
    assert!(html.contains("<!DOCTYPE html>"));
    assert!(html.contains("<!-- top -->"));
    assert!(html.contains("<!-- inner -->"));
    assert!(html.contains("<!--a-->"));
    assert!(html.contains("<!-- multi\nline -->"));
    // bogus / weird comments do not panic
    let bogus = parse_document("<?xml version=\"1.0\"?><!bogus></ bAd><---><!--></html>");
    let _ = bogus.to_html();
    // `--!>` closes a comment
    let comment = parse_document("<!--x--!><p>ok</p>");
    let c = comment
        .descendants(NodeId::ROOT)
        .into_iter()
        .find(|&n| matches!(comment.node(n).map(|x| &x.data), Some(NodeData::Comment(_))));
    assert_eq!(
        c.and_then(|n| comment.node(n).map(|x| match &x.data {
            NodeData::Comment(t) => t.clone(),
            _ => String::new(),
        }))
        .as_deref(),
        Some("x")
    );
    assert_eq!(text_of(&comment, "p"), "ok");
    // `<?...>` is a bogus comment
    let pi = parse_document("<?php echo 1; ?><div>x</div>");
    assert!(pi.to_html().contains("<!--?php echo 1; ?-->"));
    assert_eq!(text_of(&pi, "div"), "x");
    // abrupt empty comment
    let abrupt = parse_document("<!--><p>y</p>");
    assert_eq!(text_of(&abrupt, "p"), "y");
}

#[test]
fn doctype_quirks_modes() {
    let modes = |src: &str| -> QuirksMode {
        let dom = parse_document(src);
        match dom.node(NodeId::ROOT).map(|n| &n.data) {
            Some(NodeData::Document { quirks_mode }) => *quirks_mode,
            _ => QuirksMode::NoQuirks,
        }
    };
    assert_eq!(modes("<!DOCTYPE html><p>x"), QuirksMode::NoQuirks);
    assert_eq!(modes("<!doctype HTML><p>x"), QuirksMode::NoQuirks);
    assert_eq!(modes("<p>x"), QuirksMode::Quirks);
    assert_eq!(modes("<!-- c --><p>x"), QuirksMode::Quirks);
    assert_eq!(
        modes("<!DOCTYPE HTML PUBLIC \"-//W3C//DTD HTML 4.01 Transitional//EN\">"),
        QuirksMode::LimitedQuirks
    );
    assert_eq!(
        modes(
            "<!DOCTYPE HTML PUBLIC \"-//W3C//DTD HTML 4.01 Transitional//EN\" \"http://www.w3.org/TR/html4/loose.dtd\">"
        ),
        QuirksMode::LimitedQuirks
    );
    assert_eq!(
        modes("<!DOCTYPE HTML PUBLIC \"-//W3C//DTD XHTML 1.0 Transitional//EN\">"),
        QuirksMode::LimitedQuirks
    );
    assert_eq!(
        modes("<!DOCTYPE HTML PUBLIC \"-//W3C//DTD HTML 3.2 Final//EN\">"),
        QuirksMode::NoQuirks
    );
    assert_eq!(modes("<!DOCTYPE nothtml>"), QuirksMode::Quirks);
    assert_eq!(
        modes(
            "<!DOCTYPE HTML SYSTEM \"http://www.ibm.com/data/dtd/v11/ibmxhtml1-transitional.dtd\">"
        ),
        QuirksMode::Quirks
    );
}

#[test]
fn entities_named_numeric_and_attributes() {
    let dom = parse_document(
        "<body>&amp; &lt; &gt; &quot; &apos; &nbsp; &copy; &mdash; &hellip; &bogus; &#65; &#x42; &#X1F600; &#0; &#x80; &#x9F; &#xD800; &#x110000; &#128;&#x2014; &amp &notit; &notin;</body>",
    );
    let text = dom.text_content(body(&dom));
    assert_eq!(
        text,
        "& < > \" ' \u{a0} \u{a9} \u{2014} \u{2026} &bogus; A B \u{1F600} \u{FFFD} \u{20AC} \u{178} \u{FFFD} \u{FFFD} \u{20AC}\u{2014} & \u{ac}it; \u{2209}"
    );
    // Entities and legacy rules in attributes.
    let attr_dom = parse_document(
        "<a href=\"/?a=1&amp;b=2&amp=3&notit=4&copy=5\" title='it&#39;s &quot;ok&quot;'>x</a>",
    );
    let a = find_tag(&attr_dom, NodeId::ROOT, "a").unwrap_or(NodeId::ROOT);
    assert_eq!(
        attr_dom.get_attribute(a, "href"),
        Some("/?a=1&b=2&amp=3&notit=4&copy=5")
    );
    assert_eq!(attr_dom.get_attribute(a, "title"), Some("it's \"ok\""));
    // Non-breaking space entity becomes the actual character in text.
    assert!(dom.to_html().contains("&nbsp;"));
}

#[test]
fn attribute_quoting_and_duplicates() {
    let dom = parse_document(
        r#"<div id="main" class='a b' data-x=unquoted title="with 'single' and &#34;entity&#34;" empty="" bare disabled DATA-UPPER=Case data-url=https://e.com/a?b=1&c=2/>"#,
    );
    let divs = find_all(&dom, NodeId::ROOT, "div");
    assert_eq!(divs.len(), 1);
    let div = divs.first().copied().unwrap_or(NodeId::ROOT);
    assert_eq!(dom.get_attribute(div, "id"), Some("main"));
    assert_eq!(dom.get_attribute(div, "class"), Some("a b"));
    assert_eq!(dom.get_attribute(div, "data-x"), Some("unquoted"));
    assert_eq!(
        dom.get_attribute(div, "data-url"),
        Some("https://e.com/a?b=1&c=2/")
    );
    assert_eq!(
        dom.get_attribute(div, "title"),
        Some("with 'single' and \"entity\"")
    );
    assert_eq!(dom.get_attribute(div, "empty"), Some(""));
    assert!(dom.has_attribute(div, "bare"));
    assert!(dom.has_attribute(div, "disabled"));
    assert_eq!(dom.get_attribute(div, "data-upper"), Some("Case"));
    assert!(dom.get_attribute(div, "DATA-UPPER").is_some());
    // Duplicate attributes: first wins.
    let dup = parse_document("<div id=first id=second>x</div>");
    let d = find_tag(&dup, NodeId::ROOT, "div").unwrap_or(NodeId::ROOT);
    assert_eq!(dup.get_attribute(d, "id"), Some("first"));
    // Weird unquoted value keeps slash and '>' ends the tag.
    let weird = parse_document("<a href=http://x/y/>text</a>");
    let a = find_tag(&weird, NodeId::ROOT, "a").unwrap_or(NodeId::ROOT);
    assert_eq!(weird.get_attribute(a, "href"), Some("http://x/y/"));
    assert_eq!(weird.text_content(a), "text");
    // Quoted `>` inside attr does not close the tag.
    let quoted = parse_document("<div title=\"a>b\" class=x>ok</div>");
    let dq = find_tag(&quoted, NodeId::ROOT, "div").unwrap_or(NodeId::ROOT);
    assert_eq!(quoted.get_attribute(dq, "title"), Some("a>b"));
    assert_eq!(quoted.text_content(dq), "ok");
    // End tag with ignored attributes.
    let endattr = parse_document("<div><p>x</p  class=\"bold\">y</div>");
    let d2 = find_tag(&endattr, NodeId::ROOT, "div").unwrap_or(NodeId::ROOT);
    assert_eq!(endattr.text_content(d2), "xy");
}

#[test]
fn text_less_than_and_raw_edge_cases() {
    let dom = parse_document("<body>1 < 2 > 0 && 3 <4 x < y</body>");
    let b = body(&dom);
    let text = dom.text_content(b);
    assert!(text.contains("1 < 2 > 0 && 3 "));
    // `<` followed by space is text.
    assert!(dom.descendants(b).into_iter().any(
        |n| matches!(dom.node(n).map(|x| &x.data), Some(NodeData::Text(t)) if t.contains("<4"))
    ));
    // Missing end tag name `</>` is ignored.
    let dom2 = parse_document("<div>a</>b</div>");
    let d = find_tag(&dom2, NodeId::ROOT, "div").unwrap_or(NodeId::ROOT);
    assert_eq!(dom2.text_content(d), "ab");
    // Unterminated tags at EOF still produce elements safely.
    let dom3 = parse_document("<div class=\"x");
    let d3 = find_tag(&dom3, NodeId::ROOT, "div").unwrap_or(NodeId::ROOT);
    assert_eq!(dom3.get_attribute(d3, "class"), Some("x"));
    let dom4 = parse_document("<div");
    assert!(find_tag(&dom4, NodeId::ROOT, "div").is_some());
    let dom5 = parse_document("<");
    assert!(dom5.to_html().contains("&lt;"));
}

#[test]
fn void_elements_and_self_closing_html() {
    let dom = parse_document(
        "<!DOCTYPE html><body><area><base><embed><img src=i.png><input><keygen><link rel=icon href=f.ico><meta><param><source src=s.mp4><track><wbr><br><hr><div/>after</div></body>",
    );
    let b = body(&dom);
    let tags = child_tags(&dom, b);
    assert!(tags.contains(&"area".to_string()));
    assert!(tags.contains(&"img".to_string()));
    assert!(tags.contains(&"br".to_string()));
    // HTML void elements have no element children.
    let img = find_tag(&dom, b, "img").unwrap_or(NodeId::ROOT);
    assert_eq!(dom.element_children(img).len(), 0);
    // `<div/>` does NOT self-close in HTML: `after` is inside the div.
    let div = find_tag(&dom, b, "div").unwrap_or(NodeId::ROOT);
    assert_eq!(dom.text_content(div), "after");
    // `</br>` is treated as `<br>`.
    let br_dom = parse_document("<body>a</br>b");
    let b2 = body(&br_dom);
    assert_eq!(find_all(&br_dom, b2, "br").len(), 1);
    assert_eq!(br_dom.text_content(b2), "ab");
    // `</p>` without open p creates an empty p.
    let p_dom = parse_document("<body>x</p>y");
    let b3 = body(&p_dom);
    assert_eq!(find_all(&p_dom, b3, "p").len(), 1);
    assert_eq!(p_dom.text_content(b3), "xy");
}

#[test]
fn auto_close_p_li_dt_dd_headings() {
    let dom = parse_document(
        "<!DOCTYPE html><body><p>one<p>two<div>three</div><p>four<h1>h</h1><ul><li>a<li>b<ul><li>c</ul><li>d</ul><dl><dt>t<dd>d<dt>t2</dl></body>",
    );
    let b = body(&dom);
    let ps = find_all(&dom, b, "p");
    assert_eq!(ps.len(), 3);
    assert_eq!(
        ps.first().map(|&p| dom.text_content(p)).as_deref(),
        Some("one")
    );
    assert_eq!(
        ps.get(1).map(|&p| dom.text_content(p)).as_deref(),
        Some("two")
    );
    assert_eq!(
        ps.get(2).map(|&p| dom.text_content(p)).as_deref(),
        Some("four")
    );
    // p is sibling of div, not ancestor
    let div = find_tag(&dom, b, "div").unwrap_or(NodeId::ROOT);
    assert_eq!(dom.text_content(div), "three");
    let h1 = find_tag(&dom, b, "h1").unwrap_or(NodeId::ROOT);
    assert_eq!(dom.text_content(h1), "h");
    // li siblings from ul
    let top_ul = find_tag(&dom, b, "ul");
    let ul = top_ul.unwrap_or(NodeId::ROOT);
    let lis = dom.element_children(ul);
    assert_eq!(lis.len(), 3);
    assert_eq!(
        lis.first().map(|&l| dom.text_content(l)).as_deref(),
        Some("a")
    );
    assert_eq!(
        lis.get(1).map(|&l| dom.text_content(l)).as_deref(),
        Some("bc")
    );
    assert_eq!(
        lis.get(2).map(|&l| dom.text_content(l)).as_deref(),
        Some("d")
    );
    // nested ul inside second li
    let nested_ul = find_tag(&dom, lis.get(1).copied().unwrap_or(NodeId::ROOT), "ul");
    let n_li = nested_ul.and_then(|u| dom.first_child(u));
    assert_eq!(n_li.map(|l| dom.text_content(l)).as_deref(), Some("c"));
    // dt/dd auto-close
    let dl = find_tag(&dom, b, "dl").unwrap_or(NodeId::ROOT);
    assert_eq!(child_tags(&dom, dl), vec!["dt", "dd", "dt"]);
    assert_eq!(text_of(&dom, "dd"), "d");
    // headings auto-close each other
    let headings = parse_document("<h1>a<h2>b</h2>");
    let bd = body(&headings);
    assert_eq!(child_tags(&headings, bd), vec!["h1", "h2"]);
    // option/optgroup auto-close
    let sel =
        parse_document("<select><option>1<option>2<optgroup label=g><option>3<option>4</select>");
    let options = find_all(&sel, NodeId::ROOT, "option");
    assert_eq!(options.len(), 4);
    let og = find_tag(&sel, NodeId::ROOT, "optgroup").unwrap_or(NodeId::ROOT);
    assert_eq!(child_tags(&sel, og), vec!["option", "option"]);
}

#[test]
fn table_insertion_implied_tbody_and_foster() {
    let dom = parse_document(
        "<!DOCTYPE html><body><table id=t><tr><td>a<td>b<tr><th>c<th>d</table></body>",
    );
    let table = find_tag(&dom, NodeId::ROOT, "table").unwrap_or(NodeId::ROOT);
    assert_eq!(child_tags(&dom, table), vec!["tbody"]);
    let tbody = find_tag(&dom, table, "tbody").unwrap_or(NodeId::ROOT);
    assert_eq!(child_tags(&dom, tbody), vec!["tr", "tr"]);
    let rows = find_all(&dom, tbody, "tr");
    assert_eq!(rows.len(), 2);
    assert_eq!(
        child_tags(&dom, rows.first().copied().unwrap_or(NodeId::ROOT)),
        vec!["td", "td"]
    );
    assert_eq!(
        child_tags(&dom, rows.get(1).copied().unwrap_or(NodeId::ROOT)),
        vec!["th", "th"]
    );
    let tds = find_all(&dom, tbody, "td");
    assert_eq!(tds.len(), 2);
    assert_eq!(
        tds.first().map(|&c| dom.text_content(c)).as_deref(),
        Some("a")
    );
    assert_eq!(
        tds.get(1).map(|&c| dom.text_content(c)).as_deref(),
        Some("b")
    );

    // Explicit tbody/thead/tfoot are kept, caption/colgroup handled.
    let dom2 = parse_document(
        "<table><caption>cap</caption><colgroup><col><col span=2></colgroup><thead><tr><th>H</th></tr></thead><tbody><tr><td>B</td></tr></tbody><tfoot><tr><td>F</td></tr></tfoot></table>",
    );
    let t2 = find_tag(&dom2, NodeId::ROOT, "table").unwrap_or(NodeId::ROOT);
    assert_eq!(
        child_tags(&dom2, t2),
        vec!["caption", "colgroup", "thead", "tbody", "tfoot"]
    );

    // Text and block elements inside a table are fostered before the table.
    let dom3 = parse_document(
        "<body><div>before</div><table>stray<div>block</div><tr><td>cell</td></tr></table></body>",
    );
    let b3 = body(&dom3);
    let t3 = find_tag(&dom3, b3, "table").unwrap_or(NodeId::ROOT);
    let sibs_before: Vec<NodeId> = {
        let mut v = Vec::new();
        let mut cur = dom3.prev_sibling(t3);
        while let Some(c) = cur {
            v.push(c);
            cur = dom3.prev_sibling(c);
        }
        v.reverse();
        v
    };
    let before_text = sibs_before
        .iter()
        .map(|&n| dom3.text_content(n))
        .collect::<String>();
    assert!(
        before_text.contains("stray"),
        "fostered text: {before_text:?}"
    );
    assert!(find_tag(&dom3, t3, "div").is_none());
    assert!(find_tag(&dom3, t3, "td").is_some());
    let div_block = sibs_before
        .iter()
        .find(|&&n| dom3.tag_name(n) == Some("div") && dom3.text_content(n) == "block");
    assert!(div_block.is_some());

    // Table inside table closes the outer table.
    let nested = parse_document("<table><tr><td>a<table><tr><td>b</table></table>");
    let tables = find_all(&nested, NodeId::ROOT, "table");
    assert_eq!(tables.len(), 2);
    let inner = tables.get(1).copied().unwrap_or(NodeId::ROOT);
    let outer_td = find_tag(
        &nested,
        tables.first().copied().unwrap_or(NodeId::ROOT),
        "td",
    );
    assert_eq!(nested.parent(inner), outer_td);
    assert!(nested.to_html().contains("b"));

    // Whitespace inside table stays in the table.
    let ws = parse_document("<table>\n  <tr><td>x</td></tr>\n</table>");
    let t_ws = find_tag(&ws, NodeId::ROOT, "table").unwrap_or(NodeId::ROOT);
    assert!(ws.first_child(t_ws).is_some());
}

#[test]
fn adoption_agency_crossing_inline_tags() {
    let dom = parse_document("<body><b><i>x</b></i></body>");
    let b = body(&dom);
    assert!(dom.to_html().contains("<b><i>x</i></b>"));
    assert_eq!(dom.text_content(b), "x");

    // Block inside formatting element: formatting is reconstructed inside the block.
    let dom2 = parse_document("<body><p><b>one<p>two</b></p></body>");
    let ps = find_all(&dom2, body(&dom2), "p");
    assert_eq!(ps.len(), 2);
    assert_eq!(text_of(&dom2, "p"), "one");
    let html = dom2.to_html();
    assert!(
        html.contains("<b>one</b>") || html.contains("<b>one"),
        "{html}"
    );
    let second = ps.get(1).copied().unwrap_or(NodeId::ROOT);
    assert_eq!(dom2.text_content(second), "two");
    assert!(find_tag(&dom2, second, "b").is_some(), "{html}");

    // Nested identical formatting and a link closed by another link.
    let dom3 = parse_document("<a href=1>one<a href=2>two</a>three");
    let links = find_all(&dom3, NodeId::ROOT, "a");
    assert!(links.len() <= 3);
    assert_eq!(dom3.text_content(body(&dom3)), "onetwothree");
    let html3 = dom3.to_html();
    assert!(html3.contains("href=\"1\"") && html3.contains("href=\"2\""));

    // Reconstruct formatting across a foster/table boundary does not hang.
    let dom4 = parse_document("<b><table><tr><td>x</td></tr></table>y</b>");
    assert!(dom4.to_html().contains("y"));
}

#[test]
fn malformed_nested_and_unclosed_tags() {
    let dom = parse_document("<div><span>a<div>b</span>c</div>");
    assert!(dom.to_html().contains("a"));
    let dom2 = parse_document("<ul><li>one<li>two</ul></p></div>");
    assert_eq!(find_all(&dom2, NodeId::ROOT, "li").len(), 2);
    let dom3 = parse_document("<table><td>cell<tr><td>row2</table>");
    let cells = find_all(&dom3, NodeId::ROOT, "td");
    assert_eq!(cells.len(), 2);
    assert_eq!(
        dom3.text_content(cells.first().copied().unwrap_or(NodeId::ROOT)),
        "cell"
    );
    // Stray end tags ignored.
    let dom4 = parse_document("<div>a</span>b</div>");
    assert_eq!(text_of(&dom4, "div"), "ab");
    // Deeply unclosed formatting tags terminate deterministically.
    let dom5 = parse_document("<p><b><i><u>x");
    assert_eq!(text_of(&dom5, "p"), "x");
    // Misnested tables/selects do not panic.
    let _ = parse_document("<select><div><option>x</div><table><tr><td>y</select></table>");
    // Null bytes are dropped from text.
    let dom6 = parse_document("<body>a\0b</body>");
    assert_eq!(dom6.text_content(body(&dom6)), "ab");
}

#[test]
fn textarea_title_rcdata_and_pre_newline() {
    let dom = parse_document(
        "<!DOCTYPE html><body><textarea>\n<b>x</b> &amp; y</textarea><pre>\nline</pre><listing>\nL</listing><title>T &lt;tag&gt; &amp;</title>",
    );
    assert_eq!(text_of(&dom, "textarea"), "<b>x</b> & y");
    assert_eq!(text_of(&dom, "pre"), "line");
    assert_eq!(text_of(&dom, "listing"), "L");
    assert_eq!(text_of(&dom, "title"), "T <tag> &");
    let ta = find_tag(&dom, NodeId::ROOT, "textarea").unwrap_or(NodeId::ROOT);
    assert_eq!(dom.element_children(ta).len(), 0);
    // Only the first newline after pre/textarea is stripped.
    let dom2 = parse_document("<textarea>\n\nx</textarea>");
    assert_eq!(text_of(&dom2, "textarea"), "\nx");
    assert!(matches!(
        dom.form_state(ta),
        Some(FormControlState::TextArea { value, .. }) if value == "<b>x</b> & y"
    ));
}

#[test]
fn raw_text_end_tag_lookalike_with_multibyte_tail_does_not_panic() {
    // A `</` followed by multibyte text must be compared as bytes, never by
    // slicing a fixed `end_tag.len()` UTF-8 byte window out of the input.
    let style = parse_document("<style></日本語");
    assert_eq!(text_of(&style, "style"), "</日本語");
    let title = parse_document("<title></あい");
    assert_eq!(text_of(&title, "title"), "</あい");
    let textarea = parse_document("<textarea></あいう");
    assert_eq!(text_of(&textarea, "textarea"), "</あいう");
    let script = parse_document("<script></😀😀");
    assert_eq!(text_of(&script, "script"), "</😀😀");
    // Real end tags still close raw text and RCDATA.
    let closed = parse_document("<style>p{}</style><title>T</title><p>ok</p>");
    assert_eq!(text_of(&closed, "style"), "p{}");
    assert_eq!(text_of(&closed, "title"), "T");
    let p = find_tag(&closed, NodeId::ROOT, "p").unwrap_or(NodeId::ROOT);
    assert_eq!(closed.text_content(p), "ok");
}

#[test]
fn html_and_body_attributes_and_repeated_tags() {
    let dom = parse_document(
        "<!DOCTYPE html><html lang=en><head></head><body class=a><p>1</p><body class=b id=body2><html dir=rtl><p>2</p></body></html>",
    );
    let html = find_tag(&dom, NodeId::ROOT, "html").unwrap_or(NodeId::ROOT);
    assert_eq!(dom.get_attribute(html, "lang"), Some("en"));
    assert_eq!(dom.get_attribute(html, "dir"), Some("rtl"));
    let b = body(&dom);
    assert_eq!(dom.get_attribute(b, "class"), Some("a"));
    assert_eq!(dom.get_attribute(b, "id"), Some("body2"));
    assert_eq!(find_all(&dom, b, "p").len(), 2);
    // Content after </body> still goes into body.
    let after = parse_document("<body><p>a</p></body><p>b</p><!--c-->");
    let html_out = after.to_html();
    assert!(html_out.contains("<p>b</p>"));
    assert!(after.text_content(body(&after)).contains("b"));
    // Comments after </html> attach to the document.
    let after_html = parse_document("<html><body>x</body></html><!--tail-->");
    assert_eq!(child_tags(&after_html, NodeId::ROOT), vec!["html"]);
    assert!(after_html.to_html().ends_with("<!--tail-->"));
}

#[test]
fn fragments_parse_into_and_standalone() {
    let mut dom = parse_document("<body><div id=host><span>old</span></div></body>");
    let host = dom.get_element_by_id("host").unwrap_or(NodeId::ROOT);
    parse_fragment_into(&mut dom, host, "<p>hi <b>there</b></p><p>2");
    assert_eq!(dom.element_children(host).len(), 2);
    assert_eq!(dom.text_content(host), "hi there2");
    assert!(dom.get_element_by_id("host").is_some());
    // Old children are detached.
    let old_span = find_tag(&dom, host, "span");
    assert!(old_span.is_none());

    let frag = parse_fragment("<li>a<li>b", "ul");
    assert_eq!(child_tags(&frag, NodeId::ROOT), vec!["li", "li"]);
    assert_eq!(frag.to_html(), "<li>a</li><li>b</li>");

    let table_frag = parse_fragment("<tr><td>c</table>", "tbody");
    assert_eq!(child_tags(&table_frag, NodeId::ROOT), vec!["tr"]);
    let frag2 = parse_fragment("<td>x</td>", "tr");
    assert_eq!(child_tags(&frag2, NodeId::ROOT), vec!["td"]);

    let text_frag = parse_fragment("a <b> &amp; c", "textarea");
    let root_text = text_frag.text_content(NodeId::ROOT);
    assert_eq!(root_text, "a <b> & c");

    // Fragment into a select chooses select insertion rules.
    let mut sel_dom = parse_document("<select id=s></select>");
    let sel = sel_dom.get_element_by_id("s").unwrap_or(NodeId::ROOT);
    parse_fragment_into(
        &mut sel_dom,
        sel,
        "<option value=1>one<option value=2 selected>two",
    );
    assert_eq!(child_tags(&sel_dom, sel), vec!["option", "option"]);
    let options = find_all(&sel_dom, sel, "option");
    assert_eq!(
        sel_dom.text_content(options.get(1).copied().unwrap_or(NodeId::ROOT)),
        "two"
    );
    assert!(matches!(
        sel_dom.form_state(sel),
        Some(FormControlState::Select { selected_index: 1, options, .. }) if options.len() == 2
    ));
}

#[test]
fn decode_html_bytes_bom_hint_meta_and_fallback() {
    // UTF-8 BOM is stripped.
    let mut utf8_bom = vec![0xEF, 0xBB, 0xBF];
    utf8_bom.extend_from_slice("<p>héllo</p>".as_bytes());
    let decoded = decode_html_bytes(&utf8_bom, None);
    assert_eq!(decoded, "<p>héllo</p>");
    assert!(!decoded.starts_with('\u{FEFF}'));

    // Shift_JIS via <meta charset> in the first 1024 bytes.
    let html = "<html><head><meta charset=\"Shift_JIS\"></head><body><p>日本語</p></body></html>";
    let (sjis, _, _) = encoding_rs::SHIFT_JIS.encode(html);
    let decoded_meta = decode_html_bytes(&sjis, None);
    assert!(decoded_meta.contains("日本語"), "{decoded_meta:?}");
    // HTTP charset hint takes precedence over meta.
    let (sjis_wrong, _, _) = encoding_rs::SHIFT_JIS.encode("<meta charset=\"utf-8\"><p>テスト</p>");
    let decoded_hint = decode_html_bytes(&sjis_wrong, Some("shift_jis"));
    assert!(decoded_hint.contains("テスト"), "{decoded_hint:?}");
    let decoded_hint_ct = decode_html_bytes(&sjis_wrong, Some("text/html; charset=Shift_JIS"));
    assert!(decoded_hint_ct.contains("テスト"), "{decoded_hint_ct:?}");
    // http-equiv content-type prescan.
    let http_equiv = b"<meta http-equiv=\"Content-Type\" content=\"text/html; charset=windows-1252\"><p>\x80</p>";
    let decoded_equiv = decode_html_bytes(http_equiv, None);
    assert!(decoded_equiv.contains('\u{20AC}'), "{decoded_equiv:?}");
    // Invalid UTF-8 falls back to replacement characters, never panics.
    let invalid = [0x3C, 0x70, 0x3E, 0xFF, 0xFE, 0x41, 0x3C, 0x2F, 0x70, 0x3E];
    let decoded_invalid = decode_html_bytes(&invalid, None);
    assert!(decoded_invalid.contains('\u{FFFD}'));
    assert!(decoded_invalid.contains('A'));
    // UTF-16LE BOM.
    let mut utf16 = vec![0xFF, 0xFE];
    for unit in "hi".encode_utf16() {
        utf16.extend_from_slice(&unit.to_le_bytes());
    }
    assert_eq!(decode_html_bytes(&utf16, None), "hi");
    // Unknown hint falls through to UTF-8.
    assert_eq!(decode_html_bytes(b"abc", Some("not-a-real-charset")), "abc");
    // UTF-16 meta label is remapped to UTF-8.
    assert!(decode_html_bytes(b"<meta charset=\"utf-16\"><p>x</p>", None).contains("<p>x</p>"));
}

#[test]
fn resource_discovery_of_links_images_scripts_sources_iframes() {
    let html = "<!DOCTYPE html><head><link rel=\"stylesheet\" href=\"css/a.css\"><link rel=\"icon\" href=\"favicon.ico\"><link rel=\"alternate\" href=\"rss.xml\"></head><body><img src=\"img/a.png\"><img srcset=\"img/b.png 1x, img/c.png 2x\"><picture><source srcset=\"img/p.webp 1x\"><img src=\"img/p.png\"></picture><iframe src=\"frame.html\"></iframe><script src=\"s.js\"></script></body>";
    let out = parse_document_with_options(
        html,
        &ParseOptions {
            scripting_enabled: true,
            ..ParseOptions::default()
        },
    );
    let urls: Vec<(&str, ResourceType)> = out
        .resources
        .iter()
        .map(|r| (r.url.as_str(), r.kind))
        .collect();
    assert!(urls.contains(&("css/a.css", ResourceType::Stylesheet)));
    assert!(urls.contains(&("favicon.ico", ResourceType::Image)));
    assert!(urls.contains(&("img/a.png", ResourceType::Image)));
    assert!(urls.contains(&("img/b.png", ResourceType::Image)));
    assert!(urls.contains(&("img/p.webp", ResourceType::Image)));
    assert!(urls.contains(&("frame.html", ResourceType::Frame)));
    assert!(urls.contains(&("s.js", ResourceType::Script)));
    assert!(!urls.iter().any(|(u, _)| *u == "rss.xml"));
    // data: URLs are recorded verbatim.
    let data_out = parse_document_with_options(
        "<img src=\"data:image/png;base64,AAAA\">",
        &ParseOptions::default(),
    );
    assert_eq!(
        data_out.resources.first().map(|r| r.url.as_str()),
        Some("data:image/png;base64,AAAA")
    );
    // parse_document_full appends into an existing sink.
    let mut sink = Vec::new();
    let dom = parse_document_full(
        "<link rel=stylesheet href=x.css>",
        &ParseOptions::default(),
        &mut sink,
    );
    assert_eq!(sink.len(), 1);
    assert!(find_tag(&dom, NodeId::ROOT, "html").is_some());
}

#[test]
fn frameset_document_inserts_frames_as_void_and_discovers_resources() {
    let html = "<!DOCTYPE html><html><head><title>Frames</title></head><frameset cols=\"18,82\"><frame src=\"menu.htm\" name=\"left\"><frame src=\"top.htm\" name=\"right\"></frameset></html>";
    let out = parse_document_with_options(html, &ParseOptions::default());
    let dom = &out.dom;
    let html_el = find_tag(dom, NodeId::ROOT, "html").unwrap_or(NodeId::ROOT);
    assert_eq!(child_tags(dom, html_el), vec!["head", "frameset"]);
    assert!(find_tag(dom, NodeId::ROOT, "body").is_none());

    let frameset = find_tag(dom, NodeId::ROOT, "frameset").unwrap_or(NodeId::ROOT);
    assert_eq!(dom.get_attribute(frameset, "cols"), Some("18,82"));
    let frames = find_all(dom, frameset, "frame");
    assert_eq!(frames.len(), 2);
    assert_eq!(dom.get_attribute(frames[0], "src"), Some("menu.htm"));
    assert_eq!(dom.get_attribute(frames[0], "name"), Some("left"));
    assert_eq!(dom.get_attribute(frames[1], "src"), Some("top.htm"));
    assert_eq!(dom.get_attribute(frames[1], "name"), Some("right"));
    assert!(dom.element_children(frames[0]).is_empty());
    assert!(dom.element_children(frames[1]).is_empty());
    let serialized = dom.to_html();
    assert!(!serialized.contains("</frame>"));

    let resources: Vec<(&str, ResourceType)> = out
        .resources
        .iter()
        .map(|r| (r.url.as_str(), r.kind))
        .collect();
    assert_eq!(
        resources,
        vec![
            ("menu.htm", ResourceType::Frame),
            ("top.htm", ResourceType::Frame),
        ]
    );
}

#[test]
fn nested_framesets_insert_children_in_source_order() {
    let html = "<!DOCTYPE html><frameset rows=\"50%,50%\"><frame src=\"a.htm\"><frameset cols=\"50%,50%\"><frame src=\"b.htm\"><frame src=\"c.htm\"></frameset></frameset>";
    let out = parse_document_with_options(html, &ParseOptions::default());
    let dom = &out.dom;
    let outer = find_tag(dom, NodeId::ROOT, "frameset").unwrap_or(NodeId::ROOT);
    assert_eq!(child_tags(dom, outer), vec!["frame", "frameset"]);
    let inner = find_all(dom, outer, "frameset")
        .into_iter()
        .find(|&n| n != outer)
        .unwrap_or(NodeId::ROOT);
    assert_eq!(child_tags(dom, inner), vec!["frame", "frame"]);
    assert_eq!(find_all(dom, outer, "frame").len(), 3);
    assert!(find_tag(dom, NodeId::ROOT, "body").is_none());
    let urls: Vec<&str> = out.resources.iter().map(|r| r.url.as_str()).collect();
    assert_eq!(urls, vec!["a.htm", "b.htm", "c.htm"]);
    assert!(out.resources.iter().all(|r| r.kind == ResourceType::Frame));
}

#[test]
fn in_body_frameset_replaces_implied_body() {
    let html = "<!DOCTYPE html><html><head></head><div></div><frameset cols=\"100%\"><frame src=\"only.htm\"></frameset></html>";
    let out = parse_document_with_options(html, &ParseOptions::default());
    let dom = &out.dom;
    let html_el = find_tag(dom, NodeId::ROOT, "html").unwrap_or(NodeId::ROOT);
    assert_eq!(child_tags(dom, html_el), vec!["head", "frameset"]);
    assert!(find_tag(dom, NodeId::ROOT, "body").is_none());
    assert!(find_tag(dom, NodeId::ROOT, "div").is_none());
    let frameset = find_tag(dom, NodeId::ROOT, "frameset").unwrap_or(NodeId::ROOT);
    assert_eq!(child_tags(dom, frameset), vec!["frame"]);
    assert_eq!(out.resources.len(), 1);
    assert_eq!(out.resources[0].url, "only.htm");
    assert_eq!(out.resources[0].kind, ResourceType::Frame);
}

#[test]
fn frameset_and_frame_ignored_when_body_content_locks_frameset_ok() {
    let html = "<!DOCTYPE html><html><head></head><body><p>text</p><frameset><frame src=\"ignored.htm\"></frameset><frame src=\"stray.htm\"></body></html>";
    let out = parse_document_with_options(html, &ParseOptions::default());
    let dom = &out.dom;
    assert!(find_tag(dom, NodeId::ROOT, "body").is_some());
    assert!(find_tag(dom, NodeId::ROOT, "frameset").is_none());
    assert!(find_tag(dom, NodeId::ROOT, "frame").is_none());
    assert!(out.resources.is_empty());
}

#[test]
fn noframes_is_raw_text_with_frames_enabled_and_locks_frameset_ok() {
    let html = "<!DOCTYPE html><frameset cols=\"100%\"><frame src=\"a.htm\"><noframes><p>fallback</p></noframes></frameset>";
    let out = parse_document_with_options(html, &ParseOptions::default());
    let dom = &out.dom;
    let noframes = find_tag(dom, NodeId::ROOT, "noframes").unwrap_or(NodeId::ROOT);
    assert_eq!(dom.text_content(noframes), "<p>fallback</p>");
    assert!(dom.element_children(noframes).is_empty());
    assert!(find_tag(dom, NodeId::ROOT, "p").is_none());
    let frameset = find_tag(dom, NodeId::ROOT, "frameset").unwrap_or(NodeId::ROOT);
    assert_eq!(child_tags(dom, frameset), vec!["frame", "noframes"]);

    // noframes in body sets frameset_ok=false, preventing a later frameset.
    let html2 = "<!DOCTYPE html><html><head></head><div></div><noframes>x</noframes><frameset><frame src=\"a.htm\"></frameset></html>";
    let out2 = parse_document_with_options(html2, &ParseOptions::default());
    assert!(find_tag(&out2.dom, NodeId::ROOT, "body").is_some());
    assert!(find_tag(&out2.dom, NodeId::ROOT, "frameset").is_none());
    assert!(find_tag(&out2.dom, NodeId::ROOT, "frame").is_none());
    assert_eq!(text_of(&out2.dom, "noframes"), "x");
    assert!(out2.resources.is_empty());
}

#[test]
fn frames_disabled_ignores_frameset_and_parses_noframes_children() {
    let opts = ParseOptions {
        frames_enabled: false,
        ..ParseOptions::default()
    };
    let html = "<!DOCTYPE html><html><head></head><frameset cols=\"50,50\"><frame src=\"a.htm\"><frame src=\"b.htm\"></frameset></html>";
    let out = parse_document_with_options(html, &opts);
    let dom = &out.dom;
    assert!(find_tag(dom, NodeId::ROOT, "frameset").is_none());
    assert!(find_tag(dom, NodeId::ROOT, "frame").is_none());
    assert!(find_tag(dom, NodeId::ROOT, "body").is_some());
    assert!(out.resources.is_empty());

    let html2 = "<!DOCTYPE html><body><noframes><p>fallback</p></noframes></body>";
    let out2 = parse_document_with_options(html2, &opts);
    let noframes = find_tag(&out2.dom, NodeId::ROOT, "noframes").unwrap_or(NodeId::ROOT);
    assert_eq!(child_tags(&out2.dom, noframes), vec!["p"]);
    assert_eq!(text_of(&out2.dom, "p"), "fallback");

    // With frames enabled the same markup keeps noframes as raw text.
    let out3 = parse_document_with_options(html2, &ParseOptions::default());
    let noframes3 = find_tag(&out3.dom, NodeId::ROOT, "noframes").unwrap_or(NodeId::ROOT);
    assert!(out3.dom.element_children(noframes3).is_empty());
    assert_eq!(out3.dom.text_content(noframes3), "<p>fallback</p>");
}

#[test]
fn iframe_raw_text_fallback_and_frame_resource_discovery() {
    let html = "<!DOCTYPE html><body><iframe src=\"a.htm\"><p>fallback</p></iframe><iframe srcdoc=\"<p>inline</p>\" src=\"ignored.htm\"></iframe><iframe src=\"\"></iframe><iframe></iframe></body>";
    let out = parse_document_with_options(html, &ParseOptions::default());
    let dom = &out.dom;
    let iframes = find_all(dom, NodeId::ROOT, "iframe");
    assert_eq!(iframes.len(), 4);
    assert_eq!(dom.text_content(iframes[0]), "<p>fallback</p>");
    assert!(dom.element_children(iframes[0]).is_empty());
    assert_eq!(
        dom.get_attribute(iframes[1], "srcdoc"),
        Some("<p>inline</p>")
    );
    assert!(find_tag(dom, NodeId::ROOT, "p").is_none());
    let resources: Vec<(&str, ResourceType)> = out
        .resources
        .iter()
        .map(|r| (r.url.as_str(), r.kind))
        .collect();
    assert_eq!(resources, vec![("a.htm", ResourceType::Frame)]);
}

#[test]
fn after_frameset_and_after_after_frameset_ignore_stray_content() {
    let html = "<!DOCTYPE html><html><frameset><frame src=\"a.htm\"></frameset><div>ignored</div><frame src=\"b.htm\"><noframes>after</noframes></html><noframes>tail</noframes><div>ignored2</div><!-- end -->";
    let out = parse_document_with_options(html, &ParseOptions::default());
    let dom = &out.dom;
    let html_el = find_tag(dom, NodeId::ROOT, "html").unwrap_or(NodeId::ROOT);
    assert!(find_tag(dom, NodeId::ROOT, "div").is_none());
    assert_eq!(find_all(dom, NodeId::ROOT, "frame").len(), 1);
    assert_eq!(out.resources.len(), 1);
    assert_eq!(out.resources[0].url, "a.htm");
    let noframes = find_all(dom, NodeId::ROOT, "noframes");
    assert_eq!(noframes.len(), 2);
    assert_eq!(dom.text_content(noframes[0]), "after");
    assert_eq!(dom.text_content(noframes[1]), "tail");
    assert_eq!(dom.parent(noframes[0]), Some(html_el));
    assert_eq!(dom.parent(noframes[1]), Some(html_el));
    let root_children = dom.child_ids(NodeId::ROOT);
    let last = *root_children.last().unwrap_or(&NodeId::ROOT);
    assert!(matches!(
        dom.node(last).map(|n| &n.data),
        Some(NodeData::Comment(text)) if text.trim() == "end"
    ));
}

#[test]
fn deep_nesting_is_flattened_and_node_cap_is_enforced() {
    let depth_opt = ParseOptions {
        max_depth: 20,
        ..ParseOptions::default()
    };
    let mut html = String::new();
    for _ in 0..200 {
        html.push_str("<div>");
    }
    html.push_str("deep");
    let out = parse_document_with_options(&html, &depth_opt);
    assert!(out.dom.len() > 10);
    let mut max_elem_depth = 0usize;
    let mut max_node_depth = 0usize;
    for idx in 0..out.dom.len() {
        let id = NodeId(idx as u32);
        let d = out.dom.depth(id);
        if d > max_node_depth {
            max_node_depth = d;
        }
        if out.dom.is_element(id) && d > max_elem_depth {
            max_elem_depth = d;
        }
    }
    assert!(
        max_elem_depth <= 20,
        "max element depth was {max_elem_depth}"
    );
    assert!(max_node_depth <= 21, "max node depth was {max_node_depth}");
    assert!(out.dom.to_html().contains("deep"));

    // Hard default depth limit as well.
    let mut_html = "<div>".repeat(700);
    let dom = parse_document(&mut_html);
    let mut max_d = 0usize;
    for idx in 0..dom.len() {
        let d = dom.depth(NodeId(idx as u32));
        if d > max_d {
            max_d = d;
        }
    }
    assert!(max_d <= browser_dom::MAX_DEPTH);

    // Small node cap stops insertion without panicking or hanging.
    let cap_opts = ParseOptions {
        max_nodes: 60,
        ..ParseOptions::default()
    };
    let big = "<p>hello</p>".repeat(2000);
    let capped = parse_document_with_options(&big, &cap_opts);
    assert!(capped.dom.len() <= 60, "len was {}", capped.dom.len());
    let capped2 = parse_document_with_options(
        &"<div>".repeat(50),
        &ParseOptions {
            max_nodes: 1,
            ..ParseOptions::default()
        },
    );
    assert!(capped2.dom.len() <= 1);
    // Fragment also respects options when large input.
    let f = parse_fragment(&"<span>x</span>".repeat(5000), "div");
    assert!(f.len() <= browser_dom::MAX_NODES + 8);
}

#[test]
fn form_control_initial_state() {
    let dom = parse_document(
        "<body><input id=a type=text value=hi placeholder=name><input id=b type=CHECKBOX checked><input id=c type=radio name=g checked><input id=d type=hidden value=secret><textarea name=t>line1\nline2</textarea><select><option value=1>One<option value=2 selected>Two</select></body>",
    );
    let a = dom.get_element_by_id("a").unwrap_or(NodeId::ROOT);
    assert!(matches!(
        dom.form_state(a),
        Some(FormControlState::Text { value, placeholder, input_type, .. })
            if value == "hi" && placeholder == "name" && input_type == "text"
    ));
    let b = dom.get_element_by_id("b").unwrap_or(NodeId::ROOT);
    assert_eq!(
        dom.form_state(b),
        Some(&FormControlState::Checkbox { checked: true })
    );
    let c = dom.get_element_by_id("c").unwrap_or(NodeId::ROOT);
    assert!(matches!(
        dom.form_state(c),
        Some(FormControlState::Radio { checked: true, name }) if name == "g"
    ));
    let d = dom.get_element_by_id("d").unwrap_or(NodeId::ROOT);
    assert!(matches!(
        dom.form_state(d),
        Some(FormControlState::Text { value, input_type, .. }) if value == "secret" && input_type == "hidden"
    ));
    let ta = find_tag(&dom, NodeId::ROOT, "textarea").unwrap_or(NodeId::ROOT);
    assert!(matches!(
        dom.form_state(ta),
        Some(FormControlState::TextArea { value, .. }) if value == "line1\nline2"
    ));
    let select = find_tag(&dom, NodeId::ROOT, "select").unwrap_or(NodeId::ROOT);
    match dom.form_state(select) {
        Some(FormControlState::Select {
            selected_index,
            is_open,
            options,
        }) => {
            assert_eq!(*selected_index, 1);
            assert!(!*is_open);
            assert_eq!(options.len(), 2);
            assert_eq!(options.first().map(|o| o.value.as_str()), Some("1"));
            assert_eq!(options.first().map(|o| o.label.as_str()), Some("One"));
            assert_eq!(options.get(1).map(|o| o.selected), Some(true));
        }
        other => {
            let missing = other.is_none();
            assert!(missing, "unexpected state {other:?}");
        }
    }
}

#[test]
fn svg_and_mathml_namespaces() {
    let dom = parse_document(
        "<!DOCTYPE html><body><svg viewBox=\"0 0 10 10\"><path d=\"M0 0\"/><foreignObject><div>html</div></foreignObject><lineargradient></lineargradient></svg><math><mi>x</mi></math></body>",
    );
    let svg = find_tag(&dom, NodeId::ROOT, "svg").unwrap_or(NodeId::ROOT);
    assert_eq!(
        dom.element_data(svg).map(|e| e.namespace),
        Some(Namespace::Svg)
    );
    assert_eq!(dom.get_attribute(svg, "viewBox"), Some("0 0 10 10"));
    let path = find_tag(&dom, svg, "path").unwrap_or(NodeId::ROOT);
    assert_eq!(
        dom.element_data(path).map(|e| e.namespace),
        Some(Namespace::Svg)
    );
    // Self-closing foreign element pops immediately: next element is sibling.
    let fo = find_tag(&dom, svg, "foreignObject").unwrap_or(NodeId::ROOT);
    assert_eq!(
        dom.element_data(fo).map(|e| e.namespace),
        Some(Namespace::Svg)
    );
    let div = find_tag(&dom, fo, "div").unwrap_or(NodeId::ROOT);
    assert_eq!(
        dom.element_data(div).map(|e| e.namespace),
        Some(Namespace::Html)
    );
    let lg = find_tag(&dom, svg, "linearGradient").unwrap_or(NodeId::ROOT);
    assert_eq!(dom.tag_name(lg), Some("linearGradient"));
    assert_eq!(dom.parent(lg), Some(svg));
    assert!(find_tag(&dom, path, "div").is_none());
    let math = find_tag(&dom, NodeId::ROOT, "math").unwrap_or(NodeId::ROOT);
    assert_eq!(
        dom.element_data(math).map(|e| e.namespace),
        Some(Namespace::MathMl)
    );
    let mi = find_tag(&dom, math, "mi").unwrap_or(NodeId::ROOT);
    assert_eq!(dom.text_content(mi), "x");
    // CDATA inside foreign content becomes text.
    let cdata = parse_document("<svg><![CDATA[a < b & c]]></svg>");
    let svg2 = find_tag(&cdata, NodeId::ROOT, "svg").unwrap_or(NodeId::ROOT);
    assert_eq!(cdata.text_content(svg2), "a < b & c");
}

#[test]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
fn declarative_shadow_roots_attach_and_remove_templates() {
    let dom = parse_document(
        "<body><div id=\"host\"><template id=\"t\" shadowrootmode=\"open\"><span>Hi</span></template><b>Light</b></div><x-card><template shadowrootmode=\"closed\"><em>Closed</em></template></x-card><div id=\"bad\"><template shadowrootmode=\"bogus\"><i>Bad</i></template></div></body>",
    );
    let host = dom.get_element_by_id("host").unwrap();
    let root = dom.shadow_root(host).expect("open shadow root");
    assert_eq!(dom.shadow_root_mode(root), Some(ShadowRootMode::Open));
    assert_eq!(child_tags(&dom, root), vec!["span"]);
    assert_eq!(dom.text_content(root), "Hi");
    assert!(dom.get_element_by_id("t").is_none(), "template removed");
    assert_eq!(child_tags(&dom, host), vec!["b"]);
    assert_eq!(dom.text_content(host), "Light");

    let card = find_tag(&dom, NodeId::ROOT, "x-card").unwrap();
    let closed = dom.shadow_root(card).expect("closed shadow root");
    assert_eq!(dom.shadow_root_mode(closed), Some(ShadowRootMode::Closed));
    assert_eq!(dom.text_content(closed), "Closed");
    assert!(find_tag(&dom, closed, "template").is_none());

    let bad = dom.get_element_by_id("bad").unwrap();
    assert!(dom.shadow_root(bad).is_none());
    assert!(find_tag(&dom, bad, "template").is_some());
}

#[test]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
fn template_parses_gracefully() {
    let dom = parse_document(
        "<!DOCTYPE html><body><template id=t><div><span>x</span></div><table><tr><td>y</td></tr></table></template><p>after</p></body>",
    );
    let tpl = dom.get_element_by_id("t").unwrap_or(NodeId::ROOT);
    assert_eq!(dom.tag_name(tpl), Some("template"));
    let content = dom
        .template_content(tpl)
        .expect("template content fragment");
    assert!(
        dom.children(tpl).is_empty(),
        "template itself has no children"
    );
    assert!(find_tag(&dom, content, "span").is_some());
    assert!(find_tag(&dom, content, "td").is_some());
    let p = find_tag(&dom, NodeId::ROOT, "p").unwrap_or(NodeId::ROOT);
    assert_eq!(dom.text_content(p), "after");
    assert_eq!(dom.parent(p), Some(body(&dom)));
    assert!(dom.to_html().contains("<template id=\"t\"><div>"));
    let unclosed = parse_document("<template><b>bold");
    assert!(unclosed.to_html().contains("bold"));
}

#[test]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
fn template_contents_extract_nested_and_fragments() {
    let dom = parse_document(
        "<body><template id=t><p class=x>one</p><template id=inner><b>two</b></template></template><div id=after></div></body>",
    );
    let tpl = dom.get_element_by_id("t").expect("template");
    let content = dom.template_content(tpl).expect("content");
    assert!(dom.children(tpl).is_empty());
    let child_tags: Vec<&str> = dom
        .children(content)
        .into_iter()
        .filter_map(|id| dom.tag_name(id))
        .collect();
    assert_eq!(child_tags, vec!["p", "template"]);
    let inner = find_tag(&dom, content, "template").expect("inner template");
    let inner_content = dom.template_content(inner).expect("inner content");
    assert_eq!(dom.text_content(inner_content), "two");
    let p = find_tag(&dom, content, "p").expect("p");
    assert_eq!(dom.text_content(p), "one");
    assert!(dom.get_element_by_id("inner").is_none());
    assert!(
        dom.to_html()
            .contains("<template id=\"t\"><p class=\"x\">one</p>")
    );

    // Fragment parsing into a template writes to its contents.
    let mut dom2 = parse_document("<body><template id=t></template></body>");
    let tpl2 = dom2.get_element_by_id("t").expect("template");
    parse_fragment_into(&mut dom2, tpl2, "<span>frag</span>");
    assert!(dom2.children(tpl2).is_empty());
    let content2 = dom2.template_content(tpl2).expect("content");
    assert_eq!(dom2.text_content(content2), "frag");
}

#[test]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
fn inert_html_document_and_xml_parser() {
    let mut dom = DomTree::new();
    let main_p = dom.create_element("p");
    dom.set_attribute(main_p, "id", "same");
    dom.append_child(NodeId::ROOT, main_p);

    let doc = parse_inert_html_document(
        &mut dom,
        "<!doctype html><title>T</title><p id=same>doc</p>",
    );
    assert!(matches!(
        dom.node(doc).map(|n| &n.data),
        Some(NodeData::Document { .. })
    ));
    assert_eq!(dom.owner_document_of(doc), Some(doc));
    let doc_p = dom.get_element_by_id_in(doc, "same").expect("doc p");
    assert_ne!(doc_p, main_p);
    assert_eq!(dom.text_content(doc_p), "doc");
    assert_eq!(dom.owner_document_of(doc_p), Some(doc));
    assert_eq!(dom.get_element_by_id("same"), Some(main_p));

    // Repeated inert documents stay scoped and do not clobber main ids.
    let doc2 = parse_inert_html_document(&mut dom, "<p id=same>doc2</p>");
    let doc2_p = dom.get_element_by_id_in(doc2, "same").expect("doc2 p");
    assert_ne!(dom.text_content(doc2_p), "doc");
    assert_eq!(dom.get_element_by_id("same"), Some(main_p));

    let xml = parse_xml_document(
        &mut dom,
        "<?xml version=\"1.0\"?><root attr=\"A\"><item id=\"x\">hi &amp; <![CDATA[<raw>]]></item></root>",
        "application/xml",
    );
    let root = dom
        .descendants(xml)
        .into_iter()
        .find(|id| dom.is_element(*id));
    let root = root.expect("xml root");
    assert_eq!(dom.tag_name(root), Some("root"));
    assert_eq!(
        dom.element_data(root).map(|e| e.namespace),
        Some(Namespace::Xml)
    );
    let item = dom.get_element_by_id_in(xml, "x").expect("item");
    assert_eq!(dom.get_attribute(item, "id"), Some("x"));
    assert_eq!(dom.text_content(item), "hi & <raw>");
    assert_eq!(dom.get_attribute(root, "attr"), Some("A"));

    let svg = parse_xml_document(&mut dom, "<svg><rect width=\"2\"/></svg>", "image/svg+xml");
    let svg_root = dom
        .descendants(svg)
        .into_iter()
        .find(|id| dom.is_element(*id))
        .expect("svg");
    assert_eq!(
        dom.element_data(svg_root).map(|e| e.namespace),
        Some(Namespace::Svg)
    );
    assert_eq!(dom.tag_name(svg_root), Some("svg"));

    let bad = parse_xml_document(&mut dom, "<root><a></root>", "text/xml");
    let err = dom
        .descendants(bad)
        .into_iter()
        .find(|id| dom.is_element(*id))
        .expect("parsererror");
    assert_eq!(dom.tag_name(err), Some("parsererror"));
}
