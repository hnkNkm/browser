#![forbid(unsafe_code)]
//! Scratch CSS3 tokenizer, parser, selector matcher, cascade and computed style.
//!
//! # Entry points
//!
//! - [`parse_stylesheet`] parses CSS text into a [`StyleSheet`] (with
//!   `@media`/`@supports`/`@layer`/`@import` support and error recovery).
//! - [`build_document_stylesheets`] assembles UA + blocker + author CSS and
//!   document `<style>` elements.
//! - [`compute_styles`] resolves the cascade, inheritance, custom properties
//!   and units into a [`StyleTree`] of `Arc<ComputedStyle>` values.
//! - [`parse_selector_list`], [`matches_selector_list`], [`query_selector`]
//!   and [`query_selector_all`] provide selector matching for rules and JS.
//!
//! See [`style`] for the `ComputedStyle` group layout documentation.

pub mod error;
pub mod media;
pub mod parser;
pub mod properties;
pub mod selector;
pub mod style;
pub mod tokenizer;
pub mod values;

pub use browser_common::BorderRadii;
pub use error::CssError;
pub use media::{
    ContainerQuery, MediaContext, MediaQuery, parse_container_query, parse_media_query_list,
};
pub use parser::{
    Declaration, FontFace, FontFaceSource, MAX_RULES, Origin, PropertyRegistration, PropertySyntax,
    StyleRule, StyleSheet, build_document_stylesheets, build_document_stylesheets_with_bases,
    build_document_stylesheets_with_bases_and_scripting, build_shadow_stylesheets, default_ua_css,
    default_ua_stylesheet, eval_supports, is_supported_property, parse_declaration_list,
    parse_stylesheet, parse_stylesheet_with_base,
};
pub use selector::{
    AttrOp, AttrSelector, Combinator, ComplexSelector, CompoundSelector, Nth, PseudoClass,
    RelativeSelector, SelectorKey, SelectorList, Specificity, TypeSelector,
    matches_complex_ignoring_pseudo_element, matches_complex_scoped, matches_compound,
    matches_selector, matches_selector_list, matches_selector_list_scoped, matches_selector_scoped,
    parse_nth, parse_selector_list, query_selector, query_selector_all, query_selector_all_in,
    query_selector_in,
};
pub use style::{
    AlignContent, AlignItems, AlignSelf, BackgroundImage, BackgroundPosition, BackgroundRepeat,
    BackgroundSize, BorderCollapse, BorderStyle, BoxModelStyle, BoxShadow, BoxSizing, Clear,
    ComputedStyle, ContainerSize, ContainerSizeMap, ContainerType, Content, ContentItem, Cursor,
    CustomProps, Display, EdgeColors, EdgeLengths, EdgeStyles, FlexDirection, FlexStyle, FlexWrap,
    Float, FontStyle, GradientKind, GradientSpec, GradientStop, GridAutoFlow, GridLine, GridStyle,
    GridTrack, InheritedStyle, JustifyContent, LineHeight, ListStyleType, ObjectFit, Outline,
    Overflow, PointerEvents, Position, PropertyRegistry, PseudoElement, RadialShape, RadialSize,
    RepeatCount, StyleDiff, StyleIndex, StyleTree, StyleTreeDiff, TableLayout, TextAlign,
    TextDecoration, TextOverflow, TextTransform, TransformFunction, TransformOrigin, VerticalAlign,
    Visibility, WhiteSpace, compute_styles, compute_styles_reusing,
    compute_styles_with_container_sizes, compute_styles_with_index,
    compute_styles_with_index_and_container_sizes, computed_style_eq, diff_style_trees,
    diff_style_trees_with_nodes, supports_declaration,
};
pub use tokenizer::{MAX_INPUT_BYTES, Token, tokenize};
pub use values::{
    CalcValue, CssLength, LengthUnit, LengthValue, MathExpr, ResolveContext, parse_color_tokens,
    parse_color_tokens_with_current, parse_length_value, parse_named_color,
};
