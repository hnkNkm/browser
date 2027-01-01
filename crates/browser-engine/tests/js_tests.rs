#![cfg(feature = "js-engine")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use browser_common::{
    Color, EngineToUi, KeyEvent, Modifiers, MouseButton, NodeId, Size, TabId, UiToEngine,
};
use browser_engine::headless::{HeadlessOptions, dump_dom, load_page};
use browser_engine::{EngineConfig, PageEngine};
use browser_gfx::ScrollbarAxis;
use browser_layout::ScrollbarOwner;
use browser_storage::{Config, JsMode};
use support::{
    TestResponse, TestServer, fixture_path, fixture_text, has_event, last_frame, make_engine,
    make_net, node_center, pixel,
};

fn tab() -> TabId {
    TabId(1)
}

fn js_config(mode: JsMode, max_execution_ms: u64) -> Config {
    let mut config = Config::default();
    config.javascript.mode = mode;
    config.javascript.max_execution_ms = max_execution_ms;
    config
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

fn layout_text(engine: &PageEngine) -> String {
    engine
        .layout()
        .text_fragments()
        .iter()
        .filter(|fragment| fragment.visible)
        .map(|fragment| &*fragment.text)
        .collect::<Vec<_>>()
        .join(" ")
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(0))
        .unwrap_or(0)
}

fn serve_page(html: String) -> TestServer {
    TestServer::start(move |request| match request.path() {
        "/data" => TestResponse::bytes(b"hello-fetch".to_vec(), "text/plain; charset=utf-8"),
        "/" | "/js" | "/click" | "/timeout" | "/timer" | "/fetch" | "/ls" => {
            TestResponse::html(html.clone())
        }
        _ => TestResponse::not_found(),
    })
}

#[test]
fn js_inline_script_runs_updates_dom_and_title() {
    let server = serve_page(fixture_text("js_basic.html"));
    let mut engine = make_engine(js_config(JsMode::Enabled, 100));
    let url = server.url("/js");
    let events = engine.navigate(url, None);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, EngineToUi::LoadFinished { .. }))
    );
    let title = has_event(&events, |event| match event {
        EngineToUi::TitleChanged { title, .. } => Some(title.clone()),
        _ => None,
    });
    assert_eq!(title.as_deref(), Some("Changed"));
    assert_eq!(engine.title(), "Changed");
    assert!(engine.js_enabled_for_current());
    assert!(engine.dump_dom().contains("JS works"));
    assert!(
        layout_text(&engine).contains("JS works"),
        "{}",
        layout_text(&engine)
    );
    let frame = last_frame(&events).unwrap();
    assert!(frame.is_valid());
}

#[test]
fn js_allowlist_blocks_until_site_enabled_and_disabled_mode_blocks() {
    let server = serve_page(fixture_text("js_basic.html"));
    let config = js_config(JsMode::Allowlist, 100);
    let mut engine = make_engine(config);
    let _ = engine.navigate(server.url("/js"), None);
    assert_eq!(engine.title(), "JS Original");
    assert!(!layout_text(&engine).contains("JS works"));
    assert!(!engine.js_enabled_for_current());

    engine.set_host_js_enabled("127.0.0.1", true);
    let pending = engine.take_pending_events();
    assert!(
        pending
            .iter()
            .any(|e| matches!(e, EngineToUi::LoadFinished { .. }))
    );
    assert_eq!(engine.title(), "Changed");
    assert!(layout_text(&engine).contains("JS works"));
    assert!(engine.js_enabled_for_current());

    engine.set_host_js_enabled("127.0.0.1", false);
    let pending = engine.take_pending_events();
    assert!(
        pending
            .iter()
            .any(|e| matches!(e, EngineToUi::LoadFinished { .. }))
    );
    assert_eq!(engine.title(), "JS Original");
    assert!(!layout_text(&engine).contains("JS works"));

    let mut disabled = make_engine(js_config(JsMode::Disabled, 100));
    let _ = disabled.navigate(server.url("/js"), None);
    assert_eq!(disabled.title(), "JS Original");
    assert!(!layout_text(&disabled).contains("JS works"));
    assert!(!disabled.js_enabled_for_current());
}

#[test]
fn js_timeout_watchdog_stops_infinite_loop() {
    let server = serve_page(fixture_text("js_timeout.html"));
    let mut engine = make_engine(js_config(JsMode::Enabled, 50));
    let started = Instant::now();
    let events = engine.navigate(server.url("/timeout"), None);
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "timeout watchdog took {:?}",
        started.elapsed()
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, EngineToUi::LoadFinished { .. }))
    );
    assert_eq!(engine.title(), "Timeout");
    assert!(layout_text(&engine).contains("alive"));
    // A single watchdog timeout does not discard the runtime: remaining
    // scripts and lifecycle events still run.
    assert!(engine.js_enabled_for_current());
    assert!(
        layout_text(&engine).contains("ran-dcl"),
        "{}",
        layout_text(&engine)
    );
    let frame = last_frame(&events).unwrap();
    assert!(frame.is_valid());
    // The tab remains usable after a script watchdog abort. The short page
    // clamps the scroll at zero, so no new frame is needed.
    let scroll = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 5.0,
    });
    assert!(
        scroll.is_empty(),
        "no-op scroll at the boundary must not emit a frame"
    );
    assert_eq!(engine.scroll().y, 0.0);
}

#[test]
fn js_click_prevent_default_and_dom_mutation() {
    let server = serve_page(fixture_text("js_click.html"));
    let mut engine = make_engine(js_config(JsMode::Enabled, 100));
    let url = server.url("/click");
    let _ = engine.navigate(url.clone(), None);
    let no = engine.dom().get_element_by_id("no").unwrap();
    let events = click_node(&mut engine, no);
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, EngineToUi::LoadStarted { .. }))
    );
    assert_eq!(engine.url(), &url);
    assert!(
        engine.dump_dom().contains("clicked"),
        "{}",
        engine.dump_dom()
    );
    assert!(layout_text(&engine).contains("clicked"));
    assert!(last_frame(&events).is_some());

    let btn = engine.dom().get_element_by_id("btn").unwrap();
    let events = click_node(&mut engine, btn);
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, EngineToUi::LoadStarted { .. }))
    );
    assert!(engine.dump_dom().contains("btn"));
    assert!(layout_text(&engine).contains("btn"));
    assert!(last_frame(&events).is_some());
}

#[test]
fn js_timer_fires_on_tick_and_idle_tick_produces_nothing() {
    let server = serve_page(fixture_text("js_timer.html"));
    let mut engine = make_engine(js_config(JsMode::Enabled, 100));
    let _ = engine.navigate(server.url("/timer"), None);
    assert!(layout_text(&engine).contains("no"));
    let now = now_ms().saturating_add(100);
    let events = engine.tick(now);
    assert!(last_frame(&events).is_some(), "events: {events:?}");
    assert!(
        layout_text(&engine).contains("fired"),
        "{}",
        layout_text(&engine)
    );
    let idle = engine.tick(now);
    assert!(idle.is_empty(), "idle tick produced {idle:?}");
}

#[test]
fn js_fetch_cors_and_xhr_local_server_matrix() {
    let asset_base = Arc::new(Mutex::new(String::new()));
    let page_origin = Arc::new(Mutex::new(String::new()));
    let page_origin_asset = Arc::clone(&page_origin);
    let asset_server =
        TestServer::start(
            move |request| match (request.method.as_str(), request.path()) {
                ("GET", "/plain") => TestResponse::bytes(b"plain".to_vec(), "text/plain"),
                ("GET", "/wild") => TestResponse::bytes(b"wild".to_vec(), "text/plain")
                    .with_header("Access-Control-Allow-Origin", "*"),
                ("GET", "/exact") => {
                    let origin = page_origin_asset
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner())
                        .clone();
                    TestResponse::bytes(b"exact".to_vec(), "text/plain")
                        .with_header("Access-Control-Allow-Origin", origin)
                }
                ("GET", "/cred-wild") => TestResponse::bytes(b"bad".to_vec(), "text/plain")
                    .with_header("Access-Control-Allow-Origin", "*")
                    .with_header("Access-Control-Allow-Credentials", "true"),
                ("GET", "/cred-ok") => {
                    let origin = page_origin_asset
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner())
                        .clone();
                    TestResponse::bytes(b"cred-ok".to_vec(), "text/plain")
                        .with_header("Access-Control-Allow-Origin", origin)
                        .with_header("Access-Control-Allow-Credentials", "true")
                }
                ("OPTIONS", "/preflight") => {
                    let origin = page_origin_asset
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner())
                        .clone();
                    TestResponse::bytes(Vec::new(), "text/plain")
                        .with_header("Access-Control-Allow-Origin", origin)
                        .with_header("Access-Control-Allow-Methods", "PUT")
                        .with_header("Access-Control-Allow-Headers", "x-custom")
                }
                ("PUT", "/preflight") => {
                    let origin = page_origin_asset
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner())
                        .clone();
                    TestResponse::bytes(
                        format!("put:{}", request.body_string()).into_bytes(),
                        "text/plain",
                    )
                    .with_header("Access-Control-Allow-Origin", origin)
                }
                ("OPTIONS", "/preflight-fail") => TestResponse::bytes(Vec::new(), "text/plain"),
                ("PUT", "/preflight-fail") => {
                    let origin = page_origin_asset
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner())
                        .clone();
                    TestResponse::bytes(b"should-not-run".to_vec(), "text/plain")
                        .with_header("Access-Control-Allow-Origin", origin)
                }
                ("OPTIONS", "/xhr") => {
                    let origin = page_origin_asset
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner())
                        .clone();
                    TestResponse::bytes(Vec::new(), "text/plain")
                        .with_header("Access-Control-Allow-Origin", origin)
                        .with_header("Access-Control-Allow-Credentials", "true")
                        .with_header("Access-Control-Allow-Methods", "GET")
                        .with_header("Access-Control-Allow-Headers", "x-custom")
                }
                ("GET", "/xhr") => {
                    let origin = page_origin_asset
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner())
                        .clone();
                    TestResponse::bytes(b"xhr-body".to_vec(), "text/plain")
                        .with_header("Access-Control-Allow-Origin", origin)
                        .with_header("Access-Control-Allow-Credentials", "true")
                        .with_header("Access-Control-Expose-Headers", "X-Test")
                        .with_header("X-Test", "yes")
                        .with_header("Set-Cookie", "hidden=1; Path=/")
                }
                _ => TestResponse::not_found(),
            },
        );
    let base = asset_server
        .url("/")
        .as_str()
        .trim_end_matches('/')
        .to_string();
    *asset_base
        .lock()
        .unwrap_or_else(|poison| poison.into_inner()) = base.clone();
    let asset_base_page = Arc::clone(&asset_base);
    let page_server = TestServer::start(move |request| match request.path() {
        "/fetch" => {
            let base = asset_base_page
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .clone();
            TestResponse::html(format!(
                r#"<!doctype html><title>CORS</title><p id="out">none</p><script>
document.cookie = 'sess=abc; Path=/';
const base = '{base}';
function result(url, options) {{
  return fetch(url, options).then(function (r) {{
    return r.text().then(function (t) {{ return r.status + ':' + r.type + ':' + t; }});
  }}).catch(function () {{ return 'err'; }});
}}
const pending = [
  result('/data'),
  result(base + '/plain'),
  result(base + '/plain', {{ mode: 'no-cors' }}),
  result(base + '/wild'),
  result(base + '/exact'),
  result(base + '/cred-wild', {{ credentials: 'include' }}),
  result(base + '/cred-ok', {{ credentials: 'include' }}),
  result(base + '/preflight', {{ method: 'PUT', headers: {{ 'X-Custom': 'v' }}, body: 'body' }}),
  result(base + '/preflight-fail', {{ method: 'PUT', headers: {{ 'X-Custom': 'v' }}, body: 'body' }})
];
let xhr;
try {{
  xhr = new XMLHttpRequest();
  xhr.open('GET', base + '/xhr', false);
  xhr.withCredentials = true;
  xhr.setRequestHeader('X-Custom', 'xhr');
  xhr.send();
  var xhrHeaders = xhr.getAllResponseHeaders ? xhr.getAllResponseHeaders().toLowerCase() : '';
  var xhrText = xhr.status + ':' + xhr.statusText + ':' + xhr.responseText + ':' +
    xhr.getResponseHeader('x-test') + ':' + (xhrHeaders.indexOf('x-test: yes') >= 0) + ':' +
    (xhrHeaders.indexOf('set-cookie') < 0);
}} catch (e) {{
  var xhrText = 'xhr-err:' + e.name + ':' + e.message;
}}
Promise.all(pending).then(function (values) {{
  document.getElementById('out').textContent = values.join('|') + '|' + xhrText;
}});
</script>"#
            ))
        }
        "/data" => TestResponse::bytes(b"same".to_vec(), "text/plain"),
        _ => TestResponse::not_found(),
    });
    *page_origin
        .lock()
        .unwrap_or_else(|poison| poison.into_inner()) = page_server
        .url("/")
        .as_str()
        .trim_end_matches('/')
        .to_string();
    let mut engine = make_engine(js_config(JsMode::Enabled, 400));
    let _ = engine.navigate(page_server.url("/fetch"), None);
    let expected = "200:basic:same|err|0:opaque:|200:cors:wild|200:cors:exact|err|200:cors:cred-ok|200:cors:put:body|err|200:OK:xhr-body:yes:true:true";
    // Streaming fetch resolves asynchronously through the tab worker wake /
    // tick loop; pump the engine until the Promise.all result lands.
    let mut dom = engine.dump_dom();
    for _ in 0..400 {
        if dom.contains(&format!("id=\"out\">{expected}<")) {
            break;
        }
        let _ = engine.tick(now_ms());
        dom = engine.dump_dom();
        if dom.contains(&format!("id=\"out\">{expected}<")) {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(dom.contains(&format!("id=\"out\">{expected}<")), "{dom}");
    assert_eq!(page_server.requests_for("/data").len(), 1);
    let plain = asset_server.requests_for("/plain");
    assert_eq!(plain.len(), 2);
    assert_eq!(
        plain[0].header("origin"),
        Some(page_server.url("/").as_str().trim_end_matches('/'))
    );
    assert_eq!(
        plain[1].header("origin"),
        None,
        "no-cors requests omit Origin"
    );
    assert_eq!(asset_server.requests_for("/wild").len(), 1);
    assert_eq!(asset_server.requests_for("/exact").len(), 1);
    assert_eq!(asset_server.requests_for("/cred-wild").len(), 1);
    let cred_ok = asset_server.requests_for("/cred-ok");
    assert_eq!(cred_ok.len(), 1);
    assert!(
        cred_ok[0]
            .header("cookie")
            .is_some_and(|value| value.contains("sess=abc")),
        "credentialed request cookie header: {:?}",
        cred_ok[0].headers
    );
    let preflight: Vec<_> = asset_server
        .requests()
        .into_iter()
        .filter(|request| request.path() == "/preflight")
        .collect();
    assert_eq!(preflight.len(), 2, "OPTIONS + PUT expected: {preflight:?}");
    assert_eq!(preflight[0].method, "OPTIONS");
    assert_eq!(
        preflight[0].header("access-control-request-method"),
        Some("PUT")
    );
    assert!(
        preflight[0]
            .header("access-control-request-headers")
            .is_some_and(|value| value.to_ascii_lowercase().contains("x-custom"))
    );
    assert_eq!(preflight[1].method, "PUT");
    assert_eq!(preflight[1].body_string(), "body");
    let failed_preflight: Vec<_> = asset_server
        .requests()
        .into_iter()
        .filter(|request| request.path() == "/preflight-fail")
        .collect();
    assert_eq!(failed_preflight.len(), 1);
    assert_eq!(failed_preflight[0].method, "OPTIONS");
    let xhr: Vec<_> = asset_server
        .requests_for("/xhr")
        .into_iter()
        .filter(|request| request.method == "GET")
        .collect();
    assert_eq!(xhr.len(), 1);
    assert_eq!(xhr[0].header("x-custom"), Some("xhr"));
    assert!(
        xhr[0]
            .header("cookie")
            .is_some_and(|value| value.contains("sess=abc"))
    );
}

#[test]
fn js_local_storage_persists_per_origin_across_reload() {
    let html = "<!doctype html><title>Storage</title><p id='out'>none</p><script>\
var n = Number(localStorage.getItem('n') || '0') + 1;\
localStorage.setItem('n', String(n));\
document.getElementById('out').textContent = String(n);\
</script>";
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 100));
    let _ = engine.navigate(server.url("/ls"), None);
    let first = layout_text(&engine);
    assert!(first.contains('1'), "{first}");
    let events = engine.handle_command(UiToEngine::Reload {
        tab_id: tab(),
        bypass_cache: true,
    });
    assert!(
        events
            .iter()
            .any(|e| matches!(e, EngineToUi::LoadFinished { .. }))
    );
    let second = layout_text(&engine);
    assert!(second.contains('2'), "{second}");
}

#[test]
fn js_push_state_updates_url_and_history() {
    let html = "<!doctype html><title>Push</title><p id='u'>init</p><script>\
history.pushState({x: 1}, '', '/pushed');\
document.getElementById('u').textContent = location.pathname;\
</script>";
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 100));
    let base = server.url("/ls");
    let events = engine.navigate(base.clone(), None);
    assert_eq!(engine.url(), &server.url("/pushed"));
    assert!(
        engine.dump_dom().contains("/pushed"),
        "{}",
        engine.dump_dom()
    );
    let pushed_history = events.iter().any(|event| {
        matches!(
            event,
            EngineToUi::HistoryStateChanged {
                can_go_back: true,
                can_go_forward: false,
                ..
            }
        )
    });
    assert!(pushed_history, "events: {events:?}");
    let _ = base;
}

#[test]
fn js_document_title_syncs_dom_getter_and_history() {
    let titled = "<!DOCTYPE html><html><head><title>Old</title></head><body>\
<p id='x'>pre</p><script>\
document.title = 'JS Title';\
document.getElementById('x').textContent = document.title;\
</script></body></html>";
    let untitled = "<!DOCTYPE html><body><p id='y'>pre</p><script>\
document.title = 'Made Title';\
document.getElementById('y').textContent = document.title;\
</script></body>";
    let server = TestServer::start(move |request| match request.path() {
        "/titled" => TestResponse::html(titled),
        "/untitled" => TestResponse::html(untitled),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 100));
    let events = engine.navigate(server.url("/titled"), None);
    assert_eq!(engine.title(), "JS Title");
    let last_title = events.iter().rev().find_map(|event| match event {
        EngineToUi::TitleChanged { title, .. } => Some(title.clone()),
        _ => None,
    });
    assert_eq!(last_title.as_deref(), Some("JS Title"));
    let dom_html = engine.dump_dom();
    assert!(dom_html.contains("<title>JS Title</title>"), "{dom_html}");
    let title_node = engine
        .dom()
        .descendants(NodeId::ROOT)
        .into_iter()
        .find(|node| engine.dom().tag_name(*node) == Some("title"))
        .unwrap();
    assert_eq!(engine.dom().text_content(title_node), "JS Title");
    let x = engine.dom().get_element_by_id("x").unwrap();
    assert_eq!(engine.dom().text_content(x), "JS Title");
    let snapshot = engine.snapshot();
    assert_eq!(
        snapshot.history_stack[snapshot.history_index].title,
        "JS Title"
    );
    assert!(last_frame(&events).is_some());

    // A document without <title> gets a new <title> under <head>.
    let _ = engine.navigate(server.url("/untitled"), None);
    assert_eq!(engine.title(), "Made Title");
    let dom_html = engine.dump_dom();
    assert!(dom_html.contains("<title>Made Title</title>"), "{dom_html}");
    let title_node = engine
        .dom()
        .descendants(NodeId::ROOT)
        .into_iter()
        .find(|node| engine.dom().tag_name(*node) == Some("title"))
        .unwrap();
    assert_eq!(engine.dom().text_content(title_node), "Made Title");
    let y = engine.dom().get_element_by_id("y").unwrap();
    assert_eq!(engine.dom().text_content(y), "Made Title");
}

#[test]
fn js_keyboard_and_worker_smoke() {
    // A JS keydown listener sees keyboard events dispatched by the engine.
    let html = "<!doctype html><title>Keys</title><p id='k'>none</p><input id='in'><script>\
document.getElementById('in').addEventListener('keydown', function(e) { document.getElementById('k').textContent = e.key; });\
</script>";
    let server = serve_page(html.to_string());
    let config = js_config(JsMode::Enabled, 100);
    let mut engine = make_engine(config);
    let _ = engine.navigate(server.url("/"), None);
    let input = engine.dom().get_element_by_id("in").unwrap();
    let _ = click_node(&mut engine, input);
    let _ = engine.handle_command(UiToEngine::KeyInput {
        tab_id: tab(),
        key: KeyEvent::new("KeyZ", "z", Some("z".into()), Modifiers::NONE),
    });
    let _ = engine.handle_command(UiToEngine::TextInput {
        tab_id: tab(),
        text: "z".to_string(),
    });
    assert!(engine.dump_dom().contains(">z<"), "{}", engine.dump_dom());
    assert!(
        engine.dump_dom().contains("id=\"k\">z<"),
        "{}",
        engine.dump_dom()
    );
}

#[test]
fn js_worker_runs_scripts_on_worker_thread() {
    let server = serve_page(fixture_text("js_basic.html"));
    let config = js_config(JsMode::Enabled, 100);
    let net = make_net(&config);
    let engine_cfg = EngineConfig::from_config(config);
    let worker = browser_engine::TabWorker::spawn(TabId(4), engine_cfg, net, None);
    worker
        .commands
        .send(UiToEngine::Navigate {
            tab_id: TabId(4),
            url: server.url("/js"),
            referrer: None,
        })
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut title = None;
    let mut finished = false;
    while Instant::now() < deadline && !(finished && title.as_deref() == Some("Changed")) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match worker.events.recv_timeout(remaining) {
            Ok(EngineToUi::TitleChanged { title: t, .. }) => title = Some(t),
            Ok(EngineToUi::LoadFinished { .. }) => finished = true,
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    assert!(finished);
    assert_eq!(title.as_deref(), Some("Changed"));
    let _ = worker
        .commands
        .send(UiToEngine::CloseTab { tab_id: TabId(4) });
    worker.shutdown();
}

#[test]
fn js_keyup_fires_for_text_and_non_text_keyboard_input() {
    let html = "<!doctype html><title>Keyup</title><input id='q'><p id='out'>none</p><script>\
var count = 0;\
var q = document.getElementById('q');\
q.addEventListener('keyup', function(e) {\
  count++;\
  document.getElementById('out').textContent = count + '|' + e.key + '|' + e.code + '|' + (e.shiftKey ? 'S' : 'N') + '|' + q.value;\
});\
</script>";
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 100));
    let _ = engine.navigate(server.url("/"), None);
    let input = engine.dom().get_element_by_id("q").unwrap();
    let _ = click_node(&mut engine, input);

    let _ = engine.handle_command(UiToEngine::TextInput {
        tab_id: tab(),
        text: "a".to_string(),
    });
    assert!(
        engine.dump_dom().contains("id=\"out\">1|a|KeyA|N|a<"),
        "{}",
        engine.dump_dom()
    );

    // Space arrives as KeyInput followed by TextInput: one keydown and one
    // keyup, with keyup seeing the updated value.
    let _ = engine.handle_command(UiToEngine::KeyInput {
        tab_id: tab(),
        key: KeyEvent::new("Space", " ", Some(" ".into()), Modifiers::NONE),
    });
    let _ = engine.handle_command(UiToEngine::TextInput {
        tab_id: tab(),
        text: " ".to_string(),
    });
    assert!(
        engine.dump_dom().contains("id=\"out\">2| |Space|N|a <"),
        "{}",
        engine.dump_dom()
    );

    // Non-text keys dispatch keyup after the default edit action.
    let _ = engine.handle_command(UiToEngine::KeyInput {
        tab_id: tab(),
        key: KeyEvent::new("Backspace", "Backspace", None, Modifiers::NONE),
    });
    assert!(
        engine
            .dump_dom()
            .contains("id=\"out\">3|Backspace|Backspace|N|a<"),
        "{}",
        engine.dump_dom()
    );

    let modifiers = Modifiers {
        shift: true,
        ..Modifiers::NONE
    };
    let _ = engine.handle_command(UiToEngine::KeyInput {
        tab_id: tab(),
        key: KeyEvent::new("ArrowLeft", "ArrowLeft", None, modifiers),
    });
    assert!(
        engine
            .dump_dom()
            .contains("id=\"out\">4|ArrowLeft|ArrowLeft|S|a<"),
        "{}",
        engine.dump_dom()
    );
}

#[test]
fn js_node_get_elements_by_tag_name_searches_descendants() {
    let html = "<!doctype html><title>Lookup</title>\
<div id='root'><p><input id='a' type='checkbox'></p><p><input id='b'></p></div>\
<p id='out'>none</p><script>\
var root = document.getElementById('root');\
var inputs = root.getElementsByTagName('input');\
inputs[0].checked = true;\
var ps = root.getElementsByTagName('P');\
document.getElementById('out').textContent = inputs.length + '|' + ps.length + '|' + inputs[0].id + '|' + inputs[1].id + '|' + inputs[0].checked;\
</script>";
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 100));
    let _ = engine.navigate(server.url("/"), None);
    assert!(
        engine.dump_dom().contains("id=\"out\">2|2|a|b|true<"),
        "{}",
        engine.dump_dom()
    );
}

#[test]
fn js_inner_text_fallback_keeps_search_handler_from_throwing() {
    let html = "<!doctype html><title>Search</title><style>.hidden{display:none}</style>\
<input id='q'><nav id='MenuContents'><ul>\
<li id='a'><input type='checkbox' class='toggle'><a>Alpha</a></li>\
<li id='empty'></li>\
</ul></nav><script>\
var e = document.getElementById('q'), t = document.getElementById('MenuContents');\
e.addEventListener('keyup', function () {\
  var n = t.children[0];\
  Array.from(n.children).map(function (t) {\
    var s = t.textContent || t.innerText;\
    var input = t.getElementsByTagName('input');\
    s.toUpperCase().includes(e.value.toUpperCase()) ? (t.classList.remove('hidden'), input && input[0] && (input[0].checked = true)) : (t.classList.add('hidden'), input && input[0] && (input[0].checked = false));\
  });\
});\
</script>";
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 100));
    let _ = engine.navigate(server.url("/"), None);
    let input = engine.dom().get_element_by_id("q").unwrap();
    let _ = click_node(&mut engine, input);
    let _ = engine.handle_command(UiToEngine::TextInput {
        tab_id: tab(),
        text: "zz".to_string(),
    });
    let dom = engine.dump_dom();
    let a = engine.dom().get_element_by_id("a").unwrap();
    let empty = engine.dom().get_element_by_id("empty").unwrap();
    let hidden = |node: NodeId| {
        engine
            .dom()
            .get_attribute(node, "class")
            .is_some_and(|v| v.split_whitespace().any(|c| c == "hidden"))
    };
    assert!(hidden(a), "matching item hidden: {dom}");
    assert!(
        hidden(empty),
        "empty item must not throw on innerText fallback: {dom}"
    );
    assert!(
        engine
            .dom()
            .get_attribute(empty, "class")
            .is_some_and(|v| v.contains("hidden")),
        "{dom}"
    );
}

#[test]
fn js_clone_node_and_scoped_query_selector_support_copy_script() {
    let html = "<!doctype html><title>Clone</title>\
<div id='src' class='box' title='hi' data-value='7'><span class='a conum'>one</span><b>two</b><i>three</i></div>\
<p id='out'>none</p><script>\
var src = document.getElementById('src');\
var deep = src.cloneNode(true);\
var shallow = src.cloneNode(false);\
var clones = deep.querySelectorAll('.conum, .conum + b');\
var removed = [];\
for (var i = 0; i < clones.length; i++) { removed.push(clones[i].tagName); clones[i].remove(); }\
document.getElementById('out').textContent = deep.tagName + '|' + deep.className + '|' + deep.getAttribute('data-value') + '|' + deep.children.length + '|' + deep.textContent + '|' + shallow.children.length + '|' + removed.join(',');\
</script>";
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 100));
    let _ = engine.navigate(server.url("/"), None);
    assert!(
        engine
            .dump_dom()
            .contains("id=\"out\">DIV|box|7|1|three|0|SPAN,B<"),
        "{}",
        engine.dump_dom()
    );
}

