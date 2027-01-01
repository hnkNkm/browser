//! Box tree construction: DOM + computed styles -> layout box arena.

use std::sync::Arc;

use browser_common::{EdgeSizes, ImageId, NodeId, Size};
use browser_css::{
    BorderStyle, BoxModelStyle, ComputedStyle, Content, ContentItem, Display, EdgeLengths,
    ListStyleType, Overflow, Position, PseudoElement, StyleTree, VerticalAlign,
};
use browser_dom::{DomTree, FormControlState, NodeData};
use browser_gfx::StickyInsets;

use crate::util::{anonymous_block_style, is_block_level_display, is_frame_tag, is_out_of_flow};

/// Index into the layout box arena.
pub(crate) type BoxId = u32;

/// Maximum number of layout boxes produced for a document.
pub(crate) const MAX_BOXES: usize = 500_000;

/// Maximum box-tree nesting depth we descend into.
pub(crate) const MAX_DEPTH: u32 = 1024;

/// Distinguishes where a layout box came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BoxKind {
    Element,
    Text,
    Pseudo(PseudoElement),
    Anonymous,
}

/// Native form widget description captured during box tree construction.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum FormWidget {
    TextInput {
        value: String,
        placeholder: String,
        input_type: String,
    },
    Textarea {
        value: String,
    },
    Checkbox {
        checked: bool,
    },
    Radio {
        checked: bool,
    },
    Button {
        label: String,
    },
    Select {
        label: String,
    },
}

/// Form widget payload attached to a layout box.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FormInfo {
    pub widget: FormWidget,
}

/// Replaced image information (resolved during layout).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ImageInfo {
    pub id: ImageId,
    pub size: Size,
}

/// Sticky positioning metadata captured during layout.
#[derive(Clone, Debug)]
pub(crate) struct StickyInfo {
    /// Nearest block-container ancestor used as the containing block, if any.
    pub containing_box: Option<BoxId>,
    /// Resolved top/right/bottom/left insets in unzoomed CSS px.
    pub insets: StickyInsets,
}

/// List item marker text and its paint geometry (computed during layout).
#[derive(Clone, Debug)]
pub(crate) struct MarkerInfo {
    pub text: Arc<str>,
    pub rect: browser_common::Rect,
    pub baseline: f32,
    pub style: Arc<browser_gfx::TextStyle>,
}

/// One arena-allocated layout box.
#[derive(Clone, Debug)]
pub(crate) struct LayoutBox {
    pub node: NodeId,
    pub kind: BoxKind,
    pub style: Arc<ComputedStyle>,
    pub display: Display,
    /// Lowercase HTML tag (or `host::before` / `host::after`) for diagnostics.
    pub tag: Option<String>,
    pub children: Vec<BoxId>,
    pub parent: Option<BoxId>,
    /// Border box in absolute content CSS pixels (unzoomed).
    pub rect: browser_common::Rect,
    pub margin: EdgeSizes,
    pub padding: EdgeSizes,
    pub border: EdgeSizes,
    pub content_width: f32,
    pub content_height: f32,
    /// Raw text content for text boxes and generated pseudo text.
    pub text: Option<String>,
    pub form: Option<FormInfo>,
    pub image: Option<ImageInfo>,
    /// Resolved background URL images parallel to `style.background_layers`.
    pub background_images: Vec<Option<ImageInfo>>,
    /// Resolved mask URL images parallel to `style.mask_layers`.
    pub mask_images: Vec<Option<ImageInfo>>,
    pub disabled: bool,
    /// Inline fragments (border boxes) for inline-level boxes.
    pub inline_fragments: Vec<browser_common::Rect>,
    /// Baseline offset from the border-box top for atomic inline boxes.
    pub baseline: f32,
    pub marker: Option<MarkerInfo>,
    /// Indices of `TextFragment`s belonging to this text box.
    pub frag_indices: Vec<usize>,
    /// Cached (min-content, max-content) intrinsic widths.
    pub intrinsic: Option<(f32, f32)>,
    /// True when this box clips its descendants (overflow != visible).
    pub clips: bool,
    /// True when some descendant is `position: absolute` or `fixed` and might
    /// escape this box's overflow clip during hit testing.
    pub has_escaping_descendant: bool,
    /// True when this box establishes a block formatting context.
    pub bfc_root: bool,
    /// Sticky positioning metadata (normal-flow geometry is kept in `rect`).
    pub sticky: Option<StickyInfo>,
    /// Whether this box's own layout has completed.
    pub laid_out: bool,
}

impl LayoutBox {
    pub fn new(node: NodeId, kind: BoxKind, style: Arc<ComputedStyle>, display: Display) -> Self {
        let padding = crate::util::edges_px(style.padding(), 0.0);
        let border = crate::util::used_border(&style);
        let bm = &style.box_model;
        let clips = [bm.overflow_x, bm.overflow_y]
            .iter()
            .any(|o| !matches!(o, Overflow::Visible));
        let bfc_root = crate::util::establishes_bfc(&style, display);
        Self {
            node,
            kind,
            style,
            display,
            tag: None,
            children: Vec::new(),
            parent: None,
            rect: browser_common::Rect::ZERO,
            margin: EdgeSizes::ZERO,
            padding,
            border,
            content_width: 0.0,
            content_height: 0.0,
            text: None,
            form: None,
            image: None,
            background_images: Vec::new(),
            mask_images: Vec::new(),
            disabled: false,
            inline_fragments: Vec::new(),
            baseline: 0.0,
            marker: None,
            frag_indices: Vec::new(),
            intrinsic: None,
            clips,
            has_escaping_descendant: false,
            bfc_root,
            sticky: None,
            laid_out: false,
        }
    }

