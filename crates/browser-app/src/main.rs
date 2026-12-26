#![forbid(unsafe_code)]
//! Binary entry point for the Browser application.
//!
//! Milestone 0 will add the `winit` event loop, softbuffer presentation,
//! Tokio runtime and engine worker threads here. This stub only prints the
//! application version so the workspace compiles before the window layer lands.

use mimalloc::MiMalloc;

#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

fn main() {
    println!(
        "{} {}",
        browser_common::app_info::APP_NAME,
        env!("CARGO_PKG_VERSION")
    );
}
