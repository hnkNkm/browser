//! Manual AVFoundation MSE smoke test (main thread, real NSWindow).
//!
//! Usage: `cargo run -p browser-platform --example mse_smoke [fixtures_dir]`
//!
//! Drives [`MediaService`] with MSE commands (`MseLoad`/`MseInit`/`MseAppend`/
//! `MseEnd`) for muxed and separate video/audio fragmented MP4 fixtures and
//! verifies Ready/Playing/seek/Ended, `AVPlayerLayer.isReadyForDisplay`, and
//! layer geometry. Exits non-zero on failure. Not part of `cargo test` because
//! AVFoundation requires the process main thread.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use browser_common::media::{MediaCommand, MediaEventKind, MediaKind, MseStreamKind};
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
    let mtm = MainThreadMarker::new().ok_or("mse smoke must run on the main thread")?;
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
    window.setTitle(&NSString::from_str("mse smoke"));
    let view = NSView::new(mtm);
    window.setContentView(Some(&view));
    window.makeKeyAndOrderFront(None);
    window.orderFrontRegardless();
    let fake = FakeWindow(view.clone());
    service.attach_window(&fake)?;
    Ok((window, view))
}

struct Case {
    name: &'static str,
    init: Vec<(MseStreamKind, Vec<u8>, bool, bool, String)>,
    segments: Vec<(MseStreamKind, Vec<u8>, u64, u64)>,
}

fn read(dir: &Path, name: &str) -> Vec<u8> {
    match std::fs::read(dir.join(name)) {
        Ok(bytes) => bytes,
        Err(error) => {
            eprintln!("failed to read fixture {name}: {error}");
            std::process::exit(1);
        }
    }
}

