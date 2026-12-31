#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::io::{Read, Write};
use std::sync::Arc;
use std::time::{Duration, Instant};

use browser_blocker::BlockerEngine;
use browser_common::{
    EngineToUi, KeyEvent, LoadError, MemoryTrimLevel, MemoryUsage, Modifiers, MouseButton, NodeId,
    SecurityState, Size, TabId, UiToEngine, Url,
};
use browser_dom::FormControlState;
use browser_engine::{
    EngineConfig, HeadlessOptions, PageEngine, SELECT_OPTION_HEIGHT, TabWorker, dump_dom,
    dump_layout, render_png, resolve_input,
};
use browser_net::{NetClient, NetConfig};
use browser_storage::{Config, JsMode};
use support::{
    TestResponse, TestServer, fixture_text, fixture_url, has_event, last_frame, make_engine,
    make_net, node_center, pixel,
};

fn tab() -> TabId {
    TabId(1)
}

fn click_at(
    engine: &mut PageEngine,
    x: f32,
    y: f32,
    button: MouseButton,
    modifiers: Modifiers,
) -> Vec<EngineToUi> {
    let mut events = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x,
        y,
        button,
        modifiers,
    });
    events.extend(engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x,
        y,
        button,
        modifiers,
    }));
    events
}

fn click_node(engine: &mut PageEngine, node: NodeId) -> Vec<EngineToUi> {
    let (x, y) = node_center(engine, node);
    click_at(engine, x, y, MouseButton::Left, Modifiers::NONE)
}

fn click_node_near_right(engine: &mut PageEngine, node: NodeId) -> Vec<EngineToUi> {
    let rect = engine.layout().node_rect(node).unwrap();
    let zoom = engine.zoom();
    let scroll = engine.scroll();
    let x = (rect.right() - 2.0 - scroll.x) * zoom;
    let y = (rect.y + rect.height / 2.0 - scroll.y) * zoom;
    click_at(engine, x, y, MouseButton::Left, Modifiers::NONE)
}

fn text_input(engine: &mut PageEngine, text: &str) -> Vec<EngineToUi> {
    engine.handle_command(UiToEngine::TextInput {
        tab_id: tab(),
        text: text.to_string(),
    })
}

fn key_input(engine: &mut PageEngine, key: &str) -> Vec<EngineToUi> {
    engine.handle_command(UiToEngine::KeyInput {
        tab_id: tab(),
        key: KeyEvent::new(key, key, None, Modifiers::NONE),
    })
}

fn find_results(events: &[EngineToUi]) -> Option<(usize, usize)> {
    has_event(events, |event| match event {
        EngineToUi::FindResults { current, total, .. } => Some((*current, *total)),
        _ => None,
    })
}

#[test]
fn test_server_handles_delayed_request_after_accept() {
    let server = TestServer::start(|_| TestResponse::html("ok"));
    let url = server.url("/delayed");
    let addr = format!("{}:{}", url.host_str().unwrap(), url.port().unwrap());
    let mut stream = std::net::TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    // Let the accept loop accept the socket before request bytes arrive:
    // macOS/BSD accepted sockets inherit O_NONBLOCK from the listener.
    std::thread::sleep(Duration::from_millis(200));
    stream
        .write_all(b"GET /delayed HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    assert!(response.ends_with("ok"), "{response}");
}

#[test]
fn load_file_page_events_render_css_and_image() {
    let mut engine = make_engine(Config::default());
    assert_eq!(engine.url().as_str(), "about:blank");
    let url = fixture_url("basic.html");
    let events = engine.navigate(url.clone(), None);

    assert!(matches!(
        events.first(),
        Some(EngineToUi::LoadStarted { .. })
    ));
    assert!(events.iter().any(|e| matches!(
        e,
        EngineToUi::LoadProgress { progress, .. } if (*progress - 1.0).abs() < f32::EPSILON
    )));
    let title = has_event(&events, |event| match event {
        EngineToUi::TitleChanged { title, .. } => Some(title.clone()),
        _ => None,
    });
    assert_eq!(title.as_deref(), Some("Basic Page"));
    let finished = has_event(&events, |event| match event {
        EngineToUi::LoadFinished {
            final_url,
            security,
            ..
        } => Some((final_url.clone(), *security)),
        _ => None,
    })
    .unwrap();
    assert_eq!(finished.0, url);
    assert_eq!(finished.1, SecurityState::Local);
    assert_eq!(engine.url(), &url);
    assert_eq!(engine.title(), "Basic Page");
    assert_eq!(engine.security(), SecurityState::Local);
    assert!(!engine.is_loading());

    let frame = last_frame(&events).unwrap();
    assert_eq!(frame.width, 1024);
    assert_eq!(frame.height, 728);
    assert!(frame.is_valid());
    assert!(frame.pixels.iter().any(|byte| *byte != 255));

    let dom_html = engine.dump_dom();
    assert!(dom_html.contains("<h1"), "{dom_html}");
    assert!(dom_html.contains("Hello Browser"));
    let layout_json = engine.dump_layout();
    let parsed: serde_json::Value = serde_json::from_str(&layout_json).unwrap();
    assert!(parsed.is_array());
    assert!(engine.layout().box_count() > 0);
    assert!(engine.content_size().height > 0.0);

    // Inline style background.
    let box_node = engine.dom().get_element_by_id("box").unwrap();
    let rect = engine.layout().node_rect(box_node).unwrap();
    let red = pixel(
        &frame,
        (rect.x + rect.width / 2.0) as u32,
        (rect.y + rect.height / 2.0) as u32,
    );
    assert_eq!(red, [255, 0, 0, 255], "box pixel");

    // External stylesheet.
    let css_node = engine.dom().get_element_by_id("fromcss").unwrap();
    let rect = engine.layout().node_rect(css_node).unwrap();
    let blue = pixel(
        &frame,
        (rect.x + rect.width / 2.0) as u32,
        (rect.y + rect.height / 2.0) as u32,
    );
    assert_eq!(blue, [0, 0, 255, 255], "external css pixel");

    // @import stylesheet.
    let import_node = engine.dom().get_element_by_id("fromimport").unwrap();
    let rect = engine.layout().node_rect(import_node).unwrap();
    let green = pixel(
        &frame,
        (rect.x + rect.width / 2.0) as u32,
        (rect.y + rect.height / 2.0) as u32,
    );
    assert_eq!(green, [0, 170, 0, 255], "imported css pixel");

    // Decoded image drawn.
    let image_node = engine.dom().get_element_by_id("im").unwrap();
    let rect = engine.layout().node_rect(image_node).unwrap();
    let image_pixel = pixel(
        &frame,
        (rect.x + rect.width / 2.0) as u32,
        (rect.y + rect.height / 2.0) as u32,
    );
    assert_eq!(image_pixel[0], 255, "image red channel: {image_pixel:?}");
    assert_eq!(image_pixel[1], 0, "image green channel: {image_pixel:?}");
}

#[test]
fn hover_click_link_history_reload_and_modifiers() {
    let mut engine = make_engine(Config::default());
    let basic = fixture_url("basic.html");
    let second = fixture_url("second.html");
    let _ = engine.navigate(basic.clone(), None);
    let link = engine.dom().get_element_by_id("link").unwrap();
    let (x, y) = node_center(&engine, link);

    let hover = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x,
        y,
    });
    let hover_url = has_event(&hover, |event| match event {
        EngineToUi::HoverUrlChanged { url, .. } => Some(url.clone()),
        _ => None,
    })
    .unwrap();
    assert_eq!(hover_url.as_ref(), Some(&second));
    assert!(hover.iter().any(|e| matches!(
        e,
        EngineToUi::CursorChanged {
            cursor: browser_common::CursorIcon::Pointer,
            ..
        }
    )));

    let click = click_at(&mut engine, x, y, MouseButton::Left, Modifiers::NONE);
    assert!(
        click
            .iter()
            .any(|e| matches!(e, EngineToUi::LoadStarted { .. }))
    );
    assert_eq!(engine.url(), &second);
    assert_eq!(engine.title(), "Second Page");
    let finished = has_event(&click, |event| match event {
        EngineToUi::LoadFinished { final_url, .. } => Some(final_url.clone()),
        _ => None,
    })
    .unwrap();
    assert_eq!(finished, second);
    let history = has_event(&click, |event| match event {
        EngineToUi::HistoryStateChanged {
            can_go_back,
            can_go_forward,
            ..
        } => Some((*can_go_back, *can_go_forward)),
        _ => None,
    })
    .unwrap();
    assert_eq!(history, (true, false));

    let back = engine.handle_command(UiToEngine::GoBack { tab_id: tab() });
    assert_eq!(engine.url(), &basic);
    assert!(
        back.iter()
            .any(|e| matches!(e, EngineToUi::LoadFinished { .. }))
    );
    let history = has_event(&back, |event| match event {
        EngineToUi::HistoryStateChanged {
            can_go_back,
            can_go_forward,
            ..
        } => Some((*can_go_back, *can_go_forward)),
        _ => None,
    })
    .unwrap();
    assert_eq!(history, (false, true));

    let forward = engine.handle_command(UiToEngine::GoForward { tab_id: tab() });
    assert_eq!(engine.url(), &second);
    assert!(
        forward
            .iter()
            .any(|e| matches!(e, EngineToUi::LoadFinished { .. }))
    );

    let reload = engine.handle_command(UiToEngine::Reload {
        tab_id: tab(),
        bypass_cache: true,
    });
    assert!(
        reload
            .iter()
            .any(|e| matches!(e, EngineToUi::LoadFinished { .. }))
    );
    assert_eq!(engine.url(), &second);

    // Back to basic, then ctrl+click opens a background tab.
    let _ = engine.handle_command(UiToEngine::GoBack { tab_id: tab() });
    let link = engine.dom().get_element_by_id("link").unwrap();
    let (x, y) = node_center(&engine, link);
    let ctrl = Modifiers::new(false, true, false, false);
    let ctrl_click = click_at(&mut engine, x, y, MouseButton::Left, ctrl);
    let opened = has_event(&ctrl_click, |event| match event {
        EngineToUi::OpenNewTab { url, background } => Some((url.clone(), *background)),
        _ => None,
    })
    .unwrap();
    assert_eq!(opened, (second.clone(), true));
    assert_eq!(engine.url(), &basic);
}

