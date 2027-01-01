#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use browser_common::media::{MediaCommand, MediaEventKind, MediaKind};
use browser_common::{
    EngineToUi, MediaCapabilities, Modifiers, MouseButton, NodeId, Size, TabId, UiToEngine,
};
use browser_engine::{EngineConfig, PageEngine};
use browser_storage::{Config, JsMode};
use support::{TestResponse, TestServer, fixture_path, last_frame, make_net, node_center, pixel};

fn tab() -> TabId {
    TabId(1)
}

fn media_engine(js: bool) -> PageEngine {
    let mut config = Config::default();
    if js {
        config.javascript.mode = JsMode::Enabled;
    }
    let net = make_net(&config);
    let cfg = EngineConfig::from_config(config)
        .with_viewport(Size::new(1024.0, 728.0))
        .with_media_capabilities(MediaCapabilities::AVFOUNDATION);
    PageEngine::new(tab(), cfg, net, None)
}

fn media_commands(events: &[EngineToUi]) -> Vec<(u64, MediaCommand)> {
    events
        .iter()
        .filter_map(|event| match event {
            EngineToUi::MediaCommand {
                media_id, command, ..
            } => Some((*media_id, command.clone())),
            _ => None,
        })
        .collect()
}

fn load_events(events: &[EngineToUi]) -> Vec<(u64, String, MediaKind)> {
    events
        .iter()
        .filter_map(|event| match event {
            EngineToUi::MediaCommand {
                media_id,
                command: MediaCommand::Load { url, kind, .. },
                ..
            } => Some((*media_id, url.clone(), *kind)),
            _ => None,
        })
        .collect()
}

fn media_layouts(events: &[EngineToUi]) -> Vec<(u64, browser_common::Rect, bool)> {
    events
        .iter()
        .filter_map(|event| match event {
            EngineToUi::MediaLayout {
                media_id,
                rect,
                visible,
                ..
            } => Some((*media_id, *rect, *visible)),
            _ => None,
        })
        .collect()
}

fn click_node(engine: &mut PageEngine, node: NodeId) -> Vec<EngineToUi> {
    let (x, y) = node_center(engine, node);
    let mut events = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x,
        y,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    events.extend(engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x,
        y,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    }));
    events
}

fn media_event(engine: &mut PageEngine, media_id: u64, event: MediaEventKind) -> Vec<EngineToUi> {
    engine.handle_command(UiToEngine::MediaEvent {
        tab_id: tab(),
        media_id,
        event,
    })
}

#[test]
fn media_load_emits_commands_and_layout_tracks_ready_scroll_and_visibility() {
    let html = "<!doctype html><body style=\"margin:0\"><div style=\"height:200px\"></div>\
                <video id=\"v\" src=\"movie.mp4\"></video><div style=\"height:2000px\"></div></body>";
    let server = TestServer::start(move |_| TestResponse::html(html));
    let mut engine = media_engine(false);
    let events = engine.navigate(server.url("/"), None);
    let loads = load_events(&events);
    assert_eq!(loads.len(), 1, "expected one Load command, got {events:?}");
    let (media_id, url, kind) = loads[0].clone();
    assert_eq!(url, server.url("/movie.mp4").to_string());
    assert_eq!(kind, MediaKind::Video);
    assert!(
        media_commands(&events)
            .iter()
            .any(|(id, cmd)| *id == media_id && matches!(cmd, MediaCommand::Destroy)),
        "previous player must be destroyed before Load"
    );

    let video = engine.dom().get_element_by_id("v").unwrap();
    let rect = engine.layout().node_rect(video).unwrap();
    assert!(
        (rect.width - 300.0).abs() < 0.5,
        "default video width: {rect:?}"
    );
    assert!(
        (rect.height - 150.0).abs() < 0.5,
        "default video height: {rect:?}"
    );
    assert!((rect.y - 200.0).abs() < 0.5, "video y: {rect:?}");

    // Metadata arrives: duration and intrinsic video size update, layout
    // reflows to 640x360, and the native overlay rectangle follows.
    let ready = media_event(
        &mut engine,
        media_id,
        MediaEventKind::Ready {
            duration_ms: 2000,
            width: 640,
            height: 360,
        },
    );
    let ticked = engine.tick(1_000_000);
    let layouts = media_layouts(&[ready, ticked].concat());
    let last = layouts.last().copied().unwrap();
    assert!(last.2, "video must become visible after Ready: {layouts:?}");
    assert!((last.1.width - 640.0).abs() < 0.5, "layout rect: {last:?}");
    assert!((last.1.height - 360.0).abs() < 0.5, "layout rect: {last:?}");
    assert!((last.1.y - 200.0).abs() < 0.5, "layout rect: {last:?}");
    let rect = engine.layout().node_rect(video).unwrap();
    assert!((rect.width - 640.0).abs() < 0.5);
    assert!((rect.height - 360.0).abs() < 0.5);

    // Scrolling moves the page-viewport-relative overlay rectangle and hides
    // it once the element leaves the viewport.
    let scrolled = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 300.0,
    });
    let last = media_layouts(&scrolled).last().copied().unwrap();
    assert!((last.1.y + 100.0).abs() < 0.5, "scrolled rect: {last:?}");
    assert!(last.2, "partially visible video stays visible: {last:?}");
    let scrolled = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 300.0,
    });
    let last = media_layouts(&scrolled).last().copied().unwrap();
    assert!(!last.2, "offscreen video must hide the overlay: {last:?}");

    // Hiding the tab hides the overlay even when the element is on-screen.
    let _ = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: -600.0,
    });
    let hidden = engine.handle_command(UiToEngine::SetVisibility {
        tab_id: tab(),
        visible: false,
    });
    assert!(
        media_layouts(&hidden)
            .iter()
            .any(|(id, _, visible)| *id == media_id && !*visible),
        "hidden tab must hide media overlay: {hidden:?}"
    );
}