    pub fn is_text(&self) -> bool {
        self.kind == BoxKind::Text
    }

    pub fn is_anonymous(&self) -> bool {
        self.kind == BoxKind::Anonymous
    }

    /// Per-axis scrollability for `overflow: auto` / `overflow: scroll`.
    pub(crate) fn scroll_axes(&self) -> (bool, bool) {
        let bm = &self.style.box_model;
        (
            matches!(bm.overflow_x, Overflow::Auto | Overflow::Scroll),
            matches!(bm.overflow_y, Overflow::Auto | Overflow::Scroll),
        )
    }

    /// True when this box is a user-scrollable `overflow: auto/scroll`
    /// container on at least one axis.
    pub(crate) fn is_scroll_container(&self) -> bool {
        let (x, y) = self.scroll_axes();
        x || y
    }

    /// Whether this box is a `<button>` form control with layout children
    /// (elements, text or generated pseudo content) instead of an empty
    /// replaced widget.
    pub(crate) fn has_button_children(&self) -> bool {
        self.tag.as_deref() == Some("button") && self.form.is_some() && !self.children.is_empty()
    }

    /// Padding box in absolute coordinates.
    pub fn padding_rect(&self) -> browser_common::Rect {
        self.rect.inset(self.border)
    }

    /// Content box in absolute coordinates.
    pub fn content_rect(&self) -> browser_common::Rect {
        self.rect.inset(EdgeSizes::new(
            self.border.top + self.padding.top,
            self.border.right + self.padding.right,
            self.border.bottom + self.padding.bottom,
            self.border.left + self.padding.left,
        ))
    }
}

/// Builder that converts DOM + computed styles into a box arena.
pub(crate) struct BoxTreeBuilder<'a> {
    pub dom: &'a DomTree,
    pub styles: &'a StyleTree,
    pub boxes: Vec<LayoutBox>,
    pub capped: bool,
    pub limit: usize,
}

impl<'a> BoxTreeBuilder<'a> {
    pub fn new(dom: &'a DomTree, styles: &'a StyleTree) -> Self {
        Self {
            dom,
            styles,
            boxes: Vec::new(),
            capped: false,
            limit: MAX_BOXES,
        }
    }

    fn alloc(
        &mut self,
        node: NodeId,
        kind: BoxKind,
        style: Arc<ComputedStyle>,
        display: Display,
    ) -> Option<BoxId> {
        if self.boxes.len() >= self.limit {
            self.capped = true;
            return None;
        }
        let id = self.boxes.len() as BoxId;
        self.boxes.push(LayoutBox::new(node, kind, style, display));
        Some(id)
    }

    fn set_children(&mut self, parent: BoxId, children: Vec<BoxId>) {
        for &c in &children {
            if let Some(b) = self.boxes.get_mut(c as usize) {
                b.parent = Some(parent);
            }
        }
        if let Some(p) = self.boxes.get_mut(parent as usize) {
            p.children = children;
        }
    }

    fn style_of(&self, node: NodeId) -> Arc<ComputedStyle> {
        self.styles
            .get(node)
            .cloned()
            .unwrap_or_else(|| Arc::new(ComputedStyle::initial()))
    }

    /// Build the synthetic root block containing all document-level boxes.
    pub fn build_document(&mut self) -> BoxId {
        let base = ComputedStyle::initial();
        let mut root_bm = (*base.box_model).clone();
        root_bm.display = Display::Block;
        let root_style = Arc::new(ComputedStyle {
            inherited: Arc::clone(&base.inherited),
            box_model: Arc::new(root_bm),
            flex: Arc::clone(&base.flex),
            grid: Arc::clone(&base.grid),
            pseudo: None,
        });
        let root = self
            .alloc(
                NodeId::ROOT,
                BoxKind::Anonymous,
                root_style.clone(),
                Display::Block,
            )
            .unwrap_or(0);
        if let Some(rb) = self.boxes.get_mut(root as usize) {
            rb.bfc_root = true;
        }
        let mut children = Vec::new();
        for child in self.dom.flat_child_ids(NodeId::ROOT) {
            match self.dom.node(child).map(|n| &n.data) {
                Some(NodeData::Element(_)) => {
                    children.extend(self.build_element(child, 0));
                }
                Some(NodeData::Text(_)) => {
                    children.extend(self.build_text(child, &root_style));
                }
                _ => {}
            }
        }
        let fixed = self.wrap_mixed_inline(children, &root_style);
        self.set_children(root, fixed);
        root
    }

    fn build_text(&mut self, node: NodeId, parent_style: &Arc<ComputedStyle>) -> Vec<BoxId> {
        if self.boxes.len() >= MAX_BOXES {
            self.capped = true;
            return Vec::new();
        }
        let text = match self.dom.node(node).map(|n| &n.data) {
            Some(NodeData::Text(t)) => t.clone(),
            _ => return Vec::new(),
        };
        if text.is_empty() {
            return Vec::new();
        }
        let Some(id) = self.alloc(
            node,
            BoxKind::Text,
            text_box_style(parent_style),
            Display::Inline,
        ) else {
            return Vec::new();
        };
        if let Some(b) = self.boxes.get_mut(id as usize) {
            b.text = Some(text);
        }
        vec![id]
    }

