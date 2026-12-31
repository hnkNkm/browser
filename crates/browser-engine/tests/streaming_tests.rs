#![cfg(feature = "js-engine")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use browser_common::{EngineToUi, TabId, UiToEngine};
use browser_engine::{EngineConfig, PageEngine, TabWorker};
use browser_storage::{Config, JsMode};
use support::{TestResponse, TestServer, make_engine};

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(0))
        .unwrap_or(0)
}

fn js_config() -> Config {
    let mut config = Config::default();
    config.javascript.mode = JsMode::Enabled;
    config.javascript.max_execution_ms = 400;
    config
}

fn lock_mutex<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

#[derive(Clone)]
struct Gate(Arc<(Mutex<bool>, Condvar)>);

impl Gate {
    fn new() -> Self {
        Self(Arc::new((Mutex::new(false), Condvar::new())))
    }

    fn wait(&self, timeout: Duration) {
        let (lock, condvar) = &*self.0;
        let guard = lock_mutex(lock);
        let _ = condvar.wait_timeout_while(guard, timeout, |open| !*open);
    }

    fn open(&self) {
        let (lock, condvar) = &*self.0;
        *lock_mutex(lock) = true;
        condvar.notify_all();
    }
}

struct StreamServer {
    addr: SocketAddr,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl StreamServer {
    fn start(handler: impl Fn(&str, &mut TcpStream) + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let handler = Arc::new(handler);
        let thread_requests = Arc::clone(&requests);
        let thread_stop = Arc::clone(&stop);
        let join = thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
                        let handler = Arc::clone(&handler);
                        let requests = Arc::clone(&thread_requests);
                        thread::spawn(move || {
                            let Some(path) = read_request_path(&mut stream) else {
                                return;
                            };
                            lock_mutex(&requests).push(path.clone());
                            handler(&path, &mut stream);
                        });
                    }
                    Err(error) if error.kind() == ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            addr,
            requests,
            stop,
            join: Some(join),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }

    fn request_count(&self, path: &str) -> usize {
        lock_mutex(&self.requests)
            .iter()
            .filter(|request| request.as_str() == path)
            .count()
    }
}

impl Drop for StreamServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn read_request_path(stream: &mut TcpStream) -> Option<String> {
    let mut request = Vec::new();
    let mut buffer = [0u8; 1024];
    loop {
        let count = stream.read(&mut buffer).ok()?;
        if count == 0 {
            return None;
        }
        request.extend_from_slice(&buffer[..count]);
        if let Some(end) = request.windows(4).position(|window| window == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&request[..end]);
            let line = head.lines().next()?;
            let mut parts = line.split_whitespace();
            let _method = parts.next()?;
            let target = parts.next()?;
            return Some(target.split('?').next().unwrap_or(target).to_string());
        }
    }
}

fn start_chunked(stream: &mut TcpStream, content_type: &str, cors: bool) {
    let cors = if cors {
        "Access-Control-Allow-Origin: *\r\n"
    } else {
        ""
    };
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\n{cors}Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.flush();
}

fn write_chunk(stream: &mut TcpStream, data: &[u8]) {
    let head = format!("{:x}\r\n", data.len());
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(data);
    let _ = stream.write_all(b"\r\n");
    let _ = stream.flush();
}

fn end_chunks(stream: &mut TcpStream) {
    let _ = stream.write_all(b"0\r\n\r\n");
    let _ = stream.flush();
}

