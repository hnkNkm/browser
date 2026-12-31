//! Chrome UI state, editing models, panels and actions.

use std::hash::{Hash, Hasher};

use browser_common::{ImageId, Point, Rect, SecurityState, Size, TabId};
use browser_storage::{Suggestion as StorageSuggestion, SuggestionKind as StorageSuggestionKind};

/// Height of the tab strip in logical pixels.
pub const TAB_BAR_HEIGHT: f32 = 32.0;
/// Height of the navigation bar in logical pixels.
pub const NAV_BAR_HEIGHT: f32 = 38.0;
/// Height of the find-in-page bar in logical pixels.
pub const FIND_BAR_HEIGHT: f32 = 32.0;
/// Top chrome area always reserved above the page viewport.
pub const CHROME_HEIGHT: f32 = TAB_BAR_HEIGHT + NAV_BAR_HEIGHT;

/// Maximum number of omnibox suggestions shown in the dropdown.
pub const MAX_SUGGESTIONS: usize = 8;

/// URL of the built-in new-tab page.
pub const NEW_TAB_URL: &str = "about:newtab";

/// Whether `url` refers to the built-in new-tab page.
///
/// The new-tab page keeps the omnibox input empty; its URL is rendered only as
/// muted placeholder text rather than editable input.
pub fn is_new_tab_url(url: &str) -> bool {
    let url = url.trim();
    url.eq_ignore_ascii_case(NEW_TAB_URL) || url.eq_ignore_ascii_case("about:newtab/")
}

/// Editable omnibox text for `url`, or `None` when the address bar should stay
/// empty (empty URLs and the built-in new-tab page).
pub fn omnibox_text_for_url(url: &str) -> Option<&str> {
    if url.is_empty() || is_new_tab_url(url) {
        None
    } else {
        Some(url)
    }
}

/// Page viewport rectangle below the chrome (and below the find bar when open).
///
/// Negative sizes are clamped to zero so tiny/zero viewports are safe.
pub fn content_viewport(viewport: Size, find_open: bool) -> Rect {
    let width = if viewport.width.is_finite() {
        viewport.width.max(0.0)
    } else {
        0.0
    };
    let height = if viewport.height.is_finite() {
        viewport.height.max(0.0)
    } else {
        0.0
    };
    let top = CHROME_HEIGHT + if find_open { FIND_BAR_HEIGHT } else { 0.0 };
    Rect::new(0.0, top, width, (height - top).max(0.0))
}

/// One open tab as displayed by the chrome UI.
#[derive(Clone, Debug, PartialEq)]
pub struct TabInfo {
    /// Stable tab identifier.
    pub id: TabId,
    /// Document title (may be empty).
    pub title: String,
    /// Current URL.
    pub url: String,
    /// Decoded favicon handle, when available.
    pub favicon: Option<ImageId>,
    /// Whether the tab is currently loading.
    pub loading: bool,
    /// Load progress in `0.0..=1.0`.
    pub loading_progress: f32,
    /// Tab is suspended (snapshot only; no DOM/layout in memory).
    pub suspended: bool,
    /// Tab is pinned to the left edge of the tab strip (compact, no auto-suspend).
    pub pinned: bool,
    /// Tab crashed and shows an error state.
    pub crashed: bool,
}

impl TabInfo {
    /// Create a regular, idle tab.
    pub fn new(id: TabId, title: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            id,
            title: title.into(),
            url: url.into(),
            favicon: None,
            loading: false,
            loading_progress: 0.0,
            suspended: false,
            pinned: false,
            crashed: false,
        }
    }

    /// Display title: falls back to the URL when the title is empty.
    pub fn display_title(&self) -> &str {
        if self.title.trim().is_empty() {
            &self.url
        } else {
            &self.title
        }
    }
}

/// Source category of an omnibox suggestion.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SuggestionKind {
    /// Matching bookmark.
    Bookmark,
    /// Matching history entry.
    History,
    /// Search-engine suggestion/completion.
    Search,
    /// Direct URL completion.
    Url,
}