#[test]
fn media_audio_element_loads_without_video_overlay() {
    let server = TestServer::start(|_| {
        TestResponse::html(
            "<!doctype html><body><audio id=\"a\" src=\"song.m4a\"></audio>             <video id=\"v\" width=\"320\" src=\"movie.mp4\"></video></body>",
        )
    });
    let mut engine = media_engine(false);
    let events = engine.navigate(server.url("/"), None);
    let loads = load_events(&events);
    assert_eq!(loads.len(), 2, "audio and video both load: {loads:?}");
    let audio = loads
        .iter()
        .find(|(_, url, kind)| *kind == MediaKind::Audio && url.ends_with("song.m4a"))
        .expect("audio Load command");
    let video = loads
        .iter()
        .find(|(_, url, kind)| *kind == MediaKind::Video && url.ends_with("movie.mp4"))
        .expect("video Load command");
    let audio_layout = media_event(
        &mut engine,
        audio.0,
        MediaEventKind::Ready {
            duration_ms: 3000,
            width: 0,
            height: 0,
        },
    );
    assert!(
        media_layouts(&audio_layout).is_empty(),
        "audio elements have no native video overlay: {audio_layout:?}"
    );
    // Width-only video uses the intrinsic aspect ratio once metadata arrives.
    let _ = media_event(
        &mut engine,
        video.0,
        MediaEventKind::Ready {
            duration_ms: 2000,
            width: 640,
            height: 360,
        },
    );
    let ticked = engine.tick(1_000_000);
    let layouts = media_layouts(&ticked);
    let last = layouts.last().copied().expect("video layout");
    assert!(
        (last.1.width - 320.0).abs() < 0.5,
        "width attr kept: {last:?}"
    );
    assert!(
        (last.1.height - 180.0).abs() < 0.5,
        "aspect ratio height: {last:?}"
    );
}

#[test]
fn media_source_selection_skips_unsupported_sources_and_errors_on_webm_only() {
    let html = "<!doctype html><body>\
        <video id=\"a\"><source src=\"a.webm\" type=\"video/webm\">\
        <source src=\"b.webm\"><source src=\"c.mp4\" type=\"video/mp4\"></video>\
        <video id=\"b\"><source src=\"only.webm\" type=\"video/webm\"></video>\
        <video id=\"c\" src=\"direct.webm\"></video>\
        </body>";
    let server = TestServer::start(move |_| TestResponse::html(html));
    let mut engine = media_engine(false);
    let events = engine.navigate(server.url("/"), None);
    let loads = load_events(&events);
    assert_eq!(
        loads.len(),
        1,
        "only the supported MP4 source loads: {loads:?}"
    );
    assert_eq!(loads[0].1, server.url("/c.mp4").to_string());
    assert_eq!(loads[0].2, MediaKind::Video);
}

