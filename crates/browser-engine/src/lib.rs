#![forbid(unsafe_code)]
//! Per-tab page lifecycle integration for the Browser workspace.
//!
//! [`PageEngine`] orchestrates the whole document pipeline: navigation and
//! resource fetching (`browser-net`), HTML parsing (`browser-html`), form
//! state, CSS cascade (`browser-css`), layout (`browser-layout`), paint and
//! rasterization (`browser-gfx`), optional JavaScript (`browser-js` behind the
//! `js-engine` feature), hit testing, native form controls, find-in-page,
//! session history, tab suspend snapshots and memory accounting.
//!
//! # Threading
//! `PageEngine` is **not `Send`** because it owns a `Box<dyn JsEngine>` (the
//! QuickJS backend is single-threaded). Each tab runs on its own worker thread
//! via [`TabWorker`], which also catches panics and recovers the tab into a
//! crash error page. Headless CLI helpers live in [`headless`].
//!
//! # Features
//! - `js-engine`: enables `browser-js/js-engine` (QuickJS-ng). Off by default.
//!
//! # Coordinate and zoom conventions
//! - Layout geometry is in unzoomed CSS pixels.
//! - [`PageEngine::viewport`] is logical (post-zoom) pixels; layout runs
//!   against `viewport / zoom`.
//! - [`PageEngine::scroll`] is in unzoomed content CSS pixels; the rasterizer
//!   receives `scroll * zoom`.
//! - Pointer coordinates in [`browser_common::UiToEngine`] are logical viewport
//!   pixels (post-zoom, relative to the viewport top-left).
//! - [`browser_common::RenderedFrame`] is in physical pixels
//!   (`ceil(viewport * scale_factor)`), straight RGBA8.
//!
//! # Feature `js-engine`
//! Without the feature, scripts are parsed but no runtime executes them
//! (`create_engine` returns `NoopJsEngine`).

mod config;
mod error;
mod forms;
mod frame_pool;
pub mod frames;
pub mod headless;
mod interact;
mod js_host;
mod load;
mod media;
mod mse;
mod page;
mod scrollbar;
mod snapshot;
mod stream;
mod util;
mod worker;

pub use config::EngineConfig;
pub use error::EngineError;
pub use frame_pool::{
    FRAME_BUFFER_MAX_BYTES, FRAME_BUFFER_POOL_MAX_BUFFERS, FRAME_BUFFER_POOL_MAX_BYTES,
    FrameBufferPoolStats,
};
pub use frames::{
    FrameBudget, FrameDocument, FrameFailure, FrameKind, FrameLoadState, FrameOrigin, FrameTree,
    HitTarget, LazyState,
};
pub use headless::{HeadlessOptions, dump_dom, dump_layout, load_page, render_png, resolve_input};
pub use page::{PageEngine, SELECT_OPTION_HEIGHT};
pub use worker::TabWorker;

/// Version marker retained from the crate skeleton.
pub const CRATE_READY: bool = true;
