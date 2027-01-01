//! Manual AVFoundation playback smoke test (main thread, real NSWindow).
//!
//! Usage: `cargo run -p browser-platform --example media_smoke [path/to/file.mp4]`
//!
//! Loads a local H.264/AAC MP4 through [`MediaService`], attaches the
//! `AVPlayerLayer` to a real NSWindow/NSView like the browser GUI does, and
//! verifies: `Ready` metadata (duration + video size), `AVPlayerLayer`
//! `isReadyForDisplay`, `Playing`, time progression, sample-accurate seek and
//! `Ended`. Exits non-zero on failure. Not part of `cargo test` because
//! AVFoundation requires the process main thread.

use std::time::{Duration, Instant};

use browser_common::media::{MediaCommand, MediaEventKind, MediaKind};
use browser_common::{Rect, TabId};
use browser_platform::media::{MediaService, is_supported};

/// AVFoundation loads items asynchronously; pump the main run loop so the
/// GUI app's event-loop behavior is reproduced by this CLI harness.
#[cfg(target_os = "macos")]
fn pump_main_run_loop(duration: Duration) {
    use objc2_foundation::{NSDate, NSDefaultRunLoopMode, NSRunLoop};
    let run_loop = NSRunLoop::mainRunLoop();
    let date = NSDate::dateWithTimeIntervalSinceNow(duration.as_secs_f64());
    // SAFETY: `NSDefaultRunLoopMode` is a framework constant valid for the
    // process lifetime; `runMode:beforeDate:` is a main-thread NSRunLoop call.
    let mode = unsafe { NSDefaultRunLoopMode };
    let _ = run_loop.runMode_beforeDate(mode, &date);
}

#[cfg(not(target_os = "macos"))]
fn pump_main_run_loop(duration: Duration) {
    std::thread::sleep(duration);
}

/// Create a real NSWindow + NSView and attach the media overlay to it, just
/// like `browser-app` does with the winit window.
#[cfg(target_os = "macos")]
fn attach_test_view(
    service: &mut MediaService,
) -> Result<
    (
        objc2::rc::Retained<objc2_app_kit::NSWindow>,
        objc2::rc::Retained<objc2_app_kit::NSView>,
    ),
    Box<dyn std::error::Error>,