    fn build_element(&mut self, node: NodeId, depth: u32) -> Vec<BoxId> {
        if self.boxes.len() >= MAX_BOXES {
            self.capped = true;
            return Vec::new();
        }
        if depth > MAX_DEPTH {
            return Vec::new();
        }
        let Some(tag) = self.dom.tag_name(node).map(|s| s.to_ascii_lowercase()) else {
            return Vec::new();
        };
        let style = self.style_of(node);
        let raw_display = style.display();
        // Frames are replaced leaves whose UA presentation is structural:
        // fall back to block/inline-block even when a UA rule is absent.
        let raw_display = match (raw_display, tag.as_str()) {
            (Display::Inline, "frameset" | "frame") => Display::Block,
            (Display::Inline, "iframe") => Display::InlineBlock,
            _ => raw_display,
        };
        if matches!(raw_display, Display::None) {
            return Vec::new();
        }
        let display = effective_element_display(&style, raw_display);
        if matches!(display, Display::Contents) {
            let mut out = Vec::new();
            for child in self.dom.flat_child_ids(node) {
                out.extend(self.build_dom_child(child, &style, depth + 1));
            }
            return out;
        }
        let Some(id) = self.alloc(node, BoxKind::Element, Arc::clone(&style), display) else {
            return Vec::new();
        };
        if let Some(b) = self.boxes.get_mut(id as usize) {
            b.tag = Some(tag.clone());
            if tag == "html" {
                b.bfc_root = true;
                b.clips = false;
            }
        }
        // `<frame>` and `<iframe>` are replaced leaves; their fallback
        // children (raw text in `<iframe>`, etc.) must not enter layout.
        if is_frame_tag(&tag) {
            return vec![id];
        }
        // Inline `<svg>` and `<canvas>` are rendered as replaced leaves from
        // decoded/committed images; their fallback children must not leak
        // into the HTML layout tree.
        if tag == "svg" || tag == "canvas" {
            return vec![id];
        }

        let is_form_leaf = matches!(tag.as_str(), "input" | "select" | "textarea");
        if is_form_leaf {
            let form = self.build_form_info(node, &tag);
            let disabled = self.dom.has_attribute(node, "disabled");
            if let Some(b) = self.boxes.get_mut(id as usize) {
                b.form = form;
                b.disabled = disabled;
            }
            return vec![id];
        }
        if tag == "button" {
            // Buttons remain form controls, but their children (for example
            // FontAwesome icon elements or pseudo-element content) still take
            // part in layout and painting. Empty buttons keep the replaced
            // native-widget path.
            let form = self.build_form_info(node, &tag);
            let disabled = self.dom.has_attribute(node, "disabled");
            if let Some(b) = self.boxes.get_mut(id as usize) {
                b.form = form;
                b.disabled = disabled;
            }
        }
        if tag == "br" || tag == "wbr" {
            return vec![id];
        }

        let mut children: Vec<BoxId> = Vec::new();
        if let Some(ps) = self.build_pseudo(node, PseudoElement::Before, depth + 1) {
            children.push(ps);
        }

        let flat_children = self.dom.flat_child_ids(node);
        let drop_ws = flat_children.iter().any(|&c| {
            self.dom.tag_name(c).is_some_and(|t| {
                let s = self.style_of(c);
                let d = s.display();
                let flow_block = !matches!(d, Display::None | Display::Contents)
                    && !is_out_of_flow(&s)
                    && !matches!(
                        s.float(),
                        browser_css::Float::Left | browser_css::Float::Right
                    )
                    && is_block_level_display(d);
                let table_tag = matches!(
                    t.to_ascii_lowercase().as_str(),
                    "table" | "tr" | "td" | "th" | "tbody" | "thead" | "tfoot"
                );
                flow_block || table_tag
            })
        });

        for child in flat_children {
            match self.dom.node(child).map(|n| &n.data) {
                Some(NodeData::Text(t)) => {
                    if drop_ws && t.chars().all(|c| c.is_whitespace()) {
                        continue;
                    }
                    children.extend(self.build_text(child, &style));
                }
                Some(NodeData::Element(_)) => {
                    children.extend(self.build_element(child, depth + 1));
                }
                _ => {}
            }
        }

        if let Some(ps) = self.build_pseudo(node, PseudoElement::After, depth + 1) {
            children.push(ps);
        }

        let children = self.normalize_children(id, children, &style);
        self.set_children(id, children);
        self.attach_list_marker(id, node, &style);
        vec![id]
    }

    fn build_dom_child(
        &mut self,
        child: NodeId,
        style: &Arc<ComputedStyle>,
        depth: u32,
    ) -> Vec<BoxId> {
        match self.dom.node(child).map(|n| &n.data) {
            Some(NodeData::Text(_)) => self.build_text(child, style),
            Some(NodeData::Element(_)) => self.build_element(child, depth),
            _ => Vec::new(),
        }
    }

    fn build_pseudo(&mut self, node: NodeId, pe: PseudoElement, depth: u32) -> Option<BoxId> {
        if depth > MAX_DEPTH || self.boxes.len() >= MAX_BOXES {
            self.capped = true;
            return None;
        }
        let pstyle = self.styles.get_pseudo(node, pe).cloned()?;
        let raw_display = pstyle.display();
        if matches!(raw_display, Display::None) {
            return None;
        }
        let display = effective_element_display(&pstyle, raw_display);
        let content_text = self.resolve_content(node, pstyle.content())?;
        let pseudo_id = self.alloc(node, BoxKind::Pseudo(pe), Arc::clone(&pstyle), display)?;
        let host_tag = self
            .dom
            .tag_name(node)
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        let suffix = match pe {
            PseudoElement::Before => "::before",
            PseudoElement::After => "::after",
        };
        if let Some(pb) = self.boxes.get_mut(pseudo_id as usize) {
            pb.tag = Some(format!("{host_tag}{suffix}"));
        }
        // `content: ""` still generates the pseudo box (used for decorative
        // backgrounds/borders), it just has no text child.
        if !content_text.is_empty() {
            let text_id = self.alloc(
                node,
                BoxKind::Text,
                text_box_style(&pstyle),
                Display::Inline,
            )?;
            if let Some(tb) = self.boxes.get_mut(text_id as usize) {
                tb.text = Some(content_text);
                tb.parent = Some(pseudo_id);
            }
            self.set_children(pseudo_id, vec![text_id]);
        }
        Some(pseudo_id)
    }

