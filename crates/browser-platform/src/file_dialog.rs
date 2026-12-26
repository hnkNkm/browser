//! Native file-open and file-save dialogs via `rfd`.
//!
//! On Linux the `xdg-portal` backend is used (no GTK headers required). Calls
//! block the calling thread until the user picks a file or cancels; callers
//! should invoke them from the UI thread in response to a user action. If the
//! portal is unavailable or the dialog cannot be shown, `None` is returned.

use std::path::PathBuf;

/// A named extension filter for a file dialog.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileFilter {
    /// Label shown in the dialog (e.g. `"Images"`).
    pub name: String,
    /// Extensions without a leading dot (e.g. `["png", "jpg"]`).
    pub extensions: Vec<String>,
}

/// Options for [`open_file`] and [`save_file`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileDialogOptions {
    /// Dialog title.
    pub title: Option<String>,
    /// Suggested file name (used by save dialogs).
    pub default_name: Option<String>,
    /// Extension filters; an empty list allows all files.
    pub filters: Vec<FileFilter>,
}

fn build_dialog(options: &FileDialogOptions) -> rfd::FileDialog {
    let mut dialog = rfd::FileDialog::new();
    if let Some(title) = options.title.as_deref() {
        dialog = dialog.set_title(title);
    }
    if let Some(name) = options.default_name.as_deref() {
        dialog = dialog.set_file_name(name);
    }
    for filter in &options.filters {
        let extensions: Vec<&str> = filter.extensions.iter().map(String::as_str).collect();
        dialog = dialog.add_filter(&filter.name, &extensions);
    }
    dialog
}

/// Show an open-file dialog. Returns `None` on cancel or if no dialog backend
/// is available.
pub fn open_file(options: &FileDialogOptions) -> Option<PathBuf> {
    build_dialog(options).pick_file()
}

/// Show a save-file dialog. Returns `None` on cancel or if no dialog backend
/// is available.
pub fn save_file(options: &FileDialogOptions) -> Option<PathBuf> {
    build_dialog(options).save_file()
}
