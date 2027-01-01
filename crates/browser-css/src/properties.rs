//! Parsing of CSS property values and application to computed style groups.

use browser_common::{BorderRadii, Color, CornerRadii, EdgeSizes, NodeId};
use browser_dom::DomTree;

use crate::parser::Declaration;
use crate::style::*;
use crate::tokenizer::{Token, tokenize};
use crate::values::{
    LengthValue, ResolveContext, ascii_lower_cow, component_boundary,
    parse_color_tokens_with_current, parse_length_value, split_commas, split_whitespace,
    tokens_to_string, trim_ws,
};

/// CSS-wide keyword.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Wide {
    Inherit,
    Initial,
    Unset,
}

/// Recognise a single CSS-wide keyword.
pub(crate) fn wide_keyword(toks: &[Token]) -> Option<Wide> {
    let toks = trim_ws(toks);
    let [Token::Ident(s)] = toks else {
        return None;
    };
    match ascii_lower_cow(s).as_ref() {
        "inherit" => Some(Wide::Inherit),
        "initial" => Some(Wide::Initial),
        "unset" | "revert" => Some(Wide::Unset),
        _ => None,
    }
}

/// Whether the named property is inherited by default.
pub(crate) fn is_inherited_property(name: &str) -> bool {
    matches!(
        name,
        "color"
            | "font"
            | "font-family"
            | "font-size"
            | "font-weight"
            | "font-style"
            | "line-height"
            | "text-align"
            | "text-indent"
            | "white-space"
            | "letter-spacing"
            | "word-spacing"
            | "text-decoration"
            | "text-transform"
            | "visibility"
            | "list-style"
            | "list-style-type"
            | "cursor"
            | "pointer-events"
            | "fill"
            | "stroke"
    )
}

/// Reset an inherited property to its initial value.
pub(crate) fn reset_inherited(inherited: &mut InheritedStyle, name: &str) {
    let d = InheritedStyle::default();
    match name {
        "color" => inherited.color = d.color,
        "font" => {
            inherited.font_family = d.font_family;
            inherited.font_size = d.font_size;
            inherited.font_weight = d.font_weight;
            inherited.font_style = d.font_style;
            inherited.line_height = d.line_height;
        }
        "font-family" => inherited.font_family = d.font_family,
        "font-size" => inherited.font_size = d.font_size,
        "font-weight" => inherited.font_weight = d.font_weight,
        "font-style" => inherited.font_style = d.font_style,
        "line-height" => inherited.line_height = d.line_height,
        "text-align" => inherited.text_align = d.text_align,
        "text-indent" => inherited.text_indent = d.text_indent.clone(),
        "white-space" => inherited.white_space = d.white_space,
        "letter-spacing" => inherited.letter_spacing = d.letter_spacing,
        "word-spacing" => inherited.word_spacing = d.word_spacing,
        "text-decoration" => inherited.text_decoration = d.text_decoration,
        "text-transform" => inherited.text_transform = d.text_transform,
        "visibility" => inherited.visibility = d.visibility,
        "list-style" | "list-style-type" => inherited.list_style_type = d.list_style_type,
        "cursor" => inherited.cursor = d.cursor,
        "pointer-events" => inherited.pointer_events = d.pointer_events,
        "fill" => inherited.fill = d.fill,
        "stroke" => inherited.stroke = d.stroke,
        _ => {}
    }
}

/// Copy an inherited property from the parent's computed style (or reset to
/// initial when there is no parent).
pub(crate) fn inherit_inherited(
    inherited: &mut InheritedStyle,
    name: &str,
    parent: Option<&ComputedStyle>,
) {
    match parent {
        None => reset_inherited(inherited, name),
        Some(p) => {
            let pi = &p.inherited;
            match name {
                "color" => inherited.color = pi.color,
                "font" => {
                    inherited.font_family = pi.font_family.clone();
                    inherited.font_size = pi.font_size;
                    inherited.font_weight = pi.font_weight;
                    inherited.font_style = pi.font_style;
                    inherited.line_height = pi.line_height;
                }
                "font-family" => inherited.font_family = pi.font_family.clone(),
                "font-size" => inherited.font_size = pi.font_size,
                "font-weight" => inherited.font_weight = pi.font_weight,
                "font-style" => inherited.font_style = pi.font_style,
                "line-height" => inherited.line_height = pi.line_height,
                "text-align" => inherited.text_align = pi.text_align,
                "text-indent" => inherited.text_indent = pi.text_indent.clone(),
                "white-space" => inherited.white_space = pi.white_space,
                "letter-spacing" => inherited.letter_spacing = pi.letter_spacing,
                "word-spacing" => inherited.word_spacing = pi.word_spacing,
                "text-decoration" => inherited.text_decoration = pi.text_decoration,
                "text-transform" => inherited.text_transform = pi.text_transform,
                "visibility" => inherited.visibility = pi.visibility,
                "list-style" | "list-style-type" => inherited.list_style_type = pi.list_style_type,
                "cursor" => inherited.cursor = pi.cursor,
                "pointer-events" => inherited.pointer_events = pi.pointer_events,
                "fill" => inherited.fill = pi.fill,
                "stroke" => inherited.stroke = pi.stroke,
                _ => {}
            }
        }
    }
}

/// Copy a non-inherited property from the parent's computed style.
fn copy_from_parent(
    name: &str,
    box_m: &mut BoxModelStyle,
    flex: &mut FlexStyle,
    grid: &mut GridStyle,
    parent: &ComputedStyle,
) {
    let pb = &parent.box_model;
    let pf = &parent.flex;
    let pg = &parent.grid;
    match name {
        "display" => box_m.display = pb.display,
        "position" => box_m.position = pb.position,
        "float" => box_m.float = pb.float,
        "clear" => box_m.clear = pb.clear,
        "width" => box_m.width = pb.width.clone(),
        "height" => box_m.height = pb.height.clone(),
        "min-width" => box_m.min_width = pb.min_width.clone(),
        "min-height" => box_m.min_height = pb.min_height.clone(),
        "max-width" => box_m.max_width = pb.max_width.clone(),
        "max-height" => box_m.max_height = pb.max_height.clone(),
        "margin" => box_m.margin = pb.margin.clone(),
        "margin-top" => box_m.margin.top = pb.margin.top.clone(),
        "margin-right" => box_m.margin.right = pb.margin.right.clone(),
        "margin-bottom" => box_m.margin.bottom = pb.margin.bottom.clone(),
        "margin-left" => box_m.margin.left = pb.margin.left.clone(),
        "padding" => box_m.padding = pb.padding.clone(),
        "padding-top" => box_m.padding.top = pb.padding.top.clone(),
        "padding-right" => box_m.padding.right = pb.padding.right.clone(),
        "padding-bottom" => box_m.padding.bottom = pb.padding.bottom.clone(),
        "padding-left" => box_m.padding.left = pb.padding.left.clone(),
        "border" => {
            box_m.border_width = pb.border_width;
            box_m.border_style = pb.border_style;
            box_m.border_color = pb.border_color;
        }
        "border-top" => {
            box_m.border_width.top = pb.border_width.top;
            box_m.border_style.top = pb.border_style.top;
            box_m.border_color.top = pb.border_color.top;
        }
        "border-right" => {
            box_m.border_width.right = pb.border_width.right;
            box_m.border_style.right = pb.border_style.right;
            box_m.border_color.right = pb.border_color.right;
        }
        "border-bottom" => {
            box_m.border_width.bottom = pb.border_width.bottom;
            box_m.border_style.bottom = pb.border_style.bottom;
            box_m.border_color.bottom = pb.border_color.bottom;
        }
        "border-left" => {
            box_m.border_width.left = pb.border_width.left;
            box_m.border_style.left = pb.border_style.left;
            box_m.border_color.left = pb.border_color.left;
        }
        "border-width" => box_m.border_width = pb.border_width,
        "border-style" => box_m.border_style = pb.border_style,
        "border-color" => box_m.border_color = pb.border_color,
        "border-top-width" => box_m.border_width.top = pb.border_width.top,
        "border-right-width" => box_m.border_width.right = pb.border_width.right,
        "border-bottom-width" => box_m.border_width.bottom = pb.border_width.bottom,
        "border-left-width" => box_m.border_width.left = pb.border_width.left,
        "border-top-style" => box_m.border_style.top = pb.border_style.top,
        "border-right-style" => box_m.border_style.right = pb.border_style.right,
        "border-bottom-style" => box_m.border_style.bottom = pb.border_style.bottom,
        "border-left-style" => box_m.border_style.left = pb.border_style.left,
        "border-top-color" => box_m.border_color.top = pb.border_color.top,
        "border-right-color" => box_m.border_color.right = pb.border_color.right,
        "border-bottom-color" => box_m.border_color.bottom = pb.border_color.bottom,
        "border-left-color" => box_m.border_color.left = pb.border_color.left,
        "border-radius" => box_m.border_radius = pb.border_radius,
        "border-top-left-radius" => box_m.border_radius.top_left = pb.border_radius.top_left,
        "border-top-right-radius" => box_m.border_radius.top_right = pb.border_radius.top_right,
        "border-bottom-right-radius" => {
            box_m.border_radius.bottom_right = pb.border_radius.bottom_right;
        }
        "border-bottom-left-radius" => {
            box_m.border_radius.bottom_left = pb.border_radius.bottom_left;
        }
        "box-sizing" => box_m.box_sizing = pb.box_sizing,
        "top" => box_m.top = pb.top.clone(),
        "right" => box_m.right = pb.right.clone(),
        "bottom" => box_m.bottom = pb.bottom.clone(),
        "left" => box_m.left = pb.left.clone(),
        "inset" => {
            box_m.top = pb.top.clone();
            box_m.right = pb.right.clone();
            box_m.bottom = pb.bottom.clone();
            box_m.left = pb.left.clone();
        }
        "aspect-ratio" => box_m.aspect_ratio = pb.aspect_ratio,
        "overflow" => {
            box_m.overflow_x = pb.overflow_x;
            box_m.overflow_y = pb.overflow_y;
        }
        "overflow-x" => box_m.overflow_x = pb.overflow_x,
        "overflow-y" => box_m.overflow_y = pb.overflow_y,
        "z-index" => box_m.z_index = pb.z_index,
        "opacity" => box_m.opacity = pb.opacity,
        "background" => {
            box_m.background_color = pb.background_color;
            box_m.background_image = pb.background_image.clone();
            box_m.background_layers = pb.background_layers.clone();
            box_m.background_repeat = pb.background_repeat;
            box_m.background_size = pb.background_size.clone();
            box_m.background_position = pb.background_position.clone();
        }
        "background-color" => box_m.background_color = pb.background_color,
        "background-image" => {
            box_m.background_image = pb.background_image.clone();
            box_m.background_layers = pb.background_layers.clone();
        }
        "background-repeat" => box_m.background_repeat = pb.background_repeat,
        "background-size" => box_m.background_size = pb.background_size.clone(),
        "background-position" => box_m.background_position = pb.background_position.clone(),
        "mask" => {
            box_m.mask_layers = pb.mask_layers.clone();
            box_m.mask_repeat = pb.mask_repeat;
            box_m.mask_size = pb.mask_size.clone();
            box_m.mask_position = pb.mask_position.clone();
        }
        "mask-image" => box_m.mask_layers = pb.mask_layers.clone(),
        "mask-repeat" => box_m.mask_repeat = pb.mask_repeat,
        "mask-size" => box_m.mask_size = pb.mask_size.clone(),
        "mask-position" => box_m.mask_position = pb.mask_position.clone(),
        "vertical-align" => box_m.vertical_align = pb.vertical_align,
        "content" => box_m.content = pb.content.clone(),
        "border-collapse" => box_m.border_collapse = pb.border_collapse,
        "border-spacing" => box_m.border_spacing = pb.border_spacing,
        "table-layout" => box_m.table_layout = pb.table_layout,
        "transform" => box_m.transform = pb.transform.clone(),
        "transform-origin" => box_m.transform_origin = pb.transform_origin.clone(),
        "translate" => box_m.translate = pb.translate.clone(),
        "rotate" => box_m.rotate = pb.rotate,
        "scale" => box_m.scale = pb.scale,
        "container-type" => box_m.container_type = pb.container_type,
        "container-name" => box_m.container_name = pb.container_name.clone(),
        "container" => {
            box_m.container_type = pb.container_type;
            box_m.container_name = pb.container_name.clone();
        }
        "box-shadow" => box_m.box_shadows = pb.box_shadows.clone(),
        "outline" => box_m.outline = pb.outline,
        "outline-width" => box_m.outline.width = pb.outline.width,
        "outline-style" => box_m.outline.style = pb.outline.style,
        "outline-color" => box_m.outline.color = pb.outline.color,
        "outline-offset" => box_m.outline.offset = pb.outline.offset,
        "object-fit" => box_m.object_fit = pb.object_fit,
        "text-overflow" => box_m.text_overflow = pb.text_overflow,
        "flex" => *flex = (**pf).clone(),
        "flex-flow" => {
            flex.direction = pf.direction;
            flex.wrap = pf.wrap;
        }
        "flex-direction" => flex.direction = pf.direction,
        "flex-wrap" => flex.wrap = pf.wrap,
        "justify-content" => flex.justify_content = pf.justify_content,
        "align-items" => flex.align_items = pf.align_items,
        "align-self" => flex.align_self = pf.align_self,
        "align-content" => flex.align_content = pf.align_content,
        "flex-grow" => flex.grow = pf.grow,
        "flex-shrink" => flex.shrink = pf.shrink,
        "flex-basis" => flex.basis = pf.basis.clone(),
        "order" => flex.order = pf.order,
        "gap" => {
            flex.row_gap = pf.row_gap.clone();
            flex.column_gap = pf.column_gap.clone();
        }
        "row-gap" => flex.row_gap = pf.row_gap.clone(),
        "column-gap" => flex.column_gap = pf.column_gap.clone(),
        "grid-template" => {
            grid.template_columns = pg.template_columns.clone();
            grid.template_rows = pg.template_rows.clone();
            grid.template_areas = pg.template_areas.clone();
        }
        "grid-template-columns" => grid.template_columns = pg.template_columns.clone(),
        "grid-template-rows" => grid.template_rows = pg.template_rows.clone(),
        "grid-template-areas" => grid.template_areas = pg.template_areas.clone(),
        "grid-area" => grid.area = pg.area.clone(),
        "grid-column" => {
            grid.column_start = pg.column_start;
            grid.column_end = pg.column_end;
        }
        "grid-row" => {
            grid.row_start = pg.row_start;
            grid.row_end = pg.row_end;
        }
        "grid-column-start" => grid.column_start = pg.column_start,
        "grid-column-end" => grid.column_end = pg.column_end,
        "grid-row-start" => grid.row_start = pg.row_start,
        "grid-row-end" => grid.row_end = pg.row_end,
        "grid-auto-flow" => grid.auto_flow = pg.auto_flow,
        _ => {}
    }
}

/// Parse a color value, resolving `currentColor`.
pub(crate) fn parse_color_value(toks: &[Token], current_color: Color) -> Option<Color> {
    parse_color_tokens_with_current(toks, Some(current_color))
}

/// Parse a font-size value to px. `ctx.font_size` is the parent font size.
pub(crate) fn parse_font_size(toks: &[Token], ctx: &ResolveContext) -> Option<f32> {
    let parent_font_size = ctx.font_size;
    let toks = trim_ws(toks);
    if let [Token::Ident(s)] = toks {
        let v = match ascii_lower_cow(s).as_ref() {
            "xx-small" => Some(9.0),
            "x-small" => Some(10.0),
            "small" => Some(13.0),
            "medium" => Some(16.0),
            "large" => Some(18.0),
            "x-large" => Some(24.0),
            "xx-large" => Some(32.0),
            "xxx-large" => Some(48.0),
            "smaller" => Some(parent_font_size * 0.8333),
            "larger" => Some(parent_font_size * 1.2),
            _ => None,
        };
        if let Some(v) = v {
            return Some(v);
        }
    }
    match parse_length_value(toks, ctx)? {
        LengthValue::Px(px) if px >= 0.0 => Some(px),
        LengthValue::Percent(p) if p >= 0.0 => Some(parent_font_size * p / 100.0),
        LengthValue::Calc(c) if c.px + c.percent * parent_font_size / 100.0 >= 0.0 => {
            Some(c.px + c.percent * parent_font_size / 100.0)
        }
        LengthValue::Math(e) => {
            let px = e.resolve(parent_font_size);
            (px.is_finite() && px >= 0.0).then_some(px)
        }
        _ => None,
    }
}