#[test]
fn media_destroy_is_emitted_on_navigation_and_close() {
    let server = TestServer::start(|request| match request.path() {
        "/second" => TestResponse::html("<!doctype html><p>second</p>"),
        _ => TestResponse::html("<!doctype html><video src=\"movie.mp4\"></video>"),
    });
    let mut engine = media_engine(false);
    let first = engine.navigate(server.url("/first"), None);
    let media_id = load_events(&first)[0].0;
    let second = engine.navigate(server.url("/second"), None);
    let destroyed = media_commands(&second)
        .iter()
        .any(|(id, cmd)| *id == media_id && matches!(cmd, MediaCommand::Destroy));
    assert!(
        destroyed,
        "navigation must destroy the old player: {second:?}"
    );
    assert!(load_events(&second).is_empty());

    // CloseTab tears down active media too.
    let _ = engine.navigate(server.url("/first"), None);
    let close_events = engine.handle_command(UiToEngine::CloseTab { tab_id: tab() });
    assert!(
        media_commands(&close_events)
            .iter()
            .any(|(_, cmd)| matches!(cmd, MediaCommand::Destroy)),
        "CloseTab must destroy the platform player: {close_events:?}"
    );
}

#[test]
fn media_poster_is_painted_before_playback() {
    let poster = std::fs::read(fixture_path("red.png")).unwrap();
    let server = TestServer::start(move |request| match request.path() {
        "/red.png" => TestResponse::bytes(poster.clone(), "image/png"),
        _ => TestResponse::html(
            "<!doctype html><body style=\"margin:0\"><video id=\"v\" width=\"300\" height=\"150\" \
             poster=\"red.png\" src=\"movie.mp4\"></video></body>",
        ),
    });
    let mut engine = media_engine(false);
    let events = engine.navigate(server.url("/"), None);
    let frame = last_frame(&events).expect("initial paint");
    let px = pixel(&frame, 150, 75);
    assert!(
        px[0] > 200 && px[1] < 40 && px[2] < 40 && px[3] == 255,
        "poster should paint red before playback: {px:?}"
    );
}

#[test]
fn media_controls_click_toggles_play_pause() {
    let server = TestServer::start(|_| {
        TestResponse::html(
            "<!doctype html><body style=\"margin:0\"><video id=\"v\" width=\"320\" height=\"180\" \
             controls src=\"movie.mp4\"></video></body>",
        )
    });
    let mut engine = media_engine(false);
    let events = engine.navigate(server.url("/"), None);
    let media_id = load_events(&events)[0].0;
    let video = engine.dom().get_element_by_id("v").unwrap();
    let events = click_node(&mut engine, video);
    assert!(
        media_commands(&events)
            .iter()
            .any(|(id, cmd)| *id == media_id && matches!(cmd, MediaCommand::Play)),
        "clicking a controls video starts playback: {events:?}"
    );
    // Click again pauses (state paused became false when play was requested).
    let events = click_node(&mut engine, video);
    assert!(
        media_commands(&events)
            .iter()
            .any(|(id, cmd)| *id == media_id && matches!(cmd, MediaCommand::Pause)),
        "second click pauses: {events:?}"
    );
}

#[cfg(feature = "js-engine")]
mod js {
    use super::*;

    fn page_script(extra: &str) -> String {
        format!(
            "<!doctype html><body style=\"margin:0\">\
             <video id=\"v\" src=\"movie.mp4\" muted></video><p id=\"out\"></p><p id=\"cap\"></p>\
             <button id=\"play\">play</button><button id=\"pause\">pause</button>\
             <button id=\"seek\">seek</button><button id=\"vol\">vol</button>\
             <button id=\"load\">load</button>\
             <script>\
             window.__events = [];\
             var v = document.getElementById('v');\
             var out = document.getElementById('out');\
             var cap = document.getElementById('cap');\
             function note(name) {{\
               window.__events.push(name);\
               out.textContent = name + '|' + v.readyState + '|' + v.duration + '|' + v.videoWidth + 'x' + v.videoHeight + '|' + v.currentTime + '|' + v.paused + '|' + v.ended + '|' + v.volume + '|' + v.muted + '|' + (v.error ? v.error.code : 0);\
             }}\
             ['loadstart','loadedmetadata','loadeddata','canplay','canplaythrough','play','playing','pause','timeupdate','seeking','seeked','ended','error','volumechange','durationchange','progress','ratechange','emptied'].forEach(function(name) {{ v.addEventListener(name, function() {{ note(name); }}); }});\
             document.getElementById('play').addEventListener('click', function() {{\
               v.play().then(function() {{ cap.textContent = 'play-resolved'; }}, function(e) {{ cap.textContent = 'play-rejected:' + e.name; }});\
             }});\
             document.getElementById('pause').addEventListener('click', function() {{ v.pause(); }});\
             document.getElementById('seek').addEventListener('click', function() {{ v.currentTime = 1.5; }});\
             document.getElementById('vol').addEventListener('click', function() {{ v.volume = 0.25; v.muted = false; v.loop = true; }});\
             document.getElementById('load').addEventListener('click', function() {{ v.load(); }});\
             {extra}\
             </script></body>"
        )
    }