#[test]
fn scroll_commands_and_scroll_keys() {
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(fixture_url("long.html"), None);
    let content = engine.content_size();
    let layout_viewport = engine.layout().viewport();
    let max_y = (content.height - layout_viewport.height).max(0.0);
    assert!(
        max_y > 1000.0,
        "content {} vp {}",
        content.height,
        layout_viewport.height
    );

    let events = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 500.0,
    });
    assert!(last_frame(&events).is_some());
    assert_eq!(engine.scroll().y, 500.0);

    let clamped = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 100_000.0,
    });
    assert!(last_frame(&clamped).is_some());
    assert!((engine.scroll().y - max_y).abs() < 0.5);

    let _ = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: -100_000.0,
    });
    assert_eq!(engine.scroll().y, 0.0);

    let page_down = key_input(&mut engine, "PageDown");
    let frame = last_frame(&page_down).unwrap();
    assert!(frame.is_valid());
    let expected = (layout_viewport.height * 0.9).min(max_y);
    assert!(
        (engine.scroll().y - expected).abs() < 0.5,
        "{} vs {}",
        engine.scroll().y,
        expected
    );

    let _ = key_input(&mut engine, "ArrowDown");
    assert!((engine.scroll().y - (expected + 40.0)).abs() < 0.5);

    let end_events = key_input(&mut engine, "End");
    assert!((engine.scroll().y - max_y).abs() < 0.5);
    assert!(
        last_frame(&end_events).is_some(),
        "End key must emit a frame when scrolling"
    );
    let home_events = key_input(&mut engine, "Home");
    assert_eq!(engine.scroll().y, 0.0);
    assert!(
        last_frame(&home_events).is_some(),
        "Home key must emit a frame when scrolling back to the top"
    );
    let _ = key_input(&mut engine, " ");
    assert!(engine.scroll().y > 100.0);
}

#[test]
fn zoom_and_resize_change_layout_and_frame_size() {
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(fixture_url("basic.html"), None);
    let original_viewport = engine.layout().viewport();
    let _ = engine.handle_command(UiToEngine::Resize {
        tab_id: tab(),
        width: 600,
        height: 500,
        scale_factor: 2.0,
    });
    assert_eq!(engine.viewport(), Size::new(600.0, 500.0));
    assert!((engine.scale_factor() - 2.0).abs() < f32::EPSILON);
    let frame = engine.last_frame().unwrap();
    assert_eq!((frame.width, frame.height), (1200, 1000));
    assert!((engine.layout().viewport().width - 600.0).abs() < 0.01);

    let events = engine.handle_command(UiToEngine::SetZoom {
        tab_id: tab(),
        zoom: 2.0,
    });
    assert!(last_frame(&events).is_some());
    assert!((engine.zoom() - 2.0).abs() < f32::EPSILON);
    assert!((engine.layout().zoom() - 2.0).abs() < f32::EPSILON);
    assert!((engine.layout().viewport().width - 300.0).abs() < 0.01);
    let frame = engine.last_frame().unwrap();
    assert_eq!((frame.width, frame.height), (1200, 1000));

    let _ = engine.handle_command(UiToEngine::SetZoom {
        tab_id: tab(),
        zoom: 0.5,
    });
    assert!((engine.layout().viewport().width - 1200.0).abs() < 0.01);
    assert!((engine.layout().viewport().width - original_viewport.width).abs() > 100.0);

    let ignored = engine.handle_command(UiToEngine::SetZoom {
        tab_id: tab(),
        zoom: f32::NAN,
    });
    assert!(ignored.is_empty());
    assert!((engine.zoom() - 0.5).abs() < f32::EPSILON);
}

#[test]
fn find_in_page_english_japanese_wrap_and_clear() {
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(fixture_url("find.html"), None);
    let events = engine.handle_command(UiToEngine::FindInPage {
        tab_id: tab(),
        query: "hello".to_string(),
        case_sensitive: false,
    });
    assert_eq!(find_results(&events), Some((1, 3)));
    assert!(last_frame(&events).is_some());

    let next = engine.handle_command(UiToEngine::FindNext { forward: true });
    assert_eq!(find_results(&next), Some((2, 3)));
    let next = engine.handle_command(UiToEngine::FindNext { forward: true });
    assert_eq!(find_results(&next), Some((3, 3)));
    let wrap = engine.handle_command(UiToEngine::FindNext { forward: true });
    assert_eq!(find_results(&wrap), Some((1, 3)));
    let back = engine.handle_command(UiToEngine::FindNext { forward: false });
    assert_eq!(find_results(&back), Some((3, 3)));

    let jp = engine.handle_command(UiToEngine::FindInPage {
        tab_id: tab(),
        query: "日本語".to_string(),
        case_sensitive: false,
    });
    assert_eq!(find_results(&jp), Some((1, 2)));
    assert!(last_frame(&jp).is_some());

    let clear = engine.handle_command(UiToEngine::ClearFind { tab_id: tab() });
    assert_eq!(find_results(&clear), Some((0, 0)));
    assert!(last_frame(&clear).is_some());
}

