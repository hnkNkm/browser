//! Centralized application identifiers.
//!
//! Other crates must not hardcode these strings; refer to these constants so a
//! future rename only touches one place.

/// Executable / crate binary name.
pub const BINARY_NAME: &str = "browser";

/// Human-readable application name.
pub const APP_NAME: &str = "Browser";

/// Reverse-DNS application id (Wayland `app_id`, macOS bundle id).
pub const APP_ID: &str = "dev.local.browser";

/// Directory name under XDG / macOS / Windows application data roots.
pub const DIR_NAME: &str = "browser";

/// Default HTTP User-Agent: concise and free of OS version fingerprints.
pub const USER_AGENT: &str = "Mozilla/5.0 (compatible; Browser/0.1)";
