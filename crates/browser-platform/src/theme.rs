//! OS theme detection and primary-modifier conventions.

use browser_common::Modifiers;

/// Light or dark appearance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Theme {
    /// Light appearance (default when unknown).
    #[default]
    Light,
    /// Dark appearance.
    Dark,
}

/// Returns `true` on macOS, where the primary shortcut modifier is Cmd
/// (`Super` / `meta`) rather than Ctrl.
pub const PRIMARY_MOD_IS_SUPER: bool = cfg!(target_os = "macos");

/// Returns `true` on macOS, where `Mod` shortcuts use the Cmd (Super) key.
pub const fn is_mod_key_macos() -> bool {
    PRIMARY_MOD_IS_SUPER
}

/// Whether the platform-primary shortcut modifier is pressed (Cmd on macOS,
/// Ctrl on Linux/Windows).
pub fn primary_modifier_pressed(modifiers: &Modifiers) -> bool {
    if PRIMARY_MOD_IS_SUPER {
        modifiers.meta
    } else {
        modifiers.ctrl
    }
}

/// Determine the theme from environment variables.
///
/// Checks `COLORSCHEME` then `GTK_THEME`. Values containing `dark`
/// (case-insensitive, e.g. `prefer-dark`, `Adwaita:dark`) select [`Theme::Dark`];
/// values containing `light` select [`Theme::Light`]; otherwise [`Theme::Light`]
/// is returned.
pub fn theme_from_env<F: Fn(&str) -> Option<String>>(env: F) -> Theme {
    for key in ["COLORSCHEME", "GTK_THEME"] {
        if let Some(value) = env(key) {
            let lower = value.to_ascii_lowercase();
            if lower.contains("dark") {
                return Theme::Dark;
            }
            if lower.contains("light") {
                return Theme::Light;
            }
        }
    }
    Theme::Light
}

/// Detect the current system appearance.
///
/// - Linux/other Unix: reads `COLORSCHEME` / `GTK_THEME` without spawning any
///   process (fast, safe on the UI hot path).
/// - macOS: queries `defaults read -g AppleInterfaceStyle`.
/// - Windows: queries the `AppsUseLightTheme` registry value.
pub fn system_theme() -> Theme {
    #[cfg(target_os = "macos")]
    {
        let output = std::process::Command::new("defaults")
            .args(["read", "-g", "AppleInterfaceStyle"])
            .output();
        match output {
            Ok(output) if output.status.success() => {
                let value = String::from_utf8_lossy(&output.stdout);
                if value.trim().eq_ignore_ascii_case("Dark") {
                    Theme::Dark
                } else {
                    Theme::Light
                }
            }
            _ => Theme::Light,
        }
    }
    #[cfg(windows)]
    {
        let output = std::process::Command::new("reg")
            .args([
                "query",
                r"HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
                "/v",
                "AppsUseLightTheme",
            ])
            .output();
        match output {
            Ok(output) if output.status.success() => {
                let text = String::from_utf8_lossy(&output.stdout);
                if text.contains("0x0") {
                    Theme::Dark
                } else {
                    Theme::Light
                }
            }
            _ => Theme::Light,
        }
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        theme_from_env(|key| std::env::var(key).ok())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn env_from(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: std::collections::HashMap<String, String> = pairs
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect();
        move |key| map.get(key).cloned()
    }

    #[test]
    fn theme_from_env_honours_gtk_and_colorscheme() {
        assert_eq!(theme_from_env(env_from(&[])), Theme::Light);
        assert_eq!(
            theme_from_env(env_from(&[("GTK_THEME", "Adwaita:dark")])),
            Theme::Dark
        );
        assert_eq!(
            theme_from_env(env_from(&[("GTK_THEME", "Adwaita:light")])),
            Theme::Light
        );
        assert_eq!(
            theme_from_env(env_from(&[("COLORSCHEME", "prefer-dark")])),
            Theme::Dark
        );
        assert_eq!(
            theme_from_env(env_from(&[("COLORSCHEME", "prefer-light")])),
            Theme::Light
        );
        assert_eq!(
            theme_from_env(env_from(&[("GTK_THEME", "HighContrast")])),
            Theme::Light
        );
    }

    #[test]
    fn primary_modifier_matches_platform() {
        let ctrl = Modifiers {
            ctrl: true,
            ..Modifiers::NONE
        };
        let meta = Modifiers {
            meta: true,
            ..Modifiers::NONE
        };
        assert_eq!(is_mod_key_macos(), cfg!(target_os = "macos"));
        if PRIMARY_MOD_IS_SUPER {
            assert!(primary_modifier_pressed(&meta));
            assert!(!primary_modifier_pressed(&ctrl));
        } else {
            assert!(primary_modifier_pressed(&ctrl));
            assert!(!primary_modifier_pressed(&meta));
        }
    }
}