impl SuggestionKind {
    /// Short tag drawn in the suggestion dropdown.
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Bookmark => "BM",
            Self::History => "H",
            Self::Search => "S",
            Self::Url => "U",
        }
    }
}

/// One omnibox suggestion row.
#[derive(Clone, Debug, PartialEq)]
pub struct SuggestionItem {
    /// Target URL navigated on selection.
    pub url: String,
    /// Display title (or the completion text).
    pub title: String,
    /// Origin of the suggestion.
    pub kind: SuggestionKind,
}

impl SuggestionItem {
    /// Construct a suggestion item.
    pub fn new(url: impl Into<String>, title: impl Into<String>, kind: SuggestionKind) -> Self {
        Self {
            url: url.into(),
            title: title.into(),
            kind,
        }
    }
}

impl From<StorageSuggestion> for SuggestionItem {
    fn from(value: StorageSuggestion) -> Self {
        let kind = match value.kind {
            StorageSuggestionKind::Bookmark => SuggestionKind::Bookmark,
            StorageSuggestionKind::History => SuggestionKind::History,
        };
        Self {
            url: value.url,
            title: value.title,
            kind,
        }
    }
}

/// Which popover (if any) is open.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Panel {
    /// No panel.
    #[default]
    None,
    /// Main application menu.
    Menu,
    /// Browsing history list.
    History,
    /// Bookmarks list.
    Bookmarks,
    /// Downloads list.
    Downloads,
    /// Omnibox suggestions dropdown.
    Suggestions,
}

/// Omnibox (address + search field) state.
///
/// `cursor` and `selection` are **character** indices (Unicode scalar values),
/// never byte offsets, so multi-byte text (e.g. Japanese) is always safe.
#[derive(Clone, Debug, PartialEq)]
pub struct OmniboxState {
    /// Contents of the field.
    pub text: String,
    /// Whether the field owns keyboard focus.
    pub focused: bool,
    /// Cursor position as a char index in `0..=char_count`.
    pub cursor: usize,
    /// Selected range `(start, end)` in char indices, with `start <= end`.
    pub selection: Option<(usize, usize)>,
    /// Placeholder shown while the field is empty.
    pub placeholder: String,
    /// Current suggestion list (rendered up to [`MAX_SUGGESTIONS`]).
    pub suggestions: Vec<SuggestionItem>,
    /// Keyboard/hover selected suggestion index.
    pub selected_suggestion: Option<usize>,
    /// Uncommitted IME preedit text displayed at the cursor.
    pub preedit: Option<String>,
    /// Security classification of the displayed page.
    pub security: SecurityState,
}

impl Default for OmniboxState {
    fn default() -> Self {
        Self {
            text: String::new(),
            focused: false,
            cursor: 0,
            selection: None,
            placeholder: "Search or enter address".to_string(),
            suggestions: Vec::new(),
            selected_suggestion: None,
            preedit: None,
            security: SecurityState::Internal,
        }
    }
}

impl OmniboxState {
    /// Fresh, unfocused omnibox with the default placeholder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of characters (not bytes) in the field.
    pub fn char_len(&self) -> usize {
        self.text.chars().count()
    }

    /// Byte offset for a char index, clamped to the end of the string.
    pub fn byte_index(&self, char_idx: usize) -> usize {
        char_to_byte(&self.text, char_idx)
    }

    /// Normalized selection clamped to the current text, or `None` when empty
    /// or collapsed.
    pub fn selection_range(&self) -> Option<(usize, usize)> {
        let len = self.char_len();
        let (a, b) = self.selection?;
        let a = a.min(len);
        let b = b.min(len);
        if a == b {
            None
        } else {
            Some((a.min(b), a.max(b)))
        }
    }

    /// Selected text, when a non-empty range is selected.
    pub fn selected_text(&self) -> Option<&str> {
        let (a, b) = self.selection_range()?;
        let start = self.byte_index(a);
        let end = self.byte_index(b);
        self.text.get(start..end)
    }

