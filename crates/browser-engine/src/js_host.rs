//! [`browser_js::DomHostBridge`] implementation over the real arena DOM,
//! network client, CSP and per-origin in-memory `localStorage`.

use browser_common::url::origin_of;
use browser_common::{Color, NodeId, Point, Rect, ResourceType, Size, Url};
use browser_css::{
    AlignItems, BoxSizing, ComputedStyle, Cursor, Display, FlexDirection, FlexWrap, FontStyle,
    JustifyContent, LengthValue, LineHeight, Overflow, Position, StyleTree, TextAlign,
    TextTransform, Token, Visibility, WhiteSpace,
};
use browser_dom::{DomTree, FormControlState, Namespace, NodeData, QuirksMode};
use browser_js::{DomHostBridge, FetchBridgeRequest, FetchBridgeResponse};
use browser_layout::LayoutTree;
use browser_net::{Cookie, CookieJar, CspPolicy, FetchRequest, NetClient};
use rustc_hash::FxHashMap;
use std::time::{SystemTime, UNIX_EPOCH};

/// Navigation or history mutation requested by JavaScript, applied by the
/// engine after the script/event dispatch returns.
#[derive(Debug, Clone)]
pub(crate) enum NavRequest {
    Navigate(Url),
    PushState(Url),
    ReplaceState(Url),
    Back,
    Forward,
}

/// Page scroll request queued by `window.scrollTo` / `window.scrollBy`.
///
/// Applied by `PageEngine` after the current JS callback returns so the host
/// bridge remains synchronous and non-reentrant.
#[derive(Debug, Clone, Copy)]
pub(crate) enum ScrollRequest {
    To { x: f32, y: f32 },
    By { dx: f32, dy: f32 },
}

/// Inline `<script type="importmap">` mapping resolved against the document
/// base URL. Supports exact keys and trailing-`/` prefix keys.
#[derive(Debug, Clone, Default)]
pub(crate) struct ImportMap {
    entries: Vec<(String, String)>,
}

impl ImportMap {
    /// Parses all inline import-map scripts in document order.
    pub(crate) fn parse(dom: &DomTree, base: &Url) -> Self {
        let mut entries = Vec::new();
        for node in dom.descendants(NodeId::ROOT) {
            if !dom
                .tag_name(node)
                .is_some_and(|tag| tag.eq_ignore_ascii_case("script"))
            {
                continue;
            }
            let script_type = dom
                .get_attribute(node, "type")
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if script_type != "importmap" {
                continue;
            }
            let text = dom.text_content(node);
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
                continue;
            };
            let Some(imports) = value.get("imports").and_then(|v| v.as_object()) else {
                continue;
            };
            for (key, raw_target) in imports {
                let Some(raw_target) = raw_target.as_str() else {
                    continue;
                };
                let key = key.trim();
                let raw_target = raw_target.trim();
                if key.is_empty() || raw_target.is_empty() {
                    continue;
                }
                let Ok(mut target) = Url::parse(raw_target).or_else(|_| base.join(raw_target))
                else {
                    continue;
                };
                if key.ends_with('/') && !target.path().ends_with('/') {
                    target.set_path(&format!("{}/", target.path()));
                }
                entries.push((key.to_string(), target.to_string()));
            }
        }
        Self { entries }
    }

    /// Resolves `specifier` using exact keys first, then the longest matching
    /// trailing-`/` prefix key.
    pub(crate) fn resolve(&self, specifier: &str) -> Option<String> {
        let spec = specifier.trim();
        if let Some((_, target)) = self.entries.iter().find(|(key, _)| key == spec) {
            return Some(target.clone());
        }
        let mut best: Option<(&str, &str)> = None;
        for (key, target) in &self.entries {
            if !key.ends_with('/') || !spec.starts_with(key.as_str()) {
                continue;
            }
            if best.is_none_or(|(best_key, _)| key.len() > best_key.len()) {
                best = Some((key.as_str(), target.as_str()));
            }
        }
        let (key, target) = best?;
        Some(format!("{target}{}", &spec[key.len()..]))
    }
}

/// Per-origin key for the engine's in-memory `localStorage` map.
pub(crate) fn local_storage_key(url: &Url) -> String {
    origin_of(url).unwrap_or_else(|| format!("opaque:{}", url.scheme()))
}

/// Host bridge passed to [`browser_js::JsEngine`] callbacks.
pub(crate) struct JsHost<'a> {
    pub dom: &'a mut DomTree,
    pub net: NetClient,
    pub current_url: Url,
    pub nav_requests: Vec<NavRequest>,
    pub title: Option<String>,
    pub active: Option<NodeId>,
    pub local_storage: &'a mut FxHashMap<String, String>,
    pub cookies: &'a mut CookieJar,
    pub import_map: &'a ImportMap,
    pub layout: &'a LayoutTree,
    pub styles: &'a StyleTree,
    pub csp: Option<CspPolicy>,
    pub cancellation: Option<browser_net::CancellationToken>,
    pub viewport: Size,
    pub scale_factor: f32,
    pub zoom: f32,
    pub prefers_dark: bool,
    pub scroll: Point,
    pub scroll_requests: Vec<ScrollRequest>,
    /// Script elements that became connected during DOM mutations.
    pub dynamic_scripts: Vec<NodeId>,
    /// Image elements that became connected or had `src` updated.
    pub dynamic_images: Vec<NodeId>,
}

fn namespace_from_str(namespace: &str) -> Namespace {
    match namespace {
        "http://www.w3.org/2000/svg" => Namespace::Svg,
        "http://www.w3.org/1998/Math/MathML" => Namespace::MathMl,
        "http://www.w3.org/1999/xhtml" | "" => Namespace::Html,
        _ => Namespace::Xml,
    }
}

fn resolve_against(base: &Url, raw: &str) -> Option<Url> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    if let Ok(abs) = Url::parse(raw) {
        return Some(abs);
    }
    base.join(raw).ok()
}

fn same_origin(a: &Url, b: &Url) -> bool {
    match (origin_of(a), origin_of(b)) {
        (Some(left), Some(right)) => left == right,
        (None, None) => a.scheme() == b.scheme(),
        _ => false,
    }
}