#[test]
fn js_module_scripts_inline_meta_and_external_relative_import() {
    let server = TestServer::start(|request| {
        match request.path() {
        "/mod" => TestResponse::html(
            "<!doctype html><title>Mod</title><body><p id='inline'>none</p>\
<script type='module'>export const inlineValue = 1; document.getElementById('inline').textContent = 'inline:' + import.meta.url;</script>\
</body>",
        ),
        "/ext" => TestResponse::html(
            "<!doctype html><title>ModExt</title><body><p id='out'>none</p>\
<script type='module' src='/mod-main.js'></script></body>",
        ),
        "/mod-main.js" => TestResponse::bytes(
            b"import { value } from './mod-dep.js';\ndocument.getElementById('out').textContent = value + '|' + import.meta.url;\nexport const done = true;".to_vec(),
            "text/javascript",
        ),
        "/mod-dep.js" => {
            TestResponse::bytes(b"export const value = 'mod-ok';".to_vec(), "text/javascript")
        }
        _ => TestResponse::not_found(),
    }
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/mod"), None);
    let dom = engine.dump_dom();
    assert!(
        dom.contains(&format!("inline:{}#inline-0", server.url("/mod"))),
        "{dom}"
    );

    let _ = engine.navigate(server.url("/ext"), None);
    let dom = engine.dump_dom();
    assert!(
        dom.contains(&format!("id=\"out\">mod-ok|{}", server.url("/mod-main.js"))),
        "{dom}"
    );
    assert_eq!(server.requests_for("/mod-dep.js").len(), 1);
}

#[test]
fn js_lifecycle_dom_content_loaded_and_load_events() {
    let html = "<!doctype html><title>Life</title><p id='out'>none</p><script>\
document.addEventListener('DOMContentLoaded', function(e) { document.body.setAttribute('data-dcl', document.readyState + ':' + (e.target === document)); });\
window.addEventListener('load', function(e) { document.body.setAttribute('data-load', document.readyState + ':' + (e.target === window)); document.title = 'Loaded'; });\
document.getElementById('out').textContent = 'initial:' + document.readyState;\
</script>";
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 100));
    let events = engine.navigate(server.url("/js"), None);
    let dom = engine.dump_dom();
    assert!(dom.contains("id=\"out\">initial:loading<"), "{dom}");
    assert!(dom.contains("data-dcl=\"interactive:true\""), "{dom}");
    assert!(dom.contains("data-load=\"complete:true\""), "{dom}");
    assert_eq!(engine.title(), "Loaded");
    assert!(
        events.iter().any(
            |event| matches!(event, EngineToUi::TitleChanged { title, .. } if title == "Loaded")
        )
    );
}

#[test]
fn js_dynamic_scripts_execute_once_and_fire_load_error() {
    let server = TestServer::start(|request| {
        match request.path() {
        "/dyn" => TestResponse::html(
            "<!doctype html><title>Dyn</title><head></head><body><p id='out'>none</p>\
<p id='status'>idle</p><p id='err'>idle</p><script>\
var s = document.createElement('script');\
s.src = '/dyn-a.js';\
s.async = true;\
s.onload = function() { document.getElementById('status').textContent = 'loaded'; };\
s.onerror = function() { document.getElementById('status').textContent = 'error'; };\
document.head.appendChild(s);\
document.body.appendChild(s);\
var bad = document.createElement('script');\
bad.src = '/missing.js';\
bad.onerror = function() { document.getElementById('err').textContent = 'errored'; };\
document.head.appendChild(bad);\
var inline = document.createElement('script');\
inline.textContent = \"window.__dynInline = (window.__dynInline || 0) + 1; document.getElementById('out').textContent = 'inline:' + window.__dynInline;\";\
document.body.appendChild(inline);\
</script></body>",
        ),
        "/dyn-a.js" => TestResponse::bytes(
            b"window.__dynRuns = (window.__dynRuns || 0) + 1; document.getElementById('out').textContent = 'dyn:' + window.__dynRuns;".to_vec(),
            "text/javascript",
        ),
        _ => TestResponse::not_found(),
    }
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 100));
    let _ = engine.navigate(server.url("/dyn"), None);
    let dom = engine.dump_dom();
    assert!(dom.contains("id=\"status\">loaded<"), "{dom}");
    assert!(dom.contains("id=\"err\">errored<"), "{dom}");
    assert!(dom.contains("id=\"out\">inline:1<"), "{dom}");
    assert_eq!(server.requests_for("/dyn-a.js").len(), 1);
    assert_eq!(server.requests_for("/missing.js").len(), 1);
}

#[test]
fn js_post_connect_script_src_and_dynamic_stylesheet_load_events() {
    let server = TestServer::start(|request| match request.path() {
        "/dyn2" => TestResponse::html(
            "<!doctype html><title>Dyn2</title><head><link id='sheet' rel='stylesheet'></head>\
<body><p id='status'>idle</p><p id='style-status'>idle</p><p id='out'>none</p><script>\
var s = document.createElement('script');\
s.onload = function() { document.getElementById('status').textContent = 'loaded'; };\
document.head.appendChild(s);\
s.setAttribute('src', '/dyn-b.js');\
var l = document.getElementById('sheet');\
l.onload = function() { document.getElementById('style-status').textContent = 'loaded'; };\
l.setAttribute('href', '/dyn.css');\
l.setAttribute('href', '/dyn.css');\
</script></body>",
        ),
        "/dyn-b.js" => TestResponse::bytes(
            b"document.getElementById('out').textContent = 'dyn-b';".to_vec(),
            "text/javascript",
        ),
        "/dyn.css" => TestResponse::bytes(b"#out { color: rgb(1, 2, 3); }".to_vec(), "text/css"),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 100));
    let _ = engine.navigate(server.url("/dyn2"), None);
    let dom = engine.dump_dom();
    assert!(dom.contains("id=\"status\">loaded<"), "{dom}");
    assert!(dom.contains("id=\"style-status\">loaded<"), "{dom}");
    assert!(dom.contains("id=\"out\">dyn-b<"), "{dom}");
    assert_eq!(server.requests_for("/dyn-b.js").len(), 1);
    assert_eq!(server.requests_for("/dyn.css").len(), 1);
    let out = engine.dom().get_element_by_id("out").unwrap();
    assert_eq!(
        engine.styles().get(out).unwrap().color(),
        Color::rgb(1, 2, 3)
    );
}

#[test]
fn js_noscript_is_hidden_with_scripting_and_shown_without() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><title>NoScript</title>\
<noscript><p id='fallback'>NOJS-FALLBACK</p></noscript>\
<p id='main'>MAIN</p>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut enabled = make_engine(js_config(JsMode::Enabled, 100));
    let _ = enabled.navigate(server.url("/page"), None);
    let text = layout_text(&enabled);
    assert!(text.contains("MAIN"), "{text}");
    assert!(!text.contains("NOJS-FALLBACK"), "{text}");

    let mut disabled = make_engine(js_config(JsMode::Disabled, 100));
    let _ = disabled.navigate(server.url("/page"), None);
    let text = layout_text(&disabled);
    assert!(text.contains("MAIN"), "{text}");
    assert!(text.contains("NOJS-FALLBACK"), "{text}");
}

#[test]
fn js_csp_nonce_hash_all_headers_and_inline_precedence() {
    let server = TestServer::start(|request| match request.path() {
        "/csp" => TestResponse::html(
            "<!doctype html><title>CSP</title><p id='out'>none</p>\
<script nonce='good'>document.getElementById('out').textContent = 'nonce-ran';</script>\
<script nonce='bad'>document.getElementById('out').textContent = 'bad-ran';</script>\
<script>document.getElementById('out').textContent = 'inline-ran';</script>\
<script src='/ok.js' nonce='good'></script>\
<script src='/bad.js'></script>",
        )
        .with_header(
            "Content-Security-Policy",
            "require-trusted-types-for 'script'",
        )
        .with_header(
            "Content-Security-Policy",
            "script-src 'nonce-good' 'unsafe-inline'",
        ),
        "/ok.js" => TestResponse::bytes(
            b"document.getElementById('out').textContent += '|ext-ok';".to_vec(),
            "text/javascript",
        ),
        "/bad.js" => TestResponse::bytes(
            b"document.getElementById('out').textContent += '|ext-bad';".to_vec(),
            "text/javascript",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/csp"), None);
    let dom = engine.dump_dom();
    assert!(dom.contains("id=\"out\">nonce-ran|ext-ok<"), "{dom}");
    assert_eq!(server.requests_for("/ok.js").len(), 1);
    assert_eq!(server.requests_for("/bad.js").len(), 0);
}

#[test]
fn js_user_agent_override_reaches_http_and_navigator() {
    let server = TestServer::start(|request| match request.path() {
        "/ua" => TestResponse::html(
            "<!doctype html><title>init</title><p id='out'>none</p>\
<script>document.title = navigator.userAgent; document.getElementById('out').textContent = navigator.userAgent;</script>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut config = js_config(JsMode::Enabled, 100);
    config.general.user_agent = "BrowserTest/9.9".to_string();
    let mut engine = make_engine(config);
    let _ = engine.navigate(server.url("/ua"), None);
    assert_eq!(engine.title(), "BrowserTest/9.9");
    let requests = server.requests_for("/ua");
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].header("user-agent"), Some("BrowserTest/9.9"));
}

#[test]
fn js_element_from_point_and_document_doctype() {
    let server = TestServer::start(|request| match request.path() {
        "/hit" => TestResponse::html(
            "<!doctype html><title>Hit</title>\
<style>html,body{margin:0}#box{width:200px;height:100px;background:rgb(1,2,3)}</style>\
<div id='box'></div><p id='out'>none</p>\
<script type='module'>\
const hit = document.elementFromPoint(50, 50);\
const hits = document.elementsFromPoint(50, 50).map(e => e.id).filter(Boolean).join(',');\
const dt = document.doctype;\
document.getElementById('out').textContent = (dt && dt.name) + '|' + (hit && hit.id) + '|' + hits + '|' + (document.scrollingElement === document.documentElement);\
</script>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/hit"), None);
    let dom = engine.dump_dom();
    assert!(dom.contains("id=\"out\">html|box|box|true<"), "{dom}");
}

#[test]
fn js_dynamic_image_is_loaded_and_fires_load() {
    let png = std::fs::read(fixture_path("red.png")).unwrap();
    let server = TestServer::start(move |request| match request.path() {
        "/img" => TestResponse::html(
            "<!doctype html><title>Img</title><body><p id='status'>idle</p><script>\
var img = new Image();\
img.src = '/red.png';\
img.width = 5;\
img.onload = function() { document.getElementById('status').textContent = 'loaded:' + img.tagName + ':' + img.width; };\
img.onerror = function() { document.getElementById('status').textContent = 'error'; };\
document.body.appendChild(img);\
</script></body>",
        ),
        "/red.png" => TestResponse::bytes(png.clone(), "image/png"),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 100));
    let _ = engine.navigate(server.url("/img"), None);
    let dom = engine.dump_dom();
    assert!(dom.contains("id=\"status\">loaded:IMG:5<"), "{dom}");
    assert_eq!(server.requests_for("/red.png").len(), 1);
}

#[test]
fn js_detached_image_preloader_loads_and_exposes_state() {
    let png = std::fs::read(fixture_path("red.png")).unwrap();
    let server = TestServer::start(move |request| match request.path() {
        "/preload" => TestResponse::html(
            "<!doctype html><title>Preload</title><body><img id='visible'><p id='status'>idle</p><script>\
var pre = new Image();\
var log = [];\
log.push('init:' + pre.complete + ':' + pre.naturalWidth + ':' + JSON.stringify(pre.currentSrc));\
pre.onload = function() {\
  log.push('load:' + pre.complete + ':' + pre.naturalWidth + 'x' + pre.naturalHeight + ':' + pre.width + ':' + pre.currentSrc);\
  var visible = document.getElementById('visible');\
  visible.src = pre.src;\
  document.getElementById('status').textContent = log.join('|');\
  pre.decode().then(function() { document.getElementById('status').textContent = log.join('|') + '|decode:ok'; }, function() { document.getElementById('status').textContent = log.join('|') + '|decode:err'; });\
};\
pre.src = '/red.png';\
</script></body>",
        ),
        "/red.png" => TestResponse::bytes(png.clone(), "image/png"),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 100));
    let _ = engine.navigate(server.url("/preload"), None);
    let dom = engine.dump_dom();
    assert!(
        dom.contains("id=\"status\">init:true:0:\"\"|load:true:2x2:2:"),
        "{dom}"
    );
    assert!(dom.contains("|decode:ok"), "{dom}");
    assert!(dom.contains("src=\""), "{dom}");
    assert!(!server.requests_for("/red.png").is_empty());
}

#[test]
fn js_pending_dynamic_images_load_after_heap_guard_pauses_js() {
    let png = std::fs::read(fixture_path("red.png")).unwrap();
    let server = TestServer::start(move |request| match request.path() {
        "/heap" => TestResponse::html(
            "<!doctype html><title>Heap</title><style>html,body{margin:0}</style><body>\
             <div id='slot'></div><script>\
             setTimeout(function() {\
               var img = document.createElement('img');\
               img.width = 20;\
               img.height = 20;\
               img.src = '/red.png';\
               document.getElementById('slot').appendChild(img);\
               window.hold = [];\
               for (var i = 0; i < 200; i++) { window.hold.push('x'.repeat(16384)); }\
             }, 10);\
             </script></body>",
        ),
        "/red.png" => TestResponse::bytes(png.clone(), "image/png"),
        _ => TestResponse::not_found(),
    });
    let mut config = js_config(JsMode::Enabled, 1_000);
    config.javascript.max_heap_mb = 4;
    let mut engine = make_engine(config);
    let _ = engine.navigate(server.url("/heap"), None);
    assert!(server.requests_for("/red.png").is_empty());
    let events = engine.tick(now_ms().saturating_add(100));
    assert!(
        engine.dump_dom().contains("<img"),
        "timer must run before the heap guard pauses JS"
    );
    assert!(
        !engine.js_enabled_for_current(),
        "heap allocation must pause JS for the load"
    );
    assert_eq!(
        server.requests_for("/red.png").len(),
        1,
        "queued image must still load after JS pauses"
    );
    let frame = last_frame(&events).expect("tick frame after image load");
    assert_eq!(
        pixel(&frame, 5, 5),
        [255, 0, 0, 255],
        "drained dynamic image must be laid out and painted"
    );
}

#[test]
fn js_intersection_observer_lazy_image_loads_after_scroll_tick() {
    let png = std::fs::read(fixture_path("red.png")).unwrap();
    let server = TestServer::start(move |request| match request.path() {
        "/lazy" => TestResponse::html(
            "<!doctype html><title>Lazy</title><style>html,body{margin:0}#spacer{height:800px}</style>\
             <body><div id='spacer'></div><img id='lazy' width='20' height='20'><script>\
             var img = document.getElementById('lazy');\
             var io = new IntersectionObserver(function(entries) {\
               for (var i = 0; i < entries.length; i++) {\
                 if (entries[i].isIntersecting) { img.src = '/red.png'; io.disconnect(); }\
               }\
             });\
             io.observe(img);\
             </script></body>",
        ),
        "/red.png" => TestResponse::bytes(png.clone(), "image/png"),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/lazy"), None);
    assert!(server.requests_for("/red.png").is_empty());
    let _ = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 900.0,
    });
    let events = engine.tick(now_ms().saturating_add(50));
    assert_eq!(server.requests_for("/red.png").len(), 1);
    let frame = last_frame(&events).expect("tick frame after lazy image load");
    // The scroll clamps so the image's bottom edge sits at the viewport
    // bottom; sample the middle of the painted image.
    let y = engine.scroll().y;
    let img_y = (800.0 - y + 10.0) as u32;
    assert_eq!(
        pixel(&frame, 5, img_y),
        [255, 0, 0, 255],
        "lazy image should paint after scroll tick (scroll y={y})"
    );
}

#[test]
fn js_headless_dump_dom_settles_timers_xhr_and_dynamic_scripts() {
    let server = TestServer::start(|request| match request.path() {
        "/settle" => TestResponse::html(
            "<!doctype html><title>Settle</title><head></head><body><p id='out'>none</p><script>\
setTimeout(function() { document.getElementById('out').textContent += '|timer'; }, 50);\
var x = new XMLHttpRequest();\
x.onload = function() { document.getElementById('out').textContent += '|xhr:' + x.responseText; };\
x.open('GET', '/data', true);\
x.send();\
Promise.resolve().then(function() { document.getElementById('out').setAttribute('data-promise', 'yes'); });\
setTimeout(function() {\
  var s = document.createElement('script');\
  s.src = '/dyn.js';\
  s.onload = function() { document.getElementById('out').textContent += '|dyn'; };\
  document.head.appendChild(s);\
}, 100);\
</script></body>",
        ),
        "/data" => TestResponse::bytes(b"settled".to_vec(), "text/plain"),
        "/dyn.js" => {
            TestResponse::bytes(b"window.__settledDyn = true;".to_vec(), "text/javascript")
        }
        _ => TestResponse::not_found(),
    });
    let opts = HeadlessOptions {
        config: js_config(JsMode::Enabled, 200),
        ..Default::default()
    };
    let dom = dump_dom(server.url("/settle").as_ref(), &opts).unwrap();
    assert!(dom.contains(">none|xhr:settled|timer|dyn<"), "{dom}");
    assert!(dom.contains("data-promise=\"yes\""), "{dom}");
    assert_eq!(server.requests_for("/data").len(), 1);
    assert_eq!(server.requests_for("/dyn.js").len(), 1);
}

#[test]
fn js_viewport_dimensions_drive_inner_size_and_match_media() {
    let html = "<!doctype html><title>VP</title><p id='out'>none</p><script>\
document.getElementById('out').textContent = innerWidth + 'x' + innerHeight + '|' + devicePixelRatio + '|' + matchMedia('(min-width: 700px)').matches + '|' + matchMedia('(orientation: landscape)').matches + '|' + matchMedia('(prefers-color-scheme: dark)').matches + '|' + screen.width;\
</script>";
    let server = serve_page(html.to_string());
    let config = js_config(JsMode::Enabled, 100);
    let net = make_net(&config);
    let cfg = EngineConfig::from_config(config)
        .with_viewport(Size::new(800.0, 600.0))
        .with_prefers_dark(true);
    let mut engine = PageEngine::new(TabId(1), cfg, net, None);
    let _ = engine.navigate(server.url("/js"), None);
    let dom = engine.dump_dom();
    assert!(
        dom.contains("id=\"out\">800x600|1|true|true|true|800<"),
        "{dom}"
    );
}

#[test]
fn js_async_xhr_completes_on_tick() {
    let html = "<!doctype html><title>XHR</title><p id='out'>none</p><script>\
var x = new XMLHttpRequest();\
x.onload = function() { document.getElementById('out').textContent = x.status + ':' + x.responseText; };\
x.open('GET', '/data', true);\
x.send();\
</script>";
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 100));
    let _ = engine.navigate(server.url("/js"), None);
    assert!(layout_text(&engine).contains("none"));
    let now = now_ms().saturating_add(100);
    let events = engine.tick(now);
    assert!(last_frame(&events).is_some(), "events: {events:?}");
    assert!(
        layout_text(&engine).contains("200:hello-fetch"),
        "{}",
        layout_text(&engine)
    );
}

#[test]
fn js_element_geometry_classlist_and_scroll_into_view() {
    let html = r#"<!doctype html><title>Geometry</title><style>
html,body{margin:0}
#wrap{position:relative;margin:10px;padding:5px;border:2px solid black;width:200px;height:100px}
#inner{margin:0 4px;padding:3px;border:1px solid black;width:50px;height:20px}
#tall{height:2000px}
</style>
<div id="wrap"><div id="inner"></div></div>
<div id="tall"></div>
<p id="out">none</p>
<script type="module">
const wrap = document.getElementById('wrap');
const inner = document.getElementById('inner');
const flags = [
  inner.offsetWidth, inner.offsetHeight, wrap.clientWidth, wrap.clientHeight,
  inner.offsetParent === wrap, inner.offsetLeft, inner.offsetTop
];
const el = document.createElement('div');
el.className = 'a b';
el.classList.add('c');
el.classList.remove('a');
const toggle1 = el.classList.toggle('b');
const toggle2 = el.classList.toggle('b');
el.classList.replace('c', 'd');
let badToken = '';
try { el.classList.add('bad token'); } catch (e) { badToken = e.name; }
let badSupport = '';
try { el.classList.supports(''); } catch (e) { badSupport = e.name; }
flags.push(el.className, badToken, badSupport, Array.from(el.classList).join(','),
  el.classList.supports('x'), el.classList.length, toggle1, toggle2);
document.getElementById('out').textContent = flags.join('|');
document.getElementById('tall').scrollIntoView();
</script>"#;
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/js"), None);
    let text = layout_text(&engine);
    assert!(
        text.contains(
            "58|28|210|110|true|11|7|d b|InvalidCharacterError|SyntaxError|d,b|true|2|false|true"
        ),
        "layout: {text}"
    );
    let tall = engine.dom().get_element_by_id("tall").unwrap();
    let tall_rect = engine.layout().node_rect(tall).unwrap();
    assert!(
        (engine.scroll().y - tall_rect.y).abs() < 1.0,
        "scroll {} tall {:?}",
        engine.scroll().y,
        tall_rect
    );
}

#[test]
fn js_history_length_state_location_replace_reload_and_window_open() {
    let server = TestServer::start(|request| {
        match request.path() {
        "/history" => TestResponse::html(
            "<!doctype html><title>History</title><p id='out'>none</p><script>\
history.replaceState({a: 1}, '', '/history?state=1');\
const before = JSON.stringify(history.state) + ':' + history.length;\
history.pushState({a: 2}, '', '/history?state=2');\
const after = JSON.stringify(history.state) + ':' + history.length;\
window.open('/opened', '_blank');\
document.getElementById('out').textContent = before + '|' + after;\
</script>"
            .to_string(),
        ),
        "/replace-start" => TestResponse::html(
            "<!doctype html><title>ReplaceStart</title><script>location.replace('/replace-end');</script>"
                .to_string(),
        ),
        "/replace-end" => TestResponse::html(
            "<!doctype html><title>ReplaceEnd</title><p id='out'>none</p><script>\
document.getElementById('out').textContent = 'len:' + history.length;\
</script>"
            .to_string(),
        ),
        "/reload" => TestResponse::html(
            "<!doctype html><title>Reload</title><p id='out'>none</p><script>\
const n = Number(localStorage.getItem('reload-n') || '0') + 1;\
localStorage.setItem('reload-n', String(n));\
if (n === 1) { location.reload(); }\
document.getElementById('out').textContent = 'runs:' + n + '|len:' + history.length;\
</script>"
            .to_string(),
        ),
        "/go0" => TestResponse::html(
            "<!doctype html><title>Go0</title><p id='out'>none</p><script>\
const n = Number(localStorage.getItem('go0-n') || '0') + 1;\
localStorage.setItem('go0-n', String(n));\
if (n === 1) { history.go(0); }\
document.getElementById('out').textContent = 'runs:' + n + '|len:' + history.length;\
</script>"
            .to_string(),
        ),
        _ => TestResponse::not_found(),
    }
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let events = engine.navigate(server.url("/history"), None);
    assert!(
        layout_text(&engine).contains("{&quot;a&quot;:1}:1|{&quot;a&quot;:2}:2")
            || layout_text(&engine).contains("{\"a\":1}:1|{\"a\":2}:2"),
        "layout: {}",
        layout_text(&engine)
    );
    assert!(
        events.iter().any(|event| matches!(
            event,
            EngineToUi::OpenNewTab { url, background: false } if url.path() == "/opened"
        )),
        "events: {events:?}"
    );
    let mut replace_engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = replace_engine.navigate(server.url("/replace-start"), None);
    assert_eq!(replace_engine.url().path(), "/replace-end");
    assert!(
        layout_text(&replace_engine).contains("len:1"),
        "{}",
        layout_text(&replace_engine)
    );
    let mut reload_engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = reload_engine.navigate(server.url("/reload"), None);
    assert_eq!(reload_engine.url().path(), "/reload");
    assert!(
        layout_text(&reload_engine).contains("runs:2|len:1"),
        "{}",
        layout_text(&reload_engine)
    );
    let mut go0_engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = go0_engine.navigate(server.url("/go0"), None);
    assert_eq!(go0_engine.url().path(), "/go0");
    assert!(
        layout_text(&go0_engine).contains("runs:2|len:1"),
        "{}",
        layout_text(&go0_engine)
    );
}

#[test]
fn js_computed_style_expanded_properties_pseudo_and_box_sizing() {
    let html = r#"<!doctype html><title>Computed</title><style>
html,body{margin:0}
#s{position:relative;top:5px;left:6px;margin:1px 2px 3px 4px;padding:5px 6px;border:2px solid rgb(1, 2, 3);border-radius:8px;background-color:#123456;background-image:none;background-repeat:no-repeat;background-position:10px 20px;background-size:30px 40px;float:left;clear:both;color:rgb(4, 5, 6);font-style:italic;font-weight:700;font-size:16px;line-height:24px;font-family:"DejaVu Sans";text-align:center;white-space:nowrap;letter-spacing:2px;word-spacing:3px;text-indent:4px;vertical-align:top;list-style-type:square;display:flex;flex-direction:column;flex-wrap:wrap;align-items:center;justify-content:space-between;gap:7px 8px;flex-grow:2;flex-shrink:3;flex-basis:20px;order:4;opacity:0.5;z-index:9;overflow:auto;box-sizing:border-box;width:120px;height:60px;transform:translate(10px, 20px) rotate(90deg);transform-origin:0px 0px;box-shadow:1px 2px 3px 4px rgb(7, 8, 9);outline:2px dashed rgb(10, 11, 12);outline-offset:3px;object-fit:cover;text-overflow:ellipsis;container-type:inline-size;container-name:card;aspect-ratio:16 / 9;table-layout:fixed;border-collapse:collapse;border-spacing:2px 3px;}
#s::before{content:"B";color:rgb(20, 30, 40);display:block}
#g{display:grid;grid-template-columns:100px 1fr;grid-template-rows:40px;grid-auto-flow:row dense;grid-area:hero;grid-column-start:1;grid-column-end:3;grid-row-start:2;grid-row-end:4}
#s2{box-sizing:content-box;width:100px;height:50px;padding:10px;border:5px solid black}
#s3{box-sizing:border-box;width:120px;height:60px;padding:10px;border:5px solid black}
</style>
<div id="s"><span>x</span></div><div id="g"></div><div id="s2"></div><div id="s3"></div><p id="out">none</p>
<script type="module">
const s = document.getElementById('s');
const cs = getComputedStyle(s);
const parts = [
  cs.position, cs.top, cs.left, cs.margin, cs.padding, cs.border, cs.borderRadius,
  cs.backgroundColor, cs.backgroundImage, cs.backgroundRepeat, cs.backgroundPosition, cs.backgroundSize,
  cs.float, cs.clear, cs.display, cs.flexDirection, cs.flexWrap, cs.alignItems, cs.justifyContent, cs.gap,
  cs.flexGrow, cs.flexShrink, cs.flexBasis, cs.order, cs.opacity, cs.zIndex, cs.overflow,
  cs.fontStyle, cs.fontWeight, cs.fontSize, cs.lineHeight, cs.fontFamily,
  cs.letterSpacing, cs.wordSpacing, cs.textIndent, cs.whiteSpace, cs.textAlign, cs.verticalAlign,
  cs.listStyleType, cs.transform, cs.transformOrigin, cs.boxShadow, cs.outline, cs.outlineOffset,
  cs.objectFit, cs.textOverflow, cs.containerType, cs.containerName, cs.aspectRatio,
  cs.tableLayout, cs.borderCollapse, cs.borderSpacing, cs.getPropertyValue('margin-top'),
  cs.getPropertyValue('padding-left')
];
const before = getComputedStyle(s, '::before');
parts.push('before:' + before.content + ':' + before.color);
const g = getComputedStyle(document.getElementById('g'));
parts.push('grid:' + [g.gridTemplateColumns, g.gridTemplateRows, g.gridAutoFlow,
  g.gridColumnStart, g.gridColumnEnd, g.gridRowStart, g.gridRowEnd, g.gridArea].join('|'));
const s2 = getComputedStyle(document.getElementById('s2'));
const s3 = getComputedStyle(document.getElementById('s3'));
parts.push('box:' + s2.width + '|' + s2.height + '|' + s3.width + '|' + s3.height);
document.getElementById('out').textContent = parts.join(';');
</script>"#;
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/js"), None);
    let text = layout_text(&engine);
    let expected = [
        "relative;5px;6px;1px 2px 3px 4px;5px 6px;2px solid rgb(1, 2, 3);8px",
        "rgb(18, 52, 86);none;no-repeat;10px 20px;30px 40px",
        "left;both;flex;column;wrap;center;space-between;7px 8px",
        "2;3;20px;4;0.5;9;auto",
        "italic;700;16px;24px;DejaVu Sans",
        "2px;3px;4px;nowrap;center;top",
        "square;translate(10px, 20px) rotate(90deg);0px 0px;1px 2px 3px 4px rgb(7, 8, 9);2px dashed rgb(10, 11, 12);3px",
        "cover;ellipsis;inline-size;card;1.7778",
        "fixed;collapse;2px 3px;1px;6px",
        "before:\"B\":rgb(20, 30, 40)",
        "grid:100px 1fr|40px|row dense|1|3|2|4|hero",
        "box:100px|50px|120px|60px",
    ]
    .join(";");
    assert!(text.contains(&expected), "layout: {text}");
}

#[test]
fn js_geometry_domrect_constructors_and_computed_style() {
    let html = "<!doctype html><title>Geo</title><style>\
html,body{margin:0}\
#box{width:200px;height:50px;margin:10px;background-color:#010203;display:flex;position:relative;z-index:7;opacity:0.5;color:#ff0000}\
</style><div id='box'></div><input id='inp'><iframe id='frame'></iframe><svg id='svg'></svg><span id='sp'></span>\
<p id='out'>none</p><script type='module'>\
const box = document.getElementById('box');\
const r = box.getBoundingClientRect();\
const rects = box.getClientRects();\
const cs = getComputedStyle(box);\
const checks = [\
  box instanceof HTMLDivElement,\
  box instanceof HTMLElement,\
  box instanceof Element,\
  box instanceof Node,\
  document.getElementById('inp') instanceof HTMLInputElement,\
  document.getElementById('frame') instanceof HTMLIFrameElement,\
  document.getElementById('sp') instanceof HTMLSpanElement,\
  document.createElementNS('http://www.w3.org/2000/svg', 'svg') instanceof SVGSVGElement,\
  r instanceof DOMRect,\
  rects.length >= 1 && rects[0] instanceof DOMRect && rects[0].width === r.width,\
  cs.display === 'flex',\
  cs.position === 'relative',\
  cs.zIndex === '7',\
  cs.opacity === '0.5',\
  cs.getPropertyValue('background-color') === 'rgb(1, 2, 3)',\
  cs.color === 'rgb(255, 0, 0)',\
  cs.width === '200px',\
  cs.height === '50px',\
  r.x === 10 && r.y === 10 && r.width === 200 && r.height === 50,\
  r.left === 10 && r.top === 10 && r.right === 210 && r.bottom === 60\
];\
document.getElementById('out').textContent = checks.every(Boolean) ? 'ok' : checks.map(function (v) { return v ? '1' : '0'; }).join('');\
</script>";
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/js"), None);
    let dom = engine.dump_dom();
    assert!(dom.contains("id=\"out\">ok<"), "{dom}");
}

#[test]
fn js_scroll_to_and_scroll_by_update_scroll_and_geometry() {
    let html = "<!doctype html><title>Scroll</title><style>html,body{margin:0}#tall{height:2000px}</style>\
<div id='tall'></div><p id='out'>none</p><script type='module'>\
const before = scrollY;\
scrollTo(0, 200);\
const after = scrollY;\
const r = document.getElementById('tall').getBoundingClientRect();\
document.getElementById('out').textContent = before + '|' + after + '|' + r.y;\
setTimeout(function () {\
  scrollBy(0, 50);\
  document.getElementById('out').textContent += '|' + scrollY;\
}, 10);\
</script>";
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/js"), None);
    assert_eq!(engine.scroll().y, 200.0);
    assert!(
        engine.dump_dom().contains("id=\"out\">0|200|-200<"),
        "{}",
        engine.dump_dom()
    );
    let now = now_ms().saturating_add(100);
    let events = engine.tick(now);
    assert!(last_frame(&events).is_some(), "events: {events:?}");
    assert_eq!(engine.scroll().y, 250.0);
    assert!(
        engine.dump_dom().contains("id=\"out\">0|200|-200|250<"),
        "{}",
        engine.dump_dom()
    );
}

#[test]
fn js_element_scroll_top_left_and_scroll_methods_clamp() {
    let html = r#"<!doctype html><title>ElementScroll</title><style>
html,body{margin:0;padding:0}
#scroller{width:200px;height:100px;overflow:auto}
#content{width:400px;height:500px}
</style><div id="scroller"><div id="content"></div></div><p id="out">none</p>
<script type="module">
const s = document.getElementById('scroller');
const out = [];
let scrollEvents = 0;
s.addEventListener('scroll', function () {
  scrollEvents++;
  document.getElementById('out').textContent = out.join(',') + '|evt' + scrollEvents + ':' + s.scrollTop + ',' + s.scrollLeft;
});
out.push(s.scrollTop, s.scrollLeft);
s.scrollTop = 120;
out.push(s.scrollTop);
s.scrollLeft = 40;
out.push(s.scrollLeft);
s.scrollTop = 9999;
out.push(s.scrollTop);
s.scrollLeft = 9999;
out.push(s.scrollLeft);
s.scrollTo(20, 60);
out.push(s.scrollTop, s.scrollLeft);
s.scrollBy(10, -15);
out.push(s.scrollTop, s.scrollLeft);
s.scroll({left: 5, top: 30});
out.push(s.scrollTop, s.scrollLeft);
s.scrollTop = -50;
s.scrollLeft = -50;
out.push(s.scrollTop, s.scrollLeft);
s.scrollTo({left: 15, top: 75});
out.push(s.scrollTop, s.scrollLeft);
out.push(Math.round(document.getElementById('content').getBoundingClientRect().y));
document.getElementById('out').textContent = out.join(',');
</script>"#;
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/js"), None);
    let scroller = engine.dom().get_element_by_id("scroller").unwrap();
    let max = engine
        .layout()
        .max_inner_scroll(scroller)
        .expect("scroll container");
    assert_eq!(max, browser_common::Point::new(200.0, 400.0));
    assert_eq!(
        engine
            .dom()
            .text_content(engine.dom().get_element_by_id("out").unwrap()),
        "0,0,120,40,400,200,60,20,45,30,30,5,0,0,75,15,-75|evt1:75,15"
    );
    assert_eq!(
        engine.inner_scroll(scroller),
        browser_common::Point::new(15.0, 75.0)
    );
}

#[test]
fn js_element_scroll_inside_child_frame_updates_child_layout() {
    let server = TestServer::start(|request| match request.path() {
        "/" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0}iframe{display:block;width:200px;height:150px;border:0}</style>\
             <iframe name=\"child\" src=\"/child\"></iframe>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0}#scroller{width:150px;height:80px;overflow:auto}#content{height:300px}</style>\
             <div id=\"scroller\"><div id=\"content\"></div></div><p id=\"out\">none</p>\
             <script type=\"module\">\
             const s = document.getElementById('scroller');\
             s.scrollTop = 120;\
             const a = s.scrollTop;\
             s.scrollTo({top: 9999});\
             const b = s.scrollTop;\
             s.scrollBy(0, -20);\
             const c = s.scrollTop;\
             document.getElementById('out').textContent = a + '|' + b + '|' + c;\
             </script>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/"), None);
    let child_id = engine
        .frames()
        .document_order()
        .into_iter()
        .find(|id| engine.frame_document(*id).unwrap().name == "child")
        .unwrap();
    let doc = engine.frame_document(child_id).unwrap();
    assert!(doc.js_enabled && doc.js.is_some());
    let scroller = doc.dom.get_element_by_id("scroller").unwrap();
    let out = doc.dom.get_element_by_id("out").unwrap();
    assert_eq!(doc.dom.text_content(out), "120|220|200");
    assert_eq!(
        doc.inner_scroll
            .get(&scroller)
            .copied()
            .unwrap_or(browser_common::Point::ZERO),
        browser_common::Point::new(0.0, 200.0)
    );
    assert_eq!(doc.layout.inner_scroll(scroller).y, 200.0);
}

#[test]
fn js_inner_scroll_event_fires_for_wheel_scroll() {
    let html = r#"<!doctype html><title>WheelScrollEvent</title><style>
html,body{margin:0}
#scroller{width:200px;height:100px;overflow:auto}
#content{height:400px}
</style><div id="scroller"><div id="content"></div></div><p id="out">none</p>
<script type="module">
const s = document.getElementById('scroller');
s.addEventListener('scroll', function () {
  document.getElementById('out').textContent = String(s.scrollTop);
});
</script>"#;
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/js"), None);
    let scroller = engine.dom().get_element_by_id("scroller").unwrap();
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 20.0,
        y: 20.0,
    });
    let events = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 100.0,
    });
    assert!(last_frame(&events).is_some());
    assert_eq!(engine.inner_scroll(scroller).y, 100.0);
    assert_eq!(
        engine
            .dom()
            .text_content(engine.dom().get_element_by_id("out").unwrap()),
        "100"
    );
}

