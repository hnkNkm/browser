//! Cascade resolution, computed styles and the per-document [`StyleTree`].
//!
//! # `ComputedStyle` layout
//!
//! A [`ComputedStyle`] is four `Arc`s (inherited group + box model + flex +
//! grid), so cloning or storing a style per node is cheap and identical groups
//! (including defaults and unchanged inherited values) share allocations.
//!
//! - [`InheritedStyle`]: `color`, `font_family`, `font_size`, `font_weight`,
//!   `font_style`, `line_height`, `text_align`, `text_indent`, `white_space`,
//!   `letter_spacing`, `word_spacing`, `text_decoration`, `text_transform`,
//!   `visibility`, `list_style_type`, `cursor`, `pointer_events`, and
//!   `custom_props` (`--*`
//!   declarations, stored in a persistent parent-chained [`CustomProps`]
//!   allocation shared across descendants without full-map clones).
//! - [`BoxModelStyle`]: `display`, `position`, `float`, `clear`, sizing,
//!   margins/paddings/borders/radius, insets, `box_sizing`, `overflow_x/y`,
//!   `z_index`, `opacity`, `background_color`, `background_image`,
//!   `mask_layers`/`mask_repeat`/`mask_size`/`mask_position`,
//!   `vertical_align`, `content`, table properties.
//! - [`FlexStyle`]: flex direction/wrap/alignment, grow/shrink/basis, order, gaps.
//! - [`GridStyle`]: parsed template tracks, line placement, auto-flow.
//!
//! Both grouped public fields and convenience accessors are available.
//!
//! # Cascade order
//!
//! Declarations are ordered by `(tier, inline, layer, specificity, source_order)`:
//!
//! 1. UA normal
//! 2. User normal
//! 3. Author normal
//! 4. Blocker normal (cosmetic filter rules)
//! 5. Author `!important` (inline `!important` beats stylesheet `!important`)
//! 6. Blocker `!important`
//! 7. User `!important`
//! 8. UA `!important`
//!
//! Within a tier: inline `style=""` beats stylesheet rules; unlayered normal
//! rules beat layered normal rules (layers ordered by declaration order, nested
//! layers after their parent in this implementation); important layer order is
//! reversed and layered `!important` beats unlayered `!important`; then
//! specificity, then source order (declaration index inside the rule).
//! Presentational HTML attribute hints sit below every author rule (including
//! layered ones) and above UA rules.
//!
//! A Blocker rule written `display: none !important` therefore beats both
//! normal and `!important` author `display` declarations.

use std::cell::RefCell;
use std::sync::{Arc, LazyLock, Weak};

use browser_common::{BorderRadii, Color, EdgeSizes, MemoryUsage, NodeId};
use browser_dom::DomTree;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::media::MediaContext;
use crate::parser::{Declaration, MAX_RULES, Origin, PropertyRegistration, StyleRule, StyleSheet};
use crate::selector::{
    ComplexSelector, CompoundSelector, MatchState, PseudoClass, Specificity, TypeSelector,
    complex_selector_uses_has, complex_selector_uses_hover,
    matches_complex_ignoring_pseudo_element_state, matches_complex_slotted_state,
    matches_complex_state,
};
use crate::tokenizer::Token;
use crate::values::{LengthValue, ResolveContext, ascii_lower_cow, trim_ws};

/// Pseudo-element kind for generated boxes.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum PseudoElement {
    Before,
    After,
}

/// `display` values.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Display {
    Block,
    Inline,
    InlineBlock,
    Flex,
    InlineFlex,
    Grid,
    InlineGrid,
    None,
    ListItem,
    Table,
    InlineTable,
    TableRow,
    TableRowGroup,
    TableHeaderGroup,
    TableFooterGroup,
    TableCell,
    TableColumn,
    TableColumnGroup,
    TableCaption,
    FlowRoot,
    Contents,
}

/// `position` values.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Position {
    Static,
    Relative,
    Absolute,
    Fixed,
    Sticky,
}

/// `float` values.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Float {
    None,
    Left,
    Right,
}

/// `clear` values.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Clear {
    None,
    Left,
    Right,
    Both,
}

/// `box-sizing` values.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BoxSizing {
    ContentBox,
    BorderBox,
}

/// Overflow modes.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Overflow {
    Visible,
    Hidden,
    Scroll,
    Clip,
    Auto,
}

/// Border line styles.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BorderStyle {
    None,
    Hidden,
    Solid,
    Dashed,
    Dotted,
    Double,
    Groove,
    Ridge,
    Inset,
    Outset,
}

/// Text decoration lines.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct TextDecoration {
    pub underline: bool,
    pub overline: bool,
    pub line_through: bool,
}

impl TextDecoration {
    pub const NONE: Self = Self {
        underline: false,
        overline: false,
        line_through: false,
    };

    pub fn is_none(self) -> bool {
        !self.underline && !self.overline && !self.line_through
    }
}

/// `text-transform` values.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TextTransform {
    None,
    Uppercase,
    Lowercase,
    Capitalize,
}

/// `visibility` values.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Visibility {
    Visible,
    Hidden,
    Collapse,
}

/// `list-style-type` values.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ListStyleType {
    Disc,
    Circle,
    Square,
    Decimal,
    LowerAlpha,
    UpperAlpha,
    LowerRoman,
    UpperRoman,
    None,
}

/// `cursor` values.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Cursor {
    Auto,
    Default,
    Pointer,
    Text,
    Move,
    Wait,
    Help,
    Crosshair,
    NotAllowed,
    Grab,
    Grabbing,
    Progress,
    VerticalText,
}

/// `vertical-align` values.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum VerticalAlign {
    Baseline,
    Top,
    Middle,
    Bottom,
    TextTop,
    TextBottom,
    Sub,
    Super,
    Length(f32),
}

/// `pointer-events` values.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PointerEvents {
    Auto,
    None,
}

/// `border-collapse` values.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BorderCollapse {
    Separate,
    Collapse,
}

/// `table-layout` values.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TableLayout {
    Auto,
    Fixed,
}

/// `font-style` values.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum FontStyle {
    Normal,
    Italic,
    Oblique,
}

/// Computed `line-height`.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum LineHeight {
    Normal,
    Number(f32),
    Px(f32),
}

/// `text-align` values.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TextAlign {
    Start,
    End,
    Left,
    Right,
    Center,
    /// `-webkit-center` / `-moz-center`: centers inline content and
    /// block-level descendants (used by `<center>` and `align="center"`).
    WebkitCenter,
    Justify,
}

/// `white-space` values.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum WhiteSpace {
    Normal,
    Nowrap,
    Pre,
    PreWrap,
    PreLine,
    BreakSpaces,
}

/// `flex-direction` values.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum FlexDirection {
    Row,
    RowReverse,
    Column,
    ColumnReverse,
}

/// `flex-wrap` values.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum FlexWrap {
    Nowrap,
    Wrap,
    WrapReverse,
}

/// `justify-content` values.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum JustifyContent {
    FlexStart,
    FlexEnd,
    Center,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
    Start,
    End,
    Left,
    Right,
}

/// `align-items` values.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AlignItems {
    Stretch,
    FlexStart,
    FlexEnd,
    Center,
    Baseline,
    Start,
    End,
    SelfStart,
    SelfEnd,
}

/// `align-self` values.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AlignSelf {
    Auto,
    Stretch,
    FlexStart,
    FlexEnd,
    Center,
    Baseline,
    Start,
    End,
}

/// `align-content` values.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AlignContent {
    Stretch,
    FlexStart,
    FlexEnd,
    Center,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
    Start,
    End,
}

/// `grid-auto-flow` values.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum GridAutoFlow {
    #[default]
    Row,
    Column,
    RowDense,
    ColumnDense,
}

/// A grid line placement (`auto`, `N`, or `span N`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum GridLine {
    Auto,
    Line(i32),
    Span(i32),
}

/// One grid track definition.
#[derive(Clone, Debug, PartialEq)]
pub enum GridTrack {
    Px(f32),
    Percent(f32),
    Fr(f32),
    Auto,
    MinContent,
    MaxContent,
    MinMax(Box<GridTrack>, Box<GridTrack>),
    Repeat {
        count: RepeatCount,
        tracks: Vec<GridTrack>,
    },
}

/// Count for `repeat()`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum RepeatCount {
    Count(u32),
    AutoFill,
    AutoFit,
}

/// One item in a computed `content` value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContentItem {
    Text(String),
    Attr(String),
}

/// Computed `content` for pseudo-elements.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Content {
    #[default]
    Normal,
    None,
    Text(String),
    Attr(String),
    Parts(Vec<ContentItem>),
}

/// `object-fit` values for replaced elements.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum ObjectFit {
    #[default]
    Fill,
    Contain,
    Cover,
    None,
    ScaleDown,
}

/// `text-overflow` values.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum TextOverflow {
    #[default]
    Clip,
    Ellipsis,
}

/// One parsed `box-shadow` layer.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct BoxShadow {
    pub offset_x: f32,
    pub offset_y: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: Color,
    pub inset: bool,
}

/// Parsed `outline` longhands.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Outline {
    pub width: f32,
    pub style: BorderStyle,
    pub color: Color,
    pub offset: f32,
}

impl Default for Outline {
    fn default() -> Self {
        Self {
            width: 3.0,
            style: BorderStyle::None,
            color: Color::BLACK,
            offset: 0.0,
        }
    }
}

/// CSS `container-type` values.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum ContainerType {
    #[default]
    Normal,
    InlineSize,
    Size,
}

/// Laid-out content-box size of a query container, used by container queries
/// and container query length units.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct ContainerSize {
    pub width: f32,
    /// `None` for inline-size containers (height is not queryable/available).
    pub height: Option<f32>,
}

/// Map from DOM node to its laid-out query-container content size.
pub type ContainerSizeMap = FxHashMap<NodeId, ContainerSize>;

/// One CSS transform function in a `transform` list.
#[derive(Clone, Debug, PartialEq)]
pub enum TransformFunction {
    TranslateX(LengthValue),
    TranslateY(LengthValue),
    Translate(LengthValue, LengthValue),
    Scale(f32, f32),
    Rotate(f32),
}

/// Resolved `transform-origin` (defaults to 50% 50% of the border box).
#[derive(Clone, Debug, PartialEq)]
pub struct TransformOrigin {
    pub x: LengthValue,
    pub y: LengthValue,
}

impl Default for TransformOrigin {
    fn default() -> Self {
        Self {
            x: LengthValue::Percent(50.0),
            y: LengthValue::Percent(50.0),
        }
    }
}

/// Per-edge length values (margins, paddings, insets).
#[derive(Clone, Debug, PartialEq)]
pub struct EdgeLengths {
    pub top: LengthValue,
    pub right: LengthValue,
    pub bottom: LengthValue,
    pub left: LengthValue,
}

impl EdgeLengths {
    pub fn zero() -> Self {
        Self {
            top: LengthValue::Px(0.0),
            right: LengthValue::Px(0.0),
            bottom: LengthValue::Px(0.0),
            left: LengthValue::Px(0.0),
        }
    }

    pub fn auto() -> Self {
        Self {
            top: LengthValue::Auto,
            right: LengthValue::Auto,
            bottom: LengthValue::Auto,
            left: LengthValue::Auto,
        }
    }
}

impl Default for EdgeLengths {
    fn default() -> Self {
        Self::zero()
    }
}

/// A CSS background image layer.
#[derive(Clone, Debug, PartialEq)]
pub enum BackgroundImage {
    /// `url(...)`: raw URL plus the base URL of the stylesheet/rule that
    /// declared it (resolved by the engine/layout image resolver).
    Url { url: String, base: Option<String> },
    /// Linear or radial gradient.
    Gradient(GradientSpec),
}

/// One color stop in a gradient.
#[derive(Clone, Debug, PartialEq)]
pub struct GradientStop {
    pub color: Color,
    /// Optional stop position (percentage or length).
    pub position: Option<LengthValue>,
}

/// Gradient kind and geometry parameters.
#[derive(Clone, Debug, PartialEq)]
pub enum GradientKind {
    /// Linear gradient angle in degrees (0deg = to top, clockwise).
    Linear { angle_deg: f32 },
    /// Radial gradient shape, extent and center position.
    Radial {
        shape: RadialShape,
        size: RadialSize,
        center_x: LengthValue,
        center_y: LengthValue,
    },
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum RadialShape {
    Circle,
    Ellipse,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RadialSize {
    FarthestCorner,
    ClosestSide,
    FarthestSide,
    ClosestCorner,
    Explicit(LengthValue, Option<LengthValue>),
}

/// Parsed CSS gradient.
#[derive(Clone, Debug, PartialEq)]
pub struct GradientSpec {
    pub kind: GradientKind,
    pub repeating: bool,
    pub stops: Vec<GradientStop>,
}

/// CSS `background-repeat` (single shared value for all layers).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BackgroundRepeat {
    Repeat,
    RepeatX,
    RepeatY,
    NoRepeat,
}

/// CSS `background-size` (single shared value for all layers).
#[derive(Clone, Debug, PartialEq)]
pub enum BackgroundSize {
    Auto,
    Cover,
    Contain,
    Explicit(LengthValue, LengthValue),
}

/// CSS `background-position` (single shared value for all layers).
#[derive(Clone, Debug, PartialEq)]
pub struct BackgroundPosition {
    pub x: LengthValue,
    pub y: LengthValue,
}

impl Default for BackgroundPosition {
    fn default() -> Self {
        Self {
            x: LengthValue::Percent(0.0),
            y: LengthValue::Percent(0.0),
        }
    }
}

/// Per-edge border colors.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct EdgeColors {
    pub top: Color,
    pub right: Color,
    pub bottom: Color,
    pub left: Color,
}