fn style_declarations(style: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for declaration in style.split(';') {
        let Some((name, value)) = declaration.split_once(':') else {
            continue;
        };
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        out.push((name.to_string(), value.trim().to_string()));
    }
    out
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn normalized_cookie_host(url: &Url) -> Option<String> {
    let host = url.host_str()?.trim().to_ascii_lowercase();
    let host = host
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(&host)
        .trim_end_matches('.')
        .to_string();
    if host.is_empty() { None } else { Some(host) }
}

fn cookie_domain_matches(host: &str, domain: &str, host_only: bool) -> bool {
    if host.is_empty() || domain.is_empty() {
        return false;
    }
    if host == domain {
        return true;
    }
    if host_only {
        return false;
    }
    host.len() > domain.len()
        && host.ends_with(domain)
        && host.as_bytes()[host.len() - domain.len() - 1] == b'.'
}

fn cookie_path_matches(request_path: &str, cookie_path: &str) -> bool {
    if request_path == cookie_path {
        return true;
    }
    if !request_path.starts_with(cookie_path) {
        return false;
    }
    cookie_path.ends_with('/') || request_path[cookie_path.len()..].starts_with('/')
}

fn format_number(value: f32) -> String {
    if !value.is_finite() {
        return "0".to_string();
    }
    if (value - value.round()).abs() < 0.0005 {
        return format!("{}", value.round() as i64);
    }
    let text = format!("{value:.4}");
    let trimmed = text.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-" {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

fn format_color(color: Color) -> String {
    if color.a == 255 {
        format!("rgb({}, {}, {})", color.r, color.g, color.b)
    } else {
        let alpha = f32::from(color.a) / 255.0;
        format!(
            "rgba({}, {}, {}, {})",
            color.r,
            color.g,
            color.b,
            format_number(alpha)
        )
    }
}

fn format_length(value: &LengthValue) -> Option<String> {
    match value {
        LengthValue::Auto => Some("auto".to_string()),
        LengthValue::Px(px) => Some(format!("{}px", format_number(*px))),
        LengthValue::Percent(percent) => Some(format!("{}%", format_number(*percent))),
        LengthValue::Calc(calc) => Some(format!(
            "calc({}px + {}%)",
            format_number(calc.px),
            format_number(calc.percent)
        )),
        LengthValue::Keyword(keyword) => Some(keyword.clone()),
        LengthValue::Math(_) => None,
    }
}

fn format_tokens(tokens: &[Token]) -> String {
    let mut out = String::new();
    for token in tokens {
        match token {
            Token::Ident(value) => out.push_str(value),
            Token::Function(name) => {
                out.push_str(name);
                out.push('(');
            }
            Token::AtKeyword(name) => {
                out.push('@');
                out.push_str(name);
            }
            Token::Hash(value) => {
                out.push('#');
                out.push_str(value);
            }
            Token::String(value) => {
                out.push('"');
                out.push_str(value);
                out.push('"');
            }
            Token::Url(value) => {
                out.push_str("url(");
                out.push_str(value);
                out.push(')');
            }
            Token::Number(value) => out.push_str(&format_number(*value)),
            Token::Percentage(value) => {
                out.push_str(&format_number(*value));
                out.push('%');
            }
            Token::Dimension(value, unit) => {
                out.push_str(&format_number(*value));
                out.push_str(unit);
            }
            Token::Delim(ch) => out.push(*ch),
            Token::Whitespace => out.push(' '),
            Token::Colon => out.push(':'),
            Token::Semicolon => out.push(';'),
            Token::Comma => out.push(','),
            Token::LBracket => out.push('['),
            Token::RBracket => out.push(']'),
            Token::LParen => out.push('('),
            Token::RParen => out.push(')'),
            Token::LBrace => out.push('{'),
            Token::RBrace => out.push('}'),
            Token::Cdo | Token::Cdc | Token::Eof => {}
        }
    }
    out.trim().to_string()
}

fn display_name(display: Display) -> &'static str {
    match display {
        Display::Block => "block",
        Display::Inline => "inline",
        Display::InlineBlock => "inline-block",
        Display::Flex => "flex",
        Display::InlineFlex => "inline-flex",
        Display::Grid => "grid",
        Display::InlineGrid => "inline-grid",
        Display::None => "none",
        Display::ListItem => "list-item",
        Display::Table => "table",
        Display::InlineTable => "inline-table",
        Display::TableRow => "table-row",
        Display::TableRowGroup => "table-row-group",
        Display::TableHeaderGroup => "table-header-group",
        Display::TableFooterGroup => "table-footer-group",
        Display::TableCell => "table-cell",
        Display::TableColumn => "table-column",
        Display::TableColumnGroup => "table-column-group",
        Display::TableCaption => "table-caption",
        Display::FlowRoot => "flow-root",
        Display::Contents => "contents",
    }
}

fn position_name(position: Position) -> &'static str {
    match position {
        Position::Static => "static",
        Position::Relative => "relative",
        Position::Absolute => "absolute",
        Position::Fixed => "fixed",
        Position::Sticky => "sticky",
    }
}

fn visibility_name(visibility: Visibility) -> &'static str {
    match visibility {
        Visibility::Visible => "visible",
        Visibility::Hidden => "hidden",
        Visibility::Collapse => "collapse",
    }
}

fn overflow_name(overflow: Overflow) -> &'static str {
    match overflow {
        Overflow::Visible => "visible",
        Overflow::Hidden => "hidden",
        Overflow::Scroll => "scroll",
        Overflow::Clip => "clip",
        Overflow::Auto => "auto",
    }
}

fn flex_direction_name(direction: FlexDirection) -> &'static str {
    match direction {
        FlexDirection::Row => "row",
        FlexDirection::RowReverse => "row-reverse",
        FlexDirection::Column => "column",
        FlexDirection::ColumnReverse => "column-reverse",
    }
}

fn flex_wrap_name(wrap: FlexWrap) -> &'static str {
    match wrap {
        FlexWrap::Nowrap => "nowrap",
        FlexWrap::Wrap => "wrap",
        FlexWrap::WrapReverse => "wrap-reverse",
    }
}

fn justify_content_name(value: JustifyContent) -> &'static str {
    match value {
        JustifyContent::FlexStart => "flex-start",
        JustifyContent::FlexEnd => "flex-end",
        JustifyContent::Center => "center",
        JustifyContent::SpaceBetween => "space-between",
        JustifyContent::SpaceAround => "space-around",
        JustifyContent::SpaceEvenly => "space-evenly",
        JustifyContent::Start => "start",
        JustifyContent::End => "end",
        JustifyContent::Left => "left",
        JustifyContent::Right => "right",
    }
}

fn align_items_name(value: AlignItems) -> &'static str {
    match value {
        AlignItems::Stretch => "stretch",
        AlignItems::FlexStart => "flex-start",
        AlignItems::FlexEnd => "flex-end",
        AlignItems::Center => "center",
        AlignItems::Baseline => "baseline",
        AlignItems::Start => "start",
        AlignItems::End => "end",
        AlignItems::SelfStart => "self-start",
        AlignItems::SelfEnd => "self-end",
    }
}

fn box_sizing_name(value: BoxSizing) -> &'static str {
    match value {
        BoxSizing::ContentBox => "content-box",
        BoxSizing::BorderBox => "border-box",
    }
}

fn font_style_name(value: FontStyle) -> &'static str {
    match value {
        FontStyle::Normal => "normal",
        FontStyle::Italic => "italic",
        FontStyle::Oblique => "oblique",
    }
}

fn text_align_name(value: TextAlign) -> &'static str {
    match value {
        TextAlign::Start => "start",
        TextAlign::End => "end",
        TextAlign::Left => "left",
        TextAlign::Right => "right",
        TextAlign::Center => "center",
        TextAlign::WebkitCenter => "-webkit-center",
        TextAlign::Justify => "justify",
    }
}