#[test]
fn forms_editing_toggling_select_get_post_multipart_reset() {
    let forms_html = fixture_text("forms.html");
    let server = TestServer::start(move |request| match request.path() {
        "/forms" => TestResponse::html(forms_html.clone()),
        "/submit" => TestResponse::html("<!doctype html><title>Submitted</title><p>ok</p>"),
        "/post" => TestResponse::html("<!doctype html><title>Posted</title><p>ok</p>"),
        "/multipart" => TestResponse::html("<!doctype html><title>Multipart</title><p>ok</p>"),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Config::default());
    let forms_url = server.url("/forms");
    let _ = engine.navigate(forms_url.clone(), None);

    let name = engine.dom().get_element_by_id("name").unwrap();
    let note = engine.dom().get_element_by_id("note").unwrap();
    let choice = engine.dom().get_element_by_id("choice").unwrap();
    let agree = engine.dom().get_element_by_id("agree").unwrap();
    let r1 = engine.dom().get_element_by_id("r1").unwrap();
    let r2 = engine.dom().get_element_by_id("r2").unwrap();
    let pw = engine.dom().get_element_by_id("pw").unwrap();
    let submit = engine.dom().get_element_by_id("submit_btn").unwrap();

    let _ = click_node(&mut engine, name);
    let _ = text_input(&mut engine, "abc");
    let _ = click_node(&mut engine, note);
    let _ = text_input(&mut engine, "hello");
    let _ = click_node(&mut engine, agree);
    let _ = click_node(&mut engine, r1);

    // Select: open overlay then click the third option row.
    let _ = click_node(&mut engine, choice);
    let select_rect = engine.layout().node_rect(choice).unwrap();
    let option_x = select_rect.x + 10.0;
    let option_y = select_rect.bottom() + 2.0 * SELECT_OPTION_HEIGHT + SELECT_OPTION_HEIGHT / 2.0;
    let option_events = click_at(
        &mut engine,
        option_x,
        option_y,
        MouseButton::Left,
        Modifiers::NONE,
    );
    assert!(!option_events.is_empty());
    let state = engine.dom().form_state(name).unwrap();
    match state {
        FormControlState::Text { value, .. } => assert_eq!(value, "abc"),
        other => panic!("unexpected name state: {other:?}"),
    }
    match engine.dom().form_state(note).unwrap() {
        FormControlState::TextArea { value, .. } => assert_eq!(value, "hello"),
        other => panic!("unexpected note state: {other:?}"),
    }
    match engine.dom().form_state(choice).unwrap() {
        FormControlState::Select {
            selected_index,
            is_open,
            options,
        } => {
            assert_eq!(*selected_index, 2);
            assert!(!*is_open);
            assert_eq!(options[2].value, "three");
        }
        other => panic!("unexpected select state: {other:?}"),
    }
    assert!(matches!(
        engine.dom().form_state(agree),
        Some(FormControlState::Checkbox { checked: true })
    ));
    assert!(matches!(
        engine.dom().form_state(r1),
        Some(FormControlState::Radio { checked: true, .. })
    ));
    assert!(matches!(
        engine.dom().form_state(r2),
        Some(FormControlState::Radio { checked: false, .. })
    ));
    assert!(matches!(
        engine.dom().form_state(pw),
        Some(FormControlState::Text { value, .. }) if value == "initpw"
    ));

    // GET submission.
    let submit_events = click_node(&mut engine, submit);
    assert!(
        submit_events
            .iter()
            .any(|e| matches!(e, EngineToUi::LoadFinished { .. }))
    );
    assert_eq!(engine.title(), "Submitted");
    let request = server.requests_for("/submit").pop().unwrap();
    assert_eq!(request.method, "GET");
    let pairs: Vec<(String, String)> = url::form_urlencoded::parse(request.query().as_bytes())
        .into_owned()
        .collect();
    let expected: Vec<(String, String)> = vec![
        ("q", "abc"),
        ("body", "hello"),
        ("choice", "three"),
        ("agree", "on"),
        ("color", "red"),
        ("pw", "initpw"),
        ("token", "tok123"),
        ("go", "Send"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    assert_eq!(pairs, expected);

    // Reset button restores initial values.
    let _ = engine.navigate(forms_url.clone(), None);
    let name = engine.dom().get_element_by_id("name").unwrap();
    let choice = engine.dom().get_element_by_id("choice").unwrap();
    let agree = engine.dom().get_element_by_id("agree").unwrap();
    let r1 = engine.dom().get_element_by_id("r1").unwrap();
    let r2 = engine.dom().get_element_by_id("r2").unwrap();
    let reset = engine.dom().get_element_by_id("reset_btn").unwrap();
    let _ = click_node(&mut engine, name);
    let _ = text_input(&mut engine, "changed");
    let _ = click_node(&mut engine, agree);
    let _ = click_node(&mut engine, r1);
    let _ = click_node(&mut engine, reset);
    assert!(matches!(
        engine.dom().form_state(name),
        Some(FormControlState::Text { value, .. }) if value.is_empty()
    ));
    assert!(matches!(
        engine.dom().form_state(choice),
        Some(FormControlState::Select {
            selected_index: 1,
            ..
        })
    ));
    assert!(matches!(
        engine.dom().form_state(agree),
        Some(FormControlState::Checkbox { checked: false })
    ));
    assert!(matches!(
        engine.dom().form_state(r1),
        Some(FormControlState::Radio { checked: false, .. })
    ));
    assert!(matches!(
        engine.dom().form_state(r2),
        Some(FormControlState::Radio { checked: true, .. })
    ));

    // POST urlencoded.
    let _ = engine.navigate(forms_url.clone(), None);
    let post_btn = engine.dom().get_element_by_id("post_btn").unwrap();
    let post_events = click_node(&mut engine, post_btn);
    assert!(
        post_events
            .iter()
            .any(|e| matches!(e, EngineToUi::LoadFinished { .. }))
    );
    assert_eq!(engine.title(), "Posted");
    let request = server.requests_for("/post").pop().unwrap();
    assert_eq!(request.method, "POST");
    assert_eq!(
        request.header("content-type"),
        Some("application/x-www-form-urlencoded")
    );
    assert_eq!(request.body_string(), "q=start&act=save");

    // POST multipart/form-data.
    let _ = engine.navigate(forms_url.clone(), None);
    let mp_btn = engine.dom().get_element_by_id("mp_btn").unwrap();
    let mp_events = click_node(&mut engine, mp_btn);
    assert!(
        mp_events
            .iter()
            .any(|e| matches!(e, EngineToUi::LoadFinished { .. }))
    );
    assert_eq!(engine.title(), "Multipart");
    let request = server.requests_for("/multipart").pop().unwrap();
    assert_eq!(request.method, "POST");
    let content_type = request.header("content-type").unwrap();
    assert!(
        content_type.starts_with("multipart/form-data; boundary="),
        "{content_type}"
    );
    let boundary = content_type.split("boundary=").nth(1).unwrap();
    let body = request.body_string();
    assert!(body.contains(&format!("--{boundary}\r\n")), "{body}");
    assert!(body.contains("Content-Disposition: form-data; name=\"q\"\r\n\r\nmulti\r\n"));
    assert!(body.ends_with(&format!("--{boundary}--\r\n")));
    assert!(!body.contains("upload"), "file inputs are skipped: {body}");
}

#[test]
fn snapshot_restore_preserves_forms_scroll_zoom_history_and_excludes_password() {
    let forms_html = fixture_text("forms.html");
    let server = TestServer::start(move |request| match request.path() {
        "/one" => TestResponse::html(forms_html.clone()),
        "/two" => TestResponse::html("<!doctype html><title>Two</title><p>two</p>"),
        _ => TestResponse::not_found(),
    });
    let config = Config::default();
    let mut engine = make_engine(config.clone());
    let one = server.url("/one");
    let two = server.url("/two");
    let _ = engine.navigate(one.clone(), None);
    let _ = engine.navigate(two.clone(), None);
    let _ = engine.handle_command(UiToEngine::GoBack { tab_id: tab() });
    assert_eq!(engine.url(), &one);

    let name = engine.dom().get_element_by_id("name").unwrap();
    let note = engine.dom().get_element_by_id("note").unwrap();
    let agree = engine.dom().get_element_by_id("agree").unwrap();
    let pw = engine.dom().get_element_by_id("pw").unwrap();
    let _ = click_node(&mut engine, name);
    let _ = text_input(&mut engine, "alice");
    let _ = click_node(&mut engine, note);
    let _ = text_input(&mut engine, "line1");
    let _ = click_node(&mut engine, agree);
    let _ = click_node_near_right(&mut engine, pw);
    let _ = text_input(&mut engine, "secret");
    match engine.dom().form_state(pw).unwrap() {
        FormControlState::Text { value, .. } => assert_eq!(value, "initpwsecret"),
        other => panic!("unexpected password state: {other:?}"),
    }
    let _ = engine.handle_command(UiToEngine::SetZoom {
        tab_id: tab(),
        zoom: 1.5,
    });
    let _ = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 500.0,
    });
    assert!((engine.scroll().y - 500.0).abs() < 1.0);
    let snapshot = engine.snapshot();
    assert_eq!(snapshot.url, one);
    assert_eq!(snapshot.title, "Forms");
    assert!((snapshot.zoom - 1.5).abs() < f32::EPSILON);
    assert!((snapshot.scroll_y - 500.0).abs() < 1.0);
    assert_eq!(snapshot.history_stack.len(), 2);
    assert_eq!(snapshot.history_index, 0);
    assert!(snapshot.estimated_bytes() < 200 * 1024);
    assert!(
        snapshot
            .form_drafts
            .iter()
            .any(|draft| draft.value == "alice")
    );
    assert!(
        snapshot
            .form_drafts
            .iter()
            .all(|draft| !draft.value.contains("secret")),
        "password must never be stored: {:?}",
        snapshot.form_drafts
    );

    // Restore into a brand-new engine.
    let net = make_net(&config);
    let cfg = EngineConfig::from_config(config.clone());
    let mut restored = PageEngine::new(TabId(2), cfg, net, None);
    let events = restored.restore_from_snapshot(&snapshot);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, EngineToUi::LoadFinished { .. }))
    );
    assert!(last_frame(&events).is_some());
    assert_eq!(restored.url(), &one);
    assert_eq!(restored.title(), "Forms");
    assert!((restored.zoom() - 1.5).abs() < f32::EPSILON);
    assert!((restored.scroll().y - 500.0).abs() < 2.0);

    let name = restored.dom().get_element_by_id("name").unwrap();
    let note = restored.dom().get_element_by_id("note").unwrap();
    let agree = restored.dom().get_element_by_id("agree").unwrap();
    let pw = restored.dom().get_element_by_id("pw").unwrap();
    assert!(matches!(
        restored.dom().form_state(name),
        Some(FormControlState::Text { value, .. }) if value == "alice"
    ));
    assert!(matches!(
        restored.dom().form_state(note),
        Some(FormControlState::TextArea { value, .. }) if value == "line1"
    ));
    assert!(matches!(
        restored.dom().form_state(agree),
        Some(FormControlState::Checkbox { checked: true })
    ));
    assert!(matches!(
        restored.dom().form_state(pw),
        Some(FormControlState::Text { value, .. }) if value == "initpw"
    ));
    let history = has_event(&events, |event| match event {
        EngineToUi::HistoryStateChanged {
            can_go_back,
            can_go_forward,
            ..
        } => Some((*can_go_back, *can_go_forward)),
        _ => None,
    })
    .unwrap();
    assert_eq!(history, (false, true));
    let forward = restored.handle_command(UiToEngine::GoForward { tab_id: TabId(2) });
    assert_eq!(restored.url(), &two);
    assert!(
        forward
            .iter()
            .any(|e| matches!(e, EngineToUi::LoadFinished { .. }))
    );

    // SuspendTab / RestoreTab commands on the original engine.
    let suspended = engine.handle_command(UiToEngine::SuspendTab { tab_id: tab() });
    let snapshot = has_event(&suspended, |event| match event {
        EngineToUi::TabSuspended { snapshot, .. } => Some(snapshot.clone()),
        _ => None,
    })
    .unwrap();
    assert_eq!(snapshot.url, one);
    assert_eq!(engine.dom().get_element_by_id("name"), None);
    let restored_events = engine.handle_command(UiToEngine::RestoreTab {
        tab_id: tab(),
        snapshot,
    });
    assert!(
        restored_events
            .iter()
            .any(|e| matches!(e, EngineToUi::LoadFinished { .. }))
    );
    assert_eq!(engine.url(), &one);
    let name = engine.dom().get_element_by_id("name").unwrap();
    assert!(matches!(
        engine.dom().form_state(name),
        Some(FormControlState::Text { value, .. }) if value == "alice"
    ));
}