impl EdgeColors {
    pub const fn uniform(c: Color) -> Self {
        Self {
            top: c,
            right: c,
            bottom: c,
            left: c,
        }
    }
}

/// Per-edge border styles.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct EdgeStyles {
    pub top: BorderStyle,
    pub right: BorderStyle,
    pub bottom: BorderStyle,
    pub left: BorderStyle,
}

impl EdgeStyles {
    pub const NONE: Self = Self {
        top: BorderStyle::None,
        right: BorderStyle::None,
        bottom: BorderStyle::None,
        left: BorderStyle::None,
    };
}

impl Default for EdgeStyles {
    fn default() -> Self {
        Self::NONE
    }
}

/// Persistent, copy-on-write custom-property storage.
///
/// Each element that actually changes a custom property allocates one small
/// node containing only its own overrides (and tombstones for `initial`) and
/// points at the inherited parent node. Elements that do not declare custom
/// properties share the parent's `Arc` unchanged, so large inherited maps are
/// never cloned per element. Lookups walk the ancestor chain, whose depth is
/// bounded by the DOM depth rather than the number of properties.
#[derive(Clone, Debug, Default)]
pub struct CustomProps {
    parent: Option<Arc<CustomProps>>,
    /// `Some(tokens)` is an override; `None` is a tombstone that hides an
    /// inherited value (used by unregistered `initial` and registered
    /// `inherits:false` resets).
    overrides: FxHashMap<String, Option<Vec<Token>>>,
}

impl CustomProps {
    /// Create a node inheriting from `parent` with the given overrides.
    pub fn new(
        parent: Option<Arc<Self>>,
        overrides: FxHashMap<String, Option<Vec<Token>>>,
    ) -> Self {
        Self { parent, overrides }
    }

    /// Look up the effective raw token value for `name`.
    pub fn get(&self, name: &str) -> Option<&[Token]> {
        let mut current = Some(self);
        while let Some(node) = current {
            if let Some(value) = node.overrides.get(name) {
                return value.as_deref();
            }
            current = node.parent.as_deref();
        }
        None
    }

    /// Parent node in the inheritance chain, if any.
    pub fn parent(&self) -> Option<&Arc<Self>> {
        self.parent.as_ref()
    }

    /// Number of overrides (including tombstones) on this node.
    pub fn overrides_len(&self) -> usize {
        self.overrides.len()
    }

    /// Whether this chain has no effective custom properties.
    pub fn is_empty(&self) -> bool {
        let mut current = Some(self);
        while let Some(node) = current {
            for name in node.overrides.keys() {
                if self.get(name).is_some() {
                    return false;
                }
            }
            current = node.parent.as_deref();
        }
        true
    }

    fn own_estimated_bytes(&self) -> usize {
        let map_slots = self
            .overrides
            .capacity()
            .saturating_mul(std::mem::size_of::<(String, Option<Vec<Token>>)>());
        let entries = self
            .overrides
            .iter()
            .map(|(k, v)| {
                k.capacity().saturating_add(v.as_ref().map_or(0, |tokens| {
                    tokens
                        .capacity()
                        .saturating_mul(std::mem::size_of::<Token>())
                }))
            })
            .sum::<usize>();
        std::mem::size_of::<Self>()
            .saturating_add(map_slots)
            .saturating_add(entries)
    }

    /// Estimated retained bytes for this node and its ancestor chain.
    pub fn estimated_bytes(&self) -> usize {
        let mut total = 0usize;
        let mut current = Some(self);
        while let Some(node) = current {
            total = total.saturating_add(node.own_estimated_bytes());
            current = node.parent.as_deref();
        }
        total
    }

    fn effective_eq(&self, other: &Self) -> bool {
        if std::ptr::eq(self, other) {
            return true;
        }
        // Fast path for independently recomputed but structurally identical
        // chains (the common case for style-tree equality after hover/resize).
        let mut a = Some(self);
        let mut b = Some(other);
        while let (Some(na), Some(nb)) = (a, b) {
            if std::ptr::eq(na, nb) {
                return true;
            }
            if na.overrides != nb.overrides {
                break;
            }
            a = na.parent.as_deref();
            b = nb.parent.as_deref();
        }
        if a.is_none() && b.is_none() {
            return true;
        }
        // Different representations can still resolve to the same effective
        // values; compare every key that can exist in either chain.
        for node in self.ancestors() {
            for name in node.overrides.keys() {
                if self.get(name) != other.get(name) {
                    return false;
                }
            }
        }
        for node in other.ancestors() {
            for name in node.overrides.keys() {
                if self.get(name) != other.get(name) {
                    return false;
                }
            }
        }
        true
    }

    fn ancestors(&self) -> impl Iterator<Item = &Self> {
        let mut current = Some(self);
        std::iter::from_fn(move || {
            let node = current?;
            current = node.parent.as_deref();
            Some(node)
        })
    }
}

impl PartialEq for CustomProps {
    fn eq(&self, other: &Self) -> bool {
        self.effective_eq(other)
    }
}

struct CustomEqCacheEntry {
    a: Weak<CustomProps>,
    b: Weak<CustomProps>,
    equal: bool,
}

thread_local! {
    /// Repeated style-tree equality checks compare the same old/new custom
    /// property `Arc` pairs once per DOM node. Cache the verified result by
    /// weak pointer identity (weak refs prevent stale pointer-reuse hits and
    /// avoid retaining old style trees).
    static CUSTOM_EQ_CACHE: RefCell<Vec<CustomEqCacheEntry>> = const { RefCell::new(Vec::new()) };
}

fn custom_props_arc_eq(a: &Arc<CustomProps>, b: &Arc<CustomProps>) -> bool {
    if Arc::ptr_eq(a, b) {
        return true;
    }
    let a_ptr = Arc::as_ptr(a) as usize;
    let b_ptr = Arc::as_ptr(b) as usize;
    let cached = CUSTOM_EQ_CACHE.with(|cell| {
        let cache = cell.borrow();
        for entry in cache.iter() {
            if let (Some(ea), Some(eb)) = (entry.a.upgrade(), entry.b.upgrade())
                && Arc::as_ptr(&ea) as usize == a_ptr
                && Arc::as_ptr(&eb) as usize == b_ptr
            {
                return Some(entry.equal);
            }
        }
        None
    });
    if let Some(equal) = cached {
        return equal;
    }
    let equal = **a == **b;
    CUSTOM_EQ_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        if cache.len() >= 1024 {
            cache.retain(|entry| entry.a.strong_count() > 0 && entry.b.strong_count() > 0);
            if cache.len() >= 1024 {
                cache.clear();
            }
        }
        cache.push(CustomEqCacheEntry {
            a: Arc::downgrade(a),
            b: Arc::downgrade(b),
            equal,
        });
    });
    equal
}

/// Inherited style group (shared via `Arc` whenever unchanged from parent).
#[derive(Clone, Debug)]
pub struct InheritedStyle {
    pub color: Color,
    pub font_family: Arc<[String]>,
    pub font_size: f32,
    pub font_weight: u16,
    pub font_style: FontStyle,
    pub line_height: LineHeight,
    pub text_align: TextAlign,
    /// First-line indentation (inherited; resolved against the containing block width).
    pub text_indent: LengthValue,
    pub white_space: WhiteSpace,
    pub letter_spacing: f32,
    pub word_spacing: f32,
    pub text_decoration: TextDecoration,
    pub text_transform: TextTransform,
    pub visibility: Visibility,
    pub list_style_type: ListStyleType,
    pub cursor: Cursor,
    /// Inherited CSS `pointer-events` (`auto` by default).
    pub pointer_events: PointerEvents,
    /// Inherited CSS `fill` paint (`None` means `none`; initial black).
    pub fill: Option<Color>,
    /// Inherited CSS `stroke` paint (`None` means `none`; initial none).
    pub stroke: Option<Color>,
    /// Raw (unexpanded) custom property values, inherited down the tree.
    ///
    /// Persistent shared storage: elements without custom declarations reuse
    /// the parent `Arc`; elements with declarations append a small override
    /// node instead of cloning the full inherited map.
    pub custom_props: Arc<CustomProps>,
}

static EMPTY_CUSTOM_PROPS: LazyLock<Arc<CustomProps>> =
    LazyLock::new(|| Arc::new(CustomProps::default()));
static DEFAULT_FONT_FAMILY: LazyLock<Arc<[String]>> = LazyLock::new(|| {
    Arc::from(vec![
        "DejaVu Sans".to_string(),
        "Noto Sans".to_string(),
        "Liberation Sans".to_string(),
        "Arial".to_string(),
        "sans-serif".to_string(),
    ])
});

impl PartialEq for InheritedStyle {
    fn eq(&self, other: &Self) -> bool {
        let custom_eq = custom_props_arc_eq(&self.custom_props, &other.custom_props);
        custom_eq
            && self.color == other.color
            && self.font_family == other.font_family
            && self.font_size == other.font_size
            && self.font_weight == other.font_weight
            && self.font_style == other.font_style
            && self.line_height == other.line_height
            && self.text_align == other.text_align
            && self.text_indent == other.text_indent
            && self.white_space == other.white_space
            && self.letter_spacing == other.letter_spacing
            && self.word_spacing == other.word_spacing
            && self.text_decoration == other.text_decoration
            && self.text_transform == other.text_transform
            && self.visibility == other.visibility
            && self.list_style_type == other.list_style_type
            && self.cursor == other.cursor
            && self.pointer_events == other.pointer_events
            && self.fill == other.fill
            && self.stroke == other.stroke
    }
}

impl Default for InheritedStyle {
    fn default() -> Self {
        Self {
            color: Color::BLACK,
            font_family: Arc::clone(&DEFAULT_FONT_FAMILY),
            font_size: 16.0,
            font_weight: 400,
            font_style: FontStyle::Normal,
            line_height: LineHeight::Normal,
            text_align: TextAlign::Start,
            text_indent: LengthValue::Px(0.0),
            white_space: WhiteSpace::Normal,
            letter_spacing: 0.0,
            word_spacing: 0.0,
            text_decoration: TextDecoration::NONE,
            text_transform: TextTransform::None,
            visibility: Visibility::Visible,
            list_style_type: ListStyleType::Disc,
            cursor: Cursor::Auto,
            pointer_events: PointerEvents::Auto,
            fill: Some(Color::BLACK),
            stroke: None,
            custom_props: Arc::clone(&EMPTY_CUSTOM_PROPS),
        }
    }
}

/// Box model / reset style group.
#[derive(Clone, Debug, PartialEq)]
pub struct BoxModelStyle {
    pub display: Display,
    pub position: Position,
    pub float: Float,
    pub clear: Clear,
    pub width: LengthValue,
    pub height: LengthValue,
    pub min_width: LengthValue,
    pub min_height: LengthValue,
    pub max_width: LengthValue,
    pub max_height: LengthValue,
    pub margin: EdgeLengths,
    pub padding: EdgeLengths,
    /// Used border widths in px (already zeroed where the style is `none`/`hidden`).
    pub border_width: EdgeSizes,
    pub border_style: EdgeStyles,
    pub border_color: EdgeColors,
    pub border_radius: BorderRadii,
    pub box_sizing: BoxSizing,
    pub top: LengthValue,
    pub right: LengthValue,
    pub bottom: LengthValue,
    pub left: LengthValue,
    pub overflow_x: Overflow,
    pub overflow_y: Overflow,
    /// `None` means `auto`.
    pub z_index: Option<i32>,
    pub opacity: f32,
    pub background_color: Color,
    /// Legacy raw first background-image string (`url(...)` or gradient text).
    pub background_image: Option<String>,
    /// Structured background image layers (bottom-to-top).
    pub background_layers: Vec<BackgroundImage>,
    pub background_repeat: BackgroundRepeat,
    pub background_size: BackgroundSize,
    pub background_position: BackgroundPosition,
    /// Structured CSS mask image layers (bottom-to-top).
    pub mask_layers: Vec<BackgroundImage>,
    pub mask_repeat: BackgroundRepeat,
    pub mask_size: BackgroundSize,
    pub mask_position: BackgroundPosition,
    pub vertical_align: VerticalAlign,
    pub content: Content,
    pub border_collapse: BorderCollapse,
    pub border_spacing: (f32, f32),
    pub table_layout: TableLayout,
    /// CSS `transform` function list (applied visually only).
    pub transform: Vec<TransformFunction>,
    pub transform_origin: TransformOrigin,
    /// Individual CSS `translate` property (visual-only).
    pub translate: Option<(LengthValue, LengthValue)>,
    /// Individual CSS `rotate` property in radians (visual-only).
    pub rotate: Option<f32>,
    /// Individual CSS `scale` property (visual-only).
    pub scale: Option<(f32, f32)>,
    /// CSS `container-type`.
    pub container_type: ContainerType,
    /// CSS `container-name` list.
    pub container_name: Vec<String>,
    /// Parsed `box-shadow` layers (first layer paints on top).
    pub box_shadows: Vec<BoxShadow>,
    /// Parsed `outline` properties.
    pub outline: Outline,
    /// `object-fit` for replaced content.
    pub object_fit: ObjectFit,
    /// `text-overflow` for overflowing inline content.
    pub text_overflow: TextOverflow,
    /// Parsed `aspect-ratio` as width / height (`None` for `auto`/`none`).
    pub aspect_ratio: Option<f32>,
}