    #[test]
    fn media_js_state_machine_properties_and_events() {
        let server = TestServer::start(move |_| TestResponse::html(page_script("")));
        let mut engine = media_engine(true);
        let events = engine.navigate(server.url("/"), None);
        let media_id = load_events(&events)[0].0;
        let _ = engine.tick(1_000_000);
        let dom = engine.dump_dom();
        assert!(
            dom.contains("loadstart|0|NaN|0x0|0|true|false|1|true|0"),
            "loadstart state: {dom}"
        );

        // play() -> Play command, `play` event, promise pending until Playing.
        let play_btn = engine.dom().get_element_by_id("play").unwrap();
        let click = click_node(&mut engine, play_btn);
        assert!(
            media_commands(&click)
                .iter()
                .any(|(id, cmd)| *id == media_id && matches!(cmd, MediaCommand::Play)),
            "play() must emit Play: {click:?}"
        );
        assert!(
            engine
                .dump_dom()
                .contains("play|0|NaN|0x0|0|false|false|1|true|0")
        );

        let ready = media_event(
            &mut engine,
            media_id,
            MediaEventKind::Ready {
                duration_ms: 2000,
                width: 640,
                height: 360,
            },
        );
        let ticked = engine.tick(1_000_000);
        let combined = [ready, ticked].concat();
        assert!(
            combined
                .iter()
                .any(|e| matches!(e, EngineToUi::MediaLayout { visible: true, .. }))
        );
        let dom = engine.dump_dom();
        assert!(
            dom.contains("canplaythrough|4|2|640x360|0|false|false|1|true|0"),
            "Ready updates duration/readyState/videoWidth/videoHeight: {dom}"
        );

        let playing = media_event(&mut engine, media_id, MediaEventKind::Playing);
        let _ = engine.tick(1_000_010);
        let dom = engine.dump_dom();
        assert!(
            dom.contains("playing|4|2|640x360|0|false|false|1|true|0"),
            "playing event: {dom}"
        );
        assert!(
            dom.contains("play-resolved"),
            "play() promise resolves on playing: {dom} (events {playing:?})"
        );

        // TimeUpdate updates currentTime and fires timeupdate.
        let _ = media_event(
            &mut engine,
            media_id,
            MediaEventKind::TimeUpdate { time_ms: 500 },
        );
        let dom = engine.dump_dom();
        assert!(
            dom.contains("timeupdate|4|2|640x360|0.5|false|false|1|true|0"),
            "timeupdate: {dom}"
        );

        // currentTime setter -> Seek command + seeking event.
        let seek_btn = engine.dom().get_element_by_id("seek").unwrap();
        let click = click_node(&mut engine, seek_btn);
        assert!(
            media_commands(&click)
                .iter()
                .any(|(id, cmd)| *id == media_id
                    && matches!(cmd, MediaCommand::Seek { time_ms: 1500 })),
            "currentTime setter must seek: {click:?}"
        );
        assert!(
            engine
                .dump_dom()
                .contains("seeking|4|2|640x360|1.5|false|false|1|true|0")
        );

        let _ = media_event(
            &mut engine,
            media_id,
            MediaEventKind::Seeked { time_ms: 1500 },
        );
        // `seeked` is followed by `timeupdate`; the final note reflects the
        // new position with seeking cleared.
        let dom = engine.dump_dom();
        assert!(
            dom.contains("timeupdate|4|2|640x360|1.5|false|false|1|true|0"),
            "seeked/timeupdate state: {dom}"
        );

        // pause() -> Pause command + pause event.
        let pause_btn = engine.dom().get_element_by_id("pause").unwrap();
        let click = click_node(&mut engine, pause_btn);
        assert!(
            media_commands(&click)
                .iter()
                .any(|(id, cmd)| *id == media_id && matches!(cmd, MediaCommand::Pause)),
            "pause() must emit Pause: {click:?}"
        );
        assert!(
            engine
                .dump_dom()
                .contains("pause|4|2|640x360|1.5|true|false|1|true|0")
        );

        // volume / muted / loop.
        let vol_btn = engine.dom().get_element_by_id("vol").unwrap();
        let click = click_node(&mut engine, vol_btn);
        let commands = media_commands(&click);
        assert!(
            commands
                .iter()
                .any(|(_, cmd)| matches!(cmd, MediaCommand::SetVolume { .. }))
        );
        assert!(
            commands
                .iter()
                .any(|(_, cmd)| matches!(cmd, MediaCommand::SetMuted { muted: false }))
        );
        assert!(
            commands
                .iter()
                .any(|(_, cmd)| matches!(cmd, MediaCommand::SetLoop { looped: true }))
        );
        let dom = engine.dump_dom();
        assert!(
            dom.contains("volumechange|4|2|640x360|1.5|true|false|0.25|false|0"),
            "volumechange: {dom}"
        );

        // Ended -> timeupdate/pause/ended events and ended/paused state.
        let _ = media_event(&mut engine, media_id, MediaEventKind::Ended);
        let dom = engine.dump_dom();
        assert!(
            dom.contains("ended|4|2|640x360|2|true|true|0.25|false|0"),
            "ended: {dom}"
        );

        // load() -> Destroy + Load + emptied/loadstart.
        let load_btn = engine.dom().get_element_by_id("load").unwrap();
        let click = click_node(&mut engine, load_btn);
        let commands = media_commands(&click);
        assert!(
            commands
                .iter()
                .any(|(id, cmd)| *id == media_id && matches!(cmd, MediaCommand::Destroy))
        );
        assert!(
            commands
                .iter()
                .any(|(id, cmd)| *id == media_id && matches!(cmd, MediaCommand::Load { .. }))
        );
        let dom = engine.dump_dom();
        assert!(
            dom.contains("loadstart|0|NaN|0x0|0|true|false|0.25|false|0"),
            "reload: {dom}"
        );
    }