fn parse_len_auto(toks: &[Token], ctx: &ResolveContext) -> Option<LengthValue> {
    let t = trim_ws(toks);
    if let [Token::Ident(s)] = t {
        if s.eq_ignore_ascii_case("auto") {
            return Some(LengthValue::Auto);
        }
        return None;
    }
    parse_length_value(t, ctx)
}

fn parse_len_sizing(toks: &[Token], ctx: &ResolveContext) -> Option<LengthValue> {
    let t = trim_ws(toks);
    if let [Token::Ident(s)] = t {
        let lower = ascii_lower_cow(s);
        match lower.as_ref() {
            "auto" => return Some(LengthValue::Auto),
            "none" | "min-content" | "max-content" | "fit-content" => {
                return Some(LengthValue::Keyword(lower.into_owned()));
            }
            _ => return None,
        }
    }
    parse_length_value(t, ctx)
}

fn parse_four<T: Clone>(toks: &[Token], f: impl Fn(&[Token]) -> Option<T>) -> Option<[T; 4]> {
    let parts = split_whitespace(toks);
    if parts.is_empty() || parts.len() > 4 {
        return None;
    }
    let vals: Vec<T> = parts.iter().map(|p| f(p)).collect::<Option<Vec<T>>>()?;
    Some(match vals.len() {
        1 => [
            vals[0].clone(),
            vals[0].clone(),
            vals[0].clone(),
            vals[0].clone(),
        ],
        2 => [
            vals[0].clone(),
            vals[1].clone(),
            vals[0].clone(),
            vals[1].clone(),
        ],
        3 => [
            vals[0].clone(),
            vals[1].clone(),
            vals[2].clone(),
            vals[1].clone(),
        ],
        _ => [
            vals[0].clone(),
            vals[1].clone(),
            vals[2].clone(),
            vals[3].clone(),
        ],
    })
}

fn parse_border_style(toks: &[Token]) -> Option<BorderStyle> {
    let toks = trim_ws(toks);
    let [Token::Ident(s)] = toks else {
        return None;
    };
    Some(match ascii_lower_cow(s).as_ref() {
        "none" => BorderStyle::None,
        "hidden" => BorderStyle::Hidden,
        "solid" => BorderStyle::Solid,
        "dashed" => BorderStyle::Dashed,
        "dotted" => BorderStyle::Dotted,
        "double" => BorderStyle::Double,
        "groove" => BorderStyle::Groove,
        "ridge" => BorderStyle::Ridge,
        "inset" => BorderStyle::Inset,
        "outset" => BorderStyle::Outset,
        _ => return None,
    })
}

fn parse_border_width(toks: &[Token], ctx: &ResolveContext) -> Option<f32> {
    let toks = trim_ws(toks);
    if let [Token::Ident(s)] = toks {
        return match ascii_lower_cow(s).as_ref() {
            "thin" => Some(1.0),
            "medium" => Some(3.0),
            "thick" => Some(5.0),
            _ => None,
        };
    }
    match parse_length_value(toks, ctx)? {
        LengthValue::Px(px) => Some(px.max(0.0)),
        _ => None,
    }
}

fn parse_display(toks: &[Token]) -> Option<Display> {
    let toks = trim_ws(toks);
    let [Token::Ident(s)] = toks else {
        return None;
    };
    Some(match ascii_lower_cow(s).as_ref() {
        "block" => Display::Block,
        "inline" => Display::Inline,
        "inline-block" => Display::InlineBlock,
        "flex" => Display::Flex,
        "inline-flex" => Display::InlineFlex,
        "grid" => Display::Grid,
        "inline-grid" => Display::InlineGrid,
        "none" => Display::None,
        "list-item" => Display::ListItem,
        "table" => Display::Table,
        "inline-table" => Display::InlineTable,
        "table-row" => Display::TableRow,
        "table-row-group" => Display::TableRowGroup,
        "table-header-group" => Display::TableHeaderGroup,
        "table-footer-group" => Display::TableFooterGroup,
        "table-cell" => Display::TableCell,
        "table-column" => Display::TableColumn,
        "table-column-group" => Display::TableColumnGroup,
        "table-caption" => Display::TableCaption,
        "flow-root" => Display::FlowRoot,
        "contents" => Display::Contents,
        _ => return None,
    })
}

fn parse_overflow(toks: &[Token]) -> Option<Overflow> {
    let toks = trim_ws(toks);
    let [Token::Ident(s)] = toks else {
        return None;
    };
    Some(match ascii_lower_cow(s).as_ref() {
        "visible" => Overflow::Visible,
        "hidden" => Overflow::Hidden,
        "scroll" => Overflow::Scroll,
        "clip" => Overflow::Clip,
        "auto" => Overflow::Auto,
        _ => return None,
    })
}

fn parse_font_family(toks: &[Token]) -> Option<Vec<String>> {
    let toks = trim_ws(toks);
    if toks.is_empty() {
        return None;
    }
    let mut families = Vec::new();
    for part in split_commas(toks) {
        let part = trim_ws(part);
        if part.is_empty() {
            continue;
        }
        match part {
            [Token::String(s)] => families.push(s.clone()),
            _ => {
                let s = tokens_to_string(part);
                let s = s.trim().to_string();
                if !s.is_empty() {
                    families.push(s);
                }
            }
        }
    }
    if families.is_empty() {
        None
    } else {
        Some(families)
    }
}

fn parse_line_height(toks: &[Token], font_size: f32, ctx: &ResolveContext) -> Option<LineHeight> {
    let toks = trim_ws(toks);
    if let [Token::Ident(s)] = toks {
        if s.eq_ignore_ascii_case("normal") {
            return Some(LineHeight::Normal);
        }
        return None;
    }
    if let [Token::Number(n)] = toks
        && *n >= 0.0
    {
        return Some(LineHeight::Number(*n));
    }
    match parse_length_value(toks, ctx)? {
        LengthValue::Px(px) => Some(LineHeight::Px(px)),
        LengthValue::Percent(p) => Some(LineHeight::Px(font_size * p / 100.0)),
        LengthValue::Calc(c) => Some(LineHeight::Px(c.px + c.percent * font_size / 100.0)),
        LengthValue::Math(e) => {
            let px = e.resolve(font_size);
            px.is_finite().then_some(LineHeight::Px(px))
        }
        _ => None,
    }
}

fn parse_single_number(toks: &[Token]) -> Option<f32> {
    let toks = trim_ws(toks);
    let [Token::Number(n)] = toks else {
        return None;
    };
    Some(*n)
}

fn parse_single_int(toks: &[Token]) -> Option<i32> {
    let n = parse_single_number(toks)?;
    if n.fract() == 0.0 && n.abs() < 2e9 {
        Some(n as i32)
    } else {
        None
    }
}

fn parse_border_parts(
    toks: &[Token],
    ctx: &ResolveContext,
    current_color: Color,
) -> Option<(Option<f32>, Option<BorderStyle>, Option<Color>)> {
    let parts = split_whitespace(toks);
    if parts.is_empty() {
        return None;
    }
    let mut width = None;
    let mut style = None;
    let mut color = None;
    for part in parts {
        if style.is_none()
            && let Some(s) = parse_border_style(part)
        {
            style = Some(s);
            continue;
        }
        if width.is_none()
            && let Some(w) = parse_border_width(part, ctx)
        {
            width = Some(w);
            continue;
        }
        if color.is_none()
            && let Some(c) = parse_color_value(part, current_color)
        {
            color = Some(c);
            continue;
        }
        return None;
    }
    Some((width, style, color))
}