    /// Resolve computed `content` items against the host element's attributes.
    fn resolve_content(&self, node: NodeId, content: &Content) -> Option<String> {
        let attr = |name: &str| self.dom.get_attribute(node, name).unwrap_or("");
        match content {
            Content::Text(text) => Some(text.clone()),
            Content::Attr(name) => Some(attr(name).to_string()),
            Content::Parts(items) => {
                let mut out = String::new();
                for item in items {
                    match item {
                        ContentItem::Text(text) => out.push_str(text),
                        ContentItem::Attr(name) => out.push_str(attr(name)),
                    }
                }
                Some(out)
            }
            Content::Normal | Content::None => None,
        }
    }

    fn build_form_info(&self, node: NodeId, tag: &str) -> Option<FormInfo> {
        let state = self.dom.form_state(node);
        let widget = match tag {
            "input" => {
                let input_type = self
                    .dom
                    .get_attribute(node, "type")
                    .unwrap_or("text")
                    .to_ascii_lowercase();
                match input_type.as_str() {
                    "checkbox" => {
                        let checked = match state {
                            Some(FormControlState::Checkbox { checked }) => *checked,
                            _ => self.dom.has_attribute(node, "checked"),
                        };
                        FormWidget::Checkbox { checked }
                    }
                    "radio" => {
                        let checked = match state {
                            Some(FormControlState::Radio { checked, .. }) => *checked,
                            _ => self.dom.has_attribute(node, "checked"),
                        };
                        FormWidget::Radio { checked }
                    }
                    "submit" | "button" | "reset" => {
                        let default = match input_type.as_str() {
                            "submit" => "Submit",
                            "reset" => "Reset",
                            _ => "Button",
                        };
                        let label = self
                            .dom
                            .get_attribute(node, "value")
                            .map(str::to_string)
                            .unwrap_or_else(|| default.to_string());
                        FormWidget::Button { label }
                    }
                    "hidden" => return None,
                    _ => {
                        let (value, placeholder) = match state {
                            Some(FormControlState::Text {
                                value, placeholder, ..
                            }) => (value.clone(), placeholder.clone()),
                            _ => (
                                self.dom
                                    .get_attribute(node, "value")
                                    .unwrap_or("")
                                    .to_string(),
                                self.dom
                                    .get_attribute(node, "placeholder")
                                    .unwrap_or("")
                                    .to_string(),
                            ),
                        };
                        FormWidget::TextInput {
                            value,
                            placeholder,
                            input_type,
                        }
                    }
                }
            }
            "textarea" => {
                let value = match state {
                    Some(FormControlState::TextArea { value, .. }) => value.clone(),
                    _ => self.dom.text_content(node),
                };
                let value = value.strip_prefix('\n').unwrap_or(&value).to_string();
                FormWidget::Textarea { value }
            }
            "button" => {
                let label = self.dom.text_content(node);
                let label = label.split_whitespace().collect::<Vec<_>>().join(" ");
                FormWidget::Button { label }
            }
            "select" => {
                let label = match state {
                    Some(FormControlState::Select {
                        selected_index,
                        options,
                        ..
                    }) => {
                        if let Some(opt) = options.get(*selected_index) {
                            if opt.label.is_empty() {
                                opt.value.clone()
                            } else {
                                opt.label.clone()
                            }
                        } else {
                            options.first().map(|o| o.label.clone()).unwrap_or_default()
                        }
                    }
                    _ => {
                        let mut label = String::new();
                        let mut first = String::new();
                        for d in self.dom.flat_descendants(node) {
                            if let Some(t) = self.dom.tag_name(d)
                                && t.eq_ignore_ascii_case("option")
                            {
                                let text = self.dom.text_content(d);
                                let text = text.trim().to_string();
                                if first.is_empty() {
                                    first = text.clone();
                                }
                                if self.dom.has_attribute(d, "selected") {
                                    label = text;
                                    break;
                                }
                            }
                        }
                        if label.is_empty() { first } else { label }
                    }
                };
                FormWidget::Select { label }
            }
            _ => return None,
        };
        Some(FormInfo { widget })
    }

    fn attach_list_marker(&mut self, id: BoxId, node: NodeId, style: &Arc<ComputedStyle>) {
        if !matches!(style.display(), Display::ListItem) {
            return;
        }
        let list_type = style.inherited.list_style_type;
        if matches!(list_type, ListStyleType::None) {
            return;
        }
        let text = if matches!(
            list_type,
            ListStyleType::Decimal
                | ListStyleType::LowerAlpha
                | ListStyleType::UpperAlpha
                | ListStyleType::LowerRoman
                | ListStyleType::UpperRoman
        ) {
            let index = self.list_index(node);
            format_decimal_marker(list_type, index)
        } else {
            match list_type {
                ListStyleType::Disc => "•".to_string(),
                ListStyleType::Circle => "◦".to_string(),
                ListStyleType::Square => "▪".to_string(),
                _ => "•".to_string(),
            }
        };
        if text.is_empty() {
            return;
        }
        let gfx_style = Arc::new(crate::util::gfx_text_style(style));
        if let Some(b) = self.boxes.get_mut(id as usize) {
            b.marker = Some(MarkerInfo {
                text: Arc::from(text),
                rect: browser_common::Rect::ZERO,
                baseline: 0.0,
                style: gfx_style,
            });
        }
    }