    fn remove_selection(&mut self) -> bool {
        let Some((a, b)) = self.selection_range() else {
            self.selection = None;
            return false;
        };
        let start = self.byte_index(a);
        let end = self.byte_index(b);
        self.text.replace_range(start..end, "");
        self.cursor = a;
        self.selection = None;
        true
    }

    /// Insert `text` at the cursor (replacing any selection), keeping the
    /// cursor in char units and clearing the IME preedit.
    pub fn insert_str(&mut self, text: &str) {
        if text.is_empty() {
            self.preedit = None;
            return;
        }
        self.remove_selection();
        let cursor = self.cursor.min(self.char_len());
        let byte = self.byte_index(cursor);
        self.text.insert_str(byte, text);
        self.cursor = cursor + text.chars().count();
        self.selection = None;
        self.preedit = None;
        self.selected_suggestion = None;
    }

    /// Delete the selection or the character before the cursor.
    pub fn backspace(&mut self) -> bool {
        if self.remove_selection() {
            self.selected_suggestion = None;
            return true;
        }
        let cursor = self.cursor.min(self.char_len());
        if cursor == 0 {
            return false;
        }
        let start = self.byte_index(cursor - 1);
        let end = self.byte_index(cursor);
        self.text.replace_range(start..end, "");
        self.cursor = cursor - 1;
        self.selection = None;
        self.selected_suggestion = None;
        true
    }

    /// Delete the selection or the character after the cursor.
    pub fn delete(&mut self) -> bool {
        if self.remove_selection() {
            self.selected_suggestion = None;
            return true;
        }
        let len = self.char_len();
        let cursor = self.cursor.min(len);
        if cursor >= len {
            return false;
        }
        let start = self.byte_index(cursor);
        let end = self.byte_index(cursor + 1);
        self.text.replace_range(start..end, "");
        self.selection = None;
        self.selected_suggestion = None;
        true
    }

    /// Move the cursor one character left, collapsing any selection.
    pub fn move_left(&mut self) {
        if let Some((a, _)) = self.selection_range() {
            self.cursor = a;
        } else {
            self.cursor = self.cursor.min(self.char_len()).saturating_sub(1);
        }
        self.selection = None;
    }

    /// Move the cursor one character right, collapsing any selection.
    pub fn move_right(&mut self) {
        if let Some((_, b)) = self.selection_range() {
            self.cursor = b;
        } else {
            let len = self.char_len();
            self.cursor = (self.cursor.min(len) + 1).min(len);
        }
        self.selection = None;
    }

    /// Move the cursor to the start of the field.
    pub fn move_home(&mut self) {
        self.cursor = 0;
        self.selection = None;
    }

    /// Move the cursor to the end of the field.
    pub fn move_end(&mut self) {
        self.cursor = self.char_len();
        self.selection = None;
    }

    /// Select the whole contents.
    pub fn select_all(&mut self) {
        let len = self.char_len();
        self.cursor = len;
        self.selection = if len == 0 { None } else { Some((0, len)) };
    }