/// Parse `aspect-ratio`: `auto`, `none`, `<number>`, or `<number> / <number>`.
/// Returns `None` for invalid syntax and `Some(None)` for `auto`/`none`.
fn parse_aspect_ratio(toks: &[Token]) -> Option<Option<f32>> {
    let mut t = trim_ws(toks);
    if t.is_empty() {
        return None;
    }
    if let [Token::Ident(s)] = t {
        let lower = ascii_lower_cow(s);
        if lower == "auto" || lower == "none" {
            return Some(None);
        }
        return None;
    }
    if let Some(Token::Ident(s)) = t.first()
        && s.eq_ignore_ascii_case("auto")
    {
        t = trim_ws(&t[1..]);
        if t.is_empty() {
            return Some(None);
        }
    }
    let parse_num = |part: &[Token]| -> Option<f32> {
        match trim_ws(part) {
            [Token::Number(n)] if n.is_finite() && *n > 0.0 => Some(*n),
            _ => None,
        }
    };
    let parts = split_on_slash(t);
    match parts.as_slice() {
        [one] => Some(Some(parse_num(one)?)),
        [num, den] => {
            let a = parse_num(num)?;
            let b = parse_num(den)?;
            let r = a / b;
            if r.is_finite() && r > 0.0 {
                Some(Some(r))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn parse_content(toks: &[Token]) -> Option<Content> {
    let toks = trim_ws(toks);
    if let [Token::Ident(s)] = toks {
        if s.eq_ignore_ascii_case("none") {
            return Some(Content::None);
        }
        if s.eq_ignore_ascii_case("normal") {
            return Some(Content::Normal);
        }
    }
    let mut items: Vec<ContentItem> = Vec::new();
    let mut i = 0usize;
    while i < toks.len() {
        match &toks[i] {
            Token::Whitespace => i += 1,
            Token::String(s) => {
                if let Some(ContentItem::Text(prev)) = items.last_mut() {
                    prev.push_str(s);
                } else {
                    items.push(ContentItem::Text(s.clone()));
                }
                i += 1;
            }
            Token::Function(name) if name.eq_ignore_ascii_case("attr") => {
                let mut depth = 1i32;
                let mut j = i + 1;
                while j < toks.len() {
                    match &toks[j] {
                        Token::Function(_) | Token::LParen => depth += 1,
                        Token::RParen => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    j += 1;
                }
                if j >= toks.len() {
                    return None;
                }
                let arg = trim_ws(&toks[i + 1..j]);
                let attr_name = match arg {
                    [Token::Ident(s)] | [Token::String(s)] if !s.is_empty() => s.clone(),
                    _ => return None,
                };
                items.push(ContentItem::Attr(attr_name));
                i = j + 1;
            }
            _ => i += 1,
        }
    }
    match items.len() {
        0 => None,
        1 => match items.pop()? {
            ContentItem::Text(text) => Some(Content::Text(text)),
            ContentItem::Attr(name) => Some(Content::Attr(name)),
        },
        _ => Some(Content::Parts(items)),
    }
}

fn parse_grid_line(toks: &[Token]) -> Option<GridLine> {
    let parts = split_whitespace(toks);
    match parts.as_slice() {
        [one] => match &one[..] {
            [Token::Ident(s)] if s.eq_ignore_ascii_case("auto") => Some(GridLine::Auto),
            [Token::Number(n)] if n.fract() == 0.0 => {
                let n = *n as i32;
                if n == 0 {
                    None
                } else {
                    Some(GridLine::Line(n))
                }
            }
            [Token::Ident(_)] => Some(GridLine::Auto), // named grid lines unsupported
            _ => None,
        },
        [first, second] => match (&first[..], &second[..]) {
            ([Token::Ident(s)], [Token::Number(n)])
                if s.eq_ignore_ascii_case("span") && n.fract() == 0.0 =>
            {
                Some(GridLine::Span((*n as i32).max(1)))
            }
            _ => None,
        },
        _ => None,
    }
}

/// Parse `grid-template-areas`: whitespace-separated quoted row strings.
fn parse_grid_template_areas(toks: &[Token]) -> Option<Vec<Vec<Option<String>>>> {
    let mut rows: Vec<Vec<Option<String>>> = Vec::new();
    for part in split_whitespace(toks) {
        match part {
            [Token::String(s)] => {
                let cells: Vec<Option<String>> = s
                    .split_whitespace()
                    .map(|w| if w == "." { None } else { Some(w.to_string()) })
                    .collect();
                if !cells.is_empty() {
                    rows.push(cells);
                }
            }
            [Token::Ident(s)] if s.eq_ignore_ascii_case("none") => return Some(Vec::new()),
            _ => {}
        }
    }
    if rows.is_empty() {
        return None;
    }
    let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    for row in &mut rows {
        while row.len() < cols {
            row.push(None);
        }
    }
    Some(rows)
}

/// Split a `grid-template` shorthand at its top-level `/`.
fn split_grid_template_slash(toks: &[Token]) -> Option<(&[Token], Option<&[Token]>)> {
    let mut depth = 0i32;
    let mut slash = None;
    for (i, tok) in toks.iter().enumerate() {
        match tok {
            Token::LParen | Token::LBracket | Token::LBrace | Token::Function(_) => depth += 1,
            Token::RParen | Token::RBracket | Token::RBrace => depth = depth.saturating_sub(1),
            Token::Delim('/') if depth == 0 => {
                if slash.is_some() {
                    return None;
                }
                slash = Some(i);
            }
            _ => {}
        }
    }
    match slash {
        Some(i) => Some((&toks[..i], Some(&toks[i + 1..]))),
        None => Some((toks, None)),
    }
}

struct GridTemplateShorthand {
    rows: Vec<GridTrack>,
    columns: Vec<GridTrack>,
    areas: Vec<Vec<Option<String>>>,
}

/// Parse `grid-template` shorthand: area strings with optional row track
/// sizes, optionally followed by `/ <column-track-list>`.
fn parse_grid_template_shorthand(
    toks: &[Token],
    ctx: &ResolveContext,
) -> Option<GridTemplateShorthand> {
    let toks = trim_ws(toks);
    if let [Token::Ident(s)] = toks
        && s.eq_ignore_ascii_case("none")
    {
        return Some(GridTemplateShorthand {
            rows: Vec::new(),
            columns: Vec::new(),
            areas: Vec::new(),
        });
    }
    let (left, right) = split_grid_template_slash(toks)?;
    let left_parts = split_whitespace(left);
    let has_strings = left_parts
        .iter()
        .any(|part| matches!(part, [Token::String(_)]));
    let mut row_tracks: Vec<GridTrack> = Vec::new();
    let mut areas: Vec<Vec<Option<String>>> = Vec::new();
    if has_strings {
        areas = parse_grid_template_areas(left)?;
        let mut pending: Vec<Token> = Vec::new();
        let mut seen_string = false;
        for part in &left_parts {
            if matches!(part, [Token::String(_)]) {
                if seen_string {
                    if pending.is_empty() {
                        row_tracks.push(GridTrack::Auto);
                    } else {
                        let tracks = parse_grid_tracks(&pending, ctx)?;
                        if tracks.len() != 1 {
                            return None;
                        }
                        row_tracks.push(tracks[0].clone());
                    }
                    pending.clear();
                }
                seen_string = true;
            } else if seen_string {
                if !pending.is_empty() {
                    pending.push(Token::Whitespace);
                }
                pending.extend_from_slice(part);
            }
        }
        if seen_string {
            if pending.is_empty() {
                row_tracks.push(GridTrack::Auto);
            } else {
                let tracks = parse_grid_tracks(&pending, ctx)?;
                if tracks.len() != 1 {
                    return None;
                }
                row_tracks.push(tracks[0].clone());
            }
        }
        // Keep row tracks aligned with area rows when a row size is omitted.
        while row_tracks.len() < areas.len() {
            row_tracks.push(GridTrack::Auto);
        }
        row_tracks.truncate(areas.len());
    } else {
        let left_trim = trim_ws(left);
        if !left_trim.is_empty() {
            row_tracks = parse_grid_tracks(left_trim, ctx)?;
        }
    }
    let columns = match right {
        Some(right) => {
            let right_trim = trim_ws(right);
            if right_trim.is_empty() {
                return None;
            }
            parse_grid_tracks(right_trim, ctx)?
        }
        None => Vec::new(),
    };
    Some(GridTemplateShorthand {
        rows: row_tracks,
        columns,
        areas,
    })
}

/// Parse one `grid-template-columns/rows` track list.
pub(crate) fn parse_grid_tracks(toks: &[Token], ctx: &ResolveContext) -> Option<Vec<GridTrack>> {
    let toks = trim_ws(toks);
    if toks.is_empty() {
        return None;
    }
    if let [Token::Ident(s)] = toks
        && s.eq_ignore_ascii_case("none")
    {
        return Some(Vec::new());
    }
    let mut tracks = Vec::new();
    let mut i = 0;
    while i < toks.len() {
        if toks[i].is_whitespace() {
            i += 1;
            continue;
        }
        let (track, next) = parse_one_track(toks, i, ctx)?;
        tracks.push(track);
        i = next;
    }
    if tracks.is_empty() {
        None
    } else {
        Some(tracks)
    }
}

fn find_rparen(toks: &[Token], start: usize) -> Option<usize> {
    let mut depth = 1i32;
    let mut i = start;
    while i < toks.len() {
        match &toks[i] {
            Token::Function(_) | Token::LParen => depth += 1,
            Token::RParen => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            Token::Eof => return None,
            _ => {}
        }
        i += 1;
    }
    None
}

fn parse_one_track(toks: &[Token], pos: usize, ctx: &ResolveContext) -> Option<(GridTrack, usize)> {
    match toks.get(pos)? {
        Token::Function(name) if name.eq_ignore_ascii_case("minmax") => {
            let end = find_rparen(toks, pos + 1)?;
            let inner = &toks[pos + 1..end];
            let args = split_commas(inner);
            if args.len() != 2 {
                return None;
            }
            let (a, an) = parse_one_track(trim_ws(args[0]), 0, ctx)?;
            if an != trim_ws(args[0]).len() {
                return None;
            }
            let (b, bn) = parse_one_track(trim_ws(args[1]), 0, ctx)?;
            if bn != trim_ws(args[1]).len() {
                return None;
            }
            Some((GridTrack::MinMax(Box::new(a), Box::new(b)), end + 1))
        }
        Token::Function(name) if name.eq_ignore_ascii_case("repeat") => {
            let end = find_rparen(toks, pos + 1)?;
            let inner = trim_ws(&toks[pos + 1..end]);
            let args = split_commas(inner);
            if args.len() < 2 {
                return None;
            }
            let count = match trim_ws(args[0]) {
                [Token::Number(n)] if n.fract() == 0.0 && *n >= 1.0 => {
                    RepeatCount::Count(*n as u32)
                }
                [Token::Ident(s)] if s.eq_ignore_ascii_case("auto-fill") => RepeatCount::AutoFill,
                [Token::Ident(s)] if s.eq_ignore_ascii_case_fit() => RepeatCount::AutoFit,
                _ => return None,
            };
            let mut inner_tracks = Vec::new();
            for arg in &args[1..] {
                let arg_toks = trim_ws(arg);
                let mut j = 0;
                while j < arg_toks.len() {
                    if arg_toks[j].is_whitespace() {
                        j += 1;
                        continue;
                    }
                    let (t, next) = parse_one_track(arg_toks, j, ctx)?;
                    inner_tracks.push(t);
                    j = next;
                }
            }
            if inner_tracks.is_empty() {
                return None;
            }
            Some((
                GridTrack::Repeat {
                    count,
                    tracks: inner_tracks,
                },
                end + 1,
            ))
        }
        Token::Function(name) if name.eq_ignore_ascii_case("fit-content") => {
            let end = find_rparen(toks, pos + 1)?;
            Some((GridTrack::Auto, end + 1))
        }
        Token::Function(name)
            if name.eq_ignore_ascii_case("min")
                || name.eq_ignore_ascii_case("max")
                || name.eq_ignore_ascii_case("clamp") =>
        {
            let end = find_rparen(toks, pos + 1)?;
            match parse_length_value(&toks[pos..=end], ctx)? {
                LengthValue::Px(px) => Some((GridTrack::Px(px), end + 1)),
                LengthValue::Percent(p) => Some((GridTrack::Percent(p), end + 1)),
                LengthValue::Calc(c) if c.percent == 0.0 => Some((GridTrack::Px(c.px), end + 1)),
                LengthValue::Calc(c) if c.px == 0.0 => {
                    Some((GridTrack::Percent(c.percent), end + 1))
                }
                _ => None,
            }
        }
        Token::Dimension(n, u) if u.eq_ignore_ascii_case("fr") => {
            Some((GridTrack::Fr(n.max(0.0)), pos + 1))
        }
        Token::Dimension(_, _) | Token::Percentage(_) | Token::Number(_) => {
            match parse_length_value(&toks[pos..pos + 1], ctx)? {
                LengthValue::Px(px) => Some((GridTrack::Px(px), pos + 1)),
                LengthValue::Percent(p) => Some((GridTrack::Percent(p), pos + 1)),
                LengthValue::Calc(c) => {
                    if c.percent == 0.0 {
                        Some((GridTrack::Px(c.px), pos + 1))
                    } else if c.px == 0.0 {
                        Some((GridTrack::Percent(c.percent), pos + 1))
                    } else {
                        Some((GridTrack::Px(c.px), pos + 1))
                    }
                }
                _ => None,
            }
        }
        Token::Ident(s) => {
            let t = match ascii_lower_cow(s).as_ref() {
                "auto" => GridTrack::Auto,
                "min-content" => GridTrack::MinContent,
                "max-content" => GridTrack::MaxContent,
                _ => return None,
            };
            Some((t, pos + 1))
        }
        _ => None,
    }
}

trait RepeatFitExt {
    fn eq_ignore_ascii_case_fit(&self) -> bool;
}
impl RepeatFitExt for str {
    fn eq_ignore_ascii_case_fit(&self) -> bool {
        self.eq_ignore_ascii_case("auto-fit")
    }
}

fn parse_px_len(toks: &[Token], ctx: &ResolveContext) -> Option<f32> {
    match parse_length_value(toks, ctx)? {
        LengthValue::Px(px) => Some(px),
        LengthValue::Percent(p) => Some(0.0f32.max(p)),
        _ => None,
    }
}

/// Apply one declaration (already var-expanded) to the style groups.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_property(
    name: &str,
    value: &[Token],
    wide: Option<Wide>,
    inherited: &mut InheritedStyle,
    box_m: &mut BoxModelStyle,
    flex: &mut FlexStyle,
    grid: &mut GridStyle,
    parent: Option<&ComputedStyle>,
    ctx: &ResolveContext,
    current_color: Color,
    source_base: Option<&str>,
) {
    // Logical longhands for the default `horizontal-tb` LTR writing mode.
    let name = match name {
        "margin-inline-start" => "margin-left",
        "margin-inline-end" => "margin-right",
        "margin-block-start" => "margin-top",
        "margin-block-end" => "margin-bottom",
        "padding-inline-start" => "padding-left",
        "padding-inline-end" => "padding-right",
        "padding-block-start" => "padding-top",
        "padding-block-end" => "padding-bottom",
        "-webkit-mask" => "mask",
        "-webkit-mask-image" => "mask-image",
        "-webkit-mask-repeat" => "mask-repeat",
        "-webkit-mask-size" => "mask-size",
        "-webkit-mask-position" => "mask-position",
        _ => name,
    };
    if let Some(w) = wide {
        if is_inherited_property(name) {
            match w {
                Wide::Initial => reset_inherited(inherited, name),
                Wide::Inherit | Wide::Unset => inherit_inherited(inherited, name, parent),
            }
        } else {
            match w {
                Wide::Inherit => {
                    if let Some(p) = parent {
                        copy_from_parent(name, box_m, flex, grid, p);
                    }
                }
                _ => {
                    // Specified initial (border-width medium = 3px before
                    // finalization) so `border-width: initial` behaves right.
                    let mut initial = ComputedStyle::initial();
                    initial.box_model = std::sync::Arc::new(BoxModelStyle::default());
                    copy_from_parent(name, box_m, flex, grid, &initial);
                }
            }
        }
        return;
    }

    match name {
        // ---- display / positioning ----
        "display" => {
            if let Some(v) = parse_display(value) {
                box_m.display = v;
            }
        }
        "position" => {
            if let [Token::Ident(s)] = trim_ws(value) {
                box_m.position = match ascii_lower_cow(s).as_ref() {
                    "static" => Position::Static,
                    "relative" => Position::Relative,
                    "absolute" => Position::Absolute,
                    "fixed" => Position::Fixed,
                    "sticky" => Position::Sticky,
                    _ => return,
                };
            }
        }
        "float" => {
            if let [Token::Ident(s)] = trim_ws(value) {
                box_m.float = match ascii_lower_cow(s).as_ref() {
                    "left" | "inline-start" => Float::Left,
                    "right" | "inline-end" => Float::Right,
                    "none" => Float::None,
                    _ => return,
                };
            }
        }
        "clear" => {
            if let [Token::Ident(s)] = trim_ws(value) {
                box_m.clear = match ascii_lower_cow(s).as_ref() {
                    "none" => Clear::None,
                    "left" => Clear::Left,
                    "right" => Clear::Right,
                    "both" => Clear::Both,
                    _ => return,
                };
            }
        }
        // ---- sizing ----
        "width" => {
            if let Some(v) = parse_len_sizing(value, ctx) {
                box_m.width = v;
            }
        }
        "height" => {
            if let Some(v) = parse_len_sizing(value, ctx) {
                box_m.height = v;
            }
        }
        "min-width" => {
            if let Some(v) = parse_len_sizing(value, ctx) {
                box_m.min_width = v;
            }
        }
        "min-height" => {
            if let Some(v) = parse_len_sizing(value, ctx) {
                box_m.min_height = v;
            }
        }
        "max-width" => {
            if let Some(v) = parse_len_sizing(value, ctx) {
                box_m.max_width = v;
            }
        }
        "max-height" => {
            if let Some(v) = parse_len_sizing(value, ctx) {
                box_m.max_height = v;
            }
        }
        // ---- margins ----
        "margin-inline" => {
            if let Some([s, e]) =
                parse_four(value, |p| parse_len_auto(p, ctx)).map(|[a, b, _, _]| [a, b])
            {
                box_m.margin.left = s;
                box_m.margin.right = e;
            }
        }
        "margin-block" => {
            if let Some([s, e]) =
                parse_four(value, |p| parse_len_auto(p, ctx)).map(|[a, b, _, _]| [a, b])
            {
                box_m.margin.top = s;
                box_m.margin.bottom = e;
            }
        }
        "margin" => {
            if let Some([t, r, b, l]) = parse_four(value, |p| parse_len_auto(p, ctx)) {
                box_m.margin = EdgeLengths {
                    top: t,
                    right: r,
                    bottom: b,
                    left: l,
                };
            }
        }
        "margin-top" => {
            if let Some(v) = parse_len_auto(value, ctx) {
                box_m.margin.top = v;
            }
        }
        "margin-right" => {
            if let Some(v) = parse_len_auto(value, ctx) {
                box_m.margin.right = v;
            }
        }
        "margin-bottom" => {
            if let Some(v) = parse_len_auto(value, ctx) {
                box_m.margin.bottom = v;
            }
        }
        "margin-left" => {
            if let Some(v) = parse_len_auto(value, ctx) {
                box_m.margin.left = v;
            }
        }
        // ---- paddings ----
        "padding-inline" => {
            if let Some([s, e]) =
                parse_four(value, |p| parse_length_value(p, ctx)).map(|[a, b, _, _]| [a, b])
            {
                box_m.padding.left = s;
                box_m.padding.right = e;
            }
        }
        "padding-block" => {
            if let Some([s, e]) =
                parse_four(value, |p| parse_length_value(p, ctx)).map(|[a, b, _, _]| [a, b])
            {
                box_m.padding.top = s;
                box_m.padding.bottom = e;
            }
        }
        "padding" => {
            if let Some([t, r, b, l]) = parse_four(value, |p| parse_length_value(p, ctx)) {
                box_m.padding = EdgeLengths {
                    top: t,
                    right: r,
                    bottom: b,
                    left: l,
                };
            }
        }
        "padding-top" => {
            if let Some(v) = parse_length_value(value, ctx) {
                box_m.padding.top = v;
            }
        }
        "padding-right" => {
            if let Some(v) = parse_length_value(value, ctx) {
                box_m.padding.right = v;
            }
        }
        "padding-bottom" => {
            if let Some(v) = parse_length_value(value, ctx) {
                box_m.padding.bottom = v;
            }
        }
        "padding-left" => {
            if let Some(v) = parse_length_value(value, ctx) {
                box_m.padding.left = v;
            }
        }
        // ---- borders ----
        "border" => {
            if let Some((w, s, c)) = parse_border_parts(value, ctx, current_color) {
                box_m.border_width = EdgeSizes::uniform(w.unwrap_or(3.0));
                box_m.border_style = EdgeStyles {
                    top: s.unwrap_or(BorderStyle::None),
                    right: s.unwrap_or(BorderStyle::None),
                    bottom: s.unwrap_or(BorderStyle::None),
                    left: s.unwrap_or(BorderStyle::None),
                };
                box_m.border_color = EdgeColors::uniform(c.unwrap_or(current_color));
            }
        }
        "border-top" | "border-right" | "border-bottom" | "border-left" => {
            if let Some((w, s, c)) = parse_border_parts(value, ctx, current_color) {
                apply_border_side(
                    box_m,
                    name,
                    w.unwrap_or(3.0),
                    s.unwrap_or(BorderStyle::None),
                    c.unwrap_or(current_color),
                );
            }
        }
        "border-width" => {
            if let Some([t, r, b, l]) = parse_four(value, |p| parse_border_width(p, ctx)) {
                box_m.border_width = EdgeSizes::new(t, r, b, l);
            }
        }
        "border-style" => {
            if let Some([t, r, b, l]) = parse_four(value, parse_border_style) {
                box_m.border_style = EdgeStyles {
                    top: t,
                    right: r,
                    bottom: b,
                    left: l,
                };
            }
        }
        "border-color" => {
            if let Some([t, r, b, l]) = parse_four(value, |p| parse_color_value(p, current_color)) {
                box_m.border_color = EdgeColors {
                    top: t,
                    right: r,
                    bottom: b,
                    left: l,
                };
            }
        }
        "border-top-width" => {
            if let Some(w) = parse_border_width(value, ctx) {
                box_m.border_width.top = w;
            }
        }
        "border-right-width" => {
            if let Some(w) = parse_border_width(value, ctx) {
                box_m.border_width.right = w;
            }
        }
        "border-bottom-width" => {
            if let Some(w) = parse_border_width(value, ctx) {
                box_m.border_width.bottom = w;
            }
        }
        "border-left-width" => {
            if let Some(w) = parse_border_width(value, ctx) {
                box_m.border_width.left = w;
            }
        }
        "border-top-style" => {
            if let Some(s) = parse_border_style(value) {
                box_m.border_style.top = s;
            }
        }
        "border-right-style" => {
            if let Some(s) = parse_border_style(value) {
                box_m.border_style.right = s;
            }
        }
        "border-bottom-style" => {
            if let Some(s) = parse_border_style(value) {
                box_m.border_style.bottom = s;
            }
        }
        "border-left-style" => {
            if let Some(s) = parse_border_style(value) {
                box_m.border_style.left = s;
            }
        }
        "border-top-color" => {
            if let Some(c) = parse_color_value(value, current_color) {
                box_m.border_color.top = c;
            }
        }
        "border-right-color" => {
            if let Some(c) = parse_color_value(value, current_color) {
                box_m.border_color.right = c;
            }
        }
        "border-bottom-color" => {
            if let Some(c) = parse_color_value(value, current_color) {
                box_m.border_color.bottom = c;
            }
        }
        "border-left-color" => {
            if let Some(c) = parse_color_value(value, current_color) {
                box_m.border_color.left = c;
            }
        }
        "border-radius" => {
            if let Some(vals) = parse_four(value, |p| parse_px_len(p, ctx)) {
                let c = |v: f32| CornerRadii::new(v.max(0.0), v.max(0.0));
                box_m.border_radius = BorderRadii {
                    top_left: c(vals[0]),
                    top_right: c(vals[1]),
                    bottom_right: c(vals[2]),
                    bottom_left: c(vals[3]),
                };
            }
        }
        "border-top-left-radius" => {
            if let Some(v) = parse_px_len(value, ctx) {
                box_m.border_radius.top_left = CornerRadii::new(v.max(0.0), v.max(0.0));
            }
        }
        "border-top-right-radius" => {
            if let Some(v) = parse_px_len(value, ctx) {
                box_m.border_radius.top_right = CornerRadii::new(v.max(0.0), v.max(0.0));
            }
        }
        "border-bottom-right-radius" => {
            if let Some(v) = parse_px_len(value, ctx) {
                box_m.border_radius.bottom_right = CornerRadii::new(v.max(0.0), v.max(0.0));
            }
        }
        "border-bottom-left-radius" => {
            if let Some(v) = parse_px_len(value, ctx) {
                box_m.border_radius.bottom_left = CornerRadii::new(v.max(0.0), v.max(0.0));
            }
        }
        "box-sizing" => {
            if let [Token::Ident(s)] = trim_ws(value) {
                match ascii_lower_cow(s).as_ref() {
                    "content-box" => box_m.box_sizing = BoxSizing::ContentBox,
                    "border-box" => box_m.box_sizing = BoxSizing::BorderBox,
                    _ => {}
                }
            }
        }
        // ---- insets ----
        "top" => {
            if let Some(v) = parse_len_auto(value, ctx) {
                box_m.top = v;
            }
        }
        "right" => {
            if let Some(v) = parse_len_auto(value, ctx) {
                box_m.right = v;
            }
        }
        "bottom" => {
            if let Some(v) = parse_len_auto(value, ctx) {
                box_m.bottom = v;
            }
        }
        "left" => {
            if let Some(v) = parse_len_auto(value, ctx) {
                box_m.left = v;
            }
        }
        "inset" => {
            if let Some([t, r, b, l]) = parse_four(value, |p| parse_len_auto(p, ctx)) {
                box_m.top = t;
                box_m.right = r;
                box_m.bottom = b;
                box_m.left = l;
            }
        }
        // ---- overflow / stacking / opacity ----
        "overflow" => {
            let parts = split_whitespace(value);
            if parts.len() == 1 {
                if let Some(o) = parse_overflow(parts[0]) {
                    box_m.overflow_x = o;
                    box_m.overflow_y = o;
                }
            } else if parts.len() == 2
                && let (Some(x), Some(y)) = (parse_overflow(parts[0]), parse_overflow(parts[1]))
            {
                box_m.overflow_x = x;
                box_m.overflow_y = y;
            }
        }
        "overflow-x" => {
            if let Some(o) = parse_overflow(value) {
                box_m.overflow_x = o;
            }
        }
        "overflow-y" => {
            if let Some(o) = parse_overflow(value) {
                box_m.overflow_y = o;
            }
        }
        "z-index" => {
            if let [Token::Ident(s)] = trim_ws(value) {
                if s.eq_ignore_ascii_case("auto") {
                    box_m.z_index = None;
                }
            } else if let Some(n) = parse_single_int(value) {
                box_m.z_index = Some(n);
            }
        }
        "opacity" => {
            let v = trim_ws(value);
            let n = match v {
                [Token::Number(n)] => Some(*n),
                [Token::Percentage(p)] => Some(*p / 100.0),
                _ => None,
            };
            if let Some(n) = n {
                box_m.opacity = n.clamp(0.0, 1.0);
            }
        }
        // ---- background ----
        "background-color" => {
            if let Some(c) = parse_color_value(value, current_color) {
                box_m.background_color = c;
            }
        }
        "background-image" => {
            if let Some(layers) =
                parse_background_image_list(value, ctx, current_color, source_base)
            {
                box_m.background_image = layers.first().map(|layer| match layer {
                    BackgroundImage::Url { url, .. } => format!("url({url})"),
                    BackgroundImage::Gradient(_) => {
                        tokens_to_string(trim_ws(value)).trim().to_string()
                    }
                });
                box_m.background_layers = layers;
            }
        }
        "background-repeat" => {
            if let Some(r) = parse_background_repeat(value) {
                box_m.background_repeat = r;
            }
        }
        "background-size" => {
            if let Some(s) = parse_background_size(value, ctx) {
                box_m.background_size = s;
            }
        }
        "background-position" => {
            if let Some(p) = parse_background_position(value, ctx) {
                box_m.background_position = p;
            }
        }
        "background" => {
            if let Some(parsed) = parse_background_shorthand(value, ctx, current_color, source_base)
            {
                box_m.background_color = parsed.color;
                box_m.background_image = parsed.legacy_image;
                box_m.background_layers = parsed.layers;
                box_m.background_repeat = parsed.repeat;
                box_m.background_size = parsed.size;
                box_m.background_position = parsed.position;
            }
        }
        // ---- mask ----
        "mask-image" => {
            if let Some(layers) =
                parse_background_image_list(value, ctx, current_color, source_base)
            {
                box_m.mask_layers = layers;
            }
        }
        "mask-repeat" => {
            if let Some(r) = parse_background_repeat(value) {
                box_m.mask_repeat = r;
            }
        }
        "mask-size" => {
            if let Some(s) = parse_background_size(value, ctx) {
                box_m.mask_size = s;
            }
        }
        "mask-position" => {
            if let Some(p) = parse_background_position(value, ctx) {
                box_m.mask_position = p;
            }
        }
        "mask" => {
            if let Some(parsed) = parse_mask_shorthand(value, ctx, current_color, source_base) {
                box_m.mask_layers = parsed.layers;
                box_m.mask_repeat = parsed.repeat;
                box_m.mask_size = parsed.size;
                box_m.mask_position = parsed.position;
            }
        }
        // ---- color / typography ----
        "color" => {
            if let Some(c) = parse_color_value(value, current_color) {
                inherited.color = c;
            }
        }
        "fill" | "stroke" => {
            let paint = if matches!(
                trim_ws(value),
                [Token::Ident(s)] if s.eq_ignore_ascii_case("none")
            ) {
                Some(None)
            } else {
                parse_color_value(value, current_color).map(Some)
            };
            if let Some(paint) = paint {
                if name == "fill" {
                    inherited.fill = paint;
                } else {
                    inherited.stroke = paint;
                }
            }
        }
        "font-family" => {
            if let Some(f) = parse_font_family(value) {
                inherited.font_family = f.into();
            }
        }
        "font-weight" => {
            let t = trim_ws(value);
            match t {
                [Token::Ident(s)] => match ascii_lower_cow(s).as_ref() {
                    "normal" => inherited.font_weight = 400,
                    "bold" => inherited.font_weight = 700,
                    "bolder" => {
                        let base = parent.map(|p| p.inherited.font_weight).unwrap_or(400);
                        inherited.font_weight = (base + 300).min(900);
                    }
                    "lighter" => {
                        let base = parent.map(|p| p.inherited.font_weight).unwrap_or(400);
                        inherited.font_weight = base.saturating_sub(300).max(100);
                    }
                    _ => {}
                },
                [Token::Number(n)] if *n >= 1.0 && *n <= 1000.0 => {
                    inherited.font_weight = n.round() as u16;
                }
                _ => {}
            }
        }
        "font-style" => {
            if let [Token::Ident(s)] = trim_ws(value) {
                match ascii_lower_cow(s).as_ref() {
                    "normal" => inherited.font_style = FontStyle::Normal,
                    "italic" => inherited.font_style = FontStyle::Italic,
                    "oblique" => inherited.font_style = FontStyle::Oblique,
                    _ => {}
                }
            }
        }
        "font-size" => {
            // Handled in pass 1.
        }
        "font" => apply_font_shorthand(value, inherited, parent, ctx),
        "line-height" => {
            if let Some(lh) = parse_line_height(value, inherited.font_size, ctx) {
                inherited.line_height = lh;
            }
        }
        "text-align" => {
            if let [Token::Ident(s)] = trim_ws(value) {
                inherited.text_align = match ascii_lower_cow(s).as_ref() {
                    "left" | "-webkit-left" | "-moz-left" => TextAlign::Left,
                    "right" | "-webkit-right" | "-moz-right" => TextAlign::Right,
                    "center" => TextAlign::Center,
                    "-webkit-center" | "-moz-center" => TextAlign::WebkitCenter,
                    "justify" => TextAlign::Justify,
                    "start" => TextAlign::Start,
                    "end" => TextAlign::End,
                    _ => return,
                };
            }
        }
        "text-indent" => {
            if let Some(v) = parse_length_value(value, ctx).filter(|v| v.is_definite()) {
                inherited.text_indent = v;
            }
        }
        "white-space" => {
            if let [Token::Ident(s)] = trim_ws(value) {
                inherited.white_space = match ascii_lower_cow(s).as_ref() {
                    "normal" => WhiteSpace::Normal,
                    "nowrap" => WhiteSpace::Nowrap,
                    "pre" => WhiteSpace::Pre,
                    "pre-wrap" => WhiteSpace::PreWrap,
                    "pre-line" => WhiteSpace::PreLine,
                    "break-spaces" => WhiteSpace::BreakSpaces,
                    _ => return,
                };
            }
        }
        "letter-spacing" => {
            if let [Token::Ident(s)] = trim_ws(value) {
                if s.eq_ignore_ascii_case("normal") {
                    inherited.letter_spacing = 0.0;
                }
            } else if let Some(px) = parse_px_len(value, ctx) {
                inherited.letter_spacing = px;
            }
        }
        "word-spacing" => {
            if let [Token::Ident(s)] = trim_ws(value) {
                if s.eq_ignore_ascii_case("normal") {
                    inherited.word_spacing = 0.0;
                }
            } else if let Some(px) = parse_px_len(value, ctx) {
                inherited.word_spacing = px;
            }
        }
        "text-decoration" => {
            let mut dec = TextDecoration::NONE;
            let mut recognized = false;
            for part in split_whitespace(value) {
                if let [Token::Ident(s)] = part {
                    match ascii_lower_cow(s).as_ref() {
                        "none" => {
                            dec = TextDecoration::NONE;
                            recognized = true;
                            break;
                        }
                        "underline" => {
                            dec.underline = true;
                            recognized = true;
                        }
                        "overline" => {
                            dec.overline = true;
                            recognized = true;
                        }
                        "line-through" => {
                            dec.line_through = true;
                            recognized = true;
                        }
                        _ => {}
                    }
                }
            }
            if recognized {
                inherited.text_decoration = dec;
            }
        }
        "text-transform" => {
            if let [Token::Ident(s)] = trim_ws(value) {
                match ascii_lower_cow(s).as_ref() {
                    "none" => inherited.text_transform = TextTransform::None,
                    "uppercase" => inherited.text_transform = TextTransform::Uppercase,
                    "lowercase" => inherited.text_transform = TextTransform::Lowercase,
                    "capitalize" => inherited.text_transform = TextTransform::Capitalize,
                    _ => {}
                }
            }
        }
        "visibility" => {
            if let [Token::Ident(s)] = trim_ws(value) {
                match ascii_lower_cow(s).as_ref() {
                    "visible" => inherited.visibility = Visibility::Visible,
                    "hidden" => inherited.visibility = Visibility::Hidden,
                    "collapse" => inherited.visibility = Visibility::Collapse,
                    _ => {}
                }
            }
        }
        "list-style-type" => {
            if let Some(v) = parse_list_style_type(value) {
                inherited.list_style_type = v;
            }
        }
        "list-style" => {
            for part in split_whitespace(value) {
                if let Some(v) = parse_list_style_type(part) {
                    inherited.list_style_type = v;
                    break;
                }
            }
        }
        "cursor" => {
            if let [Token::Ident(s)] = trim_ws(value)
                && let Some(cursor) = parse_cursor(ascii_lower_cow(s).as_ref())
            {
                inherited.cursor = cursor;
            }
        }
        // ---- misc box properties ----
        "vertical-align" => {
            let t = trim_ws(value);
            if let [Token::Ident(s)] = t {
                inherited_vertical(box_m, s);
            } else if let Some(px) = parse_px_len(t, ctx) {
                box_m.vertical_align = VerticalAlign::Length(px);
            }
        }
        "pointer-events" => {
            if let [Token::Ident(s)] = trim_ws(value) {
                match ascii_lower_cow(s).as_ref() {
                    "none" => inherited.pointer_events = PointerEvents::None,
                    "auto" => inherited.pointer_events = PointerEvents::Auto,
                    _ => {}
                }
            }
        }
        "content" => {
            if let Some(c) = parse_content(value) {
                box_m.content = c;
            }
        }
        "aspect-ratio" => {
            if let Some(ratio) = parse_aspect_ratio(value) {
                box_m.aspect_ratio = ratio;
            }
        }
        "border-collapse" => {
            if let [Token::Ident(s)] = trim_ws(value) {
                match ascii_lower_cow(s).as_ref() {
                    "collapse" => box_m.border_collapse = BorderCollapse::Collapse,
                    "separate" => box_m.border_collapse = BorderCollapse::Separate,
                    _ => {}
                }
            }
        }
        "border-spacing" => {
            let parts = split_whitespace(value);
            if parts.len() == 1 {
                if let Some(v) = parse_px_len(parts[0], ctx) {
                    box_m.border_spacing = (v.max(0.0), v.max(0.0));
                }
            } else if parts.len() == 2
                && let (Some(a), Some(b)) =
                    (parse_px_len(parts[0], ctx), parse_px_len(parts[1], ctx))
            {
                box_m.border_spacing = (a.max(0.0), b.max(0.0));
            }
        }
        "table-layout" => {
            if let [Token::Ident(s)] = trim_ws(value) {
                match ascii_lower_cow(s).as_ref() {
                    "fixed" => box_m.table_layout = TableLayout::Fixed,
                    "auto" => box_m.table_layout = TableLayout::Auto,
                    _ => {}
                }
            }
        }
        "transform" => {
            if let Some(transform) = parse_transform(value, ctx) {
                box_m.transform = transform;
            }
        }
        "transform-origin" => {
            if let Some(origin) = parse_transform_origin(value, ctx) {
                box_m.transform_origin = origin;
            }
        }
        "translate" => {
            let v = trim_ws(value);
            if matches!(v, [Token::Ident(s)] if s.eq_ignore_ascii_case("none")) {
                box_m.translate = None;
            } else if let Some((x, y)) = parse_individual_translate(v, ctx) {
                box_m.translate = Some((x, y));
            }
        }
        "rotate" => {
            let v = trim_ws(value);
            if matches!(v, [Token::Ident(s)] if s.eq_ignore_ascii_case("none")) {
                box_m.rotate = None;
            } else if let Some(angle) = parse_transform_angle(v) {
                box_m.rotate = Some(angle);
            }
        }
        "scale" => {
            let v = trim_ws(value);
            if matches!(v, [Token::Ident(s)] if s.eq_ignore_ascii_case("none")) {
                box_m.scale = None;
            } else if let Some((sx, sy)) = parse_individual_scale(v) {
                box_m.scale = Some((sx, sy));
            }
        }
        "container-type" => {
            if let [Token::Ident(s)] = trim_ws(value) {
                box_m.container_type = match ascii_lower_cow(s).as_ref() {
                    "normal" => ContainerType::Normal,
                    "inline-size" => ContainerType::InlineSize,
                    "size" => ContainerType::Size,
                    _ => return,
                };
            }
        }
        "container-name" => {
            let parts = split_whitespace(trim_ws(value));
            let mut names = Vec::new();
            let mut valid = !parts.is_empty();
            for part in parts {
                if let [Token::Ident(s)] = trim_ws(part) {
                    if s.eq_ignore_ascii_case("none") {
                        if names.is_empty() {
                            continue;
                        }
                        valid = false;
                        break;
                    }
                    names.push(s.clone());
                } else {
                    valid = false;
                    break;
                }
            }
            if valid {
                box_m.container_name = names;
            }
        }
        "container" => {
            if let Some((name, container_type)) = parse_container_shorthand(value) {
                box_m.container_name = name;
                box_m.container_type = container_type;
            }
        }
        "box-shadow" => {
            if let Some(shadows) = parse_box_shadow_layers(value, ctx, current_color) {
                box_m.box_shadows = shadows;
            }
        }
        "outline" => {
            if let Some((width, style, color)) = parse_outline_shorthand(value, ctx, current_color)
            {
                box_m.outline.width = width;
                box_m.outline.style = style;
                box_m.outline.color = color;
            }
        }
        "outline-width" => {
            if let Some(width) = parse_border_width(value, ctx) {
                box_m.outline.width = width;
            }
        }
        "outline-style" => {
            if let Some(style) = parse_outline_style(value) {
                box_m.outline.style = style;
            }
        }
        "outline-color" => {
            if let Some(color) = parse_color_value(value, current_color) {
                box_m.outline.color = color;
            }
        }
        "outline-offset" => {
            if let Some(offset) = parse_absolute_px(value, ctx) {
                box_m.outline.offset = offset;
            }
        }
        "object-fit" => {
            if let [Token::Ident(s)] = trim_ws(value) {
                box_m.object_fit = match ascii_lower_cow(s).as_ref() {
                    "fill" => ObjectFit::Fill,
                    "contain" => ObjectFit::Contain,
                    "cover" => ObjectFit::Cover,
                    "none" => ObjectFit::None,
                    "scale-down" => ObjectFit::ScaleDown,
                    _ => return,
                };
            }
        }
        "text-overflow" => {
            if let [Token::Ident(s)] = trim_ws(value) {
                box_m.text_overflow = match ascii_lower_cow(s).as_ref() {
                    "clip" => TextOverflow::Clip,
                    "ellipsis" => TextOverflow::Ellipsis,
                    _ => return,
                };
            }
        }
        // ---- flex ----
        "flex-flow" => {
            let mut direction = FlexDirection::Row;
            let mut wrap = FlexWrap::Nowrap;
            let parts = split_whitespace(value);
            if parts.is_empty() || parts.len() > 2 {
                return;
            }
            let mut saw_direction = false;
            let mut saw_wrap = false;
            for part in parts {
                let [Token::Ident(s)] = part else {
                    return;
                };
                match ascii_lower_cow(s).as_ref() {
                    "row" => {
                        if saw_direction {
                            return;
                        }
                        direction = FlexDirection::Row;
                        saw_direction = true;
                    }
                    "row-reverse" => {
                        if saw_direction {
                            return;
                        }
                        direction = FlexDirection::RowReverse;
                        saw_direction = true;
                    }
                    "column" => {
                        if saw_direction {
                            return;
                        }
                        direction = FlexDirection::Column;
                        saw_direction = true;
                    }
                    "column-reverse" => {
                        if saw_direction {
                            return;
                        }
                        direction = FlexDirection::ColumnReverse;
                        saw_direction = true;
                    }
                    "nowrap" => {
                        if saw_wrap {
                            return;
                        }
                        wrap = FlexWrap::Nowrap;
                        saw_wrap = true;
                    }
                    "wrap" => {
                        if saw_wrap {
                            return;
                        }
                        wrap = FlexWrap::Wrap;
                        saw_wrap = true;
                    }
                    "wrap-reverse" => {
                        if saw_wrap {
                            return;
                        }
                        wrap = FlexWrap::WrapReverse;
                        saw_wrap = true;
                    }
                    _ => return,
                }
            }
            flex.direction = direction;
            flex.wrap = wrap;
        }
        "flex-direction" => {
            if let [Token::Ident(s)] = trim_ws(value) {
                flex.direction = match ascii_lower_cow(s).as_ref() {
                    "row" => FlexDirection::Row,
                    "row-reverse" => FlexDirection::RowReverse,
                    "column" => FlexDirection::Column,
                    "column-reverse" => FlexDirection::ColumnReverse,
                    _ => return,
                };
            }
        }
        "flex-wrap" => {
            if let [Token::Ident(s)] = trim_ws(value) {
                flex.wrap = match ascii_lower_cow(s).as_ref() {
                    "nowrap" => FlexWrap::Nowrap,
                    "wrap" => FlexWrap::Wrap,
                    "wrap-reverse" => FlexWrap::WrapReverse,
                    _ => return,
                };
            }
        }
        "justify-content" => {
            if let [Token::Ident(s)] = trim_ws(value) {
                flex.justify_content = match ascii_lower_cow(s).as_ref() {
                    "flex-start" | "start" | "normal" => JustifyContent::FlexStart,
                    "flex-end" | "end" => JustifyContent::FlexEnd,
                    "center" => JustifyContent::Center,
                    "space-between" => JustifyContent::SpaceBetween,
                    "space-around" => JustifyContent::SpaceAround,
                    "space-evenly" => JustifyContent::SpaceEvenly,
                    "left" => JustifyContent::Left,
                    "right" => JustifyContent::Right,
                    _ => return,
                };
            }
        }
        "align-items" => {
            if let [Token::Ident(s)] = trim_ws(value) {
                flex.align_items = match ascii_lower_cow(s).as_ref() {
                    "stretch" | "normal" => AlignItems::Stretch,
                    "flex-start" => AlignItems::FlexStart,
                    "flex-end" => AlignItems::FlexEnd,
                    "center" => AlignItems::Center,
                    "baseline" => AlignItems::Baseline,
                    "start" => AlignItems::Start,
                    "end" => AlignItems::End,
                    "self-start" => AlignItems::SelfStart,
                    "self-end" => AlignItems::SelfEnd,
                    _ => return,
                };
            }
        }
        "align-self" => {
            if let [Token::Ident(s)] = trim_ws(value) {
                flex.align_self = match ascii_lower_cow(s).as_ref() {
                    "auto" => AlignSelf::Auto,
                    "stretch" => AlignSelf::Stretch,
                    "flex-start" => AlignSelf::FlexStart,
                    "flex-end" => AlignSelf::FlexEnd,
                    "center" => AlignSelf::Center,
                    "baseline" => AlignSelf::Baseline,
                    "start" => AlignSelf::Start,
                    "end" => AlignSelf::End,
                    _ => return,
                };
            }
        }
        "align-content" => {
            if let [Token::Ident(s)] = trim_ws(value) {
                flex.align_content = match ascii_lower_cow(s).as_ref() {
                    "stretch" | "normal" => AlignContent::Stretch,
                    "flex-start" | "start" => AlignContent::FlexStart,
                    "flex-end" | "end" => AlignContent::FlexEnd,
                    "center" => AlignContent::Center,
                    "space-between" => AlignContent::SpaceBetween,
                    "space-around" => AlignContent::SpaceAround,
                    "space-evenly" => AlignContent::SpaceEvenly,
                    _ => return,
                };
            }
        }
        "flex-grow" => {
            if let Some(n) = parse_single_number(value) {
                flex.grow = n.max(0.0);
            }
        }
        "flex-shrink" => {
            if let Some(n) = parse_single_number(value) {
                flex.shrink = n.max(0.0);
            }
        }
        "flex-basis" => {
            if let Some(v) = parse_len_sizing(value, ctx) {
                flex.basis = v;
            } else if let [Token::Ident(s)] = trim_ws(value)
                && s.eq_ignore_ascii_case("content")
            {
                flex.basis = LengthValue::Auto;
            }
        }
        "flex" => apply_flex_shorthand(value, flex, ctx),
        "order" => {
            if let Some(n) = parse_single_int(value) {
                flex.order = n;
            }
        }
        "gap" => {
            let parts = split_whitespace(value);
            if parts.len() == 1 {
                if let Some(v) = parse_len_sizing(parts[0], ctx).filter(|v| v.is_definite()) {
                    flex.row_gap = v.clone();
                    flex.column_gap = v;
                }
            } else if parts.len() == 2
                && let (Some(r), Some(c)) = (
                    parse_len_sizing(parts[0], ctx).filter(|v| v.is_definite()),
                    parse_len_sizing(parts[1], ctx).filter(|v| v.is_definite()),
                )
            {
                flex.row_gap = r;
                flex.column_gap = c;
            }
        }
        "row-gap" => {
            if let Some(v) = parse_len_sizing(value, ctx).filter(|v| v.is_definite()) {
                flex.row_gap = v;
            }
        }
        "column-gap" => {
            if let Some(v) = parse_len_sizing(value, ctx).filter(|v| v.is_definite()) {
                flex.column_gap = v;
            }
        }
        // ---- grid ----
        "grid-template" => {
            if let Some(template) = parse_grid_template_shorthand(value, ctx) {
                grid.template_rows = template.rows;
                grid.template_columns = template.columns;
                grid.template_areas = template.areas;
            }
        }
        "grid-template-columns" => {
            if let Some(tracks) = parse_grid_tracks(value, ctx) {
                grid.template_columns = tracks;
            }
        }
        "grid-template-rows" => {
            if let Some(tracks) = parse_grid_tracks(value, ctx) {
                grid.template_rows = tracks;
            }
        }
        "grid-template-areas" => {
            if let Some(areas) = parse_grid_template_areas(value) {
                grid.template_areas = areas;
            }
        }
        "grid-area" => {
            let t = trim_ws(value);
            if t.is_empty() {
                return;
            }
            let parts = split_on_slash(t);
            if parts.len() > 4 {
                return;
            }
            if parts.len() == 1 {
                let part = trim_ws(parts[0]);
                if let [Token::Ident(s)] = part {
                    if s.eq_ignore_ascii_case("auto") {
                        grid.area = None;
                        grid.row_start = Some(GridLine::Auto);
                        grid.column_start = Some(GridLine::Auto);
                        grid.row_end = Some(GridLine::Auto);
                        grid.column_end = Some(GridLine::Auto);
                    } else if s.eq_ignore_ascii_case("span") {
                        // Invalid `span` without a count: ignore declaration.
                    } else if let Some(line) = parse_grid_line(part) {
                        // A bare identifier names a grid area; numeric/span
                        // values are line placements.
                        if matches!(line, GridLine::Line(_) | GridLine::Span(_)) {
                            grid.area = None;
                            grid.row_start = Some(line);
                            grid.column_start = Some(GridLine::Auto);
                            grid.row_end = Some(GridLine::Auto);
                            grid.column_end = Some(GridLine::Auto);
                        } else {
                            grid.area = Some(s.clone());
                            grid.row_start = None;
                            grid.column_start = None;
                            grid.row_end = None;
                            grid.column_end = None;
                        }
                    } else {
                        grid.area = Some(s.clone());
                        grid.row_start = None;
                        grid.column_start = None;
                        grid.row_end = None;
                        grid.column_end = None;
                    }
                } else if let Some(line) = parse_grid_line(part) {
                    grid.area = None;
                    grid.row_start = Some(line);
                    grid.column_start = Some(GridLine::Auto);
                    grid.row_end = Some(GridLine::Auto);
                    grid.column_end = Some(GridLine::Auto);
                }
            } else {
                let mut parsed: [GridLine; 4] = [GridLine::Auto; 4];
                for (idx, part) in parts.iter().enumerate() {
                    match parse_grid_line(part) {
                        Some(line) => parsed[idx] = line,
                        None => return,
                    }
                }
                grid.area = None;
                grid.row_start = Some(parsed[0]);
                grid.column_start = Some(parsed[1]);
                grid.row_end = Some(parsed[2]);
                grid.column_end = Some(parsed[3]);
            }
        }
        "grid-column-start" => {
            if let Some(l) = parse_grid_line(value) {
                grid.column_start = Some(l);
            }
        }
        "grid-column-end" => {
            if let Some(l) = parse_grid_line(value) {
                grid.column_end = Some(l);
            }
        }
        "grid-row-start" => {
            if let Some(l) = parse_grid_line(value) {
                grid.row_start = Some(l);
            }
        }
        "grid-row-end" => {
            if let Some(l) = parse_grid_line(value) {
                grid.row_end = Some(l);
            }
        }
        "grid-column" | "grid-row" => {
            let parts = split_on_slash(value);
            if parts.is_empty() || parts.len() > 2 {
                return;
            }
            let Some(start) = parts.first().and_then(|p| parse_grid_line(p)) else {
                return;
            };
            let end = match parts.get(1) {
                Some(part) => match parse_grid_line(part) {
                    Some(line) => line,
                    None => return,
                },
                None => GridLine::Auto,
            };
            if name == "grid-column" {
                grid.column_start = Some(start);
                grid.column_end = Some(end);
            } else {
                grid.row_start = Some(start);
                grid.row_end = Some(end);
            }
        }
        "grid-auto-flow" => {
            let mut column = false;
            let mut dense = false;
            let mut valid = true;
            let mut any = false;
            for part in split_whitespace(value) {
                if let [Token::Ident(s)] = part {
                    match ascii_lower_cow(s).as_ref() {
                        "row" => {
                            column = false;
                            any = true;
                        }
                        "column" => {
                            column = true;
                            any = true;
                        }
                        "dense" => {
                            dense = true;
                            any = true;
                        }
                        _ => valid = false,
                    }
                } else {
                    valid = false;
                }
            }
            if valid && any {
                grid.auto_flow = match (column, dense) {
                    (false, false) => GridAutoFlow::Row,
                    (true, false) => GridAutoFlow::Column,
                    (false, true) => GridAutoFlow::RowDense,
                    (true, true) => GridAutoFlow::ColumnDense,
                };
            }
        }
        // Known but unimplemented properties are ignored.
        _ => {}
    }
}

fn inherited_vertical(box_m: &mut BoxModelStyle, s: &str) {
    box_m.vertical_align = match ascii_lower_cow(s).as_ref() {
        "baseline" => VerticalAlign::Baseline,
        "top" => VerticalAlign::Top,
        "middle" => VerticalAlign::Middle,
        "bottom" => VerticalAlign::Bottom,
        "text-top" => VerticalAlign::TextTop,
        "text-bottom" => VerticalAlign::TextBottom,
        "sub" => VerticalAlign::Sub,
        "super" => VerticalAlign::Super,
        _ => return,
    };
}

fn apply_border_side(box_m: &mut BoxModelStyle, name: &str, w: f32, s: BorderStyle, c: Color) {
    let side = match name {
        "border-top" => 0,
        "border-right" => 1,
        "border-bottom" => 2,
        _ => 3,
    };
    match side {
        0 => {
            box_m.border_width.top = w;
            box_m.border_style.top = s;
            box_m.border_color.top = c;
        }
        1 => {
            box_m.border_width.right = w;
            box_m.border_style.right = s;
            box_m.border_color.right = c;
        }
        2 => {
            box_m.border_width.bottom = w;
            box_m.border_style.bottom = s;
            box_m.border_color.bottom = c;
        }
        _ => {
            box_m.border_width.left = w;
            box_m.border_style.left = s;
            box_m.border_color.left = c;
        }
    }
}

struct ParsedBackgroundShorthand {
    color: Color,
    legacy_image: Option<String>,
    layers: Vec<BackgroundImage>,
    repeat: BackgroundRepeat,
    size: BackgroundSize,
    position: BackgroundPosition,
}

fn parse_background_image_list(
    toks: &[Token],
    ctx: &ResolveContext,
    current_color: Color,
    base: Option<&str>,
) -> Option<Vec<BackgroundImage>> {
    let t = trim_ws(toks);
    if t.is_empty() {
        return None;
    }
    if let [Token::Ident(s)] = t
        && s.eq_ignore_ascii_case("none")
    {
        return Some(Vec::new());
    }
    let parts = split_commas(t);
    let mut out = Vec::new();
    let mut saw_none = false;
    for part in parts {
        let part = trim_ws(part);
        if part.is_empty() {
            return None;
        }
        if let [Token::Ident(s)] = part
            && s.eq_ignore_ascii_case("none")
        {
            saw_none = true;
            continue;
        }
        out.push(parse_background_image(part, ctx, current_color, base)?);
    }
    if out.is_empty() && !saw_none {
        None
    } else {
        Some(out)
    }
}

fn parse_background_image(
    toks: &[Token],
    ctx: &ResolveContext,
    current_color: Color,
    base: Option<&str>,
) -> Option<BackgroundImage> {
    let t = trim_ws(toks);
    match t.first()? {
        Token::Url(u) => {
            let url = u.trim();
            if url.is_empty() {
                None
            } else {
                Some(BackgroundImage::Url {
                    url: url.to_string(),
                    base: base.map(str::to_string),
                })
            }
        }
        Token::Function(name) => {
            if !matches!(t.last(), Some(Token::RParen)) {
                return None;
            }
            let end = find_rparen(t, 1)?;
            if end != t.len() - 1 {
                return None;
            }
            let inner = &t[1..end];
            let lname = ascii_lower_cow(name);
            if lname == "url" {
                let arg = trim_ws(inner);
                let url = match arg {
                    [Token::String(s)] => s.trim().to_string(),
                    [Token::Url(u)] => u.trim().to_string(),
                    _ => tokens_to_string(arg)
                        .trim()
                        .trim_matches(['"', '\''])
                        .to_string(),
                };
                if url.is_empty() {
                    return None;
                }
                return Some(BackgroundImage::Url {
                    url,
                    base: base.map(str::to_string),
                });
            }
            parse_gradient(&lname, inner, ctx, current_color).map(BackgroundImage::Gradient)
        }
        _ => None,
    }
}

fn parse_gradient(
    name: &str,
    inner: &[Token],
    ctx: &ResolveContext,
    current_color: Color,
) -> Option<GradientSpec> {
    let repeating = name.starts_with("repeating-");
    let args = split_commas(inner);
    if args.is_empty() || args.iter().any(|a| trim_ws(a).is_empty()) {
        return None;
    }
    if name.contains("linear") {
        let mut angle = 180.0f32;
        let mut start = 0usize;
        if let Some(a) = parse_linear_direction(args[0]) {
            angle = a;
            start = 1;
        }
        let mut stops = Vec::new();
        for arg in &args[start..] {
            if let Some(stop) = parse_gradient_stop(arg, ctx, current_color) {
                stops.push(stop);
            }
        }
        if stops.len() < 2 {
            return None;
        }
        Some(GradientSpec {
            kind: GradientKind::Linear { angle_deg: angle },
            repeating,
            stops,
        })
    } else {
        let mut shape = RadialShape::Ellipse;
        let mut size = RadialSize::FarthestCorner;
        let mut center_x = LengthValue::Percent(50.0);
        let mut center_y = LengthValue::Percent(50.0);
        let mut stops = Vec::new();
        let mut idx = 0usize;
        while idx < args.len() {
            let arg = trim_ws(args[idx]);
            if arg.is_empty() {
                return None;
            }
            if let Some(stop) = parse_gradient_stop(arg, ctx, current_color) {
                stops.push(stop);
                idx += 1;
                while idx < args.len() {
                    let s = trim_ws(args[idx]);
                    if s.is_empty() {
                        return None;
                    }
                    stops.push(parse_gradient_stop(s, ctx, current_color)?);
                    idx += 1;
                }
                break;
            }
            parse_radial_preamble(
                arg,
                ctx,
                &mut shape,
                &mut size,
                &mut center_x,
                &mut center_y,
            )?;
            idx += 1;
        }
        if stops.len() < 2 {
            return None;
        }
        Some(GradientSpec {
            kind: GradientKind::Radial {
                shape,
                size,
                center_x,
                center_y,
            },
            repeating,
            stops,
        })
    }
}

fn parse_linear_direction(toks: &[Token]) -> Option<f32> {
    let t = trim_ws(toks);
    if let [Token::Dimension(n, unit)] = t {
        return match ascii_lower_cow(unit).as_ref() {
            "deg" => Some(*n),
            "rad" => Some(n.to_degrees()),
            "grad" => Some(*n * 0.9),
            "turn" => Some(*n * 360.0),
            _ => None,
        };
    }
    if let [Token::Number(n)] = t {
        return if *n == 0.0 { Some(0.0) } else { None };
    }
    let [Token::Ident(first), rest @ ..] = t else {
        return None;
    };
    if !first.eq_ignore_ascii_case("to") || rest.is_empty() {
        return None;
    }
    let mut dirs = Vec::new();
    for tok in rest {
        match tok {
            Token::Whitespace => {}
            Token::Ident(s) => dirs.push(s.to_ascii_lowercase()),
            _ => return None,
        }
    }
    match dirs
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["top"] => Some(0.0),
        ["right"] => Some(90.0),
        ["bottom"] => Some(180.0),
        ["left"] => Some(270.0),
        ["top", "right"] | ["right", "top"] => Some(45.0),
        ["bottom", "right"] | ["right", "bottom"] => Some(135.0),
        ["bottom", "left"] | ["left", "bottom"] => Some(225.0),
        ["top", "left"] | ["left", "top"] => Some(315.0),
        _ => None,
    }
}

fn parse_gradient_stop(
    toks: &[Token],
    ctx: &ResolveContext,
    current_color: Color,
) -> Option<GradientStop> {
    let parts = split_whitespace(trim_ws(toks));
    if parts.is_empty() {
        return None;
    }
    let mut color = None;
    let mut position = None;
    for part in parts {
        let part = trim_ws(part);
        if part.is_empty() {
            continue;
        }
        if color.is_none()
            && let Some(c) = parse_color_value(part, current_color)
        {
            color = Some(c);
            continue;
        }
        if position.is_none()
            && let Some(lv) = parse_length_value(part, ctx).filter(|v| v.is_definite())
        {
            position = Some(lv);
            continue;
        }
        if color.is_none()
            && let Some(c) = parse_color_value(part, current_color)
        {
            color = Some(c);
            continue;
        }
        if parse_length_value(part, ctx).is_some() {
            continue;
        }
        return None;
    }
    Some(GradientStop {
        color: color?,
        position,
    })
}

fn parse_radial_preamble(
    toks: &[Token],
    ctx: &ResolveContext,
    shape: &mut RadialShape,
    size: &mut RadialSize,
    center_x: &mut LengthValue,
    center_y: &mut LengthValue,
) -> Option<()> {
    let parts = split_whitespace(trim_ws(toks));
    if parts.is_empty() {
        return None;
    }
    let mut explicit: Vec<LengthValue> = Vec::new();
    let mut idx = 0usize;
    while idx < parts.len() {
        let part = trim_ws(parts[idx]);
        if let [Token::Ident(s)] = part {
            match ascii_lower_cow(s).as_ref() {
                "circle" => {
                    *shape = RadialShape::Circle;
                    idx += 1;
                    continue;
                }
                "ellipse" => {
                    *shape = RadialShape::Ellipse;
                    idx += 1;
                    continue;
                }
                "closest-side" => {
                    *size = RadialSize::ClosestSide;
                    idx += 1;
                    continue;
                }
                "farthest-side" => {
                    *size = RadialSize::FarthestSide;
                    idx += 1;
                    continue;
                }
                "closest-corner" => {
                    *size = RadialSize::ClosestCorner;
                    idx += 1;
                    continue;
                }
                "farthest-corner" => {
                    *size = RadialSize::FarthestCorner;
                    idx += 1;
                    continue;
                }
                "at" => {
                    let (x, y) = parse_bg_position_parts(&parts[idx + 1..], ctx)?;
                    *center_x = x;
                    *center_y = y;
                    break;
                }
                _ => {}
            }
        }
        if let Some(lv) = parse_length_value(part, ctx).filter(|v| v.is_definite()) {
            explicit.push(lv);
            idx += 1;
            continue;
        }
        return None;
    }
    if !explicit.is_empty() {
        *size = RadialSize::Explicit(explicit[0].clone(), explicit.get(1).cloned());
    }
    Some(())
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum PosAxis {
    X,
    Y,
    Any,
}

fn parse_pos_term(toks: &[Token], ctx: &ResolveContext) -> Option<(LengthValue, PosAxis)> {
    let t = trim_ws(toks);
    if let [Token::Ident(s)] = t {
        match ascii_lower_cow(s).as_ref() {
            "left" => return Some((LengthValue::Percent(0.0), PosAxis::X)),
            "right" => return Some((LengthValue::Percent(100.0), PosAxis::X)),
            "top" => return Some((LengthValue::Percent(0.0), PosAxis::Y)),
            "bottom" => return Some((LengthValue::Percent(100.0), PosAxis::Y)),
            "center" => return Some((LengthValue::Percent(50.0), PosAxis::Any)),
            _ => return None,
        }
    }
    let lv = parse_length_value(t, ctx).filter(|v| v.is_definite())?;
    Some((lv, PosAxis::Any))
}

fn parse_bg_position_parts(
    parts: &[&[Token]],
    ctx: &ResolveContext,
) -> Option<(LengthValue, LengthValue)> {
    let mut terms = Vec::new();
    for part in parts {
        terms.push(parse_pos_term(part, ctx)?);
    }
    match terms.as_slice() {
        [one] => {
            let (v, axis) = one;
            if *axis == PosAxis::Y {
                Some((LengthValue::Percent(50.0), v.clone()))
            } else {
                Some((v.clone(), LengthValue::Percent(50.0)))
            }
        }
        [a, b] => {
            let (v1, a1) = a;
            let (v2, _a2) = b;
            if *a1 == PosAxis::Y {
                Some((v2.clone(), v1.clone()))
            } else {
                Some((v1.clone(), v2.clone()))
            }
        }
        _ => None,
    }
}

fn parse_background_position(toks: &[Token], ctx: &ResolveContext) -> Option<BackgroundPosition> {
    let parts = split_whitespace(trim_ws(toks));
    if parts.is_empty() {
        return None;
    }
    let (x, y) = parse_bg_position_parts(&parts, ctx)?;
    Some(BackgroundPosition { x, y })
}

fn parse_bg_size_value(toks: &[Token], ctx: &ResolveContext) -> Option<LengthValue> {
    let t = trim_ws(toks);
    if let [Token::Ident(s)] = t {
        if s.eq_ignore_ascii_case("auto") {
            return Some(LengthValue::Auto);
        }
        return None;
    }
    parse_length_value(t, ctx).filter(|v| v.is_definite())
}

fn parse_background_size(toks: &[Token], ctx: &ResolveContext) -> Option<BackgroundSize> {
    let t = trim_ws(toks);
    if let [Token::Ident(s)] = t {
        match ascii_lower_cow(s).as_ref() {
            "auto" => return Some(BackgroundSize::Auto),
            "cover" => return Some(BackgroundSize::Cover),
            "contain" => return Some(BackgroundSize::Contain),
            _ => {}
        }
    }
    let parts = split_whitespace(t);
    match parts.as_slice() {
        [one] => {
            let w = parse_bg_size_value(one, ctx)?;
            if matches!(w, LengthValue::Auto) {
                Some(BackgroundSize::Auto)
            } else {
                Some(BackgroundSize::Explicit(w, LengthValue::Auto))
            }
        }
        [w, h] => {
            let w = parse_bg_size_value(w, ctx)?;
            let h = parse_bg_size_value(h, ctx)?;
            if matches!(w, LengthValue::Auto) && matches!(h, LengthValue::Auto) {
                Some(BackgroundSize::Auto)
            } else {
                Some(BackgroundSize::Explicit(w, h))
            }
        }
        _ => None,
    }
}

fn parse_repeat_token(toks: &[Token]) -> Option<BackgroundRepeat> {
    let [Token::Ident(s)] = trim_ws(toks) else {
        return None;
    };
    Some(match ascii_lower_cow(s).as_ref() {
        "repeat" => BackgroundRepeat::Repeat,
        "repeat-x" => BackgroundRepeat::RepeatX,
        "repeat-y" => BackgroundRepeat::RepeatY,
        "no-repeat" => BackgroundRepeat::NoRepeat,
        _ => return None,
    })
}

fn parse_background_repeat(toks: &[Token]) -> Option<BackgroundRepeat> {
    let parts = split_commas(toks);
    let first = parts.first()?;
    parse_repeat_token(first)
}

fn split_background_components(toks: &[Token]) -> (Vec<Vec<Token>>, Option<usize>) {
    let mut comps: Vec<Vec<Token>> = Vec::new();
    let mut cur: Vec<Token> = Vec::new();
    let mut depth = 0i32;
    let mut slash_idx = None;
    let mut prev: Option<&Token> = None;
    for t in toks {
        if depth <= 0
            && !cur.is_empty()
            && let Some(p) = prev
            && component_boundary(p, t)
        {
            comps.push(std::mem::take(&mut cur));
            prev = None;
        }
        match t {
            Token::Function(_) | Token::LParen | Token::LBracket => {
                depth += 1;
                cur.push(t.clone());
                prev = Some(t);
            }
            Token::RParen | Token::RBracket => {
                depth = (depth - 1).max(0);
                cur.push(t.clone());
                prev = Some(t);
            }
            Token::Whitespace if depth <= 0 => {
                if !cur.is_empty() {
                    comps.push(std::mem::take(&mut cur));
                }
                prev = None;
            }
            Token::Delim('/') if depth <= 0 => {
                if !cur.is_empty() {
                    comps.push(std::mem::take(&mut cur));
                }
                slash_idx = Some(comps.len());
                prev = None;
            }
            _ => {
                cur.push(t.clone());
                if !matches!(t, Token::Whitespace) {
                    prev = Some(t);
                }
            }
        }
    }
    if !cur.is_empty() {
        comps.push(cur);
    }
    (comps, slash_idx)
}

fn parse_background_shorthand(
    toks: &[Token],
    ctx: &ResolveContext,
    current_color: Color,
    base: Option<&str>,
) -> Option<ParsedBackgroundShorthand> {
    let mut parsed = ParsedBackgroundShorthand {
        color: Color::TRANSPARENT,
        legacy_image: None,
        layers: Vec::new(),
        repeat: BackgroundRepeat::Repeat,
        size: BackgroundSize::Auto,
        position: BackgroundPosition::default(),
    };
    let layers = split_commas(toks);
    if layers.is_empty() || layers.iter().any(|l| trim_ws(l).is_empty()) {
        return None;
    }
    for layer in layers {
        let (comps, slash) = split_background_components(trim_ws(layer));
        if comps.is_empty() {
            return None;
        }
        let before_end = slash.unwrap_or(comps.len());
        let mut mut_pos: Vec<&[Token]> = Vec::new();
        let mut layer_image = None;
        let mut recognized = false;
        for comp in &comps[..before_end] {
            let part = &comp[..];
            if let Some(r) = parse_repeat_token(part) {
                parsed.repeat = r;
                recognized = true;
                continue;
            }
            if let Some(c) = parse_color_value(part, current_color) {
                parsed.color = c;
                recognized = true;
                continue;
            }
            if let Some(img) = parse_background_image(part, ctx, current_color, base) {
                parsed.legacy_image = Some(legacy_image_string(part, &img));
                layer_image = Some(img);
                recognized = true;
                continue;
            }
            if let [Token::Ident(s)] = trim_ws(part)
                && s.eq_ignore_ascii_case("none")
            {
                recognized = true;
                continue;
            }
            if parse_pos_term(part, ctx).is_some() {
                mut_pos.push(part);
                recognized = true;
                continue;
            }
            return None;
        }
        if !recognized {
            return None;
        }
        if !mut_pos.is_empty() {
            let (x, y) = parse_bg_position_parts(&mut_pos, ctx)?;
            parsed.position = BackgroundPosition { x, y };
        }
        if let Some(slash_idx) = slash {
            let after = &comps[slash_idx..];
            if after.is_empty() {
                return None;
            }
            let first = &after[0][..];
            if parse_bg_size_value(first, ctx).is_some() {
                let is_keyword = matches!(
                    trim_ws(first),
                    [Token::Ident(s)]
                        if s.eq_ignore_ascii_case("cover") || s.eq_ignore_ascii_case("contain")
                );
                if is_keyword {
                    parsed.size = parse_background_size(first, ctx)?;
                } else if after.len() >= 2 && parse_bg_size_value(&after[1][..], ctx).is_some() {
                    let w = parse_bg_size_value(first, ctx)?;
                    let h = parse_bg_size_value(&after[1][..], ctx)?;
                    parsed.size = BackgroundSize::Explicit(w, h);
                    for comp in &after[2..] {
                        if !parse_bg_shorthand_component(
                            &comp[..],
                            ctx,
                            current_color,
                            base,
                            &mut parsed,
                            &mut layer_image,
                        ) {
                            return None;
                        }
                    }
                    if let Some(img) = layer_image.take() {
                        parsed.layers.push(img);
                    }
                    continue;
                } else {
                    let w = parse_bg_size_value(first, ctx)?;
                    parsed.size = if matches!(w, LengthValue::Auto) {
                        BackgroundSize::Auto
                    } else {
                        BackgroundSize::Explicit(w, LengthValue::Auto)
                    };
                }
                for comp in &after[1..] {
                    if !parse_bg_shorthand_component(
                        &comp[..],
                        ctx,
                        current_color,
                        base,
                        &mut parsed,
                        &mut layer_image,
                    ) {
                        return None;
                    }
                }
            } else {
                parsed.size = parse_background_size(first, ctx)?;
                for comp in &after[1..] {
                    if !parse_bg_shorthand_component(
                        &comp[..],
                        ctx,
                        current_color,
                        base,
                        &mut parsed,
                        &mut layer_image,
                    ) {
                        return None;
                    }
                }
            }
        }
        if let Some(img) = layer_image {
            parsed.layers.push(img);
        }
    }
    Some(parsed)
}

fn parse_bg_shorthand_component(
    part: &[Token],
    ctx: &ResolveContext,
    current_color: Color,
    base: Option<&str>,
    parsed: &mut ParsedBackgroundShorthand,
    layer_image: &mut Option<BackgroundImage>,
) -> bool {
    if let Some(r) = parse_repeat_token(part) {
        parsed.repeat = r;
        return true;
    }
    if let Some(c) = parse_color_value(part, current_color) {
        parsed.color = c;
        return true;
    }
    if let Some(img) = parse_background_image(part, ctx, current_color, base) {
        parsed.legacy_image = Some(legacy_image_string(part, &img));
        *layer_image = Some(img);
        return true;
    }
    if let [Token::Ident(s)] = trim_ws(part)
        && s.eq_ignore_ascii_case("none")
    {
        return true;
    }
    if let Some((v, _)) = parse_pos_term(part, ctx) {
        let _ = v;
        return true;
    }
    false
}

fn legacy_image_string(toks: &[Token], image: &BackgroundImage) -> String {
    match image {
        BackgroundImage::Url { url, .. } => format!("url({url})"),
        BackgroundImage::Gradient(_) => tokens_to_string(trim_ws(toks)).trim().to_string(),
    }
}

struct ParsedMaskShorthand {
    layers: Vec<BackgroundImage>,
    repeat: BackgroundRepeat,
    size: BackgroundSize,
    position: BackgroundPosition,
}

fn is_mask_keyword(part: &[Token]) -> bool {
    let [Token::Ident(s)] = trim_ws(part) else {
        return false;
    };
    matches!(
        ascii_lower_cow(s).as_ref(),
        "none"
            | "match-source"
            | "alpha"
            | "luminance"
            | "add"
            | "subtract"
            | "intersect"
            | "exclude"
            | "border-box"
            | "padding-box"
            | "content-box"
            | "no-clip"
            | "fill-box"
            | "stroke-box"
            | "view-box"
    )
}

fn parse_mask_shorthand(
    toks: &[Token],
    ctx: &ResolveContext,
    current_color: Color,
    base: Option<&str>,
) -> Option<ParsedMaskShorthand> {
    let mut parsed = ParsedMaskShorthand {
        layers: Vec::new(),
        repeat: BackgroundRepeat::Repeat,
        size: BackgroundSize::Auto,
        position: BackgroundPosition::default(),
    };
    let layers = split_commas(toks);
    if layers.is_empty() || layers.iter().any(|layer| trim_ws(layer).is_empty()) {
        return None;
    }
    for layer in layers {
        let (comps, slash) = split_background_components(trim_ws(layer));
        if comps.is_empty() {
            return None;
        }
        let before_end = slash.unwrap_or(comps.len());
        let mut mut_pos: Vec<&[Token]> = Vec::new();
        let mut layer_image = None;
        let mut recognized = false;
        for comp in &comps[..before_end] {
            let part = &comp[..];
            if let Some(r) = parse_repeat_token(part) {
                parsed.repeat = r;
                recognized = true;
                continue;
            }
            if is_mask_keyword(part) {
                recognized = true;
                continue;
            }
            if let Some(img) = parse_background_image(part, ctx, current_color, base) {
                layer_image = Some(img);
                recognized = true;
                continue;
            }
            if parse_pos_term(part, ctx).is_some() {
                mut_pos.push(part);
                recognized = true;
                continue;
            }
            return None;
        }
        if !recognized {
            return None;
        }
        if !mut_pos.is_empty() {
            let (x, y) = parse_bg_position_parts(&mut_pos, ctx)?;
            parsed.position = BackgroundPosition { x, y };
        }
        if let Some(slash_idx) = slash {
            let after = &comps[slash_idx..];
            if after.is_empty() {
                return None;
            }
            let first = &after[0][..];
            if parse_bg_size_value(first, ctx).is_some() {
                let is_keyword = matches!(
                    trim_ws(first),
                    [Token::Ident(s)]
                        if s.eq_ignore_ascii_case("cover") || s.eq_ignore_ascii_case("contain")
                );
                if is_keyword {
                    parsed.size = parse_background_size(first, ctx)?;
                } else if after.len() >= 2 && parse_bg_size_value(&after[1][..], ctx).is_some() {
                    let w = parse_bg_size_value(first, ctx)?;
                    let h = parse_bg_size_value(&after[1][..], ctx)?;
                    parsed.size = BackgroundSize::Explicit(w, h);
                    for comp in &after[2..] {
                        if !parse_mask_shorthand_component(
                            &comp[..],
                            ctx,
                            current_color,
                            base,
                            &mut parsed,
                            &mut layer_image,
                        ) {
                            return None;
                        }
                    }
                    if let Some(img) = layer_image.take() {
                        parsed.layers.push(img);
                    }
                    continue;
                } else {
                    let w = parse_bg_size_value(first, ctx)?;
                    parsed.size = if matches!(w, LengthValue::Auto) {
                        BackgroundSize::Auto
                    } else {
                        BackgroundSize::Explicit(w, LengthValue::Auto)
                    };
                }
                for comp in &after[1..] {
                    if !parse_mask_shorthand_component(
                        &comp[..],
                        ctx,
                        current_color,
                        base,
                        &mut parsed,
                        &mut layer_image,
                    ) {
                        return None;
                    }
                }
            } else {
                parsed.size = parse_background_size(first, ctx)?;
                for comp in &after[1..] {
                    if !parse_mask_shorthand_component(
                        &comp[..],
                        ctx,
                        current_color,
                        base,
                        &mut parsed,
                        &mut layer_image,
                    ) {
                        return None;
                    }
                }
            }
        }
        if let Some(img) = layer_image {
            parsed.layers.push(img);
        }
    }
    Some(parsed)
}

fn parse_mask_shorthand_component(
    part: &[Token],
    ctx: &ResolveContext,
    current_color: Color,
    base: Option<&str>,
    parsed: &mut ParsedMaskShorthand,
    layer_image: &mut Option<BackgroundImage>,
) -> bool {
    if let Some(r) = parse_repeat_token(part) {
        parsed.repeat = r;
        return true;
    }
    if is_mask_keyword(part) {
        return true;
    }
    if let Some(img) = parse_background_image(part, ctx, current_color, base) {
        *layer_image = Some(img);
        return true;
    }
    parse_pos_term(part, ctx).is_some()
}

fn split_transform_args(toks: &[Token]) -> Vec<Vec<Token>> {
    let mut out = Vec::new();
    let mut cur: Vec<Token> = Vec::new();
    let mut depth = 0i32;
    for t in toks {
        match t {
            Token::Function(_) | Token::LParen | Token::LBracket => {
                depth += 1;
                cur.push(t.clone());
            }
            Token::RParen | Token::RBracket => {
                depth = depth.saturating_sub(1);
                cur.push(t.clone());
            }
            Token::Whitespace | Token::Comma if depth == 0 => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(t.clone()),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn parse_absolute_px(toks: &[Token], ctx: &ResolveContext) -> Option<f32> {
    match parse_length_value(toks, ctx)? {
        LengthValue::Px(px) if px.is_finite() => Some(px),
        LengthValue::Calc(c) if c.percent == 0.0 && c.px.is_finite() => Some(c.px),
        LengthValue::Math(e) => {
            let a = e.resolve(0.0);
            let b = e.resolve(100.0);
            (a.is_finite() && b.is_finite() && (a - b).abs() < 0.001).then_some(a)
        }
        _ => None,
    }
}

fn parse_outline_style(toks: &[Token]) -> Option<BorderStyle> {
    if let [Token::Ident(s)] = trim_ws(toks)
        && s.eq_ignore_ascii_case("auto")
    {
        return Some(BorderStyle::Solid);
    }
    parse_border_style(toks)
}

fn parse_outline_shorthand(
    toks: &[Token],
    ctx: &ResolveContext,
    current_color: Color,
) -> Option<(f32, BorderStyle, Color)> {
    let parts = split_whitespace(trim_ws(toks));
    if parts.is_empty() {
        return None;
    }
    let mut width = None;
    let mut style = None;
    let mut color = None;
    for part in parts {
        let part = trim_ws(part);
        if style.is_none()
            && let Some(value) = parse_outline_style(part)
        {
            style = Some(value);
            continue;
        }
        if width.is_none()
            && let Some(value) = parse_border_width(part, ctx)
        {
            width = Some(value);
            continue;
        }
        if color.is_none()
            && let Some(value) = parse_color_value(part, current_color)
        {
            color = Some(value);
            continue;
        }
        return None;
    }
    Some((
        width.unwrap_or(3.0),
        style.unwrap_or(BorderStyle::None),
        color.unwrap_or(current_color),
    ))
}

fn parse_box_shadow_layers(
    toks: &[Token],
    ctx: &ResolveContext,
    current_color: Color,
) -> Option<Vec<BoxShadow>> {
    let toks = trim_ws(toks);
    if let [Token::Ident(s)] = toks
        && s.eq_ignore_ascii_case("none")
    {
        return Some(Vec::new());
    }
    let layers = split_commas(toks);
    if layers.is_empty()
        || layers.len() > 32
        || layers.iter().any(|layer| trim_ws(layer).is_empty())
    {
        return None;
    }
    let mut out = Vec::with_capacity(layers.len());
    for layer in layers {
        let parts = split_whitespace(layer);
        if parts.is_empty() {
            return None;
        }
        let mut inset = false;
        let mut color = None;
        let mut lengths = Vec::new();
        for part in parts {
            let part = trim_ws(part);
            if let [Token::Ident(s)] = part
                && s.eq_ignore_ascii_case("inset")
            {
                if inset {
                    return None;
                }
                inset = true;
                continue;
            }
            if color.is_none()
                && let Some(value) = parse_color_value(part, current_color)
            {
                color = Some(value);
                continue;
            }
            if let Some(value) = parse_absolute_px(part, ctx) {
                lengths.push(value);
                continue;
            }
            return None;
        }
        if !(2..=4).contains(&lengths.len()) {
            return None;
        }
        let blur = lengths.get(2).copied().unwrap_or(0.0);
        if blur < 0.0 {
            return None;
        }
        let spread = lengths.get(3).copied().unwrap_or(0.0);
        out.push(BoxShadow {
            offset_x: lengths[0],
            offset_y: lengths[1],
            blur,
            spread,
            color: color.unwrap_or(current_color),
            inset,
        });
    }
    Some(out)
}

fn parse_container_shorthand(toks: &[Token]) -> Option<(Vec<String>, ContainerType)> {
    let toks = trim_ws(toks);
    if toks.is_empty() {
        return None;
    }
    let mut slash = None;
    let mut depth = 0i32;
    for (i, tok) in toks.iter().enumerate() {
        match tok {
            Token::LParen | Token::Function(_) => depth += 1,
            Token::RParen => depth = (depth - 1).max(0),
            Token::Delim('/') if depth == 0 => {
                slash = Some(i);
                break;
            }
            _ => {}
        }
    }
    let name_toks = trim_ws(match slash {
        Some(i) => &toks[..i],
        None => toks,
    });
    let name = match name_toks {
        [Token::Ident(s)] if s.eq_ignore_ascii_case("none") => Vec::new(),
        [Token::Ident(s)] => vec![s.clone()],
        _ => return None,
    };
    let container_type = match slash {
        None => ContainerType::Normal,
        Some(i) => match trim_ws(&toks[i + 1..]) {
            [Token::Ident(s)] if s.eq_ignore_ascii_case("normal") => ContainerType::Normal,
            [Token::Ident(s)] if s.eq_ignore_ascii_case("inline-size") => ContainerType::InlineSize,
            [Token::Ident(s)] if s.eq_ignore_ascii_case("size") => ContainerType::Size,
            _ => return None,
        },
    };
    Some((name, container_type))
}

fn parse_individual_translate(
    toks: &[Token],
    ctx: &ResolveContext,
) -> Option<(LengthValue, LengthValue)> {
    let parts = split_whitespace(toks);
    match parts.as_slice() {
        [x] => Some((
            parse_length_value(x, ctx).filter(|v| v.is_definite())?,
            LengthValue::Px(0.0),
        )),
        [x, y] => Some((
            parse_length_value(x, ctx).filter(|v| v.is_definite())?,
            parse_length_value(y, ctx).filter(|v| v.is_definite())?,
        )),
        _ => None,
    }
}

fn parse_individual_scale(toks: &[Token]) -> Option<(f32, f32)> {
    let parts = split_whitespace(toks);
    match parts.as_slice() {
        [sx] => {
            let sx = parse_transform_number(sx)?;
            Some((sx, sx))
        }
        [sx, sy] => Some((parse_transform_number(sx)?, parse_transform_number(sy)?)),
        _ => None,
    }
}

fn parse_transform_number(toks: &[Token]) -> Option<f32> {
    let t = trim_ws(toks);
    match t {
        [Token::Number(n)] if n.is_finite() => Some(*n),
        [Token::Percentage(p)] if p.is_finite() => Some(*p / 100.0),
        _ => None,
    }
}

fn parse_transform_angle(toks: &[Token]) -> Option<f32> {
    let t = trim_ws(toks);
    match t {
        [Token::Dimension(v, unit)] if v.is_finite() => match ascii_lower_cow(unit).as_ref() {
            "deg" => Some(v.to_radians()),
            "rad" => Some(*v),
            "grad" => Some(*v * std::f32::consts::PI / 200.0),
            "turn" => Some(*v * 2.0 * std::f32::consts::PI),
            _ => None,
        },
        [Token::Number(v)] if *v == 0.0 => Some(0.0),
        _ => None,
    }
}

fn parse_transform_function(
    name: &str,
    args: &[Token],
    ctx: &ResolveContext,
) -> Option<TransformFunction> {
    let parts = split_transform_args(args);
    let lower = ascii_lower_cow(name);
    let length = |part: &[Token]| parse_length_value(part, ctx);
    match lower.as_ref() {
        "translatex" if parts.len() == 1 => Some(TransformFunction::TranslateX(length(&parts[0])?)),
        "translatey" if parts.len() == 1 => Some(TransformFunction::TranslateY(length(&parts[0])?)),
        "translate" if parts.len() == 1 || parts.len() == 2 => {
            let x = length(&parts[0])?;
            let y = if parts.len() == 2 {
                length(&parts[1])?
            } else {
                LengthValue::Px(0.0)
            };
            Some(TransformFunction::Translate(x, y))
        }
        "translate3d" if parts.len() == 2 || parts.len() == 3 => {
            let x = length(&parts[0])?;
            let y = length(&parts[1])?;
            Some(TransformFunction::Translate(x, y))
        }
        "scale" if parts.len() == 1 || parts.len() == 2 => {
            let sx = parse_transform_number(&parts[0])?;
            let sy = if parts.len() == 2 {
                parse_transform_number(&parts[1])?
            } else {
                sx
            };
            Some(TransformFunction::Scale(sx, sy))
        }
        "scalex" if parts.len() == 1 => Some(TransformFunction::Scale(
            parse_transform_number(&parts[0])?,
            1.0,
        )),
        "scaley" if parts.len() == 1 => Some(TransformFunction::Scale(
            1.0,
            parse_transform_number(&parts[0])?,
        )),
        "rotate" | "rotatez" if parts.len() == 1 => {
            Some(TransformFunction::Rotate(parse_transform_angle(&parts[0])?))
        }
        _ => None,
    }
}

fn parse_transform(toks: &[Token], ctx: &ResolveContext) -> Option<Vec<TransformFunction>> {
    let toks = trim_ws(toks);
    if toks.is_empty() {
        return None;
    }
    if let [Token::Ident(s)] = toks {
        if s.eq_ignore_ascii_case("none") {
            return Some(Vec::new());
        }
        return None;
    }
    let mut funcs = Vec::new();
    let mut i = 0usize;
    while i < toks.len() {
        match &toks[i] {
            Token::Whitespace | Token::Comma => i += 1,
            Token::Function(name) => {
                let mut depth = 1i32;
                let mut j = i + 1;
                while j < toks.len() {
                    match &toks[j] {
                        Token::Function(_) | Token::LParen => depth += 1,
                        Token::RParen => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    j += 1;
                }
                if j >= toks.len() {
                    return None;
                }
                funcs.push(parse_transform_function(name, &toks[i + 1..j], ctx)?);
                i = j + 1;
            }
            _ => return None,
        }
    }
    if funcs.is_empty() { None } else { Some(funcs) }
}

fn parse_transform_origin_axis(
    toks: &[Token],
    horizontal: bool,
    ctx: &ResolveContext,
) -> Option<LengthValue> {
    let t = trim_ws(toks);
    if let [Token::Ident(s)] = t {
        let lower = ascii_lower_cow(s);
        if lower == "center" {
            return Some(LengthValue::Percent(50.0));
        }
        if horizontal {
            return match lower.as_ref() {
                "left" => Some(LengthValue::Px(0.0)),
                "right" => Some(LengthValue::Percent(100.0)),
                _ => None,
            };
        }
        return match lower.as_ref() {
            "top" => Some(LengthValue::Px(0.0)),
            "bottom" => Some(LengthValue::Percent(100.0)),
            _ => None,
        };
    }
    parse_length_value(t, ctx)
}

fn parse_transform_origin(toks: &[Token], ctx: &ResolveContext) -> Option<TransformOrigin> {
    let parts = split_transform_args(toks);
    match parts.len() {
        1 => {
            let t = trim_ws(&parts[0]);
            if let [Token::Ident(s)] = t {
                let lower = ascii_lower_cow(s);
                if lower == "top" || lower == "bottom" {
                    let y = if lower == "top" {
                        LengthValue::Px(0.0)
                    } else {
                        LengthValue::Percent(100.0)
                    };
                    return Some(TransformOrigin {
                        x: LengthValue::Percent(50.0),
                        y,
                    });
                }
            }
            let x = parse_transform_origin_axis(&parts[0], true, ctx)?;
            Some(TransformOrigin {
                x,
                y: LengthValue::Percent(50.0),
            })
        }
        2 => {
            let x = parse_transform_origin_axis(&parts[0], true, ctx)?;
            let y = parse_transform_origin_axis(&parts[1], false, ctx)?;
            Some(TransformOrigin { x, y })
        }
        _ => None,
    }
}

fn parse_list_style_type(toks: &[Token]) -> Option<ListStyleType> {
    let t = trim_ws(toks);
    let [Token::Ident(s)] = t else {
        return None;
    };
    Some(match ascii_lower_cow(s).as_ref() {
        "disc" => ListStyleType::Disc,
        "circle" => ListStyleType::Circle,
        "square" => ListStyleType::Square,
        "decimal" => ListStyleType::Decimal,
        "lower-alpha" | "lower-latin" => ListStyleType::LowerAlpha,
        "upper-alpha" | "upper-latin" => ListStyleType::UpperAlpha,
        "lower-roman" => ListStyleType::LowerRoman,
        "upper-roman" => ListStyleType::UpperRoman,
        "none" => ListStyleType::None,
        _ => return None,
    })
}

fn parse_cursor(s: &str) -> Option<Cursor> {
    Some(match s {
        "auto" => Cursor::Auto,
        "default" => Cursor::Default,
        "pointer" => Cursor::Pointer,
        "text" => Cursor::Text,
        "move" => Cursor::Move,
        "wait" => Cursor::Wait,
        "help" => Cursor::Help,
        "crosshair" => Cursor::Crosshair,
        "not-allowed" => Cursor::NotAllowed,
        "grab" => Cursor::Grab,
        "grabbing" => Cursor::Grabbing,
        "progress" => Cursor::Progress,
        "vertical-text" => Cursor::VerticalText,
        _ => return None,
    })
}

fn split_on_slash(toks: &[Token]) -> Vec<&[Token]> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut depth = 0i32;
    for (i, t) in toks.iter().enumerate() {
        match t {
            Token::Function(_) | Token::LParen => depth += 1,
            Token::RParen => depth -= 1,
            Token::Delim('/') if depth == 0 => {
                out.push(trim_ws(&toks[start..i]));
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(trim_ws(&toks[start..]));
    out
}

fn apply_flex_shorthand(toks: &[Token], flex: &mut FlexStyle, ctx: &ResolveContext) {
    let t = trim_ws(toks);
    if let [Token::Ident(s)] = t {
        match ascii_lower_cow(s).as_ref() {
            "none" => {
                flex.grow = 0.0;
                flex.shrink = 0.0;
                flex.basis = LengthValue::Auto;
                return;
            }
            "auto" => {
                flex.grow = 1.0;
                flex.shrink = 1.0;
                flex.basis = LengthValue::Auto;
                return;
            }
            "initial" => {
                flex.grow = 0.0;
                flex.shrink = 1.0;
                flex.basis = LengthValue::Auto;
                return;
            }
            _ => {}
        }
    }
    let parts = split_whitespace(t);
    if parts.is_empty() || parts.len() > 3 {
        return;
    }
    let mut grow = None;
    let mut shrink = None;
    let mut basis = None;
    let mut idx = 0;
    if let Some(n) = parse_single_number(parts[0]) {
        grow = Some(n.max(0.0));
        idx = 1;
        if parts.len() > idx
            && let Some(n2) = parse_single_number(parts[idx])
        {
            shrink = Some(n2.max(0.0));
            idx += 1;
        }
    }
    if parts.len() > idx
        && basis.is_none()
        && let Some(v) = parse_len_sizing(parts[idx], ctx)
    {
        basis = Some(v);
        idx += 1;
    }
    if idx != parts.len() || (grow.is_none() && basis.is_none()) {
        return;
    }
    if let Some(g) = grow {
        flex.grow = g;
    }
    if let Some(s) = shrink {
        flex.shrink = s;
    }
    let basis_missing = basis.is_none();
    if let Some(b) = basis {
        flex.basis = b;
    }
    // `flex: <number>` means basis 0%.
    if grow.is_some() && basis_missing {
        flex.basis = LengthValue::Percent(0.0);
    }
}

pub(crate) fn apply_font_shorthand(
    toks: &[Token],
    inherited: &mut InheritedStyle,
    parent: Option<&ComputedStyle>,
    ctx: &ResolveContext,
) {
    let toks = trim_ws(toks);
    let mut pos = 0;
    let mut style = FontStyle::Normal;
    let mut weight: u16 = 400;
    let skip_ws = |toks: &[Token], mut p: usize| {
        while matches!(toks.get(p), Some(Token::Whitespace)) {
            p += 1;
        }
        p
    };
    // Optional style/weight prefix.
    loop {
        pos = skip_ws(toks, pos);
        match toks.get(pos) {
            Some(Token::Ident(s)) => {
                let lower = ascii_lower_cow(s);
                let next = match lower.as_ref() {
                    "italic" => {
                        style = FontStyle::Italic;
                        true
                    }
                    "oblique" => {
                        style = FontStyle::Oblique;
                        true
                    }
                    "bold" => {
                        weight = 700;
                        true
                    }
                    "bolder" => {
                        let base = parent.map(|p| p.inherited.font_weight).unwrap_or(400);
                        weight = (base + 300).min(900);
                        true
                    }
                    "lighter" => {
                        let base = parent.map(|p| p.inherited.font_weight).unwrap_or(400);
                        weight = base.saturating_sub(300).max(100);
                        true
                    }
                    "normal" => {
                        let _ = (style, weight);
                        true
                    }
                    _ => false,
                };
                if next {
                    pos += 1;
                } else {
                    break;
                }
            }
            Some(Token::Number(n)) if *n >= 100.0 && *n <= 900.0 => {
                weight = n.round() as u16;
                pos += 1;
            }
            _ => break,
        }
    }
    pos = skip_ws(toks, pos);
    let size_start = pos;
    let size_end = match toks.get(pos) {
        Some(Token::Function(_)) => {
            let mut depth = 0i32;
            let mut p = pos;
            loop {
                match toks.get(p) {
                    Some(Token::Function(_)) | Some(Token::LParen) => depth += 1,
                    Some(Token::RParen) => {
                        depth -= 1;
                        if depth == 0 {
                            break p + 1;
                        }
                    }
                    None | Some(Token::Eof) => break toks.len(),
                    _ => {}
                }
                p += 1;
            }
        }
        Some(_) => pos + 1,
        None => return,
    };
    let size_toks = &toks[size_start..size_end];
    let Some(size) = parse_font_size(size_toks, ctx) else {
        return;
    };
    pos = skip_ws(toks, size_end);
    let mut line_height = LineHeight::Normal;
    if matches!(toks.get(pos), Some(Token::Delim('/'))) {
        pos = skip_ws(toks, pos + 1);
        // Parse a single line-height token (or calc()).
        let lh_start = pos;
        let lh_end = match toks.get(pos) {
            Some(Token::Function(_)) => {
                let mut depth = 0i32;
                let mut p = pos;
                loop {
                    match toks.get(p) {
                        Some(Token::Function(_)) | Some(Token::LParen) => depth += 1,
                        Some(Token::RParen) => {
                            depth -= 1;
                            if depth == 0 {
                                break p + 1;
                            }
                        }
                        None | Some(Token::Eof) => break toks.len(),
                        _ => {}
                    }
                    p += 1;
                }
            }
            Some(_) => pos + 1,
            None => pos,
        };
        let lh_ctx = ResolveContext {
            font_size: size,
            line_height: size * 1.2,
            ..*ctx
        };
        let Some(lh) = parse_line_height(&toks[lh_start..lh_end], size, &lh_ctx) else {
            return;
        };
        line_height = lh;
        pos = skip_ws(toks, lh_end);
    }
    let family = match parse_font_family(&toks[pos..]) {
        Some(f) => f,
        None => return,
    };
    inherited.font_style = style;
    inherited.font_weight = weight;
    inherited.font_size = size;
    inherited.line_height = line_height;
    inherited.font_family = family.into();
}

// ---------------------------------------------------------------------------
// Presentational HTML attribute hints
// ---------------------------------------------------------------------------

fn tokenize_value(s: &str) -> Vec<Token> {
    let mut toks = tokenize(s);
    if matches!(toks.last(), Some(Token::Eof)) {
        toks.pop();
    }
    toks
}

fn dimension_attr_value(raw: &str) -> Option<Vec<Token>> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(pct) = s.strip_suffix('%') {
        let n: f32 = pct.trim().parse().ok()?;
        return Some(vec![Token::Percentage(n)]);
    }
    let cleaned: String = s
        .strip_suffix("px")
        .map(|_| s.trim_end_matches(|c: char| c.is_ascii_alphabetic()))
        .unwrap_or(s)
        .trim()
        .to_string();
    let n: f32 = cleaned.parse().ok()?;
    Some(vec![Token::Dimension(n, "px".to_string())])
}

fn color_attr_tokens(raw: &str) -> Option<Vec<Token>> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let s = s.strip_prefix('#').unwrap_or(s);
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_hexdigit()) {
        let hex = format!("#{s}");
        return Some(vec![Token::Hash(hex.trim_start_matches('#').to_string())]);
    }
    Some(vec![Token::Ident(s.to_ascii_lowercase())])
}

/// Low-specificity presentational hints from HTML attributes (`width`, `height`,
/// `bgcolor`, `align`, `hspace`, `vspace`, `border`).
pub(crate) fn presentational_hints(dom: &DomTree, node: NodeId) -> Vec<Declaration> {
    if dom.has_no_attributes(node) {
        return Vec::new();
    }
    let Some(tag) = dom.tag_name(node) else {
        return Vec::new();
    };
    let tag_lower;
    let tag = if tag.bytes().any(|byte| byte.is_ascii_uppercase()) {
        tag_lower = tag.to_ascii_lowercase();
        tag_lower.as_str()
    } else {
        tag
    };
    let mut out = Vec::new();
    let mut push = |name: &str, value: Vec<Token>| {
        if !value.is_empty() {
            out.push(Declaration {
                name: name.to_string(),
                value,
                important: false,
            });
        }
    };

    if dom.has_attribute(node, "hidden") {
        push("display", tokenize_value("none"));
    }

    let sized_tags = matches!(
        tag,
        "img"
            | "table"
            | "td"
            | "th"
            | "canvas"
            | "video"
            | "iframe"
            | "input"
            | "object"
            | "embed"
            | "col"
            | "colgroup"
            | "hr"
    );
    if sized_tags {
        if let Some(w) = dom.get_attribute(node, "width")
            && let Some(toks) = dimension_attr_value(w)
        {
            push("width", toks);
        }
        if let Some(h) = dom.get_attribute(node, "height")
            && let Some(toks) = dimension_attr_value(h)
        {
            push("height", toks);
        }
    }

    let bgcolor_tags = matches!(tag, "body" | "table" | "tr" | "td" | "th");
    if bgcolor_tags
        && let Some(bg) = dom.get_attribute(node, "bgcolor")
        && let Some(toks) = color_attr_tokens(bg)
    {
        push("background-color", toks);
    }

    if tag == "body"
        && let Some(background) = dom.get_attribute(node, "background")
    {
        let url = background.trim();
        if !url.is_empty() {
            push("background-image", vec![Token::Url(url.to_string())]);
        }
    }

    if let Some(align) = dom.get_attribute(node, "align") {
        let lower = align.to_ascii_lowercase();
        if tag == "img" || tag == "object" {
            match lower.as_str() {
                "left" => push("float", tokenize_value("left")),
                "right" => push("float", tokenize_value("right")),
                _ => {}
            }
        } else if tag == "table" {
            match lower.as_str() {
                "left" => push("float", tokenize_value("left")),
                "right" => push("float", tokenize_value("right")),
                "center" => {
                    push("margin-left", tokenize_value("auto"));
                    push("margin-right", tokenize_value("auto"));
                }
                _ => {}
            }
        } else if matches!(lower.as_str(), "left" | "right" | "center" | "justify") {
            let value = if lower == "center" {
                "-webkit-center"
            } else {
                lower.as_str()
            };
            push("text-align", vec![Token::Ident(value.to_string())]);
        }
    }

    if tag == "img" || tag == "object" {
        if let Some(h) = dom.get_attribute(node, "hspace")
            && let Some(toks) = dimension_attr_value(h)
        {
            push("margin-left", toks.clone());
            push("margin-right", toks);
        }
        if let Some(v) = dom.get_attribute(node, "vspace")
            && let Some(toks) = dimension_attr_value(v)
        {
            push("margin-top", toks.clone());
            push("margin-bottom", toks);
        }
    }

    if matches!(tag, "table" | "td" | "th")
        && let Some(border) = dom.get_attribute(node, "border")
    {
        let trimmed = border.trim();
        if !trimmed.is_empty() && trimmed != "0" {
            push("border-style", tokenize_value("solid"));
            let width = dimension_attr_value(trimmed)
                .unwrap_or_else(|| vec![Token::Dimension(1.0, "px".to_string())]);
            push("border-width", width);
        }
    }

    if tag == "table"
        && let Some(spacing) = dom.get_attribute(node, "cellspacing")
        && let Some(toks) = dimension_attr_value(spacing)
    {
        push("border-spacing", toks);
    }

    if matches!(tag, "td" | "th") {
        if let Some(table) = nearest_table_ancestor(dom, node)
            && let Some(padding) = dom.get_attribute(table, "cellpadding")
            && let Some(toks) = dimension_attr_value(padding)
        {
            push("padding", toks);
        }
        if dom.has_attribute(node, "nowrap") {
            push("white-space", tokenize_value("nowrap"));
        }
    }

    if matches!(tag, "td" | "th" | "tr" | "thead" | "tbody" | "tfoot")
        && let Some(valign) = dom.get_attribute(node, "valign")
    {
        let lower = ascii_lower_cow(valign);
        if matches!(lower.as_ref(), "top" | "middle" | "bottom" | "baseline") {
            push("vertical-align", vec![Token::Ident(lower.into_owned())]);
        }
    }

    out
}

fn nearest_table_ancestor(dom: &DomTree, node: NodeId) -> Option<NodeId> {
    let mut current = dom.parent(node);
    let mut guard = 0usize;
    while let Some(id) = current {
        guard += 1;
        if guard > 1024 {
            break;
        }
        if dom
            .tag_name(id)
            .is_some_and(|tag| tag.eq_ignore_ascii_case("table"))
        {
            return Some(id);
        }
        current = dom.parent(id);
    }
    None
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn toks(s: &str) -> Vec<Token> {
        trim_ws(&tokenize(s)).to_vec()
    }

    #[test]
    fn display_and_lengths() {
        let ctx = ResolveContext::default();
        assert_eq!(parse_display(&toks("flex")), Some(Display::Flex));
        assert_eq!(parse_display(&toks("bogus")), None);
        assert_eq!(parse_len_auto(&toks("auto"), &ctx), Some(LengthValue::Auto));
        assert_eq!(
            parse_len_auto(&toks("10px"), &ctx),
            Some(LengthValue::Px(10.0))
        );
        let e = parse_four(&toks("1px 2px 3px"), |p| parse_length_value(p, &ctx)).unwrap();
        assert_eq!(e[1], e[3]);
    }

    #[test]
    fn border_shorthand_any_order() {
        let ctx = ResolveContext::default();
        let (w, s, c) = parse_border_parts(&toks("2px solid red"), &ctx, Color::BLACK).unwrap();
        assert_eq!(w, Some(2.0));
        assert_eq!(s, Some(BorderStyle::Solid));
        assert_eq!(c, Some(Color::rgb(255, 0, 0)));
        let (w, s, c) = parse_border_parts(&toks("red dashed"), &ctx, Color::BLACK).unwrap();
        assert_eq!(w, None);
        assert_eq!(s, Some(BorderStyle::Dashed));
        assert_eq!(c, Some(Color::rgb(255, 0, 0)));
    }

    #[test]
    fn grid_tracks_with_repeat_and_minmax() {
        let ctx = ResolveContext::default();
        let tracks = parse_grid_tracks(
            &toks("1fr minmax(100px, 1fr) repeat(3, 20px 1fr) auto"),
            &ctx,
        )
        .unwrap();
        assert_eq!(tracks.len(), 4);
        assert!(matches!(tracks[0], GridTrack::Fr(_)));
        assert!(matches!(tracks[1], GridTrack::MinMax(_, _)));
        match &tracks[2] {
            GridTrack::Repeat { count, tracks } => {
                assert_eq!(*count, RepeatCount::Count(3));
                assert_eq!(tracks.len(), 2);
            }
            _ => panic!("expected repeat"),
        }
        let tracks =
            parse_grid_tracks(&toks("repeat(auto-fit, minmax(200px, 1fr))"), &ctx).unwrap();
        assert!(matches!(
            tracks[0],
            GridTrack::Repeat {
                count: RepeatCount::AutoFit,
                ..
            }
        ));
    }

    #[test]
    fn nth_and_named_presentational_helpers() {
        assert_eq!(
            dimension_attr_value("100"),
            Some(vec![Token::Dimension(100.0, "px".into())])
        );
        assert_eq!(
            dimension_attr_value("50%"),
            Some(vec![Token::Percentage(50.0)])
        );
        assert_eq!(dimension_attr_value("bad"), None);
    }
}