    fn list_index(&self, node: NodeId) -> i32 {
        let parent = self.dom.parent(node);
        let mut index = 1i32;
        if let Some(p) = parent {
            if let Some(start) = self
                .dom
                .get_attribute(p, "start")
                .and_then(|s| s.trim().parse::<i32>().ok())
            {
                index = start;
            }
            if self.dom.has_attribute(p, "reversed") {
                let start = index;
                let count = self
                    .dom
                    .flat_child_ids(p)
                    .iter()
                    .filter(|&&c| {
                        self.dom
                            .tag_name(c)
                            .is_some_and(|t| t.eq_ignore_ascii_case("li"))
                    })
                    .count() as i32;
                let top = start.max(1) + count - 1;
                let mut pos = 0;
                for c in self.dom.flat_child_ids(p) {
                    if self
                        .dom
                        .tag_name(c)
                        .is_some_and(|t| t.eq_ignore_ascii_case("li"))
                    {
                        if c == node {
                            return (top - pos).max(1);
                        }
                        pos += 1;
                    }
                }
            } else {
                for c in self.dom.flat_child_ids(p) {
                    if self
                        .dom
                        .tag_name(c)
                        .is_some_and(|t| t.eq_ignore_ascii_case("li"))
                    {
                        if c == node {
                            break;
                        }
                        if let Some(v) = self
                            .dom
                            .get_attribute(c, "value")
                            .and_then(|s| s.parse::<i32>().ok())
                        {
                            index = v;
                        }
                        index += 1;
                    }
                }
                if let Some(v) = self
                    .dom
                    .get_attribute(node, "value")
                    .and_then(|s| s.parse::<i32>().ok())
                {
                    index = v;
                }
            }
        }
        index
    }

    fn normalize_children(
        &mut self,
        id: BoxId,
        children: Vec<BoxId>,
        style: &Arc<ComputedStyle>,
    ) -> Vec<BoxId> {
        let display = self
            .boxes
            .get(id as usize)
            .map(|b| b.display)
            .unwrap_or_else(|| style.display());
        match display {
            Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid => {
                self.wrap_flex_items(children, style)
            }
            Display::Table | Display::InlineTable => self.fixup_table(children, style),
            Display::TableRowGroup | Display::TableHeaderGroup | Display::TableFooterGroup => {
                self.fixup_row_group(children, style)
            }
            Display::TableRow => self.fixup_row(children, style),
            _ => {
                let wrapped = self.wrap_stray_table(children, style);
                if matches!(
                    display,
                    Display::Block
                        | Display::ListItem
                        | Display::FlowRoot
                        | Display::TableCell
                        | Display::TableCaption
                ) {
                    self.wrap_mixed_inline(wrapped, style)
                } else {
                    wrapped
                }
            }
        }
    }

    fn blockify_item(&mut self, id: BoxId) {
        let Some(b) = self.boxes.get_mut(id as usize) else {
            return;
        };
        if is_out_of_flow(&b.style) {
            return;
        }
        b.display = match b.display {
            Display::Inline => Display::Block,
            Display::InlineBlock => Display::Block,
            Display::InlineFlex => Display::Flex,
            Display::InlineGrid => Display::Grid,
            Display::InlineTable => Display::Table,
            other => other,
        };
    }

    /// Turn children into flex/grid items: each element child is blockified on
    /// its own and contiguous text runs become anonymous block items.
    fn wrap_flex_items(
        &mut self,
        children: Vec<BoxId>,
        parent_style: &Arc<ComputedStyle>,
    ) -> Vec<BoxId> {
        let mut out = Vec::new();
        let mut run: Vec<BoxId> = Vec::new();
        let anon_style = anonymous_block_style(parent_style);
        let flush = |this: &mut Self, run: &mut Vec<BoxId>, out: &mut Vec<BoxId>| {
            if run.is_empty() {
                return;
            }
            let nodes = std::mem::take(run);
            let has_content = nodes.iter().any(|&c| {
                this.boxes
                    .get(c as usize)
                    .and_then(|b| b.text.as_deref())
                    .is_some_and(|t| !t.trim().is_empty())
            });
            if has_content && let Some(anon) = this.alloc_anonymous(Arc::clone(&anon_style), nodes)
            {
                out.push(anon);
            }
        };
        for c in children {
            let is_oo = self
                .boxes
                .get(c as usize)
                .map(|b| is_out_of_flow(&b.style))
                .unwrap_or(false);
            let is_text = self
                .boxes
                .get(c as usize)
                .map(|b| b.is_text())
                .unwrap_or(false);
            if is_oo {
                flush(self, &mut run, &mut out);
                out.push(c);
            } else if is_text {
                run.push(c);
            } else {
                flush(self, &mut run, &mut out);
                self.blockify_item(c);
                // Blockifying an inline element turns it into a block
                // container, so mixed inline children (e.g. a block
                // `::before` plus direct text) need anonymous block wrapping
                // that was skipped when the element was still inline.
                let new_display = self.boxes.get(c as usize).map(|b| b.display);
                if matches!(
                    new_display,
                    Some(Display::Block | Display::ListItem | Display::FlowRoot)
                ) {
                    let style = self.boxes.get(c as usize).map(|b| Arc::clone(&b.style));
                    let kids = self.boxes.get(c as usize).map(|b| b.children.clone());
                    if let (Some(style), Some(kids)) = (style, kids)
                        && !kids.is_empty()
                    {
                        let wrapped = self.wrap_stray_table(kids, &style);
                        let wrapped = self.wrap_mixed_inline(wrapped, &style);
                        self.set_children(c, wrapped);
                    }
                }
                out.push(c);
            }
        }
        flush(self, &mut run, &mut out);
        // Flex and grid items establish independent formatting contexts, so
        // their children's margins do not collapse through the item.
        for &c in &out {
            if let Some(b) = self.boxes.get_mut(c as usize)
                && !is_out_of_flow(&b.style)
            {
                b.bfc_root = true;
            }
        }
        out
    }

