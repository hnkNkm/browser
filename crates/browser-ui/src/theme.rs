//! Chrome palettes for light and dark themes.

use browser_common::Color;
use browser_platform::theme::Theme;

/// Colors used when painting Chrome UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    /// Tab strip background.
    pub tab_bar_bg: Color,
    /// Active tab background (matches the navigation bar).
    pub tab_active_bg: Color,
    /// Hovered tab background.
    pub tab_hover_bg: Color,
    /// Navigation bar and find bar background.
    pub nav_bg: Color,
    /// Borders and separators.
    pub border: Color,
    /// Primary text.
    pub text: Color,
    /// Secondary/muted text.
    pub text_muted: Color,
    /// Accent color (focus rings, active controls, progress).
    pub accent: Color,
    /// Text drawn on top of `accent`.
    pub accent_text: Color,
    /// Omnibox input background.
    pub field_bg: Color,
    /// Popover/panel surface.
    pub panel_bg: Color,
    /// Row/button hover background.
    pub hover: Color,
    /// Selected suggestion/active row background.
    pub selected: Color,
    /// Dangerous/error color.
    pub danger: Color,
    /// Warning color (insecure transport).
    pub warning: Color,
    /// Success color (secure transport, JS enabled).
    pub ok: Color,
    /// Floating status overlay background (translucent).
    pub status_bg: Color,
    /// Floating status overlay text.
    pub status_text: Color,
    /// Text selection highlight (translucent).
    pub selection: Color,
    /// Progress bar track.
    pub track: Color,
    /// Popover drop shadow.
    pub shadow: Color,
}

impl Palette {
    /// Palette for the given theme.
    pub const fn for_theme(theme: Theme) -> Self {
        match theme {
            Theme::Light => Self {
                tab_bar_bg: Color::hex(0xdee1e6),
                tab_active_bg: Color::hex(0xf1f3f5),
                tab_hover_bg: Color::hex(0xe8eaed),
                nav_bg: Color::hex(0xf1f3f5),
                border: Color::hex(0xd0d7de),
                text: Color::hex(0x1f2328),
                text_muted: Color::hex(0x57606a),
                accent: Color::hex(0x0969da),
                accent_text: Color::WHITE,
                field_bg: Color::hex(0xffffff),
                panel_bg: Color::hex(0xffffff),
                hover: Color::hex(0xeaeef2),
                selected: Color::hex(0xddf4ff),
                danger: Color::hex(0xcf222e),
                warning: Color::hex(0x9a6700),
                ok: Color::hex(0x1a7f37),
                status_bg: Color::rgba(32, 33, 36, 210),
                status_text: Color::WHITE,
                selection: Color::rgba(9, 105, 218, 82),
                track: Color::hex(0xd0d7de),
                shadow: Color::rgba(0, 0, 0, 40),
            },
            Theme::Dark => Self {
                tab_bar_bg: Color::hex(0x18191c),
                tab_active_bg: Color::hex(0x202124),
                tab_hover_bg: Color::hex(0x2c2d30),
                nav_bg: Color::hex(0x202124),
                border: Color::hex(0x3c4043),
                text: Color::hex(0xe8eaed),
                text_muted: Color::hex(0x9aa0a6),
                accent: Color::hex(0x8ab4f8),
                accent_text: Color::hex(0x0b1220),
                field_bg: Color::hex(0x292a2d),
                panel_bg: Color::hex(0x292a2d),
                hover: Color::hex(0x3c4043),
                selected: Color::hex(0x1f3a5f),
                danger: Color::hex(0xf28b82),
                warning: Color::hex(0xfdd663),
                ok: Color::hex(0x81c995),
                status_bg: Color::rgba(232, 234, 237, 218),
                status_text: Color::hex(0x202124),
                selection: Color::rgba(138, 180, 248, 92),
                track: Color::hex(0x3c4043),
                shadow: Color::rgba(0, 0, 0, 90),
            },
        }
    }

    /// Palette for the given theme.
    pub const fn new(theme: Theme) -> Self {
        Self::for_theme(theme)
    }

    /// Muted color with reduced opacity used for suspended tab contents.
    pub fn with_opacity(color: Color, opacity: f32) -> Color {
        if !opacity.is_finite() {
            return color;
        }
        let alpha = (f32::from(color.a) * opacity.clamp(0.0, 1.0)).round();
        color.with_alpha(alpha.clamp(0.0, 255.0) as u8)
    }
}