impl Default for BoxModelStyle {
    fn default() -> Self {
        Self {
            display: Display::Inline,
            position: Position::Static,
            float: Float::None,
            clear: Clear::None,
            width: LengthValue::Auto,
            height: LengthValue::Auto,
            min_width: LengthValue::Auto,
            min_height: LengthValue::Auto,
            max_width: LengthValue::Auto,
            max_height: LengthValue::Auto,
            margin: EdgeLengths::zero(),
            padding: EdgeLengths::zero(),
            border_width: EdgeSizes::new(3.0, 3.0, 3.0, 3.0),
            border_style: EdgeStyles::NONE,
            border_color: EdgeColors::uniform(Color::BLACK),
            border_radius: BorderRadii::ZERO,
            box_sizing: BoxSizing::ContentBox,
            top: LengthValue::Auto,
            right: LengthValue::Auto,
            bottom: LengthValue::Auto,
            left: LengthValue::Auto,
            overflow_x: Overflow::Visible,
            overflow_y: Overflow::Visible,
            z_index: None,
            opacity: 1.0,
            background_color: Color::TRANSPARENT,
            background_image: None,
            background_layers: Vec::new(),
            background_repeat: BackgroundRepeat::Repeat,
            background_size: BackgroundSize::Auto,
            background_position: BackgroundPosition::default(),
            mask_layers: Vec::new(),
            mask_repeat: BackgroundRepeat::Repeat,
            mask_size: BackgroundSize::Auto,
            mask_position: BackgroundPosition::default(),
            vertical_align: VerticalAlign::Baseline,
            content: Content::Normal,
            border_collapse: BorderCollapse::Separate,
            border_spacing: (0.0, 0.0),
            table_layout: TableLayout::Auto,
            transform: Vec::new(),
            transform_origin: TransformOrigin::default(),
            translate: None,
            rotate: None,
            scale: None,
            container_type: ContainerType::Normal,
            container_name: Vec::new(),
            box_shadows: Vec::new(),
            outline: Outline::default(),
            object_fit: ObjectFit::Fill,
            text_overflow: TextOverflow::Clip,
            aspect_ratio: None,
        }
    }
}

/// Flexbox style group.
#[derive(Clone, Debug, PartialEq)]
pub struct FlexStyle {
    pub direction: FlexDirection,
    pub wrap: FlexWrap,
    pub justify_content: JustifyContent,
    pub align_items: AlignItems,
    pub align_self: AlignSelf,
    pub align_content: AlignContent,
    pub grow: f32,
    pub shrink: f32,
    pub basis: LengthValue,
    pub order: i32,
    pub row_gap: LengthValue,
    pub column_gap: LengthValue,
}

impl Default for FlexStyle {
    fn default() -> Self {
        Self {
            direction: FlexDirection::Row,
            wrap: FlexWrap::Nowrap,
            justify_content: JustifyContent::FlexStart,
            align_items: AlignItems::Stretch,
            align_self: AlignSelf::Auto,
            align_content: AlignContent::Stretch,
            grow: 0.0,
            shrink: 1.0,
            basis: LengthValue::Auto,
            order: 0,
            row_gap: LengthValue::Px(0.0),
            column_gap: LengthValue::Px(0.0),
        }
    }
}

/// CSS Grid style group.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GridStyle {
    pub template_columns: Vec<GridTrack>,
    pub template_rows: Vec<GridTrack>,
    pub template_areas: Vec<Vec<Option<String>>>,
    pub area: Option<String>,
    pub column_start: Option<GridLine>,
    pub column_end: Option<GridLine>,
    pub row_start: Option<GridLine>,
    pub row_end: Option<GridLine>,
    pub auto_flow: GridAutoFlow,
}

static DEFAULT_INHERITED: LazyLock<Arc<InheritedStyle>> =
    LazyLock::new(|| Arc::new(InheritedStyle::default()));
static DEFAULT_BOX: LazyLock<Arc<BoxModelStyle>> = LazyLock::new(|| {
    // Finalized default: no border style means zero used border widths and
    // default (black) border colors, matching a computed default element.
    Arc::new(BoxModelStyle {
        border_width: EdgeSizes::ZERO,
        border_color: EdgeColors::uniform(Color::BLACK),
        ..BoxModelStyle::default()
    })
});
static DEFAULT_FLEX: LazyLock<Arc<FlexStyle>> = LazyLock::new(|| Arc::new(FlexStyle::default()));
static DEFAULT_GRID: LazyLock<Arc<GridStyle>> = LazyLock::new(|| Arc::new(GridStyle::default()));

/// Fully computed style for a node (or generated pseudo-element).
#[derive(Clone, Debug)]
pub struct ComputedStyle {
    pub inherited: Arc<InheritedStyle>,
    pub box_model: Arc<BoxModelStyle>,
    pub flex: Arc<FlexStyle>,
    pub grid: Arc<GridStyle>,
    /// Set when this style belongs to a `::before` / `::after` box.
    pub pseudo: Option<PseudoElement>,
}

impl Default for ComputedStyle {
    fn default() -> Self {
        Self::initial()
    }
}

/// Classification of differences between two computed styles for incremental
/// layout/paint invalidation.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum StyleDiff {
    /// Identical styles (nothing to do).
    Unchanged,
    /// Only paint-time properties changed (layout can be skipped).
    PaintOnly,
    /// Layout-affecting properties changed (full or subtree relayout required).
    LayoutAffecting,
}

/// Whether two computed styles are structurally equal, using pointer identity
/// fast paths for the shared style groups.
pub fn computed_style_eq(a: &ComputedStyle, b: &ComputedStyle) -> bool {
    a.pseudo == b.pseudo
        && (Arc::ptr_eq(&a.inherited, &b.inherited) || a.inherited == b.inherited)
        && (Arc::ptr_eq(&a.box_model, &b.box_model) || a.box_model == b.box_model)
        && (Arc::ptr_eq(&a.flex, &b.flex) || a.flex == b.flex)
        && (Arc::ptr_eq(&a.grid, &b.grid) || a.grid == b.grid)
}

/// Classification of differences between two whole style trees.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum StyleTreeDiff {
    /// No layout- or paint-affecting property changed.
    Unchanged,
    /// Only paint-time properties changed.
    PaintOnly,
    /// Layout-affecting properties (or the set of styled nodes/pseudos) changed.
    LayoutAffecting,
}

/// Classify the difference between two style trees for incremental
/// layout/paint invalidation.
pub fn diff_style_trees(old: &StyleTree, new: &StyleTree) -> StyleTreeDiff {
    diff_style_trees_with_nodes(old, new).0
}

/// Like [`diff_style_trees`], also returning the DOM nodes whose computed
/// style changed (paint-only changes only; empty for other outcomes).
pub fn diff_style_trees_with_nodes(
    old: &StyleTree,
    new: &StyleTree,
) -> (StyleTreeDiff, Vec<NodeId>) {
    if old.len() != new.len() || old.pseudo_len() != new.pseudo_len() {
        return (StyleTreeDiff::LayoutAffecting, Vec::new());
    }
    let mut result = StyleTreeDiff::Unchanged;
    let mut changed_nodes: Vec<NodeId> = Vec::new();
    let mut new_nodes = new.iter();
    for (node_a, style_a) in old.iter() {
        let Some((node_b, style_b)) = new_nodes.next() else {
            return (StyleTreeDiff::LayoutAffecting, Vec::new());
        };
        if node_a != node_b || style_a.pseudo != style_b.pseudo {
            return (StyleTreeDiff::LayoutAffecting, Vec::new());
        }
        match style_a.diff(style_b) {
            StyleDiff::Unchanged => {}
            StyleDiff::PaintOnly => {
                result = StyleTreeDiff::PaintOnly;
                changed_nodes.push(node_a);
            }
            StyleDiff::LayoutAffecting => {
                return (StyleTreeDiff::LayoutAffecting, Vec::new());
            }
        }
    }
    if new_nodes.next().is_some() {
        return (StyleTreeDiff::LayoutAffecting, Vec::new());
    }
    for ((node, pe), style_a) in old.iter_pseudo() {
        let Some(style_b) = new.get_pseudo(node, pe) else {
            return (StyleTreeDiff::LayoutAffecting, Vec::new());
        };
        if style_a.pseudo != style_b.pseudo {
            return (StyleTreeDiff::LayoutAffecting, Vec::new());
        }
        match style_a.diff(style_b) {
            StyleDiff::Unchanged => {}
            StyleDiff::PaintOnly => {
                result = StyleTreeDiff::PaintOnly;
                if !changed_nodes.contains(&node) {
                    changed_nodes.push(node);
                }
            }
            StyleDiff::LayoutAffecting => {
                return (StyleTreeDiff::LayoutAffecting, Vec::new());
            }
        }
    }
    (result, changed_nodes)
}

impl ComputedStyle {
    /// Compare two computed styles to determine whether layout must run again.
    pub fn diff(&self, other: &Self) -> StyleDiff {
        if self.pseudo == other.pseudo
            && Arc::ptr_eq(&self.inherited, &other.inherited)
            && Arc::ptr_eq(&self.box_model, &other.box_model)
            && Arc::ptr_eq(&self.flex, &other.flex)
            && Arc::ptr_eq(&self.grid, &other.grid)
        {
            return StyleDiff::Unchanged;
        }
        if self.pseudo != other.pseudo {
            return StyleDiff::LayoutAffecting;
        }
        let inh_a = &self.inherited;
        let inh_b = &other.inherited;
        let box_a = &self.box_model;
        let box_b = &other.box_model;
        let layout_changed = (!Arc::ptr_eq(&self.flex, &other.flex) && self.flex != other.flex)
            || (!Arc::ptr_eq(&self.grid, &other.grid) && self.grid != other.grid)
            || (!Arc::ptr_eq(&self.inherited, &other.inherited)
                && (inh_a.font_family != inh_b.font_family
                    || inh_a.font_size != inh_b.font_size
                    || inh_a.font_weight != inh_b.font_weight
                    || inh_a.font_style != inh_b.font_style
                    || inh_a.line_height != inh_b.line_height
                    || inh_a.text_align != inh_b.text_align
                    || inh_a.text_indent != inh_b.text_indent
                    || inh_a.white_space != inh_b.white_space
                    || inh_a.letter_spacing != inh_b.letter_spacing
                    || inh_a.word_spacing != inh_b.word_spacing
                    || inh_a.text_transform != inh_b.text_transform
                    || inh_a.list_style_type != inh_b.list_style_type))
            || (!Arc::ptr_eq(&self.box_model, &other.box_model)
                && (box_a.display != box_b.display
                    || box_a.position != box_b.position
                    || box_a.float != box_b.float
                    || box_a.clear != box_b.clear
                    || box_a.width != box_b.width
                    || box_a.height != box_b.height
                    || box_a.min_width != box_b.min_width
                    || box_a.min_height != box_b.min_height
                    || box_a.max_width != box_b.max_width
                    || box_a.max_height != box_b.max_height
                    || box_a.margin != box_b.margin
                    || box_a.padding != box_b.padding
                    || box_a.border_width != box_b.border_width
                    || box_a.box_sizing != box_b.box_sizing
                    || box_a.top != box_b.top
                    || box_a.right != box_b.right
                    || box_a.bottom != box_b.bottom
                    || box_a.left != box_b.left
                    || box_a.overflow_x != box_b.overflow_x
                    || box_a.overflow_y != box_b.overflow_y
                    || box_a.vertical_align != box_b.vertical_align
                    || box_a.content != box_b.content
                    || box_a.border_collapse != box_b.border_collapse
                    || box_a.border_spacing != box_b.border_spacing
                    || box_a.table_layout != box_b.table_layout
                    || box_a.container_type != box_b.container_type
                    || box_a.container_name != box_b.container_name
                    || box_a.object_fit != box_b.object_fit
                    || box_a.text_overflow != box_b.text_overflow
                    || box_a.aspect_ratio != box_b.aspect_ratio));
        if layout_changed {
            return StyleDiff::LayoutAffecting;
        }
        let paint_changed = (!Arc::ptr_eq(&self.inherited, &other.inherited)
            && (inh_a.color != inh_b.color
                || inh_a.text_decoration != inh_b.text_decoration
                || inh_a.visibility != inh_b.visibility
                || inh_a.cursor != inh_b.cursor
                || inh_a.pointer_events != inh_b.pointer_events
                || inh_a.fill != inh_b.fill
                || inh_a.stroke != inh_b.stroke))
            || (!Arc::ptr_eq(&self.box_model, &other.box_model)
                && (box_a.border_style != box_b.border_style
                    || box_a.border_color != box_b.border_color
                    || box_a.border_radius != box_b.border_radius
                    || box_a.z_index != box_b.z_index
                    || box_a.opacity != box_b.opacity
                    || box_a.background_color != box_b.background_color
                    || box_a.background_image != box_b.background_image
                    || box_a.background_layers != box_b.background_layers
                    || box_a.background_repeat != box_b.background_repeat
                    || box_a.background_size != box_b.background_size
                    || box_a.background_position != box_b.background_position
                    || box_a.mask_layers != box_b.mask_layers
                    || box_a.mask_repeat != box_b.mask_repeat
                    || box_a.mask_size != box_b.mask_size
                    || box_a.mask_position != box_b.mask_position
                    || box_a.transform != box_b.transform
                    || box_a.transform_origin != box_b.transform_origin
                    || box_a.translate != box_b.translate
                    || box_a.rotate != box_b.rotate
                    || box_a.scale != box_b.scale
                    || box_a.box_shadows != box_b.box_shadows
                    || box_a.outline != box_b.outline));
        if paint_changed {
            StyleDiff::PaintOnly
        } else {
            StyleDiff::Unchanged
        }
    }