    /// Wrap mixed inline runs inside block containers (CSS 2.1 anonymous blocks).
    fn wrap_mixed_inline(
        &mut self,
        children: Vec<BoxId>,
        parent_style: &Arc<ComputedStyle>,
    ) -> Vec<BoxId> {
        let has_flow_block = children.iter().any(|&c| {
            self.boxes
                .get(c as usize)
                .map(|b| {
                    !is_out_of_flow(&b.style)
                        && !matches!(
                            b.style.float(),
                            browser_css::Float::Left | browser_css::Float::Right
                        )
                        && is_block_level_display(b.display)
                })
                .unwrap_or(false)
        });
        if !has_flow_block {
            return children;
        }
        let mut out = Vec::new();
        let mut run: Vec<BoxId> = Vec::new();
        let anon_style = anonymous_block_style(parent_style);
        let flush = |this: &mut Self, run: &mut Vec<BoxId>, out: &mut Vec<BoxId>| {
            if run.is_empty() {
                return;
            }
            let nodes = std::mem::take(run);
            if let Some(anon) = this.alloc_anonymous(Arc::clone(&anon_style), nodes) {
                out.push(anon);
            }
        };
        for &c in &children {
            let (oo, block) = self
                .boxes
                .get(c as usize)
                .map(|b| {
                    let oo = is_out_of_flow(&b.style);
                    let fl = matches!(
                        b.style.float(),
                        browser_css::Float::Left | browser_css::Float::Right
                    );
                    (oo, is_block_level_display(b.display) || fl)
                })
                .unwrap_or((false, true));
            if oo || block {
                flush(self, &mut run, &mut out);
                out.push(c);
            } else {
                run.push(c);
            }
        }
        flush(self, &mut run, &mut out);
        out
    }

    fn alloc_anonymous(
        &mut self,
        style: Arc<ComputedStyle>,
        children: Vec<BoxId>,
    ) -> Option<BoxId> {
        let node = children
            .first()
            .and_then(|&c| self.boxes.get(c as usize).map(|b| b.node))
            .unwrap_or(NodeId::ROOT);
        let id = self.alloc(node, BoxKind::Anonymous, style, Display::Block)?;
        self.set_children(id, children);
        Some(id)
    }

    fn alloc_anonymous_display(
        &mut self,
        parent_style: &Arc<ComputedStyle>,
        display: Display,
        children: Vec<BoxId>,
    ) -> Option<BoxId> {
        let style = anonymous_style_with(parent_style, display);
        let node = children
            .first()
            .and_then(|&c| self.boxes.get(c as usize).map(|b| b.node))
            .unwrap_or(NodeId::ROOT);
        let id = self.alloc(node, BoxKind::Anonymous, style, display)?;
        self.set_children(id, children);
        Some(id)
    }

    fn wrap_stray_table(
        &mut self,
        children: Vec<BoxId>,
        parent_style: &Arc<ComputedStyle>,
    ) -> Vec<BoxId> {
        let is_table_internal = |d: Display| {
            matches!(
                d,
                Display::TableCell
                    | Display::TableRow
                    | Display::TableRowGroup
                    | Display::TableHeaderGroup
                    | Display::TableFooterGroup
                    | Display::TableColumn
                    | Display::TableColumnGroup
                    | Display::TableCaption
            )
        };
        let has_stray = children.iter().any(|&c| {
            self.boxes
                .get(c as usize)
                .is_some_and(|b| !is_out_of_flow(&b.style) && is_table_internal(b.display))
        });
        if !has_stray {
            return children;
        }
        let mut out = Vec::new();
        let mut run: Vec<BoxId> = Vec::new();
        let flush = |this: &mut Self, run: &mut Vec<BoxId>, out: &mut Vec<BoxId>| {
            if run.is_empty() {
                return;
            }
            let nodes = std::mem::take(run);
            let fixed = this.fixup_table(nodes, parent_style);
            if let Some(t) = this.alloc_anonymous_display(parent_style, Display::Table, fixed) {
                out.push(t);
            }
        };
        for &c in &children {
            let stray = self
                .boxes
                .get(c as usize)
                .is_some_and(|b| !is_out_of_flow(&b.style) && is_table_internal(b.display));
            if stray {
                run.push(c);
            } else {
                flush(self, &mut run, &mut out);
                out.push(c);
            }
        }
        flush(self, &mut run, &mut out);
        out
    }

    fn fixup_table(
        &mut self,
        children: Vec<BoxId>,
        parent_style: &Arc<ComputedStyle>,
    ) -> Vec<BoxId> {
        let mut out = Vec::new();
        let mut cell_run: Vec<BoxId> = Vec::new();
        let mut other_run: Vec<BoxId> = Vec::new();
        let flush_cells = |this: &mut Self, cells: &mut Vec<BoxId>, out: &mut Vec<BoxId>| {
            if cells.is_empty() {
                return;
            }
            let row_children = std::mem::take(cells);
            if let Some(row) =
                this.alloc_anonymous_display(parent_style, Display::TableRow, row_children)
            {
                out.push(row);
            }
        };
        let flush_other = |this: &mut Self, other: &mut Vec<BoxId>, out: &mut Vec<BoxId>| {
            if other.is_empty() {
                return;
            }
            let nodes = std::mem::take(other);
            let mut cells_out = Vec::new();
            if let Some(cell) =
                this.alloc_anonymous_display(parent_style, Display::TableCell, nodes)
            {
                cells_out.push(cell);
            }
            if let Some(row) =
                this.alloc_anonymous_display(parent_style, Display::TableRow, cells_out)
            {
                out.push(row);
            }
        };
        for &c in &children {
            let (disp, oo) = self
                .boxes
                .get(c as usize)
                .map(|b| (b.display, is_out_of_flow(&b.style)))
                .unwrap_or((Display::Block, false));
            if oo {
                flush_cells(self, &mut cell_run, &mut out);
                flush_other(self, &mut other_run, &mut out);
                out.push(c);
                continue;
            }
            match disp {
                Display::TableCaption
                | Display::TableRowGroup
                | Display::TableHeaderGroup
                | Display::TableFooterGroup
                | Display::TableRow
                | Display::TableColumn
                | Display::TableColumnGroup => {
                    flush_cells(self, &mut cell_run, &mut out);
                    flush_other(self, &mut other_run, &mut out);
                    out.push(c);
                }
                Display::TableCell => {
                    flush_other(self, &mut other_run, &mut out);
                    cell_run.push(c);
                }
                _ => {
                    flush_cells(self, &mut cell_run, &mut out);
                    other_run.push(c);
                }
            }
        }
        flush_cells(self, &mut cell_run, &mut out);
        flush_other(self, &mut other_run, &mut out);
        out
    }