#[test]
fn about_pages_blank_newtab_settings_memory() {
    let mut engine = make_engine(Config::default());
    for (name, expected_title) in [
        ("about:blank", ""),
        ("about:newtab", "New Tab"),
        ("about:settings", "Settings"),
        ("about:memory", "Memory"),
    ] {
        let url = Url::parse(name).unwrap();
        let events = engine.navigate(url.clone(), None);
        let finished = has_event(&events, |event| match event {
            EngineToUi::LoadFinished {
                final_url,
                security,
                ..
            } => Some((final_url.clone(), *security)),
            _ => None,
        })
        .unwrap();
        assert_eq!(finished.0, url);
        assert_eq!(finished.1, SecurityState::Internal);
        let title = has_event(&events, |event| match event {
            EngineToUi::TitleChanged { title, .. } => Some(title.clone()),
            _ => None,
        })
        .unwrap();
        assert_eq!(title, expected_title, "{name}");
        let frame = last_frame(&events).unwrap();
        assert!(frame.is_valid());
        assert_eq!(engine.url(), &url);
        if name != "about:blank" {
            assert!(engine.layout().box_count() > 1, "{name} boxes");
        }
    }
}

#[test]
fn blocker_blocks_image_pre_request_and_site_toggle_reloads() {
    let page_html = "<!doctype html><title>Ads</title><img id='ad' src='/ad.png' style='width:10px;height:10px'>";
    let server = TestServer::start(move |request| match request.path() {
        "/page" => TestResponse::html(page_html),
        "/ad.png" => TestResponse::bytes(
            std::fs::read(support::fixture_path("red.png")).unwrap(),
            "image/png",
        ),
        _ => TestResponse::not_found(),
    });
    let blocker = BlockerEngine::from_rules_text("||127.0.0.1^$image").unwrap();
    let config = Config::default();
    let net_config = NetConfig::from_config(&config).with_caches_disabled();
    let net = NetClient::with_blocker(net_config, blocker, None).unwrap();
    let cfg = EngineConfig::from_config(config);
    let mut engine = PageEngine::new(TabId(1), cfg, net, None);
    let events = engine.navigate(server.url("/page"), None);
    let blocked = has_event(&events, |event| match event {
        EngineToUi::BlockedCountChanged { count, .. } => Some(*count),
        _ => None,
    });
    assert_eq!(blocked, Some(1));
    assert_eq!(engine.blocked_count(), 1);
    assert!(server.requests_for("/ad.png").is_empty());
    assert_eq!(server.requests_for("/page").len(), 1);

    engine.set_host_blocker_enabled("127.0.0.1", false);
    let reload = engine.handle_command(UiToEngine::Reload {
        tab_id: tab(),
        bypass_cache: true,
    });
    assert_eq!(engine.blocked_count(), 0);
    let blocked = has_event(&reload, |event| match event {
        EngineToUi::BlockedCountChanged { count, .. } => Some(*count),
        _ => None,
    });
    assert_eq!(blocked, Some(0));
    assert_eq!(server.requests_for("/ad.png").len(), 1);
}

#[test]
fn malformed_html_does_not_panic() {
    let mut engine = make_engine(Config::default());
    let events = engine.navigate(fixture_url("malformed.html"), None);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, EngineToUi::LoadFinished { .. }))
    );
    assert_eq!(engine.title(), "Broken");
    assert!(last_frame(&events).unwrap().is_valid());
    assert!(!engine.dump_dom().is_empty());
    let parsed: serde_json::Value = serde_json::from_str(&engine.dump_layout()).unwrap();
    assert!(parsed.is_array());
}

#[test]
fn memory_stats_and_trim_memory_levels() {
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(fixture_url("long.html"), None);
    let stats = engine.memory_stats();
    assert!(stats.total_bytes() > 0);
    assert!(stats.dom_bytes > 0);
    assert!(stats.layout_bytes > 0);
    assert!(stats.display_list_bytes > 0);

    let warm = engine.handle_command(UiToEngine::TrimMemory {
        tab_id: tab(),
        level: MemoryTrimLevel::Warm,
    });
    assert!(
        warm.iter()
            .any(|e| matches!(e, EngineToUi::MemoryReport { .. }))
    );

    let cold = engine.handle_command(UiToEngine::TrimMemory {
        tab_id: tab(),
        level: MemoryTrimLevel::Cold,
    });
    assert!(
        cold.iter()
            .any(|e| matches!(e, EngineToUi::MemoryReport { .. }))
    );
    assert!(engine.display_list().is_empty());

    let scroll = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 10.0,
    });
    let frame = last_frame(&scroll).unwrap();
    assert!(frame.is_valid());
    assert!(frame.pixels.iter().any(|byte| *byte != 255));
    assert_eq!(engine.scroll().y, 10.0);
}

#[test]
fn site_js_policy_overrides_and_storage_persistence() {
    let mut config = Config::default();
    config.javascript.mode = JsMode::Allowlist;
    let mut engine = make_engine(config.clone());
    assert!(!engine.js_enabled_for_host("example.com"));
    engine.set_host_js_enabled("example.com", true);
    assert!(engine.js_enabled_for_host("example.com"));
    engine.set_host_js_enabled("example.com", false);
    assert!(!engine.js_enabled_for_host("example.com"));

    config.javascript.mode = JsMode::Enabled;
    let mut enabled = make_engine(config.clone());
    assert!(enabled.js_enabled_for_host("example.com"));
    enabled.set_host_js_enabled("example.com", false);
    assert!(!enabled.js_enabled_for_host("example.com"));

    config.javascript.mode = JsMode::Disabled;
    let mut disabled = make_engine(config.clone());
    disabled.set_host_js_enabled("example.com", true);
    assert!(!disabled.js_enabled_for_host("example.com"));

    // Persistence through an in-memory SQLite storage.
    let mut config = Config::default();
    config.javascript.mode = JsMode::Allowlist;
    let storage = Arc::new(std::sync::Mutex::new(
        browser_storage::Storage::open_in_memory().unwrap(),
    ));
    let net = make_net(&config);
    let cfg = EngineConfig::from_config(config.clone());
    let mut engine = PageEngine::new(TabId(1), cfg, net, Some(Arc::clone(&storage)));
    engine.set_host_js_enabled("example.com", true);
    engine.set_host_blocker_enabled("example.com", false);
    // Site-setting writes are persisted by the ordered background writer;
    // the in-memory policy above takes effect immediately.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let persisted = {
            let guard = storage.lock().unwrap();
            guard
                .site_settings("example.com")
                .unwrap()
                .is_some_and(|settings| {
                    settings.js_enabled == Some(true) && settings.blocker_enabled == Some(false)
                })
        };
        if persisted {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "site settings were not persisted asynchronously"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let net2 = make_net(&config);
    let cfg2 = EngineConfig::from_config(config);
    let engine2 = PageEngine::new(TabId(2), cfg2, net2, Some(storage));
    assert!(engine2.js_enabled_for_host("example.com"));
}