fn wait_for_dom(engine: &mut PageEngine, needle: &str, timeout_ms: u64) -> String {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let mut dom = engine.dump_dom();
    while !dom.contains(needle) && Instant::now() < deadline {
        let _ = engine.tick(now_ms());
        dom = engine.dump_dom();
        if dom.contains(needle) {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    dom
}

fn page_with_script(script: impl Into<String>) -> String {
    let script = script.into();
    format!(
        "<!doctype html><body><p id=\"out\">pending</p><p id=\"abortOut\">pending</p><p id=\"cancelOut\">pending</p><p id=\"preOut\">pending</p><script>{script}</script></body>"
    )
}

#[test]
fn js_streaming_fetch_delivers_first_chunk_before_response_finishes() {
    let gate = Gate::new();
    let server_gate = gate.clone();
    let server = StreamServer::start(move |path, stream| {
        if path == "/incremental" {
            start_chunked(stream, "text/plain; charset=utf-8", true);
            write_chunk(stream, b"first-");
            server_gate.wait(Duration::from_secs(3));
            write_chunk(stream, b"second");
            end_chunks(stream);
        }
    });
    let base = server.url("");
    let page = TestServer::start(move |_| {
        TestResponse::html(page_with_script(
            r#"
(async function () {
  try {
    const r = await fetch('__BASE__/incremental');
    const reader = r.body.getReader();
    const td = new TextDecoder();
    const first = await reader.read();
    const text = td.decode(first.value, { stream: true });
    document.getElementById('out').textContent = 'first:' + r.status + ':' + r.type + ':' + r.bodyUsed + ':' + text;
    let done = false;
    let rest = '';
    while (!done) {
      const next = await reader.read();
      if (next.done) done = true;
      else rest += td.decode(next.value, { stream: true });
    }
    rest += td.decode();
    document.getElementById('out').textContent = 'done:' + text + rest + ':' + r.bodyUsed;
  } catch (e) {
    document.getElementById('out').textContent = 'error:' + e.name + ':' + e.message;
  }
})();
"#
            .replace("__BASE__", &base),
        ))
    });
    let mut engine = make_engine(js_config());
    let _ = engine.navigate(page.url("/"), None);
    let dom = wait_for_dom(&mut engine, "first:200:cors:true:first-", 3000);
    assert!(dom.contains("first:200:cors:true:first-"), "{dom}");
    // The server is blocked on the gate, so the second chunk has not been sent
    // yet; the first chunk must already have reached JS.
    assert_eq!(server.request_count("/incremental"), 1);
    gate.open();
    let dom = wait_for_dom(&mut engine, "done:first-second:true", 3000);
    assert!(dom.contains("done:first-second:true"), "{dom}");
}

#[test]
fn js_streaming_fetch_binary_split_utf8_and_clone() {
    let server = StreamServer::start(|path, stream| match path {
        "/binary" => {
            start_chunked(stream, "application/octet-stream", true);
            write_chunk(stream, &[0x00, 0xFF, 0x10]);
            write_chunk(stream, &[0x41, 0x42]);
            end_chunks(stream);
        }
        "/split" => {
            start_chunked(stream, "text/plain; charset=utf-8", true);
            write_chunk(stream, &[0x68, 0xC3]);
            write_chunk(stream, &[0xA9, 0x20, 0xE4, 0xB8]);
            write_chunk(stream, &[0x96, 0xE7, 0x95, 0x8C]);
            end_chunks(stream);
        }
        _ => {}
    });
    let base = server.url("");
    let page = TestServer::start(move |_| {
        TestResponse::html(page_with_script(
            r#"
(async function () {
  try {
    const r = await fetch('__BASE__/binary');
    const c = r.clone();
    const a = new Uint8Array(await r.arrayBuffer());
    const b = new Uint8Array(await c.arrayBuffer());
    const eq = a.length === 5 && a[0] === 0 && a[1] === 255 && a[2] === 16 && a[3] === 65 && a[4] === 66 &&
      b.length === a.length && b[0] === 0 && b[4] === 66;
    const r2 = await fetch('__BASE__/split');
    const reader = r2.body.getReader();
    const td = new TextDecoder('utf-8');
    let text = '';
    for (;;) {
      const next = await reader.read();
      if (next.done) break;
      text += td.decode(next.value, { stream: true });
    }
    text += td.decode();
    document.getElementById('out').textContent = 'bin:' + eq + '|utf8:' + text + '|used:' + r.bodyUsed + ',' + c.bodyUsed + ',' + r2.bodyUsed;
  } catch (e) {
    document.getElementById('out').textContent = 'error:' + e.name + ':' + e.message;
  }
})();
"#
            .replace("__BASE__", &base),
        ))
    });
    let mut engine = make_engine(js_config());
    let _ = engine.navigate(page.url("/"), None);
    let dom = wait_for_dom(
        &mut engine,
        "bin:true|utf8:hé 世界|used:true,true,true",
        3000,
    );
    assert!(
        dom.contains("bin:true|utf8:hé 世界|used:true,true,true"),
        "{dom}"
    );
}

#[test]
fn js_streaming_fetch_abort_and_reader_cancel() {
    let gate_slow = Gate::new();
    let gate_cancel = Gate::new();
    let gate_headers = Gate::new();
    let server = StreamServer::start({
        let gate_slow = gate_slow.clone();
        let gate_cancel = gate_cancel.clone();
        let gate_headers = gate_headers.clone();
        move |path, stream| match path {
            "/slow" => {
                start_chunked(stream, "text/plain", true);
                write_chunk(stream, b"start");
                gate_slow.wait(Duration::from_secs(3));
                write_chunk(stream, b"later");
                end_chunks(stream);
            }
            "/cancel" => {
                start_chunked(stream, "text/plain", true);
                write_chunk(stream, b"start");
                gate_cancel.wait(Duration::from_secs(3));
                write_chunk(stream, b"later");
                end_chunks(stream);
            }
            "/slow-headers" => {
                gate_headers.wait(Duration::from_secs(3));
                start_chunked(stream, "text/plain", true);
                write_chunk(stream, b"late");
                end_chunks(stream);
            }
            _ => {}
        }
    });
    let base = server.url("");
    let page = TestServer::start(move |_| {
        TestResponse::html(page_with_script(
            r#"
(async function () {
  try {
    const ac = new AbortController();
    const r = await fetch('__BASE__/slow', { signal: ac.signal });
    const reader = r.body.getReader();
    const first = await reader.read();
    const td = new TextDecoder();
    const firstText = td.decode(first.value);
    ac.abort();
    let abortName = 'none';
    try { await reader.read(); } catch (e) { abortName = e.name; }
    document.getElementById('abortOut').textContent = 'abort:' + firstText + ':' + abortName + ':' + r.bodyUsed;
  } catch (e) {
    document.getElementById('abortOut').textContent = 'err:' + e.name + ':' + e.message;
  }
})();
(async function () {
  try {
    const r = await fetch('__BASE__/cancel');
    const reader = r.body.getReader();
    const first = await reader.read();
    const td = new TextDecoder();
    const text = td.decode(first.value);
    await reader.cancel('stop');
    let nextDone = 'none';
    try { const n = await reader.read(); nextDone = String(n.done); } catch (e) { nextDone = 'err:' + e.name; }
    document.getElementById('cancelOut').textContent = 'cancel:' + text + ':' + nextDone + ':' + r.bodyUsed;
  } catch (e) {
    document.getElementById('cancelOut').textContent = 'cancelerr:' + e.name + ':' + e.message;
  }
})();
(async function () {
  const ac = new AbortController();
  const p = fetch('__BASE__/slow-headers', { signal: ac.signal });
  setTimeout(function () { ac.abort(); }, 20);
  try {
    await p;
    document.getElementById('preOut').textContent = 'pre:resolved';
  } catch (e) {
    document.getElementById('preOut').textContent = 'preabort:' + e.name;
  }
})();
"#
            .replace("__BASE__", &base),
        ))
    });
    let mut engine = make_engine(js_config());
    let _ = engine.navigate(page.url("/"), None);
    let deadline = Instant::now() + Duration::from_millis(4000);
    let mut dom = engine.dump_dom();
    while Instant::now() < deadline {
        let _ = engine.tick(now_ms());
        dom = engine.dump_dom();
        if dom.contains("abort:start:AbortError:true")
            && dom.contains("cancel:start:true:true")
            && dom.contains("preabort:AbortError")
        {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    gate_slow.open();
    gate_cancel.open();
    gate_headers.open();
    assert!(dom.contains("abort:start:AbortError:true"), "{dom}");
    assert!(dom.contains("cancel:start:true:true"), "{dom}");
    assert!(dom.contains("preabort:AbortError"), "{dom}");
}

#[test]
fn js_streaming_fetch_enforces_cors_and_csp() {
    // CORS: the stream server omits Access-Control-Allow-Origin.
    let server = StreamServer::start(|path, stream| {
        if path == "/nocors" {
            start_chunked(stream, "text/plain", false);
            write_chunk(stream, b"bad");
            end_chunks(stream);
        }
    });
    let base = server.url("");
    let page = TestServer::start(move |_| {
        TestResponse::html(page_with_script(
            r#"
fetch('__BASE__/nocors')
  .then(function (r) { return r.text().then(function (t) { document.getElementById('out').textContent = 'resolved:' + r.status + ':' + t; }); })
  .catch(function (e) { document.getElementById('out').textContent = 'cors:' + e.name + ':' + e.message; });
"#
            .replace("__BASE__", &base),
        ))
    });
    let mut engine = make_engine(js_config());
    let _ = engine.navigate(page.url("/"), None);
    let dom = wait_for_dom(&mut engine, "cors:TypeError", 3000);
    assert!(dom.contains("cors:TypeError"), "{dom}");
    assert_eq!(server.request_count("/nocors"), 1);

    // CSP: connect-src 'none' blocks the streaming fetch before any socket.
    let csp_page = TestServer::start(|request| {
        match request.path() {
        "/data" => TestResponse::bytes(b"data".to_vec(), "text/plain"),
        _ => TestResponse::html(page_with_script(
            r#"
fetch('/data')
  .then(function (r) { return r.text().then(function (t) { document.getElementById('out').textContent = 'csp-resolved:' + t; }); })
  .catch(function (e) { document.getElementById('out').textContent = 'csp:' + e.name; });
"#,
        ))
        .with_header(
            "Content-Security-Policy",
            "script-src 'self' 'unsafe-inline'; connect-src 'none'",
        ),
    }
    });
    let mut engine = make_engine(js_config());
    let _ = engine.navigate(csp_page.url("/"), None);
    let dom = wait_for_dom(&mut engine, "csp:TypeError", 3000);
    assert!(dom.contains("csp:TypeError"), "{dom}");
}

#[test]
fn js_streaming_fetch_honors_redirect_modes() {
    let page = TestServer::start(|request| match request.path() {
        "/redirect" => TestResponse {
            status: 302,
            content_type: "text/plain".to_string(),
            headers: vec![("Location".to_string(), "/final".to_string())],
            body: Vec::new(),
        },
        "/final" => TestResponse::bytes(b"final".to_vec(), "text/plain"),
        _ => TestResponse::html(page_with_script(
            r#"
const pending = [
  fetch('/redirect').then(function (r) {
    return r.text().then(function (t) { return 'follow:' + r.status + ':' + r.redirected + ':' + t; });
  }).catch(function (e) { return 'follow-err:' + e.name; }),
  fetch('/redirect', { redirect: 'manual' }).then(function (r) {
    return 'manual:' + r.status + ':' + r.type + ':' + r.redirected;
  }).catch(function (e) { return 'manual-err:' + e.name; }),
  fetch('/redirect', { redirect: 'error' }).then(function (r) {
    return 'error-resolved:' + r.status;
  }).catch(function (e) { return 'error-err:' + e.name; }),
];
Promise.all(pending).then(function (values) {
  document.getElementById('out').textContent = values.join('|');
});
"#,
        )),
    });
    let mut engine = make_engine(js_config());
    let _ = engine.navigate(page.url("/"), None);
    let dom = wait_for_dom(
        &mut engine,
        "follow:200:true:final|manual:0:opaqueredirect:true|error-err:TypeError",
        3000,
    );
    assert!(
        dom.contains("follow:200:true:final|manual:0:opaqueredirect:true|error-err:TypeError"),
        "{dom}"
    );
}

#[test]
fn worker_streaming_fetch_updates_title_without_manual_ticks() {
    let page = TestServer::start(|request| match request.path() {
        "/data" => TestResponse::bytes(b"worker-fetch".to_vec(), "text/plain"),
        _ => TestResponse::html(
            "<title>Start</title><script>fetch('/data').then(function (r) { return r.text(); }).then(function (t) { document.title = 'Got:' + t; });</script>",
        ),
    });
    let config = js_config();
    let net = support::make_net(&config);
    let engine_cfg = EngineConfig::from_config(config);
    let worker = TabWorker::spawn(TabId(2), engine_cfg, net, None);
    worker
        .commands
        .send(UiToEngine::Navigate {
            tab_id: TabId(2),
            url: page.url("/"),
            referrer: None,
        })
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut title = None;
    while Instant::now() < deadline && title.as_deref() != Some("Got:worker-fetch") {
        match worker.events.recv_timeout(Duration::from_millis(100)) {
            Ok(EngineToUi::TitleChanged { title: value, .. }) => title = Some(value),
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    assert_eq!(title.as_deref(), Some("Got:worker-fetch"));
    let _ = worker
        .commands
        .send(UiToEngine::CloseTab { tab_id: TabId(2) });
    worker.shutdown();
}