    #[test]
    fn media_js_can_play_type_and_mse_api_presence() {
        let extra = "cap.textContent = [\
            v.canPlayType('video/mp4'),\
            v.canPlayType('video/mp4; codecs=\"avc1.42E01E, mp4a.40.2\"'),\
            v.canPlayType('video/webm'),\
            v.canPlayType('video/webm; codecs=\"vp9\"'),\
            v.canPlayType('video/mp4; codecs=\"av01.0.04M.08\"'),\
            v.canPlayType('application/vnd.apple.mpegurl'),\
            typeof MediaSource,\
            typeof SourceBuffer,\
            MediaSource.isTypeSupported('video/mp4; codecs=\"avc1.42E01E\"'),\
            MediaSource.isTypeSupported('video/webm; codecs=\"vp9\"')].join(',');";
        let server = TestServer::start(move |_| TestResponse::html(page_script(extra)));
        let mut engine = media_engine(true);
        let _ = engine.navigate(server.url("/"), None);
        let _ = engine.tick(1_000_000);
        let dom = engine.dump_dom();
        assert!(
            dom.contains("maybe,probably,,,,maybe,function,function,true,false"),
            "canPlayType/MSE: {dom}"
        );
    }

    #[test]
    fn media_js_unsupported_source_reports_media_error() {
        let extra = "var b = document.createElement('video');\
            b.src = 'only.webm';\
            b.addEventListener('error', function() {\
              cap.textContent = 'err:' + (b.error && b.error.code) + ':' + (b.error instanceof MediaError) + ':' + b.networkState;\
            });\
            document.body.appendChild(b);";
        let server = TestServer::start(move |_| TestResponse::html(page_script(extra)));
        let mut engine = media_engine(true);
        let events = engine.navigate(server.url("/"), None);
        let _ = engine.tick(1_000_000);
        let _ = events;
        let dom = engine.dump_dom();
        assert!(
            dom.contains("err:4:true:3"),
            "unsupported source must fire MediaError code 4 (SRC_NOT_SUPPORTED): {dom}"
        );
        assert!(
            !load_events(&engine.handle_command(UiToEngine::CaptureSnapshot {
                tab_id: tab(),
                request_id: 1
            }))
            .iter()
            .any(|(_, url, _)| url.contains("only.webm")),
            "unsupported WebM must never be sent to the platform backend"
        );
    }

