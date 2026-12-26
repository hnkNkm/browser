//! Open files/directories with the desktop's default handler and reveal files
//! in the native file manager.

use std::path::Path;
use std::process::Command;

/// Error returned when the platform opener cannot be launched.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OpenError {
    /// Spawning the platform opener failed.
    #[error("failed to launch opener for {path}: {message}")]
    Launch { path: String, message: String },
    /// The supplied path was empty.
    #[error("cannot open an empty path")]
    EmptyPath,
}

/// Open `path` (file, directory or URL) with the OS default application.
///
/// Linux: `xdg-open`, macOS: `open`, Windows: `explorer`. The helper process is
/// spawned without waiting so the UI thread never blocks.
pub fn open_path(path: impl AsRef<Path>) -> Result<(), OpenError> {
    let path = path.as_ref();
    if path.as_os_str().is_empty() {
        return Err(OpenError::EmptyPath);
    }
    let mut command = platform_command(path, false);
    command
        .spawn()
        .map(|_child| ())
        .map_err(|error| OpenError::Launch {
            path: path.display().to_string(),
            message: error.to_string(),
        })
}

/// Reveal `path` in the OS file manager (opens the containing directory on
/// Linux, selects the item in Finder / Explorer on macOS / Windows).
pub fn reveal_dir(path: impl AsRef<Path>) -> Result<(), OpenError> {
    let path = path.as_ref();
    if path.as_os_str().is_empty() {
        return Err(OpenError::EmptyPath);
    }
    let mut command = platform_command(path, true);
    command
        .spawn()
        .map(|_child| ())
        .map_err(|error| OpenError::Launch {
            path: path.display().to_string(),
            message: error.to_string(),
        })
}

#[cfg(target_os = "macos")]
fn platform_command(path: &Path, reveal: bool) -> Command {
    let mut command = Command::new("open");
    if reveal {
        command.arg("-R");
    }
    command.arg(path);
    command
}

#[cfg(windows)]
fn platform_command(path: &Path, reveal: bool) -> Command {
    let mut command = Command::new("explorer");
    if reveal {
        command.arg(format!("/select,{}", path.display()));
    } else {
        command.arg(path);
    }
    command
}

#[cfg(not(any(target_os = "macos", windows)))]
fn platform_command(path: &Path, _reveal: bool) -> Command {
    let mut command = Command::new("xdg-open");
    command.arg(path);
    command
}