#[test]
fn tab_worker_navigation_events_and_clean_shutdown() {
    let config = Config::default();
    let net = make_net(&config);
    let cfg = EngineConfig::from_config(config);
    let worker = TabWorker::spawn(TabId(9), cfg, net, None);
    worker
        .commands
        .send(UiToEngine::Navigate {
            tab_id: TabId(9),
            url: fixture_url("basic.html"),
            referrer: None,
        })
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut saw_finished = false;
    let mut saw_frame = false;
    let mut title = None;
    while Instant::now() < deadline && !(saw_finished && saw_frame) {
        match worker.events.recv_timeout(Duration::from_millis(500)) {
            Ok(EngineToUi::LoadFinished { .. }) => saw_finished = true,
            Ok(EngineToUi::FrameReady { .. }) => saw_frame = true,
            Ok(EngineToUi::TitleChanged { title: t, .. }) => title = Some(t),
            Ok(_) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    assert!(saw_finished, "LoadFinished not received");
    assert!(saw_frame, "FrameReady not received");
    assert_eq!(title.as_deref(), Some("Basic Page"));
    let _ = worker
        .commands
        .send(UiToEngine::CloseTab { tab_id: TabId(9) });
    worker.shutdown();
}

#[test]
fn headless_dump_and_png_helpers() {
    let opts = HeadlessOptions {
        viewport: Size::new(800.0, 600.0),
        ..HeadlessOptions::default()
    };
    let input = support::fixture_path("basic.html");
    let input = input.to_string_lossy().into_owned();
    let dom = dump_dom(&input, &opts).unwrap();
    assert!(dom.contains("<h1"), "{dom}");
    assert!(dom.contains("Hello Browser"));
    let layout = dump_layout(&input, &opts).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&layout).unwrap();
    assert!(parsed.is_array());
    let png = render_png(&input, &opts).unwrap();
    assert!(png.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]));
    let png_about = render_png("about:newtab", &opts).unwrap();
    assert!(png_about.starts_with(&[0x89, b'P', b'N', b'G']));

    let path_url = resolve_input(&input).unwrap();
    assert_eq!(path_url.scheme(), "file");
    assert_eq!(resolve_input("about:newtab").unwrap().scheme(), "about");
    assert_eq!(
        resolve_input("localhost:8080").unwrap().as_str(),
        "http://localhost:8080/"
    );
    assert_eq!(
        resolve_input("example.com").unwrap().as_str(),
        "https://example.com/"
    );
}

