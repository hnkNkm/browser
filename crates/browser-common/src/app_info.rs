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

/// Default HTTP User-Agent: a modern Chrome-compatible string so sites serve
/// their standard HTML/JS bundles instead of legacy or anti-bot variants.
/// OS version details are deliberately omitted; users can override this in
/// `config.toml` under `[general] user_agent`.
pub const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