fn run_case(
    service: &mut MediaService,
    tab: TabId,
    media_id: u64,
    case: Case,
) -> Result<(), String> {
    let mut events = service.command(
        tab,
        media_id,
        MediaCommand::MseLoad {
            kind: MediaKind::Video,
            volume: 0.0,
            muted: true,
            looped: false,
            rate: 1.0,
        },
    );
    for (stream, data, has_video, has_audio, codecs) in case.init {
        events.extend(service.command(
            tab,
            media_id,
            MediaCommand::MseInit {
                stream,
                data,
                has_video,
                has_audio,
                codecs,
            },
        ));
    }
    for (stream, data, start_ms, duration_ms) in case.segments {
        events.extend(service.command(
            tab,
            media_id,
            MediaCommand::MseAppend {
                stream,
                data,
                start_ms,
                duration_ms,
            },
        ));
    }
    events.extend(service.command(tab, media_id, MediaCommand::MseEnd { error: None }));
    service.set_layout(tab, media_id, Rect::new(80.0, 60.0, 640.0, 360.0), true);
    let start = Instant::now();
    let mut saw_ready = false;
    let mut saw_playing = false;
    let mut saw_seeked = false;
    let mut saw_ended = false;
    let mut seek_issued = false;
    let mut duration_ms = 0u64;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut max_time_ms = 0u64;
    let mut ready_for_display: Option<bool> = None;
    let mut geometry_ok = false;
    let mut audio_ok = false;
    let mut frame_ok = false;
    let mut frame_stats: Option<(u32, u32, usize, usize)> = None;
    while start.elapsed() < Duration::from_secs(12) {
        events.extend(service.poll());
        let mut next_events = Vec::new();
        for notification in events.drain(..) {
            println!("[{}] event: {:?}", case.name, notification.event);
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
                    let enabled = service.enable_video_output(tab, media_id);
                    let tracks = service.track_kinds(tab, media_id);
                    println!(
                        "[{}] tracks={tracks:?} video_output_enabled={enabled}",
                        case.name
                    );
                    audio_ok = tracks.iter().any(|kind| kind == "audio")
                        && tracks.iter().any(|kind| kind == "video");
                    next_events.extend(service.command(tab, media_id, MediaCommand::Play));
                }
                MediaEventKind::DurationChanged { duration_ms: dur } => {
                    duration_ms = dur;
                }
                MediaEventKind::Playing => {
                    saw_playing = true;
                    let geometry = service.video_layer_geometry(tab, media_id);
                    let window_geometry = service.video_layer_geometry_in_window(tab, media_id);
                    println!(
                        "[{}] layer geometry: {geometry:?} window: {window_geometry:?}",
                        case.name
                    );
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
                    if saw_playing
                        && !frame_ok
                        && time_ms >= 200
                        && let Some((w, h, bgra)) =
                            service.capture_video_frame_bgra(tab, media_id, time_ms)
                    {
                        let pixels = (w as usize) * (h as usize);
                        let mut non_black = 0usize;
                        for chunk in bgra.as_chunks::<4>().0 {
                            if chunk[0] > 8 || chunk[1] > 8 || chunk[2] > 8 {
                                non_black += 1;
                            }
                        }
                        frame_stats = Some((w, h, non_black, pixels));
                        frame_ok = w == 640 && h == 360 && non_black * 2 > pixels;
                        println!(
                            "[{}] frame {w}x{h} non_black={non_black}/{pixels}",
                            case.name
                        );
                    }
                    if saw_playing && !seek_issued && time_ms >= 250 {
                        seek_issued = true;
                        println!("[{}] issuing seek to 700ms", case.name);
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
                        if !frame_ok
                            && let Some((w, h, bgra)) =
                                service.capture_video_frame_bgra(tab, media_id, time_ms)
                        {
                            let pixels = (w as usize) * (h as usize);
                            let mut non_black = 0usize;
                            for chunk in bgra.as_chunks::<4>().0 {
                                if chunk[0] > 8 || chunk[1] > 8 || chunk[2] > 8 {
                                    non_black += 1;
                                }
                            }
                            frame_stats = Some((w, h, non_black, pixels));
                            frame_ok = w == 640 && h == 360 && non_black * 2 > pixels;
                            println!(
                                "[{}] frame(after seek) {w}x{h} non_black={non_black}/{pixels}",
                                case.name
                            );
                        }
                    }
                }
                MediaEventKind::Ended => saw_ended = true,
                MediaEventKind::Error { code, message } => {
                    return Err(format!("{}: media error {code}: {message}", case.name));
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
        "[{}] ready={saw_ready} playing={saw_playing} seeked={saw_seeked} ended={saw_ended} duration_ms={duration_ms} size={width}x{height} max_time_ms={max_time_ms} ready_for_display={ready_for_display:?} geometry_ok={geometry_ok} audio_ok={audio_ok} frame_ok={frame_ok} frame={frame_stats:?}",
        case.name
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
        && geometry_ok
        && audio_ok
        && frame_ok;
    if ok {
        Ok(())
    } else {
        Err(format!("{}: MSE playback assertions failed", case.name))
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if !is_supported() {
        println!("media playback unsupported on this platform");
        return Ok(());
    }
    let dir = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("..")
                .join("browser-engine")
                .join("tests")
                .join("fixtures")
        });
    let mut service = MediaService::new()?;
    #[cfg(target_os = "macos")]
    let (_test_window, _test_view) = attach_test_view(&mut service)?;
    let tab = TabId(1);
    service.set_page_rect(Rect::new(0.0, 70.0, 800.0, 530.0), 1.0);
    service.set_active_tab(Some(tab));

    let muxed = Case {
        name: "muxed",
        init: vec![(
            MseStreamKind::Muxed,
            read(&dir, "mse_muxed_init.mp4"),
            true,
            true,
            "avc1.42E01E, mp4a.40.2".to_string(),
        )],
        segments: vec![
            (
                MseStreamKind::Muxed,
                read(&dir, "mse_muxed_seg0.m4s"),
                0,
                500,
            ),
            (
                MseStreamKind::Muxed,
                read(&dir, "mse_muxed_seg1.m4s"),
                500,
                502,
            ),
        ],
    };
    run_case(&mut service, tab, 1, muxed)?;
    service.command(tab, 1, MediaCommand::Destroy);

    let separate = Case {
        name: "separate",
        init: vec![
            (
                MseStreamKind::Video,
                read(&dir, "mse_video_init.mp4"),
                true,
                false,
                "avc1.42E01E".to_string(),
            ),
            (
                MseStreamKind::Audio,
                read(&dir, "mse_audio_init.mp4"),
                false,
                true,
                "mp4a.40.2".to_string(),
            ),
        ],
        segments: vec![
            (
                MseStreamKind::Video,
                read(&dir, "mse_video_seg0.m4s"),
                0,
                500,
            ),
            (
                MseStreamKind::Audio,
                read(&dir, "mse_audio_seg0.m4s"),
                0,
                557,
            ),
            (
                MseStreamKind::Video,
                read(&dir, "mse_video_seg1.m4s"),
                500,
                502,
            ),
            (
                MseStreamKind::Audio,
                read(&dir, "mse_audio_seg1.m4s"),
                557,
                557,
            ),
        ],
    };
    run_case(&mut service, tab, 2, separate)?;
    service.command(tab, 2, MediaCommand::Destroy);
    service.shutdown();
    println!("mse smoke test OK");
    Ok(())
}
