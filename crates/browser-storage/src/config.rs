//! `config.toml` schema, defaults, validation and atomic persistence (docs/07 §2).
//!
//! Every section and field is `#[serde(default)]`, so a partial configuration
//! file fills missing keys with the documented defaults and unknown keys are
//! ignored for forward compatibility.

use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use thiserror::Error;

/// Default search engine template; `{query}` is replaced by the encoded query.
pub const DEFAULT_SEARCH_ENGINE_URL: &str = "https://html.duckduckgo.com/html/?q={query}";

/// Filter list URLs fetched by default (not bundled with the repository).
pub const DEFAULT_FILTER_LIST_URLS: [&str; 2] = [
    "https://easylist.to/easylist/easylist.txt",
    "https://easylist.to/easylist/easyprivacy.txt",
];

/// Preferred color theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    /// Follow the operating system theme.
    #[default]
    System,
    /// Always use the light theme.
    Light,
    /// Always use the dark theme.
    Dark,
}

impl ThemeMode {
    /// Wire/config string representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }
}

/// Default JavaScript execution policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JsMode {
    /// Never execute scripts.
    Disabled,
    /// Execute scripts only on allowlisted sites.
    #[default]
    Allowlist,
    /// Execute scripts everywhere.
    Enabled,
}

impl JsMode {
    /// Wire/config string representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Allowlist => "allowlist",
            Self::Enabled => "enabled",
        }
    }
}

/// Errors returned while loading or saving [`Config`].
#[derive(Debug, Error)]
pub enum ConfigError {
    /// Filesystem read/write failure.
    #[error("config i/o error: {0}")]
    Io(#[from] std::io::Error),
    /// Invalid TOML syntax or value type.
    #[error("invalid config TOML: {0}")]
    Parse(#[from] toml::de::Error),
    /// Serialization failure.
    #[error("failed to serialize config: {0}")]
    Serialize(#[from] toml::ser::Error),
}

/// Top-level `config.toml` document.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// General browser behavior.
    pub general: GeneralConfig,
    /// Memory limits and tab lifecycle tuning.
    pub memory: MemoryConfig,
    /// Content blocker configuration.
    pub blocker: BlockerConfig,
    /// JavaScript sandbox policy.
    pub javascript: JavascriptConfig,
    /// Privacy defaults.
    pub privacy: PrivacyConfig,
}

/// `[general]` section.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralConfig {
    /// URL opened for new tabs.
    pub homepage: String,
    /// Restore previous session tabs lazily in the suspended state.
    pub restore_session: bool,
    /// Search engine URL template containing `{query}`.
    pub search_engine_url: String,
    /// Download directory; empty means the OS standard Downloads folder.
    pub download_dir: String,
    /// Theme preference (`system`, `light`, `dark`).
    pub theme: ThemeMode,
    /// Allow web fonts (`@font-face`); disable to use system fonts only.
    pub load_web_fonts: bool,
    /// Optional HTTP User-Agent override; empty uses the built-in modern
    /// Chrome-compatible default.
    pub user_agent: String,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            homepage: "about:newtab".to_string(),
            restore_session: true,
            search_engine_url: DEFAULT_SEARCH_ENGINE_URL.to_string(),
            download_dir: String::new(),
            theme: ThemeMode::System,
            load_web_fonts: true,
            user_agent: String::new(),
        }
    }
}

/// `[memory]` section.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MemoryConfig {
    /// Aggregate soft memory limit in MiB.
    pub soft_limit_mb: u64,
    /// Delay before discarding warm tab resources (tiles, frame buffers).
    pub tab_warm_trim_after_secs: u64,
    /// Idle time in background before a tab is suspended.
    pub tab_suspend_after_secs: u64,
    /// Whether pinned tabs are eligible for automatic suspension.
    pub suspend_pinned_tabs: bool,
    /// L1 HTTP memory cache size in MiB.
    pub http_memory_cache_mb: u64,
    /// L2 HTTP disk cache size in MiB.
    pub http_disk_cache_mb: u64,
    /// Decoded image cache size in MiB.
    pub image_cache_mb: u64,
    /// Glyph cache size in MiB.
    pub glyph_cache_mb: u64,
    /// Web font cache size in MiB.
    pub web_font_cache_mb: u64,
}

impl Default for MemoryConfig {
    fn default() -> Self {
        Self {
            soft_limit_mb: 256,
            tab_warm_trim_after_secs: 10,
            tab_suspend_after_secs: 300,
            suspend_pinned_tabs: false,
            http_memory_cache_mb: 16,
            http_disk_cache_mb: 128,
            image_cache_mb: 32,
            glyph_cache_mb: 8,
            web_font_cache_mb: 8,
        }
    }
}