#[test]
fn js_cross_frame_element_scroll_proxy_updates_child_layout() {
    let server = TestServer::start(|request| match request.path() {
        "/" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0}iframe{display:block;width:200px;height:150px;border:0}</style>\
             <iframe id=\"f\" name=\"child\" src=\"/child\"></iframe><p id=\"out\">none</p>\
             <script type=\"module\">\
             const s = document.getElementById('f').contentDocument.getElementById('scroller');\
             s.scrollTop = 90;\
             s.scrollBy(0, 20);\
             document.getElementById('out').textContent = s.scrollTop + '|' + s.scrollLeft;\
             </script>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0}#scroller{width:150px;height:80px;overflow:auto}#content{height:300px}</style>\
             <div id=\"scroller\"><div id=\"content\"></div></div>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/"), None);
    let child_id = engine
        .frames()
        .document_order()
        .into_iter()
        .find(|id| engine.frame_document(*id).unwrap().name == "child")
        .unwrap();
    let doc = engine.frame_document(child_id).unwrap();
    let scroller = doc.dom.get_element_by_id("scroller").unwrap();
    assert_eq!(
        doc.inner_scroll
            .get(&scroller)
            .copied()
            .unwrap_or(browser_common::Point::ZERO)
            .y,
        110.0
    );
    assert_eq!(doc.layout.inner_scroll(scroller).y, 110.0);
    assert_eq!(
        engine
            .dom()
            .text_content(engine.dom().get_element_by_id("out").unwrap()),
        "110|0"
    );
}

#[test]
fn js_window_and_document_scroll_events_fire_for_page_scrolls() {
    let html = r#"<!doctype html><title>PageScrollEvents</title><style>
html,body{margin:0}
#tall{height:2000px}
</style><div id="tall"></div><p id="out">none</p>
<script type="module">
const out = [];
function record(kind) {
  out.push(kind + ':' + Math.round(scrollY));
  document.getElementById('out').textContent = out.join('|');
}
window.addEventListener('scroll', function (e) {
  if (e.target !== document) { out.push('bad-window-target'); return; }
  record('w');
});
document.addEventListener('scroll', function (e) {
  if (e.target !== document) { out.push('bad-document-target'); return; }
  record('d');
});
setTimeout(function () { scrollTo(0, 300); }, 10);
setTimeout(function () { document.documentElement.scrollTop = 450; }, 20);
</script>"#;
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/js"), None);
    let out = engine.dom().get_element_by_id("out").unwrap();
    assert_eq!(engine.dom().text_content(out), "none");
    assert_eq!(engine.scroll().y, 0.0);

    let events = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 120.0,
    });
    assert!(last_frame(&events).is_some());
    assert_eq!(engine.scroll().y, 120.0);
    assert_eq!(engine.dom().text_content(out), "d:120|w:120");

    let now = now_ms().saturating_add(100);
    let events = engine.tick(now);
    assert!(last_frame(&events).is_some(), "events: {events:?}");
    assert_eq!(engine.scroll().y, 450.0);
    assert_eq!(engine.dom().text_content(out), "d:120|w:120|d:450|w:450");
}

#[test]
fn js_subpixel_scroll_dispatches_scroll_event_without_frame() {
    let html = r#"<!doctype html><title>SubpixelScrollEvents</title><style>
html,body{margin:0}
#tall{height:2000px}
</style><div id="tall"></div><p id="out">none</p>
<script>
const out = [];
window.addEventListener('scroll', function () {
  out.push(Math.round(scrollY));
  document.getElementById('out').textContent = out.join(',');
});
</script>"#;
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 100));
    let _ = engine.navigate(server.url("/js"), None);
    let out = engine.dom().get_element_by_id("out").unwrap();
    let events = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 120.0,
    });
    assert!(last_frame(&events).is_some());
    assert_eq!(engine.scroll().y, 120.0);
    assert_eq!(engine.dom().text_content(out), "120");

    // Flush the DOM mutation made by the scroll handler (no timers on this
    // page, so the tick cannot move the scroll offset).
    let events = engine.tick(now_ms());
    assert!(last_frame(&events).is_some());
    assert_eq!(engine.scroll().y, 120.0);

    // +0.25 CSS px at scale 1 / zoom 1 keeps the snapped physical offset:
    // no FrameReady, but the offset and scroll event still update.
    let events = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 0.25,
    });
    assert!(
        last_frame(&events).is_none(),
        "subpixel scroll no-op must not emit a frame"
    );
    assert_eq!(engine.scroll().y, 120.25);
    assert_eq!(engine.dom().text_content(out), "120,120");
}

#[test]
fn js_fragment_and_history_restore_dispatch_page_scroll_events() {
    let html = r##"<!doctype html><title>FragmentScrollEvents</title><style>
html,body{margin:0}
#link{display:block;height:30px}
#bottom{height:40px;margin-top:1700px}
</style><a id="link" href="#bottom">go</a><div id="bottom"></div>
<p id="out">none</p>
<script type="module">
const out = document.getElementById('out');
window.addEventListener('scroll', function () {
  out.textContent = String(Math.round(scrollY));
});
</script>"##;
    let server = TestServer::start(move |request| match request.path() {
        "/page" => TestResponse::html(html),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/page"), None);
    let out = engine.dom().get_element_by_id("out").unwrap();
    assert_eq!(engine.dom().text_content(out), "none");
    let link = engine.dom().get_element_by_id("link").unwrap();
    let events = click_node(&mut engine, link);
    assert!(last_frame(&events).is_some());
    let anchor_scroll = engine.scroll().y;
    assert!(anchor_scroll > 0.0);
    assert_eq!(
        engine.dom().text_content(out),
        format!("{}", anchor_scroll.round() as i64)
    );
    let events = engine.handle_command(UiToEngine::GoBack { tab_id: tab() });
    assert!(last_frame(&events).is_some());
    assert_eq!(engine.scroll().y, 0.0);
    assert_eq!(engine.dom().text_content(out), "0");
}

#[test]
fn js_scroll_into_view_scrolls_inner_containers_and_page() {
    let html = r#"<!doctype html><title>ScrollIntoViewInner</title><style>
html,body{margin:0;padding:0}
#page-top{height:400px}
#outer{width:300px;height:200px;overflow:auto;background:#eeeeee}
#outer-content{height:700px}
#outer-spacer{height:320px}
#inner{width:220px;height:120px;overflow:auto;background:#dddddd}
#inner-content{height:500px}
#inner-spacer{height:260px}
#target{height:40px;background:#ffff00}
#page-spacer{height:1200px}
</style><div id="page-top"></div>
<div id="outer"><div id="outer-content"><div id="outer-spacer"></div>
<div id="inner"><div id="inner-content"><div id="inner-spacer"></div>
<div id="target"></div><div style="height:200px"></div></div></div>
<div style="height:200px"></div></div></div>
<div id="page-spacer"></div>
<p id="out">none</p>
<script type="module">
const t = document.getElementById('target');
t.scrollIntoView();
const r = t.getBoundingClientRect();
document.getElementById('out').textContent = Math.round(r.top) + '|' + Math.round(r.left);
</script>"#;
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/js"), None);
    let outer = engine.dom().get_element_by_id("outer").unwrap();
    let inner = engine.dom().get_element_by_id("inner").unwrap();
    let target = engine.dom().get_element_by_id("target").unwrap();
    let inner_offset = engine.inner_scroll(inner).y;
    let outer_offset = engine.inner_scroll(outer).y;
    assert!(inner_offset > 0.0, "inner offset {inner_offset}");
    assert!(outer_offset > 0.0, "outer offset {outer_offset}");
    assert!(engine.scroll().y > 0.0, "page scroll {}", engine.scroll().y);

    let target_rect = engine.layout().node_rect(target).unwrap();
    let inner_rect = engine.layout().node_rect(inner).unwrap();
    let outer_rect = engine.layout().node_rect(outer).unwrap();
    let inner_top = target_rect.y - inner_offset;
    assert!(inner_top >= inner_rect.y - 0.5);
    assert!(target_rect.bottom() - inner_offset <= inner_rect.bottom() + 0.5);
    let outer_top = target_rect.y - inner_offset - outer_offset;
    assert!(outer_top >= outer_rect.y - 0.5);
    assert!(target_rect.bottom() - inner_offset - outer_offset <= outer_rect.bottom() + 0.5);
    let viewport = engine.layout().viewport();
    let view_top = outer_top - engine.scroll().y;
    assert!(view_top >= -0.5);
    assert!(
        target_rect.bottom() - inner_offset - outer_offset - engine.scroll().y
            <= viewport.height + 0.5
    );
}

#[test]
fn js_scroll_into_view_respects_block_and_inline_options() {
    let html = r#"<!doctype html><title>ScrollIntoViewOptions</title><style>
html,body{margin:0;padding:0}
#wide{width:1400px;height:20px}
#target{width:100px;height:40px;margin-left:900px}
#tail{height:1800px}
</style><div id="wide"></div><div id="target"></div><div id="tail"></div>
<p id="out">none</p>
<script type="module">
const t = document.getElementById('target');
t.scrollIntoView({ block: 'center', inline: 'center' });
const r = t.getBoundingClientRect();
document.getElementById('out').textContent = Math.round(r.top) + '|' + Math.round(r.left);
</script>"#;
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/js"), None);
    let target = engine.dom().get_element_by_id("target").unwrap();
    let rect = engine.layout().node_rect(target).unwrap();
    let vp = engine.layout().viewport();
    let content = engine.layout().content_size();
    let max_x = (content.width - vp.width).max(0.0);
    let max_y = (content.height - vp.height).max(0.0);
    let expected_y = (rect.y + rect.height / 2.0 - vp.height / 2.0).clamp(0.0, max_y);
    let expected_x = (rect.x + rect.width / 2.0 - vp.width / 2.0).clamp(0.0, max_x);
    assert!((engine.scroll().y - expected_y).abs() < 0.5);
    assert!((engine.scroll().x - expected_x).abs() < 0.5);
}

#[test]
fn js_child_frame_scroll_into_view_scrolls_child_and_parents() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0}#page-top{height:700px}#parent{width:300px;height:200px;overflow:auto;background:#eeeeee}#parent-content{height:700px}#parent-spacer{height:320px}iframe{display:block;width:260px;height:150px;border:0}</style>\
<div id=\"page-top\"></div><div id=\"parent\"><div id=\"parent-content\"><div id=\"parent-spacer\"></div><iframe name=\"child\" src=\"/child\"></iframe><div style=\"height:200px\"></div></div></div>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0}#child-top{height:200px}#child-scroll{width:200px;height:80px;overflow:auto;background:#dddddd}#child-content{height:500px}#child-spacer{height:240px}#marker{height:30px;background:#ffff00}#child-tail{height:400px}</style>\
<div id=\"child-top\"></div><div id=\"child-scroll\"><div id=\"child-content\"><div id=\"child-spacer\"></div><div id=\"marker\">x</div><div style=\"height:230px\"></div></div></div><div id=\"child-tail\"></div><p id=\"child-out\">none</p>\
<script type=\"module\">const out = document.getElementById('child-out'); out.textContent = ''; window.addEventListener('scroll', function (e) { if (e.target === document) out.textContent += 'w:' + Math.round(scrollY) + '|'; }); document.addEventListener('scroll', function (e) { if (e.target === document) out.textContent += 'd:' + Math.round(scrollY) + '|'; }); document.getElementById('marker').scrollIntoView();</script>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/page"), None);
    let parent = engine.dom().get_element_by_id("parent").unwrap();
    let child_id = engine
        .frames()
        .document_order()
        .into_iter()
        .find(|id| engine.frame_document(*id).unwrap().name == "child")
        .unwrap();
    assert!(engine.inner_scroll(parent).y > 0.0);
    assert!(engine.scroll().y > 0.0);
    let doc = engine.frame_document(child_id).unwrap();
    let child_scroll = doc.dom.get_element_by_id("child-scroll").unwrap();
    let marker = doc.dom.get_element_by_id("marker").unwrap();
    let child_inner = doc
        .inner_scroll
        .get(&child_scroll)
        .copied()
        .unwrap_or(browser_common::Point::ZERO)
        .y;
    assert!(child_inner > 0.0, "child inner {child_inner}");
    assert!(doc.scroll.y > 0.0, "child page {}", doc.scroll.y);
    let scroller_rect = doc.layout.node_rect(child_scroll).unwrap();
    let marker_rect = doc.layout.node_rect(marker).unwrap();
    assert!(marker_rect.y - child_inner >= scroller_rect.y - 0.5);
    assert!(marker_rect.bottom() - child_inner <= scroller_rect.bottom() + 0.5);
    let child_out = doc.dom.get_element_by_id("child-out").unwrap();
    let out_text = doc.dom.text_content(child_out);
    let rounded = doc.scroll.y.round() as i64;
    assert_eq!(out_text, format!("d:{rounded}|w:{rounded}|"));
}

#[test]
fn js_remote_proxy_scroll_into_view_scrolls_child_and_parents() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0}#page-top{height:700px}#parent{width:300px;height:200px;overflow:auto;background:#eeeeee}#parent-content{height:700px}#parent-spacer{height:320px}iframe{display:block;width:260px;height:150px;border:0}</style>\
<div id=\"page-top\"></div><div id=\"parent\"><div id=\"parent-content\"><div id=\"parent-spacer\"></div><iframe id=\"f\" name=\"child\" src=\"/child\"></iframe><div style=\"height:200px\"></div></div></div>\
<script type=\"module\">const el = document.getElementById('f').contentDocument.getElementById('marker'); el.scrollIntoView();</script>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0}#child-top{height:200px}#child-scroll{width:200px;height:80px;overflow:auto;background:#dddddd}#child-content{height:500px}#child-spacer{height:240px}#marker{height:30px;background:#ffff00}#child-tail{height:400px}</style>\
<div id=\"child-top\"></div><div id=\"child-scroll\"><div id=\"child-content\"><div id=\"child-spacer\"></div><div id=\"marker\">x</div><div style=\"height:230px\"></div></div></div><div id=\"child-tail\"></div>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/page"), None);
    let parent = engine.dom().get_element_by_id("parent").unwrap();
    let child_id = engine
        .frames()
        .document_order()
        .into_iter()
        .find(|id| engine.frame_document(*id).unwrap().name == "child")
        .unwrap();
    assert!(engine.inner_scroll(parent).y > 0.0);
    assert!(engine.scroll().y > 0.0);
    let doc = engine.frame_document(child_id).unwrap();
    let child_scroll = doc.dom.get_element_by_id("child-scroll").unwrap();
    let marker = doc.dom.get_element_by_id("marker").unwrap();
    let child_inner = doc
        .inner_scroll
        .get(&child_scroll)
        .copied()
        .unwrap_or(browser_common::Point::ZERO)
        .y;
    assert!(child_inner > 0.0, "child inner {child_inner}");
    assert!(doc.scroll.y > 0.0, "child page {}", doc.scroll.y);
    let scroller_rect = doc.layout.node_rect(child_scroll).unwrap();
    let marker_rect = doc.layout.node_rect(marker).unwrap();
    assert!(marker_rect.y - child_inner >= scroller_rect.y - 0.5);
    assert!(marker_rect.bottom() - child_inner <= scroller_rect.bottom() + 0.5);
}

#[test]
fn js_find_in_page_auto_scroll_dispatches_inner_scroll_events() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0}#scroller{width:200px;height:100px;overflow:auto;background:#eeeeee}#content{height:500px}#spacer{height:250px}#marker{height:30px;background:#ffff00}iframe{display:block;width:260px;height:150px;border:0}</style>\
<div id=\"scroller\"><div id=\"content\"><div id=\"spacer\"></div><div id=\"marker\">rootneedle</div><div style=\"height:220px\"></div></div></div>\
<iframe name=\"child\" src=\"/child\"></iframe><p id=\"root-out\">none</p>\
<script type=\"module\">const s = document.getElementById('scroller'); s.addEventListener('scroll', function () { document.getElementById('root-out').textContent = String(s.scrollTop); });</script>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0}#child-scroller{width:200px;height:80px;overflow:auto;background:#dddddd}#child-content{height:500px}#child-spacer{height:240px}#child-marker{height:30px;background:#ffff00}</style>\
<div id=\"child-scroller\"><div id=\"child-content\"><div id=\"child-spacer\"></div><div id=\"child-marker\">childneedle</div><div style=\"height:230px\"></div></div></div>\
<p id=\"child-out\">none</p>\
<script type=\"module\">const s = document.getElementById('child-scroller'); s.addEventListener('scroll', function () { document.getElementById('child-out').textContent = String(s.scrollTop); });</script>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/page"), None);
    let root_scroller = engine.dom().get_element_by_id("scroller").unwrap();
    let events = engine.handle_command(UiToEngine::FindInPage {
        tab_id: tab(),
        query: "rootneedle".to_string(),
        case_sensitive: false,
    });
    assert!(last_frame(&events).is_some());
    let root_offset = engine.inner_scroll(root_scroller).y;
    assert!(root_offset > 0.0, "root offset {root_offset}");
    let root_text = engine
        .dom()
        .text_content(engine.dom().get_element_by_id("root-out").unwrap());
    let root_reported = root_text.parse::<f32>().unwrap();
    assert!((root_reported - root_offset).abs() < 0.01, "{root_text}");

    let child_id = engine
        .frames()
        .document_order()
        .into_iter()
        .find(|id| engine.frame_document(*id).unwrap().name == "child")
        .unwrap();
    let events = engine.handle_command(UiToEngine::FindInPage {
        tab_id: tab(),
        query: "childneedle".to_string(),
        case_sensitive: false,
    });
    assert!(last_frame(&events).is_some());
    let doc = engine.frame_document(child_id).unwrap();
    let child_scroller = doc.dom.get_element_by_id("child-scroller").unwrap();
    let child_out = doc.dom.get_element_by_id("child-out").unwrap();
    let child_offset = doc
        .inner_scroll
        .get(&child_scroller)
        .copied()
        .unwrap_or(browser_common::Point::ZERO)
        .y;
    assert!(child_offset > 0.0, "child offset {child_offset}");
    let child_text = doc.dom.text_content(child_out);
    let child_reported = child_text.parse::<f32>().unwrap();
    assert!((child_reported - child_offset).abs() < 0.01, "{child_text}");
}