fn text_transform_name(value: TextTransform) -> &'static str {
    match value {
        TextTransform::None => "none",
        TextTransform::Uppercase => "uppercase",
        TextTransform::Lowercase => "lowercase",
        TextTransform::Capitalize => "capitalize",
    }
}

fn white_space_name(value: WhiteSpace) -> &'static str {
    match value {
        WhiteSpace::Normal => "normal",
        WhiteSpace::Nowrap => "nowrap",
        WhiteSpace::Pre => "pre",
        WhiteSpace::PreWrap => "pre-wrap",
        WhiteSpace::PreLine => "pre-line",
        WhiteSpace::BreakSpaces => "break-spaces",
    }
}

fn cursor_name(value: Cursor) -> &'static str {
    match value {
        Cursor::Auto => "auto",
        Cursor::Default => "default",
        Cursor::Pointer => "pointer",
        Cursor::Text => "text",
        Cursor::Move => "move",
        Cursor::Wait => "wait",
        Cursor::Help => "help",
        Cursor::Crosshair => "crosshair",
        Cursor::NotAllowed => "not-allowed",
        Cursor::Grab => "grab",
        Cursor::Grabbing => "grabbing",
        Cursor::Progress => "progress",
        Cursor::VerticalText => "vertical-text",
    }
}

fn computed_style_value_for(
    style: &ComputedStyle,
    layout_rect: Option<Rect>,
    property: &str,
) -> Option<String> {
    let prop = property.trim().to_ascii_lowercase();
    let box_model = &style.box_model;
    match prop.as_str() {
        "display" => Some(display_name(box_model.display).to_string()),
        "position" => Some(position_name(box_model.position).to_string()),
        "visibility" => Some(visibility_name(style.inherited.visibility).to_string()),
        "overflow" => {
            let x = overflow_name(box_model.overflow_x);
            let y = overflow_name(box_model.overflow_y);
            Some(if x == y {
                x.to_string()
            } else {
                format!("{x} {y}")
            })
        }
        "overflow-x" => Some(overflow_name(box_model.overflow_x).to_string()),
        "overflow-y" => Some(overflow_name(box_model.overflow_y).to_string()),
        "flex-direction" => Some(flex_direction_name(style.flex.direction).to_string()),
        "flex-wrap" => Some(flex_wrap_name(style.flex.wrap).to_string()),
        "justify-content" => Some(justify_content_name(style.flex.justify_content).to_string()),
        "align-items" => Some(align_items_name(style.flex.align_items).to_string()),
        "flex-grow" => Some(format_number(style.flex.grow)),
        "flex-shrink" => Some(format_number(style.flex.shrink)),
        "flex-basis" => format_length(&style.flex.basis),
        "order" => Some(style.flex.order.to_string()),
        "row-gap" => format_length(&style.flex.row_gap),
        "column-gap" => format_length(&style.flex.column_gap),
        "z-index" => Some(
            box_model
                .z_index
                .map_or_else(|| "auto".to_string(), |value| value.to_string()),
        ),
        "opacity" => Some(format_number(box_model.opacity)),
        "color" => Some(format_color(style.inherited.color)),
        "background-color" => Some(format_color(box_model.background_color)),
        "width" => layout_rect
            .map(|rect| format!("{}px", format_number(rect.width)))
            .or_else(|| format_length(&box_model.width)),
        "height" => layout_rect
            .map(|rect| format!("{}px", format_number(rect.height)))
            .or_else(|| format_length(&box_model.height)),
        "min-width" => format_length(&box_model.min_width),
        "max-width" => format_length(&box_model.max_width),
        "min-height" => format_length(&box_model.min_height),
        "max-height" => format_length(&box_model.max_height),
        "padding-top" => format_length(&box_model.padding.top),
        "padding-right" => format_length(&box_model.padding.right),
        "padding-bottom" => format_length(&box_model.padding.bottom),
        "padding-left" => format_length(&box_model.padding.left),
        "margin-top" => format_length(&box_model.margin.top),
        "margin-right" => format_length(&box_model.margin.right),
        "margin-bottom" => format_length(&box_model.margin.bottom),
        "margin-left" => format_length(&box_model.margin.left),
        "box-sizing" => Some(box_sizing_name(box_model.box_sizing).to_string()),
        "font-size" => Some(format!("{}px", format_number(style.inherited.font_size))),
        "font-weight" => Some(style.inherited.font_weight.to_string()),
        "font-style" => Some(font_style_name(style.inherited.font_style).to_string()),
        "font-family" => Some(style.inherited.font_family.join(", ")),
        "line-height" => Some(match style.inherited.line_height {
            LineHeight::Normal => "normal".to_string(),
            LineHeight::Number(value) => format_number(value),
            LineHeight::Px(value) => format!("{}px", format_number(value)),
        }),
        "text-align" => Some(text_align_name(style.inherited.text_align).to_string()),
        "text-transform" => Some(text_transform_name(style.inherited.text_transform).to_string()),
        "text-decoration" => {
            let decoration = style.inherited.text_decoration;
            if decoration.is_none() {
                Some("none".to_string())
            } else {
                let mut parts = Vec::new();
                if decoration.underline {
                    parts.push("underline");
                }
                if decoration.overline {
                    parts.push("overline");
                }
                if decoration.line_through {
                    parts.push("line-through");
                }
                Some(parts.join(" "))
            }
        }
        "white-space" => Some(white_space_name(style.inherited.white_space).to_string()),
        "cursor" => Some(cursor_name(style.inherited.cursor).to_string()),
        "pointer-events" => Some(
            match box_model.pointer_events {
                browser_css::PointerEvents::Auto => "auto",
                browser_css::PointerEvents::None => "none",
            }
            .to_string(),
        ),
        _ if prop.starts_with("--") => style.inherited.custom_props.get(&prop).map(format_tokens),
        _ => None,
    }
}

