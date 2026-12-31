#![cfg_attr(not(feature = "js-engine"), forbid(unsafe_code))]
//! Pluggable JavaScript engine abstraction with an optional QuickJS-ng backend.
//!
//! The crate always exposes the engine contract — [`JsEngine`], [`JsLimits`],
//! [`JsError`], [`DomEvent`], [`DomHostBridge`], fetch/timer bridge types and
//! the no-op engine — so `browser-engine` can integrate JavaScript without
//! compiling a runtime. Enabling the `js-engine` feature adds
//! [`QuickJsEngine`], a lightweight `rquickjs` (QuickJS-ng) backend.
//!
//! # Architecture
//! - [`types`]: shared limits, errors, event and fetch bridge data structures.
//! - [`bridge`]: [`DomHostBridge`], implemented by `browser-engine` over the
//!   arena DOM, network stack, history and storage.
//! - [`engine`]: [`JsEngine`] trait, [`NoopJsEngine`] and [`create_engine`].
//! - `quickjs` (feature `js-engine`): [`QuickJsEngine`], which exposes the
//!   browser API surface (`window`, `document`, Node methods, events, timers,
//!   `fetch`, storage, `location`, `history`, `console`) on top of QuickJS.
//!
//! # Safety
//! With `js-engine` disabled, the crate is `#![forbid(unsafe_code)]`. With the
//! feature enabled, the only `unsafe` in this crate is a scoped raw pointer
//! used to lend `&mut dyn DomHostBridge` to synchronous JavaScript callbacks;
//! all C FFI is encapsulated by `rquickjs`.

pub mod bridge;
#[cfg(feature = "js-engine")]
mod canvas2d;
pub mod engine;
#[cfg(feature = "js-engine")]
mod quickjs;
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests;
pub mod types;

pub use bridge::DomHostBridge;
pub use engine::{JS_ENGINE_AVAILABLE, JsEngine, NoopJsEngine, create_engine};
#[cfg(feature = "js-engine")]
pub use quickjs::QuickJsEngine;
pub use types::{
    DEFAULT_MAX_CALL_STACK_DEPTH, DEFAULT_MAX_EXECUTION_MS, DEFAULT_MAX_HEAP_BYTES, DomEvent,
    FetchBridgeRequest, FetchBridgeResponse, FetchStreamEvent, FetchStreamHeaders, JsError,
    JsLimits, LifecyclePhase, MouseEventData, TimerKind,
};

/// Placeholder version marker retained from the crate skeleton.
pub const CRATE_READY: bool = true;