/// `[blocker]` section.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BlockerConfig {
    /// Master enable switch.
    pub enabled: bool,
    /// Inject cosmetic hiding filters.
    pub cosmetic_filtering: bool,
    /// Block third-party cookies.
    pub block_third_party_cookies: bool,
    /// Filter list auto-update interval in days.
    pub auto_update_days: u64,
    /// Remote filter list URLs.
    pub filter_list_urls: Vec<String>,
}

impl Default for BlockerConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            cosmetic_filtering: true,
            block_third_party_cookies: true,
            auto_update_days: 7,
            filter_list_urls: DEFAULT_FILTER_LIST_URLS
                .iter()
                .map(|url| (*url).to_string())
                .collect(),
        }
    }
}

/// `[javascript]` section.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct JavascriptConfig {
    /// Global execution policy.
    pub mode: JsMode,
    /// Per-isolate heap limit in MiB. `0` means unlimited (default).
    pub max_heap_mb: u64,
    /// Per-script execution watchdog in milliseconds.
    pub max_execution_ms: u64,
    /// Per-child-frame isolate heap limit in MiB (`0` means unlimited; a
    /// positive value is clamped to 4..=8).
    pub frame_max_heap_mb: u64,
}

impl Default for JavascriptConfig {
    fn default() -> Self {
        Self {
            mode: JsMode::Allowlist,
            max_heap_mb: 0,
            max_execution_ms: 2_000,
            frame_max_heap_mb: 0,
        }
    }
}

/// `[privacy]` section.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PrivacyConfig {
    /// Attempt HTTPS before falling back to HTTP.
    pub https_first: bool,
    /// Exempt localhost / loopback / RFC1918 hosts from HTTP warnings.
    pub https_first_exempt_local: bool,
    /// Send the `DNT: 1` request header.
    pub send_dnt: bool,
    /// Clear browsing history when the browser exits.
    pub clear_history_on_exit: bool,
}

impl Default for PrivacyConfig {
    fn default() -> Self {
        Self {
            https_first: true,
            https_first_exempt_local: true,
            send_dnt: true,
            clear_history_on_exit: false,
        }
    }
}

impl Config {
    /// Path of the default configuration file
    /// (`<config_dir>/config.toml`).
    pub fn default_path() -> PathBuf {
        browser_platform::dirs::config_dir().join("config.toml")
    }

    /// Load the configuration from the platform default path.
    pub fn load_default() -> Result<Self, ConfigError> {
        Self::load(&Self::default_path())
    }

