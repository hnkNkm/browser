#![forbid(unsafe_code)]
//! Pluggable JavaScript engine abstraction with an optional QuickJS-ng backend.
//!
//! Planned modules (Milestone 5): `JsEngine` trait, `JsLimits`, `JsError`,
//! DOM host bridge, event and timer dispatch, no-op engine, and the optional
//! `rquickjs` backend enabled by the `js-engine` feature.
//!
//! Note: enabling the `js-engine` feature may require relaxing `forbid` to
//! `deny` at that point if the QuickJS backend needs an isolated `unsafe` FFI
//! boundary.

/// Placeholder version marker for the crate skeleton.
pub const CRATE_READY: bool = true;