    /// Remove all text and reset cursor/selection/preedit.
    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
        self.selection = None;
        self.preedit = None;
        self.selected_suggestion = None;
    }

    /// Replace the contents and place the cursor at the end.
    pub fn set_text(&mut self, text: impl Into<String>) {
        self.text = text.into();
        self.cursor = self.char_len();
        self.selection = None;
        self.preedit = None;
        self.selected_suggestion = None;
    }

    /// All currently visible suggestion rows (max [`MAX_SUGGESTIONS`]).
    pub fn visible_suggestions(&self) -> &[SuggestionItem] {
        let count = self.suggestions.len().min(MAX_SUGGESTIONS);
        &self.suggestions[..count]
    }

    /// The selected suggestion, if any and still in range.
    pub fn selected(&self) -> Option<&SuggestionItem> {
        let idx = self.selected_suggestion?;
        self.suggestions.get(idx)
    }

    /// Move the suggestion selection down (wrapping over the visible rows).
    pub fn select_next_suggestion(&mut self) -> bool {
        let count = self.suggestions.len().min(MAX_SUGGESTIONS);
        if count == 0 {
            self.selected_suggestion = None;
            return false;
        }
        self.selected_suggestion = match self.selected_suggestion {
            Some(idx) if idx + 1 < count => Some(idx + 1),
            Some(_) => Some(count - 1),
            None => Some(0),
        };
        true
    }

    /// Move the suggestion selection up (`None` before the first row).
    pub fn select_prev_suggestion(&mut self) -> bool {
        let count = self.suggestions.len().min(MAX_SUGGESTIONS);
        if count == 0 {
            self.selected_suggestion = None;
            return false;
        }
        self.selected_suggestion = match self.selected_suggestion {
            Some(0) => None,
            Some(idx) => Some(idx - 1),
            None => Some(count - 1),
        };
        true
    }

    /// Resolve Enter: the selected suggestion wins (exact URL navigation),
    /// otherwise the raw text is submitted for app-side normalization.
    pub fn submit(&self) -> Option<UiAction> {
        if let Some(item) = self.selected() {
            return Some(UiAction::NavigateUrl(item.url.clone()));
        }
        if self.text.trim().is_empty() {
            None
        } else {
            Some(UiAction::Navigate(self.text.clone()))
        }
    }
}

/// Find-in-page bar state. `cursor` is a char index.
#[derive(Clone, Debug, PartialEq)]
pub struct FindUiState {
    /// Search query.
    pub query: String,
    /// Case-sensitive matching toggle.
    pub case_sensitive: bool,
    /// Zero-based index of the current match.
    pub current: usize,
    /// Total number of matches.
    pub total: usize,
    /// Whether the find input owns keyboard focus.
    pub focused: bool,
    /// Cursor position as a char index in `0..=char_count`.
    pub cursor: usize,
    /// Selected range `(start, end)` in char indices.
    pub selection: Option<(usize, usize)>,
    /// Uncommitted IME preedit text.
    pub preedit: Option<String>,
}

impl Default for FindUiState {
    fn default() -> Self {
        Self {
            query: String::new(),
            case_sensitive: false,
            current: 0,
            total: 0,
            focused: true,
            cursor: 0,
            selection: None,
            preedit: None,
        }
    }
}

impl FindUiState {
    /// A focused, empty find bar.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of characters in the query.
    pub fn char_len(&self) -> usize {
        self.query.chars().count()
    }

    /// Byte offset for a char index, clamped to the query length.
    pub fn byte_index(&self, char_idx: usize) -> usize {
        char_to_byte(&self.query, char_idx)
    }

    /// Normalized selection clamped to the query.
    pub fn selection_range(&self) -> Option<(usize, usize)> {
        let len = self.char_len();
        let (a, b) = self.selection?;
        let a = a.min(len);
        let b = b.min(len);
        if a == b {
            None
        } else {
            Some((a.min(b), a.max(b)))
        }
    }

    fn remove_selection(&mut self) -> bool {
        let Some((a, b)) = self.selection_range() else {
            self.selection = None;
            return false;
        };
        let start = self.byte_index(a);
        let end = self.byte_index(b);
        self.query.replace_range(start..end, "");
        self.cursor = a;
        self.selection = None;
        true
    }

    /// Insert text at the cursor (replacing selection).
    pub fn insert_str(&mut self, text: &str) {
        if text.is_empty() {
            self.preedit = None;
            return;
        }
        self.remove_selection();
        let cursor = self.cursor.min(self.char_len());
        let byte = self.byte_index(cursor);
        self.query.insert_str(byte, text);
        self.cursor = cursor + text.chars().count();
        self.selection = None;
        self.preedit = None;
    }

    /// Delete the selection or the character before the cursor.
    pub fn backspace(&mut self) -> bool {
        if self.remove_selection() {
            return true;
        }
        let cursor = self.cursor.min(self.char_len());
        if cursor == 0 {
            return false;
        }
        let start = self.byte_index(cursor - 1);
        let end = self.byte_index(cursor);
        self.query.replace_range(start..end, "");
        self.cursor = cursor - 1;
        self.selection = None;
        true
    }