#[test]
fn js_scroll_width_height_reflect_scrollable_content() {
    let server = TestServer::start(|request| match request.path() {
        "/long" => TestResponse::html(
            "<!doctype html><title>ScrollSize</title><style>html,body{margin:0;padding:0}#scroll{width:200px;height:100px;overflow:auto}#wide{width:400px;height:500px}#fit{width:200px;height:100px;overflow:auto}#small{width:50px;height:50px}#tall{height:2000px}</style>\
<div id=\"scroll\"><div id=\"wide\"></div></div><div id=\"fit\"><div id=\"small\"></div></div><div id=\"tall\"></div>\
<p id=\"out\">none</p>\
<script type=\"module\">const s=document.getElementById('scroll');const f=document.getElementById('fit');const de=document.documentElement;const b=document.body;document.getElementById('out').textContent=[s.clientWidth,s.clientHeight,s.scrollWidth,s.scrollHeight,f.clientWidth,f.clientHeight,f.scrollWidth,f.scrollHeight,de.clientWidth,de.clientHeight,de.scrollWidth,de.scrollHeight,b.clientWidth,b.clientHeight,b.scrollWidth,b.scrollHeight].join(',');</script>",
        ),
        "/short" => TestResponse::html(
            "<!doctype html><title>Short</title><style>html,body{margin:0;padding:0}#small{width:50px;height:50px}</style>\
<div id=\"small\"></div><p id=\"out\">none</p>\
<script type=\"module\">const de=document.documentElement;const b=document.body;document.getElementById('out').textContent=[de.clientHeight,de.scrollHeight,b.clientHeight,b.scrollHeight].join(',');</script>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/long"), None);
    let out = engine.dom().get_element_by_id("out").unwrap();
    let text = engine.dom().text_content(out);
    let values: Vec<f32> = text
        .split(',')
        .map(|part| part.parse::<f32>().unwrap())
        .collect();
    assert_eq!(values.len(), 16, "{text}");
    let (s_cw, s_ch, s_sw, s_sh) = (values[0], values[1], values[2], values[3]);
    assert_eq!((s_cw, s_ch), (200.0, 100.0), "{text}");
    assert!(s_sw > s_cw, "{text}");
    assert!(s_sh > s_ch, "{text}");
    assert_eq!(s_sw, 400.0, "{text}");
    assert_eq!(s_sh, 500.0, "{text}");
    let (f_cw, f_ch, f_sw, f_sh) = (values[4], values[5], values[6], values[7]);
    assert_eq!((f_sw, f_sh), (f_cw, f_ch), "{text}");
    let (de_cw, de_ch, de_sw, de_sh) = (values[8], values[9], values[10], values[11]);
    assert!(de_sw >= de_cw, "{text}");
    assert!(de_sh > de_ch, "{text}");
    assert!(de_sh >= 2000.0, "{text}");
    let (b_cw, b_ch, b_sw, b_sh) = (values[12], values[13], values[14], values[15]);
    assert_eq!(b_cw, de_cw, "{text}");
    assert_eq!(b_ch, de_ch, "{text}");
    assert_eq!(b_sw, de_sw, "{text}");
    assert_eq!(b_sh, de_sh, "{text}");

    let _ = engine.navigate(server.url("/short"), None);
    let out = engine.dom().get_element_by_id("out").unwrap();
    let text = engine.dom().text_content(out);
    let values: Vec<f32> = text
        .split(',')
        .map(|part| part.parse::<f32>().unwrap())
        .collect();
    assert_eq!(values.len(), 4, "{text}");
    assert_eq!(values[0], values[1], "{text}");
    assert_eq!(values[2], values[3], "{text}");
    assert_eq!(values[0], values[2], "{text}");
}

#[test]
fn js_defer_and_module_scripts_see_layout_and_spec_lifecycle() {
    let server = TestServer::start(|request| {
        match request.path() {
        "/order" => TestResponse::html(
            "<!doctype html><title>Order</title><style>html,body{margin:0}#box{width:100px;height:40px}</style>\
<div id='box'></div><p id='classic'>none</p><p id='defer'>none</p><p id='mod'>none</p><p id='dcl'>none</p>\
<script>\
document.getElementById('classic').textContent = document.readyState;\
document.addEventListener('DOMContentLoaded', function () { document.getElementById('dcl').textContent = document.readyState; });\
window.addEventListener('load', function () { document.body.setAttribute('data-load', document.readyState); });\
</script>\
<script defer src='/defer.js'></script>\
<script type='module' src='/module.js'></script>",
        ),
        "/defer.js" => TestResponse::bytes(
            b"document.getElementById('defer').textContent = document.readyState + ':' + document.getElementById('box').getBoundingClientRect().width;".to_vec(),
            "text/javascript",
        ),
        "/module.js" => TestResponse::bytes(
            b"document.getElementById('mod').textContent = document.readyState + ':' + document.getElementById('box').getBoundingClientRect().width + '|' + import.meta.url;".to_vec(),
            "text/javascript",
        ),
        _ => TestResponse::not_found(),
    }
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/order"), None);
    let dom = engine.dump_dom();
    assert!(dom.contains("id=\"classic\">loading<"), "{dom}");
    assert!(dom.contains("id=\"defer\">interactive:100<"), "{dom}");
    assert!(
        dom.contains(&format!(
            "id=\"mod\">interactive:100|{}",
            server.url("/module.js")
        )),
        "{dom}"
    );
    assert!(dom.contains("id=\"dcl\">interactive<"), "{dom}");
    assert!(dom.contains("data-load=\"complete\""), "{dom}");
    assert_eq!(server.requests_for("/defer.js").len(), 1);
    assert_eq!(server.requests_for("/module.js").len(), 1);
}

#[test]
fn js_importmap_resolves_bare_specifiers_and_import_meta_resolve() {
    let server = TestServer::start(|request| match request.path() {
        "/map" => TestResponse::html(
            r#"<!doctype html><title>Map</title><p id="out">none</p>
<script type="importmap">{"imports":{"react":"/vendor/react.js","pkg/":"/vendor/pkg/"}}</script>
<script type="module">
import { value } from 'react';
import { helper } from 'pkg/helper.js';
document.getElementById('out').textContent = value + '|' + helper + '|' + import.meta.resolve('react') + '|' + import.meta.resolve('pkg/helper.js');
</script>"#,
        ),
        "/vendor/react.js" => TestResponse::bytes(
            b"export const value = 'react-ok';".to_vec(),
            "text/javascript",
        ),
        "/vendor/pkg/helper.js" => TestResponse::bytes(
            b"export const helper = 'helper-ok';".to_vec(),
            "text/javascript",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/map"), None);
    let dom = engine.dump_dom();
    let expected = format!(
        "id=\"out\">react-ok|helper-ok|{}|{}<",
        server.url("/vendor/react.js"),
        server.url("/vendor/pkg/helper.js")
    );
    assert!(dom.contains(&expected), "{dom}");
    assert_eq!(server.requests_for("/vendor/react.js").len(), 1);
    assert_eq!(server.requests_for("/vendor/pkg/helper.js").len(), 1);
}

#[test]
fn js_importmap_resolves_relative_url_specifiers_against_referrer() {
    let server = TestServer::start(|request| {
        match request.path() {
        "/app/page" => TestResponse::html(
            r#"<!doctype html><title>UrlMap</title><p id="out">none</p>
<script type="importmap">{"imports":{"./assets/chunk-a.js":"./assets/chunk-b.js"}}</script>
<script type="module" src="/app/entry.js"></script>"#,
        ),
        "/app/entry.js" => TestResponse::bytes(
            b"import { value } from './assets/chunk-a.js'; document.getElementById('out').textContent = value;".to_vec(),
            "text/javascript",
        ),
        "/app/assets/chunk-b.js" => TestResponse::bytes(
            b"export const value = 'relative-mapped';".to_vec(),
            "text/javascript",
        ),
        _ => TestResponse::not_found(),
    }
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/app/page"), None);
    let dom = engine.dump_dom();
    assert!(dom.contains("id=\"out\">relative-mapped<"), "{dom}");
    assert_eq!(server.requests_for("/app/assets/chunk-b.js").len(), 1);
    assert_eq!(server.requests_for("/app/assets/chunk-a.js").len(), 0);
}

#[test]
fn js_importmap_scopes_specificity_relative_keys_and_dynamic_import() {
    let server = TestServer::start(|request| {
        match request.path() {
        "/app/page" => TestResponse::html(
            r#"<!doctype html><title>Scopes</title><p id="out">none</p>
<script type="importmap">{
  "imports": {"pkg": "/top.js", "fallback": "/fallback.js", "onlytop": "/onlytop.js"},
  "scopes": {
    "/app/": {"pkg": "/app-pkg.js", "fallback": "/app-fallback.js", "sub/": "/app-sub/"},
    "/app/deep/": {"pkg": "/deep-pkg.js"},
    "./rel/": {"pkg": "/rel-pkg.js"}
  }
}</script>
<script type="module">
import { pkg as pagePkg } from 'pkg';
const resolvedPkg = import.meta.resolve('pkg');
Promise.all([
  import('/app/entry.js'),
  import('/app/deep/entry.js'),
  import('/app/rel/entry.js'),
  import('/other/entry.js')
]).then(function (values) {
  const flat = values.map(function (m) { return m.summary; }).join('|');
  document.getElementById('out').textContent = pagePkg + '|' + resolvedPkg + '|' + flat;
});
</script>"#,
        ),
        "/top.js" => TestResponse::bytes(b"export const pkg = 'top';".to_vec(), "text/javascript"),
        "/fallback.js" => {
            TestResponse::bytes(b"export const fallback = 'top-fallback';".to_vec(), "text/javascript")
        }
        "/onlytop.js" => {
            TestResponse::bytes(b"export const onlytop = 'only-top';".to_vec(), "text/javascript")
        }
        "/app-pkg.js" => {
            TestResponse::bytes(b"export const pkg = 'app-pkg';".to_vec(), "text/javascript")
        }
        "/app-fallback.js" => TestResponse::bytes(
            b"export const fallback = 'app-fallback';".to_vec(),
            "text/javascript",
        ),
        "/deep-pkg.js" => {
            TestResponse::bytes(b"export const pkg = 'deep-pkg';".to_vec(), "text/javascript")
        }
        "/rel-pkg.js" => {
            TestResponse::bytes(b"export const pkg = 'rel-pkg';".to_vec(), "text/javascript")
        }
        "/app-sub/helper.js" => {
            TestResponse::bytes(b"export const sub = 'sub-helper';".to_vec(), "text/javascript")
        }
        "/app/entry.js" => TestResponse::bytes(
            b"import { pkg } from 'pkg'; import { fallback } from 'fallback'; import { sub } from 'sub/helper.js'; export const summary = [pkg, fallback, sub].join(',');".to_vec(),
            "text/javascript",
        ),
        "/app/deep/entry.js" => TestResponse::bytes(
            b"import { pkg } from 'pkg'; import { fallback } from 'fallback'; import { onlytop } from 'onlytop'; export const summary = [pkg, fallback, onlytop].join(',');".to_vec(),
            "text/javascript",
        ),
        "/app/rel/entry.js" => TestResponse::bytes(
            b"import { pkg } from 'pkg'; export const summary = 'rel:' + pkg;".to_vec(),
            "text/javascript",
        ),
        "/other/entry.js" => TestResponse::bytes(
            b"import { pkg } from 'pkg'; import { fallback } from 'fallback'; export const summary = [pkg, fallback].join(',');".to_vec(),
            "text/javascript",
        ),
        _ => TestResponse::not_found(),
    }
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 300));
    let _ = engine.navigate(server.url("/app/page"), None);
    let dom = engine.dump_dom();
    let expected = format!(
        "app-pkg|{}|app-pkg,app-fallback,sub-helper|deep-pkg,app-fallback,only-top|rel:rel-pkg|top,top-fallback",
        server.url("/app-pkg.js")
    );
    assert!(dom.contains(&format!("id=\"out\">{expected}<")), "{dom}");
    assert_eq!(server.requests_for("/top.js").len(), 1);
    assert_eq!(server.requests_for("/app-pkg.js").len(), 1);
    assert_eq!(server.requests_for("/app-fallback.js").len(), 1);
    assert_eq!(server.requests_for("/deep-pkg.js").len(), 1);
    assert_eq!(server.requests_for("/rel-pkg.js").len(), 1);
    assert_eq!(server.requests_for("/onlytop.js").len(), 1);
    assert_eq!(server.requests_for("/app-sub/helper.js").len(), 1);
}

#[test]
fn js_range_selection_and_mutation_observer() {
    let html = "<!doctype html><title>Range</title><style>html,body{margin:0}#box{width:120px;height:30px;margin:5px}</style>\
<div id='box'>hello</div><p id='out'>none</p><script type='module'>\
const box = document.getElementById('box');\
const range = document.createRange();\
range.selectNodeContents(box);\
const rr = range.getBoundingClientRect();\
const sel = getSelection();\
sel.removeAllRanges();\
sel.addRange(range);\
const selected = sel.toString();\
const observer = new MutationObserver(function (records) {\
  const summary = records.map(function (r) {\
    return r.type === 'attributes' ? 'attr:' + r.attributeName + ':' + r.oldValue : 'child:' + r.addedNodes.length;\
  }).join(',');\
  document.getElementById('out').textContent = selected + '|' + Math.round(rr.width) + '|' + summary;\
});\
observer.observe(box, { childList: true, subtree: true, attributes: true, attributeOldValue: true });\
const span = document.createElement('span');\
span.textContent = 'x';\
box.appendChild(span);\
box.setAttribute('data-x', '1');\
box.setAttribute('data-x', '2');\
</script>";
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/js"), None);
    let dom = engine.dump_dom();
    assert!(
        dom.contains("id=\"out\">hello|120|child:1,attr:data-x:null,attr:data-x:1<"),
        "{dom}"
    );
}

#[test]
fn js_resize_and_intersection_observers_fire_and_track_resize() {
    let html = "<!doctype html><title>Observers</title><style>\
html,body{margin:0}\
#box{width:100%;height:40px}\
#far{height:100px;margin-top:3000px}\
</style><div id='box'></div><div id='far'></div><p id='out'>none</p><script type='module'>\
window.__roWidth = 0;\
window.__ioBox = 'none';\
window.__ioFar = 'none';\
function publish() {\
  setTimeout(function () {\
    document.getElementById('out').textContent = window.__roWidth + '|' + window.__ioBox + '|' + window.__ioFar;\
  }, 0);\
}\
const ro = new ResizeObserver(function (entries) {\
  window.__roWidth = Math.round(entries[0].contentRect.width);\
  publish();\
});\
const io = new IntersectionObserver(function (entries) {\
  for (let i = 0; i < entries.length; i++) {\
    if (entries[i].target.id === 'box') window.__ioBox = entries[i].isIntersecting ? 'yes' : 'no';\
    if (entries[i].target.id === 'far') window.__ioFar = entries[i].isIntersecting ? 'yes' : 'no';\
  }\
  publish();\
});\
ro.observe(document.getElementById('box'));\
io.observe(document.getElementById('box'));\
io.observe(document.getElementById('far'));\
</script>";
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/js"), None);
    let _ = engine.tick(now_ms().saturating_add(100));
    assert!(
        engine.dump_dom().contains("id=\"out\">1024|yes|no<"),
        "{}",
        engine.dump_dom()
    );
    let _ = engine.handle_command(UiToEngine::Resize {
        tab_id: tab(),
        width: 500,
        height: 400,
        scale_factor: 1.0,
    });
    let _ = engine.tick(now_ms().saturating_add(200));
    assert!(
        engine.dump_dom().contains("id=\"out\">500|yes|no<"),
        "{}",
        engine.dump_dom()
    );
}

#[test]
fn js_intersection_observer_root_margin_units_zero_area_and_edge_cases() {
    let html = r#"<!doctype html><title>IO</title><style>
html,body{margin:0}
#root{position:absolute;left:0;top:0;width:200px;height:100px;overflow:hidden}
#t{position:absolute;left:0;top:90px;width:100px;height:20px}
#edge{position:absolute;left:220px;top:0;width:20px;height:20px}
#out{position:absolute;left:300px;top:0;width:20px;height:20px}
#zroot{position:absolute;left:0;top:200px;width:0;height:0}
#zt{position:absolute;left:0;top:0;width:0;height:0}
</style>
<div id="root"><div id="t"></div><div id="edge"></div><div id="out"></div></div>
<div id="zroot"><div id="zt"></div></div>
<p id="result">none</p>
<script type="module">
let tRes = '', edgeRes = '', outRes = '', ztRes = '';
const io = new IntersectionObserver(function (entries) {
  for (const e of entries) {
    const text = e.isIntersecting + ':' + e.intersectionRatio.toFixed(2);
    if (e.target.id === 't') tRes = text;
    else if (e.target.id === 'edge') edgeRes = text;
    else if (e.target.id === 'out') outRes = text;
  }
}, { root: document.getElementById('root'), rootMargin: '10px 10% -5px 0px', threshold: [0, 0.25, 0.5, 1] });
io.observe(document.getElementById('t'));
io.observe(document.getElementById('edge'));
io.observe(document.getElementById('out'));
const zio = new IntersectionObserver(function (entries) {
  for (const e of entries) ztRes = e.isIntersecting + ':' + e.intersectionRatio.toFixed(2);
}, { root: document.getElementById('zroot'), rootMargin: '0px' });
zio.observe(document.getElementById('zt'));
const o2 = new IntersectionObserver(function () {}, { rootMargin: '10px 10% -5px' });
const o3 = new IntersectionObserver(function () {}, { rootMargin: 'bogus 5px' });
setTimeout(function () {
  document.getElementById('result').textContent =
    io.rootMargin + '|' + o2.rootMargin + '|' + o3.rootMargin + '|' +
    [tRes, edgeRes, outRes, ztRes].join(',');
}, 0);
</script>"#;
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/js"), None);
    let _ = engine.tick(now_ms().saturating_add(100));
    let text = layout_text(&engine);
    assert!(
        text.contains(
            "10px 10% -5px 0px|10px 10% -5px 10%|0px 5px 0px 5px|true:0.25,true:0.00,false:0.00,true:1.00"
        ),
        "layout: {text}"
    );
}

#[test]
fn js_observers_scroll_thresholds_and_dpr_resize() {
    let html = r#"<!doctype html><title>Scroll IO</title><style>
html,body{margin:0}
#box{width:100%;height:100px}
#far{width:100px;height:100px;margin-top:3000px}
</style>
<div id="box"></div><div id="far"></div><div style="height:1000px"></div><p id="out">none</p>
<script type="module">
const events = [];
const io = new IntersectionObserver(function (entries) {
  for (const e of entries) events.push(e.target.id + ':' + e.isIntersecting + ':' + e.intersectionRatio.toFixed(2));
}, { threshold: [0, 0.5, 1] });
io.observe(document.getElementById('far'));
let roText = 'none';
function publish() {
  document.getElementById('out').textContent = events.join(',') + '|' + roText + '|' + Math.round(scrollY);
}
const ro = new ResizeObserver(function (entries) {
  const e = entries[0];
  const d = e.devicePixelContentBoxSize && e.devicePixelContentBoxSize[0];
  roText = Math.round(e.contentRect.width) + '|' + (d ? Math.round(d.inlineSize) + 'x' + Math.round(d.blockSize) : 'none');
  publish();
});
ro.observe(document.getElementById('box'));
setTimeout(function () { scrollTo(0, 3150); }, 10);
setTimeout(function () { scrollTo(0, 3100); }, 1000);
setTimeout(function () { publish(); }, 2000);
</script>"#;
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 300));
    let _ = engine.navigate(server.url("/js"), None);
    let base = now_ms();
    let _ = engine.tick(base.saturating_add(100));
    let _ = engine.tick(base.saturating_add(1100));
    let _ = engine.tick(base.saturating_add(2100));
    let text = layout_text(&engine);
    assert!(
        text.contains("far:false:0.00,far:true:0.50,far:true:1.00|1024|1024x100|3100"),
        "layout: {text}"
    );
    let _ = engine.handle_command(UiToEngine::Resize {
        tab_id: tab(),
        width: 500,
        height: 400,
        scale_factor: 2.0,
    });
    let text = layout_text(&engine);
    assert!(
        text.contains("far:false:0.00,far:true:0.50,far:true:1.00|500|1000x200|3100"),
        "layout after resize: {text}"
    );
}

#[test]
fn js_observer_box_options_entries_and_root_scrollport() {
    let html = r#"<!doctype html><title>Observer Options</title><style>
html,body{margin:0}
#box{width:100px;height:40px;padding:10px;border:5px solid #000}
#root{position:absolute;left:0;top:100px;width:200px;height:100px;border:10px solid #000;overflow:hidden}
#target{position:absolute;left:0;top:90px;width:50px;height:20px}
</style>
<div id="box"></div><div id="root"><div id="target"></div></div><p id="out">none</p>
<script type="module">
let cCount = 0, bCount = 0, dCount = 0;
let cEntry = '', bEntry = '', dEntry = '', ioEntry = '';
function publish() {
  document.getElementById('out').textContent =
    [cCount, bCount, dCount, cEntry, bEntry, dEntry, ioEntry].join('|');
}
const roC = new ResizeObserver(function (entries) {
  cCount++;
  const e = entries[0];
  cEntry = [
    e instanceof ResizeObserverEntry,
    Math.round(e.contentRect.width), Math.round(e.contentRect.height),
    e.contentBoxSize[0].inlineSize, e.contentBoxSize[0].blockSize,
    e.borderBoxSize[0].inlineSize, e.borderBoxSize[0].blockSize,
    e.devicePixelContentBoxSize[0].inlineSize, e.devicePixelContentBoxSize[0].blockSize,
  ].join('/');
  publish();
});
const roB = new ResizeObserver(function (entries) {
  bCount++;
  const e = entries[0];
  bEntry = [e instanceof ResizeObserverEntry, e.borderBoxSize[0].inlineSize, e.borderBoxSize[0].blockSize].join('/');
  publish();
});
const roD = new ResizeObserver(function (entries) {
  dCount++;
  const e = entries[0];
  dEntry = [e instanceof ResizeObserverEntry,
    e.devicePixelContentBoxSize[0].inlineSize, e.devicePixelContentBoxSize[0].blockSize].join('/');
  publish();
});
const box = document.getElementById('box');
roC.observe(box);
roB.observe(box, {box: 'border-box'});
roD.observe(box, {box: 'device-pixel-content-box'});
let invalidBoxThrew = false;
try { roC.observe(box, {box: 'bogus'}); } catch (_e) { invalidBoxThrew = true; }
const io = new IntersectionObserver(function (entries) {
  const e = entries[0];
  ioEntry = [
    e instanceof IntersectionObserverEntry,
    Math.round(e.rootBounds.top), Math.round(e.rootBounds.height),
    Math.round(e.intersectionRect.height), e.intersectionRatio.toFixed(2),
  ].join('/');
  publish();
}, {root: document.getElementById('root'), rootMargin: '0px', threshold: [0.5, 0.5, 0]});
io.observe(document.getElementById('target'));
const dedup = io.thresholds.join(',');
setTimeout(function () {
  cEntry += '/bad:' + invalidBoxThrew + '/' + dedup;
  publish();
}, 0);
</script></body>"#;
    let server = TestServer::start(move |request| match request.path() {
        "/obs" => TestResponse::html(html.to_string()),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/obs"), None);
    let _ = engine.tick(now_ms().saturating_add(100));
    let text = layout_text(&engine);
    assert!(
        text.contains(
            "1|1|1|true/100/40/100/40/130/70/100/40/bad:true/0,0.5|true/130/70|true/100/40|true/110/100/10/0.50"
        ),
        "initial observer text: {text}"
    );
    let _ = engine.handle_command(UiToEngine::Resize {
        tab_id: tab(),
        width: 1600,
        height: 400,
        scale_factor: 2.0,
    });
    let _ = engine.tick(now_ms().saturating_add(200));
    let text = layout_text(&engine);
    assert!(
        text.contains(
            "1|1|2|true/100/40/100/40/130/70/100/40/bad:true/0,0.5|true/130/70|true/200/80|true/110/100/10/0.50"
        ),
        "resized observer text: {text}"
    );
}

#[test]
fn js_cross_origin_module_cors_allows_acao_and_rejects_missing() {
    let asset_base = Arc::new(Mutex::new(String::new()));
    let page_origin = Arc::new(Mutex::new(String::new()));
    let page_origin_asset = Arc::clone(&page_origin);
    let asset_server = TestServer::start(move |request| match request.path() {
        "/wild.js" => {
            TestResponse::bytes(b"export const value = 'wild';".to_vec(), "text/javascript")
                .with_header("Access-Control-Allow-Origin", "*")
        }
        "/exact.js" => {
            let origin = page_origin_asset
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .clone();
            TestResponse::bytes(b"export const value = 'exact';".to_vec(), "text/javascript")
                .with_header("Access-Control-Allow-Origin", origin)
        }
        "/nocors.js" => TestResponse::bytes(
            b"export const value = 'nocors';".to_vec(),
            "text/javascript",
        ),
        _ => TestResponse::not_found(),
    });
    let base = asset_server
        .url("/")
        .as_str()
        .trim_end_matches('/')
        .to_string();
    *asset_base
        .lock()
        .unwrap_or_else(|poison| poison.into_inner()) = base.clone();
    let asset_base_page = Arc::clone(&asset_base);
    let page_server = TestServer::start(move |request| match request.path() {
        "/ok" => {
            let base = asset_base_page
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .clone();
            TestResponse::html(format!(
                "<!doctype html><title>CORS OK</title><p id='out'>none</p>\
<script type='module'>\
import {{ value as a }} from '{base}/wild.js';\
import {{ value as b }} from '{base}/exact.js';\
document.getElementById('out').textContent = a + '|' + b;\
</script>"
            ))
        }
        "/missing" => {
            let base = asset_base_page
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .clone();
            TestResponse::html(format!(
                "<!doctype html><title>CORS Missing</title><p id='out'>none</p>\
<script type='module'>\
import {{ value }} from '{base}/nocors.js';\
document.getElementById('out').textContent = value;\
</script>"
            ))
        }
        _ => TestResponse::not_found(),
    });
    *page_origin
        .lock()
        .unwrap_or_else(|poison| poison.into_inner()) = page_server
        .url("/")
        .as_str()
        .trim_end_matches('/')
        .to_string();
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(page_server.url("/ok"), None);
    let dom = engine.dump_dom();
    assert!(dom.contains("id=\"out\">wild|exact<"), "{dom}");
    assert_eq!(asset_server.requests_for("/wild.js").len(), 1);
    assert_eq!(asset_server.requests_for("/exact.js").len(), 1);

    let _ = engine.navigate(page_server.url("/missing"), None);
    let dom = engine.dump_dom();
    assert!(dom.contains("id=\"out\">none<"), "{dom}");
    assert_eq!(asset_server.requests_for("/nocors.js").len(), 1);
}

#[test]
fn js_document_cookie_get_set_overwrite_expiry_and_path() {
    let html = "<!doctype html><title>Cookies</title><p id='out'>none</p><script>\
document.cookie = 'a=1; Path=/';\
var first = document.cookie;\
document.cookie = 'a=2; Path=/';\
document.cookie = 'b=3; Path=/';\
var both = document.cookie;\
document.cookie = 'a=; Path=/; Max-Age=0';\
var afterDelete = document.cookie;\
document.cookie = 'scoped=yes; Path=/sub';\
var afterScope = document.cookie;\
document.cookie = 'exp=1; Path=/; Expires=Thu, 01 Jan 1970 00:00:00 GMT';\
var afterExpiry = document.cookie;\
var hasBoth = both.indexOf('a=2') >= 0 && both.indexOf('b=3') >= 0;\
document.getElementById('out').textContent = first + '|' + hasBoth + '|' + afterDelete + '|' + afterScope + '|' + afterExpiry;\
</script>";
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/js"), None);
    let dom = engine.dump_dom();
    assert!(dom.contains("id=\"out\">a=1|true|b=3|b=3|b=3<"), "{dom}");
}

#[test]
fn js_document_cookie_httponly_and_cross_navigation_persistence() {
    let server = TestServer::start(|request| match request.path() {
        "/set" => TestResponse::html(
            "<!doctype html><title>Set</title><p id='out'>none</p><script>\
document.cookie = 'client=3; Path=/'; \
document.cookie = 'none=1; SameSite=None; Path=/'; \
var visible = document.cookie; \
document.getElementById('out').textContent = visible; \
</script>"
                .to_string(),
        )
        .with_header("Set-Cookie", "server=1; Path=/; HttpOnly")
        .with_header("Set-Cookie", "visible=2; Path=/"),
        "/check" => TestResponse::html(
            "<!doctype html><title>Check</title><p id='out'>none</p><script>\
document.getElementById('out').textContent = document.cookie; \
</script>"
                .to_string(),
        ),
        "/other" => {
            TestResponse::html("<!doctype html><title>Other</title><p>other</p>".to_string())
        }
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/set"), None);
    let text = layout_text(&engine);
    assert!(
        text.contains("client=3")
            && text.contains("visible=2")
            && !text.contains("server=1")
            && !text.contains("none=1"),
        "{text}"
    );
    let _ = engine.navigate(server.url("/check"), None);
    let text = layout_text(&engine);
    assert!(
        text.contains("client=3") && text.contains("visible=2") && !text.contains("server=1"),
        "{text}"
    );
    let _ = engine.navigate(server.url("/other"), None);
    let _ = engine.navigate(server.url("/check"), None);
    let text = layout_text(&engine);
    assert!(
        text.contains("client=3") && text.contains("visible=2") && !text.contains("server=1"),
        "{text}"
    );
}

#[test]
fn js_custom_elements_template_defined_styles_and_callbacks() {
    let html = r#"<!doctype html><title>CE</title><style>
x-early:not(:defined) { display: none; }
x-late:not(:defined) { display: none; }
x-late:defined { display: block; }
</style><body>
<x-early id="early">early-text</x-early>
<x-late id="late" data-v="1">late-text</x-late>
<template id="tpl"><span class="tpl">template-text</span></template>
<div id="mount"></div>
<script>
class XEarly extends HTMLElement {
  connectedCallback() { this.textContent = 'early-connected'; }
}
customElements.define('x-early', XEarly);
window.__ceLog = [];
setTimeout(function () {
  class XLate extends HTMLElement {
    static get observedAttributes() { return ['data-v']; }
    constructor() { super(); window.__ceLog.push('ctor:' + this.getAttribute('data-v')); }
    connectedCallback() { window.__ceLog.push('connected'); }
    disconnectedCallback() { window.__ceLog.push('disconnected'); }
    attributeChangedCallback(n, o, v) { window.__ceLog.push(n + ':' + o + ':' + v); }
  }
  customElements.define('x-late', XLate);
  const late = document.getElementById('late');
  late.setAttribute('data-v', '2');
  late.remove();
  document.body.appendChild(late);
  const tpl = document.getElementById('tpl');
  document.getElementById('mount').appendChild(tpl.content.cloneNode(true));
  window.__ceLog.push('defined:' + (late instanceof XLate) + ':' + tpl.content.childNodes.length);
  document.title = window.__ceLog.join('|');
}, 20);
</script></body>"#;
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 100));
    let _ = engine.navigate(server.url("/"), None);
    let text = layout_text(&engine);
    assert!(text.contains("early-connected"), "initial layout: {text}");
    assert!(
        !text.contains("late-text"),
        "late should be hidden before define: {text}"
    );
    assert!(
        !text.contains("template-text"),
        "template content should not render: {text}"
    );
    let now = now_ms().saturating_add(100);
    let events = engine.tick(now);
    assert!(last_frame(&events).is_some(), "events: {events:?}");
    let text = layout_text(&engine);
    assert!(text.contains("early-connected"), "layout: {text}");
    assert!(
        text.contains("late-text"),
        "late should render after define: {text}"
    );
    assert!(
        text.contains("template-text"),
        "cloned template should render: {text}"
    );
    assert_eq!(
        engine.title(),
        "ctor:1|data-v:null:1|connected|data-v:1:2|disconnected|connected|defined:true:1"
    );
}

#[test]
fn js_dom_parser_no_scripts_and_complex_dom_queries() {
    let html = r#"<!doctype html><body>
<div id="main"></div>
<div id="out"></div>
<script>
const doc = new DOMParser().parseFromString(
  '<!doctype html><title>T</title><div id="a" class="x">hello</div><script>window.__pwned = 1;<\/script>',
  'text/html');
document.getElementById('main').innerHTML = '<p class="one">1</p><p class="two">2</p><span data-k="foo bar">3</span>';
const flags = [
  doc.getElementById('a').textContent,
  doc.querySelector('div.x') === doc.getElementById('a'),
  document.querySelectorAll('#main > p:not(.two)').length,
  document.querySelector('#main [data-k~="bar"]') !== null,
  typeof window.__pwned,
  doc.createElement('p').ownerDocument === doc,
  doc.title,
  document.querySelector('#main:has(> span[data-k~="bar"])') !== null,
  document.querySelector('p.one').matches('p:not(.two)'),
  document.querySelector('p.one').closest('#main') !== null,
  CSS.supports('display', 'flex'),
  CSS.supports('not-a-prop', 'x')
];
document.getElementById('out').textContent = flags.join(',');
</script></body>"#;
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 100));
    let _ = engine.navigate(server.url("/"), None);
    let text = layout_text(&engine);
    assert!(
        text.contains("hello,true,1,true,undefined,true,T,true,true,true,true,false"),
        "layout: {text}"
    );
}

#[test]
fn js_shadow_dom_css_slots_layout_and_slotchange() {
    let html = r#"<!doctype html><title>ShadowSlots</title><style>
html, body { margin: 0; }
#host { display: block; color: rgb(10, 20, 30); }
#host #light { color: rgb(200, 100, 0); }
#host .inner { color: rgb(255, 0, 0); }
</style><body>
<div id="host" style="--accent: rgb(7, 8, 9)"><span id="light" slot="named">LIGHT</span><span id="plain">PLAIN</span><b id="unslotted" slot="missing">HIDDEN</b></div>
<p id="out">pending</p><p id="slots">SLOTS:0</p>
<script>
const host = document.getElementById('host');
const root = host.attachShadow({mode:'open'});
root.innerHTML = '<style>:host { color: rgb(1, 2, 3); } .inner { color: rgb(0, 128, 0); } #inherit { color: inherit; } .accent { color: var(--accent); } ::slotted(#light) { color: rgb(0, 0, 255); font-weight: 700; } slot { display: contents; }</style><div id="inner" class="inner">INNER</div><div id="inherit">INHERIT</div><div id="accent" class="accent">ACCENT</div><slot id="named" name="named"><em id="fb">FALLBACK</em></slot><slot id="default"><i id="dfb">DEF-FB</i></slot>';
const named = root.getElementById('named');
const defslot = root.getElementById('default');
const light = document.getElementById('light');
const plain = document.getElementById('plain');
const inner = root.getElementById('inner');
const inherit = root.getElementById('inherit');
const accent = root.getElementById('accent');
const slotOut = document.getElementById('slots');
let slotChanges = 0;
function onSlot() { slotChanges++; slotOut.textContent = 'SLOTS:' + slotChanges; }
named.addEventListener('slotchange', onSlot);
defslot.addEventListener('slotchange', onSlot);
const flags = [];
flags.push(root instanceof ShadowRoot);
flags.push(root instanceof DocumentFragment);
flags.push(root.nodeType === 11);
flags.push(root.mode === 'open');
flags.push(root.host === host);
flags.push(host.shadowRoot === root);
flags.push(inner.getRootNode() === root);
flags.push(inner.getRootNode({composed:true}) === document);
flags.push(light.getRootNode() === document);
flags.push(light.assignedSlot === named);
flags.push(plain.assignedSlot === defslot);
flags.push(named.assignedNodes().length === 1);
flags.push(named.assignedNodes()[0] === light);
flags.push(named.assignedElements().length === 1);
flags.push(defslot.assignedElements()[0] === plain);
flags.push(root.querySelector('.inner') === inner);
flags.push(document.querySelector('.inner') === null);
flags.push(root.querySelector('#light') === null);
flags.push(inner.matches('.inner'));
flags.push(!inner.matches('#host .inner'));
flags.push(root.getElementById('inherit') === inherit);
const closedHost = document.createElement('div');
const closedRoot = closedHost.attachShadow({mode:'closed'});
let imgThrew = false;
try { document.createElement('img').attachShadow({mode:'open'}); } catch (e) { imgThrew = e.name === 'NotSupportedError'; }
let twiceThrew = false;
try { host.attachShadow({mode:'open'}); } catch (e) { twiceThrew = e.name === 'NotSupportedError'; }
let badModeThrew = false;
try { document.createElement('div').attachShadow({mode:'bogus'}); } catch (e) { badModeThrew = e.name === 'TypeError'; }
flags.push(closedHost.shadowRoot === null);
flags.push(closedRoot.mode === 'closed');
flags.push(closedRoot.host === closedHost);
flags.push(imgThrew);
flags.push(twiceThrew);
flags.push(badModeThrew);
setTimeout(function () {
  const cs = function (el) { return getComputedStyle(el); };
  flags.push(cs(host).color === 'rgb(10, 20, 30)');
  flags.push(cs(inner).color === 'rgb(0, 128, 0)');
  flags.push(cs(light).color === 'rgb(200, 100, 0)');
  flags.push(cs(light).fontWeight === '700');
  flags.push(cs(inherit).color === 'rgb(10, 20, 30)');
  flags.push(cs(accent).color === 'rgb(7, 8, 9)');
  slotChanges = 0;
  slotOut.textContent = 'SLOTS:0';
  light.removeAttribute('slot');
  const moved = light.assignedSlot === defslot && defslot.assignedNodes().length === 2;
  light.remove();
  plain.remove();
  const namedFlat = named.assignedNodes({flatten:true});
  const namedFlatEls = named.assignedElements({flatten:true});
  const defFlat = defslot.assignedNodes({flatten:true});
  const after = [
    moved,
    named.assignedNodes().length === 0,
    namedFlat.length === 1 && namedFlat[0].id === 'fb',
    namedFlatEls.length === 1 && namedFlatEls[0].id === 'fb',
    defFlat.length === 1 && defFlat[0].id === 'dfb',
    root.getElementById('fb') !== null
  ];
  document.getElementById('out').textContent =
    'FLAGS:' + flags.map(function (v) { return v ? '1' : '0'; }).join('') +
    '|AFTER:' + after.map(function (v) { return v ? '1' : '0'; }).join('');
}, 20);
</script></body>"#;
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 100));
    let _ = engine.navigate(server.url("/"), None);
    let initial = layout_text(&engine);
    assert!(
        initial.contains("INNER INHERIT ACCENT LIGHT PLAIN"),
        "{initial}"
    );
    assert!(!initial.contains("HIDDEN"), "{initial}");
    assert!(!initial.contains("FALLBACK"), "{initial}");
    let events = engine.tick(now_ms().saturating_add(200));
    assert!(last_frame(&events).is_some(), "events: {events:?}");
    let text = layout_text(&engine);
    assert!(
        text.contains(&format!("FLAGS:{}|AFTER:111111", "1".repeat(33))),
        "layout: {text}"
    );
    assert!(text.contains("SLOTS:2"), "slotchange count: {text}");
    assert!(
        text.contains("INNER INHERIT ACCENT FALLBACK DEF-FB"),
        "fallback layout: {text}"
    );
}

#[test]
fn js_shadow_dom_events_retargeting_and_custom_elements() {
    let html = r#"<!doctype html><title>ShadowEvents</title><style>html,body{margin:0}</style><body>
<x-shadow id="ce" data-x="1"><button id="lightbtn" slot="s">LIGHTBTN</button></x-shadow>
<p id="out">pending</p>
<script>
window.__log = [];
class XShadow extends HTMLElement {
  static get observedAttributes() { return ['data-x']; }
  constructor() {
    super();
    window.__log.push('ctor');
    const root = this.attachShadow({mode:'open'});
    root.innerHTML = '<button id="sb">SB</button><slot name="s"></slot><x-child id="child"></x-child>';
  }
  connectedCallback() { window.__log.push('connected'); }
  disconnectedCallback() { window.__log.push('disconnected'); }
  attributeChangedCallback(n, o, v) { window.__log.push('attr:' + n + ':' + o + ':' + v); }
}
class XChild extends HTMLElement {
  connectedCallback() { window.__log.push('child-connected'); }
  disconnectedCallback() { window.__log.push('child-disconnected'); }
}
customElements.define('x-shadow', XShadow);
customElements.define('x-child', XChild);
const ce = document.getElementById('ce');
const root = ce.shadowRoot;
const sb = root.getElementById('sb');
const slot = root.querySelector('slot');
const lightbtn = document.getElementById('lightbtn');
const child = root.getElementById('child');
const path = [];
const ev = new CustomEvent('ping', {bubbles:true, composed:true, detail:7});
sb.addEventListener('ping', function (e) { path.push('sb:' + (e.target === sb)); });
root.addEventListener('ping', function (e) {
  path.push('root:' + (e.target === sb) + ':' + (e.composedPath().indexOf(root) >= 0));
});
ce.addEventListener('ping', function (e) {
  path.push('ce:' + (e.target === ce) + ':' + (e.composedPath().indexOf(root) >= 0));
});
document.addEventListener('ping', function (e) { path.push('doc:' + (e.target === ce)); });
sb.dispatchEvent(ev);
path.push('after:' + (ev.target === ce));
let hostPong = false;
let rootPong = false;
ce.addEventListener('pong', function () { hostPong = true; });
root.addEventListener('pong', function () { rootPong = true; });
sb.dispatchEvent(new CustomEvent('pong', {bubbles:true}));
path.push('pong:' + hostPong + ':' + rootPong);
let clickLog = '';
ce.addEventListener('click', function (e) { clickLog = 'ce:' + (e.target === ce); });
document.addEventListener('click', function (e) { clickLog += '|doc:' + (e.target === ce); });
sb.click();
path.push('click:' + clickLog);
const slotPath = [];
slot.addEventListener('slotping', function (e) { slotPath.push('slot:' + (e.target === lightbtn)); });
root.addEventListener('slotping', function (e) {
  slotPath.push('root:' + (e.target === lightbtn) + ':' + (e.composedPath().indexOf(slot) >= 0));
});
ce.addEventListener('slotping', function (e) { slotPath.push('ce:' + (e.target === lightbtn)); });
lightbtn.dispatchEvent(new CustomEvent('slotping', {bubbles:true, composed:true}));
path.push('slotted:' + slotPath.join('+'));
ce.remove();
path.push('removed:' + ce.isConnected + ':' + child.isConnected + ':' + sb.isConnected);
document.body.appendChild(ce);
ce.setAttribute('data-x', '2');
sb.focus();
path.push('focus:' + (document.activeElement === ce) + ':' + (root.activeElement === sb));
lightbtn.focus();
path.push('focuslight:' + (document.activeElement === lightbtn) + ':' + (root.activeElement === null));
const temp = document.createElement('div');
const tr = temp.attachShadow({mode:'open'});
tr.innerHTML = '<span>A</span>';
tr.textContent = 'B';
const html1 = tr.childNodes.length === 1 && tr.textContent === 'B' && tr.innerHTML === 'B';
tr.innerHTML = '<b>C</b>';
const html2 = tr.querySelector('b') !== null && tr.querySelector('b').textContent === 'C';
path.push('html:' + html1 + ':' + html2);
const ch = document.createElement('div');
const cr = ch.attachShadow({mode:'closed'});
cr.innerHTML = '<span id="cs">X</span>';
document.body.appendChild(ch);
const cs = cr.getElementById('cs');
let closedSaw = false;
let closedHidden = false;
ch.addEventListener('cping', function (e) {
  closedSaw = e.target === ch;
  const cp = e.composedPath();
  closedHidden = cp.indexOf(cs) < 0 && cp.indexOf(cr) < 0 && cp.indexOf(ch) >= 0;
});
cs.dispatchEvent(new CustomEvent('cping', {bubbles:true, composed:true}));
path.push('closed:' + closedSaw + ':' + closedHidden);
const ce2 = document.createElement('x-shadow');
path.push('created:' + (ce2 instanceof XShadow) + ':' + (ce2.shadowRoot !== null) + ':' + ce2.isConnected);
document.body.appendChild(ce2);
path.push('ce2conn:' + ce2.isConnected);
document.getElementById('out').textContent = path.join('|') + '|LOG:' + window.__log.join('+');
</script></body>"#;
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 100));
    let _ = engine.navigate(server.url("/"), None);
    let out_node = engine.dom().get_element_by_id("out").unwrap();
    let text = engine.dom().text_content(out_node);
    let expected = concat!(
        "sb:true|root:true:true|ce:true:true|doc:true|after:true|",
        "pong:false:true|click:ce:true|doc:true|",
        "slotted:slot:true+root:true:true+ce:true|",
        "removed:false:false:false|focus:true:true|focuslight:true:true|",
        "html:true:true|closed:true:true|created:true:true:false|ce2conn:true|",
        "LOG:ctor+attr:data-x:null:1+connected+child-connected+",
        "disconnected+child-disconnected+connected+child-connected+",
        "attr:data-x:1:2+ctor+connected+child-connected"
    );
    assert!(
        text.contains(expected),
        "out text: {text}\nexpected: {expected}"
    );
    let layout = layout_text(&engine);
    assert!(layout.contains("LIGHTBTN"), "slotted light text: {layout}");
}

#[test]
fn js_dom_attributes_normalize_style_sheets_adopted_and_clone() {
    let html = r#"<!doctype html><title>APIs</title><style id="s1">#t { color: rgb(1, 2, 3); }</style><body>
<div id="t" data-a="1" data-b="2">T</div>
<form><input name="field" value="v"></form>
<dialog id="dlg"></dialog>
<p id="out">pending</p>
<script>
const cur = document.currentScript;
const baseOk = document.baseURI === document.URL;
const t = document.getElementById('t');
const attrs = t.attributes;
const attrOk = attrs.length === 3 && attrs.getNamedItem('data-a').value === '1' &&
  [...attrs].length === 3 && attrs.getNamedItem('data-b').value === '2' &&
  attrs[0] instanceof Attr && attrs[0].nodeType === 2;
const attrNode = attrs.getNamedItem('data-a');
t.removeAttributeNode(attrNode);
const attrRemoved = attrs.length === 2 && !t.hasAttribute('data-a');
const byName = document.getElementsByName('field');
const byNameOk = byName.length === 1 && byName[0].value === 'v' && byName.namedItem('field') === byName[0];
const norm = document.createElement('div');
norm.appendChild(document.createTextNode('x'));
norm.appendChild(document.createTextNode(''));
norm.appendChild(document.createTextNode('y'));
norm.normalize();
const normOk = norm.childNodes.length === 1 && norm.textContent === 'xy';
const sheets = document.styleSheets;
const styleOk = sheets.length >= 1 && sheets[0].ownerNode === document.getElementById('s1') &&
  sheets[0].type === 'text/css' && sheets[0].href === null;
const sheet = new CSSStyleSheet();
sheet.replaceSync('#t { color: rgb(4, 5, 6); }');
document.adoptedStyleSheets = [sheet];
const dlg = document.getElementById('dlg');
let closed = false;
dlg.addEventListener('close', function () { closed = true; });
dlg.showModal();
const dialogOpen = dlg.hasAttribute('open');
dlg.close('ok');
const dialogOk = dialogOpen && !dlg.hasAttribute('open') && closed && dlg.returnValue === 'ok';
const clone = structuredClone({
  a: [1, { b: 2 }],
  m: new Map([['x', 3]]),
  s: new Set([4]),
  d: new Date(5),
  r: /ab/gi,
});
const cloneOk = clone.a[1].b === 2 && clone.m.get('x') === 3 && clone.s.has(4) &&
  clone.d.getTime() === 5 && clone.r.source === 'ab' && clone.r.flags === 'gi';
class XApi extends HTMLElement {
  constructor() {
    super();
    const root = this.attachShadow({mode: 'open'});
    root.innerHTML = '<style>span { color: rgb(7, 8, 9); }</style><span id="x">X</span>';
    const shadowSheet = new CSSStyleSheet();
    shadowSheet.replaceSync('span { color: rgb(10, 11, 12); }');
    root.adoptedStyleSheets = [shadowSheet];
  }
}
customElements.define('x-api', XApi);
document.body.appendChild(document.createElement('x-api'));
let errorMessage = '';
window.addEventListener('error', function (e) { errorMessage = e.message; });
window.reportError(new Error('framework-boom'));
setTimeout(function () {
  const cs = getComputedStyle(t);
  const api = document.querySelector('x-api');
  const shadowSpan = api && api.shadowRoot && api.shadowRoot.getElementById('x');
  const shadowColor = shadowSpan ? getComputedStyle(shadowSpan).color : '';
  const flags = [
    cur && cur.tagName === 'SCRIPT' && cur === document.scripts[0],
    baseOk,
    attrOk,
    attrRemoved,
    byNameOk,
    normOk,
    styleOk,
    cs.color === 'rgb(4, 5, 6)',
    dialogOk,
    cloneOk,
    errorMessage === 'framework-boom',
    shadowColor === 'rgb(10, 11, 12)',
    document.currentScript === null,
  ];
  document.getElementById('out').textContent =
    'API:' + flags.map(function (v) { return v ? '1' : '0'; }).join('');
}, 20);
</script></body>"#;
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 100));
    let _ = engine.navigate(server.url("/"), None);
    let _ = engine.tick(now_ms().saturating_add(200));
    let out = engine.dom().get_element_by_id("out").unwrap();
    assert_eq!(engine.dom().text_content(out), "API:1111111111111");
}