> {
    use objc2::{MainThreadMarker, MainThreadOnly};
    use objc2_app_kit::{NSBackingStoreType, NSView, NSWindow, NSWindowStyleMask};
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};
    use objc2_foundation::NSString;
    use raw_window_handle::{
        AppKitWindowHandle, HandleError, HasWindowHandle, RawWindowHandle, WindowHandle,
    };
    use std::ptr::NonNull;

    struct FakeWindow(objc2::rc::Retained<NSView>);
    impl HasWindowHandle for FakeWindow {
        fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
            let ptr = NonNull::from(&*self.0).cast::<std::ffi::c_void>();
            let raw = RawWindowHandle::AppKit(AppKitWindowHandle::new(ptr));
            // SAFETY: the NSView is owned by `self` and outlives the handle borrow.
            Ok(unsafe { WindowHandle::borrow_raw(raw) })
        }
    }
    let mtm = MainThreadMarker::new().ok_or("media smoke must run on the main thread")?;
    let rect = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(800.0, 600.0));
    // SAFETY: main-thread AppKit window creation; the window is retained in
    // the returned tuple for the duration of the smoke test.
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            rect,
            NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    window.setTitle(&NSString::from_str("media smoke"));
    let view = NSView::new(mtm);
    window.setContentView(Some(&view));
    window.makeKeyAndOrderFront(None);
    window.orderFrontRegardless();
    let fake = FakeWindow(view.clone());
    service.attach_window(&fake)?;
    Ok((window, view))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if !is_supported() {
        println!("media playback unsupported on this platform");
        return Ok(());
    }
    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| format!("{}/tests/fixtures/tiny.mp4", env!("CARGO_MANIFEST_DIR")));
    let canonical = std::fs::canonicalize(&path)?;
    let url = browser_common::Url::from_file_path(&canonical)
        .map_err(|()| "failed to convert path to file URL")?
        .to_string();
    let mut service = MediaService::new()?;
    #[cfg(target_os = "macos")]
    let (_test_window, _test_view) = attach_test_view(&mut service)?;
    let tab = TabId(1);
    let media_id = 1u64;

    let mut saw_ready = false;
    let mut saw_playing = false;
    let mut saw_seeked = false;
    let mut saw_ended = false;
    let mut max_time_ms = 0u64;
    let mut duration_ms = 0u64;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut seek_issued = false;
    let mut ready_for_display: Option<bool> = None;
    let mut geometry_ok = false;
    let start = Instant::now();
    let mut events = service.command(
        tab,
        media_id,
        MediaCommand::Load {
            url: url.clone(),
            kind: MediaKind::Video,
            volume: 0.0,
            muted: true,
            looped: false,
            rate: 1.0,
        },
    );
    // Non-zero page top (chrome height) and shorter page height exercise the
    // root/container y-flip mapping in addition to the layer frame itself.
    service.set_page_rect(Rect::new(0.0, 70.0, 800.0, 530.0), 1.0);
    service.set_active_tab(Some(tab));
    service.set_layout(tab, media_id, Rect::new(80.0, 60.0, 640.0, 360.0), true);

    while start.elapsed() < Duration::from_secs(10) {
        events.extend(service.poll());
        let mut next_events = Vec::new();
        for notification in events.drain(..) {
            println!("event: {:?}", notification.event);
            match notification.event {
                MediaEventKind::Ready {
                    duration_ms: dur,
                    width: w,
                    height: h,
                } => {
                    saw_ready = true;
                    duration_ms = dur;
                    width = w;
                    height = h;
                    next_events.extend(service.command(tab, media_id, MediaCommand::Play));
                }
                MediaEventKind::Playing => {
                    saw_playing = true;
                    let geometry = service.video_layer_geometry(tab, media_id);
                    let window_geometry = service.video_layer_geometry_in_window(tab, media_id);
                    println!("layer geometry: {geometry:?} window: {window_geometry:?}");
                    if let (Some((rect, hidden)), Some((window, window_hidden))) =
                        (geometry, window_geometry)
                    {
                        geometry_ok = !hidden
                            && !window_hidden
                            && (rect.x - 80.0).abs() < 0.5
                            && (rect.y - 60.0).abs() < 0.5
                            && (rect.width - 640.0).abs() < 0.5
                            && (rect.height - 360.0).abs() < 0.5
                            && (window.x - 80.0).abs() < 0.5
                            && (window.y - 130.0).abs() < 0.5
                            && (window.width - 640.0).abs() < 0.5
                            && (window.height - 360.0).abs() < 0.5;
                    }
                }
                MediaEventKind::TimeUpdate { time_ms } => {
                    max_time_ms = max_time_ms.max(time_ms);
                    if saw_playing && !seek_issued && time_ms >= 250 {
                        seek_issued = true;
                        println!("issuing seek to 700ms");
                        next_events.extend(service.command(
                            tab,
                            media_id,
                            MediaCommand::Seek { time_ms: 700 },
                        ));
                    }
                }
                MediaEventKind::Seeked { time_ms } => {
                    if time_ms >= 600 {
                        saw_seeked = true;
                    }
                }
                MediaEventKind::DurationChanged { duration_ms: dur } => {
                    duration_ms = dur;
                }
                MediaEventKind::Ended => saw_ended = true,
                MediaEventKind::Error { code, message } => {
                    eprintln!("media error {code}: {message}");
                    std::process::exit(1);
                }
            }
        }
        events.extend(next_events);
        if ready_for_display != Some(true) {
            let ready = service.video_ready_for_display(tab, media_id);
            if ready == Some(true) {
                ready_for_display = ready;
            }
        }
        if saw_ended {
            break;
        }
        pump_main_run_loop(Duration::from_millis(20));
    }

    println!(
        "url={url} ready={saw_ready} playing={saw_playing} seeked={saw_seeked} ended={saw_ended} duration_ms={duration_ms} size={width}x{height} max_time_ms={max_time_ms} ready_for_display={ready_for_display:?}"
    );
    let ok = saw_ready
        && saw_playing
        && saw_seeked
        && saw_ended
        && duration_ms > 500
        && width > 0
        && height > 0
        && max_time_ms >= 500
        && ready_for_display == Some(true)
        && geometry_ok;
    if !ok {
        eprintln!("media smoke test FAILED");
        std::process::exit(1);
    }
    println!("media smoke test OK");
    Ok(())
}