impl JsHost<'_> {
    fn is_connected(&self, node: NodeId) -> bool {
        self.dom.is_connected(node)
    }

    fn tag_is(&self, node: NodeId, want: &str) -> bool {
        self.dom
            .tag_name(node)
            .is_some_and(|tag| tag.eq_ignore_ascii_case(want))
    }

    fn max_scroll(&self) -> Point {
        let viewport = self.layout.viewport();
        let content = self.layout.content_size();
        Point::new(
            (content.width - viewport.width).max(0.0),
            (content.height - viewport.height).max(0.0),
        )
    }

    fn cookie_matches_url(&self, cookie: &Cookie, now: u64) -> bool {
        if cookie.http_only || cookie.expires.is_some_and(|expires| expires <= now) {
            return false;
        }
        let Some(host) = normalized_cookie_host(&self.current_url) else {
            return false;
        };
        if cookie.secure && !self.current_url.scheme().eq_ignore_ascii_case("https") {
            return false;
        }
        if !cookie_domain_matches(&host, &cookie.domain, cookie.host_only) {
            return false;
        }
        let path = {
            let path = self.current_url.path();
            if path.is_empty() { "/" } else { path }
        };
        cookie_path_matches(path, &cookie.path)
    }

    /// Records `<script>`/`<img>` nodes that just became connected (or whose
    /// subtree was inserted) so the engine can execute/fetch them after the
    /// current JS turn returns without re-entering the JS engine.
    fn note_dynamic_nodes(&mut self, root: NodeId) {
        if !self.is_connected(root) || self.dom.node(root).is_none() {
            return;
        }
        let mut scripts = Vec::new();
        let mut images = Vec::new();
        let mut stack = vec![root];
        let mut guard = 0usize;
        while let Some(node) = stack.pop() {
            if guard >= 200_000 {
                break;
            }
            guard += 1;
            if self.tag_is(node, "script") {
                scripts.push(node);
            } else if self.tag_is(node, "img") || self.tag_is(node, "svg") {
                images.push(node);
            }
            for child in self.dom.child_ids(node) {
                stack.push(child);
            }
        }
        self.dynamic_scripts.extend(scripts);
        self.dynamic_images.extend(images);
    }

    /// Keep the DOM `<title>` element in sync with `document.title` so that
    /// `document.title` reads, `--dump-dom` and serialization reflect script
    /// updates. Creates `<head>`/`<html>` wrappers when missing.
    fn sync_title_element(&mut self, title: &str) {
        let mut existing_title = None;
        for node in self.dom.descendants(NodeId::ROOT) {
            if self
                .dom
                .tag_name(node)
                .is_some_and(|tag| tag.eq_ignore_ascii_case("title"))
            {
                existing_title = Some(node);
                break;
            }
        }
        let title_node = match existing_title {
            Some(node) => node,
            None => {
                let mut head = None;
                let mut html = None;
                for node in self.dom.descendants(NodeId::ROOT) {
                    let Some(tag) = self.dom.tag_name(node) else {
                        continue;
                    };
                    if head.is_none() && tag.eq_ignore_ascii_case("head") {
                        head = Some(node);
                    }
                    if html.is_none() && tag.eq_ignore_ascii_case("html") {
                        html = Some(node);
                    }
                }
                let head = match head {
                    Some(head) => head,
                    None => {
                        let new_head = self.dom.create_element("head");
                        match html {
                            Some(html) => self.dom.append_child(html, new_head),
                            None => {
                                let new_html = self.dom.create_element("html");
                                self.dom.append_child(NodeId::ROOT, new_html);
                                self.dom.append_child(new_html, new_head);
                            }
                        }
                        new_head
                    }
                };
                let new_title = self.dom.create_element("title");
                self.dom.append_child(head, new_title);
                new_title
            }
        };
        for child in self.dom.child_ids(title_node) {
            self.dom.destroy_subtree(child);
        }
        if title.is_empty() {
            self.dom.bump_generation();
        } else {
            let text_node = self.dom.create_text(title);
            self.dom.append_child(title_node, text_node);
        }
    }
}

fn write_style_attribute(host: &mut JsHost<'_>, node: NodeId, declarations: &[(String, String)]) {
    if declarations.is_empty() {
        host.dom.remove_attribute(node, "style");
        return;
    }
    let joined = declarations
        .iter()
        .map(|(name, value)| format!("{name}: {value}"))
        .collect::<Vec<_>>()
        .join("; ");
    host.dom.set_attribute(node, "style", &joined);
}