#[test]
fn js_character_data_text_comment_and_collections() {
    let html = r#"<!doctype html><title>CharacterData</title><body>
<div id="box">hello<!--note--></div><p id="out">pending</p>
<script>
const box = document.getElementById('box');
const text = box.firstChild;
const comment = box.childNodes[1];
const checks = [];
checks.push(
  text instanceof Text, text instanceof CharacterData, text instanceof Node, text instanceof Comment,
  comment instanceof Comment, comment instanceof CharacterData, comment instanceof Node, comment instanceof Text,
  text.nodeType, text.nodeName, comment.nodeType, comment.nodeName,
  text.data, text.length, comment.data, comment.length
);
text.appendData('!');
checks.push(text.data);
text.insertData(0, '>');
checks.push(text.data);
text.deleteData(1, 1);
checks.push(text.data);
text.replaceData(0, 2, 'HI');
checks.push(text.data, text.substringData(1, 3));
let threw = false;
try { text.insertData(999, 'x'); } catch (e) { threw = e.name === 'IndexSizeError'; }
checks.push(threw);
const created = document.createTextNode('abc');
checks.push(created instanceof Text, created instanceof CharacterData);
const constructedText = new Text('new');
checks.push(constructedText instanceof Text, constructedText.data);
const constructedComment = new Comment('c');
checks.push(constructedComment instanceof Comment, constructedComment.data);
const p = document.createElement('p');
box.appendChild(p);
const t1 = document.createTextNode('hello world');
p.appendChild(t1);
const t2 = t1.splitText(5);
checks.push(t1.data, t2.data, t2 instanceof Text, t2.previousSibling === t1, p.childNodes.length);
const t3 = t1.splitText(2);
checks.push(t1.data, t3.data, p.childNodes.length, t3.wholeText, t2.wholeText);
const t4 = document.createTextNode(' tail');
p.appendChild(t4);
checks.push(t2.wholeText);
comment.data = 'changed';
checks.push(comment.data, comment.length);
comment.appendData('!');
checks.push(comment.data);

const qsa = box.querySelectorAll('p');
checks.push(
  qsa instanceof NodeList, qsa.length, qsa.item(0) === p, qsa.item(5) === null,
  typeof qsa.forEach === 'function', typeof qsa[Symbol.iterator] === 'function'
);
let iterated = 0;
for (const el of qsa) iterated++;
checks.push(iterated);
const kids = box.childNodes;
checks.push(kids instanceof NodeList, kids.item(0) === text);
const children = box.children;
checks.push(children instanceof HTMLCollection, children.length, children.item(0) === p);
checks.push(document.getElementsByClassName('none') instanceof HTMLCollection);
const byTag = box.getElementsByTagName('p');
checks.push(byTag instanceof HTMLCollection, byTag[0] === p);
const named = document.createElement('div');
named.id = 'target';
box.appendChild(named);
const divs = box.getElementsByTagName('div');
checks.push(divs.namedItem('target') === named, divs.namedItem('missing') === null);
checks.push(document.scripts instanceof HTMLCollection);
const sliced = qsa.slice();
checks.push(Array.isArray(sliced), sliced.length, sliced[0] === p);
checks.push(qsa.map(function (el) { return el.tagName; }).join(','));
checks.push(kids.filter(function (n) { return n.nodeType === 8; }).length === 1);

const moText = document.createTextNode('A');
box.appendChild(moText);
const records = [];
const obs = new MutationObserver(function (list) {
  for (let i = 0; i < list.length; i++) {
    records.push(list[i].type + ':' + list[i].oldValue + ':' + list[i].target.data);
  }
});
obs.observe(moText, {characterData: true, characterDataOldValue: true});
moText.data = 'B';
moText.nodeValue = 'C';
moText.appendData('D');

const moComment = document.createComment('X');
box.appendChild(moComment);
const records2 = [];
const obs2 = new MutationObserver(function (list) {
  for (let i = 0; i < list.length; i++) {
    records2.push(list[i].type + ':' + String(list[i].oldValue));
  }
});
obs2.observe(moComment, {characterData: true});
moComment.data = 'Y';
moComment.data = 'Z';

setTimeout(function () {
  document.getElementById('out').textContent =
    checks.join(',') + '|' + records.join(',') + '|' + records2.join(',');
}, 0);
</script></body>"#;
    let server = TestServer::start(move |request| match request.path() {
        "/char" => TestResponse::html(html.to_string()),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/char"), None);
    let _ = engine.tick(now_ms().saturating_add(100));
    let out = engine
        .dom()
        .text_content(engine.dom().get_element_by_id("out").unwrap());
    let expected = concat!(
        "true,true,true,false,true,true,true,false,3,#text,8,#comment,hello,5,note,4,",
        "hello!,>hello!,>ello!,HIllo!,Ill,true,true,true,true,new,true,c,",
        "hello, world,true,true,2,he,llo,3,hello world,hello world,hello world tail,",
        "changed,7,changed!,",
        "true,1,true,true,true,true,1,true,true,true,1,true,true,true,true,true,true,true,",
        "true,1,true,P,true|characterData:A:CD,characterData:B:CD,characterData:C:CD|",
        "characterData:null,characterData:null"
    );
    assert_eq!(out, expected);
}

#[test]
fn js_declarative_shadow_root_exposed_and_laid_out() {
    let html = r#"<!doctype html><title>DSD</title><body>
<div id="host"><template shadowrootmode="open"><style>span{color:rgb(1, 2, 3)}</style><span>DSD text</span><slot></slot></template><b>Light text</b></div>
<div id="closed"><template shadowrootmode="closed"><i>Closed text</i></template></div>
<p id="out">pending</p>
<script>
const host = document.getElementById('host');
const closed = document.getElementById('closed');
const root = host.shadowRoot;
document.getElementById('out').textContent = [
  !!root,
  root ? root.querySelector('span').textContent : '',
  host.children.length,
  host.children[0] ? host.children[0].tagName : '',
  closed.shadowRoot === null,
].join('|');
</script></body>"#;
    let server = TestServer::start(move |request| match request.path() {
        "/dsd" => TestResponse::html(html.to_string()),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/dsd"), None);
    let out = engine
        .dom()
        .text_content(engine.dom().get_element_by_id("out").unwrap());
    assert_eq!(out, "true|DSD text|1|B|true");
    let text = layout_text(&engine);
    assert!(text.contains("DSD text"), "layout: {text}");
    assert!(text.contains("Light text"), "layout: {text}");
    assert!(text.contains("Closed text"), "layout: {text}");
}

#[test]
fn js_history_state_persists_across_back_forward_and_reload() {
    let html = r#"<!doctype html><title>History State</title><style>html,body{margin:0}</style><body>
<p id="out">pending</p><p id="pop">none</p>
<script>
window.addEventListener('popstate', function (e) {
  document.getElementById('pop').textContent =
    'pop:' + JSON.stringify(e.state) + ':' + location.search;
});
if (localStorage.getItem('hist-reloaded') === '1') {
  document.getElementById('out').textContent =
    'reload:' + JSON.stringify(history.state) + ':' + location.search + ':' + history.length;
} else {
  localStorage.setItem('hist-reloaded', '1');
  history.replaceState({page: 'start'}, '', '/start?r=1');
  history.pushState({page: 'two'}, '', '/start?p=2');
  document.getElementById('out').textContent =
    'init:' + JSON.stringify(history.state) + ':' + location.search + ':' + history.length;
}
</script></body>"#;
    let server = TestServer::start(move |request| match request.path() {
        "/start" => TestResponse::html(html.to_string()),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/start"), None);
    let out = engine
        .dom()
        .text_content(engine.dom().get_element_by_id("out").unwrap());
    assert_eq!(out, "init:{\"page\":\"two\"}:?p=2:2");
    assert_eq!(engine.url().query(), Some("p=2"));
    assert_eq!(server.requests_for("/start").len(), 1);

    // Same-document back/forward: no reload, state and popstate restored.
    let _ = engine.handle_command(UiToEngine::GoBack { tab_id: tab() });
    assert_eq!(server.requests_for("/start").len(), 1);
    assert_eq!(engine.url().query(), Some("r=1"));
    let pop = engine
        .dom()
        .text_content(engine.dom().get_element_by_id("pop").unwrap());
    assert_eq!(pop, "pop:{\"page\":\"start\"}:?r=1");
    let _ = engine.handle_command(UiToEngine::GoForward { tab_id: tab() });
    assert_eq!(server.requests_for("/start").len(), 1);
    assert_eq!(engine.url().query(), Some("p=2"));
    let pop = engine
        .dom()
        .text_content(engine.dom().get_element_by_id("pop").unwrap());
    assert_eq!(pop, "pop:{\"page\":\"two\"}:?p=2");

    // Reload preserves the current history entry state and length.
    let _ = engine.reload(false);
    assert_eq!(server.requests_for("/start").len(), 2);
    let out = engine
        .dom()
        .text_content(engine.dom().get_element_by_id("out").unwrap());
    assert_eq!(out, "reload:{\"page\":\"two\"}:?p=2:2");

    // Cross-document traversal restores each entry's state and fires popstate.
    let _ = engine.handle_command(UiToEngine::GoBack { tab_id: tab() });
    assert_eq!(server.requests_for("/start").len(), 3);
    assert_eq!(engine.url().query(), Some("r=1"));
    let out = engine
        .dom()
        .text_content(engine.dom().get_element_by_id("out").unwrap());
    assert_eq!(out, "reload:{\"page\":\"start\"}:?r=1:2");
    let pop = engine
        .dom()
        .text_content(engine.dom().get_element_by_id("pop").unwrap());
    assert_eq!(pop, "pop:{\"page\":\"start\"}:?r=1");
    let _ = engine.handle_command(UiToEngine::GoForward { tab_id: tab() });
    assert_eq!(server.requests_for("/start").len(), 4);
    assert_eq!(engine.url().query(), Some("p=2"));
    let pop = engine
        .dom()
        .text_content(engine.dom().get_element_by_id("pop").unwrap());
    assert_eq!(pop, "pop:{\"page\":\"two\"}:?p=2");
}

#[test]
fn js_form_collection_validation_submit_reset_and_dialog_escape() {
    let html = r#"<!doctype html><title>Forms</title><style>html,body{margin:0}</style><body>
<form id="f" action="/submitted" method="get">
  <input id="email" name="email" type="email" required value="bad">
  <input id="num" name="num" type="number" min="1" max="5" value="9">
  <input id="pat" name="pat" pattern="[A-Z]+" value="abc">
  <input id="chk" name="chk" type="checkbox" required>
  <input id="r1" name="r" type="radio" value="a"><input id="r2" name="r" type="radio" value="b">
  <select id="sel" name="sel"><option value="one">One</option><option value="two">Two</option></select>
  <textarea id="ta" name="ta">text</textarea>
  <button id="go" type="submit">Go</button><button id="rst" type="reset">Reset</button>
</form>
<form id="f2" action="/submitted" method="get"><input name="x" value="bad"></form>
<dialog id="dlg">Dialog text</dialog>
<dialog id="dlg2">Escape dialog</dialog>
<p id="out">pending</p><p id="esc">none</p>
<script>
const f = document.getElementById('f');
const f2 = document.getElementById('f2');
const email = document.getElementById('email');
const num = document.getElementById('num');
const pat = document.getElementById('pat');
const chk = document.getElementById('chk');
const r2 = document.getElementById('r2');
const sel = document.getElementById('sel');
const ta = document.getElementById('ta');
const counts = { invalid: 0, submit: 0, reset: 0, close: 0 };
email.addEventListener('invalid', function () { counts.invalid++; });
f.addEventListener('submit', function (e) { counts.submit++; e.preventDefault(); });
f.addEventListener('reset', function () { counts.reset++; });
const initial = [
  f.elements.length === f.length,
  f.elements.email === email,
  f['email'] === email,
  f.elements[0] === email,
  f.elements.namedItem('num') === num,
  email.form === f,
].join(',');
const badValidity = [
  email.validity.typeMismatch,
  num.validity.rangeOverflow,
  pat.validity.patternMismatch,
  chk.validity.valueMissing,
  f.validity.valid,
].join(',');
const checkBad = f.checkValidity();
const reportBad = f.reportValidity();
f.requestSubmit();
const afterBad = [checkBad, reportBad, counts.submit, counts.invalid > 0].join(',');
email.value = 'a@b.com';
num.value = '3';
pat.value = 'ABC';
chk.checked = true;
r2.checked = true;
sel.value = 'two';
ta.value = 'changed';
const valid = f.checkValidity();
f.requestSubmit();
const afterGood = [valid, counts.submit, email.validity.valid, f.validity.valid].join(',');
f.reset();
const afterReset = [
  counts.reset, email.value, num.value, pat.value, chk.checked, sel.value, ta.value,
].join(',');
const dlg = document.getElementById('dlg');
dlg.addEventListener('close', function () { counts.close++; });
dlg.showModal();
const modalOpen = dlg.hasAttribute('open');
dlg.close('ok');
const closeValue = dlg.returnValue;
dlg.show();
const showOpen = dlg.hasAttribute('open');
dlg.close('');
const dlg2 = document.getElementById('dlg2');
dlg2.addEventListener('close', function () {
  document.getElementById('esc').textContent = 'escaped:' + dlg2.returnValue + ':' + dlg2.hasAttribute('open');
});
dlg2.showModal();
setTimeout(function () {
  document.getElementById('out').textContent = [
    initial, badValidity, afterBad, afterGood, afterReset,
    modalOpen, closeValue, showOpen, counts.close,
  ].join('|');
}, 0);
setTimeout(function () { f2.submit(); }, 100);
</script></body>"#;
    let server = TestServer::start(move |request| match request.path() {
        "/form" => TestResponse::html(html.to_string()),
        "/submitted" => {
            TestResponse::html("<!doctype html><title>Submitted</title><p id='done'>submitted</p>")
        }
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let base = now_ms();
    let _ = engine.navigate(server.url("/form"), None);
    let _ = engine.tick(base.saturating_add(50));
    let out = engine
        .dom()
        .text_content(engine.dom().get_element_by_id("out").unwrap());
    assert_eq!(
        out,
        "true,true,true,true,true,true|true,true,true,true,false|false,false,0,true|true,1,true,true|1,bad,9,abc,false,one,text|true|ok|true|2"
    );

    // Escape closes the open modal dialog and fires its close event.
    let dialog2 = engine.dom().get_element_by_id("dlg2").unwrap();
    assert!(engine.dom().has_attribute(dialog2, "open"));
    let escape = engine.handle_command(UiToEngine::KeyInput {
        tab_id: tab(),
        key: KeyEvent::new("Escape", "Escape", None, Modifiers::NONE),
    });
    assert!(
        escape
            .iter()
            .any(|event| matches!(event, EngineToUi::FrameReady { .. }))
            || !engine.dom().has_attribute(dialog2, "open")
    );
    assert!(!engine.dom().has_attribute(dialog2, "open"));
    let esc = engine
        .dom()
        .text_content(engine.dom().get_element_by_id("esc").unwrap());
    assert_eq!(esc, "escaped::false");

    // form.submit() bypasses validation and submits even though x is non-empty/required-free.
    let _ = engine.tick(base.saturating_add(200));
    assert_eq!(engine.url().path(), "/submitted");
    let query = engine.url().query().unwrap_or("");
    assert!(query.contains("x=bad"), "query: {query}");
    assert!(
        server
            .requests_for("/submitted")
            .iter()
            .any(|request| request.query().contains("x=bad"))
    );
    assert!(engine.dump_dom().contains("submitted"));
}

#[test]
fn js_mouse_selection_copy_clear_and_shadow_selection() {
    let html = r#"<!doctype html><title>Selection</title><style>
html, body { margin: 0; padding: 0; }
#a, #b, #shadow { font-size: 24px; line-height: 32px; padding: 4px 8px; }
</style><body>
<div id="a">Hello world</div><div id="b">Second line</div>
<x-sel><span>Light text</span></x-sel>
<p id="sel">pending</p><p id="out">pending</p>
<script>
window.__selEvents = [];
function onSelection() {
  window.__selEvents.push(getSelection().toString());
  document.getElementById('sel').textContent =
    window.__selEvents.length + ':' + getSelection().toString();
}
document.addEventListener('selectionchange', onSelection);
document.addEventListener('keydown', function (e) {
  if (e.key === 'x') {
    getSelection().removeAllRanges();
    document.getElementById('out').textContent = 'cleared:' + getSelection().toString();
  }
});
class XSel extends HTMLElement {
  constructor() {
    super();
    const root = this.attachShadow({mode: 'open'});
    root.innerHTML = '<div id="shadow">Shadow text</div><slot></slot>';
  }
}
customElements.define('x-sel', XSel);
</script></body>"#;
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 100));
    let load_events = engine.navigate(server.url("/js"), None);
    let before_frame = last_frame(&load_events).unwrap();

    let fragment_metrics = |engine: &PageEngine, needle: &str| -> (f32, f32, f32, f32, usize) {
        let fragment = engine
            .layout()
            .text_fragments()
            .iter()
            .find(|fragment| fragment.text.contains(needle))
            .unwrap();
        (
            fragment.rect.x,
            fragment.rect.y,
            fragment.rect.width,
            fragment.rect.height,
            fragment.text.chars().count(),
        )
    };
    let (ax, ay, aw, ah, acount) = fragment_metrics(&engine, "Hello");
    let (bx, by, bw, bh, bcount) = fragment_metrics(&engine, "Second");
    let start_x = ax + aw * (6.2 / acount as f32);
    let start_y = ay + ah * 0.5;
    let end_x = bx + bw * (6.2 / bcount as f32);
    let end_y = by + bh * 0.5;
    let mut drag_events = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x: start_x,
        y: start_y,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    drag_events.extend(engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: end_x,
        y: end_y,
    }));
    drag_events.extend(engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x: end_x,
        y: end_y,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    }));
    assert!(
        drag_events
            .iter()
            .any(|event| matches!(event, EngineToUi::FrameReady { .. })),
        "selection drag should repaint"
    );
    let sel_text = engine
        .dom()
        .text_content(engine.dom().get_element_by_id("sel").unwrap());
    assert!(
        sel_text.ends_with("world\nSecond"),
        "selectionchange text: {sel_text:?}"
    );
    let after_frame = last_frame(&drag_events).unwrap();
    let px = (ax + aw * 0.8) as u32;
    let py = (ay + 1.0) as u32;
    let before_pixel = support::pixel(&before_frame, px, py);
    let after_pixel = support::pixel(&after_frame, px, py);
    assert_ne!(
        before_pixel, after_pixel,
        "selection highlight changed pixel"
    );
    assert!(
        after_pixel[2] > after_pixel[0] + 10,
        "selection pixel should be tinted blue: {after_pixel:?}"
    );

    let copy_events = engine.handle_command(UiToEngine::KeyInput {
        tab_id: tab(),
        key: KeyEvent::new("KeyC", "c", None, Modifiers::new(false, true, false, false)),
    });
    let copied = copy_events.iter().find_map(|event| match event {
        EngineToUi::CopyText(text) => Some(text.clone()),
        _ => None,
    });
    assert_eq!(copied.as_deref(), Some("world\nSecond"));

    let escape_events = engine.handle_command(UiToEngine::KeyInput {
        tab_id: tab(),
        key: KeyEvent::new("Escape", "Escape", None, Modifiers::NONE),
    });
    assert!(
        escape_events
            .iter()
            .any(|event| matches!(event, EngineToUi::FrameReady { .. }))
    );
    let sel_text = engine
        .dom()
        .text_content(engine.dom().get_element_by_id("sel").unwrap());
    assert!(
        sel_text.ends_with(':'),
        "escape clears selection: {sel_text:?}"
    );
    let copy_after_escape = engine.handle_command(UiToEngine::KeyInput {
        tab_id: tab(),
        key: KeyEvent::new("KeyC", "c", None, Modifiers::new(false, true, false, false)),
    });
    assert!(
        !copy_after_escape
            .iter()
            .any(|event| matches!(event, EngineToUi::CopyText(_)))
    );

    // Select again, then clear from JavaScript via getSelection().removeAllRanges().
    let mut drag_again = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x: start_x,
        y: start_y,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    drag_again.extend(engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: end_x,
        y: end_y,
    }));
    drag_again.extend(engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x: end_x,
        y: end_y,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    }));
    let clear_events = engine.handle_command(UiToEngine::KeyInput {
        tab_id: tab(),
        key: KeyEvent::new("KeyX", "x", None, Modifiers::NONE),
    });
    assert!(
        !clear_events
            .iter()
            .any(|event| matches!(event, EngineToUi::CopyText(_)))
    );
    let out_text = engine
        .dom()
        .text_content(engine.dom().get_element_by_id("out").unwrap());
    assert_eq!(out_text, "cleared:");
    let copy_after_js_clear = engine.handle_command(UiToEngine::KeyInput {
        tab_id: tab(),
        key: KeyEvent::new("KeyC", "c", None, Modifiers::new(false, true, false, false)),
    });
    assert!(
        !copy_after_js_clear
            .iter()
            .any(|event| matches!(event, EngineToUi::CopyText(_)))
    );

    // Select shadow-root text and verify Selection.toString() reflects it.
    let (sx, sy, sw, sh, scount) = fragment_metrics(&engine, "Shadow text");
    let shadow_events = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x: sx + 1.0,
        y: sy + sh * 0.5,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    let mut shadow_events = shadow_events;
    shadow_events.extend(engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: sx + sw - 1.0,
        y: sy + sh * 0.5,
    }));
    shadow_events.extend(engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x: sx + sw - 1.0,
        y: sy + sh * 0.5,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    }));
    let _ = shadow_events;
    let sel_text = engine
        .dom()
        .text_content(engine.dom().get_element_by_id("sel").unwrap());
    assert!(
        sel_text.ends_with("Shadow text"),
        "shadow selection text: {sel_text:?}"
    );
    let _ = scount;

    // Click clears selection; reload/navigation also clears it.
    let _ = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x: 5.0,
        y: 700.0,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    let _ = engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x: 5.0,
        y: 700.0,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    let sel_text = engine
        .dom()
        .text_content(engine.dom().get_element_by_id("sel").unwrap());
    assert!(
        sel_text.ends_with(':'),
        "click clears selection: {sel_text:?}"
    );
    let copy_after_click = engine.handle_command(UiToEngine::KeyInput {
        tab_id: tab(),
        key: KeyEvent::new("KeyC", "c", None, Modifiers::new(false, true, false, false)),
    });
    assert!(
        !copy_after_click
            .iter()
            .any(|event| matches!(event, EngineToUi::CopyText(_)))
    );

    // Select once more, then reload; the stale selection must not be copyable.
    let _ = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x: start_x,
        y: start_y,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: end_x,
        y: end_y,
    });
    let _ = engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x: end_x,
        y: end_y,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    let _ = engine.reload(false);
    let copy_after_reload = engine.handle_command(UiToEngine::KeyInput {
        tab_id: tab(),
        key: KeyEvent::new("KeyC", "c", None, Modifiers::new(false, true, false, false)),
    });
    assert!(
        !copy_after_reload
            .iter()
            .any(|event| matches!(event, EngineToUi::CopyText(_)))
    );
}

