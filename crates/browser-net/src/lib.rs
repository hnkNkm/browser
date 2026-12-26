#![forbid(unsafe_code)]
//! Network stack: HTTP/HTTPS/file/about fetcher, cookies, cache and downloads.
//!
//! Planned modules: request pipeline, hyper client with rustls, decompression,
//! HTTP L1/L2 cache, cookie store, redirect handling, download manager,
//! cancellation propagation and `about:` internal pages.

/// Placeholder version marker for the crate skeleton.
pub const CRATE_READY: bool = true;