    /// Initial computed style (no parent).
    pub fn initial() -> Self {
        Self {
            inherited: Arc::clone(&DEFAULT_INHERITED),
            box_model: Arc::clone(&DEFAULT_BOX),
            flex: Arc::clone(&DEFAULT_FLEX),
            grid: Arc::clone(&DEFAULT_GRID),
            pseudo: None,
        }
    }

    /// Default inherited group.
    pub fn default_inherited() -> Arc<InheritedStyle> {
        Arc::clone(&DEFAULT_INHERITED)
    }

    /// Default box model group.
    pub fn default_box() -> Arc<BoxModelStyle> {
        Arc::clone(&DEFAULT_BOX)
    }

    /// Default flex group.
    pub fn default_flex() -> Arc<FlexStyle> {
        Arc::clone(&DEFAULT_FLEX)
    }

    /// Default grid group.
    pub fn default_grid() -> Arc<GridStyle> {
        Arc::clone(&DEFAULT_GRID)
    }

    // ---- Convenience accessors ----
    pub fn display(&self) -> Display {
        self.box_model.display
    }
    pub fn position(&self) -> Position {
        self.box_model.position
    }
    pub fn float(&self) -> Float {
        self.box_model.float
    }
    pub fn clear(&self) -> Clear {
        self.box_model.clear
    }
    pub fn width(&self) -> &LengthValue {
        &self.box_model.width
    }
    pub fn height(&self) -> &LengthValue {
        &self.box_model.height
    }
    pub fn margin(&self) -> &EdgeLengths {
        &self.box_model.margin
    }
    pub fn padding(&self) -> &EdgeLengths {
        &self.box_model.padding
    }
    pub fn border_width(&self) -> EdgeSizes {
        self.box_model.border_width
    }
    pub fn border_style(&self) -> EdgeStyles {
        self.box_model.border_style
    }
    pub fn border_color(&self) -> EdgeColors {
        self.box_model.border_color
    }
    pub fn border_radius(&self) -> BorderRadii {
        self.box_model.border_radius
    }
    pub fn box_sizing(&self) -> BoxSizing {
        self.box_model.box_sizing
    }
    pub fn color(&self) -> Color {
        self.inherited.color
    }

    /// Computed CSS `fill` paint (`None` for `none`).
    pub fn fill(&self) -> Option<Color> {
        self.inherited.fill
    }

    /// Computed CSS `stroke` paint (`None` for `none`).
    pub fn stroke(&self) -> Option<Color> {
        self.inherited.stroke
    }
    pub fn font_family(&self) -> &[String] {
        &self.inherited.font_family
    }
    pub fn font_size(&self) -> f32 {
        self.inherited.font_size
    }
    pub fn font_weight(&self) -> u16 {
        self.inherited.font_weight
    }
    pub fn font_style(&self) -> FontStyle {
        self.inherited.font_style
    }
    pub fn line_height(&self) -> LineHeight {
        self.inherited.line_height
    }
    pub fn text_align(&self) -> TextAlign {
        self.inherited.text_align
    }
    pub fn text_indent(&self) -> &LengthValue {
        &self.inherited.text_indent
    }
    pub fn aspect_ratio(&self) -> Option<f32> {
        self.box_model.aspect_ratio
    }
    pub fn white_space(&self) -> WhiteSpace {
        self.inherited.white_space
    }
    pub fn text_decoration(&self) -> TextDecoration {
        self.inherited.text_decoration
    }
    pub fn visibility(&self) -> Visibility {
        self.inherited.visibility
    }
    pub fn background_color(&self) -> Color {
        self.box_model.background_color
    }
    pub fn overflow_x(&self) -> Overflow {
        self.box_model.overflow_x
    }
    pub fn overflow_y(&self) -> Overflow {
        self.box_model.overflow_y
    }
    pub fn z_index(&self) -> Option<i32> {
        self.box_model.z_index
    }
    pub fn opacity(&self) -> f32 {
        self.box_model.opacity
    }
    pub fn content(&self) -> &Content {
        &self.box_model.content
    }
    pub fn transform(&self) -> &[TransformFunction] {
        &self.box_model.transform
    }
    pub fn transform_origin(&self) -> &TransformOrigin {
        &self.box_model.transform_origin
    }
    pub fn translate(&self) -> Option<&(LengthValue, LengthValue)> {
        self.box_model.translate.as_ref()
    }
    pub fn rotate(&self) -> Option<f32> {
        self.box_model.rotate
    }
    pub fn scale(&self) -> Option<(f32, f32)> {
        self.box_model.scale
    }
    pub fn container_type(&self) -> ContainerType {
        self.box_model.container_type
    }
    pub fn container_name(&self) -> &[String] {
        &self.box_model.container_name
    }
    pub fn box_shadows(&self) -> &[BoxShadow] {
        &self.box_model.box_shadows
    }
    pub fn outline(&self) -> &Outline {
        &self.box_model.outline
    }
    pub fn object_fit(&self) -> ObjectFit {
        self.box_model.object_fit
    }
    pub fn text_overflow(&self) -> TextOverflow {
        self.box_model.text_overflow
    }
    /// Whether any transform-affecting property is set (used for stacking
    /// contexts and hit testing).
    pub fn has_transform(&self) -> bool {
        !self.box_model.transform.is_empty()
            || self.box_model.translate.is_some()
            || self.box_model.rotate.is_some()
            || self.box_model.scale.is_some()
    }
    pub fn pointer_events(&self) -> PointerEvents {
        self.inherited.pointer_events
    }
    pub fn cursor(&self) -> Cursor {
        self.inherited.cursor
    }

    /// Resolve a custom property to its substituted token text.
    pub fn custom_property(&self, name: &str) -> Option<String> {
        let raw = self.inherited.custom_props.get(name)?;
        let expanded = expand_vars(raw, &self.inherited.custom_props, &mut Vec::new(), 0)?;
        Some(crate::values::tokens_to_string(trim_ws(&expanded)))
    }
}

impl MemoryUsage for ComputedStyle {
    fn estimated_bytes(&self) -> usize {
        let mut n = std::mem::size_of::<Self>();
        n += std::mem::size_of::<InheritedStyle>()
            + std::mem::size_of::<BoxModelStyle>()
            + std::mem::size_of::<FlexStyle>()
            + std::mem::size_of::<GridStyle>();
        if !self.inherited.custom_props.is_empty() {
            n = n.saturating_add(self.inherited.custom_props.estimated_bytes());
        }
        n
    }
}

// ---------------------------------------------------------------------------
// Custom property (var()) expansion
// ---------------------------------------------------------------------------

/// Maximum nesting depth for `var()` expansion.
pub const MAX_VAR_DEPTH: u32 = 32;

/// Expand all `var(--name[, fallback])` references in a value token list.
///
/// Returns `None` when a reference is invalid (missing without fallback, cycle
/// without fallback, malformed name, or depth cap exceeded) — i.e. the
/// declaration is invalid at computed-value time.
pub fn expand_vars(
    toks: &[Token],
    custom: &CustomProps,
    stack: &mut Vec<String>,
    depth: u32,
) -> Option<Vec<Token>> {
    if depth > MAX_VAR_DEPTH {
        return None;
    }
    let mut out = Vec::with_capacity(toks.len());
    let mut i = 0;
    while i < toks.len() {
        match &toks[i] {
            Token::Function(name) if name.eq_ignore_ascii_case("var") => {
                let end = find_matching_rparen(toks, i + 1)?;
                let inner = &toks[i + 1..end];
                i = end + 1;
                let (name_toks, fallback) = split_first_comma(inner);
                let name_toks = trim_ws(name_toks);
                let var_name = match name_toks {
                    [Token::Ident(s)] if s.starts_with("--") => s.clone(),
                    _ => return None,
                };
                if stack.iter().any(|s| s == &var_name) {
                    // Cycle: fall back if provided, else invalid.
                    if !expand_fallback(fallback, custom, stack, depth, &mut out) {
                        return None;
                    }
                } else if let Some(val) = custom.get(&var_name) {
                    stack.push(var_name.clone());
                    let res = expand_vars(val, custom, stack, depth + 1);
                    stack.pop();
                    match res {
                        Some(ex) => out.extend(ex),
                        None => {
                            if !expand_fallback(fallback, custom, stack, depth, &mut out) {
                                return None;
                            }
                        }
                    }
                } else if !expand_fallback(fallback, custom, stack, depth, &mut out) {
                    return None;
                }
            }
            Token::Function(_) => {
                // Recursively expand inside other functions (e.g. calc(var(--x))).
                let end = find_matching_rparen(toks, i + 1)?;
                out.push(toks[i].clone());
                let inner = expand_vars(&toks[i + 1..end], custom, stack, depth + 1)?;
                out.extend(inner);
                out.push(Token::RParen);
                i = end + 1;
            }
            t => {
                out.push(t.clone());
                i += 1;
            }
        }
    }
    Some(out)
}

fn expand_fallback(
    fallback: Option<&[Token]>,
    custom: &CustomProps,
    stack: &mut Vec<String>,
    depth: u32,
    out: &mut Vec<Token>,
) -> bool {
    let Some(fb) = fallback else {
        return false;
    };
    match expand_vars(trim_ws(fb), custom, stack, depth + 1) {
        Some(ex) => {
            out.extend(ex);
            true
        }
        None => false,
    }
}

fn find_matching_rparen(toks: &[Token], start: usize) -> Option<usize> {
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

fn split_first_comma(toks: &[Token]) -> (&[Token], Option<&[Token]>) {
    let mut depth = 0i32;
    for (i, t) in toks.iter().enumerate() {
        match t {
            Token::Function(_) | Token::LParen | Token::LBracket | Token::LBrace => depth += 1,
            Token::RParen | Token::RBracket | Token::RBrace => depth -= 1,
            Token::Comma if depth <= 0 => return (&toks[..i], Some(&toks[i + 1..])),
            _ => {}
        }
    }
    (toks, None)
}

// ---------------------------------------------------------------------------
// Cascade priorities and rule index
// ---------------------------------------------------------------------------

const TIER_UA_NORMAL: u8 = 0;
const TIER_USER_NORMAL: u8 = 1;
const TIER_AUTHOR_NORMAL: u8 = 2;
const TIER_BLOCKER_NORMAL: u8 = 3;
const TIER_AUTHOR_IMPORTANT: u8 = 4;
const TIER_BLOCKER_IMPORTANT: u8 = 5;
const TIER_USER_IMPORTANT: u8 = 6;
const TIER_UA_IMPORTANT: u8 = 7;

/// Cascade priority: lower tuple loses, higher wins.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Priority {
    tier: u8,
    inline: u8,
    layer: i32,
    /// Tree-context order: normal declarations favor outer trees; important
    /// declarations favor inner (shadow) trees.
    context: i32,
    specificity: Specificity,
    source_order: u64,
}