#[test]
fn js_canvas_2d_compositing_dimensions_and_to_data_url() {
    let html = r#"<!doctype html><title>Canvas</title><style>
html,body{margin:0}
canvas{display:block}
#css{width:60px;height:30px}
</style>
<canvas id="c" width="120" height="60"></canvas>
<canvas id="default"></canvas>
<canvas id="css" width="120" height="60"></canvas>
<p id="out">none</p>
<script>
const c = document.getElementById('c');
const ctx = c.getContext('2d');
ctx.translate(5, 6);
const transformed = ctx.getTransform().e === 5 && ctx.getTransform().f === 6;
ctx.resetTransform();
ctx.fillStyle = '#00ff00';
ctx.fillRect(0, 0, 10, 10);
ctx.reset();
const resetOk = ctx.fillStyle === '#000000' && ctx.getTransform().a === 1;
const src = document.createElement('canvas');
src.width = 1;
src.height = 1;
const sctx = src.getContext('2d');
sctx.fillStyle = '#00ff00';
sctx.fillRect(0, 0, 1, 1);
const patternOk = !!ctx.createPattern(src, 'repeat');
ctx.fillStyle = '#ff0000';
ctx.fillRect(0, 0, 120, 60);
const path = new Path2D('M100 50 L120 50 L120 60 Z');
const pathOk = path instanceof Path2D;
ctx.fillStyle = '#00ff00';
ctx.fill(path);
const url = c.toDataURL('image/png');
document.getElementById('out').textContent =
  c.width + 'x' + c.height + '|' + url.slice(0, 22) + '|' + (url.indexOf('iVBOR') > 0) + '|' +
  transformed + '|' + resetOk + '|' + patternOk + '|' + pathOk + '|' +
  (document.getElementById('default').width + 'x' + document.getElementById('default').height);
c.toBlob(function (blob) {
  document.getElementById('out').textContent += '|' + blob.type + ':' + (blob.size > 0);
});
setTimeout(function () {
  c.width = 80;
  c.height = 40;
  ctx.fillStyle = '#0000ff';
  ctx.fillRect(0, 0, 80, 40);
}, 10);
</script>"#;
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let events = engine.navigate(server.url("/js"), None);
    assert!(
        engine.dump_dom()            .contains("id=\"out\">120x60|data:image/png;base64,|true|true|true|true|true|300x150|image/png:true<"),
        "{}",
        engine.dump_dom()
    );
    let frame = last_frame(&events).unwrap();
    let c_node = engine.dom().get_element_by_id("c").unwrap();
    let rect = engine.layout().node_rect(c_node).unwrap();
    assert!((rect.width - 120.0).abs() < 0.5, "{rect:?}");
    assert!((rect.height - 60.0).abs() < 0.5, "{rect:?}");
    let red = support::pixel(&frame, rect.x as u32 + 10, rect.y as u32 + 10);
    assert_eq!(red, [255, 0, 0, 255], "canvas pixel {red:?}");
    let green = support::pixel(&frame, rect.x as u32 + 115, rect.y as u32 + 55);
    assert_eq!(green, [0, 255, 0, 255], "path canvas pixel {green:?}");
    let default_node = engine.dom().get_element_by_id("default").unwrap();
    let default_rect = engine.layout().node_rect(default_node).unwrap();
    assert!((default_rect.width - 300.0).abs() < 0.5, "{default_rect:?}");
    assert!(
        (default_rect.height - 150.0).abs() < 0.5,
        "{default_rect:?}"
    );
    let css_node = engine.dom().get_element_by_id("css").unwrap();
    let css_rect = engine.layout().node_rect(css_node).unwrap();
    assert!((css_rect.width - 60.0).abs() < 0.5, "{css_rect:?}");
    assert!((css_rect.height - 30.0).abs() < 0.5, "{css_rect:?}");
    let refreshed = engine.tick(now_ms().saturating_add(1000));
    let frame = last_frame(&refreshed).expect("canvas redraw frame");
    let rect = engine.layout().node_rect(c_node).unwrap();
    assert!((rect.width - 80.0).abs() < 0.5, "{rect:?}");
    assert!((rect.height - 40.0).abs() < 0.5, "{rect:?}");
    let blue = support::pixel(&frame, rect.x as u32 + 10, rect.y as u32 + 10);
    assert_eq!(blue, [0, 0, 255, 255], "redrawn canvas pixel {blue:?}");
}

#[test]
fn js_element_scroll_top_and_window_scroll_preserve_tiles() {
    let html = r#"<!doctype html><title>JsScrollTiles</title><style>
html,body{margin:0;padding:0;background:#fff}
#spacer{height:220px}
#scroller{width:160px;height:90px;overflow:auto;background:#fff}
#content{height:600px;background:#ddeeff}
#tall{height:1600px;background:#fff}
</style><body><div id="spacer"></div><div id="scroller"><div id="content"></div></div>
<div id="tall"></div>
<script type="module">
setTimeout(function () { document.getElementById('scroller').scrollTop = 80; }, 10);
setTimeout(function () { scrollTo(0, 260); }, 500);
</script></body>"#;
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let load = engine.navigate(server.url("/js"), None);
    assert!(last_frame(&load).is_some());
    let scroller = engine.dom().get_element_by_id("scroller").unwrap();

    // Populate the tile cache at a non-zero page scroll.
    let scrolled = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 200.0,
    });
    assert!(last_frame(&scrolled).is_some());
    let before = engine.scroll_tile_stats();
    assert!(
        before.tile_frames > 0,
        "page scroll should use tiles: {before:?}"
    );

    let base = now_ms();
    let _ = engine.tick(base.saturating_add(50));
    assert_eq!(engine.inner_scroll(scroller).y, 80.0);

    // Paint after the JS scrollTop change: tiles outside the scroller stay cached.
    let events = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1.0,
    });
    let frame = last_frame(&events).expect("scroll frame after JS scrollTop");
    assert_eq!(engine.scroll().y, 201.0);
    assert_eq!(engine.inner_scroll(scroller).y, 80.0);
    let reference = full_render(&engine);
    assert_eq!(
        frame.pixels, reference.pixels,
        "frame after JS scrollTop must match full render"
    );
    let after_top = engine.scroll_tile_stats();
    assert_eq!(after_top.fallback_frames, before.fallback_frames);
    assert!(after_top.tile_hits > before.tile_hits);
    let rendered = after_top.tiles_rendered - before.tiles_rendered;
    assert!(
        (1..=3).contains(&rendered),
        "JS scrollTop should only re-render scroller tiles, got {rendered}"
    );

    // Window scrollTo changes only the page scroll; all visible tiles hit.
    let before_scroll_to = engine.scroll_tile_stats();
    let events = engine.tick(base.saturating_add(2_000));
    let frame = last_frame(&events).expect("scrollTo frame");
    assert_eq!(engine.scroll().y, 260.0);
    assert_eq!(engine.inner_scroll(scroller).y, 80.0);
    let reference = full_render(&engine);
    assert_eq!(
        frame.pixels, reference.pixels,
        "frame after JS scrollTo must match full render"
    );
    let after_scroll_to = engine.scroll_tile_stats();
    assert_eq!(
        after_scroll_to.fallback_frames,
        before_scroll_to.fallback_frames
    );
    assert!(after_scroll_to.tile_hits > before_scroll_to.tile_hits);
    assert_eq!(
        after_scroll_to.tiles_rendered, before_scroll_to.tiles_rendered,
        "window scrollTo should reuse cached tiles: {after_scroll_to:?}"
    );
}

#[test]
fn js_child_local_element_scroll_preserves_unaffected_tiles_and_scrollbar_cache() {
    let server = TestServer::start(|request| match request.path() {
        "/" => TestResponse::html(
            "<!doctype html><title>ChildLocalScroll</title><style>\
             html,body{margin:0;padding:0;background:#fff}\
             #spacer{height:160px}\
             iframe{display:block;width:260px;height:170px;border:0}\
             #tall{height:1800px;background:#fff}</style>\
             <div id=\"spacer\"></div><iframe name=\"child\" src=\"/child\"></iframe>\
             <div id=\"tall\"></div>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><title>Child</title><style>\
             html,body{margin:0;padding:0;background:#fff}\
             #scroller{width:200px;height:90px;overflow:auto;background:#fff}\
             #content{height:500px;background:#ddeeff}</style>\
             <div id=\"scroller\"><div id=\"content\"></div></div>\
             <script type=\"module\">\
             setTimeout(function(){ document.getElementById('scroller').scrollTop = 120; }, 10);\
             </script>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let load = engine.navigate(server.url("/"), None);
    assert!(last_frame(&load).is_some());
    let child_id = engine
        .frames()
        .document_order()
        .into_iter()
        .find(|id| engine.frame_document(*id).unwrap().name == "child")
        .expect("child frame");
    let scroller = engine
        .frame_document(child_id)
        .unwrap()
        .dom
        .get_element_by_id("scroller")
        .unwrap();

    // Populate the root tile cache at a non-zero page scroll.
    let scrolled = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 120.0,
    });
    assert!(last_frame(&scrolled).is_some());
    let before = engine.scroll_tile_stats();
    assert!(
        before.tile_frames > 0,
        "page scroll should use tiles: {before:?}"
    );
    let epoch_before = engine.layout().layout_epoch();

    let base = now_ms();
    let tick = engine.tick(base.saturating_add(50));
    let frame = last_frame(&tick).expect("child local JS scroll frame");
    let offset = engine
        .frame_document(child_id)
        .unwrap()
        .inner_scroll
        .get(&scroller)
        .copied()
        .unwrap_or(browser_common::Point::ZERO)
        .y;
    assert_eq!(offset, 120.0);
    assert_eq!(
        engine.layout().layout_epoch(),
        epoch_before,
        "child local element scroll must not relayout root"
    );
    assert_eq!(
        frame.pixels,
        full_render(&engine).pixels,
        "child local scroll frame must match full render"
    );
    let after = engine.scroll_tile_stats();
    assert_eq!(
        after.tiles_seeded, before.tiles_seeded,
        "partial child scroll must not seed tiles"
    );
    assert_eq!(after.fallback_frames, before.fallback_frames);
    let rendered = after.tiles_rendered - before.tiles_rendered;
    assert!(
        (1..=8).contains(&rendered),
        "child local scroll should only re-render child frame tiles, got {rendered}"
    );

    // Unaffected root tiles remain cached for the next scroll.
    let events = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1.0,
    });
    let scroll_frame = last_frame(&events).expect("root scroll after child JS scroll");
    assert_eq!(scroll_frame.pixels, full_render(&engine).pixels);
    let after_scroll = engine.scroll_tile_stats();
    assert!(
        after_scroll.tile_hits > after.tile_hits,
        "child local JS scroll must preserve unaffected root tiles: after {after:?} scroll {after_scroll:?}"
    );

    // Scrollbar hit cache must reflect the child's new inner offset: the
    // moved thumb center must start a drag.
    let owner = engine.frame_document(child_id).unwrap().owner_node.unwrap();
    let doc = engine.frame_document(child_id).unwrap();
    let geometry = doc
        .layout
        .scrollbar_snapshot(doc.scroll)
        .scrollbars
        .into_iter()
        .find(|geometry| {
            geometry.owner == ScrollbarOwner::Container(scroller)
                && geometry.axis == ScrollbarAxis::Vertical
        })
        .expect("child inner scrollbar");
    let frame_rect = engine.layout().frame_content_rect(owner).unwrap();
    let zoom = engine.zoom();
    let page_scroll = engine.scroll();
    let thumb_x = (frame_rect.x + geometry.thumb.x - page_scroll.x) * zoom;
    let thumb_y = (frame_rect.y + geometry.thumb.y - page_scroll.y) * zoom;
    let cx = thumb_x + geometry.thumb.width * zoom / 2.0;
    let cy = thumb_y + geometry.thumb.height * zoom / 2.0;
    let _ = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x: cx,
        y: cy,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    let drag = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: cx,
        y: cy + 10.0,
    });
    assert!(last_frame(&drag).is_some());
    let new_offset = engine
        .frame_document(child_id)
        .unwrap()
        .inner_scroll
        .get(&scroller)
        .copied()
        .unwrap_or(browser_common::Point::ZERO)
        .y;
    assert!(
        new_offset > offset,
        "child scrollbar cache should be fresh after JS scroll: {offset} -> {new_offset}"
    );
    let _ = engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x: cx,
        y: cy + 10.0,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
}

#[test]
fn js_child_local_scroll_under_root_transform_preserves_unaffected_tiles() {
    let server = TestServer::start(|request| match request.path() {
        "/" => TestResponse::html(
            "<!doctype html><title>ChildLocalScrollTransform</title><style>\
             html,body{margin:0;padding:0;background:#fff}\
             body{transform:translate(6px,4px)}\
             #wrap{width:300px;transform:translate(15px,10px) rotate(3deg)}\
             iframe{display:block;width:260px;height:170px;border:0;\
                    transform:translate(4px,2px)}\
             #tall{height:1800px;background:#fff}</style>\
             <div id=\"wrap\"><iframe name=\"child\" src=\"/child\"></iframe></div>\
             <div id=\"tall\"></div>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><title>Child</title><style>\
             html,body{margin:0;padding:0;background:#fff}\
             #scroller{width:200px;height:90px;overflow:auto;background:#fff}\
             #content{height:500px;background:#ddeeff}</style>\
             <div id=\"scroller\"><div id=\"content\"></div></div>\
             <script type=\"module\">\
             setTimeout(function(){ document.getElementById('scroller').scrollTop = 120; }, 10);\
             </script>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let load = engine.navigate(server.url("/"), None);
    assert!(last_frame(&load).is_some());
    let child_id = engine
        .frames()
        .document_order()
        .into_iter()
        .find(|id| engine.frame_document(*id).unwrap().name == "child")
        .expect("child frame");
    let scroller = engine
        .frame_document(child_id)
        .unwrap()
        .dom
        .get_element_by_id("scroller")
        .unwrap();

    // Populate root tiles at a non-zero page scroll, then scroll back up so
    // offscreen tiles exist outside the transformed child frame.
    let down = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 900.0,
    });
    assert!(last_frame(&down).is_some());
    let up = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: -900.0,
    });
    assert!(last_frame(&up).is_some());
    let before = engine.scroll_tile_stats();
    let epoch_before = engine.layout().layout_epoch();

    let base = now_ms();
    let tick = engine.tick(base.saturating_add(50));
    let frame = last_frame(&tick).expect("transformed child local JS scroll frame");
    let offset = engine
        .frame_document(child_id)
        .unwrap()
        .inner_scroll
        .get(&scroller)
        .copied()
        .unwrap_or(browser_common::Point::ZERO)
        .y;
    assert_eq!(offset, 120.0);
    assert_eq!(
        engine.layout().layout_epoch(),
        epoch_before,
        "child local element scroll must not relayout root"
    );
    assert_eq!(
        frame.pixels,
        full_render(&engine).pixels,
        "transformed child local scroll frame must match full render"
    );
    let after = engine.scroll_tile_stats();
    assert_eq!(
        after.tiles_seeded, before.tiles_seeded,
        "partial child scroll must not seed tiles"
    );
    assert_eq!(after.fallback_frames, before.fallback_frames);
    let rendered = after.tiles_rendered - before.tiles_rendered;
    assert!(
        (1..=10).contains(&rendered),
        "transformed child local scroll should only re-render child frame tiles, got {rendered}: {after:?}"
    );

    // Unaffected root tiles outside the transformed frame remain cached.
    let events = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 900.0,
    });
    let scroll_frame = last_frame(&events).expect("root scroll after transformed child JS scroll");
    assert_eq!(scroll_frame.pixels, full_render(&engine).pixels);
    let after_scroll = engine.scroll_tile_stats();
    assert!(
        after_scroll.tile_hits > after.tile_hits,
        "transformed child JS scroll must preserve unaffected root tiles: after {after:?} scroll {after_scroll:?}"
    );
    assert!(
        after_scroll.tiles_rendered - after.tiles_rendered <= 8,
        "transformed child JS scroll should not re-render offscreen root tiles"
    );
}

