//! Hit-test geometry captured during the most recent render pass.

use browser_common::{Point, Rect, Size, TabId};

use crate::state::UiAction;

/// Geometry of one tab in the tab strip.
#[derive(Clone, Debug, PartialEq)]
pub struct TabLayout {
    /// Tab identifier.
    pub id: TabId,
    /// Full tab hit rectangle.
    pub rect: Rect,
    /// Close button rectangle (absent for pinned/narrow tabs).
    pub close_rect: Option<Rect>,
    /// Whether the tab is pinned (compact).
    pub pinned: bool,
    /// Whether this tab is active.
    pub active: bool,
}

/// Geometry of the find bar controls.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FindLayout {
    /// Full find bar rectangle.
    pub bar: Rect,
    /// Text input field.
    pub input: Rect,
    /// Previous-match button.
    pub prev: Rect,
    /// Next-match button.
    pub next: Rect,
    /// Case-sensitivity toggle.
    pub case_toggle: Rect,
    /// Close button.
    pub close: Rect,
    /// Left edge of the query text inside the input.
    pub text_x: f32,
    /// Approximate per-character advance for click-to-cursor placement.
    pub char_width: f32,
}

/// Geometry of one row in a popover panel.
#[derive(Clone, Debug, PartialEq)]
pub struct PanelRowLayout {
    /// Row rectangle (unclipped content coordinates).
    pub rect: Rect,
    /// Row index within the source list.
    pub index: usize,
    /// Action emitted on row click.
    pub action: UiAction,
    /// Optional delete button rectangle.
    pub delete_rect: Option<Rect>,
    /// Optional delete action.
    pub delete_action: Option<UiAction>,
    /// Optional cancel button rectangle.
    pub cancel_rect: Option<Rect>,
    /// Optional cancel action.
    pub cancel_action: Option<UiAction>,
}

/// Geometry of an open popover panel.
#[derive(Clone, Debug, PartialEq)]
pub struct PanelLayout {
    /// Outer panel rectangle.
    pub rect: Rect,
    /// Scrollable list area inside the panel.
    pub list_rect: Rect,
    /// Rows intersecting the visible list area.
    pub rows: Vec<PanelRowLayout>,
    /// Applied vertical scroll offset.
    pub scroll_offset: f32,
    /// Maximum scroll offset for the current content/viewport.
    pub max_scroll: f32,
}

/// Geometry of one omnibox suggestion row.
#[derive(Clone, Debug, PartialEq)]
pub struct SuggestionRowLayout {
    /// Row rectangle.
    pub rect: Rect,
    /// Index into the suggestion list.
    pub index: usize,
    /// Exact URL navigated when clicked.
    pub url: String,
}

/// Geometry of the omnibox suggestions dropdown.
#[derive(Clone, Debug, PartialEq)]
pub struct SuggestionsLayout {
    /// Outer dropdown rectangle.
    pub rect: Rect,
    /// Suggestion rows.
    pub rows: Vec<SuggestionRowLayout>,
}

/// Complete geometry of the chrome widgets from the last render pass.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChromeLayout {
    /// Viewport size used for this layout.
    pub viewport: Size,
    /// Tab bar rectangle.
    pub tab_bar: Rect,
    /// Navigation bar rectangle.
    pub nav_bar: Rect,
    /// Find bar rectangle, when open.
    pub find_bar: Option<Rect>,
    /// New-tab `+` button.
    pub new_tab: Rect,
    /// Tabs in display order (including clipped/offscreen ones as clipped rects).
    pub tabs: Vec<TabLayout>,
    /// Back button.
    pub back: Rect,
    /// Forward button.
    pub forward: Rect,
    /// Reload/stop button.
    pub reload: Rect,
    /// Omnibox field.
    pub omnibox: Rect,
    /// Left edge of omnibox text content.
    pub omnibox_text_x: f32,
    /// Approximate per-character advance used for click-to-cursor placement.
    pub omnibox_char_width: f32,
    /// Blocker badge inside the omnibox.
    pub blocker_badge: Rect,
    /// JavaScript badge inside the omnibox.
    pub js_badge: Rect,
    /// Bookmark star button.
    pub bookmark_button: Rect,
    /// Downloads button.
    pub downloads_button: Rect,
    /// Menu button.
    pub menu_button: Rect,
    /// Loading progress line under the navigation bar (filled portion).
    pub loading_bar: Rect,
    /// Find bar controls, when open.
    pub find: Option<FindLayout>,
    /// Active popover panel, when open.
    pub panel: Option<PanelLayout>,
    /// Omnibox suggestions dropdown, when visible.
    pub suggestions: Option<SuggestionsLayout>,
    /// Floating status overlay rectangle.
    pub status: Option<Rect>,
    /// Panel scroll offset applied in this pass.
    pub scroll_offset: f32,
}

impl ChromeLayout {
    /// Tab whose full rect contains `point`.
    pub fn tab_at(&self, point: Point) -> Option<&TabLayout> {
        self.tabs.iter().find(|tab| tab.rect.contains(point))
    }

    /// Suggest row whose rect contains `point`.
    pub fn suggestion_at(&self, point: Point) -> Option<&SuggestionRowLayout> {
        let dropdown = self.suggestions.as_ref()?;
        if !dropdown.rect.contains(point) {
            return None;
        }
        dropdown.rows.iter().find(|row| row.rect.contains(point))
    }

    /// Panel row whose rect contains `point` (must be inside the panel).
    pub fn panel_row_at(&self, point: Point) -> Option<&PanelRowLayout> {
        let panel = self.panel.as_ref()?;
        if !panel.rect.contains(point) || !panel.list_rect.contains(point) {
            return None;
        }
        panel.rows.iter().find(|row| row.rect.contains(point))
    }
}
