#![forbid(unsafe_code)]
//! Browser graphics layer: display list, software rasterizer, text shaping
//! and measurement, glyph cache and decoded image caches.
//!
//! Designed to be consumed by `browser-layout` (text measurement via
//! [`TextEngine`]), `browser-engine` (building [`DisplayList`]s), `browser-ui`
//! and `browser-app` (rendering frames / PNG output via [`Rasterizer`]).
//!
//! The rasterizer targets `tiny-skia` on the CPU, works headlessly without a
//! display server and never requires X11/Wayland headers.

pub mod display_list;
pub mod error;
pub mod image;
pub mod raster;
pub mod scrollbar;
pub mod text;
pub mod webfont;

pub use display_list::{
    BorderColors, BorderLineStyle, BorderStyles, DisplayItem, DisplayList, EdgeColors, EdgeStyles,
    GradientKind, GradientSpec, GradientStop, ImageSampling, MaskLayer, StickyInsets,
    compute_sticky_offset,
};
pub use error::GfxError;
pub use image::{
    DEFAULT_IMAGE_CACHE_BYTES, ImageCache, ImageData, MAX_IMAGE_BYTES, MAX_IMAGE_DIMENSION,
    decode_image, decode_svg, encode_rgba_png,
};
pub use raster::{
    CanvasBackend, DEFAULT_GLYPH_CACHE_BYTES, MAX_FRAME_DIMENSION, MAX_FRAME_PIXELS, RasterStats,
    Rasterizer,
};
pub use scrollbar::{
    SCROLLBAR_MIN_THUMB, SCROLLBAR_THICKNESS, SCROLLBAR_THUMB_COLOR, SCROLLBAR_TRACK_COLOR,
    ScrollbarAxis, scrollbar_tracks, thumb_metrics, thumb_rect, viewport_scrollbar_tracks,
};
pub use text::{TextDecorations, TextEngine, TextMetrics, TextStyle};
pub use webfont::{decode_woff1, decode_woff2};
