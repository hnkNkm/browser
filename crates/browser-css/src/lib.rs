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
pub use media::{MediaContext, MediaQuery, parse_media_query_list};
pub use parser::{
    Declaration, FontFace, FontFaceSource, MAX_RULES, Origin, StyleRule, StyleSheet,
    build_document_stylesheets, build_document_stylesheets_with_bases, default_ua_css,
    eval_supports, is_supported_property, parse_declaration_list, parse_stylesheet,
    parse_stylesheet_with_base,
};
pub use selector::{
    AttrOp, AttrSelector, Combinator, ComplexSelector, CompoundSelector, Nth, PseudoClass,
    SelectorKey, SelectorList, Specificity, TypeSelector, matches_complex_ignoring_pseudo_element,
    matches_compound, matches_selector_list, parse_nth, parse_selector_list, query_selector,
    query_selector_all,
};
pub use style::{
    AlignContent, AlignItems, AlignSelf, BackgroundImage, BackgroundPosition, BackgroundRepeat,
    BackgroundSize, BorderCollapse, BorderStyle, BoxModelStyle, BoxSizing, Clear, ComputedStyle,
    Content, ContentItem, Cursor, Display, EdgeColors, EdgeLengths, EdgeStyles, FlexDirection,
    FlexStyle, FlexWrap, Float, FontStyle, GradientKind, GradientSpec, GradientStop, GridAutoFlow,
    GridLine, GridStyle, GridTrack, InheritedStyle, JustifyContent, LineHeight, ListStyleType,
    Overflow, PointerEvents, Position, PseudoElement, RadialShape, RadialSize, RepeatCount,
    StyleTree, TableLayout, TextAlign, TextDecoration, TextTransform, TransformFunction,
    TransformOrigin, VerticalAlign, Visibility, WhiteSpace, compute_styles,
};
pub use tokenizer::{MAX_INPUT_BYTES, Token, tokenize};
pub use values::{
    CalcValue, CssLength, LengthUnit, LengthValue, MathExpr, ResolveContext, parse_color_tokens,
    parse_length_value, parse_named_color,
};