    #[test]
    fn media_js_play_rejects_without_supported_source() {
        let extra = "var b = document.createElement('video');\
            document.body.appendChild(b);\
            b.play().then(function(){ cap.textContent = 'ok'; }, function(e) { cap.textContent = 'rejected:' + e.name; });";
        let server = TestServer::start(move |_| TestResponse::html(page_script(extra)));
        let mut engine = media_engine(true);
        let _ = engine.navigate(server.url("/"), None);
        let _ = engine.tick(1_000_000);
        let dom = engine.dump_dom();
        assert!(
            dom.contains("rejected:NotSupportedError"),
            "play() rejection: {dom}"
        );
    }
}

fn layout_for(events: &[EngineToUi], media_id: u64) -> Option<(browser_common::Rect, bool)> {
    media_layouts(events)
        .into_iter()
        .rev()
        .find(|(id, _, _)| *id == media_id)
        .map(|(_, rect, visible)| (rect, visible))
}

fn media_id_for_url(events: &[EngineToUi], suffix: &str) -> u64 {
    load_events(events)
        .into_iter()
        .find(|(_, url, _)| url.ends_with(suffix))
        .unwrap_or_else(|| panic!("missing Load command for {suffix}: {events:?}"))
        .0
}

#[test]
fn media_layout_tracks_css_transforms_and_fixed_elements_across_scroll() {
    let html = "<!doctype html><body style=\"margin:0\">\
        <video id=\"fixed\" src=\"fixed.mp4\" style=\"position:fixed;left:20px;top:30px;width:320px;height:180px\"></video>\
        <video id=\"trans\" src=\"trans.mp4\" style=\"position:absolute;left:10px;top:400px;width:320px;height:180px;transform:translate(30px,40px)\"></video>\
        <div style=\"height:3000px\"></div></body>";
    let server = TestServer::start(move |_| TestResponse::html(html));
    let mut engine = media_engine(false);
    let events = engine.navigate(server.url("/"), None);
    let fixed_id = media_id_for_url(&events, "fixed.mp4");
    let trans_id = media_id_for_url(&events, "trans.mp4");
    let mut ready = Vec::new();
    for id in [fixed_id, trans_id] {
        ready.extend(media_event(
            &mut engine,
            id,
            MediaEventKind::Ready {
                duration_ms: 2000,
                width: 320,
                height: 180,
            },
        ));
    }
    ready.extend(engine.tick(1_000_000));
    let (rect, visible) = layout_for(&ready, fixed_id).expect("fixed layout");
    assert_eq!(rect, browser_common::Rect::new(20.0, 30.0, 320.0, 180.0));
    assert!(visible);
    let (rect, visible) = layout_for(&ready, trans_id).expect("transform layout");
    assert_eq!(rect, browser_common::Rect::new(40.0, 440.0, 320.0, 180.0));
    assert!(visible);

    // Fixed stays pinned at the same viewport rect; the transformed element
    // moves with the page and eventually leaves the viewport.
    let scrolled = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 500.0,
    });
    // The fixed element's rect is unchanged, so the engine dedups the update.
    if let Some((rect, visible)) = layout_for(&scrolled, fixed_id) {
        assert_eq!(rect, browser_common::Rect::new(20.0, 30.0, 320.0, 180.0));
        assert!(visible);
    }
    let (rect, visible) = layout_for(&scrolled, trans_id).expect("transform layout after scroll");
    assert_eq!(rect, browser_common::Rect::new(40.0, -60.0, 320.0, 180.0));
    assert!(visible, "partially visible transformed video stays visible");

    let scrolled = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 200.0,
    });
    let (rect, visible) = layout_for(&scrolled, trans_id).expect("transform layout offscreen");
    assert_eq!(rect, browser_common::Rect::new(40.0, -260.0, 320.0, 180.0));
    assert!(
        !visible,
        "fully offscreen transformed video must hide the overlay"
    );
    if let Some((rect, visible)) = layout_for(&scrolled, fixed_id) {
        assert_eq!(rect, browser_common::Rect::new(20.0, 30.0, 320.0, 180.0));
        assert!(visible);
    }
}

