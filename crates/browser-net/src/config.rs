//! Network client configuration (docs/04, docs/07 §2).

use std::path::PathBuf;

use browser_common::app_info::USER_AGENT;

/// Default L1 memory cache budget: 16 MiB.
pub const DEFAULT_MEMORY_CACHE_BYTES: usize = 16 * 1024 * 1024;
/// Default L2 disk cache budget: 128 MiB.
pub const DEFAULT_DISK_CACHE_BYTES: usize = 128 * 1024 * 1024;
/// Default raw response body cap: 32 MiB.
pub const DEFAULT_MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;
/// Default decompressed body cap: 64 MiB.
pub const DEFAULT_MAX_DECOMPRESSED_BYTES: usize = 64 * 1024 * 1024;
/// Default connect / TLS handshake timeout in milliseconds.
pub const DEFAULT_CONNECT_TIMEOUT_MS: u64 = 10_000;
/// Default request timeout in milliseconds.
pub const DEFAULT_REQUEST_TIMEOUT_MS: u64 = 30_000;
/// Default redirect hop limit.
pub const DEFAULT_MAX_REDIRECTS: u8 = 10;

/// Configuration for [`crate::NetClient`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetConfig {
    /// L1 in-memory HTTP cache budget in bytes.
    pub memory_cache_bytes: usize,
    /// L2 on-disk HTTP cache budget in bytes.
    pub disk_cache_bytes: usize,
    /// L2 cache directory (`<cache>/http`). `None` disables the disk cache.
    pub cache_dir: Option<PathBuf>,
    /// HTTP User-Agent header value.
    pub user_agent: String,
    /// Attempt HTTPS before plain HTTP for non-exempt hosts.
    pub https_first: bool,
    /// Exempt localhost, loopback and RFC 1918 private hosts from HTTPS-First.
    pub https_first_exempt_local: bool,
    /// Send `DNT: 1`.
    pub send_dnt: bool,
    /// Block third-party cookies.
    pub block_third_party_cookies: bool,
    /// Maximum raw (compressed) response body size in bytes.
    pub max_response_bytes: usize,
    /// Maximum decompressed response body size in bytes.
    pub max_decompressed_bytes: usize,
    /// TCP connect + TLS handshake timeout in milliseconds.
    pub connect_timeout_ms: u64,
    /// Request timeout in milliseconds.
    pub request_timeout_ms: u64,
    /// Maximum number of redirects followed.
    pub max_redirects: u8,
}

impl Default for NetConfig {
    fn default() -> Self {
        Self {
            memory_cache_bytes: DEFAULT_MEMORY_CACHE_BYTES,
            disk_cache_bytes: DEFAULT_DISK_CACHE_BYTES,
            cache_dir: Some(default_cache_dir()),
            user_agent: USER_AGENT.to_string(),
            https_first: true,
            https_first_exempt_local: true,
            send_dnt: true,
            block_third_party_cookies: true,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
            max_decompressed_bytes: DEFAULT_MAX_DECOMPRESSED_BYTES,
            connect_timeout_ms: DEFAULT_CONNECT_TIMEOUT_MS,
            request_timeout_ms: DEFAULT_REQUEST_TIMEOUT_MS,
            max_redirects: DEFAULT_MAX_REDIRECTS,
        }
    }
}

impl NetConfig {
    /// Default L2 cache directory (`<cache_dir>/http`).
    pub fn default_cache_dir() -> PathBuf {
        browser_platform::dirs::cache_dir().join("http")
    }

    /// Build a network configuration from the persistent browser config.
    pub fn from_config(config: &browser_storage::Config) -> Self {
        Self {
            memory_cache_bytes: usize::try_from(
                config
                    .memory
                    .http_memory_cache_mb
                    .saturating_mul(1024 * 1024),
            )
            .unwrap_or(DEFAULT_MEMORY_CACHE_BYTES),
            disk_cache_bytes: usize::try_from(
                config.memory.http_disk_cache_mb.saturating_mul(1024 * 1024),
            )
            .unwrap_or(DEFAULT_DISK_CACHE_BYTES),
            cache_dir: Some(Self::default_cache_dir()),
            user_agent: if config.general.user_agent.trim().is_empty() {
                USER_AGENT.to_string()
            } else {
                config.general.user_agent.trim().to_string()
            },
            https_first: config.privacy.https_first,
            https_first_exempt_local: config.privacy.https_first_exempt_local,
            send_dnt: config.privacy.send_dnt,
            block_third_party_cookies: config.blocker.block_third_party_cookies,
            ..Self::default()
        }
    }

    /// Set the disk cache directory (builder style).
    pub fn with_cache_dir(mut self, dir: Option<PathBuf>) -> Self {
        self.cache_dir = dir;
        self
    }

    /// Disable both L1 and L2 caches (useful for tests).
    pub fn with_caches_disabled(mut self) -> Self {
        self.memory_cache_bytes = 0;
        self.disk_cache_bytes = 0;
        self.cache_dir = None;
        self
    }
}

fn default_cache_dir() -> PathBuf {
    NetConfig::default_cache_dir()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_docs() {
        let config = NetConfig::default();
        assert_eq!(config.memory_cache_bytes, 16 * 1024 * 1024);
        assert_eq!(config.disk_cache_bytes, 128 * 1024 * 1024);
        assert_eq!(config.user_agent, USER_AGENT);
        assert!(config.https_first);
        assert!(config.https_first_exempt_local);
        assert!(config.send_dnt);
        assert!(config.block_third_party_cookies);
        assert_eq!(config.max_response_bytes, 32 * 1024 * 1024);
        assert_eq!(config.max_decompressed_bytes, 64 * 1024 * 1024);
        assert_eq!(config.connect_timeout_ms, 10_000);
        assert_eq!(config.request_timeout_ms, 30_000);
        assert_eq!(config.max_redirects, 10);
        assert!(config.cache_dir.is_some());
    }

    #[test]
    fn from_config_maps_fields() {
        let mut cfg = browser_storage::Config::default();
        cfg.memory.http_memory_cache_mb = 4;
        cfg.memory.http_disk_cache_mb = 8;
        cfg.privacy.https_first = false;
        cfg.privacy.https_first_exempt_local = false;
        cfg.privacy.send_dnt = false;
        cfg.blocker.block_third_party_cookies = false;
        cfg.general.user_agent = "  CustomUA/1.2  ".to_string();
        let net = NetConfig::from_config(&cfg);
        assert_eq!(net.memory_cache_bytes, 4 * 1024 * 1024);
        assert_eq!(net.disk_cache_bytes, 8 * 1024 * 1024);
        assert!(!net.https_first);
        assert!(!net.https_first_exempt_local);
        assert!(!net.send_dnt);
        assert!(!net.block_third_party_cookies);
        assert_eq!(net.user_agent, "CustomUA/1.2");
        assert_eq!(net.cache_dir, Some(NetConfig::default_cache_dir()));
    }
}