#[test]
fn keyboard_editing_tab_focus_label_and_enter_submit() {
    let forms_html = fixture_text("forms.html");
    let server = TestServer::start(move |request| match request.path() {
        "/forms" => TestResponse::html(forms_html.clone()),
        "/submit" => TestResponse::html("<!doctype html><title>Submitted</title><p>ok</p>"),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(server.url("/forms"), None);

    // Tab from no focus lands on the first control (name input).
    let _ = key_input(&mut engine, "Tab");
    let _ = text_input(&mut engine, "tabbed");
    let name = engine.dom().get_element_by_id("name").unwrap();
    assert!(matches!(
        engine.dom().form_state(name),
        Some(FormControlState::Text { value, .. }) if value == "tabbed"
    ));
    let _ = key_input(&mut engine, "Backspace");
    let _ = key_input(&mut engine, "ArrowLeft");
    let _ = text_input(&mut engine, "X");
    let _ = key_input(&mut engine, "Home");
    let _ = text_input(&mut engine, ">");
    assert!(matches!(
        engine.dom().form_state(name),
        Some(FormControlState::Text { value, .. }) if value == ">tabbXe"
    ));

    // Textarea multi-line editing.
    let note = engine.dom().get_element_by_id("note").unwrap();
    let _ = click_node(&mut engine, note);
    let _ = text_input(&mut engine, "a");
    let _ = key_input(&mut engine, "Enter");
    let _ = text_input(&mut engine, "b");
    assert!(matches!(
        engine.dom().form_state(note),
        Some(FormControlState::TextArea { value, .. }) if value == "a\nb"
    ));

    // Clicking a label activates its associated checkbox.
    let label = engine.dom().get_element_by_id("agree_label").unwrap();
    let events = click_node(&mut engine, label);
    assert!(last_frame(&events).is_some());
    let agree = engine.dom().get_element_by_id("agree").unwrap();
    assert!(matches!(
        engine.dom().form_state(agree),
        Some(FormControlState::Checkbox { checked: true })
    ));

    // Enter in a single-line input submits its owning form.
    let name = engine.dom().get_element_by_id("name").unwrap();
    let _ = click_node_near_right(&mut engine, name);
    let submit = key_input(&mut engine, "Enter");
    assert!(
        submit
            .iter()
            .any(|e| matches!(e, EngineToUi::LoadFinished { .. }))
    );
    assert_eq!(engine.title(), "Submitted");
    let request = server.requests_for("/submit").pop().unwrap();
    let pairs: Vec<(String, String)> = url::form_urlencoded::parse(request.query().as_bytes())
        .into_owned()
        .collect();
    assert!(pairs.contains(&("q".to_string(), ">tabbXe".to_string())));
    assert!(pairs.contains(&("body".to_string(), "a\nb".to_string())));
    assert!(pairs.contains(&("agree".to_string(), "on".to_string())));
    assert!(pairs.contains(&("color".to_string(), "blue".to_string())));
}

#[test]
fn resize_reevaluates_media_queries() {
    let html = "<!doctype html><title>MQ</title><style>\
html,body{margin:0;padding:0}\
#mq{width:100px;height:20px;background-color:#00ff00}\
@media (max-width:500px){#mq{background-color:#ff00ff}}\
</style><div id=\"mq\"></div>";
    let server = TestServer::start(move |request| match request.path() {
        "/mq" => TestResponse::html(html),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(server.url("/mq"), None);
    let node = engine.dom().get_element_by_id("mq").unwrap();
    let rect = engine.layout().node_rect(node).unwrap();
    let frame = engine.last_frame().unwrap();
    let pixel_before = pixel(
        frame,
        (rect.x + rect.width / 2.0) as u32,
        (rect.y + rect.height / 2.0) as u32,
    );
    assert_eq!(pixel_before, [0, 255, 0, 255]);

    let events = engine.handle_command(UiToEngine::Resize {
        tab_id: tab(),
        width: 400,
        height: 300,
        scale_factor: 1.0,
    });
    let frame = last_frame(&events).unwrap();
    assert_eq!((frame.width, frame.height), (400, 300));
    let rect = engine.layout().node_rect(node).unwrap();
    let pixel_after = pixel(
        &frame,
        (rect.x + rect.width / 2.0) as u32,
        (rect.y + rect.height / 2.0) as u32,
    );
    assert_eq!(pixel_after, [255, 0, 255, 255]);
}

#[test]
fn error_page_background_fills_viewport_and_card_is_centered() {
    let mut engine = make_engine(Config::default());
    let events = engine.navigate(
        Url::parse("file:///etc/hostname").unwrap(),
        Some(Url::parse("http://example.com/page").unwrap()),
    );
    let frame = last_frame(&events).unwrap();
    assert_eq!((frame.width, frame.height), (1024, 728));
    // The overlay page scrollbar occupies the right edge; probe the
    // background just inside it.
    let corner = pixel(&frame, 1000, 700);
    assert_eq!(
        corner,
        [0xf5, 0xf6, 0xf8, 255],
        "error page background must fill the viewport"
    );

    let y = 100u32;
    let mut left_edge = None;
    let mut right_edge = None;
    for x in 0..frame.width {
        let p = pixel(&frame, x, y);
        if p[0] == 0xff && p[1] == 0xff && p[2] == 0xff {
            if left_edge.is_none() {
                left_edge = Some(x);
            }
            right_edge = Some(x);
        }
    }
    let left = left_edge.expect("white error card should be visible");
    let right = right_edge.unwrap();
    let left_margin = left;
    let right_margin = frame.width - 1 - right;
    assert!(
        left_margin > 50,
        "error card should not be left-aligned: left={left_margin} right={right_margin}"
    );
    assert!(
        (left_margin as i32 - right_margin as i32).abs() <= 2,
        "error card should be centered: left={left_margin} right={right_margin}"
    );
    let inside = pixel(&frame, frame.width / 2, y);
    assert_eq!(&inside[..3], &[0xff, 0xff, 0xff]);
    assert_eq!(pixel(&frame, 100, y), [0xf5, 0xf6, 0xf8, 255]);
}

#[test]
fn web_page_cannot_navigate_to_file_url() {
    let target = fixture_url("basic.html");
    let html = format!(
        "<!doctype html><title>Web</title><a id='fl' href='{target}' style='display:block;width:100px;height:30px'>file</a>"
    );
    let server = TestServer::start(move |request| match request.path() {
        "/web" => TestResponse::html(html.clone()),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(server.url("/web"), None);
    let link = engine.dom().get_element_by_id("fl").unwrap();
    let events = click_node(&mut engine, link);
    let failed = has_event(&events, |event| match event {
        EngineToUi::LoadFailed { error, .. } => Some(error.clone()),
        _ => None,
    })
    .unwrap();
    assert!(matches!(failed, LoadError::Security(_)), "{failed:?}");
    assert_eq!(engine.title(), "Error");
    assert!(engine.dom().get_element_by_id("heading").is_none());
    assert!(engine.dump_dom().contains("blocked"));
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, EngineToUi::LoadFinished { .. }))
    );
}

#[test]
fn favicon_and_download_link_events() {
    let html = "<!doctype html><title>Icon</title><link rel='icon' href='/fav.png'><a id='dl' href='/file.bin' download='report.bin' style='display:block;width:100px;height:30px'>DL</a>";
    let server = TestServer::start(move |request| match request.path() {
        "/page" => TestResponse::html(html),
        "/fav.png" => TestResponse::bytes(
            std::fs::read(support::fixture_path("red.png")).unwrap(),
            "image/png",
        ),
        _ => TestResponse::not_found(),
    });
    let config = Config::default();
    let net = make_net(&config);
    let cfg = EngineConfig::from_config(config);
    let mut engine = PageEngine::new(TabId(1), cfg, net, None);
    let events = engine.navigate(server.url("/page"), None);
    let favicon = has_event(&events, |event| match event {
        EngineToUi::FaviconChanged {
            rgba,
            width,
            height,
            ..
        } => Some((rgba.clone(), *width, *height)),
        _ => None,
    })
    .unwrap();
    assert_eq!((favicon.1, favicon.2), (2, 2));
    assert_eq!(&favicon.0[..4], &[255, 0, 0, 255]);

    let link = engine.dom().get_element_by_id("dl").unwrap();
    let (x, y) = node_center(&engine, link);
    let click = click_at(&mut engine, x, y, MouseButton::Left, Modifiers::NONE);
    let download = has_event(&click, |event| match event {
        EngineToUi::StartDownload {
            url,
            suggested_filename,
            ..
        } => Some((url.clone(), suggested_filename.clone())),
        _ => None,
    })
    .unwrap();
    assert_eq!(download.0, server.url("/file.bin"));
    assert_eq!(download.1.as_deref(), Some("report.bin"));
    assert_eq!(engine.url(), &server.url("/page"));
}

#[test]
fn web_new_tab_open_to_file_is_blocked_and_failed_history_can_go_back() {
    let html = "<!doctype html><title>Web</title><a id='fl' href='file:///tmp/secret.html' style='display:block;width:120px;height:30px'>FL</a>";
    let server = TestServer::start(move |request| match request.path() {
        "/web" => TestResponse::html(html),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Config::default());
    let web = server.url("/web");
    let _ = engine.navigate(web.clone(), None);
    let link = engine.dom().get_element_by_id("fl").unwrap();
    let (x, y) = node_center(&engine, link);
    let ctrl = Modifiers::new(false, true, false, false);
    let events = click_at(&mut engine, x, y, MouseButton::Left, ctrl);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, EngineToUi::OpenNewTab { .. }))
    );
    let failed = has_event(&events, |event| match event {
        EngineToUi::LoadFailed {
            error, security, ..
        } => Some((error.clone(), *security)),
        _ => None,
    })
    .unwrap();
    assert!(matches!(failed.0, LoadError::Security(_)), "{failed:?}");
    assert_eq!(failed.1, SecurityState::Internal);
    assert_eq!(engine.security(), SecurityState::Internal);
    let history = has_event(&events, |event| match event {
        EngineToUi::HistoryStateChanged { can_go_back, .. } => Some(*can_go_back),
        _ => None,
    })
    .unwrap();
    assert!(history, "failed navigation should be back-navigable");
    let snapshot = engine.snapshot();
    assert_eq!(snapshot.history_stack.len(), 2);
    assert_eq!(snapshot.history_index, 1);

    // Middle-click has the same restriction and still replaces forward history.
    let back = engine.handle_command(UiToEngine::GoBack { tab_id: tab() });
    assert!(
        back.iter()
            .any(|event| matches!(event, EngineToUi::LoadFinished { .. }))
    );
    assert_eq!(engine.url(), &web);
    assert_eq!(engine.security(), SecurityState::Local);
    let link = engine.dom().get_element_by_id("fl").unwrap();
    let (x, y) = node_center(&engine, link);
    let middle = click_at(&mut engine, x, y, MouseButton::Middle, Modifiers::NONE);
    assert!(
        !middle
            .iter()
            .any(|event| matches!(event, EngineToUi::OpenNewTab { .. }))
    );
    assert!(middle.iter().any(|event| matches!(
        event,
        EngineToUi::LoadFailed {
            error: LoadError::Security(_),
            security: SecurityState::Internal,
            ..
        }
    )));
    let snapshot = engine.snapshot();
    assert_eq!(snapshot.history_stack.len(), 2);
    assert_eq!(snapshot.history_index, 1);
    let back = engine.handle_command(UiToEngine::GoBack { tab_id: tab() });
    assert!(
        back.iter()
            .any(|event| matches!(event, EngineToUi::LoadFinished { .. }))
    );
    assert_eq!(engine.url(), &web);
}

#[test]
fn fragment_links_update_history_and_scroll_without_reloading() {
    let mut engine = make_engine(Config::default());
    let mut direct = fixture_url("fragments.html");
    direct.set_fragment(Some("second"));
    let events = engine.navigate(direct, None);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, EngineToUi::LoadFinished { .. }))
    );
    assert!(
        engine.scroll().y > 1000.0,
        "direct fragment navigation did not scroll: {}",
        engine.scroll().y
    );

    let mut engine = make_engine(Config::default());
    let plain = fixture_url("fragments.html");
    let _ = engine.navigate(plain.clone(), None);
    assert_eq!(engine.scroll().y, 0.0);
    let link = engine.dom().get_element_by_id("to_second").unwrap();
    let events = click_node(&mut engine, link);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, EngineToUi::LoadStarted { .. })),
        "fragment navigation must not reload the document"
    );
    assert!(events.iter().any(|event| matches!(
        event,
        EngineToUi::LoadFinished { final_url, .. } if final_url.fragment() == Some("second")
    )));
    assert_eq!(engine.url().fragment(), Some("second"));
    assert!(
        engine.scroll().y > 1000.0,
        "anchor scroll {}",
        engine.scroll().y
    );
    let snapshot = engine.snapshot();
    assert_eq!(snapshot.history_stack.len(), 2);
    assert_eq!(snapshot.history_index, 1);

    let back = engine.handle_command(UiToEngine::GoBack { tab_id: tab() });
    assert!(
        back.iter()
            .any(|event| matches!(event, EngineToUi::LoadFinished { .. }))
    );
    assert_eq!(engine.scroll().y, 0.0);
    let missing = engine.dom().get_element_by_id("to_missing").unwrap();
    let events = click_node(&mut engine, missing);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, EngineToUi::LoadStarted { .. }))
    );
    assert_eq!(engine.url().fragment(), Some("missing"));
    assert_eq!(
        engine.scroll().y,
        0.0,
        "missing anchor keeps scroll position"
    );

    let mut named = fixture_url("fragments.html");
    named.set_fragment(Some("named"));
    let _ = engine.navigate(named, None);
    assert!(
        engine.scroll().y > 1000.0,
        "named anchor scroll {}",
        engine.scroll().y
    );
}

