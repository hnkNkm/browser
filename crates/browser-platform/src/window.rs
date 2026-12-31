//! Native window configuration required by the software presenter.
//!
//! `softbuffer` 0.4.8 presents macOS frames as `CGImage`s tagged with
//! `CGColorSpace::deviceRGB`. The default `NSWindow` color space does not
//! match, so CoreAnimation runs a full-frame ICC conversion on every present.
//! Matching the window color space to deviceRGB avoids that conversion
//! (see `docs/adr/0008-macos-window-color-space.md`).

use raw_window_handle::HasWindowHandle;

/// Error returned when the window color space cannot be matched to the
/// presenter's image color space.
#[derive(Debug, thiserror::Error)]
pub enum WindowColorSpaceError {
    /// The window's native handle is unavailable (for example off the main
    /// thread on macOS).
    #[error("window handle unavailable: {0}")]
    Handle(#[from] raw_window_handle::HandleError),
    /// The native handle is not an AppKit view.
    #[error("window handle is not an AppKit view")]
    UnsupportedHandle,
    /// AppKit windows may only be configured on the main thread.
    #[error("window color space must be set on the main thread")]
    NotMainThread,
    /// The AppKit view is not attached to an `NSWindow`.
    #[error("AppKit view is not attached to an NSWindow")]
    MissingWindow,
}

/// Match the window's color space to the deviceRGB `CGImage` that `softbuffer`
/// presents on macOS.
///
/// Must be called on the main thread while the window is alive, before the
/// first present. A clean no-op on non-macOS platforms.
pub fn match_window_color_space<W: HasWindowHandle + ?Sized>(
    window: &W,
) -> Result<(), WindowColorSpaceError> {
    #[cfg(target_os = "macos")]
    {
        macos::match_window_color_space(window)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = window;
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSColorSpace, NSView};
    use raw_window_handle::{AppKitWindowHandle, HasWindowHandle, RawWindowHandle};

    use super::WindowColorSpaceError;

    pub(super) fn match_window_color_space<W: HasWindowHandle + ?Sized>(
        window: &W,
    ) -> Result<(), WindowColorSpaceError> {
        // AppKit objects may only be touched on the main thread.
        let _main_thread = MainThreadMarker::new().ok_or(WindowColorSpaceError::NotMainThread)?;
        let handle = window.window_handle()?;
        let RawWindowHandle::AppKit(AppKitWindowHandle { ns_view, .. }) = handle.as_raw() else {
            return Err(WindowColorSpaceError::UnsupportedHandle);
        };
        // SAFETY: `ns_view` is the live `NSView` owned by the AppKit window
        // behind `window` (winit retains it while the window handle is alive),
        // and `MainThreadMarker::new()` above proved this is the main thread.
        // The borrow is confined to this call while `window` is borrowed.
        #[allow(unsafe_code)]
        let view = unsafe { ns_view.cast::<NSView>().as_ref() };
        let ns_window = view.window().ok_or(WindowColorSpaceError::MissingWindow)?;
        let color_space = NSColorSpace::deviceRGBColorSpace();
        ns_window.setColorSpace(Some(&color_space));
        Ok(())
    }
}
