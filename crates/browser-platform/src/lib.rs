#![deny(unsafe_code)]
//! OS abstraction layer for the Browser workspace.
//!
//! Keeps `#[cfg(target_os = ...)]` branches and native integrations isolated:
//! standard directories, clipboard, file dialogs, OS theme detection, process
//! RSS reporting, opening/revealing paths, primary-modifier conventions and
//! macOS window color-space matching for the software presenter.

pub mod clipboard;
pub mod dirs;
pub mod file_dialog;
pub mod media;
pub mod memory;
pub mod open;
pub mod random;
pub mod theme;
pub mod window;

pub use memory::rss_bytes;
pub use random::fill_random_bytes;