    /// Delete the selection or the character after the cursor.
    pub fn delete(&mut self) -> bool {
        if self.remove_selection() {
            return true;
        }
        let len = self.char_len();
        let cursor = self.cursor.min(len);
        if cursor >= len {
            return false;
        }
        let start = self.byte_index(cursor);
        let end = self.byte_index(cursor + 1);
        self.query.replace_range(start..end, "");
        self.selection = None;
        true
    }

    /// Move the cursor one character left.
    pub fn move_left(&mut self) {
        if let Some((a, _)) = self.selection_range() {
            self.cursor = a;
        } else {
            self.cursor = self.cursor.min(self.char_len()).saturating_sub(1);
        }
        self.selection = None;
    }

    /// Move the cursor one character right.
    pub fn move_right(&mut self) {
        if let Some((_, b)) = self.selection_range() {
            self.cursor = b;
        } else {
            let len = self.char_len();
            self.cursor = (self.cursor.min(len) + 1).min(len);
        }
        self.selection = None;
    }

    /// Move the cursor to the start.
    pub fn move_home(&mut self) {
        self.cursor = 0;
        self.selection = None;
    }

    /// Move the cursor to the end.
    pub fn move_end(&mut self) {
        self.cursor = self.char_len();
        self.selection = None;
    }

    /// Select the whole query.
    pub fn select_all(&mut self) {
        let len = self.char_len();
        self.cursor = len;
        self.selection = if len == 0 { None } else { Some((0, len)) };
    }

    /// Clear the query.
    pub fn clear(&mut self) {
        self.query.clear();
        self.cursor = 0;
        self.selection = None;
        self.preedit = None;
    }
}

fn char_to_byte(s: &str, char_idx: usize) -> usize {
    if char_idx == 0 {
        return 0;
    }
    s.char_indices()
        .nth(char_idx)
        .map(|(idx, _)| idx)
        .unwrap_or(s.len())
}

/// One row in a history/bookmarks panel list.
#[derive(Clone, Debug, PartialEq)]
pub struct PanelRow {
    /// Primary label (title).
    pub label: String,
    /// Secondary detail (URL/date).
    pub detail: String,
    /// Action emitted when the row is clicked.
    pub action: UiAction,
    /// Optional delete button action drawn at the right of the row.
    pub delete_action: Option<UiAction>,
}

impl PanelRow {
    /// Construct a row without a delete button.
    pub fn new(label: impl Into<String>, detail: impl Into<String>, action: UiAction) -> Self {
        Self {
            label: label.into(),
            detail: detail.into(),
            action,
            delete_action: None,
        }
    }

    /// Attach a delete button action to the row.
    #[must_use]
    pub fn with_delete(mut self, action: UiAction) -> Self {
        self.delete_action = Some(action);
        self
    }
}

/// Side-effect action for a download row button.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DownloadAction {
    /// Cancel an in-progress download.
    Cancel,
    /// Open the downloaded file.
    Open,
    /// Reveal the file in the OS file manager.
    ShowInFolder,
}

/// One row in the downloads panel.
#[derive(Clone, Debug, PartialEq)]
pub struct DownloadRow {
    /// Download id (used by [`UiAction::DownloadAction`]).
    pub id: u64,
    /// File name shown in the row.
    pub filename: String,
    /// Progress in `0.0..=1.0`; `None` is indeterminate/unknown.
    pub progress: Option<f32>,
    /// Status label (e.g. "Downloading", "Completed", "Failed").
    pub status: String,
    /// Action emitted when the row is clicked.
    pub action: UiAction,
    /// Optional cancel action for in-progress downloads.
    pub cancel_action: Option<UiAction>,
}

impl DownloadRow {
    /// Construct a download row with a progress fraction (`0.0..=1.0`).
    pub fn new(
        id: u64,
        filename: impl Into<String>,
        progress: Option<f32>,
        status: impl Into<String>,
        action: UiAction,
    ) -> Self {
        Self {
            id,
            filename: filename.into(),
            progress: progress.map(|p| p.clamp(0.0, 1.0)),
            status: status.into(),
            action,
            cancel_action: None,
        }
    }