    /// Load configuration from `path`.
    ///
    /// A missing file yields [`Config::default()`]; malformed TOML is an error.
    /// Parsed values are clamped through [`Config::validate`].
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => return Err(ConfigError::Io(err)),
        };
        Self::from_toml_str(&text)
    }

    /// Parse configuration from a TOML string and validate it.
    pub fn from_toml_str(text: &str) -> Result<Self, ConfigError> {
        let mut config: Self = toml::from_str(text)?;
        config.validate();
        Ok(config)
    }

    /// Serialize the configuration as pretty TOML.
    pub fn to_toml_string(&self) -> Result<String, ConfigError> {
        Ok(toml::to_string(self)?)
    }

    /// Clamp numeric values to sane ranges.
    ///
    /// Returns `&mut Self` for convenient chaining.
    pub fn validate(&mut self) -> &mut Self {
        self.memory.soft_limit_mb = self.memory.soft_limit_mb.clamp(32, 65_536);
        self.memory.tab_warm_trim_after_secs =
            self.memory.tab_warm_trim_after_secs.clamp(10, 3_600);
        self.memory.tab_suspend_after_secs = self
            .memory
            .tab_suspend_after_secs
            .clamp(self.memory.tab_warm_trim_after_secs, 86_400);
        self.memory.http_memory_cache_mb = self.memory.http_memory_cache_mb.min(4_096);
        self.memory.http_disk_cache_mb = self.memory.http_disk_cache_mb.min(65_536);
        self.memory.image_cache_mb = self.memory.image_cache_mb.min(4_096);
        self.memory.glyph_cache_mb = self.memory.glyph_cache_mb.min(1_024);
        self.memory.web_font_cache_mb = self.memory.web_font_cache_mb.min(1_024);
        self.blocker.auto_update_days = self.blocker.auto_update_days.clamp(1, 365);
        self.javascript.max_heap_mb = self.javascript.max_heap_mb.clamp(0, 4_096);
        self.javascript.max_execution_ms = self.javascript.max_execution_ms.clamp(1, 60_000);
        if self.javascript.frame_max_heap_mb > 0 {
            self.javascript.frame_max_heap_mb = self.javascript.frame_max_heap_mb.clamp(4, 8);
        }
        if self.general.search_engine_url.trim().is_empty() {
            self.general.search_engine_url = DEFAULT_SEARCH_ENGINE_URL.to_string();
        }
        self
    }

    /// Atomically write the configuration to `path`.
    ///
    /// Missing parent directories are created and the document is written to a
    /// sibling temporary file before being renamed into place.
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        let text = self.to_toml_string()?;
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
        if let Some(parent) = parent {
            std::fs::create_dir_all(parent)?;
        }

        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("config.toml");
        let tmp_name = format!(
            ".{file_name}.{}.{}.tmp",
            std::process::id(),
            u128::from(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.subsec_nanos())
                    .unwrap_or(0)
            )
        );
        let tmp_path = match parent {
            Some(parent) => parent.join(tmp_name),
            None => PathBuf::from(tmp_name),
        };

        let write_result = (|| -> std::io::Result<()> {
            let mut file = std::fs::File::create(&tmp_path)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            Ok(())
        })();
        if let Err(err) = write_result {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(ConfigError::Io(err));
        }
        if let Err(err) = std::fs::rename(&tmp_path, path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(ConfigError::Io(err));
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "browser-config-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn defaults_match_docs() {
        let config = Config::default();
        assert_eq!(config.general.homepage, "about:newtab");
        assert!(config.general.restore_session);
        assert_eq!(config.general.search_engine_url, DEFAULT_SEARCH_ENGINE_URL);
        assert_eq!(config.general.download_dir, "");
        assert_eq!(config.general.theme, ThemeMode::System);
        assert!(config.general.load_web_fonts);

        assert_eq!(config.memory.soft_limit_mb, 256);
        assert_eq!(config.memory.tab_warm_trim_after_secs, 10);
        assert_eq!(config.memory.tab_suspend_after_secs, 300);
        assert!(!config.memory.suspend_pinned_tabs);
        assert_eq!(config.memory.http_memory_cache_mb, 16);
        assert_eq!(config.memory.http_disk_cache_mb, 128);
        assert_eq!(config.memory.image_cache_mb, 32);
        assert_eq!(config.memory.glyph_cache_mb, 8);
        assert_eq!(config.memory.web_font_cache_mb, 8);

        assert!(config.blocker.enabled);
        assert!(config.blocker.cosmetic_filtering);
        assert!(config.blocker.block_third_party_cookies);
        assert_eq!(config.blocker.auto_update_days, 7);
        assert_eq!(
            config.blocker.filter_list_urls,
            vec![
                "https://easylist.to/easylist/easylist.txt".to_string(),
                "https://easylist.to/easylist/easyprivacy.txt".to_string(),
            ]
        );

        assert_eq!(config.javascript.mode, JsMode::Allowlist);
        assert_eq!(config.javascript.max_heap_mb, 0);
        assert_eq!(config.javascript.frame_max_heap_mb, 0);
        assert_eq!(config.javascript.max_execution_ms, 2_000);

        assert!(config.privacy.https_first);
        assert!(config.privacy.https_first_exempt_local);
        assert!(config.privacy.send_dnt);
        assert!(!config.privacy.clear_history_on_exit);
    }

    #[test]
    fn partial_toml_fills_defaults() {
        let parsed = Config::from_toml_str(
            r#"
            [general]
            homepage = "https://example.com/"
            theme = "dark"

            [memory]
            soft_limit_mb = 512

            [javascript]
            mode = "enabled"
            "#,
        )
        .unwrap();
        let defaults = Config::default();
        assert_eq!(parsed.general.homepage, "https://example.com/");
        assert_eq!(parsed.general.theme, ThemeMode::Dark);
        assert_eq!(
            parsed.general.search_engine_url,
            defaults.general.search_engine_url
        );
        assert!(parsed.general.restore_session);
        assert_eq!(parsed.memory.soft_limit_mb, 512);
        assert_eq!(parsed.memory.tab_suspend_after_secs, 300);
        assert_eq!(parsed.javascript.mode, JsMode::Enabled);
        assert_eq!(parsed.javascript.max_heap_mb, 0);
        assert_eq!(parsed.privacy, defaults.privacy);
        assert_eq!(parsed.blocker, defaults.blocker);
    }

    #[test]
    fn unknown_fields_are_ignored() {
        let parsed = Config::from_toml_str(
            r#"
            future_key = 42
            [general]
            future_general = "ignored"
            homepage = "about:blank"
            "#,
        )
        .unwrap();
        assert_eq!(parsed.general.homepage, "about:blank");
    }

    #[test]
    fn invalid_toml_is_error() {
        assert!(matches!(
            Config::from_toml_str("not = [valid"),
            Err(ConfigError::Parse(_))
        ));
        assert!(matches!(
            Config::from_toml_str("[general]\nrestore_session = \"yes\""),
            Err(ConfigError::Parse(_))
        ));
    }

    #[test]
    fn enum_serialization_matches_docs() {
        let mut config = Config::default();
        config.general.theme = ThemeMode::Dark;
        config.javascript.mode = JsMode::Allowlist;
        let text = config.to_toml_string().unwrap();
        assert!(text.contains("theme = \"dark\""));
        assert!(text.contains("mode = \"allowlist\""));

        let mut all = Config::default();
        for (theme, expected) in [
            (ThemeMode::System, "system"),
            (ThemeMode::Light, "light"),
            (ThemeMode::Dark, "dark"),
        ] {
            all.general.theme = theme;
            assert!(
                all.to_toml_string()
                    .unwrap()
                    .contains(&format!("theme = \"{expected}\""))
            );
        }
        for (js, expected) in [
            (JsMode::Disabled, "disabled"),
            (JsMode::Allowlist, "allowlist"),
            (JsMode::Enabled, "enabled"),
        ] {
            all.javascript.mode = js;
            assert!(
                all.to_toml_string()
                    .unwrap()
                    .contains(&format!("mode = \"{expected}\""))
            );
        }
    }

    #[test]
    fn roundtrip_save_and_load() {
        let dir = temp_dir("roundtrip");
        let path = dir.join("nested").join("config.toml");
        let mut original = Config::default();
        original.general.homepage = "https://rust-lang.org/".to_string();
        original.general.theme = ThemeMode::Light;
        original.general.load_web_fonts = false;
        original.memory.soft_limit_mb = 1024;
        original.memory.suspend_pinned_tabs = true;
        original.blocker.enabled = false;
        original.blocker.filter_list_urls = vec!["https://example.com/list.txt".to_string()];
        original.javascript.mode = JsMode::Disabled;
        original.javascript.max_execution_ms = 250;
        original.privacy.clear_history_on_exit = true;

        original.save(&path).unwrap();
        assert!(path.exists());
        let loaded = Config::load(&path).unwrap();
        assert_eq!(loaded, original);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_file_loads_default() {
        let dir = temp_dir("missing");
        let loaded = Config::load(&dir.join("does-not-exist.toml")).unwrap();
        assert_eq!(loaded, Config::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_clamps_ranges() {
        let mut config = Config::from_toml_str(
            r#"
            [general]
            search_engine_url = ""

            [memory]
            soft_limit_mb = 1
            tab_warm_trim_after_secs = 1
            tab_suspend_after_secs = 2

            [javascript]
            max_heap_mb = 99999
            max_execution_ms = 0

            [blocker]
            auto_update_days = 0
            "#,
        )
        .unwrap();
        assert_eq!(config.memory.soft_limit_mb, 32);
        assert_eq!(config.memory.tab_warm_trim_after_secs, 10);
        assert_eq!(config.memory.tab_suspend_after_secs, 10);
        assert_eq!(config.javascript.max_heap_mb, 4_096);
        assert_eq!(config.javascript.max_execution_ms, 1);
        assert_eq!(config.blocker.auto_update_days, 1);
        assert_eq!(config.general.search_engine_url, DEFAULT_SEARCH_ENGINE_URL);

        config.memory.tab_warm_trim_after_secs = 60;
        config.memory.tab_suspend_after_secs = 30;
        config.validate();
        assert_eq!(config.memory.tab_suspend_after_secs, 60);

        // 0 means unlimited for both the root and child-frame heaps, and is
        // preserved by validation.
        let mut unlimited =
            Config::from_toml_str("[javascript]\nmax_heap_mb = 0\nframe_max_heap_mb = 0\n")
                .unwrap();
        assert_eq!(unlimited.javascript.max_heap_mb, 0);
        assert_eq!(unlimited.javascript.frame_max_heap_mb, 0);
        unlimited.validate();
        assert_eq!(unlimited.javascript.max_heap_mb, 0);
        assert_eq!(unlimited.javascript.frame_max_heap_mb, 0);
        let clamped =
            Config::from_toml_str("[javascript]\nmax_heap_mb = 64\nframe_max_heap_mb = 2\n")
                .unwrap();
        assert_eq!(clamped.javascript.max_heap_mb, 64);
        assert_eq!(clamped.javascript.frame_max_heap_mb, 4);
    }
}