#[test]
fn js_child_dom_mutation_preserves_root_tiles_and_parity() {
    let server = TestServer::start(|request| match request.path() {
        "/" => TestResponse::html(
            "<!doctype html><title>ChildDomMutation</title><style>\
             html,body{margin:0;padding:0;background:#fff}\
             iframe{display:block;width:280px;height:140px;border:0}\
             #tall{height:2200px;background:#fff}</style>\
             <iframe name=\"child\" src=\"/child\"></iframe><div id=\"tall\"></div>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><title>Child</title><style>\
             html,body{margin:0;padding:0;background:#fff}\
             #box{width:80px;height:40px;background:#00ff00}\
             #box.changed{width:120px;height:60px}</style>\
             <body><div id=\"box\"></div><div style=\"height:800px\"></div>\
             <script type=\"module\">\
             setTimeout(function(){ document.getElementById('box').style.backgroundColor = '#ff0000'; }, 10);\
             setTimeout(function(){ document.getElementById('box').className = 'changed'; }, 500);\
             setTimeout(function(){ document.getElementById('box').style.backgroundColor = ''; document.querySelector('style').textContent = 'html,body{margin:0;padding:0;background:#fff}#box{width:120px;height:60px;background:#0000ff}'; }, 1000);\
             </script></body>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let load = engine.navigate(server.url("/"), None);
    assert!(last_frame(&load).is_some());
    let child_id = engine
        .frames()
        .document_order()
        .into_iter()
        .find(|id| engine.frame_document(*id).unwrap().name == "child")
        .expect("child frame");
    let box_node = engine
        .frame_document(child_id)
        .unwrap()
        .dom
        .get_element_by_id("box")
        .unwrap();

    // Populate offscreen root tiles.
    let down = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    assert!(last_frame(&down).is_some());
    let up = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: -1200.0,
    });
    assert!(last_frame(&up).is_some());
    let before = engine.scroll_tile_stats();
    let root_epoch = engine.layout().layout_epoch();
    let child_epoch = engine
        .frame_document(child_id)
        .unwrap()
        .layout
        .layout_epoch();
    let base = now_ms();

    // Paint-only child style mutation.
    let style_tick = engine.tick(base.saturating_add(50));
    let frame = last_frame(&style_tick).expect("child style mutation frame");
    assert_eq!(engine.layout().layout_epoch(), root_epoch);
    assert_ne!(
        engine
            .frame_document(child_id)
            .unwrap()
            .layout
            .layout_epoch(),
        child_epoch
    );
    assert_eq!(support::pixel(&frame, 20, 20), [255, 0, 0, 255]);
    assert_eq!(
        frame.pixels,
        full_render(&engine).pixels,
        "child style mutation frame must match full render"
    );
    let after_style = engine.scroll_tile_stats();
    assert_eq!(after_style.tiles_seeded, before.tiles_seeded);
    assert_eq!(after_style.fallback_frames, before.fallback_frames);
    let rendered = after_style.tiles_rendered - before.tiles_rendered;
    assert!(
        (1..=4).contains(&rendered),
        "child style mutation should only re-render the child viewport tiles, got {rendered}"
    );

    // Layout-affecting child class mutation.
    let class_tick = engine.tick(base.saturating_add(600));
    let frame = last_frame(&class_tick).expect("child class mutation frame");
    assert_eq!(engine.layout().layout_epoch(), root_epoch);
    let rect = engine
        .frame_document(child_id)
        .unwrap()
        .layout
        .node_rect(box_node)
        .unwrap();
    assert!((rect.width - 120.0).abs() < 0.5, "{rect:?}");
    assert!((rect.height - 60.0).abs() < 0.5, "{rect:?}");
    assert_eq!(support::pixel(&frame, 20, 20), [255, 0, 0, 255]);
    assert_eq!(
        frame.pixels,
        full_render(&engine).pixels,
        "child class mutation frame must match full render"
    );
    let after_class = engine.scroll_tile_stats();
    assert_eq!(after_class.tiles_seeded, before.tiles_seeded);
    assert_eq!(after_class.fallback_frames, before.fallback_frames);
    let rendered = after_class.tiles_rendered - after_style.tiles_rendered;
    assert!(
        (1..=4).contains(&rendered),
        "child class mutation should only re-render the child viewport tiles, got {rendered}"
    );

    // Child <style> text mutation must rebuild cached child stylesheets.
    let sheet_tick = engine.tick(base.saturating_add(1100));
    let frame = last_frame(&sheet_tick).expect("child style sheet mutation frame");
    assert_eq!(engine.layout().layout_epoch(), root_epoch);
    let child_doc = engine.frame_document(child_id).unwrap();
    let style_node = child_doc
        .dom
        .descendants(NodeId::ROOT)
        .into_iter()
        .find(|node| {
            child_doc
                .dom
                .tag_name(*node)
                .is_some_and(|tag| tag.eq_ignore_ascii_case("style"))
        })
        .expect("child style element");
    assert!(
        child_doc.dom.text_content(style_node).contains("0000ff"),
        "child style text: {}",
        child_doc.dom.text_content(style_node)
    );
    assert_eq!(
        child_doc
            .styles
            .get(box_node)
            .map(|style| style.background_color()),
        Some(browser_common::Color::rgb(0, 0, 255))
    );
    assert_eq!(support::pixel(&frame, 20, 20), [0, 0, 255, 255]);
    assert_eq!(
        frame.pixels,
        full_render(&engine).pixels,
        "child style sheet mutation frame must match full render"
    );
    let after_sheet = engine.scroll_tile_stats();
    assert_eq!(after_sheet.tiles_seeded, before.tiles_seeded);
    assert_eq!(after_sheet.fallback_frames, before.fallback_frames);
    let rendered = after_sheet.tiles_rendered - after_class.tiles_rendered;
    assert!(
        (1..=4).contains(&rendered),
        "child style sheet mutation should only re-render the child viewport tiles, got {rendered}"
    );

    // Offscreen root tiles outside the child frame stay cached.
    let down_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    let frame = last_frame(&down_again).expect("scroll after child DOM mutations");
    assert_eq!(
        frame.pixels,
        full_render(&engine).pixels,
        "scroll after child DOM mutations must match full render"
    );
    let after_scroll = engine.scroll_tile_stats();
    assert!(
        after_scroll.tile_hits > after_sheet.tile_hits,
        "child DOM mutations must preserve offscreen root tiles: {after_sheet:?} -> {after_scroll:?}"
    );
    let rendered = after_scroll.tiles_rendered - after_sheet.tiles_rendered;
    assert!(
        rendered <= 8,
        "child DOM mutations should not re-render offscreen root tiles, got {rendered}"
    );
}

#[test]
fn js_root_script_child_dom_mutation_preserves_root_tiles_and_parity() {
    let server = TestServer::start(|request| match request.path() {
        "/" => TestResponse::html(
            "<!doctype html><title>RootChildDomMutation</title><style>\
             html,body{margin:0;padding:0;background:#fff}\
             iframe{display:block;width:280px;height:140px;border:0}\
             #tall{height:2200px;background:#fff}</style>\
             <iframe id=\"f\" name=\"child\" src=\"/child\"></iframe><div id=\"tall\"></div>\
             <script type=\"module\">\
             setTimeout(function(){\
               var c = document.getElementById('f').contentDocument;\
               if (c) { c.getElementById('box').style.backgroundColor = '#ff0000'; }\
             }, 10);\
             </script>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><title>Child</title><style>\
             html,body{margin:0;padding:0;background:#fff}\
             #box{width:80px;height:40px;background:#00ff00}</style>\
             <body><div id=\"box\"></div><div style=\"height:800px\"></div></body>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let load = engine.navigate(server.url("/"), None);
    assert!(last_frame(&load).is_some());
    let child_id = engine
        .frames()
        .document_order()
        .into_iter()
        .find(|id| engine.frame_document(*id).unwrap().name == "child")
        .expect("child frame");

    let down = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    assert!(last_frame(&down).is_some());
    let up = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: -1200.0,
    });
    assert!(last_frame(&up).is_some());
    let before = engine.scroll_tile_stats();

    let events = engine.tick(now_ms().saturating_add(50));
    let frame = last_frame(&events).expect("root script child mutation frame");
    let box_node = engine
        .frame_document(child_id)
        .unwrap()
        .dom
        .get_element_by_id("box")
        .unwrap();
    assert_eq!(
        engine
            .frame_document(child_id)
            .unwrap()
            .styles
            .get(box_node)
            .map(|style| style.background_color()),
        Some(browser_common::Color::rgb(255, 0, 0))
    );
    assert_eq!(support::pixel(&frame, 20, 20), [255, 0, 0, 255]);
    assert_eq!(
        frame.pixels,
        full_render(&engine).pixels,
        "root script child mutation frame must match full render"
    );
    let after = engine.scroll_tile_stats();
    assert_eq!(after.tiles_seeded, before.tiles_seeded);
    assert_eq!(after.fallback_frames, before.fallback_frames);
    let rendered = after.tiles_rendered - before.tiles_rendered;
    assert!(
        (1..=4).contains(&rendered),
        "root script child mutation should only re-render the child viewport tiles, got {rendered}"
    );

    let down_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    let frame = last_frame(&down_again).expect("scroll after root script child mutation");
    assert_eq!(
        frame.pixels,
        full_render(&engine).pixels,
        "scroll after root script child mutation must match full render"
    );
    let after_scroll = engine.scroll_tile_stats();
    assert!(
        after_scroll.tile_hits > after.tile_hits,
        "root script child mutation must preserve offscreen root tiles: {after:?} -> {after_scroll:?}"
    );
    let rendered = after_scroll.tiles_rendered - after.tiles_rendered;
    assert!(
        rendered <= 8,
        "root script child mutation should not re-render offscreen root tiles, got {rendered}"
    );
}

#[test]
fn js_root_focus_change_preserves_root_tiles_and_parity() {
    let html = r#"<!doctype html><title>JsFocusTiles</title><style>
html,body{margin:0;padding:0;background:#fff}
#x{position:absolute;left:20px;top:20px;width:100px;height:60px;background:#00ff00}
#x:focus{background:#ff0000}
#tall{position:absolute;left:0;top:300px;width:1024px;height:2400px;background:#eeeeee}
</style><body><div id="x" tabindex="0"></div><div id="tall"></div>
<script>setTimeout(function () { document.getElementById('x').focus(); }, 10);</script></body>"#;
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let load = engine.navigate(server.url("/js"), None);
    assert!(last_frame(&load).is_some());

    let down = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    assert!(last_frame(&down).is_some());
    let up = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: -1200.0,
    });
    assert!(last_frame(&up).is_some());
    let before = engine.scroll_tile_stats();
    let epoch = engine.layout().layout_epoch();

    let events = engine.tick(now_ms().saturating_add(50));
    let frame = last_frame(&events).expect("JS focus frame");
    let x = engine.dom().get_element_by_id("x").unwrap();
    assert!(engine.dom().flags(x).unwrap().focused());
    assert_eq!(
        engine.layout().layout_epoch(),
        epoch,
        "paint-only JS :focus must not relayout"
    );
    assert_eq!(
        frame.pixels,
        full_render(&engine).pixels,
        "JS focus frame must match full render"
    );
    let after_focus = engine.scroll_tile_stats();
    assert_eq!(after_focus.tiles_seeded, before.tiles_seeded);
    let rendered = after_focus.tiles_rendered - before.tiles_rendered;
    assert!(
        rendered <= 2,
        "JS focus should only re-render the focus box tile, got {rendered}"
    );

    let down_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    let down_frame = last_frame(&down_again).expect("scroll after JS focus");
    assert_eq!(
        down_frame.pixels,
        full_render(&engine).pixels,
        "scroll after JS focus must match full render"
    );
    let after_down = engine.scroll_tile_stats();
    assert!(
        after_down.tile_hits > after_focus.tile_hits,
        "JS focus must preserve offscreen tiles: {after_focus:?} -> {after_down:?}"
    );
}

#[test]
fn js_root_dom_mutation_preserves_tiles_and_matches_full_render() {
    let html = r#"<!doctype html><title>JsMutationTiles</title><style>
html,body{margin:0;padding:0;background:#fff}
#x{position:absolute;left:20px;top:20px;width:100px;height:60px;background:#00ff00}
#x.changed{width:140px;height:80px}
#tall{position:absolute;left:0;top:300px;width:1024px;height:2400px;background:#eeeeee}
</style><body><div id="x">A</div><div id="tall"></div>
<script type="module">
setTimeout(function () { document.getElementById('x').style.backgroundColor = '#ff0000'; }, 10);
setTimeout(function () { document.getElementById('x').className = 'changed'; }, 500);
setTimeout(function () { document.getElementById('x').textContent = 'M'; }, 1000);
</script></body>"#;
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let load = engine.navigate(server.url("/js"), None);
    assert!(last_frame(&load).is_some());

    // Populate offscreen tiles before the mutations.
    let down = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    assert!(last_frame(&down).is_some());
    let up = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: -1200.0,
    });
    assert!(last_frame(&up).is_some());
    let base = now_ms();
    let before = engine.scroll_tile_stats();

    // Style (paint-only) mutation.
    let style_tick = engine.tick(base.saturating_add(50));
    let frame = last_frame(&style_tick).expect("JS style mutation frame");
    let x = engine.dom().get_element_by_id("x").unwrap();
    let rect = engine.layout().node_rect(x).unwrap();
    assert!((rect.width - 100.0).abs() < 0.5, "{rect:?}");
    assert_eq!(support::pixel(&frame, 70, 50), [255, 0, 0, 255]);
    assert_eq!(
        frame.pixels,
        full_render(&engine).pixels,
        "style mutation frame must match full render"
    );
    let after_style = engine.scroll_tile_stats();
    assert_eq!(after_style.tiles_seeded, before.tiles_seeded);
    assert_eq!(after_style.fallback_frames, before.fallback_frames);
    let rendered = after_style.tiles_rendered - before.tiles_rendered;
    assert!(
        (1..=2).contains(&rendered),
        "style mutation should only re-render the changed tile, got {rendered}"
    );

    // Class (layout-affecting) mutation.
    let class_tick = engine.tick(base.saturating_add(600));
    let frame = last_frame(&class_tick).expect("JS class mutation frame");
    let rect = engine.layout().node_rect(x).unwrap();
    assert!((rect.width - 140.0).abs() < 0.5, "{rect:?}");
    assert!((rect.height - 80.0).abs() < 0.5, "{rect:?}");
    assert_eq!(support::pixel(&frame, 70, 50), [255, 0, 0, 255]);
    assert_eq!(
        frame.pixels,
        full_render(&engine).pixels,
        "class mutation frame must match full render"
    );
    let after_class = engine.scroll_tile_stats();
    assert_eq!(after_class.tiles_seeded, before.tiles_seeded);
    assert_eq!(after_class.fallback_frames, before.fallback_frames);
    let rendered = after_class.tiles_rendered - after_style.tiles_rendered;
    assert!(
        (1..=2).contains(&rendered),
        "class mutation should only re-render the changed tile, got {rendered}"
    );

    // Text mutation.
    let text_tick = engine.tick(base.saturating_add(1100));
    let frame = last_frame(&text_tick).expect("JS text mutation frame");
    assert!(layout_text(&engine).contains('M'));
    assert_eq!(
        frame.pixels,
        full_render(&engine).pixels,
        "text mutation frame must match full render"
    );
    let after_text = engine.scroll_tile_stats();
    assert_eq!(after_text.tiles_seeded, before.tiles_seeded);
    assert_eq!(after_text.fallback_frames, before.fallback_frames);
    let rendered = after_text.tiles_rendered - after_class.tiles_rendered;
    assert!(
        (1..=2).contains(&rendered),
        "text mutation should only re-render the changed tile, got {rendered}"
    );

    // Offscreen tiles survive all three mutations.
    let down_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    let frame = last_frame(&down_again).expect("scroll after JS mutations");
    assert_eq!(
        frame.pixels,
        full_render(&engine).pixels,
        "scroll after JS mutations must match full render"
    );
    let after_scroll = engine.scroll_tile_stats();
    assert!(
        after_scroll.tile_hits > after_text.tile_hits,
        "JS DOM mutations must preserve offscreen tiles: {after_text:?} -> {after_scroll:?}"
    );
    let rendered = after_scroll.tiles_rendered - after_text.tiles_rendered;
    assert!(
        rendered <= 4,
        "JS DOM mutations should not re-render offscreen tiles, got {rendered}"
    );
}

#[test]
fn js_root_style_sheet_mutation_preserves_tiles_and_matches_full_render() {
    let html = r#"<!doctype html><title>JsStyleSheetTiles</title><style id="s">
html,body{margin:0;padding:0;background:#fff}
#y{position:absolute;left:20px;top:20px;width:50px;height:30px;background:#00ff00}
#tall{position:absolute;left:0;top:300px;width:1024px;height:2400px;background:#eeeeee}
</style><body><div id="y"></div><div id="tall"></div>
<script type="module">
setTimeout(function () {
  document.getElementById('s').textContent =
    'html,body{margin:0;padding:0;background:#fff}' +
    '#y{position:absolute;left:20px;top:20px;width:50px;height:30px;background:#0000ff}' +
    '#tall{position:absolute;left:0;top:300px;width:1024px;height:2400px;background:#eeeeee}';
}, 10);
</script></body>"#;
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let load = engine.navigate(server.url("/js"), None);
    assert!(last_frame(&load).is_some());
    let down = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    assert!(last_frame(&down).is_some());
    let up = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: -1200.0,
    });
    assert!(last_frame(&up).is_some());
    let before = engine.scroll_tile_stats();

    let events = engine.tick(now_ms().saturating_add(50));
    let frame = last_frame(&events).expect("style sheet mutation frame");
    assert_eq!(support::pixel(&frame, 30, 30), [0, 0, 255, 255]);
    assert_eq!(
        frame.pixels,
        full_render(&engine).pixels,
        "style sheet mutation frame must match full render"
    );
    let after = engine.scroll_tile_stats();
    assert_eq!(after.tiles_seeded, before.tiles_seeded);
    assert_eq!(after.fallback_frames, before.fallback_frames);
    let rendered = after.tiles_rendered - before.tiles_rendered;
    assert!(
        (1..=2).contains(&rendered),
        "style sheet mutation should only re-render the changed tile, got {rendered}"
    );

    let down_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    let frame = last_frame(&down_again).expect("scroll after style sheet mutation");
    assert_eq!(
        frame.pixels,
        full_render(&engine).pixels,
        "scroll after style sheet mutation must match full render"
    );
    let after_scroll = engine.scroll_tile_stats();
    assert!(
        after_scroll.tile_hits > after.tile_hits,
        "style sheet mutation must preserve offscreen tiles: {after:?} -> {after_scroll:?}"
    );
    let rendered = after_scroll.tiles_rendered - after.tiles_rendered;
    assert!(
        rendered <= 4,
        "style sheet mutation should not re-render offscreen tiles, got {rendered}"
    );
}

#[test]
fn js_structural_dom_mutation_falls_back_full_and_matches_render() {
    let html = r#"<!doctype html><title>JsStructuralFallback</title><style>
html,body{margin:0;padding:0;background:#fff}
#x{height:60px;background:#00ff00}
#tall{height:2400px;background:#eeeeee}
</style><body><div id="x"></div><div id="tall"></div>
<script type="module">
setTimeout(function () {
  var d = document.createElement('div');
  d.id = 'added';
  d.style.cssText = 'height:40px;background:#0000ff';
  document.body.insertBefore(d, document.body.firstChild);
}, 10);
</script></body>"#;
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let load = engine.navigate(server.url("/js"), None);
    assert!(last_frame(&load).is_some());
    let before = engine.scroll_tile_stats();

    let events = engine.tick(now_ms().saturating_add(50));
    let frame = last_frame(&events).expect("structural mutation frame");
    let added = engine.dom().get_element_by_id("added").unwrap();
    let rect = engine.layout().node_rect(added).unwrap();
    assert!((rect.y - 0.0).abs() < 0.5, "{rect:?}");
    assert_eq!(support::pixel(&frame, 10, 10), [0, 0, 255, 255]);
    assert_eq!(
        frame.pixels,
        full_render(&engine).pixels,
        "structural mutation frame must match full render"
    );
    let after = engine.scroll_tile_stats();
    assert_eq!(
        after.tiles_seeded, before.tiles_seeded,
        "full fallback repaint must not seed tiles"
    );

    // Structural fallback resets the tile cache: the next scroll must render
    // every visible tile from scratch.
    let scrolled = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 200.0,
    });
    let scroll_frame = last_frame(&scrolled).expect("scroll after structural mutation");
    assert_eq!(
        scroll_frame.pixels,
        full_render(&engine).pixels,
        "scroll after structural mutation must match full render"
    );
    let after_scroll = engine.scroll_tile_stats();
    let rendered = after_scroll.tiles_rendered - after.tiles_rendered;
    assert!(
        rendered >= 24,
        "structural fallback must reset cached tiles; rendered {rendered} tiles"
    );
}