#[test]
fn blank_click_blurs_focus_and_label_focuses_control() {
    let html = "<!doctype html><title>Focus</title><style>body{margin:0} input{display:block;width:120px;height:24px} #blank{width:200px;height:200px}</style><label id='lbl' for='inp'>Label</label><input id='inp'><div id='blank'>blank</div>";
    let server = TestServer::start(move |request| match request.path() {
        "/f" => TestResponse::html(html),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(server.url("/f"), None);
    let inp = engine.dom().get_element_by_id("inp").unwrap();
    let blank = engine.dom().get_element_by_id("blank").unwrap();
    let label = engine.dom().get_element_by_id("lbl").unwrap();

    let _ = click_node(&mut engine, inp);
    assert!(engine.dom().flags(inp).unwrap().focused());
    let _ = click_node(&mut engine, blank);
    assert!(!engine.dom().flags(inp).unwrap().focused());
    let _ = click_node(&mut engine, label);
    assert!(
        engine.dom().flags(inp).unwrap().focused(),
        "label click should focus its control"
    );
    let _ = click_node(&mut engine, blank);
    assert!(!engine.dom().flags(inp).unwrap().focused());
}

#[test]
fn find_state_recomputes_after_navigation_and_resize() {
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(fixture_url("find.html"), None);
    let events = engine.handle_command(UiToEngine::FindInPage {
        tab_id: tab(),
        query: "hello".to_string(),
        case_sensitive: false,
    });
    assert_eq!(find_results(&events), Some((1, 3)));
    let resized = engine.handle_command(UiToEngine::Resize {
        tab_id: tab(),
        width: 500,
        height: 400,
        scale_factor: 1.0,
    });
    assert!(
        find_results(&resized).is_some(),
        "resize should emit FindResults"
    );

    let nav = engine.navigate(fixture_url("second.html"), None);
    assert_eq!(
        find_results(&nav),
        Some((0, 0)),
        "navigation must clear stale find results"
    );
    let none = engine.handle_command(UiToEngine::FindInPage {
        tab_id: tab(),
        query: "hello".to_string(),
        case_sensitive: false,
    });
    assert_eq!(find_results(&none), Some((0, 0)));
}

#[test]
fn content_disposition_attachment_starts_download_instead_of_rendering() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html("<!doctype html><title>Page</title><p>page</p>"),
        "/attach" => {
            TestResponse::html("<!doctype html><title>Should Not Render</title><p>body</p>")
                .with_header(
                    "Content-Disposition",
                    "attachment; filename=\"report.html\"",
                )
        }
        "/inline" => TestResponse::html("<!doctype html><title>Inline</title><p>inline</p>")
            .with_header("Content-Disposition", "inline; filename=\"page.html\""),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Config::default());
    let page = server.url("/page");
    let _ = engine.navigate(page.clone(), None);

    let attach_url = server.url("/attach");
    let events = engine.navigate(attach_url.clone(), None);
    let download = has_event(&events, |event| match event {
        EngineToUi::StartDownload {
            tab_id,
            url,
            suggested_filename,
        } => Some((*tab_id, url.clone(), suggested_filename.clone())),
        _ => None,
    })
    .unwrap();
    assert_eq!(download.0, tab());
    assert_eq!(download.1, attach_url);
    assert_eq!(download.2.as_deref(), Some("report.html"));
    assert_eq!(engine.url(), &page, "attachment keeps the previous page");
    assert!(!engine.title().contains("Should Not Render"));
    assert!(!engine.is_loading());
    let finished = has_event(&events, |event| match event {
        EngineToUi::LoadFinished { final_url, .. } => Some(final_url.clone()),
        _ => None,
    })
    .unwrap();
    assert_eq!(finished, page);
    assert_eq!(engine.snapshot().history_stack.len(), 1);

    let inline_events = engine.navigate(server.url("/inline"), None);
    assert!(
        inline_events
            .iter()
            .any(|event| matches!(event, EngineToUi::LoadFinished { .. }))
    );
    assert_eq!(engine.title(), "Inline");
    assert!(
        !inline_events
            .iter()
            .any(|event| matches!(event, EngineToUi::StartDownload { .. }))
    );
}

#[test]
fn file_input_dialog_round_trip_multipart_and_reset() {
    let html = r#"<!doctype html><title>Upload</title><form id="f" action="/upload" method="post" enctype="multipart/form-data"><input id="file" type="file" name="upload"><input name="title" value="doc"><input id="reset" type="reset" value="Reset"><button id="go" type="submit" style="width:80px;height:24px">Go</button></form>"#;
    let server = TestServer::start(move |request| match request.path() {
        "/upload" => TestResponse::html("<!doctype html><title>Uploaded</title><p>ok</p>"),
        _ => TestResponse::html(html),
    });
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(server.url("/form"), None);
    let file = engine.dom().get_element_by_id("file").unwrap();
    let events = click_node(&mut engine, file);
    assert_eq!(
        has_event(&events, |event| match event {
            EngineToUi::OpenFileDialog { tab_id } => Some(*tab_id),
            _ => None,
        }),
        Some(tab())
    );
    assert!(matches!(
        engine.dom().form_state(file),
        Some(FormControlState::Text {
            value,
            input_type,
            ..
        }) if value.is_empty() && input_type == "file"
    ));

    let path =
        std::env::temp_dir().join(format!("browser-engine-upload-{}.txt", std::process::id()));
    std::fs::write(&path, b"hello upload").unwrap();
    let path_string = path.to_string_lossy().into_owned();
    let result = engine.handle_command(UiToEngine::FileInputResult {
        tab_id: tab(),
        path: Some(path_string.clone()),
    });
    assert!(!result.is_empty());
    assert!(matches!(
        engine.dom().form_state(file),
        Some(FormControlState::Text {
            value,
            input_type,
            ..
        }) if value == &path_string && input_type == "file"
    ));
    // File inputs are not text-editable.
    let _ = text_input(&mut engine, "xyz");
    assert!(matches!(
        engine.dom().form_state(file),
        Some(FormControlState::Text { value, .. }) if value == &path_string
    ));

    let go = engine.dom().get_element_by_id("go").unwrap();
    let submit_events = click_node(&mut engine, go);
    assert!(
        submit_events
            .iter()
            .any(|event| matches!(event, EngineToUi::LoadFinished { .. }))
    );
    assert_eq!(engine.title(), "Uploaded");
    let request = server.requests_for("/upload").pop().unwrap();
    let content_type = request.header("content-type").unwrap().to_string();
    let boundary = content_type.split("boundary=").nth(1).unwrap();
    let body = String::from_utf8_lossy(&request.body).into_owned();
    assert!(body.contains(&format!("--{boundary}\r\n")), "{body}");
    assert!(body.contains("Content-Disposition: form-data; name=\"title\"\r\n\r\ndoc\r\n"));
    let filename = path.file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        body.contains(&format!(
            "Content-Disposition: form-data; name=\"upload\"; filename=\"{filename}\""
        )),
        "{body}"
    );
    assert!(
        body.contains("Content-Type: text/plain\r\n\r\nhello upload\r\n"),
        "{body}"
    );
    assert!(body.ends_with(&format!("--{boundary}--\r\n")), "{body}");

    // Reset clears the selected file.
    let _ = engine.navigate(server.url("/form"), None);
    let file = engine.dom().get_element_by_id("file").unwrap();
    let _ = click_node(&mut engine, file);
    let _ = engine.handle_command(UiToEngine::FileInputResult {
        tab_id: tab(),
        path: Some(path_string),
    });
    assert!(engine.dom().form_state(file).is_some());
    let reset = engine.dom().get_element_by_id("reset").unwrap();
    let _ = click_node(&mut engine, reset);
    match engine.dom().form_state(file) {
        None => {}
        Some(FormControlState::Text { value, .. }) => assert!(value.is_empty()),
        other => panic!("unexpected reset file state: {other:?}"),
    }
    let _ = std::fs::remove_file(&path);
}