    /// Attach a cancel button action.
    #[must_use]
    pub fn with_cancel(mut self, action: UiAction) -> Self {
        self.cancel_action = Some(action);
        self
    }
}

/// One entry in the main menu popover.
#[derive(Clone, Debug, PartialEq)]
pub struct MenuItem {
    /// Menu label.
    pub label: String,
    /// Action emitted when clicked.
    pub action: UiAction,
}

impl MenuItem {
    /// Construct a menu entry.
    pub fn new(label: impl Into<String>, action: UiAction) -> Self {
        Self {
            label: label.into(),
            action,
        }
    }
}

/// Data backing the popover panels. The app owns and updates this data; the UI
/// only renders it and emits the stored actions.
#[derive(Clone, Debug, PartialEq)]
pub struct PanelState {
    /// History rows.
    pub history: Vec<PanelRow>,
    /// Bookmark rows.
    pub bookmarks: Vec<PanelRow>,
    /// Download rows.
    pub downloads: Vec<DownloadRow>,
    /// Main menu rows.
    pub menu: Vec<MenuItem>,
}

impl Default for PanelState {
    fn default() -> Self {
        Self {
            history: Vec::new(),
            bookmarks: Vec::new(),
            downloads: Vec::new(),
            menu: default_menu_items(),
        }
    }
}

impl PanelState {
    /// Default menu popover entries (new tab, history, bookmarks, downloads,
    /// settings, memory, zoom controls, quit).
    pub fn default_menu() -> Vec<MenuItem> {
        default_menu_items()
    }
}

fn default_menu_items() -> Vec<MenuItem> {
    vec![
        MenuItem::new("New tab", UiAction::NewTab { url: None }),
        MenuItem::new("History", UiAction::OpenPanel(Panel::History)),
        MenuItem::new("Bookmarks", UiAction::OpenPanel(Panel::Bookmarks)),
        MenuItem::new("Downloads", UiAction::OpenPanel(Panel::Downloads)),
        MenuItem::new("Settings", UiAction::OpenSettings),
        MenuItem::new("Memory", UiAction::OpenMemory),
        MenuItem::new("Zoom in", UiAction::ZoomIn),
        MenuItem::new("Zoom out", UiAction::ZoomOut),
        MenuItem::new("Reset zoom", UiAction::ZoomReset),
        MenuItem::new("Quit", UiAction::Quit),
    ]
}