#[test]
fn js_empty_form_reset_click_emits_frame_with_unchanged_generation() {
    let html = r#"<!doctype html><title>EmptyReset</title><style>
html,body{margin:0;padding:0;background:#fff}
#reset{display:block;width:100px;height:40px}
#tall{height:1600px;background:#eeeeee}
</style><body><form id="f"><button id="reset" type="reset">Reset</button></form>
<div id="tall"></div></body>"#;
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    assert!(last_frame(&engine.navigate(server.url("/js"), None)).is_some());
    let reset = engine.dom().get_element_by_id("reset").unwrap();
    // First click focuses the button (bumping the DOM generation).
    let first = click_node(&mut engine, reset);
    assert!(last_frame(&first).is_some());
    let generation_before = engine.dom().generation();
    // Second click has no focus or form-state mutation; the helper is reached
    // with equal generations and must still emit a frame like the old path.
    let second = click_node(&mut engine, reset);
    let frame = last_frame(&second).expect("empty reset click frame");
    assert_eq!(
        engine.dom().generation(),
        generation_before,
        "empty form reset should not bump the DOM generation"
    );
    assert_eq!(
        frame.pixels,
        full_render(&engine).pixels,
        "empty reset click frame must match full render"
    );
}

#[test]
fn js_observer_title_and_navigation_side_effects_processed_in_partial_tick() {
    let server = TestServer::start(|request| match request.path() {
        "/title" => TestResponse::html(
            "<!doctype html><title>ObserverTitle</title><style>\
             html,body{margin:0;padding:0;background:#fff}\
             #x{width:80px;height:40px;background:#00ff00}\
             #x.wide{width:200px}</style>\
             <body><div id=\"x\"></div>\
             <script type=\"module\">\
             const x = document.getElementById('x');\
             new ResizeObserver(function(entries){\
               if (entries[0].contentRect.width > 150) document.title = 'observer-title';\
             }).observe(x);\
             setTimeout(function(){ x.className = 'wide'; }, 10);\
             </script></body>",
        ),
        "/nav" => TestResponse::html(
            "<!doctype html><title>ObserverNav</title><style>\
             html,body{margin:0;padding:0;background:#fff}\
             #x{width:80px;height:40px;background:#00ff00}\
             #x.wide{width:200px}</style>\
             <body><div id=\"x\"></div>\
             <script type=\"module\">\
             const x = document.getElementById('x');\
             new ResizeObserver(function(entries){\
               if (entries[0].contentRect.width > 150) location.href = '/next';\
             }).observe(x);\
             setTimeout(function(){ x.className = 'wide'; }, 10);\
             </script></body>",
        ),
        "/next" => TestResponse::html(
            "<!doctype html><title>Next</title><style>html,body{margin:0;background:#fff}</style>\
             <body><p id=\"next\">next page</p></body>",
        ),
        _ => TestResponse::not_found(),
    });

    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    assert!(last_frame(&engine.navigate(server.url("/title"), None)).is_some());
    let events = engine.tick(now_ms().saturating_add(50));
    assert_eq!(engine.title(), "observer-title");
    assert!(
        events.iter().any(|event| matches!(
            event,
            EngineToUi::TitleChanged { title, .. } if title == "observer-title"
        )),
        "observer title side effect must be emitted in the same tick: {events:?}"
    );
    assert!(last_frame(&events).is_some());

    let mut nav_engine = make_engine(js_config(JsMode::Enabled, 200));
    assert!(last_frame(&nav_engine.navigate(server.url("/nav"), None)).is_some());
    let events = nav_engine.tick(now_ms().saturating_add(50));
    assert_eq!(nav_engine.url().path(), "/next");
    assert!(
        events
            .iter()
            .any(|event| matches!(event, EngineToUi::LoadFinished { .. })),
        "observer navigation must complete in the same tick: {events:?}"
    );
}

#[test]
fn js_child_dom_mutation_with_active_find_falls_back_and_matches_render() {
    let server = TestServer::start(|request| match request.path() {
        "/" => TestResponse::html(
            "<!doctype html><title>ChildFind</title><style>\
             html,body{margin:0;padding:0;background:#fff}\
             iframe{display:block;width:280px;height:140px;border:0}\
             #tall{height:1600px;background:#fff}</style>\
             <iframe name=\"child\" src=\"/child\"></iframe>\
             <div id=\"tall\">root needle text</div>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><title>Child</title><style>\
             html,body{margin:0;padding:0;background:#fff}\
             #box{width:80px;height:40px;background:#00ff00}</style>\
             <body><div id=\"box\"></div><div style=\"height:600px\"></div>\
             <script type=\"module\">\
             setTimeout(function(){ document.getElementById('box').style.backgroundColor = '#ff0000'; }, 10);\
             </script></body>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    assert!(last_frame(&engine.navigate(server.url("/"), None)).is_some());
    let find = engine.handle_command(UiToEngine::FindInPage {
        tab_id: tab(),
        query: "needle".to_string(),
        case_sensitive: false,
    });
    assert!(last_frame(&find).is_some());
    let events = engine.tick(now_ms().saturating_add(50));
    let frame = last_frame(&events).expect("child mutation with find active frame");
    assert_eq!(support::pixel(&frame, 20, 20), [255, 0, 0, 255]);
    assert_eq!(
        frame.pixels,
        full_render(&engine).pixels,
        "child mutation with active find must match full render"
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event, EngineToUi::FindResults { .. })),
        "find results must still be emitted: {events:?}"
    );
}

#[test]
fn js_root_click_handler_child_dom_mutation_preserves_root_tiles_and_parity() {
    let server = TestServer::start(|request| match request.path() {
        "/" => TestResponse::html(
            "<!doctype html><title>RootClickChildMutation</title><style>\
             html,body{margin:0;padding:0;background:#fff}\
             iframe{display:block;width:280px;height:140px;border:0}\
             #btn{position:absolute;left:300px;top:10px;width:80px;height:30px}\
             #tall{height:2200px;background:#fff}</style>\
             <iframe id=\"f\" name=\"child\" src=\"/child\"></iframe>\
             <button id=\"btn\">go</button><div id=\"tall\"></div>\
             <script type=\"module\">\
             document.getElementById('btn').addEventListener('click', function(){\
               var c = document.getElementById('f').contentDocument;\
               if (c) c.getElementById('box').style.backgroundColor = '#ff0000';\
             });\
             </script>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><title>Child</title><style>\
             html,body{margin:0;padding:0;background:#fff}\
             #box{width:80px;height:40px;background:#00ff00}</style>\
             <body><div id=\"box\"></div><div style=\"height:800px\"></div></body>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    assert!(last_frame(&engine.navigate(server.url("/"), None)).is_some());
    let child_id = engine
        .frames()
        .document_order()
        .into_iter()
        .find(|id| engine.frame_document(*id).unwrap().name == "child")
        .expect("child frame");
    let down = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    assert!(last_frame(&down).is_some());
    let up = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: -1200.0,
    });
    assert!(last_frame(&up).is_some());
    let before = engine.scroll_tile_stats();

    let button = engine.dom().get_element_by_id("btn").unwrap();
    let events = click_node(&mut engine, button);
    let frame = last_frame(&events).expect("root click child mutation frame");
    let box_node = engine
        .frame_document(child_id)
        .unwrap()
        .dom
        .get_element_by_id("box")
        .unwrap();
    assert_eq!(
        engine
            .frame_document(child_id)
            .unwrap()
            .styles
            .get(box_node)
            .map(|style| style.background_color()),
        Some(browser_common::Color::rgb(255, 0, 0))
    );
    assert_eq!(support::pixel(&frame, 20, 20), [255, 0, 0, 255]);
    assert_eq!(
        frame.pixels,
        full_render(&engine).pixels,
        "root click child mutation frame must match full render"
    );
    let after = engine.scroll_tile_stats();
    assert_eq!(after.tiles_seeded, before.tiles_seeded);
    assert_eq!(after.fallback_frames, before.fallback_frames);
    let rendered = after.tiles_rendered - before.tiles_rendered;
    assert!(
        (1..=4).contains(&rendered),
        "root click child mutation should only re-render the child viewport tiles, got {rendered}"
    );

    let down_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    let frame = last_frame(&down_again).expect("scroll after root click child mutation");
    assert_eq!(
        frame.pixels,
        full_render(&engine).pixels,
        "scroll after root click child mutation must match full render"
    );
    let after_scroll = engine.scroll_tile_stats();
    assert!(
        after_scroll.tile_hits > after.tile_hits,
        "root click child mutation must preserve offscreen tiles: {after:?} -> {after_scroll:?}"
    );
    let rendered = after_scroll.tiles_rendered - after.tiles_rendered;
    assert!(
        rendered <= 8,
        "root click child mutation should not re-render offscreen root tiles, got {rendered}"
    );
}

#[test]
fn js_child_nested_frame_add_and_remove_invalidates_pixels_and_preserves_root_tiles() {
    let server = TestServer::start(|request| match request.path() {
        "/" => TestResponse::html(
            "<!doctype html><title>NestedAddRemove</title><style>\
             html,body{margin:0;padding:0;background:#fff}\
             iframe{display:block;width:280px;height:140px;border:0}\
             #tall{height:2200px;background:#fff}</style>\
             <iframe name=\"child\" src=\"/child\"></iframe><div id=\"tall\"></div>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><title>Child</title><style>\
             html,body{margin:0;padding:0;background:#fff}</style>\
             <body><div style=\"height:800px\"></div>\
             <script type=\"module\">\
             var nested = null;\
             setTimeout(function(){\
               nested = document.createElement('iframe');\
               nested.src = '/nested';\
               nested.style.cssText = 'display:block;width:100px;height:50px;border:0';\
               document.body.insertBefore(nested, document.body.firstChild);\
             }, 10);\
             setTimeout(function(){\
               if (nested && nested.parentNode) nested.parentNode.removeChild(nested);\
             }, 500);\
             </script></body>",
        ),
        "/nested" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#ff0000}</style>\
             <body><div style=\"height:50px\"></div></body>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    assert!(last_frame(&engine.navigate(server.url("/"), None)).is_some());
    let child_id = engine
        .frames()
        .document_order()
        .into_iter()
        .find(|id| engine.frame_document(*id).unwrap().name == "child")
        .expect("child frame");
    let down = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    assert!(last_frame(&down).is_some());
    let up = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: -1200.0,
    });
    assert!(last_frame(&up).is_some());
    let before = engine.scroll_tile_stats();
    let root_epoch = engine.layout().layout_epoch();
    let base = now_ms();

    let add_tick = engine.tick(base.saturating_add(50));
    let frame = last_frame(&add_tick).expect("nested frame add frame");
    assert_eq!(engine.layout().layout_epoch(), root_epoch);
    assert_eq!(
        engine.frames().document_order().len(),
        2,
        "nested frame must be created and loaded"
    );
    assert_eq!(support::pixel(&frame, 20, 20), [255, 0, 0, 255]);
    assert_eq!(
        frame.pixels,
        full_render(&engine).pixels,
        "nested frame add frame must match full render"
    );
    let after_add = engine.scroll_tile_stats();
    assert_eq!(after_add.tiles_seeded, before.tiles_seeded);
    assert_eq!(after_add.fallback_frames, before.fallback_frames);
    let rendered = after_add.tiles_rendered - before.tiles_rendered;
    assert!(
        (1..=4).contains(&rendered),
        "nested frame add should only re-render the child viewport tiles, got {rendered}"
    );

    let remove_tick = engine.tick(base.saturating_add(600));
    let frame = last_frame(&remove_tick).expect("nested frame remove frame");
    assert_eq!(engine.layout().layout_epoch(), root_epoch);
    assert_eq!(
        engine.frames().document_order(),
        vec![child_id],
        "nested frame must be removed"
    );
    assert_eq!(support::pixel(&frame, 20, 20), [255, 255, 255, 255]);
    assert_eq!(
        frame.pixels,
        full_render(&engine).pixels,
        "nested frame remove frame must match full render"
    );
    let after_remove = engine.scroll_tile_stats();
    assert_eq!(after_remove.tiles_seeded, before.tiles_seeded);
    assert_eq!(after_remove.fallback_frames, before.fallback_frames);
    let rendered = after_remove.tiles_rendered - after_add.tiles_rendered;
    assert!(
        (1..=4).contains(&rendered),
        "nested frame remove should only re-render the child viewport tiles, got {rendered}"
    );

    let down_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    let frame = last_frame(&down_again).expect("scroll after nested frame changes");
    assert_eq!(
        frame.pixels,
        full_render(&engine).pixels,
        "scroll after nested frame changes must match full render"
    );
    let after_scroll = engine.scroll_tile_stats();
    assert!(
        after_scroll.tile_hits > after_remove.tile_hits,
        "nested frame changes must preserve offscreen root tiles: {after_remove:?} -> {after_scroll:?}"
    );
    let rendered = after_scroll.tiles_rendered - after_remove.tiles_rendered;
    assert!(
        rendered <= 8,
        "nested frame changes should not re-render offscreen root tiles, got {rendered}"
    );
}

fn full_render(engine: &PageEngine) -> browser_common::RenderedFrame {
    let scale = engine.scale_factor();
    let zoom = engine.zoom();
    let scroll = engine.scroll();
    let phys_x = (scroll.x * zoom * scale).round();
    let phys_y = (scroll.y * zoom * scale).round();
    let snapped = browser_common::Point::new(phys_x / scale, phys_y / scale);
    let mut raster = browser_gfx::Rasterizer::new();
    raster.render(
        engine.display_list(),
        engine.viewport(),
        snapped,
        scale,
        browser_common::Color::WHITE,
    )
}

#[test]
fn js_document_all_has_html_dda_semantics() {
    let server = TestServer::start(|request| match request.path() {
        "/all" => TestResponse::html(
            "<!doctype html><title>all</title><body><p id='out'>idle</p><script>\
var all = document.all;\
document.getElementById('out').textContent = [\
  typeof document.all,\
  Boolean(document.all),\
  document.all === undefined,\
  document.all == null,\
  document.all === null,\
  typeof all,\
  all === document.all\
].join('|');\
</script></body>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 100));
    let _ = engine.navigate(server.url("/all"), None);
    let dom = engine.dump_dom();
    assert!(
        dom.contains("id=\"out\">undefined|false|false|true|false|undefined|true<"),
        "{dom}"
    );
}

#[test]
fn js_shadow_dom_and_static_images_load_and_dispatch() {
    let png = std::fs::read(fixture_path("red.png")).unwrap();
    let server = TestServer::start(move |request| match request.path() {
        "/shadow" => TestResponse::html(
            "<!doctype html><title>Shadow</title><body>\
<div id='host'><template shadowrootmode='open'><img id='d' src='/red.png'></template></div>\
<img id='s' src='/red.png'><p id='out'>idle</p><script>\
var log = [];\
function update() { if (log.length === 2) document.getElementById('out').textContent = log.sort().join('|'); }\
var d = document.getElementById('host').shadowRoot.getElementById('d');\
d.onload = function() { log.push('shadow:' + d.naturalWidth + ':' + d.complete); update(); };\
var s = document.getElementById('s');\
s.onload = function() { log.push('static:' + s.naturalWidth + ':' + s.complete); update(); };\
</script></body>",
        ),
        "/red.png" => TestResponse::bytes(png.clone(), "image/png"),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 100));
    let _ = engine.navigate(server.url("/shadow"), None);
    let dom = engine.dump_dom();
    assert!(
        dom.contains("id=\"out\">shadow:2:true|static:2:true<"),
        "{dom}"
    );
    assert!(!server.requests_for("/red.png").is_empty());
}

#[test]
fn js_srcset_sizes_and_picture_select_sources() {
    let png = std::fs::read(fixture_path("red.png")).unwrap();
    let server = TestServer::start(move |request| match request.path() {
        "/sources" => TestResponse::html(
            "<!doctype html><title>Sources</title><body>\
<img id='a' src='/fallback.png' srcset='/one.png 1x, /two.png 2x' sizes='800px'>\
<picture><source srcset='/wide.png' media='(min-width: 600px)' type='image/png'><img id='b' src='/small.png'></picture>\
<picture><source srcset='/avif.png' type='image/avif'><img id='c' src='/c.png'></picture>\
<p id='out'>idle</p><script>\
var picked = [];\
function record(img) { picked.push(img.currentSrc.replace(/^.*\\//, '')); if (picked.length === 3) document.getElementById('out').textContent = picked.join('|'); }\
['a', 'b', 'c'].forEach(function(id) { var img = document.getElementById(id); img.onload = function() { record(img); }; });\
</script></body>",
        ),
        "/red.png" | "/one.png" | "/two.png" | "/wide.png" | "/small.png" | "/avif.png"
        | "/c.png" => TestResponse::bytes(png.clone(), "image/png"),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 100));
    let _ = engine.navigate(server.url("/sources"), None);
    let dom = engine.dump_dom();
    assert!(dom.contains("id=\"out\">one.png|wide.png|c.png<"), "{dom}");
    assert!(!server.requests_for("/one.png").is_empty());
    assert!(!server.requests_for("/wide.png").is_empty());
    assert!(!server.requests_for("/c.png").is_empty());
    assert!(server.requests_for("/fallback.png").is_empty());
    assert!(server.requests_for("/small.png").is_empty());
    assert!(server.requests_for("/avif.png").is_empty());
    assert!(server.requests_for("/two.png").is_empty());
}

#[test]
fn js_runaway_recursion_is_a_catchable_range_error() {
    let server = TestServer::start(|request| match request.path() {
        "/recurse" => TestResponse::html(
            "<!doctype html><title>Recurse</title><body><p id='out'>idle</p><script>\
function f(n) { return f(n + 1); }\
try { f(0); } catch (e) { document.getElementById('out').textContent = e.name + ':' + (e.message.indexOf('stack') >= 0); }\
</script></body>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 100));
    let _ = engine.navigate(server.url("/recurse"), None);
    let dom = engine.dump_dom();
    assert!(dom.contains("id=\"out\">RangeError:true<"), "{dom}");
}

#[test]
fn js_pointer_events_inheritance_and_hit_testing() {
    let server = TestServer::start(|request| {
        match request.path() {
        "/pe" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0}\
#under{position:absolute;left:0;top:0;width:200px;height:100px;background:#eee}\
#parent{position:absolute;left:0;top:0;width:200px;height:100px;pointer-events:none}\
#child{width:200px;height:50px;background:#ccc}\
#auto{width:200px;height:50px;background:#999;pointer-events:auto}</style>\
<div id='under'></div><div id='parent'><div id='child'></div><div id='auto'></div></div>\
<p id='out'>init</p><script type='module'>\
var log=[]; var out=document.getElementById('out');\
var cs=getComputedStyle(document.getElementById('child')).pointerEvents;\
var cs2=getComputedStyle(document.getElementById('auto')).pointerEvents;\
function upd(){ out.textContent = cs + '|' + cs2 + '|' + log.join(','); }\
document.getElementById('child').addEventListener('click', function(){ log.push('child'); upd(); });\
document.getElementById('auto').addEventListener('click', function(){ log.push('auto'); upd(); });\
document.getElementById('under').addEventListener('click', function(){ log.push('under'); upd(); });\
upd();\
</script></body>".to_string(),
        ),
        _ => TestResponse::not_found(),
    }
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/pe"), None);
    let dom = engine.dump_dom();
    assert!(dom.contains("id=\"out\">none|auto|<"), "{dom}");
    let child = engine.dom().get_element_by_id("child").unwrap();
    let _ = click_node(&mut engine, child);
    let auto = engine.dom().get_element_by_id("auto").unwrap();
    let _ = click_node(&mut engine, auto);
    let dom = engine.dump_dom();
    assert!(
        dom.contains("id=\"out\">none|auto|under,auto<"),
        "pointer-events inheritance hit test: {dom}"
    );
}

#[test]
fn js_pushstate_fetch_resolves_in_headless_settle_and_tick() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><body><p id='out'>init</p><script>\
document.addEventListener('DOMContentLoaded', function(){\
  history.pushState({a:1}, '', '/pushed');\
  fetch('/data').then(function(r){ return r.text(); }).then(function(t){\
    document.getElementById('out').textContent = location.pathname + ':' + t;\
  });\
});\
</script></body>",
        ),
        "/data" => TestResponse::bytes(b"hello-fetch".to_vec(), "text/plain"),
        _ => TestResponse::not_found(),
    });
    let opts = HeadlessOptions {
        config: js_config(JsMode::Enabled, 2_000),
        ..HeadlessOptions::default()
    };
    let engine = load_page(server.url("/page").as_ref(), &opts).unwrap();
    assert_eq!(engine.url().path(), "/pushed");
    assert!(
        engine
            .dump_dom()
            .contains("id=\"out\">/pushed:hello-fetch<"),
        "headless settle: {}",
        engine.dump_dom()
    );

    // GUI-style tick loop: pushState must not short-circuit stream pumping.
    let mut engine = make_engine(js_config(JsMode::Enabled, 2_000));
    let _ = engine.navigate(server.url("/page"), None);
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut dom = engine.dump_dom();
    while !dom.contains("id=\"out\">/pushed:hello-fetch<") && Instant::now() < deadline {
        let _ = engine.tick(now_ms());
        let _ = engine.handle_command(UiToEngine::StreamWake { tab_id: tab() });
        std::thread::sleep(Duration::from_millis(5));
        dom = engine.dump_dom();
    }
    assert!(
        dom.contains("id=\"out\">/pushed:hello-fetch<"),
        "tick loop: {dom}"
    );
}

#[test]
fn js_unload_visibility_and_sendbeacon_delivery() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><body><p id='out'>init</p><script>\
var log=[];\
function upd(){ document.getElementById('out').textContent = log.join(','); }\
document.addEventListener('visibilitychange', function(){\
  log.push('vis:' + document.visibilityState + ':' + document.hidden); upd();\
  navigator.sendBeacon('/beacon-vis', 'vis-body');\
});\
window.addEventListener('beforeunload', function(){ navigator.sendBeacon('/beacon', 'before'); });\
window.addEventListener('pagehide', function(e){\
  navigator.sendBeacon('/beacon', 'pagehide:' + (e.persisted === false));\
});\
window.addEventListener('unload', function(){\
  navigator.sendBeacon('/beacon', new Blob(['unload-body'], {type: 'text/plain'}));\
});\
</script></body>",
        ),
        "/next" => TestResponse::html("<!doctype html><body><p>next</p></body>"),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/page"), None);
    let _ = engine.handle_command(UiToEngine::SetVisibility {
        tab_id: tab(),
        visible: false,
    });
    let dom = engine.dump_dom();
    assert!(dom.contains("vis:hidden:true"), "{dom}");
    assert_eq!(server.requests_for("/beacon-vis").len(), 1);
    assert_eq!(server.requests_for("/beacon-vis")[0].method, "POST");
    assert_eq!(
        server.requests_for("/beacon-vis")[0].body_string(),
        "vis-body"
    );

    let _ = engine.handle_command(UiToEngine::SetVisibility {
        tab_id: tab(),
        visible: true,
    });
    let dom = engine.dump_dom();
    assert!(
        dom.contains("vis:hidden:true,vis:visible:false"),
        "visibility transition: {dom}"
    );

    let _ = engine.navigate(server.url("/next"), None);
    let beacons = server.requests_for("/beacon");
    let bodies: Vec<String> = beacons
        .iter()
        .map(|request| request.body_string())
        .collect();
    assert_eq!(bodies, vec!["before", "pagehide:true", "unload-body"]);
    assert!(beacons.iter().all(|request| request.method == "POST"));
    assert!(
        beacons[2]
            .header("content-type")
            .is_some_and(|value| value.starts_with("text/plain"))
    );

    // Tab close dispatches the same unload lifecycle and flushes beacons.
    let _ = engine.navigate(server.url("/page"), None);
    let _ = engine.handle_command(UiToEngine::CloseTab { tab_id: tab() });
    let beacons = server.requests_for("/beacon");
    assert_eq!(beacons.len(), 6, "unload beacons on close: {beacons:?}");
    let close_bodies: Vec<String> = beacons[3..]
        .iter()
        .map(|request| request.body_string())
        .collect();
    assert_eq!(close_bodies, vec!["before", "pagehide:true", "unload-body"]);
}

#[test]
fn js_dynamic_iframe_contentwindow_and_history() {
    let server = TestServer::start(|request| match request.path() {
        "/iframe" => TestResponse::html(
            "<!doctype html><body><p id='out'>init</p><script>\
var f = document.createElement('iframe');\
document.body.appendChild(f);\
var out = [];\
var w = f.contentWindow;\
var d = f.contentDocument;\
out.push(w ? 'win' : 'null');\
out.push(d ? 'doc' : 'null');\
out.push(typeof w.history.replaceState);\
w.history.replaceState({a: 1}, '', '/frame-state?x=1');\
out.push(w.location.pathname + w.location.search);\
out.push(JSON.stringify(w.history.state));\
w.history.pushState({b: 2}, '', '/frame-push');\
out.push(w.location.pathname);\
out.push(JSON.stringify(w.history.state));\
document.getElementById('out').textContent = out.join('|');\
</script></body>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/iframe"), None);
    let dom = engine.dump_dom();
    assert!(
        dom.contains(
            "id=\"out\">win|doc|function|/frame-state?x=1|{\"a\":1}|/frame-push|{\"b\":2}<"
        ),
        "dynamic iframe contentWindow/history: {dom}"
    );
    assert_eq!(engine.frames().root_children().len(), 1);
}

#[test]
fn js_trusted_types_performance_observer_and_entries() {
    let server = TestServer::start(|request| match request.path() {
        "/apis" => TestResponse::html(
            "<!doctype html><body><div id='el'></div><p id='out'>init</p><p id='obs'>none</p><script>\
var out = [];\
out.push(typeof trustedTypes, typeof TrustedHTML);\
var p = trustedTypes.createPolicy('t', {\
  createHTML: function(s){ return s + '!'; },\
  createScript: function(s){ return s; },\
  createScriptURL: function(s){ return s; }\
});\
var h = p.createHTML('<b>x</b>');\
out.push(String(h));\
out.push(trustedTypes.isHTML(h), trustedTypes.isHTML('x'),\
  trustedTypes.isScript(p.createScript('s')), trustedTypes.isScriptURL(p.createScriptURL('/u')));\
document.getElementById('el').innerHTML = h;\
out.push(document.getElementById('el').innerHTML);\
var d = trustedTypes.createPolicy('default', { createHTML: function(s){ return s; } });\
out.push(trustedTypes.defaultPolicy === d);\
var seen = [];\
var obs = new PerformanceObserver(function(list){\
  for (var i = 0; i < list.length; i++) seen.push(list[i].name + ':' + list[i].entryType);\
  document.getElementById('obs').textContent = seen.join(',');\
});\
obs.observe({ type: 'mark' });\
performance.mark('m1');\
var m = performance.measure('meas', 'm1');\
out.push(performance.getEntriesByName('m1').length, performance.getEntriesByType('measure').length,\
  performance.getEntries().length, m.duration >= 0);\
out.push('keepalive' in Request.prototype, typeof navigator.sendBeacon === 'function');\
document.getElementById('out').textContent = out.join('|');\
</script></body>",
        ),
        _ => TestResponse::not_found(),
    });
    let opts = HeadlessOptions {
        config: js_config(JsMode::Enabled, 1_000),
        ..HeadlessOptions::default()
    };
    let engine = load_page(server.url("/apis").as_ref(), &opts).unwrap();
    let out_node = engine.dom().get_element_by_id("out").unwrap();
    let out = engine.dom().text_content(out_node);
    assert_eq!(
        out,
        "object|function|<b>x</b>!|true|false|true|true|<b>x</b>!|true|1|1|2|true|true|true"
    );
    let obs_node = engine.dom().get_element_by_id("obs").unwrap();
    assert_eq!(engine.dom().text_content(obs_node), "m1:mark");
}

#[test]
fn js_mouse_pointer_events_hover_and_auxclick() {
    let server = TestServer::start(|request| match request.path() {
        "/events" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0}#area{width:120px;height:120px;background:#ccc}</style>\
<div id='area'></div><p id='out'>init</p><script>\
var log = [];\
var out = document.getElementById('out');\
function rec(name){ log.push(name); out.textContent = log.join(','); }\
['mousedown','mouseup','mousemove','mouseover','mouseout','mouseenter','mouseleave',\
 'pointerdown','pointerup','pointermove','pointerover','pointerout','pointerenter','pointerleave',\
 'click','auxclick','contextmenu'].forEach(function(t){\
  document.getElementById('area').addEventListener(t, function(){ rec(t); });\
});\
</script></body>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/events"), None);
    let area = engine.dom().get_element_by_id("area").unwrap();
    let (x, y) = node_center(&engine, area);
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x,
        y,
    });
    let _ = click_node(&mut engine, area);
    let dom = engine.dump_dom();
    for expected in [
        "mouseover",
        "mouseenter",
        "pointerover",
        "pointerenter",
        "mousemove",
        "pointermove",
        "mousedown",
        "pointerdown",
        "mouseup",
        "pointerup",
        "click",
    ] {
        assert!(dom.contains(expected), "missing {expected} in {dom}");
    }
    let _ = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x,
        y,
        button: MouseButton::Right,
        modifiers: Modifiers::NONE,
    });
    let _ = engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x,
        y,
        button: MouseButton::Right,
        modifiers: Modifiers::NONE,
    });
    let dom = engine.dump_dom();
    assert!(dom.contains("contextmenu"), "contextmenu missing: {dom}");
    assert!(dom.contains("auxclick"), "auxclick missing: {dom}");
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 300.0,
        y: 300.0,
    });
    let dom = engine.dump_dom();
    for expected in ["mouseout", "mouseleave", "pointerout", "pointerleave"] {
        assert!(dom.contains(expected), "missing {expected} in {dom}");
    }
}

#[test]
fn js_element_click_default_activation_navigates_and_toggles() {
    let server = TestServer::start(|request| match request.path() {
        "/click" => TestResponse::html(
            "<!doctype html><body>\
<a id='link' href='/target'>go</a>\
<input id='cb' type='checkbox'>\
<button id='toggle' type='button'>toggle</button>\
<button id='btn' type='button'>go</button>\
<form id='f' action='/submitted' method='get'><input name='q' value='x'><button id='sbtn' type='submit'>send</button></form>\
<button id='subtrigger' type='button'>sub</button>\
<p id='out'>init</p>\
<script type='module'>\
document.getElementById('toggle').onclick = function(){\
  document.getElementById('cb').click();\
  document.getElementById('out').textContent = 'checked:' + document.getElementById('cb').checked;\
};\
document.getElementById('btn').onclick = function(){ document.getElementById('link').click(); };\
document.getElementById('subtrigger').onclick = function(){ document.getElementById('sbtn').click(); };\
</script></body>",
        ),
        "/target" => {
            TestResponse::html("<!doctype html><body><p id='target'>target-page</p></body>")
        }
        "/submitted" => {
            TestResponse::html("<!doctype html><body><p id='submitted'>submitted-page</p></body>")
        }
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/click"), None);

    let toggle = engine.dom().get_element_by_id("toggle").unwrap();
    let _ = click_node(&mut engine, toggle);
    let dom = engine.dump_dom();
    assert!(
        dom.contains("id=\"out\">checked:true<"),
        "checkbox click: {dom}"
    );

    let btn = engine.dom().get_element_by_id("btn").unwrap();
    let _ = click_node(&mut engine, btn);
    assert_eq!(engine.url().path(), "/target");
    assert!(engine.dump_dom().contains("target-page"));

    let _ = engine.navigate(server.url("/click"), None);
    let subtrigger = engine.dom().get_element_by_id("subtrigger").unwrap();
    let _ = click_node(&mut engine, subtrigger);
    assert_eq!(engine.url().path(), "/submitted");
    assert_eq!(engine.url().query(), Some("q=x"));
    assert!(engine.dump_dom().contains("submitted-page"));
}

#[test]
fn js_default_heap_is_unlimited_for_root_and_child_realms() {
    let root_html = "<!doctype html><body><p id='out'>init</p><script>\
try {\
  var b = new Uint8Array(270 * 1024 * 1024);\
  b[0] = 1; b[b.length - 1] = 2;\
  document.getElementById('out').textContent = 'ok:' + b[0] + b[b.length - 1];\
} catch (e) {\
  document.getElementById('out').textContent = 'err:' + e.name;\
}\
</script></body>";
    let child_html = "<!doctype html><body><iframe srcdoc=\"<!doctype html><body><p id='cout'>init</p><script>try { var b = new Uint8Array(8 * 1024 * 1024); b[0] = 3; document.getElementById('cout').textContent = 'cok:' + b[0]; } catch (e) { document.getElementById('cout').textContent = 'cerr:' + e.name; }</script></body>\"></iframe></body>";
    let server = TestServer::start(move |request| match request.path() {
        "/big" => TestResponse::html(root_html.to_string()),
        "/childbig" => TestResponse::html(child_html.to_string()),
        _ => TestResponse::not_found(),
    });
    let mut config = Config::default();
    config.javascript.mode = JsMode::Enabled;
    assert_eq!(config.javascript.max_heap_mb, 0);
    assert_eq!(config.javascript.frame_max_heap_mb, 0);
    let engine_cfg = EngineConfig::from_config(config.clone());
    assert_eq!(engine_cfg.frame_js_max_heap_bytes, 0);
    let mut engine = make_engine(config.clone());
    let _ = engine.navigate(server.url("/big"), None);
    assert!(engine.js_enabled_for_current());
    let dom = engine.dump_dom();
    assert!(
        dom.contains("id=\"out\">ok:12<"),
        "root heap unlimited: {dom}"
    );

    let mut engine = make_engine(config);
    let _ = engine.navigate(server.url("/childbig"), None);
    let child_id = engine.frames().root_children()[0];
    let child = engine.frame_document(child_id).unwrap();
    let node = child.dom.get_element_by_id("cout").unwrap();
    assert_eq!(child.dom.text_content(node), "cok:3");
}

#[test]
fn js_native_focus_blur_events_and_legacy_keycode() {
    let html = "<!doctype html><body>\
<input id='in'><button id='btn'>b</button><p id='out'>init</p><script>\
var log = [];\
var out = document.getElementById('out');\
function rec(s) { log.push(s); out.textContent = log.join(','); }\
var inp = document.getElementById('in');\
var btn = document.getElementById('btn');\
inp.addEventListener('focus', function(){ rec('in-focus'); });\
inp.addEventListener('focusin', function(){ rec('in-focusin'); });\
inp.addEventListener('blur', function(){ rec('in-blur'); });\
inp.addEventListener('focusout', function(){ rec('in-focusout'); });\
inp.addEventListener('keydown', function(e){ rec('key:' + e.key + ':' + e.keyCode + ':' + e.which); });\
btn.addEventListener('focus', function(){ rec('btn-focus'); });\
btn.addEventListener('focusin', function(){ rec('btn-focusin'); });\
</script></body>";
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/"), None);
    let input = engine.dom().get_element_by_id("in").unwrap();
    let _ = click_node(&mut engine, input);
    let dom = engine.dump_dom();
    assert!(dom.contains("in-focus,in-focusin"), "focus events: {dom}");

    let _ = engine.handle_command(UiToEngine::KeyInput {
        tab_id: tab(),
        key: KeyEvent::new("Enter", "Enter", Some("\r".into()), Modifiers::NONE),
    });
    let dom = engine.dump_dom();
    assert!(
        dom.contains("in-focus,in-focusin,key:Enter:13:13"),
        "legacy keyCode/which: {dom}"
    );

    let btn = engine.dom().get_element_by_id("btn").unwrap();
    let _ = click_node(&mut engine, btn);
    let dom = engine.dump_dom();
    assert!(
        dom.contains("in-blur,in-focusout,btn-focus,btn-focusin"),
        "blur/focus switch events: {dom}"
    );
}

#[test]
fn js_iframe_history_method_bound_to_root_history() {
    let html = "<!doctype html><body><p id='out'>init</p><script>\
var f = document.createElement('iframe');\
document.body.appendChild(f);\
var w = f.contentWindow;\
w.history.replaceState.bind(window.history)({root: 1}, '', '/root-replaced');\
var a = location.pathname + '|' + JSON.stringify(history.state);\
w.history.pushState({child: 1}, '', '/child-pushed');\
var b = w.location.pathname + '|' + JSON.stringify(w.history.state);\
var c = location.pathname + '|' + JSON.stringify(history.state);\
document.getElementById('out').textContent = a + ';' + b + ';' + c;\
</script></body>";
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/"), None);
    let dom = engine.dump_dom();
    assert!(
        dom.contains(
            "id=\"out\">/root-replaced|{\"root\":1};/child-pushed|{\"child\":1};/root-replaced|{\"root\":1}<"
        ),
        "iframe history bound to root: {dom}"
    );
    assert_eq!(engine.url().path(), "/root-replaced");
}

#[test]
fn js_created_mask_icon_loads_and_paints() {
    let server = TestServer::start(|request| {
        match request.path() {
        "/page" => TestResponse::html(
            r#"<!doctype html><style>
                html, body { margin: 0; padding: 0; background: #fff; }
            </style><body><script>
                window.addEventListener('DOMContentLoaded', function () {
                    var d = document.createElement('div');
                    d.id = 'icon';
                    d.style.cssText = 'width:24px;height:24px;display:block;color:#0f0f0f;' +
                        'background-color:currentcolor;' +
                        '-webkit-mask:url(menu.svg) no-repeat center / cover;' +
                        'mask:url(menu.svg) no-repeat center / cover';
                    document.body.appendChild(d);
                });
            </script></body>"#,
        ),
        "/menu.svg" => TestResponse::bytes(
            br##"<svg xmlns="http://www.w3.org/2000/svg" fill="currentColor" height="24" viewBox="0 0 24 24" width="24"><path d="M20 5H4a1 1 0 000 2h16a1 1 0 100-2Zm0 6H4a1 1 0 000 2h16a1 1 0 100-2Zm0 6H4a1 1 0 000 2h16a1 1 0 100-2Z"/></svg>"##.to_vec(),
            "image/svg+xml",
        ),
        _ => TestResponse::not_found(),
    }
    });
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let mut events = engine.navigate(server.url("/page"), None);
    events.extend(engine.tick(now_ms().saturating_add(50)));
    assert!(
        !server.requests_for("/menu.svg").is_empty(),
        "JS-inserted CSS mask URL must be fetched dynamically"
    );
    let frame = last_frame(&events).expect("mask icon frame");
    assert_eq!(support::pixel(&frame, 12, 6), [15, 15, 15, 255]);
    assert_eq!(support::pixel(&frame, 12, 12), [15, 15, 15, 255]);
    assert_eq!(support::pixel(&frame, 12, 18), [15, 15, 15, 255]);
    assert_eq!(
        support::pixel(&frame, 2, 2),
        [255, 255, 255, 255],
        "masked-out corner must stay transparent"
    );
}

#[test]
fn js_web_animations_minimal_stubs_and_duplicate_trusted_policies() {
    let html = "<!doctype html><body><div id='box'></div><p id='out'>init</p><script>\
var el = document.getElementById('box');\
var effect = new KeyframeEffect(el, [{opacity: 0}], {duration: 100});\
var a = new Animation(effect, document.timeline);\
a.play();\
var b = el.animate([{opacity: 1}], 200);\
var p1 = trustedTypes.createPolicy('ad', {});\
var p2 = trustedTypes.createPolicy('ad', {});\
document.getElementById('out').textContent = typeof Animation + '|' + typeof KeyframeEffect + '|' +\
  a.playState + '|' + b.playState + '|' + (document.timeline.currentTime >= 0) + '|' +\
  el.getAnimations().length + '|' + (p1 !== p2) + '|' + p2.name;\
</script></body>";
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/"), None);
    let dom = engine.dump_dom();
    assert!(
        dom.contains("id=\"out\">function|function|running|running|true|0|true|ad<"),
        "WAAPI/trustedTypes stubs: {dom}"
    );
}
