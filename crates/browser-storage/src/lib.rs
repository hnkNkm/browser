#![forbid(unsafe_code)]
//! SQLite persistence and configuration management (docs/07).
//!
//! - [`config`]: `config.toml` schema, documented defaults, validation and
//!   atomic load/save.
//! - [`db`]: SQLite storage (bookmarks, history with FTS5, downloads, cookies,
//!   per-site settings, lazy session restore tabs) with `PRAGMA user_version`
//!   migrations and `0600` file permissions on Unix.
//!
//! [`Storage`] is `Send` but not `Sync` (it owns one `rusqlite::Connection`);
//! move it to a storage worker thread or guard it with a mutex.

pub mod config;
pub mod db;

pub use config::{
    BlockerConfig, Config, ConfigError, GeneralConfig, JavascriptConfig, JsMode, MemoryConfig,
    PrivacyConfig, ThemeMode,
};
pub use db::{
    Bookmark, CookieRecord, DownloadRecord, DownloadStatus, HistoryEntry, SCHEMA_VERSION,
    SessionTabRecord, SiteSettings, Storage, StorageError, Suggestion, SuggestionKind,
};