    fn fixup_row_group(
        &mut self,
        children: Vec<BoxId>,
        parent_style: &Arc<ComputedStyle>,
    ) -> Vec<BoxId> {
        let mut out = Vec::new();
        let mut cell_run: Vec<BoxId> = Vec::new();
        let mut other_run: Vec<BoxId> = Vec::new();
        let flush_cells = |this: &mut Self, cells: &mut Vec<BoxId>, out: &mut Vec<BoxId>| {
            if cells.is_empty() {
                return;
            }
            let row_children = std::mem::take(cells);
            if let Some(row) =
                this.alloc_anonymous_display(parent_style, Display::TableRow, row_children)
            {
                out.push(row);
            }
        };
        let flush_other = |this: &mut Self, other: &mut Vec<BoxId>, out: &mut Vec<BoxId>| {
            if other.is_empty() {
                return;
            }
            let nodes = std::mem::take(other);
            let mut cells_out = Vec::new();
            if let Some(cell) =
                this.alloc_anonymous_display(parent_style, Display::TableCell, nodes)
            {
                cells_out.push(cell);
            }
            if let Some(row) =
                this.alloc_anonymous_display(parent_style, Display::TableRow, cells_out)
            {
                out.push(row);
            }
        };
        for &c in &children {
            let (disp, oo) = self
                .boxes
                .get(c as usize)
                .map(|b| (b.display, is_out_of_flow(&b.style)))
                .unwrap_or((Display::Block, false));
            if oo {
                flush_cells(self, &mut cell_run, &mut out);
                flush_other(self, &mut other_run, &mut out);
                out.push(c);
                continue;
            }
            match disp {
                Display::TableRow => {
                    flush_cells(self, &mut cell_run, &mut out);
                    flush_other(self, &mut other_run, &mut out);
                    out.push(c);
                }
                Display::TableCell => {
                    flush_other(self, &mut other_run, &mut out);
                    cell_run.push(c);
                }
                Display::TableCaption => {
                    flush_cells(self, &mut cell_run, &mut out);
                    flush_other(self, &mut other_run, &mut out);
                    out.push(c);
                }
                _ => {
                    flush_cells(self, &mut cell_run, &mut out);
                    other_run.push(c);
                }
            }
        }
        flush_cells(self, &mut cell_run, &mut out);
        flush_other(self, &mut other_run, &mut out);
        out
    }

    fn fixup_row(&mut self, children: Vec<BoxId>, parent_style: &Arc<ComputedStyle>) -> Vec<BoxId> {
        let mut out = Vec::new();
        let mut run: Vec<BoxId> = Vec::new();
        let flush = |this: &mut Self, run: &mut Vec<BoxId>, out: &mut Vec<BoxId>| {
            if run.is_empty() {
                return;
            }
            let nodes = std::mem::take(run);
            if let Some(cell) =
                this.alloc_anonymous_display(parent_style, Display::TableCell, nodes)
            {
                out.push(cell);
            }
        };
        for &c in &children {
            let (disp, oo) = self
                .boxes
                .get(c as usize)
                .map(|b| (b.display, is_out_of_flow(&b.style)))
                .unwrap_or((Display::Block, false));
            if oo || matches!(disp, Display::TableCell) {
                flush(self, &mut run, &mut out);
                out.push(c);
            } else {
                run.push(c);
            }
        }
        flush(self, &mut run, &mut out);
        out
    }
}

/// Whether `box_id` escapes the overflow clip of ancestor `clip_box`.
///
/// An absolutely positioned box is clipped only when its containing block
/// is `clip_box` or a descendant of it; a fixed box always uses the
/// viewport as its containing block and escapes ancestor overflow clips.
pub(crate) fn box_escapes_clip(boxes: &[LayoutBox], clip_box: BoxId, box_id: BoxId) -> bool {
    if clip_box == box_id {
        return false;
    }
    let Some(b) = boxes.get(box_id as usize) else {
        return false;
    };
    match b.style.position() {
        Position::Fixed => true,
        Position::Absolute => {
            let mut current = b.parent;
            let mut guard = 0usize;
            while let Some(p) = current {
                guard += 1;
                if guard > 1024 {
                    return true;
                }
                let Some(pb) = boxes.get(p as usize) else {
                    return true;
                };
                if !matches!(pb.style.position(), Position::Static) {
                    let mut ancestor = Some(p);
                    let mut walk = 0usize;
                    while let Some(a) = ancestor {
                        if a == clip_box {
                            return false;
                        }
                        walk += 1;
                        if walk > 1024 {
                            break;
                        }
                        ancestor = boxes.get(a as usize).and_then(|x| x.parent);
                    }
                    return true;
                }
                current = pb.parent;
            }
            true
        }
        Position::Static | Position::Relative | Position::Sticky => false,
    }
}

