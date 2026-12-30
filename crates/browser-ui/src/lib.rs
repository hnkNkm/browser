#![forbid(unsafe_code)]
//! Minimal browser chrome rendered with `browser-gfx`.
//!
//! This crate is winit-independent: it renders the tab bar, navigation bar,
//! omnibox, find bar, popovers and status overlay into a
//! [`browser_gfx::DisplayList`], and translates pointer/keyboard/text input
//! (expressed with `browser-common` types) into [`UiAction`]s for the app.
//!
//! Layout is split into small modules:
//! - [`state`]: UI state, tabs, omnibox/find editing, panels and actions.
//! - [`theme`]: light/dark palettes derived from `browser_platform::theme::Theme`.
//! - [`layout`]: hit-test geometry captured by each render pass.
//! - [`ui`]: stateful [`BrowserUi`] input handling.
//! - [`render`]: display-list generation.

mod cache;
mod layout;
mod render;
mod state;
mod text_util;
mod theme;
mod ui;

pub use cache::ChromeBuildStats;
pub use layout::{
    ChromeLayout, FindLayout, PanelLayout, PanelRowLayout, SuggestionRowLayout, SuggestionsLayout,
    TabLayout,
};
pub use state::{
    CHROME_HEIGHT, DownloadAction, DownloadRow, FIND_BAR_HEIGHT, FindUiState, MenuItem,
    NAV_BAR_HEIGHT, NEW_TAB_URL, OmniboxState, Panel, PanelRow, PanelState, SuggestionItem,
    SuggestionKind, TAB_BAR_HEIGHT, TabInfo, UiAction, UiState, content_viewport, is_new_tab_url,
    omnibox_text_for_url,
};
pub use theme::Palette;
pub use ui::{BrowserUi, mod_pressed, primary_modifiers};
