#![cfg(feature = "js-engine")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use browser_common::{
    EngineToUi, KeyEvent, Modifiers, MouseButton, NodeId, Size, TabId, UiToEngine,
};
use browser_engine::headless::{HeadlessOptions, dump_dom};
use browser_engine::{EngineConfig, PageEngine};
use browser_storage::{Config, JsMode};
use support::{
    TestResponse, TestServer, fixture_path, fixture_text, has_event, last_frame, make_engine,
    make_net, node_center,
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
        .map(|fragment| fragment.text.as_str())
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
fn js_fetch_same_origin_succeeds_and_cross_origin_is_blocked() {
    let html = "<!doctype html><title>Fetch</title><p id='out'>none</p><p id='blocked'>no</p><script>\
fetch('/data').then(function(r) { return r.text(); }).then(function(t) { document.getElementById('out').textContent = t; });\
fetch('http://example.com/x').then(function() { document.getElementById('blocked').textContent = 'leaked'; }).catch(function() { document.getElementById('blocked').textContent = 'blocked'; });\
</script>";
    let server = serve_page(html.to_string());
    let mut engine = make_engine(js_config(JsMode::Enabled, 200));
    let _ = engine.navigate(server.url("/fetch"), None);
    assert_eq!(server.requests_for("/data").len(), 1);
    assert!(
        engine.dump_dom().contains("hello-fetch"),
        "{}",
        engine.dump_dom()
    );
    assert!(
        engine.dump_dom().contains(">blocked<"),
        "{}",
        engine.dump_dom()
    );
    assert_eq!(
        server.requests().len(),
        2,
        "only /fetch and /data hit the server"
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