impl crate::LayoutTree {
    pub(crate) fn box_escapes_clip(&self, clip_box: BoxId, box_id: BoxId) -> bool {
        box_escapes_clip(&self.boxes, clip_box, box_id)
    }
}

/// Style for an anonymous text box: inherited properties from the parent,
/// default (inline/static, zero-margin/border) box properties, and the
/// parent's `vertical-align` so `<sub>`/`<sup>` text shifts still apply.
/// Text boxes must not inherit non-inherited properties such as
/// `position: absolute` or `float` from the parent element.
fn text_box_style(parent: &Arc<ComputedStyle>) -> Arc<ComputedStyle> {
    let box_model = if matches!(parent.box_model.vertical_align, VerticalAlign::Baseline) {
        ComputedStyle::default_box()
    } else {
        let mut bm = (*ComputedStyle::default_box()).clone();
        bm.vertical_align = parent.box_model.vertical_align;
        Arc::new(bm)
    };
    Arc::new(ComputedStyle {
        inherited: Arc::clone(&parent.inherited),
        box_model,
        flex: ComputedStyle::default_flex(),
        grid: ComputedStyle::default_grid(),
        pseudo: None,
    })
}

/// Blockify inline-level elements that are floated or absolutely positioned.
fn effective_element_display(style: &ComputedStyle, display: Display) -> Display {
    let blockify = is_out_of_flow(style)
        || matches!(
            style.float(),
            browser_css::Float::Left | browser_css::Float::Right
        );
    if !blockify {
        return display;
    }
    match display {
        Display::Inline => Display::Block,
        Display::InlineBlock => Display::Block,
        Display::InlineFlex => Display::Flex,
        Display::InlineGrid => Display::Grid,
        Display::InlineTable => Display::Table,
        Display::TableCell
        | Display::TableRow
        | Display::TableRowGroup
        | Display::TableHeaderGroup
        | Display::TableFooterGroup
        | Display::TableColumn
        | Display::TableColumnGroup
        | Display::TableCaption => Display::Block,
        other => other,
    }
}

fn format_decimal_marker(list_type: ListStyleType, index: i32) -> String {
    match list_type {
        ListStyleType::Decimal => format!("{index}."),
        ListStyleType::LowerAlpha => format!("{}.", alpha_marker(index).to_ascii_lowercase()),
        ListStyleType::UpperAlpha => format!("{}.", alpha_marker(index).to_ascii_uppercase()),
        ListStyleType::LowerRoman => format!("{}.", roman_marker(index).to_ascii_lowercase()),
        ListStyleType::UpperRoman => format!("{}.", roman_marker(index)),
        _ => format!("{index}."),
    }
}

fn alpha_marker(mut index: i32) -> String {
    if index <= 0 {
        return "0".to_string();
    }
    let mut out = Vec::new();
    while index > 0 {
        index -= 1;
        out.push((b'a' + (index % 26) as u8) as char);
        index /= 26;
    }
    out.iter().rev().collect()
}

fn roman_marker(mut index: i32) -> String {
    if index <= 0 || index > 3999 {
        return index.to_string();
    }
    const TABLE: &[(i32, &str)] = &[
        (1000, "M"),
        (900, "CM"),
        (500, "D"),
        (400, "CD"),
        (100, "C"),
        (90, "XC"),
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ];
    let mut out = String::new();
    for &(value, letters) in TABLE {
        while index >= value {
            out.push_str(letters);
            index -= value;
        }
    }
    out
}

/// Anonymous box style with a given display, zero margins/padding/borders.
#[allow(clippy::field_reassign_with_default)]
pub(crate) fn anonymous_style_with(parent: &ComputedStyle, display: Display) -> Arc<ComputedStyle> {
    let mut bm = BoxModelStyle::default();
    bm.display = display;
    bm.width = browser_css::LengthValue::Auto;
    bm.height = browser_css::LengthValue::Auto;
    bm.margin = EdgeLengths::zero();
    bm.padding = EdgeLengths::zero();
    bm.border_width = EdgeSizes::ZERO;
    bm.border_style = browser_css::EdgeStyles::NONE;
    bm.background_color = browser_common::Color::TRANSPARENT;
    bm.position = Position::Static;
    bm.float = browser_css::Float::None;
    bm.clear = browser_css::Clear::None;
    bm.box_sizing = browser_css::BoxSizing::ContentBox;
    bm.overflow_x = Overflow::Visible;
    bm.overflow_y = Overflow::Visible;
    bm.opacity = 1.0;
    bm.border_collapse = parent.box_model.border_collapse;
    bm.border_spacing = parent.box_model.border_spacing;
    bm.vertical_align = browser_css::VerticalAlign::Baseline;
    let _ = BorderStyle::None;
    Arc::new(ComputedStyle {
        inherited: Arc::clone(&parent.inherited),
        box_model: Arc::new(bm),
        flex: ComputedStyle::default_flex(),
        grid: ComputedStyle::default_grid(),
        pseudo: None,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn box_cap_stops_box_creation() {
        let mut dom = DomTree::new();
        for _ in 0..30 {
            let child = dom.create_element("div");
            dom.append_child(NodeId::ROOT, child);
        }
        let styles = StyleTree::default();
        let mut builder = BoxTreeBuilder::new(&dom, &styles);
        builder.limit = 5;
        let root = builder.build_document();
        assert_eq!(root, 0);
        assert!(builder.capped);
        assert!(
            builder.boxes.len() <= 5,
            "box cap exceeded: {}",
            builder.boxes.len()
        );
    }
}