#[test]
fn file_visits_are_recorded_in_history_and_suggestions() {
    let config = Config::default();
    let storage = Arc::new(std::sync::Mutex::new(
        browser_storage::Storage::open_in_memory().unwrap(),
    ));
    let net = make_net(&config);
    let cfg = EngineConfig::from_config(config);
    let mut engine = PageEngine::new(TabId(1), cfg, net, Some(Arc::clone(&storage)));
    let url = fixture_url("basic.html");
    let _ = engine.navigate(url.clone(), None);
    // Visits are persisted on a background writer thread; poll briefly.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let guard = storage.lock().unwrap();
        let entries = guard.list_recent_history(10).unwrap();
        if entries.iter().any(|entry| entry.url == url.as_str()) {
            let suggestions = guard.suggest("basic", 10).unwrap();
            assert!(suggestions.iter().any(|item| item.url == url.as_str()));
            break;
        }
        drop(guard);
        assert!(
            Instant::now() < deadline,
            "history visit was not recorded asynchronously"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn background_persistence_writer_preserves_order_and_drains_on_drop() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let counter = Arc::new(AtomicUsize::new(0));
    let server_counter = Arc::clone(&counter);
    let server = TestServer::start(move |request| match request.path() {
        "/visit" => {
            let n = server_counter.fetch_add(1, Ordering::SeqCst) + 1;
            TestResponse::html(format!("<!doctype html><title>Visit {n}</title><p>{n}</p>"))
        }
        _ => TestResponse::not_found(),
    });
    let mut config = Config::default();
    config.javascript.mode = JsMode::Enabled;
    let storage = Arc::new(std::sync::Mutex::new(
        browser_storage::Storage::open_in_memory().unwrap(),
    ));
    let net = make_net(&config);
    let cfg = EngineConfig::from_config(config);
    let mut engine = PageEngine::new(TabId(1), cfg, net, Some(Arc::clone(&storage)));
    let url = server.url("/visit");
    for _ in 0..3 {
        let _ = engine.navigate(url.clone(), None);
    }
    engine.set_host_js_enabled("example.com", true);
    assert!(engine.js_enabled_for_host("example.com"));
    engine.set_host_blocker_enabled("example.com", false);
    engine.set_host_js_enabled("example.com", false);
    assert!(!engine.js_enabled_for_host("example.com"));
    // Dropping the engine drains the ordered writer before returning.
    drop(engine);
    let guard = storage.lock().unwrap();
    let entries = guard.list_recent_history(10).unwrap();
    let entry = entries
        .iter()
        .find(|entry| entry.url == url.as_str())
        .expect("visit recorded");
    assert_eq!(entry.visit_count, 3);
    assert_eq!(entry.title, "Visit 3", "visits must persist in FIFO order");
    let settings = guard.site_settings("example.com").unwrap().unwrap();
    assert_eq!(settings.js_enabled, Some(false));
    assert_eq!(settings.blocker_enabled, Some(false));
}

#[test]
fn file_page_js_allowlist_uses_file_site_key() {
    let mut config = Config::default();
    config.javascript.mode = JsMode::Allowlist;
    let storage = Arc::new(std::sync::Mutex::new(
        browser_storage::Storage::open_in_memory().unwrap(),
    ));
    storage
        .lock()
        .unwrap()
        .set_js_enabled("file://", Some(true))
        .unwrap();
    let net = make_net(&config);
    let cfg = EngineConfig::from_config(config);
    let mut engine = PageEngine::new(TabId(1), cfg, net, Some(storage));
    let _ = engine.navigate(fixture_url("basic.html"), None);
    assert!(engine.js_enabled_for_current());
    engine.set_host_js_enabled("file://", false);
    assert!(!engine.js_enabled_for_current());
}

#[test]
fn pointer_move_off_page_clears_hover_url() {
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(fixture_url("basic.html"), None);
    let link = engine.dom().get_element_by_id("link").unwrap();
    let (x, y) = node_center(&engine, link);
    let hover = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x,
        y,
    });
    assert_eq!(
        has_event(&hover, |event| match event {
            EngineToUi::HoverUrlChanged { url, .. } => Some(url.is_some()),
            _ => None,
        }),
        Some(true)
    );
    let clear = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: -1.0,
        y: -1.0,
    });
    assert_eq!(
        has_event(&clear, |event| match event {
            EngineToUi::HoverUrlChanged { url, .. } => Some(url.clone()),
            _ => None,
        }),
        Some(None)
    );
}

#[test]
fn worker_stop_cancels_slow_fetch_and_shutdown_is_bounded() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buffer = [0u8; 1024];
            let _ = std::io::Read::read(&mut stream, &mut buffer);
            let _ = started_tx.send(());
            std::thread::sleep(Duration::from_secs(2));
            let _ = std::io::Write::write_all(
                &mut stream,
                b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
            );
        }
    });
    let config = Config::default();
    let net = make_net(&config);
    let cfg = EngineConfig::from_config(config);
    let worker = TabWorker::spawn(TabId(5), cfg, net, None);
    let slow = Url::parse(&format!("http://{addr}/slow")).unwrap();
    worker
        .commands
        .send(UiToEngine::Navigate {
            tab_id: TabId(5),
            url: slow,
            referrer: None,
        })
        .unwrap();
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(worker.cancel_active());
    worker
        .commands
        .send(UiToEngine::Stop { tab_id: TabId(5) })
        .unwrap();
    let fast = fixture_url("basic.html");
    let nav_start = Instant::now();
    worker
        .commands
        .send(UiToEngine::Navigate {
            tab_id: TabId(5),
            url: fast,
            referrer: None,
        })
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut finished_fast = false;
    while Instant::now() < deadline && !finished_fast {
        if let Ok(EngineToUi::LoadFinished { final_url, .. }) =
            worker.events.recv_timeout(Duration::from_millis(200))
            && final_url.scheme() == "file"
        {
            finished_fast = true;
        }
    }
    assert!(finished_fast, "subsequent navigation did not complete");
    assert!(
        nav_start.elapsed() < Duration::from_secs(1),
        "stop did not abort promptly: {:?}",
        nav_start.elapsed()
    );
    worker.shutdown();

    let listener2 = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr2 = listener2.local_addr().unwrap();
    let (started2_tx, started2_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener2.accept() {
            let mut buffer = [0u8; 1024];
            let _ = std::io::Read::read(&mut stream, &mut buffer);
            let _ = started2_tx.send(());
            std::thread::sleep(Duration::from_secs(2));
        }
    });
    let config2 = Config::default();
    let worker2 = TabWorker::spawn(
        TabId(6),
        EngineConfig::from_config(config2.clone()),
        make_net(&config2),
        None,
    );
    let slow2 = Url::parse(&format!("http://{addr2}/slow")).unwrap();
    worker2
        .commands
        .send(UiToEngine::Navigate {
            tab_id: TabId(6),
            url: slow2,
            referrer: None,
        })
        .unwrap();
    started2_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let shutdown_start = Instant::now();
    worker2.shutdown();
    assert!(
        shutdown_start.elapsed() < Duration::from_millis(600),
        "shutdown stalled: {:?}",
        shutdown_start.elapsed()
    );
}

#[test]
fn fragment_forward_restores_anchor_scroll_after_back() {
    let mut engine = make_engine(Config::default());
    let plain = fixture_url("fragments.html");
    let _ = engine.navigate(plain.clone(), None);
    assert_eq!(engine.scroll().y, 0.0);
    let link = engine.dom().get_element_by_id("to_second").unwrap();
    let events = click_node(&mut engine, link);
    assert!(events.iter().any(|event| matches!(
        event,
        EngineToUi::LoadFinished {
            same_document: true,
            ..
        }
    )));
    let anchor_scroll = engine.scroll().y;
    assert!(anchor_scroll > 1000.0, "anchor scroll {anchor_scroll}");

    let back = engine.handle_command(UiToEngine::GoBack { tab_id: tab() });
    assert!(
        back.iter()
            .any(|event| matches!(event, EngineToUi::LoadFinished { .. }))
    );
    assert_eq!(engine.url().fragment(), None);
    assert_eq!(engine.scroll().y, 0.0);

    let forward = engine.handle_command(UiToEngine::GoForward { tab_id: tab() });
    let finished = has_event(&forward, |event| match event {
        EngineToUi::LoadFinished { final_url, .. } => Some(final_url.clone()),
        _ => None,
    })
    .expect("forward navigation finishes");
    assert_eq!(finished.fragment(), Some("second"));
    assert_eq!(engine.url().fragment(), Some("second"));
    assert!(
        (engine.scroll().y - anchor_scroll).abs() < 0.5,
        "forward must restore anchor scroll {anchor_scroll}, got {}",
        engine.scroll().y
    );
}

#[test]
fn navigation_away_preserves_previous_history_scroll_for_back() {
    let mut engine = make_engine(Config::default());
    let plain = fixture_url("fragments.html");
    let second = fixture_url("second.html");
    let _ = engine.navigate(plain.clone(), None);
    let scrolled = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 500.0,
    });
    assert!(
        scrolled
            .iter()
            .any(|event| matches!(event, EngineToUi::FrameReady { .. }))
    );
    assert_eq!(engine.scroll().y, 500.0);
    let _ = engine.navigate(second.clone(), Some(plain.clone()));
    assert_eq!(engine.url(), &second);
    assert_eq!(engine.scroll().y, 0.0);
    let back = engine.handle_command(UiToEngine::GoBack { tab_id: tab() });
    assert!(
        back.iter()
            .any(|event| matches!(event, EngineToUi::LoadFinished { .. }))
    );
    assert_eq!(engine.url(), &plain);
    assert_eq!(
        engine.scroll().y,
        500.0,
        "back must restore the previous page's scroll offset"
    );
}
