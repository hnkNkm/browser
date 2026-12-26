//! OS-conformant application directories (docs/07).
//!
//! Linux / other Unix: XDG Base Directory environment variables with `$HOME`
//! fallbacks. macOS: `~/Library/Application Support/browser` for config and
//! data, `~/Library/Caches/browser` for cache. Windows: `%APPDATA%` for config
//! and data, `%LOCALAPPDATA%` for cache.
//!
//! The `*_from_env` variants accept an environment lookup closure so path
//! resolution is unit-testable without mutating process environment.

use browser_common::app_info::DIR_NAME;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy)]
enum DirKind {
    Config,
    Data,
    Cache,
}

fn env_non_empty<F: Fn(&str) -> Option<OsString>>(env: &F, key: &str) -> Option<OsString> {
    env(key).filter(|value| !value.is_empty())
}

fn home_dir<F: Fn(&str) -> Option<OsString>>(env: &F) -> PathBuf {
    env_non_empty(env, "HOME")
        .or_else(|| env_non_empty(env, "USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

#[cfg(not(any(target_os = "macos", windows)))]
fn xdg_base<F: Fn(&str) -> Option<OsString>>(
    env: &F,
    xdg_key: &str,
    fallback_components: &[&str],
) -> PathBuf {
    if let Some(value) = env_non_empty(env, xdg_key) {
        let path = PathBuf::from(value);
        // XDG spec: relative paths in XDG_*_HOME are invalid and ignored.
        if path.is_absolute() {
            return path;
        }
    }
    let mut path = home_dir(env);
    for component in fallback_components {
        path.push(component);
    }
    path
}

#[cfg(target_os = "macos")]
fn base_dir_from_env<F: Fn(&str) -> Option<OsString>>(env: F, kind: DirKind) -> PathBuf {
    let home = home_dir(&env);
    match kind {
        DirKind::Config | DirKind::Data => home
            .join("Library")
            .join("Application Support")
            .join(DIR_NAME),
        DirKind::Cache => home.join("Library").join("Caches").join(DIR_NAME),
    }
}

#[cfg(windows)]
fn base_dir_from_env<F: Fn(&str) -> Option<OsString>>(env: F, kind: DirKind) -> PathBuf {
    let home = home_dir(&env);
    match kind {
        DirKind::Config => env_non_empty(&env, "APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Roaming"))
            .join(DIR_NAME)
            .join("config"),
        DirKind::Data => env_non_empty(&env, "APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Roaming"))
            .join(DIR_NAME)
            .join("data"),
        DirKind::Cache => env_non_empty(&env, "LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Local"))
            .join(DIR_NAME)
            .join("cache"),
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
fn base_dir_from_env<F: Fn(&str) -> Option<OsString>>(env: F, kind: DirKind) -> PathBuf {
    match kind {
        DirKind::Config => xdg_base(&env, "XDG_CONFIG_HOME", &[".config"]).join(DIR_NAME),
        DirKind::Data => xdg_base(&env, "XDG_DATA_HOME", &[".local", "share"]).join(DIR_NAME),
        DirKind::Cache => xdg_base(&env, "XDG_CACHE_HOME", &[".cache"]).join(DIR_NAME),
    }
}

/// Configuration directory (`config.toml` lives here).
pub fn config_dir() -> PathBuf {
    config_dir_from_env(|key| std::env::var_os(key))
}

/// Data directory (SQLite database, filter lists).
pub fn data_dir() -> PathBuf {
    data_dir_from_env(|key| std::env::var_os(key))
}

/// Cache directory (HTTP disk cache, blocker binary index).
pub fn cache_dir() -> PathBuf {
    cache_dir_from_env(|key| std::env::var_os(key))
}

/// Downloads directory.
///
/// Uses `custom` when it is non-empty. Otherwise resolves the OS standard
/// Downloads directory: on Linux `/proc`-free XDG user-dirs parsing of
/// `user-dirs.dirs` / `XDG_DOWNLOAD_DIR` with `$HOME/Downloads` fallback; on
/// macOS and Windows `$HOME/Downloads` / `%USERPROFILE%\Downloads`.
pub fn download_dir(custom: Option<&str>) -> PathBuf {
    if let Some(dir) = custom_dir(custom) {
        return dir;
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    if let Some(dir) = xdg_user_download_dir() {
        return dir;
    }
    download_dir_from_env(None, |key| std::env::var_os(key))
}

/// Testable variant of [`config_dir`].
pub fn config_dir_from_env<F: Fn(&str) -> Option<OsString>>(env: F) -> PathBuf {
    base_dir_from_env(env, DirKind::Config)
}

/// Testable variant of [`data_dir`].
pub fn data_dir_from_env<F: Fn(&str) -> Option<OsString>>(env: F) -> PathBuf {
    base_dir_from_env(env, DirKind::Data)
}

/// Testable variant of [`cache_dir`].
pub fn cache_dir_from_env<F: Fn(&str) -> Option<OsString>>(env: F) -> PathBuf {
    base_dir_from_env(env, DirKind::Cache)
}

/// Testable variant of [`download_dir`] that does not read `user-dirs.dirs`.
pub fn download_dir_from_env<F: Fn(&str) -> Option<OsString>>(
    custom: Option<&str>,
    env: F,
) -> PathBuf {
    if let Some(dir) = custom_dir(custom) {
        return dir;
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        if let Some(value) = env_non_empty(&env, "XDG_DOWNLOAD_DIR") {
            let path = PathBuf::from(value);
            if path.is_absolute() {
                return path;
            }
        }
    }
    home_dir(&env).join("Downloads")
}

fn custom_dir(custom: Option<&str>) -> Option<PathBuf> {
    custom
        .map(str::trim)
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
}

#[cfg(not(any(target_os = "macos", windows)))]
fn xdg_user_download_dir() -> Option<PathBuf> {
    let env = |key: &str| std::env::var_os(key);
    let config_home = xdg_base(&env, "XDG_CONFIG_HOME", &[".config"]);
    let contents = std::fs::read_to_string(config_home.join("user-dirs.dirs")).ok()?;
    let home = home_dir(&env);
    for line in contents.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("XDG_DOWNLOAD_DIR=") else {
            continue;
        };
        let value = rest.trim().trim_matches('"');
        if let Some(relative) = value.strip_prefix("$HOME/") {
            let path = home.join(relative);
            if path.is_absolute() {
                return Some(path);
            }
        } else {
            let path = PathBuf::from(value);
            if path.is_absolute() {
                return Some(path);
            }
        }
    }
    None
}

/// Create `path` and all missing parents, returning the path for chaining.
pub fn ensure_dir(path: impl AsRef<Path>) -> std::io::Result<PathBuf> {
    let path = path.as_ref();
    std::fs::create_dir_all(path)?;
    Ok(path.to_path_buf())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env_from(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let map: HashMap<String, OsString> = pairs
            .iter()
            .map(|(key, value)| ((*key).to_string(), OsString::from(value)))
            .collect();
        move |key| map.get(key).cloned()
    }

    #[cfg(not(any(target_os = "macos", windows)))]
    #[test]
    fn xdg_dirs_use_env_and_home_fallback() {
        let env = env_from(&[
            ("XDG_CONFIG_HOME", "/xdg/config"),
            ("XDG_DATA_HOME", "/xdg/data"),
            ("XDG_CACHE_HOME", "/xdg/cache"),
            ("HOME", "/home/tester"),
        ]);
        assert_eq!(
            config_dir_from_env(&env),
            PathBuf::from("/xdg/config/browser")
        );
        assert_eq!(data_dir_from_env(&env), PathBuf::from("/xdg/data/browser"));
        assert_eq!(
            cache_dir_from_env(&env),
            PathBuf::from("/xdg/cache/browser")
        );

        let fallback = env_from(&[("HOME", "/home/tester")]);
        assert_eq!(
            config_dir_from_env(&fallback),
            PathBuf::from("/home/tester/.config/browser")
        );
        assert_eq!(
            data_dir_from_env(&fallback),
            PathBuf::from("/home/tester/.local/share/browser")
        );
        assert_eq!(
            cache_dir_from_env(&fallback),
            PathBuf::from("/home/tester/.cache/browser")
        );

        // Relative XDG paths are ignored in favor of the HOME fallback.
        let relative = env_from(&[
            ("XDG_CONFIG_HOME", "relative/config"),
            ("XDG_DATA_HOME", "relative/data"),
            ("HOME", "/home/tester"),
        ]);
        assert_eq!(
            config_dir_from_env(&relative),
            PathBuf::from("/home/tester/.config/browser")
        );
        assert_eq!(
            data_dir_from_env(&relative),
            PathBuf::from("/home/tester/.local/share/browser")
        );

        // Empty XDG values are treated as unset.
        let empty = env_from(&[("XDG_CACHE_HOME", ""), ("HOME", "/home/tester")]);
        assert_eq!(
            cache_dir_from_env(&empty),
            PathBuf::from("/home/tester/.cache/browser")
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_dirs_match_library_convention() {
        let env = env_from(&[("HOME", "/Users/tester")]);
        assert_eq!(
            config_dir_from_env(&env),
            PathBuf::from("/Users/tester/Library/Application Support/browser")
        );
        assert_eq!(
            data_dir_from_env(&env),
            PathBuf::from("/Users/tester/Library/Application Support/browser")
        );
        assert_eq!(
            cache_dir_from_env(&env),
            PathBuf::from("/Users/tester/Library/Caches/browser")
        );
    }

    #[test]
    fn download_dir_custom_and_fallback() {
        let env = env_from(&[("HOME", "/home/tester")]);
        assert_eq!(
            download_dir_from_env(Some("/data/dl"), &env),
            PathBuf::from("/data/dl")
        );
        assert_eq!(
            download_dir_from_env(Some("  "), &env),
            PathBuf::from("/home/tester/Downloads")
        );
        assert_eq!(
            download_dir_from_env(None, &env),
            PathBuf::from("/home/tester/Downloads")
        );

        #[cfg(not(any(target_os = "macos", windows)))]
        {
            let with_xdg = env_from(&[
                ("HOME", "/home/tester"),
                ("XDG_DOWNLOAD_DIR", "/mnt/downloads"),
            ]);
            assert_eq!(
                download_dir_from_env(None, &with_xdg),
                PathBuf::from("/mnt/downloads")
            );
        }
    }

    #[test]
    fn ensure_dir_creates_nested_directories() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let base = std::env::temp_dir().join(format!(
            "browser-platform-test-{}-{nanos}",
            std::process::id()
        ));
        let nested = base.join("a").join("b");
        let created = ensure_dir(&nested).unwrap();
        assert_eq!(created, nested);
        assert!(nested.is_dir());
        assert!(ensure_dir(&nested).is_ok());
        let _ = std::fs::remove_dir_all(&base);
    }
}