/// Actions produced by the chrome UI for the application to execute.
#[derive(Clone, Debug, PartialEq)]
pub enum UiAction {
    /// Open a new tab, optionally navigating to `url` (None = homepage/newtab).
    NewTab { url: Option<String> },
    /// Close the tab with this id.
    CloseTab(TabId),
    /// Make the tab with this id active.
    SelectTab(TabId),
    /// Activate the next tab (wrapping).
    NextTab,
    /// Activate the previous tab (wrapping).
    PrevTab,
    /// Move the active tab to the zero-based position `usize`.
    MoveTabTo(usize),
    /// Reopen the most recently closed tab.
    UndoCloseTab,
    /// Pin/unpin a tab.
    PinTab(TabId, bool),
    /// Navigate the active tab from raw omnibox input (app normalizes URL vs search).
    Navigate(String),
    /// Navigate the active tab to an exact URL.
    NavigateUrl(String),
    /// Open a URL in a new tab.
    OpenUrlInNewTab { url: String, background: bool },
    /// Navigate back in the active tab.
    Back,
    /// Navigate forward in the active tab.
    Forward,
    /// Reload the active tab (cache allowed).
    Reload,
    /// Reload the active tab bypassing the HTTP cache.
    ReloadIgnoringCache,
    /// Stop loading the active tab.
    Stop,
    /// Focus the omnibox (app may also select all).
    FocusOmnibox,
    /// Blur the omnibox.
    BlurOmnibox,
    /// Toggle the bookmark for the active tab URL.
    ToggleBookmark,
    /// Toggle blocker for the active tab's host.
    ToggleBlockerForHost,
    /// Toggle JavaScript for the active tab's host.
    ToggleJsForHost,
    /// Open the find-in-page bar.
    OpenFind,
    /// Close the find-in-page bar.
    CloseFind,
    /// Find query changed (incremental search).
    FindQuery(String),
    /// Jump to the next match.
    FindNext,
    /// Jump to the previous match.
    FindPrev,
    /// Toggle case-sensitive search.
    FindToggleCase,
    /// Increase page zoom.
    ZoomIn,
    /// Decrease page zoom.
    ZoomOut,
    /// Reset page zoom to 100%.
    ZoomReset,
    /// Open a popover panel.
    OpenPanel(Panel),
    /// Close the current popover panel.
    ClosePanel,
    /// Navigate to the internal settings page.
    OpenSettings,
    /// Navigate to the internal memory report page.
    OpenMemory,
    /// Open the downloads directory in the OS file manager.
    OpenDownloadsDir,
    /// Quit the browser.
    Quit,
    /// Copy the omnibox address/URL to the clipboard.
    CopyAddress,
    /// Select all text in the omnibox.
    SelectAllOmnibox,
    /// Request a tab context menu at the given screen point.
    TabContextMenu(TabId, Point),
    /// Omnibox text changed (app fetches suggestions asynchronously).
    OmniboxTextChanged(String),
    /// Action on a download row (cancel/open/reveal).
    DownloadAction { id: u64, action: DownloadAction },
    /// Delete a single history entry.
    DeleteHistory(String),
}

impl UiAction {
    /// Convenience constructor for [`UiAction::NewTab`] without a URL.
    pub const fn new_tab() -> Self {
        Self::NewTab { url: None }
    }
}

fn hash_point<H: Hasher>(point: Point, state: &mut H) {
    let x = if point.x == 0.0 { 0.0 } else { point.x };
    let y = if point.y == 0.0 { 0.0 } else { point.y };
    x.to_bits().hash(state);
    y.to_bits().hash(state);
}

impl Hash for UiAction {
    fn hash<H: Hasher>(&self, state: &mut H) {
        std::mem::discriminant(self).hash(state);
        match self {
            Self::NewTab { url } => url.hash(state),
            Self::CloseTab(id) | Self::SelectTab(id) => id.hash(state),
            Self::NextTab
            | Self::PrevTab
            | Self::UndoCloseTab
            | Self::Back
            | Self::Forward
            | Self::Reload
            | Self::ReloadIgnoringCache
            | Self::Stop
            | Self::FocusOmnibox
            | Self::BlurOmnibox
            | Self::ToggleBookmark
            | Self::ToggleBlockerForHost
            | Self::ToggleJsForHost
            | Self::OpenFind
            | Self::CloseFind
            | Self::FindNext
            | Self::FindPrev
            | Self::FindToggleCase
            | Self::ZoomIn
            | Self::ZoomOut
            | Self::ZoomReset
            | Self::ClosePanel
            | Self::OpenSettings
            | Self::OpenMemory
            | Self::OpenDownloadsDir
            | Self::Quit
            | Self::CopyAddress
            | Self::SelectAllOmnibox => {}
            Self::MoveTabTo(index) => index.hash(state),
            Self::PinTab(id, pinned) => {
                id.hash(state);
                pinned.hash(state);
            }
            Self::Navigate(text)
            | Self::NavigateUrl(text)
            | Self::FindQuery(text)
            | Self::OmniboxTextChanged(text)
            | Self::DeleteHistory(text) => text.hash(state),
            Self::OpenUrlInNewTab { url, background } => {
                url.hash(state);
                background.hash(state);
            }
            Self::OpenPanel(panel) => panel.hash(state),
            Self::TabContextMenu(id, point) => {
                id.hash(state);
                hash_point(*point, state);
            }
            Self::DownloadAction { id, action } => {
                id.hash(state);
                action.hash(state);
            }
        }
    }
}