fn tier_for(origin: Origin, important: bool) -> u8 {
    match (origin, important) {
        (Origin::UserAgent, false) => TIER_UA_NORMAL,
        (Origin::User, false) => TIER_USER_NORMAL,
        (Origin::Author, false) => TIER_AUTHOR_NORMAL,
        (Origin::Blocker, false) => TIER_BLOCKER_NORMAL,
        (Origin::Author, true) => TIER_AUTHOR_IMPORTANT,
        (Origin::Blocker, true) => TIER_BLOCKER_IMPORTANT,
        (Origin::User, true) => TIER_USER_IMPORTANT,
        (Origin::UserAgent, true) => TIER_UA_IMPORTANT,
    }
}

/// Borrowed-or-owned declaration token slice used during cascade resolution.
///
/// Matched stylesheet declarations borrow directly from `sheets` with zero
/// `Vec<Token>` clones; only inline styles and presentational hints own tokens.
type DeclTokens<'a> = std::borrow::Cow<'a, [Token]>;
type PropName<'a> = std::borrow::Cow<'a, str>;

type Decl<'a> = (Priority, DeclTokens<'a>, Option<&'a str>);

/// Per-property cascade candidates sorted from highest to lowest priority.
///
/// The winning declaration is stored inline; only properties with multiple
/// competing declarations touch the heap. Keeping all candidates (not just the
/// raw-priority winner) lets the style resolver fall back to an earlier valid
/// declaration when a higher-priority declaration is syntactically invalid for
/// the property, as CSS requires parse-time invalid declarations to be ignored
/// before the cascade.
#[derive(Clone, Debug, Default)]
struct DeclList<'a> {
    first: Option<Decl<'a>>,
    rest: Vec<Decl<'a>>,
}

impl<'a> DeclList<'a> {
    fn first(&self) -> Option<&Decl<'a>> {
        self.first.as_ref()
    }

    fn iter(&self) -> impl Iterator<Item = &Decl<'a>> {
        self.first.iter().chain(self.rest.iter())
    }

    fn insert(&mut self, priority: Priority, value: DeclTokens<'a>, source_base: Option<&'a str>) {
        // A later declaration at the exact same priority replaces the earlier one.
        if self.first.as_ref().is_some_and(|entry| entry.0 == priority) {
            self.first = None;
        }
        self.rest.retain(|entry| entry.0 != priority);
        let decl = (priority, value, source_base);
        let Some(first) = self.first.take() else {
            self.first = Some(decl);
            return;
        };
        if priority > first.0 {
            self.rest.insert(0, first);
            self.first = Some(decl);
        } else {
            self.first = Some(first);
            let pos = self
                .rest
                .iter()
                .position(|entry| priority > entry.0)
                .unwrap_or(self.rest.len());
            self.rest.insert(pos, decl);
        }
    }
}

type PropMap<'a> = FxHashMap<PropName<'a>, DeclList<'a>>;

fn tokens_have_var(toks: &[Token]) -> bool {
    toks.iter()
        .any(|t| matches!(t, Token::Function(name) if name.eq_ignore_ascii_case("var")))
}