impl DomHostBridge for JsHost<'_> {
    fn get_element_by_id(&mut self, id: &str) -> Option<NodeId> {
        self.dom.get_element_by_id(id)
    }

    fn query_selector(&mut self, selector: &str) -> Option<NodeId> {
        browser_css::query_selector(self.dom, selector)
    }

    fn query_selector_all(&mut self, selector: &str) -> Vec<NodeId> {
        browser_css::query_selector_all(self.dom, selector)
    }

    fn get_elements_by_class_name(&mut self, class: &str) -> Vec<NodeId> {
        let want = class.trim();
        if want.is_empty() {
            return Vec::new();
        }
        self.dom
            .descendants(NodeId::ROOT)
            .into_iter()
            .filter(|node| {
                self.dom
                    .get_attribute(*node, "class")
                    .is_some_and(|value| value.split_whitespace().any(|token| token == want))
            })
            .collect()
    }

    fn node_rect(&mut self, node: NodeId) -> Option<Rect> {
        if !self.is_connected(node) || self.dom.node(node).is_none() {
            return None;
        }
        self.layout.node_rect(node)
    }

    fn node_content_rect(&mut self, node: NodeId) -> Option<Rect> {
        if !self.is_connected(node) || self.dom.node(node).is_none() {
            return None;
        }
        self.layout.node_content_rect(node)
    }

    fn node_client_rects(&mut self, node: NodeId) -> Vec<Rect> {
        if !self.is_connected(node) || self.dom.node(node).is_none() {
            return Vec::new();
        }
        let fragments = self.layout.node_fragments(node);
        if fragments.is_empty() {
            self.layout.node_rect(node).into_iter().collect()
        } else {
            fragments
        }
    }

    fn scroll_offset(&mut self) -> (f32, f32) {
        (self.scroll.x, self.scroll.y)
    }

    fn scroll_to(&mut self, x: f32, y: f32) -> bool {
        let raw_x = if x.is_finite() { x } else { self.scroll.x };
        let raw_y = if y.is_finite() { y } else { self.scroll.y };
        let max = self.max_scroll();
        self.scroll = Point::new(raw_x.clamp(0.0, max.x), raw_y.clamp(0.0, max.y));
        // Queue the unclamped target: classic scripts run before initial
        // layout, so the final clamp must happen when PageEngine applies it.
        self.scroll_requests
            .push(ScrollRequest::To { x: raw_x, y: raw_y });
        true
    }

    fn scroll_by(&mut self, dx: f32, dy: f32) -> bool {
        let dx = if dx.is_finite() { dx } else { 0.0 };
        let dy = if dy.is_finite() { dy } else { 0.0 };
        let max = self.max_scroll();
        let x = (self.scroll.x + dx).clamp(0.0, max.x);
        let y = (self.scroll.y + dy).clamp(0.0, max.y);
        self.scroll = Point::new(x, y);
        self.scroll_requests.push(ScrollRequest::By { dx, dy });
        true
    }

    fn get_elements_by_tag_name(&mut self, tag: &str) -> Vec<NodeId> {
        let want = tag.trim();
        self.dom
            .descendants(NodeId::ROOT)
            .into_iter()
            .filter(|node| {
                self.dom
                    .tag_name(*node)
                    .is_some_and(|name| want == "*" || name.eq_ignore_ascii_case(want))
            })
            .collect()
    }

    fn create_element(&mut self, tag: &str) -> NodeId {
        self.dom.create_element(&tag.to_ascii_lowercase())
    }

    fn create_element_ns(&mut self, tag: &str, namespace: &str) -> NodeId {
        let ns = namespace_from_str(namespace);
        let local = if ns == Namespace::Html {
            tag.to_ascii_lowercase()
        } else {
            tag.to_string()
        };
        self.dom.create_element_ns(&local, ns)
    }

    fn namespace_uri(&mut self, node: NodeId) -> Option<String> {
        self.dom
            .element_data(node)
            .map(|element| match element.namespace {
                Namespace::Html => "http://www.w3.org/1999/xhtml".to_string(),
                Namespace::Svg => "http://www.w3.org/2000/svg".to_string(),
                Namespace::MathMl => "http://www.w3.org/1998/Math/MathML".to_string(),
                Namespace::Xml => String::new(),
            })
    }

    fn create_text_node(&mut self, text: &str) -> NodeId {
        self.dom.create_text(text)
    }

    fn create_element_in(&mut self, owner: NodeId, tag: &str) -> NodeId {
        self.dom
            .create_element_owned(owner, &tag.to_ascii_lowercase())
    }

    fn create_element_ns_in(&mut self, owner: NodeId, tag: &str, namespace: &str) -> NodeId {
        let ns = namespace_from_str(namespace);
        let local = if ns == Namespace::Html {
            tag.to_ascii_lowercase()
        } else {
            tag.to_string()
        };
        self.dom.create_element_ns_owned(owner, &local, ns)
    }

    fn create_text_in(&mut self, owner: NodeId, text: &str) -> NodeId {
        self.dom.create_text_owned(owner, text)
    }

    fn create_comment_in(&mut self, owner: NodeId, text: &str) -> Option<NodeId> {
        Some(self.dom.create_comment_owned(owner, text))
    }

    fn create_fragment(&mut self) -> Option<NodeId> {
        Some(self.dom.create_fragment())
    }

    fn create_fragment_in(&mut self, owner: NodeId) -> Option<NodeId> {
        Some(self.dom.create_fragment_in(owner))
    }

    fn create_document(&mut self) -> Option<NodeId> {
        Some(self.dom.create_document(QuirksMode::NoQuirks))
    }

    fn parse_html_document(&mut self, html: &str) -> Option<NodeId> {
        Some(browser_html::parse_inert_html_document(self.dom, html))
    }

    fn parse_xml_document(&mut self, text: &str, content_type: &str) -> Option<NodeId> {
        Some(browser_html::parse_xml_document(
            self.dom,
            text,
            content_type,
        ))
    }

    fn create_html_document(&mut self, title: &str) -> Option<NodeId> {
        let doc = self.dom.create_document(QuirksMode::NoQuirks);
        let html = self
            .dom
            .create_element_ns_owned(doc, "html", Namespace::Html);
        let head = self
            .dom
            .create_element_ns_owned(doc, "head", Namespace::Html);
        let body = self
            .dom
            .create_element_ns_owned(doc, "body", Namespace::Html);
        self.dom.append_child(doc, html);
        self.dom.append_child(html, head);
        self.dom.append_child(html, body);
        let title_node = self
            .dom
            .create_element_ns_owned(doc, "title", Namespace::Html);
        if !title.is_empty() {
            let text = self.dom.create_text_owned(doc, title);
            self.dom.append_child(title_node, text);
        }
        self.dom.append_child(head, title_node);
        Some(doc)
    }

    fn template_content(&mut self, node: NodeId) -> Option<NodeId> {
        self.dom.template_content(node)
    }

    fn node_kind(&mut self, node: NodeId) -> u8 {
        match self.dom.node(node).map(|n| &n.data) {
            Some(NodeData::Element(_)) => 1,
            Some(NodeData::Text(_)) => 3,
            Some(NodeData::Comment(_)) => 8,
            Some(NodeData::Document { .. }) => 9,
            Some(NodeData::Doctype { .. }) => 10,
            Some(NodeData::DocumentFragment) => 11,
            None => 0,
        }
    }

    fn is_defined(&mut self, node: NodeId) -> bool {
        self.dom.is_defined(node)
    }

    fn mark_defined(&mut self, node: NodeId) -> bool {
        self.dom.mark_defined(node)
    }

    fn owner_document(&mut self, node: NodeId) -> Option<NodeId> {
        self.dom.owner_document_of(node)
    }

    fn is_connected_node(&mut self, node: NodeId) -> bool {
        self.dom.is_connected(node)
    }

    fn tree_root(&mut self, node: NodeId) -> Option<NodeId> {
        self.dom.tree_root(node)
    }

    fn compare_document_position(&mut self, a: NodeId, b: NodeId) -> i32 {
        i32::from(self.dom.compare_document_position(a, b))
    }

    fn matches_selector(&mut self, node: NodeId, selector: &str) -> bool {
        browser_css::matches_selector(self.dom, node, selector)
    }

    fn query_selector_in(&mut self, root: NodeId, selector: &str) -> Option<NodeId> {
        browser_css::query_selector_in(self.dom, root, selector)
    }

    fn query_selector_all_in(&mut self, root: NodeId, selector: &str) -> Vec<NodeId> {
        browser_css::query_selector_all_in(self.dom, root, selector)
    }

    fn get_element_by_id_in(&mut self, root: NodeId, id: &str) -> Option<NodeId> {
        self.dom.get_element_by_id_in(root, id)
    }

    fn get_elements_by_tag_name_in(&mut self, root: NodeId, tag: &str) -> Vec<NodeId> {
        let want = tag.trim();
        self.dom
            .descendants(root)
            .into_iter()
            .filter(|node| {
                self.dom
                    .tag_name(*node)
                    .is_some_and(|name| want == "*" || name.eq_ignore_ascii_case(want))
            })
            .collect()
    }

    fn get_elements_by_class_name_in(&mut self, root: NodeId, class: &str) -> Vec<NodeId> {
        let want = class.trim();
        if want.is_empty() {
            return Vec::new();
        }
        self.dom
            .descendants(root)
            .into_iter()
            .filter(|node| {
                self.dom
                    .get_attribute(*node, "class")
                    .is_some_and(|value| value.split_whitespace().any(|token| token == want))
            })
            .collect()
    }

    fn outer_html(&mut self, node: NodeId) -> Option<String> {
        self.dom.node(node)?;
        Some(self.dom.to_html_subtree(node))
    }

    fn css_supports(&mut self, property: &str, value: &str) -> bool {
        browser_css::supports_declaration(property, value)
    }

    fn bump_generation(&mut self) {
        self.dom.bump_generation();
    }

    fn adopt_node(&mut self, node: NodeId, doc: NodeId) -> bool {
        self.dom.set_owner_document_recursive(node, doc)
    }

    fn set_active_element(&mut self, node: Option<NodeId>) -> bool {
        if let Some(target) = node {
            if !self.dom.is_element(target) || !self.dom.is_connected(target) {
                return false;
            }
        }
        let old = self.active;
        if let Some(prev) = old {
            if let Some(n) = self.dom.node_mut(prev) {
                n.flags.set_focused(false);
            }
        }
        self.active = node;
        if let Some(next) = node {
            if let Some(n) = self.dom.node_mut(next) {
                n.flags.set_focused(true);
            }
        }
        self.dom.bump_generation();
        true
    }

    fn append_child(&mut self, parent: NodeId, child: NodeId) -> bool {
        if self.dom.node(parent).is_none()
            || self.dom.node(child).is_none()
            || child == NodeId::ROOT
        {
            return false;
        }
        self.dom.append_child(parent, child);
        let attached = self.dom.parent(child) == Some(parent);
        if attached {
            self.note_dynamic_nodes(child);
        }
        attached
    }

    fn insert_before(&mut self, parent: NodeId, child: NodeId, reference: Option<NodeId>) -> bool {
        if self.dom.node(parent).is_none()
            || self.dom.node(child).is_none()
            || child == NodeId::ROOT
        {
            return false;
        }
        self.dom.insert_before(parent, child, reference);
        let attached = self.dom.parent(child) == Some(parent);
        if attached {
            self.note_dynamic_nodes(child);
        }
        attached
    }

    fn remove_child(&mut self, parent: NodeId, child: NodeId) -> bool {
        if self.dom.parent(child) != Some(parent) {
            return false;
        }
        self.dom.remove_child(parent, child);
        true
    }

    fn remove_node(&mut self, node: NodeId) -> bool {
        let Some(parent) = self.dom.parent(node) else {
            return false;
        };
        self.dom.remove_child(parent, node);
        true
    }

    fn parent_node(&mut self, node: NodeId) -> Option<NodeId> {
        self.dom.parent(node)
    }

    fn child_nodes(&mut self, node: NodeId) -> Vec<NodeId> {
        self.dom.child_ids(node)
    }

    fn next_sibling(&mut self, node: NodeId) -> Option<NodeId> {
        self.dom.next_sibling(node)
    }

    fn previous_sibling(&mut self, node: NodeId) -> Option<NodeId> {
        self.dom.prev_sibling(node)
    }

    fn text_content(&mut self, node: NodeId) -> Option<String> {
        let node_data = self.dom.node(node)?;
        match &node_data.data {
            NodeData::Text(text) | NodeData::Comment(text) => Some(text.clone()),
            _ => Some(self.dom.text_content(node)),
        }
    }

    fn set_text_content(&mut self, node: NodeId, text: &str) -> bool {
        let Some(data_kind) = self.dom.node(node).map(|n| match &n.data {
            NodeData::Text(_) => 0u8,
            NodeData::Comment(_) => 1,
            NodeData::Document { .. } | NodeData::Element(_) | NodeData::DocumentFragment => 2,
            _ => 3,
        }) else {
            return false;
        };
        match data_kind {
            0 | 1 => {
                if let Some(n) = self.dom.node_mut(node) {
                    match &mut n.data {
                        NodeData::Text(value) | NodeData::Comment(value) => {
                            *value = text.to_string();
                        }
                        _ => {}
                    }
                }
                self.dom.bump_generation();
            }
            2 => {
                // Detach (do not destroy) old children so JS can run
                // disconnectedCallback before dropping wrappers.
                for child in self.dom.child_ids(node) {
                    self.dom.remove_child(node, child);
                }
                if !text.is_empty() {
                    let owner = self.dom.owner_document_of(node).unwrap_or(NodeId::ROOT);
                    let text_node = self.dom.create_text_owned(owner, text);
                    self.dom.append_child(node, text_node);
                }
            }
            _ => return false,
        }
        true
    }

    fn tag_name(&mut self, node: NodeId) -> Option<String> {
        self.dom.tag_name(node).map(str::to_string)
    }

    fn inner_html(&mut self, node: NodeId) -> Option<String> {
        self.dom.inner_html(node)
    }

    fn set_inner_html(&mut self, node: NodeId, html: &str) -> bool {
        if self.dom.node(node).is_none() {
            return false;
        }
        browser_html::parse_fragment_into(self.dom, node, html);
        for child in self.dom.child_ids(node) {
            self.note_dynamic_nodes(child);
        }
        true
    }

    fn get_attribute(&mut self, node: NodeId, name: &str) -> Option<String> {
        self.dom.get_attribute(node, name).map(str::to_string)
    }

    fn get_attribute_names(&mut self, node: NodeId) -> Vec<String> {
        self.dom
            .attributes(node)
            .iter()
            .map(|attr| self.dom.resolve(attr.name).to_string())
            .collect()
    }

    fn set_attribute(&mut self, node: NodeId, name: &str, value: &str) -> bool {
        if !self.dom.is_element(node) {
            return false;
        }
        self.dom.set_attribute(node, name, value);
        if name.eq_ignore_ascii_case("src") && self.tag_is(node, "img") && self.is_connected(node) {
            self.dynamic_images.push(node);
        }
        true
    }

    fn remove_attribute(&mut self, node: NodeId, name: &str) -> bool {
        if !self.dom.is_element(node) {
            return false;
        }
        self.dom.remove_attribute(node, name);
        true
    }

    fn get_style(&mut self, node: NodeId, prop: &str) -> Option<String> {
        self.dom.node(node)?;
        let style = self.dom.get_attribute(node, "style").unwrap_or("");
        let want = prop.trim();
        style_declarations(style)
            .into_iter()
            .find_map(|(name, value)| {
                let matches = if want.starts_with("--") {
                    name == want
                } else {
                    name.eq_ignore_ascii_case(want)
                };
                matches.then_some(value)
            })
    }

    fn set_style(&mut self, node: NodeId, prop: &str, value: &str) -> bool {
        if !self.dom.is_element(node) {
            return false;
        }
        let prop = prop.trim();
        if prop.is_empty() {
            return false;
        }
        let value = value.trim();
        let existing = self
            .dom
            .get_attribute(node, "style")
            .unwrap_or("")
            .to_string();
        let mut declarations = style_declarations(&existing);
        let matches = |name: &str| {
            if prop.starts_with("--") {
                name == prop
            } else {
                name.eq_ignore_ascii_case(prop)
            }
        };
        if let Some(slot) = declarations.iter_mut().find(|(name, _)| matches(name)) {
            if value.is_empty() {
                declarations.retain(|(name, _)| !matches(name));
            } else {
                slot.1 = value.to_string();
            }
        } else if !value.is_empty() {
            declarations.push((prop.to_string(), value.to_string()));
        }
        write_style_attribute(self, node, &declarations);
        true
    }

    fn get_class_list(&mut self, node: NodeId) -> Option<String> {
        self.dom.get_attribute(node, "class").map(str::to_string)
    }

    fn set_class_list(&mut self, node: NodeId, classes: &str) -> bool {
        if !self.dom.is_element(node) {
            return false;
        }
        if classes.trim().is_empty() {
            self.dom.remove_attribute(node, "class");
        } else {
            self.dom.set_attribute(node, "class", classes);
        }
        true
    }

    fn event_parent(&mut self, node: NodeId) -> Option<NodeId> {
        self.dom.parent(node)
    }

    fn document_node(&mut self) -> NodeId {
        NodeId::ROOT
    }

    fn resolve_import_specifier(&mut self, specifier: &str, referrer: &str) -> Option<String> {
        let spec = specifier.trim();
        if spec.is_empty() {
            return None;
        }
        if let Some(mapped) = self.import_map.resolve(spec) {
            return Some(mapped);
        }
        let url_like = Url::parse(spec).is_ok()
            || spec.starts_with('/')
            || spec.starts_with('.')
            || spec.starts_with('#');
        if !url_like {
            return None;
        }
        let base = Url::parse(referrer)
            .ok()
            .unwrap_or_else(|| self.current_url.clone());
        base.join(spec).ok().map(|url| url.to_string())
    }

    fn get_document_cookie(&mut self) -> String {
        if !matches!(self.current_url.scheme(), "http" | "https") {
            return String::new();
        }
        let now = unix_now_secs();
        let mut matched: Vec<&Cookie> = self
            .cookies
            .cookies()
            .iter()
            .filter(|cookie| self.cookie_matches_url(cookie, now))
            .collect();
        matched.sort_by_key(|cookie| std::cmp::Reverse(cookie.path.len()));
        matched
            .iter()
            .map(|cookie| format!("{}={}", cookie.name, cookie.value))
            .collect::<Vec<_>>()
            .join("; ")
    }

    fn set_document_cookie(&mut self, cookie: &str) -> bool {
        if !matches!(self.current_url.scheme(), "http" | "https") {
            return false;
        }
        let now = unix_now_secs();
        let Some(mut parsed) = CookieJar::parse_set_cookie_at(cookie, &self.current_url, now)
        else {
            return false;
        };
        // `document.cookie` cannot create HttpOnly cookies; ignore the flag.
        parsed.http_only = false;
        self.cookies.store(parsed, now)
    }

    fn computed_style_value(&mut self, node: NodeId, property: &str) -> Option<String> {
        if !self.dom.is_element(node) || self.dom.node(node).is_none() {
            return None;
        }
        let style = self.styles.get(node)?;
        let layout_rect = if self.is_connected(node) {
            self.layout.node_content_rect(node)
        } else {
            None
        };
        computed_style_value_for(style, layout_rect, property)
    }

    fn fetch_module(&mut self, url: &str, source_url: &str) -> Result<FetchBridgeResponse, String> {
        let source = Url::parse(source_url)
            .ok()
            .unwrap_or_else(|| self.current_url.clone());
        let Some(target) = resolve_against(&source, url) else {
            return Err("invalid module URL".to_string());
        };
        if matches!(
            target.scheme(),
            "javascript" | "about" | "blob" | "filesystem"
        ) {
            return Err("blocked by same-origin policy".to_string());
        }
        let mut cross_origin = false;
        if matches!(source.scheme(), "http" | "https") {
            if !matches!(target.scheme(), "http" | "https" | "data") {
                return Err("blocked by same-origin policy".to_string());
            }
            if matches!(target.scheme(), "http" | "https") {
                cross_origin = origin_of(&source) != origin_of(&target);
            }
        }
        if let Some(csp) = &self.csp {
            if !csp.allows(ResourceType::Script, &target, &source) {
                return Err("blocked by Content-Security-Policy".to_string());
            }
        }
        let mut request = FetchRequest::document(target.clone())
            .with_resource_type(ResourceType::Script)
            .with_source_url(source.clone());
        if cross_origin {
            // Module script fetches default to same-origin credentials; a
            // cross-origin request must be made without credentials and must
            // be explicitly authorized by CORS response headers.
            request = request.with_credentials(false);
        }
        if let Some(token) = &self.cancellation {
            request = request.with_cancellation(token.clone());
        }
        match self.net.fetch_blocking(request) {
            Ok(response) => {
                if cross_origin {
                    let source_origin = origin_of(&source).unwrap_or_default();
                    let allowed =
                        response
                            .header("access-control-allow-origin")
                            .is_some_and(|value| {
                                value.split(',').any(|candidate| {
                                    let candidate = candidate.trim();
                                    candidate == "*"
                                        || (!source_origin.is_empty()
                                            && candidate.eq_ignore_ascii_case(&source_origin))
                                })
                            });
                    if !allowed {
                        return Err(format!(
                            "blocked by CORS policy: response for {} has no matching Access-Control-Allow-Origin header",
                            response.url
                        ));
                    }
                }
                Ok(FetchBridgeResponse {
                    status: response.status,
                    url: response.url.to_string(),
                    content_type: response.header("content-type").map(str::to_string),
                    body: response.body,
                    ok: (200..300).contains(&response.status),
                })
            }
            Err(error) => Err(error.to_string()),
        }
    }

    fn viewport_size(&mut self) -> (f32, f32) {
        let zoom = if self.zoom.is_finite() && self.zoom > 0.0 {
            self.zoom
        } else {
            1.0
        };
        (
            (self.viewport.width / zoom).max(1.0),
            (self.viewport.height / zoom).max(1.0),
        )
    }

    fn device_pixel_ratio(&mut self) -> f32 {
        let scale = if self.scale_factor.is_finite() && self.scale_factor > 0.0 {
            self.scale_factor
        } else {
            1.0
        };
        let zoom = if self.zoom.is_finite() && self.zoom > 0.0 {
            self.zoom
        } else {
            1.0
        };
        scale * zoom
    }

    fn prefers_dark(&mut self) -> bool {
        self.prefers_dark
    }

    fn prefers_reduced_motion(&mut self) -> bool {
        false
    }

    fn fetch(&mut self, req: &FetchBridgeRequest) -> Result<FetchBridgeResponse, String> {
        let source = req
            .source_url
            .as_deref()
            .and_then(|raw| Url::parse(raw).ok())
            .unwrap_or_else(|| self.current_url.clone());
        let Some(target) = resolve_against(&source, &req.url) else {
            return Err("invalid fetch URL".to_string());
        };
        if matches!(
            target.scheme(),
            "javascript" | "about" | "blob" | "filesystem"
        ) {
            return Err("blocked by same-origin policy".to_string());
        }
        if matches!(source.scheme(), "http" | "https") {
            if !matches!(target.scheme(), "http" | "https" | "data") {
                return Err("blocked by same-origin policy".to_string());
            }
            if matches!(target.scheme(), "http" | "https")
                && origin_of(&source) != origin_of(&target)
            {
                return Err("blocked by same-origin policy".to_string());
            }
        }
        if let Some(csp) = &self.csp {
            if !csp.allows(ResourceType::Xhr, &target, &source) {
                return Err("blocked by Content-Security-Policy".to_string());
            }
        }
        let method = req.method.trim().to_ascii_uppercase();
        let mut request = match method.as_str() {
            "GET" | "HEAD" => FetchRequest::get(target.clone()),
            "POST" => FetchRequest::post(
                target.clone(),
                req.body.clone().unwrap_or_default(),
                req.content_type
                    .as_deref()
                    .unwrap_or("application/x-www-form-urlencoded"),
            ),
            other => return Err(format!("unsupported fetch method: {other}")),
        }
        .with_resource_type(ResourceType::Xhr)
        .with_source_url(source);
        if let Some(token) = &self.cancellation {
            request = request.with_cancellation(token.clone());
        }
        match self.net.fetch_blocking(request) {
            Ok(response) => Ok(FetchBridgeResponse {
                status: response.status,
                url: response.url.to_string(),
                content_type: response.header("content-type").map(str::to_string),
                body: response.body,
                ok: (200..300).contains(&response.status),
            }),
            Err(error) => Err(error.to_string()),
        }
    }

    fn navigate(&mut self, url: &str) -> bool {
        let Some(target) = resolve_against(&self.current_url, url) else {
            return false;
        };
        if matches!(target.scheme(), "javascript") {
            return false;
        }
        if matches!(self.current_url.scheme(), "http" | "https")
            && matches!(target.scheme(), "file" | "about")
        {
            return false;
        }
        if !matches!(
            target.scheme(),
            "http" | "https" | "file" | "about" | "data"
        ) {
            return false;
        }
        self.current_url = target.clone();
        self.nav_requests.push(NavRequest::Navigate(target));
        true
    }

    fn current_url(&mut self) -> String {
        self.current_url.to_string()
    }

    fn push_state(&mut self, _state_json: &str, url: Option<&str>) -> bool {
        let target = match url {
            Some(raw) => match resolve_against(&self.current_url, raw) {
                Some(target) if same_origin(&self.current_url, &target) => target,
                _ => return false,
            },
            None => self.current_url.clone(),
        };
        self.current_url = target.clone();
        self.nav_requests.push(NavRequest::PushState(target));
        true
    }

    fn replace_state(&mut self, _state_json: &str, url: Option<&str>) -> bool {
        let target = match url {
            Some(raw) => match resolve_against(&self.current_url, raw) {
                Some(target) if same_origin(&self.current_url, &target) => target,
                _ => return false,
            },
            None => self.current_url.clone(),
        };
        self.current_url = target.clone();
        self.nav_requests.push(NavRequest::ReplaceState(target));
        true
    }

    fn history_back(&mut self) -> bool {
        self.nav_requests.push(NavRequest::Back);
        true
    }

    fn history_forward(&mut self) -> bool {
        self.nav_requests.push(NavRequest::Forward);
        true
    }

    fn local_storage_get(&mut self, key: &str) -> Option<String> {
        self.local_storage.get(key).cloned()
    }

    fn local_storage_set(&mut self, key: &str, value: &str) -> bool {
        self.local_storage
            .insert(key.to_string(), value.to_string());
        true
    }

    fn local_storage_remove(&mut self, key: &str) -> bool {
        self.local_storage.remove(key);
        true
    }

    fn local_storage_clear(&mut self) -> bool {
        self.local_storage.clear();
        true
    }

    fn local_storage_keys(&mut self) -> Vec<String> {
        self.local_storage.keys().cloned().collect()
    }

    fn console_log(&mut self, level: &str, message: &str) {
        tracing::debug!(target: "browser_engine::js", level, message, "console");
    }

    fn set_document_title(&mut self, title: &str) -> bool {
        self.sync_title_element(title);
        self.title = Some(title.to_string());
        true
    }

    fn active_element(&mut self) -> Option<NodeId> {
        self.active
    }

    fn get_value(&mut self, node: NodeId) -> Option<String> {
        if let Some(state) = self.dom.form_state(node) {
            match state {
                FormControlState::Text { value, .. } | FormControlState::TextArea { value, .. } => {
                    return Some(value.clone());
                }
                FormControlState::Select {
                    selected_index,
                    options,
                    ..
                } => {
                    return Some(
                        options
                            .get(*selected_index)
                            .map(|option| option.value.clone())
                            .unwrap_or_default(),
                    );
                }
                FormControlState::Checkbox { .. } | FormControlState::Radio { .. } => {}
            }
        }
        self.dom.get_attribute(node, "value").map(str::to_string)
    }

    fn set_value(&mut self, node: NodeId, value: &str) -> bool {
        if let Some(state) = self.dom.form_state(node).cloned() {
            match state {
                FormControlState::Text {
                    placeholder,
                    input_type,
                    ..
                } => {
                    self.dom.set_form_state(
                        node,
                        FormControlState::Text {
                            value: value.to_string(),
                            cursor: value.chars().count(),
                            selection: None,
                            placeholder,
                            input_type,
                        },
                    );
                    return true;
                }
                FormControlState::TextArea { scroll_y, .. } => {
                    self.dom.set_form_state(
                        node,
                        FormControlState::TextArea {
                            value: value.to_string(),
                            cursor: value.chars().count(),
                            selection: None,
                            scroll_y,
                        },
                    );
                    return true;
                }
                FormControlState::Select { options, .. } => {
                    let selected_index = options
                        .iter()
                        .position(|option| option.value == value)
                        .unwrap_or(0);
                    let options = options
                        .into_iter()
                        .enumerate()
                        .map(|(i, mut option)| {
                            option.selected = i == selected_index;
                            option
                        })
                        .collect();
                    self.dom.set_form_state(
                        node,
                        FormControlState::Select {
                            selected_index,
                            is_open: false,
                            options,
                        },
                    );
                    return true;
                }
                FormControlState::Checkbox { .. } | FormControlState::Radio { .. } => {
                    if self.dom.is_element(node) {
                        self.dom.set_attribute(node, "value", value);
                        return true;
                    }
                    return false;
                }
            }
        }
        if self.dom.is_element(node) {
            self.dom.set_attribute(node, "value", value);
            return true;
        }
        false
    }

    fn get_checked(&mut self, node: NodeId) -> bool {
        match self.dom.form_state(node) {
            Some(FormControlState::Checkbox { checked })
            | Some(FormControlState::Radio { checked, .. }) => *checked,
            _ => self.dom.has_attribute(node, "checked"),
        }
    }

    fn set_checked(&mut self, node: NodeId, checked: bool) -> bool {
        match self.dom.form_state(node).cloned() {
            Some(FormControlState::Checkbox { .. }) => {
                self.dom
                    .set_form_state(node, FormControlState::Checkbox { checked });
                true
            }
            Some(FormControlState::Radio { name, .. }) => {
                self.dom
                    .set_form_state(node, FormControlState::Radio { checked, name });
                true
            }
            _ => {
                if !self.dom.is_element(node) {
                    return false;
                }
                if checked {
                    self.dom.set_attribute(node, "checked", "");
                } else {
                    self.dom.remove_attribute(node, "checked");
                }
                true
            }
        }
    }
}