#[test]
fn media_layout_scales_with_page_zoom() {
    let html = "<!doctype html><body style=\"margin:0\">\
        <video id=\"v\" src=\"movie.mp4\" style=\"position:absolute;left:20px;top:30px;width:320px;height:180px\"></video></body>";
    let server = TestServer::start(move |_| TestResponse::html(html));
    let mut engine = media_engine(false);
    let events = engine.navigate(server.url("/"), None);
    let media_id = load_events(&events)[0].0;
    let mut ready = media_event(
        &mut engine,
        media_id,
        MediaEventKind::Ready {
            duration_ms: 2000,
            width: 320,
            height: 180,
        },
    );
    ready.extend(engine.tick(1_000_000));
    let (rect, visible) = layout_for(&ready, media_id).expect("initial layout");
    assert_eq!(rect, browser_common::Rect::new(20.0, 30.0, 320.0, 180.0));
    assert!(visible);

    let zoomed = engine.handle_command(UiToEngine::SetZoom {
        tab_id: tab(),
        zoom: 1.5,
    });
    let (rect, visible) = layout_for(&zoomed, media_id).expect("zoomed layout");
    assert_eq!(rect, browser_common::Rect::new(30.0, 45.0, 480.0, 270.0));
    assert!(visible);
}

#[test]
fn media_layout_visibility_updates_on_resize() {
    let html = "<!doctype html><body style=\"margin:0\"><div style=\"height:1000px\"></div>\
        <video id=\"v\" src=\"movie.mp4\" style=\"width:320px;height:180px\"></video></body>";
    let server = TestServer::start(move |_| TestResponse::html(html));
    let mut engine = media_engine(false);
    let events = engine.navigate(server.url("/"), None);
    let media_id = load_events(&events)[0].0;
    let mut ready = media_event(
        &mut engine,
        media_id,
        MediaEventKind::Ready {
            duration_ms: 2000,
            width: 320,
            height: 180,
        },
    );
    ready.extend(engine.tick(1_000_000));
    let (rect, visible) = layout_for(&ready, media_id).expect("below-fold layout");
    assert_eq!(rect, browser_common::Rect::new(0.0, 1000.0, 320.0, 180.0));
    assert!(!visible, "below-fold video must hide the overlay");

    let taller = engine.handle_command(UiToEngine::Resize {
        tab_id: tab(),
        width: 1024,
        height: 2000,
        scale_factor: 1.0,
    });
    let (rect, visible) = layout_for(&taller, media_id).expect("taller layout");
    assert_eq!(rect, browser_common::Rect::new(0.0, 1000.0, 320.0, 180.0));
    assert!(
        visible,
        "resizing the viewport must reveal the video overlay"
    );

    let shorter = engine.handle_command(UiToEngine::Resize {
        tab_id: tab(),
        width: 1024,
        height: 600,
        scale_factor: 1.0,
    });
    let (_, visible) = layout_for(&shorter, media_id).expect("shorter layout");
    assert!(
        !visible,
        "shrinking the viewport must hide the overlay again"
    );
}

#[test]
fn media_layout_hides_visibility_hidden_and_zero_opacity_ancestors() {
    let html = "<!doctype html><body style=\"margin:0\">\
        <video id=\"vis\" src=\"vis.mp4\" style=\"width:320px;height:180px;visibility:hidden\"></video>\
        <div style=\"opacity:0\"><video id=\"op\" src=\"op.mp4\" style=\"width:320px;height:180px\"></video></div>\
        <video id=\"shown\" src=\"shown.mp4\" style=\"width:320px;height:180px\"></video></body>";
    let server = TestServer::start(move |_| TestResponse::html(html));
    let mut engine = media_engine(false);
    let events = engine.navigate(server.url("/"), None);
    let ids = [
        media_id_for_url(&events, "vis.mp4"),
        media_id_for_url(&events, "op.mp4"),
        media_id_for_url(&events, "shown.mp4"),
    ];
    let mut ready = events;
    for id in ids {
        ready.extend(media_event(
            &mut engine,
            id,
            MediaEventKind::Ready {
                duration_ms: 2000,
                width: 320,
                height: 180,
            },
        ));
    }
    ready.extend(engine.tick(1_000_000));
    // Hidden elements never emit a visible overlay layout (they stay at the
    // initial hidden ZERO layout, which is deduplicated).
    let layouts = media_layouts(&ready);
    assert!(
        !layouts
            .iter()
            .any(|(id, _, visible)| (*id == ids[0] || *id == ids[1]) && *visible),
        "visibility:hidden / opacity:0 videos must not show the overlay: {layouts:?}"
    );
    let shown = layouts
        .iter()
        .rev()
        .find(|(id, _, _)| *id == ids[2])
        .copied()
        .expect("visible layout");
    assert!(shown.2);
}