/// Complete UI state required to render chrome and resolve input.
#[derive(Clone, Debug, PartialEq)]
pub struct UiState {
    /// Open tabs in display order.
    pub tabs: Vec<TabInfo>,
    /// Active tab id, if any.
    pub active_tab: Option<TabId>,
    /// Omnibox state.
    pub omnibox: OmniboxState,
    /// Find bar state; `None` when closed.
    pub find: Option<FindUiState>,
    /// URL hovered by the page (floating bottom-left status).
    pub status_url: Option<String>,
    /// Blocked requests for the active tab.
    pub blocked_count: u32,
    /// Whether JavaScript is enabled for the active tab.
    pub js_enabled: bool,
    /// Whether the active page is bookmarked.
    pub bookmark_active: bool,
    /// Whether the active tab is loading.
    pub loading: bool,
    /// Active tab load progress in `0.0..=1.0`.
    pub loading_progress: f32,
    /// Security classification of the active page.
    pub security: SecurityState,
    /// Active page zoom factor (`1.0` = 100%).
    pub zoom: f32,
    /// In-progress downloads `(active_count, total_count)`.
    pub downloads_progress: Option<(usize, usize)>,
    /// Currently open popover panel.
    pub panel: Panel,
    /// Data for panels/popovers.
    pub panel_state: PanelState,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            tabs: Vec::new(),
            active_tab: None,
            omnibox: OmniboxState::default(),
            find: None,
            status_url: None,
            blocked_count: 0,
            js_enabled: false,
            bookmark_active: false,
            loading: false,
            loading_progress: 0.0,
            security: SecurityState::Internal,
            zoom: 1.0,
            downloads_progress: None,
            panel: Panel::None,
            panel_state: PanelState::default(),
        }
    }
}

impl UiState {
    /// Empty state with the default menu populated.
    pub fn new() -> Self {
        Self::default()
    }

    /// The active tab, if `active_tab` refers to an open tab.
    pub fn active_tab_info(&self) -> Option<&TabInfo> {
        let id = self.active_tab?;
        self.tabs.iter().find(|tab| tab.id == id)
    }

    /// Index of the active tab in `tabs`.
    pub fn active_tab_index(&self) -> Option<usize> {
        let id = self.active_tab?;
        self.tabs.iter().position(|tab| tab.id == id)
    }

    /// URL to display as editable omnibox text for the active tab.
    ///
    /// Returns `None` for the built-in new-tab page so the omnibox stays empty
    /// and shows placeholder text instead of treating `about:newtab` as input.
    pub fn active_omnibox_url(&self) -> Option<&str> {
        omnibox_text_for_url(self.active_tab_info()?.url.as_str())
    }

    /// Placeholder text to draw in an empty omnibox.
    ///
    /// The built-in new-tab page shows its internal URL as a muted placeholder;
    /// other states use [`OmniboxState::placeholder`].
    pub fn omnibox_placeholder(&self) -> &str {
        match self.active_tab_info() {
            Some(tab) if is_new_tab_url(&tab.url) => tab.url.as_str(),
            _ => self.omnibox.placeholder.as_str(),
        }
    }

    /// Synchronize the unfocused omnibox input with the active tab URL.
    ///
    /// Does nothing while the omnibox is focused. Returns whether the input
    /// text changed.
    pub fn sync_omnibox_from_active(&mut self) -> bool {
        if self.omnibox.focused {
            return false;
        }
        let text = self.active_omnibox_url().unwrap_or("").to_string();
        if self.omnibox.text == text {
            return false;
        }
        self.omnibox.set_text(text);
        true
    }

    /// Replace/insert the active tab's display title.
    pub fn set_active_title(&mut self, title: impl Into<String>) {
        let title = title.into();
        if let Some(id) = self.active_tab
            && let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == id)
        {
            tab.title = title;
        }
    }

    /// Replace/insert the active tab's URL.
    pub fn set_active_url(&mut self, url: impl Into<String>) {
        let url = url.into();
        if let Some(id) = self.active_tab
            && let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == id)
        {
            tab.url = url;
        }
    }
}