#[derive(Clone, Copy, Debug)]
struct Candidate {
    sheet: usize,
    rule: usize,
    selector: usize,
    pseudo: Option<PseudoElement>,
    id: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum RuleBucketKey {
    Id(String),
    Class(String),
    Tag(String),
    Attr(String),
    Root,
    Hover,
    Focus,
    Slotted,
    Universal,
}

fn compound_bucket_keys(
    compound: &CompoundSelector,
    out: &mut Vec<RuleBucketKey>,
    depth: u32,
) -> bool {
    if depth > 16 {
        return false;
    }
    if let Some(id) = &compound.id {
        out.push(RuleBucketKey::Id(id.clone()));
        return true;
    }
    if let Some(class) = compound.classes.first() {
        out.push(RuleBucketKey::Class(class.clone()));
        return true;
    }
    if let Some(TypeSelector::Tag(tag)) = &compound.type_selector {
        out.push(RuleBucketKey::Tag(tag.to_ascii_lowercase()));
        return true;
    }
    if let Some(attr) = compound.attrs.first() {
        out.push(RuleBucketKey::Attr(attr.name.to_ascii_lowercase()));
        return true;
    }
    for pseudo in &compound.pseudos {
        match pseudo {
            PseudoClass::Root => {
                out.push(RuleBucketKey::Root);
                return true;
            }
            PseudoClass::Hover => {
                out.push(RuleBucketKey::Hover);
                return true;
            }
            PseudoClass::Focus | PseudoClass::FocusVisible => {
                out.push(RuleBucketKey::Focus);
                return true;
            }
            PseudoClass::Is(list) | PseudoClass::Where(list) => {
                let mut inner_keys = Vec::new();
                let mut narrow = !list.selectors.is_empty();
                for selector in &list.selectors {
                    let Some(last) = selector.compounds.last() else {
                        narrow = false;
                        break;
                    };
                    let mut keys = Vec::new();
                    if !compound_bucket_keys(last, &mut keys, depth + 1) {
                        narrow = false;
                        break;
                    }
                    inner_keys.extend(keys);
                }
                if narrow && !inner_keys.is_empty() {
                    out.extend(inner_keys);
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

fn selector_bucket_keys(selector: &ComplexSelector) -> Vec<RuleBucketKey> {
    if selector.slotted.is_some() {
        return vec![RuleBucketKey::Slotted];
    }
    let mut keys = Vec::new();
    if let Some(last) = selector.compounds.last() {
        if !compound_bucket_keys(last, &mut keys, 0) {
            keys.push(RuleBucketKey::Universal);
        }
    } else {
        keys.push(RuleBucketKey::Universal);
    }
    keys.sort();
    keys.dedup();
    keys
}

/// Rules bucketed by their rightmost key for fast candidate lookup.
struct RuleIndex {
    id_map: FxHashMap<String, Vec<Candidate>>,
    class_map: FxHashMap<String, Vec<Candidate>>,
    tag_map: FxHashMap<String, Vec<Candidate>>,
    attr_map: FxHashMap<String, Vec<Candidate>>,
    root_map: Vec<Candidate>,
    hover_map: Vec<Candidate>,
    focus_map: Vec<Candidate>,
    slotted_map: Vec<Candidate>,
    universal: Vec<Candidate>,
    layer_ranks: FxHashMap<String, usize>,
}

impl RuleIndex {
    fn new(sheets: &[StyleSheet]) -> Self {
        let mut layer_ranks = FxHashMap::default();
        for sheet in sheets {
            for layer in &sheet.layer_order {
                if !layer_ranks.contains_key(layer) {
                    let rank = layer_ranks.len();
                    layer_ranks.insert(layer.clone(), rank);
                }
            }
        }
        let mut idx = Self {
            id_map: FxHashMap::default(),
            class_map: FxHashMap::default(),
            tag_map: FxHashMap::default(),
            attr_map: FxHashMap::default(),
            root_map: Vec::new(),
            hover_map: Vec::new(),
            focus_map: Vec::new(),
            slotted_map: Vec::new(),
            universal: Vec::new(),
            layer_ranks,
        };
        let mut next_id = 0u32;
        for (sheet_idx, sheet) in sheets.iter().enumerate() {
            for (rule_idx, rule) in sheet.rules.iter().enumerate() {
                for (sel_idx, sel) in rule.selectors.selectors.iter().enumerate() {
                    let cand = Candidate {
                        sheet: sheet_idx,
                        rule: rule_idx,
                        selector: sel_idx,
                        pseudo: sel.pseudo_element,
                        id: next_id,
                    };
                    next_id = next_id.wrapping_add(1);
                    for key in selector_bucket_keys(sel) {
                        match key {
                            RuleBucketKey::Id(id) => idx.id_map.entry(id).or_default().push(cand),
                            RuleBucketKey::Class(c) => {
                                idx.class_map.entry(c).or_default().push(cand)
                            }
                            RuleBucketKey::Tag(t) => idx.tag_map.entry(t).or_default().push(cand),
                            RuleBucketKey::Attr(a) => idx.attr_map.entry(a).or_default().push(cand),
                            RuleBucketKey::Root => idx.root_map.push(cand),
                            RuleBucketKey::Hover => idx.hover_map.push(cand),
                            RuleBucketKey::Focus => idx.focus_map.push(cand),
                            RuleBucketKey::Slotted => idx.slotted_map.push(cand),
                            RuleBucketKey::Universal => idx.universal.push(cand),
                        }
                    }
                }
            }
        }
        idx
    }

    fn layer_priority(&self, layer: Option<&str>, important: bool) -> i32 {
        let n = self.layer_ranks.len() as i32;
        match layer {
            None => {
                if important {
                    0
                } else {
                    n.max(0) + 1
                }
            }
            Some(name) => {
                let rank = self.layer_ranks.get(name).copied().unwrap_or(n as usize) as i32;
                if important { n - rank } else { rank }
            }
        }
    }
}

/// Compiled, reusable index over a document's stylesheets.
///
/// Caches the selector buckets, `@property` registrations, and cheap
/// dependency metadata so hover recomputation can skip work or avoid
/// rebuilding the index.
pub struct StyleIndex {
    index: RuleIndex,
    uses_hover: bool,
    uses_has: bool,
    uses_container: bool,
    registrations: Vec<PropertyRegistration>,
}

impl StyleIndex {
    pub fn new(sheets: &[StyleSheet]) -> Self {
        let index = RuleIndex::new(sheets);
        let mut uses_hover = false;
        let mut uses_has = false;
        let mut uses_container = false;
        let mut registrations = Vec::new();
        for sheet in sheets {
            registrations.extend(sheet.properties.iter().cloned());
            for rule in &sheet.rules {
                if !rule.container_queries.is_empty() {
                    uses_container = true;
                }
                for selector in &rule.selectors.selectors {
                    uses_hover |= complex_selector_uses_hover(selector);
                    uses_has |= complex_selector_uses_has(selector);
                }
            }
        }
        Self {
            index,
            uses_hover,
            uses_has,
            uses_container,
            registrations,
        }
    }

    /// Whether any selector depends on `:hover`.
    pub fn uses_hover(&self) -> bool {
        self.uses_hover
    }

    /// Whether any selector contains `:has()`.
    pub fn uses_has(&self) -> bool {
        self.uses_has
    }

    /// Whether any rule is wrapped in `@container`.
    pub fn uses_container(&self) -> bool {
        self.uses_container
    }

    fn registrations(&self) -> &[PropertyRegistration] {
        &self.registrations
    }
}

fn insert_decl<'a>(
    map: &mut PropMap<'a>,
    name: PropName<'a>,
    priority: Priority,
    value: DeclTokens<'a>,
    source_base: Option<&'a str>,
) {
    map.entry(name)
        .or_default()
        .insert(priority, value, source_base);
}

#[allow(clippy::too_many_arguments)]
fn shadow_scope_depth(dom: &DomTree, scope: Option<NodeId>) -> i32 {
    let mut depth = 0i32;
    let mut cur = scope;
    let mut guard = 0usize;
    while let Some(root) = cur {
        if !dom.is_shadow_root(root) || guard > 1024 {
            break;
        }
        depth += 1;
        guard += 1;
        cur = dom
            .shadow_host(root)
            .and_then(|host| dom.tree_root(host))
            .filter(|root| dom.is_shadow_root(*root));
    }
    depth
}

fn applicable_scopes(dom: &DomTree, node: NodeId) -> Vec<Option<NodeId>> {
    let mut out = Vec::new();
    let own = dom.tree_root(node).filter(|root| dom.is_shadow_root(*root));
    out.push(own);
    if let Some(root) = dom.shadow_root(node)
        && !out.contains(&Some(root))
    {
        out.push(Some(root));
    }
    if let Some(slot) = dom.assigned_slot(node)
        && let Some(root) = dom.tree_root(slot).filter(|root| dom.is_shadow_root(*root))
        && !out.contains(&Some(root))
    {
        out.push(Some(root));
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn cascade_element<'a>(
    dom: &DomTree,
    node: NodeId,
    sheets: &'a [StyleSheet],
    index: &'a RuleIndex,
    media_active: &[Vec<bool>],
    media: &MediaContext,
    containers: &[ContainerInfo],
    match_state: &mut MatchState,
    candidates_buf: &mut Vec<&'a Candidate>,
    prop_map: &mut PropMap<'a>,
    pseudo_maps: &mut FxHashMap<PseudoElement, PropMap<'a>>,
) {
    prop_map.clear();
    for map in pseudo_maps.values_mut() {
        map.clear();
    }

    let Some(elem) = dom.element_data(node) else {
        return;
    };
    let node_flags = dom.flags(node).unwrap_or_default();
    let has_shadow = dom.has_shadow_roots();
    let (scopes, node_scope, node_depth) = if has_shadow {
        let scopes = applicable_scopes(dom, node);
        let node_scope = dom.tree_root(node).filter(|root| dom.is_shadow_root(*root));
        let node_depth = shadow_scope_depth(dom, node_scope);
        (scopes, node_scope, node_depth)
    } else {
        (Vec::new(), None, 0)
    };
    let _ = node_scope;

    // Collect candidate references from buckets into the reusable scratch buffer.
    candidates_buf.clear();
    if let Some(id_atom) = elem.id {
        let id = dom.resolve(id_atom);
        if let Some(list) = index.id_map.get(id) {
            candidates_buf.extend(list.iter());
        }
    }
    for cls_atom in &elem.classes {
        let cls = dom.resolve(*cls_atom);
        if let Some(list) = index.class_map.get(cls) {
            candidates_buf.extend(list.iter());
        }
    }
    if let Some(tag) = dom.tag_name(node) {
        if tag.bytes().any(|b| b.is_ascii_uppercase()) {
            let lower = tag.to_ascii_lowercase();
            if let Some(list) = index.tag_map.get(lower.as_str()) {
                candidates_buf.extend(list.iter());
            }
        } else if let Some(list) = index.tag_map.get(tag) {
            candidates_buf.extend(list.iter());
        }
    }
    for attr in &elem.attrs {
        let name = dom.resolve(attr.name);
        if let Some(list) = index.attr_map.get(name) {
            candidates_buf.extend(list.iter());
        } else if name.bytes().any(|b| b.is_ascii_uppercase()) {
            let lower = name.to_ascii_lowercase();
            if let Some(list) = index.attr_map.get(lower.as_str()) {
                candidates_buf.extend(list.iter());
            }
        }
    }
    if dom.parent(node).is_none_or(|p| !dom.is_element(p)) {
        candidates_buf.extend(index.root_map.iter());
    }
    if !index.hover_map.is_empty() && node_flags.hovered() {
        candidates_buf.extend(index.hover_map.iter());
    }
    if !index.focus_map.is_empty() && node_flags.focused() {
        candidates_buf.extend(index.focus_map.iter());
    }
    if has_shadow && !index.slotted_map.is_empty() && dom.assigned_slot(node).is_some() {
        candidates_buf.extend(index.slotted_map.iter());
    }
    candidates_buf.extend(index.universal.iter());
    candidates_buf.sort_unstable_by_key(|cand| cand.id);
    candidates_buf.dedup_by_key(|cand| cand.id);

    for &cand in candidates_buf.iter() {
        let sheet = &sheets[cand.sheet];
        if has_shadow {
            if !scopes.contains(&sheet.scope) {
                continue;
            }
        } else if sheet.scope.is_some() {
            continue;
        }
        let rule: &StyleRule = &sheet.rules[cand.rule];
        if !media_active[cand.sheet][cand.rule] {
            continue;
        }
        if !rule.container_queries.is_empty()
            && !rule
                .container_queries
                .iter()
                .all(|query| container_query_matches(query, containers, media))
        {
            continue;
        }
        let Some(sel): Option<&ComplexSelector> = rule.selectors.selectors.get(cand.selector)
        else {
            continue;
        };
        match_state.scope = sheet.scope;
        let matched = if sel.slotted.is_some() {
            matches_complex_slotted_state(dom, node, sel, match_state)
        } else if cand.pseudo.is_some() {
            matches_complex_ignoring_pseudo_element_state(dom, node, sel, match_state)
        } else {
            matches_complex_state(dom, node, sel, match_state)
        };
        if !matched {
            continue;
        }
        let scope_depth = if has_shadow {
            shadow_scope_depth(dom, sheet.scope)
        } else {
            0
        };
        let base_order = cand.sheet as u64 * (MAX_RULES as u64 + 1) + rule.source_order as u64;
        for (decl_idx, decl) in rule.declarations.iter().enumerate() {
            let tier = tier_for(rule.origin, decl.important);
            let layer = index.layer_priority(rule.layer.as_deref(), decl.important);
            let priority = Priority {
                tier,
                inline: 0,
                layer,
                context: if decl.important {
                    scope_depth
                } else {
                    -scope_depth
                },
                specificity: sel.specificity,
                source_order: (base_order << 16) | (decl_idx as u64 & 0xFFFF),
            };
            let source_base = sheet.base_url.as_deref();
            match cand.pseudo {
                None => insert_decl(
                    prop_map,
                    std::borrow::Cow::Borrowed(decl.name.as_str()),
                    priority,
                    std::borrow::Cow::Borrowed(decl.value.as_slice()),
                    source_base,
                ),
                Some(pe) => insert_decl(
                    pseudo_maps.entry(pe).or_default(),
                    std::borrow::Cow::Borrowed(decl.name.as_str()),
                    priority,
                    std::borrow::Cow::Borrowed(decl.value.as_slice()),
                    source_base,
                ),
            }
        }
    }

    // Presentational HTML attributes: author normal, specificity 0, below all
    // author rules (layered or not).
    let hints = crate::properties::presentational_hints(dom, node);
    for (i, decl) in hints.into_iter().enumerate() {
        let priority = Priority {
            tier: TIER_AUTHOR_NORMAL,
            inline: 0,
            layer: -1,
            context: -node_depth,
            specificity: Specificity::ZERO,
            source_order: i as u64 & 0xFFFF,
        };
        insert_decl(
            prop_map,
            std::borrow::Cow::Owned(decl.name),
            priority,
            std::borrow::Cow::Owned(decl.value),
            None,
        );
    }

    // Inline `style=""` attribute: author origin, beats all stylesheet normal
    // and important rules of the same origin via the `inline` flag.
    if let Some(style) = elem.inline_style() {
        let toks = crate::tokenizer::tokenize(style);
        let decls = crate::parser::parse_declaration_list(&toks);
        let base = sheets.len() as u64 * (MAX_RULES as u64 + 1) + 1_000_000;
        for (i, decl) in decls.into_iter().enumerate() {
            let tier = tier_for(Origin::Author, decl.important);
            let priority = Priority {
                tier,
                inline: 1,
                layer: 0,
                context: if decl.important {
                    node_depth
                } else {
                    -node_depth
                },
                specificity: Specificity::ZERO,
                source_order: (base << 16) | (i as u64 & 0xFFFF),
            };
            insert_decl(
                prop_map,
                std::borrow::Cow::Owned(decl.name),
                priority,
                std::borrow::Cow::Owned(decl.value),
                None,
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Computed style construction
// ---------------------------------------------------------------------------

struct ComputeEnv<'a> {
    parent: Option<&'a ComputedStyle>,
    root_font_size: f32,
    is_root: bool,
    viewport_width: f32,
    viewport_height: f32,
    container_width: f32,
    container_height: f32,
}

#[derive(Clone, Debug)]
struct ContainerInfo {
    container_type: ContainerType,
    names: Vec<String>,
    size: Option<ContainerSize>,
}

fn container_query_matches(
    query: &crate::media::ContainerQuery,
    containers: &[ContainerInfo],
    media: &MediaContext,
) -> bool {
    let Some(info) = containers.iter().find(|info| {
        query
            .name
            .as_ref()
            .is_none_or(|name| info.names.iter().any(|candidate| candidate == name))
    }) else {
        return false;
    };
    let width = info
        .size
        .map(|size| size.width)
        .filter(|width| width.is_finite() && *width >= 0.0)
        .unwrap_or(media.viewport_width);
    let height = match info.container_type {
        ContainerType::Size => Some(
            info.size
                .and_then(|size| size.height)
                .filter(|height| height.is_finite() && *height >= 0.0)
                .unwrap_or(media.viewport_height),
        ),
        ContainerType::Normal | ContainerType::InlineSize => None,
    };
    query.matches(width, height, media)
}

fn container_dimensions(containers: &[ContainerInfo], media: &MediaContext) -> (f32, f32) {
    match containers.first() {
        Some(info) => {
            let width = info
                .size
                .map(|size| size.width)
                .filter(|width| width.is_finite() && *width >= 0.0)
                .unwrap_or(media.viewport_width);
            let height = match info.container_type {
                ContainerType::Size => info
                    .size
                    .and_then(|size| size.height)
                    .filter(|height| height.is_finite() && *height >= 0.0)
                    .unwrap_or(media.viewport_height),
                ContainerType::Normal | ContainerType::InlineSize => media.viewport_height,
            };
            (width, height)
        }
        None => (media.viewport_width, media.viewport_height),
    }
}

/// Effective `@property` registrations for a style computation.
#[derive(Clone, Debug, Default)]
pub struct PropertyRegistry {
    entries: FxHashMap<String, PropertyRegistration>,
}

impl PropertyRegistry {
    /// Collect matching registrations from `sheets` in cascade order (later
    /// registrations win).
    pub fn from_sheets(sheets: &[StyleSheet], media: &MediaContext) -> Self {
        let registrations: Vec<PropertyRegistration> = sheets
            .iter()
            .flat_map(|sheet| sheet.properties.iter().cloned())
            .collect();
        Self::from_registrations(&registrations, media)
    }

    /// Collect matching registrations from a pre-collected ordered list.
    pub fn from_registrations(
        registrations: &[PropertyRegistration],
        media: &MediaContext,
    ) -> Self {
        let mut registry = Self::default();
        for registration in registrations {
            if registration
                .media
                .as_ref()
                .is_none_or(|query| query.matches(media))
            {
                registry
                    .entries
                    .insert(registration.name.clone(), registration.clone());
            }
        }
        registry
    }

    /// Look up a registered custom property.
    pub fn get(&self, name: &str) -> Option<&PropertyRegistration> {
        self.entries.get(name)
    }

    /// Iterate registered properties.
    pub fn iter(&self) -> impl Iterator<Item = &PropertyRegistration> {
        self.entries.values()
    }

    /// Number of active registrations.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether there are no active registrations.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CustomWide {
    Initial,
    Inherit,
    Unset,
}

fn custom_wide(raw: &[Token]) -> Option<CustomWide> {
    let [Token::Ident(s)] = trim_ws(raw) else {
        return None;
    };
    match ascii_lower_cow(s).as_ref() {
        "initial" => Some(CustomWide::Initial),
        "inherit" => Some(CustomWide::Inherit),
        "unset" | "revert" => Some(CustomWide::Unset),
        _ => None,
    }
}

fn record_custom_change(
    current: &CustomProps,
    changes: &mut Vec<(String, Option<Vec<Token>>)>,
    name: &str,
    desired: Option<&[Token]>,
) {
    let existing = current.get(name);
    let same = match (existing, desired) {
        (None, None) => true,
        (Some(a), Some(b)) => trim_ws(a) == trim_ws(b),
        _ => false,
    };
    if !same {
        changes.push((
            name.to_string(),
            desired.map(|value| trim_ws(value).to_vec()),
        ));
    }
}

fn compute_style_from_decls<'a>(
    prop_map: &'a PropMap<'a>,
    env: &ComputeEnv<'_>,
    registrations: &PropertyRegistry,
    pseudo: Option<PseudoElement>,
) -> ComputedStyle {
    let mut inherited: InheritedStyle = match env.parent {
        Some(p) => (*p.inherited).clone(),
        None => InheritedStyle::default(),
    };
    let mut box_model = BoxModelStyle::default();
    let mut flex = FlexStyle::default();
    let mut grid = GridStyle::default();

    // --- Custom properties (copy-on-write) ---
    // Registered properties contribute initial values and, when
    // `inherits:false`, reset to their initial value on every element unless
    // explicitly declared. Unregistered properties retain normal inheritance.
    let custom_decls: Vec<(&str, &[Token])> = prop_map
        .iter()
        .filter(|(name, _)| name.starts_with("--"))
        .filter_map(|(name, entries)| {
            entries
                .first()
                .map(|(_, raw, _)| (name.as_ref(), raw.as_ref()))
        })
        .collect();
    if !custom_decls.is_empty() || !registrations.is_empty() {
        let mut changes: Vec<(String, Option<Vec<Token>>)> = Vec::new();
        for registration in registrations.iter() {
            let name = registration.name.as_str();
            let current = inherited.custom_props.get(name);
            let desired: Option<&[Token]> =
                match prop_map.get(name).and_then(|entries| entries.first()) {
                    Some((_, raw, _)) => match custom_wide(raw) {
                        Some(CustomWide::Initial) => Some(&registration.initial_value),
                        Some(CustomWide::Inherit) => current.or(Some(&registration.initial_value)),
                        Some(CustomWide::Unset) => {
                            if registration.inherits {
                                current.or(Some(&registration.initial_value))
                            } else {
                                Some(&registration.initial_value)
                            }
                        }
                        None => Some(trim_ws(raw)),
                    },
                    None => {
                        if registration.inherits {
                            current.or(Some(&registration.initial_value))
                        } else {
                            Some(&registration.initial_value)
                        }
                    }
                };
            record_custom_change(&inherited.custom_props, &mut changes, name, desired);
        }
        for (name, raw) in custom_decls {
            if registrations.get(name).is_some() {
                continue;
            }
            match custom_wide(raw) {
                Some(CustomWide::Initial) => {
                    record_custom_change(&inherited.custom_props, &mut changes, name, None)
                }
                Some(CustomWide::Inherit) | Some(CustomWide::Unset) => {
                    // Unregistered custom properties inherit; the inherited map
                    // already contains the effective value.
                }
                None => {
                    record_custom_change(&inherited.custom_props, &mut changes, name, Some(raw))
                }
            }
        }
        if !changes.is_empty() {
            let mut overrides: FxHashMap<String, Option<Vec<Token>>> = FxHashMap::default();
            for (name, value) in changes {
                overrides.insert(name, value);
            }
            inherited.custom_props = Arc::new(CustomProps::new(
                Some(Arc::clone(&inherited.custom_props)),
                overrides,
            ));
        }
    }

    // Expand var() only when a declaration actually contains `var(...)`.
    // Keep priorities so shorthands/longhands apply in cascade order.
    type ResolvedDecl<'b> = (
        Priority,
        &'b str,
        std::borrow::Cow<'b, [Token]>,
        Option<&'b str>,
    );
    let mut resolved: Vec<ResolvedDecl<'_>> = Vec::with_capacity(prop_map.len());
    for (name, entries) in prop_map {
        if name.starts_with("--") {
            continue;
        }
        for (priority, raw, base) in entries.iter() {
            let raw = trim_ws(raw.as_ref());
            if raw.is_empty() {
                continue;
            }
            if !tokens_have_var(raw) {
                resolved.push((
                    *priority,
                    name.as_ref(),
                    std::borrow::Cow::Borrowed(raw),
                    *base,
                ));
                continue;
            }
            // CSS-wide keywords must be preserved for property handling.
            if matches!(raw, [Token::Ident(s)] if matches!(ascii_lower_cow(s).as_ref(), "inherit" | "initial" | "unset" | "revert"))
            {
                resolved.push((
                    *priority,
                    name.as_ref(),
                    std::borrow::Cow::Borrowed(raw),
                    *base,
                ));
                continue;
            }
            match expand_vars(raw, inherited.custom_props.as_ref(), &mut Vec::new(), 0) {
                Some(v) => {
                    let trimmed = trim_ws(&v);
                    if !trimmed.is_empty() {
                        let owned = if trimmed.len() == v.len() {
                            v
                        } else {
                            trimmed.to_vec()
                        };
                        resolved.push((
                            *priority,
                            name.as_ref(),
                            std::borrow::Cow::Owned(owned),
                            *base,
                        ));
                    }
                }
                None => {
                    // Invalid at computed-value time: this winning declaration
                    // makes the property unset rather than falling back to a
                    // lower-priority declaration. Entries are ordered highest
                    // priority first, so stop examining this property.
                    break;
                }
            }
        }
    }
    resolved.sort_by_key(|a| a.0);

    let parent_font_size = env.parent.map(|p| p.inherited.font_size).unwrap_or(16.0);
    let parent_color = env
        .parent
        .map(|p| p.inherited.color)
        .unwrap_or(Color::BLACK);
    let rem_base = if env.is_root {
        16.0
    } else {
        env.root_font_size
    };

    // --- Pass 1: color, font-size and the `font` shorthand ---
    let parent_line_height = env
        .parent
        .map(|p| resolved_line_height(p.inherited.font_size, p.inherited.line_height))
        .unwrap_or(parent_font_size * 1.2);
    let font_ctx = ResolveContext {
        font_size: parent_font_size,
        root_font_size: rem_base,
        viewport_width: env.viewport_width,
        viewport_height: env.viewport_height,
        line_height: parent_line_height,
        container_width: env.container_width,
        container_height: env.container_height,
    };
    for (_prio, name, value, _base) in &resolved {
        match *name {
            "color" => {
                let wide = crate::properties::wide_keyword(value);
                match wide {
                    Some(crate::properties::Wide::Initial) => inherited.color = Color::BLACK,
                    Some(crate::properties::Wide::Inherit)
                    | Some(crate::properties::Wide::Unset) => inherited.color = parent_color,
                    None => {
                        if let Some(c) = crate::properties::parse_color_value(value, parent_color) {
                            inherited.color = c;
                        }
                    }
                }
            }
            "font-size" => {
                let wide = crate::properties::wide_keyword(value.as_ref());
                match wide {
                    Some(crate::properties::Wide::Initial) => inherited.font_size = 16.0,
                    Some(crate::properties::Wide::Inherit)
                    | Some(crate::properties::Wide::Unset) => {
                        inherited.font_size = parent_font_size;
                    }
                    None => {
                        if let Some(sz) =
                            crate::properties::parse_font_size(value.as_ref(), &font_ctx)
                        {
                            inherited.font_size = sz;
                        }
                    }
                }
            }
            "font" => {
                let wide = crate::properties::wide_keyword(value.as_ref());
                match wide {
                    Some(crate::properties::Wide::Initial) => {
                        crate::properties::reset_inherited(&mut inherited, "font");
                    }
                    Some(crate::properties::Wide::Inherit)
                    | Some(crate::properties::Wide::Unset) => {
                        crate::properties::inherit_inherited(&mut inherited, "font", env.parent);
                    }
                    None => {
                        crate::properties::apply_font_shorthand(
                            value.as_ref(),
                            &mut inherited,
                            env.parent,
                            &font_ctx,
                        );
                    }
                }
            }
            _ => {}
        }
    }

    let ctx = ResolveContext {
        font_size: inherited.font_size,
        root_font_size: if env.is_root {
            inherited.font_size
        } else {
            env.root_font_size
        },
        viewport_width: env.viewport_width,
        viewport_height: env.viewport_height,
        line_height: resolved_line_height(inherited.font_size, inherited.line_height),
        container_width: env.container_width,
        container_height: env.container_height,
    };
    let current_color = inherited.color;
    // Initial border-color is currentColor.
    box_model.border_color = EdgeColors::uniform(current_color);

    // --- Pass 2: all remaining properties ---
    for (_prio, name, value, base) in &resolved {
        if *name == "color" || *name == "font-size" || *name == "font" || name.starts_with("--") {
            continue;
        }
        let wide = crate::properties::wide_keyword(value.as_ref());
        crate::properties::apply_property(
            name,
            value.as_ref(),
            wide,
            &mut inherited,
            &mut box_model,
            &mut flex,
            &mut grid,
            env.parent,
            &ctx,
            current_color,
            base.as_deref(),
        );
    }

    // Finalize borders: styles none/hidden yield zero used width; normalize
    // unused edge colors to black so default boxes share a single Arc.
    let mut bw = box_model.border_width;
    let mut bc = box_model.border_color;
    if matches!(
        box_model.border_style.top,
        BorderStyle::None | BorderStyle::Hidden
    ) {
        bw.top = 0.0;
        bc.top = Color::BLACK;
    }
    if matches!(
        box_model.border_style.right,
        BorderStyle::None | BorderStyle::Hidden
    ) {
        bw.right = 0.0;
        bc.right = Color::BLACK;
    }
    if matches!(
        box_model.border_style.bottom,
        BorderStyle::None | BorderStyle::Hidden
    ) {
        bw.bottom = 0.0;
        bc.bottom = Color::BLACK;
    }
    if matches!(
        box_model.border_style.left,
        BorderStyle::None | BorderStyle::Hidden
    ) {
        bw.left = 0.0;
        bc.left = Color::BLACK;
    }
    box_model.border_width = bw;
    box_model.border_color = bc;

    // Share arcs when equal to defaults or parent.
    let inherited_arc = if let Some(p) = env.parent {
        if inherited == *p.inherited {
            Arc::clone(&p.inherited)
        } else if inherited == **DEFAULT_INHERITED {
            Arc::clone(&DEFAULT_INHERITED)
        } else {
            Arc::new(inherited)
        }
    } else if inherited == **DEFAULT_INHERITED {
        Arc::clone(&DEFAULT_INHERITED)
    } else {
        Arc::new(inherited)
    };
    let box_arc = if box_model == **DEFAULT_BOX {
        Arc::clone(&DEFAULT_BOX)
    } else {
        Arc::new(box_model)
    };
    let flex_arc = if flex == **DEFAULT_FLEX {
        Arc::clone(&DEFAULT_FLEX)
    } else {
        Arc::new(flex)
    };
    let grid_arc = if grid == **DEFAULT_GRID {
        Arc::clone(&DEFAULT_GRID)
    } else {
        Arc::new(grid)
    };
    ComputedStyle {
        inherited: inherited_arc,
        box_model: box_arc,
        flex: flex_arc,
        grid: grid_arc,
        pseudo,
    }
}

/// Computed style table for a document.
#[derive(Clone, Debug, Default)]
pub struct StyleTree {
    styles: Vec<Option<Arc<ComputedStyle>>>,
    pseudo_styles: FxHashMap<(NodeId, PseudoElement), Arc<ComputedStyle>>,
}

impl StyleTree {
    /// Create an empty style tree sized for `node_count` nodes.
    pub fn with_capacity(node_count: usize) -> Self {
        Self {
            styles: vec![None; node_count],
            pseudo_styles: FxHashMap::default(),
        }
    }

    /// Style for `node`, if computed.
    pub fn get(&self, node: NodeId) -> Option<&Arc<ComputedStyle>> {
        self.styles.get(node.index()).and_then(|s| s.as_ref())
    }

    /// Style for a generated pseudo-element box of `node`.
    pub fn get_pseudo(&self, node: NodeId, pe: PseudoElement) -> Option<&Arc<ComputedStyle>> {
        self.pseudo_styles.get(&(node, pe))
    }

    /// Style for `node` or the shared initial style as a fallback.
    pub fn style_for(&self, node: NodeId) -> Arc<ComputedStyle> {
        static INITIAL_STYLE: LazyLock<Arc<ComputedStyle>> =
            LazyLock::new(|| Arc::new(ComputedStyle::initial()));
        match self.get(node) {
            Some(s) => Arc::clone(s),
            None => Arc::clone(&INITIAL_STYLE),
        }
    }

    /// Number of element styles stored.
    pub fn len(&self) -> usize {
        self.styles.iter().filter(|s| s.is_some()).count()
    }

    /// Whether no styles are stored.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Number of pseudo-element styles stored.
    pub fn pseudo_len(&self) -> usize {
        self.pseudo_styles.len()
    }

    /// Iterate `(NodeId, style)` for all computed element styles.
    pub fn iter(&self) -> impl Iterator<Item = (NodeId, &Arc<ComputedStyle>)> {
        self.styles
            .iter()
            .enumerate()
            .filter_map(|(i, s)| s.as_ref().map(|s| (NodeId(i as u32), s)))
    }

    /// Iterate all pseudo-element styles.
    pub fn iter_pseudo(
        &self,
    ) -> impl Iterator<Item = ((NodeId, PseudoElement), &Arc<ComputedStyle>)> {
        self.pseudo_styles.iter().map(|(k, v)| (*k, v))
    }

    fn set(&mut self, node: NodeId, style: Arc<ComputedStyle>) {
        let idx = node.index();
        if idx >= self.styles.len() {
            self.styles.resize(idx + 1, None);
        }
        self.styles[idx] = Some(style);
    }

    fn set_pseudo(&mut self, node: NodeId, pe: PseudoElement, style: Arc<ComputedStyle>) {
        self.pseudo_styles.insert((node, pe), style);
    }

    /// Estimated retained bytes across the tree.
    pub fn estimated_bytes(&self) -> usize {
        let mut bytes = std::mem::size_of::<Self>()
            + self.styles.capacity() * std::mem::size_of::<Option<Arc<ComputedStyle>>>()
            + self.pseudo_styles.capacity()
                * (std::mem::size_of::<(NodeId, PseudoElement)>()
                    + std::mem::size_of::<Arc<ComputedStyle>>());
        // Count each unique group allocation once via pointer identity.
        let mut seen_inh: FxHashSet<usize> = FxHashSet::default();
        let mut seen_box: FxHashSet<usize> = FxHashSet::default();
        let mut seen_flex: FxHashSet<usize> = FxHashSet::default();
        let mut seen_grid: FxHashSet<usize> = FxHashSet::default();
        let mut seen_custom: FxHashSet<usize> = FxHashSet::default();
        let visit = |style: &Arc<ComputedStyle>,
                     bytes: &mut usize,
                     si: &mut FxHashSet<usize>,
                     sb: &mut FxHashSet<usize>,
                     sf: &mut FxHashSet<usize>,
                     sg: &mut FxHashSet<usize>,
                     sc: &mut FxHashSet<usize>| {
            let mut n = std::mem::size_of::<ComputedStyle>();
            if si.insert(Arc::as_ptr(&style.inherited) as usize) {
                n += std::mem::size_of::<InheritedStyle>();
                n += style
                    .inherited
                    .font_family
                    .iter()
                    .map(|s| s.len() + std::mem::size_of::<String>())
                    .sum::<usize>();
                let mut custom_node = Some(Arc::clone(&style.inherited.custom_props));
                while let Some(node) = custom_node {
                    if !sc.insert(Arc::as_ptr(&node) as usize) {
                        break;
                    }
                    n = n.saturating_add(node.own_estimated_bytes());
                    custom_node = node.parent().cloned();
                }
            }
            if sb.insert(Arc::as_ptr(&style.box_model) as usize) {
                n += std::mem::size_of::<BoxModelStyle>();
            }
            if sf.insert(Arc::as_ptr(&style.flex) as usize) {
                n += std::mem::size_of::<FlexStyle>();
            }
            if sg.insert(Arc::as_ptr(&style.grid) as usize) {
                n += std::mem::size_of::<GridStyle>();
            }
            *bytes += n;
        };
        for s in self.styles.iter().flatten() {
            visit(
                s,
                &mut bytes,
                &mut seen_inh,
                &mut seen_box,
                &mut seen_flex,
                &mut seen_grid,
                &mut seen_custom,
            );
        }
        for s in self.pseudo_styles.values() {
            visit(
                s,
                &mut bytes,
                &mut seen_inh,
                &mut seen_box,
                &mut seen_flex,
                &mut seen_grid,
                &mut seen_custom,
            );
        }
        bytes
    }
}

impl MemoryUsage for StyleTree {
    fn estimated_bytes(&self) -> usize {
        StyleTree::estimated_bytes(self)
    }
}

fn resolved_line_height(font_size: f32, lh: LineHeight) -> f32 {
    match lh {
        LineHeight::Normal => font_size * 1.2,
        LineHeight::Number(n) if n.is_finite() && n > 0.0 => font_size * n,
        LineHeight::Number(_) => font_size * 1.2,
        LineHeight::Px(v) if v.is_finite() && v >= 0.0 => v,
        LineHeight::Px(_) => 0.0,
    }
}

/// Compute computed styles for every element in the document.
pub fn compute_styles(dom: &DomTree, sheets: &[StyleSheet], media: &MediaContext) -> StyleTree {
    let index = StyleIndex::new(sheets);
    compute_styles_with_index_and_container_sizes(dom, sheets, media, &index, None)
}

/// Like [`compute_styles`], reusing a previously built [`StyleIndex`].
pub fn compute_styles_with_index(
    dom: &DomTree,
    sheets: &[StyleSheet],
    media: &MediaContext,
    index: &StyleIndex,
) -> StyleTree {
    compute_styles_with_index_and_container_sizes(dom, sheets, media, index, None)
}

/// Like [`compute_styles`], resolving `@container` queries and container query
/// length units from laid-out container sizes when supplied.
pub fn compute_styles_with_container_sizes(
    dom: &DomTree,
    sheets: &[StyleSheet],
    media: &MediaContext,
    container_sizes: Option<&ContainerSizeMap>,
) -> StyleTree {
    let index = StyleIndex::new(sheets);
    compute_styles_with_index_and_container_sizes(dom, sheets, media, &index, container_sizes)
}

/// Combined indexed/container-aware style computation used by the engine's
/// two-pass container convergence loop.
pub fn compute_styles_with_index_and_container_sizes(
    dom: &DomTree,
    sheets: &[StyleSheet],
    media: &MediaContext,
    index: &StyleIndex,
    container_sizes: Option<&ContainerSizeMap>,
) -> StyleTree {
    compute_styles_inner(dom, sheets, media, index, container_sizes, None)
}

/// Like [`compute_styles_with_index_and_container_sizes`], reusing equal
/// `Arc<ComputedStyle>` allocations from `previous`. Hover-only restyles keep
/// the vast majority of computed styles unchanged, so sharing them avoids both
/// per-node allocations and downstream comparison work.
pub fn compute_styles_reusing(
    dom: &DomTree,
    sheets: &[StyleSheet],
    media: &MediaContext,
    index: &StyleIndex,
    container_sizes: Option<&ContainerSizeMap>,
    previous: &StyleTree,
) -> StyleTree {
    compute_styles_inner(dom, sheets, media, index, container_sizes, Some(previous))
}

fn compute_styles_inner<'a>(
    dom: &DomTree,
    sheets: &'a [StyleSheet],
    media: &MediaContext,
    index: &'a StyleIndex,
    container_sizes: Option<&ContainerSizeMap>,
    previous: Option<&StyleTree>,
) -> StyleTree {
    let rule_media_active: Vec<Vec<bool>> = sheets
        .iter()
        .map(|sheet| {
            sheet
                .rules
                .iter()
                .map(|rule| rule.media.as_ref().is_none_or(|m| m.matches(media)))
                .collect()
        })
        .collect();
    let registrations = PropertyRegistry::from_registrations(index.registrations(), media);
    let mut tree = StyleTree::with_capacity(dom.nodes().len());
    let mut root_font_size = 16.0f32;
    let mut match_state = MatchState::new();
    let mut candidates_buf: Vec<&'a Candidate> = Vec::new();
    let mut prop_map: PropMap<'a> = PropMap::default();
    let mut pseudo_maps: FxHashMap<PseudoElement, PropMap<'a>> = FxHashMap::default();
    let mut container_map: FxHashMap<NodeId, Vec<ContainerInfo>> = FxHashMap::default();
    let has_shadow = dom.has_shadow_roots();

    let compute_node =
        |node: NodeId,
         parent_node: Option<NodeId>,
         tree: &mut StyleTree,
         container_map: &mut FxHashMap<NodeId, Vec<ContainerInfo>>,
         root_font_size: &mut f32,
         match_state: &mut MatchState,
         candidates_buf: &mut Vec<&'a Candidate>,
         prop_map: &mut PropMap<'a>,
         pseudo_maps: &mut FxHashMap<PseudoElement, PropMap<'a>>| {
            let parent_style = parent_node.and_then(|p| tree.get(p).map(Arc::clone));
            let is_root = parent_style.is_none();
            let containers = parent_node
                .and_then(|p| container_map.get(&p).cloned())
                .unwrap_or_default();
            let (container_width, container_height) = container_dimensions(&containers, media);
            let env = ComputeEnv {
                parent: parent_style.as_deref(),
                root_font_size: *root_font_size,
                is_root,
                viewport_width: media.viewport_width,
                viewport_height: media.viewport_height,
                container_width,
                container_height,
            };
            cascade_element(
                dom,
                node,
                sheets,
                &index.index,
                &rule_media_active,
                media,
                &containers,
                match_state,
                candidates_buf,
                prop_map,
                pseudo_maps,
            );
            let computed = compute_style_from_decls(prop_map, &env, &registrations, None);
            let style = previous
                .and_then(|prev| prev.get(node))
                .filter(|prev| computed_style_eq(prev, &computed))
                .cloned()
                .unwrap_or_else(|| Arc::new(computed));
            if is_root {
                *root_font_size = style.inherited.font_size;
            }
            let mut self_containers = containers;
            if style.container_type() != ContainerType::Normal {
                self_containers.insert(
                    0,
                    ContainerInfo {
                        container_type: style.container_type(),
                        names: style.container_name().to_vec(),
                        size: container_sizes.and_then(|sizes| sizes.get(&node).copied()),
                    },
                );
            }
            let elem_style_ref = Some(&*style);
            let (pseudo_cw, pseudo_ch) = container_dimensions(&self_containers, media);
            let env_pseudo = ComputeEnv {
                parent: elem_style_ref,
                root_font_size: *root_font_size,
                is_root: false,
                viewport_width: media.viewport_width,
                viewport_height: media.viewport_height,
                container_width: pseudo_cw,
                container_height: pseudo_ch,
            };
            for (pe, pmap) in pseudo_maps.iter() {
                if pmap.is_empty() {
                    continue;
                }
                let computed =
                    compute_style_from_decls(pmap, &env_pseudo, &registrations, Some(*pe));
                let pstyle = previous
                    .and_then(|prev| prev.get_pseudo(node, *pe))
                    .filter(|prev| computed_style_eq(prev, &computed))
                    .cloned()
                    .unwrap_or_else(|| Arc::new(computed));
                tree.set_pseudo(node, *pe, pstyle);
            }
            if !self_containers.is_empty() {
                container_map.insert(node, self_containers);
            }
            tree.set(node, style);
        };

    let mut visited: FxHashSet<NodeId> = FxHashSet::default();
    if !has_shadow {
        enum WalkItem {
            Enter(NodeId, Option<NodeId>),
            Exit,
        }
        let mut bloom_stack: Vec<[u64; 4]> = vec![[0u64; 4]];
        let mut stack: Vec<WalkItem> = dom
            .element_child_iter(NodeId::ROOT)
            .map(|node| WalkItem::Enter(node, None))
            .collect();
        stack.reverse();
        while let Some(item) = stack.pop() {
            match item {
                WalkItem::Exit => {
                    bloom_stack.pop();
                }
                WalkItem::Enter(node, parent) => {
                    if !dom.is_element(node) || !visited.insert(node) {
                        continue;
                    }
                    let parent_bloom = bloom_stack.last().copied().unwrap_or([0u64; 4]);
                    match_state.ancestor_bloom = Some(parent_bloom);
                    compute_node(
                        node,
                        parent,
                        &mut tree,
                        &mut container_map,
                        &mut root_font_size,
                        &mut match_state,
                        &mut candidates_buf,
                        &mut prop_map,
                        &mut pseudo_maps,
                    );
                    let mut child_bloom = parent_bloom;
                    if let Some(elem) = dom.element_data(node) {
                        crate::selector::bloom_insert_ci(&mut child_bloom, dom.resolve(elem.tag));
                        if let Some(id_atom) = elem.id {
                            crate::selector::bloom_insert_bytes(
                                &mut child_bloom,
                                dom.resolve(id_atom).as_bytes(),
                            );
                        }
                        for &cls_atom in &elem.classes {
                            crate::selector::bloom_insert_bytes(
                                &mut child_bloom,
                                dom.resolve(cls_atom).as_bytes(),
                            );
                        }
                    }
                    let start = stack.len();
                    let mut has_children = false;
                    for child in dom.element_child_iter(node) {
                        if !has_children {
                            stack.push(WalkItem::Exit);
                            has_children = true;
                        }
                        stack.push(WalkItem::Enter(child, Some(node)));
                    }
                    if has_children {
                        bloom_stack.push(child_bloom);
                        stack[start + 1..].reverse();
                    }
                }
            }
        }
        match_state.ancestor_bloom = None;
    } else {
        let mut flat_stack: Vec<(NodeId, Option<NodeId>)> = dom
            .flat_child_ids(NodeId::ROOT)
            .into_iter()
            .rev()
            .map(|node| (node, None))
            .collect();
        while let Some((node, parent)) = flat_stack.pop() {
            if !dom.is_element(node) || !visited.insert(node) {
                continue;
            }
            compute_node(
                node,
                parent,
                &mut tree,
                &mut container_map,
                &mut root_font_size,
                &mut match_state,
                &mut candidates_buf,
                &mut prop_map,
                &mut pseudo_maps,
            );
            let children = dom.flat_child_ids(node);
            for child in children.into_iter().rev() {
                flat_stack.push((child, Some(node)));
            }
        }
    }

    // Style non-rendered light children only when shadow roots exist.
    if has_shadow {
        let mut real_stack: Vec<(NodeId, Option<NodeId>)> = dom
            .child_ids(NodeId::ROOT)
            .into_iter()
            .rev()
            .map(|node| (node, None))
            .collect();
        while let Some((node, parent)) = real_stack.pop() {
            if !dom.is_element(node) {
                continue;
            }
            if visited.insert(node) {
                compute_node(
                    node,
                    parent,
                    &mut tree,
                    &mut container_map,
                    &mut root_font_size,
                    &mut match_state,
                    &mut candidates_buf,
                    &mut prop_map,
                    &mut pseudo_maps,
                );
            }
            if let Some(root) = dom.shadow_root(node) {
                for child in dom.child_ids(root).into_iter().rev() {
                    real_stack.push((child, Some(node)));
                }
            }
            for child in dom.child_ids(node).into_iter().rev() {
                real_stack.push((child, Some(node)));
            }
        }
    }
    tree
}

/// Parse declarations from source text (used for inline style and tests).
pub fn parse_inline_declarations(style: &str) -> Vec<Declaration> {
    let toks = crate::tokenizer::tokenize(style);
    crate::parser::parse_declaration_list(&toks)
}

/// Conservative `CSS.supports(property, value)` check for the engine's
/// supported property set. Custom properties always support non-empty values.
pub fn supports_declaration(property: &str, value: &str) -> bool {
    let prop = property.trim();
    let value = value.trim();
    if prop.is_empty() || value.is_empty() {
        return false;
    }
    if prop.contains([';', '{', '}']) || value.contains([';', '{', '}']) {
        return false;
    }
    if !crate::parser::is_supported_property(prop) {
        return false;
    }
    if prop.starts_with("--") {
        return true;
    }
    let decls = parse_inline_declarations(&format!("{prop}: {value}"));
    decls
        .iter()
        .any(|decl| decl.name.eq_ignore_ascii_case(prop))
}