#[cfg(feature = "js-engine")]
#[test]
fn media_removed_with_ancestor_destroys_player_and_hides_overlay() {
    let html = r#"<!doctype html><body style="margin:0">
        <div id="wrap"><video id="v" src="movie.mp4" autoplay muted style="width:320px;height:180px"></video></div>
        <button id="rm">remove</button>
        <script>
          document.getElementById('rm').addEventListener('click', function () {
            document.getElementById('wrap').remove();
          });
        </script></body>"#;
    let server = TestServer::start(move |_| TestResponse::html(html));
    let mut engine = media_engine(true);
    let events = engine.navigate(server.url("/"), None);
    let media_id = media_id_for_url(&events, "movie.mp4");
    let mut ready = media_event(
        &mut engine,
        media_id,
        MediaEventKind::Ready {
            duration_ms: 2000,
            width: 320,
            height: 180,
        },
    );
    ready.extend(engine.tick(1_000_000));
    let (_, visible) = layout_for(&ready, media_id).expect("initial layout");
    assert!(visible);

    // Removing an ancestor subtree does not queue the video node itself; the
    // engine must still prune the disconnected element and destroy its player.
    let button = engine.dom().get_element_by_id("rm").unwrap();
    let mut removed = click_node(&mut engine, button);
    removed.extend(engine.tick(1_000_020));
    assert!(
        media_commands(&removed)
            .iter()
            .any(|(id, cmd)| *id == media_id && matches!(cmd, MediaCommand::Destroy)),
        "removing the video subtree must destroy the platform player: {removed:?}"
    );
    assert!(
        !media_layouts(&removed)
            .iter()
            .any(|(id, _, visible)| *id == media_id && *visible),
        "stale overlay must not remain visible: {removed:?}"
    );
    // Late platform events for the destroyed media id must not resurrect it.
    let late = media_event(
        &mut engine,
        media_id,
        MediaEventKind::Ready {
            duration_ms: 2000,
            width: 320,
            height: 180,
        },
    );
    assert!(
        !media_layouts(&late)
            .iter()
            .any(|(id, _, visible)| *id == media_id && *visible),
        "late Ready must not show a destroyed overlay: {late:?}"
    );
}

#[test]
fn media_layout_tracks_sticky_position_across_scroll() {
    let html = "<!doctype html><body style=\"margin:0\"><div style=\"height:100px\"></div>\
        <div style=\"position:sticky;top:10px;height:180px\">\
        <video id=\"v\" src=\"movie.mp4\" style=\"display:block;width:320px;height:180px\"></video></div>\
        <div style=\"height:3000px\"></div></body>";
    let server = TestServer::start(move |_| TestResponse::html(html));
    let mut engine = media_engine(false);
    let events = engine.navigate(server.url("/"), None);
    let media_id = load_events(&events)[0].0;
    let mut ready = media_event(
        &mut engine,
        media_id,
        MediaEventKind::Ready {
            duration_ms: 2000,
            width: 320,
            height: 180,
        },
    );
    ready.extend(engine.tick(1_000_000));
    let (rect, visible) = layout_for(&ready, media_id).expect("initial sticky layout");
    assert_eq!(rect, browser_common::Rect::new(0.0, 100.0, 320.0, 180.0));
    assert!(visible);

    let scrolled = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 500.0,
    });
    let (rect, visible) = layout_for(&scrolled, media_id).expect("sticky layout after scroll");
    assert_eq!(rect, browser_common::Rect::new(0.0, 10.0, 320.0, 180.0));
    assert!(visible, "sticky video pinned at top stays visible");
}
