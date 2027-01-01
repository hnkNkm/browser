//! Local-server integration tests for the network client, cache, cookies and
//! download manager. No external network access is used.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::convert::Infallible;
use std::future::Future;
use std::io::{Read, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use browser_blocker::BlockerEngine;
use browser_common::url::origin_of;
use browser_common::{ResourceType, SecurityState, Url};
use browser_storage::{CookieRecord, DownloadStatus as StorageDownloadStatus, Storage};
use bytes::Bytes;
use flate2::Compression;
use flate2::write::GzEncoder;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::download::{DownloadEvent, DownloadManager, DownloadState, DownloadStatusSnapshot};
use crate::{
    CancellationToken, CorsMode, CorsRequest, CredentialsMode, FetchRequest, HttpMethod, NetClient,
    NetConfig, NetError, RedirectMode,
};

type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;
type Handler = Arc<dyn Fn(RecordedRequest) -> BoxFuture<Response<Full<Bytes>>> + Send + Sync>;

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "browser-net-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug, Clone)]
struct RecordedRequest {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl RecordedRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

struct TestServer {
    addr: SocketAddr,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    connections: Arc<AtomicUsize>,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl TestServer {
    fn start(handler: Handler) -> Self {
        let requests: Arc<Mutex<Vec<RecordedRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let connections = Arc::new(AtomicUsize::new(0));
        let (addr_tx, addr_rx) = std::sync::mpsc::channel::<SocketAddr>();
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        let reqs = Arc::clone(&requests);
        let conns = Arc::clone(&connections);
        let thread = std::thread::spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            runtime.block_on(async move {
                let Ok(listener) = TcpListener::bind("127.0.0.1:0").await else {
                    return;
                };
                let Ok(addr) = listener.local_addr() else {
                    return;
                };
                let _ = addr_tx.send(addr);
                let mut shutdown_rx = shutdown_rx;
                loop {
                    tokio::select! {
                        _ = &mut shutdown_rx => break,
                        accepted = listener.accept() => {
                            let Ok((stream, _)) = accepted else { break; };
                            conns.fetch_add(1, Ordering::SeqCst);
                            let reqs = Arc::clone(&reqs);
                            let handler = Arc::clone(&handler);
                            tokio::spawn(async move {
                                let service = service_fn(move |req: Request<Incoming>| {
                                    let reqs = Arc::clone(&reqs);
                                    let handler = Arc::clone(&handler);
                                    async move {
                                        let method = req.method().as_str().to_string();
                                        let target = req.uri().to_string();
                                        let headers = req
                                            .headers()
                                            .iter()
                                            .map(|(name, value)| {
                                                (
                                                    name.as_str().to_string(),
                                                    String::from_utf8_lossy(value.as_bytes())
                                                        .into_owned(),
                                                )
                                            })
                                            .collect();
                                        let body = req
                                            .into_body()
                                            .collect()
                                            .await
                                            .map(|collected| collected.to_bytes().to_vec())
                                            .unwrap_or_default();
                                        let recorded = RecordedRequest {
                                            method,
                                            target,
                                            headers,
                                            body,
                                        };
                                        if let Ok(mut list) = reqs.lock() {
                                            list.push(recorded.clone());
                                        }
                                        let response = handler(recorded).await;
                                        Ok::<_, Infallible>(response)
                                    }
                                });
                                let _ = hyper::server::conn::http1::Builder::new()
                                    .serve_connection(TokioIo::new(stream), service)
                                    .await;
                            });
                        }
                    }
                }
            });
        });
        let addr = addr_rx.recv().unwrap();
        Self {
            addr,
            requests,
            connections,
            shutdown: Some(shutdown_tx),
            thread: Some(thread),
        }
    }

    fn url(&self, path: &str) -> Url {
        Url::parse(&format!("http://{}{}", self.addr, path)).unwrap()
    }

    fn request_count(&self) -> usize {
        self.requests
            .lock()
            .map(|requests| requests.len())
            .unwrap_or(0)
    }

    fn recorded(&self) -> Vec<RecordedRequest> {
        self.requests
            .lock()
            .map(|requests| requests.clone())
            .unwrap_or_default()
    }

    fn recorded_for(&self, target: &str) -> Vec<RecordedRequest> {
        self.recorded()
            .into_iter()
            .filter(|request| request.target == target)
            .collect()
    }

    fn connection_count(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Minimal local server that sends response headers and then either stalls
/// forever (`/stall`) or drips a chunked body (`/drip`).
struct DripServer {
    addr: SocketAddr,
    started: std::sync::mpsc::Receiver<()>,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl DripServer {
    fn start() -> Self {
        let (addr_tx, addr_rx) = std::sync::mpsc::channel::<SocketAddr>();
        let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        let thread = std::thread::spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            runtime.block_on(async move {
                let Ok(listener) = TcpListener::bind("127.0.0.1:0").await else {
                    return;
                };
                let Ok(addr) = listener.local_addr() else {
                    return;
                };
                let _ = addr_tx.send(addr);
                let mut shutdown_rx = shutdown_rx;
                loop {
                    tokio::select! {
                        _ = &mut shutdown_rx => break,
                        accepted = listener.accept() => {
                            let Ok((mut stream, _)) = accepted else { break; };
                            let started_tx = started_tx.clone();
                            tokio::spawn(async move {
                                let mut request = Vec::new();
                                let mut buffer = [0u8; 1024];
                                loop {
                                    match stream.read(&mut buffer).await {
                                        Ok(0) => return,
                                        Ok(read) => {
                                            request.extend_from_slice(&buffer[..read]);
                                            if request
                                                .windows(4)
                                                .any(|window| window == b"\r\n\r\n")
                                            {
                                                break;
                                            }
                                        }
                                        Err(_) => return,
                                    }
                                }
                                let stalled = request.starts_with(b"GET /stall");
                                let headers = b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
                                if stream.write_all(headers).await.is_err() {
                                    return;
                                }
                                if stalled {
                                    let _ = started_tx.send(());
                                    tokio::time::sleep(Duration::from_secs(30)).await;
                                    return;
                                }
                                if stream.write_all(b"5\r\nhello\r\n").await.is_err() {
                                    return;
                                }
                                let _ = stream.flush().await;
                                let _ = started_tx.send(());
                                for _ in 0..200 {
                                    tokio::time::sleep(Duration::from_millis(50)).await;
                                    if stream.write_all(b"5\r\nhello\r\n").await.is_err() {
                                        return;
                                    }
                                    let _ = stream.flush().await;
                                }
                            });
                        }
                    }
                }
            });
        });
        let addr = addr_rx.recv().unwrap();
        Self {
            addr,
            started: started_rx,
            shutdown: Some(shutdown_tx),
            thread: Some(thread),
        }
    }

    fn url(&self, path: &str) -> Url {
        Url::parse(&format!("http://{}{}", self.addr, path)).unwrap()
    }

    fn wait_for_response(&self) {
        self.started
            .recv_timeout(Duration::from_secs(5))
            .expect("server did not start its response");
    }
}

impl Drop for DripServer {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn reply(status: u16, headers: &[(&str, &str)], body: impl Into<Bytes>) -> Response<Full<Bytes>> {
    let mut builder = Response::builder().status(status);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    builder.body(Full::new(body.into())).unwrap()
}

fn handler_sync<F>(f: F) -> Handler
where
    F: Fn(RecordedRequest) -> Response<Full<Bytes>> + Send + Sync + 'static,
{
    Arc::new(move |req| {
        let response = f(req);
        Box::pin(async move { response })
    })
}

fn client_config(cache_dir: Option<PathBuf>) -> NetConfig {
    NetConfig {
        memory_cache_bytes: 2 * 1024 * 1024,
        disk_cache_bytes: if cache_dir.is_some() {
            8 * 1024 * 1024
        } else {
            0
        },
        cache_dir,
        connect_timeout_ms: 2_000,
        request_timeout_ms: 5_000,
        ..NetConfig::default()
    }
}

fn gzip_bytes(data: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

fn wait_for_terminal(manager: &DownloadManager, id: crate::DownloadId) -> DownloadStatusSnapshot {
    for _ in 0..1_000 {
        if let Some(snapshot) = manager.status(id)
            && snapshot.state != DownloadState::InProgress
        {
            return snapshot;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("download did not finish in time");
}

// ---------------------------------------------------------------------------
// Basic fetching, headers and connection pooling
// ---------------------------------------------------------------------------

#[test]
fn fetch_basic_request_headers_and_local_security() {
    let server = TestServer::start(handler_sync(|_| {
        reply(
            200,
            &[
                ("Content-Type", "text/html; charset=UTF-8"),
                ("X-Test", "yes"),
            ],
            "<h1>hello</h1>",
        )
    }));
    let client = NetClient::new(client_config(None)).unwrap();
    let url = server.url("/hello?x=1");
    let response = client
        .fetch_blocking(FetchRequest::document(url.clone()))
        .unwrap();

    assert_eq!(response.status, 200);
    assert_eq!(response.url, url);
    assert_eq!(response.body, b"<h1>hello</h1>");
    assert_eq!(response.content_type.as_deref(), Some("text/html"));
    assert_eq!(response.charset.as_deref(), Some("UTF-8"));
    assert_eq!(response.mime(), "text/html");
    assert_eq!(response.header("x-test"), Some("yes"));
    assert_eq!(response.security, SecurityState::Local);
    assert!(!response.is_third_party);
    assert!(!response.from_cache);
    assert!(!response.https_fallback);

    let recorded = server.recorded();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].method, "GET");
    assert_eq!(recorded[0].target, "/hello?x=1");
    assert_eq!(
        recorded[0].header("user-agent"),
        Some(client.config().user_agent.as_str())
    );
    assert_eq!(recorded[0].header("dnt"), Some("1"));
    let accept_encoding = recorded[0].header("accept-encoding").unwrap_or("");
    assert!(accept_encoding.contains("gzip"));
    assert!(accept_encoding.contains("deflate"));
    assert!(accept_encoding.contains("br"));
    let host = server.addr.to_string();
    assert_eq!(recorded[0].header("host"), Some(host.as_str()));
    assert_eq!(recorded[0].header("cookie"), None);
    // Localhost is exempt from HTTPS-First: exactly one plain connection.
    assert_eq!(server.connection_count(), 1);
}

#[test]
fn transport_initializes_tls_lazily() {
    let server = TestServer::start(handler_sync(|_| reply(200, &[], "plain")));
    let client = NetClient::new(client_config(None)).unwrap();
    assert!(
        !client.tls_initialized(),
        "constructing NetClient must not load the TLS root store"
    );
    let response = client
        .fetch_blocking(FetchRequest::document(server.url("/plain")))
        .unwrap();
    assert_eq!(response.status, 200);
    assert!(
        !client.tls_initialized(),
        "plain HTTP requests must not initialize TLS"
    );
}

#[test]
fn async_fetch_works_on_a_caller_runtime() {
    let server = TestServer::start(handler_sync(|_| reply(200, &[], "async-ok")));
    let client = NetClient::new(client_config(None)).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let response = runtime
        .block_on(client.fetch(FetchRequest::get(server.url("/async"))))
        .unwrap();
    assert_eq!(response.body, b"async-ok");
}

#[test]
fn fetch_blocking_is_safe_inside_a_tokio_runtime() {
    let server = TestServer::start(handler_sync(|_| reply(200, &[], "inside")));
    let client = NetClient::new(client_config(None)).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let response = runtime
        .block_on(async move {
            let task = tokio::spawn(async move {
                client.fetch_blocking(FetchRequest::get(server.url("/inside")))
            });
            task.await.unwrap()
        })
        .unwrap();
    assert_eq!(response.body, b"inside");
}

#[test]
fn keep_alive_connection_pool_reuses_connections() {
    let server = TestServer::start(handler_sync(|req| {
        reply(
            200,
            &[("Cache-Control", "no-store")],
            req.target.into_bytes(),
        )
    }));
    let client = NetClient::new(client_config(None)).unwrap();
    let first = client
        .fetch_blocking(FetchRequest::get(server.url("/a")))
        .unwrap();
    let second = client
        .fetch_blocking(FetchRequest::get(server.url("/b")))
        .unwrap();
    assert_eq!(first.body, b"/a");
    assert_eq!(second.body, b"/b");
    assert_eq!(server.request_count(), 2);
    assert_eq!(server.connection_count(), 1);
}

// ---------------------------------------------------------------------------
// POST, redirects and security restrictions
// ---------------------------------------------------------------------------

#[test]
fn post_and_redirect_method_rules() {
    let server = TestServer::start(handler_sync(|req| match req.target.as_str() {
        "/echo" => {
            let body = format!(
                "{}|{}|{}",
                req.method,
                req.header("content-type").unwrap_or(""),
                String::from_utf8_lossy(&req.body)
            );
            reply(200, &[("Content-Type", "text/plain")], body.into_bytes())
        }
        "/r302" => reply(302, &[("Location", "/echo")], ""),
        "/r303" => reply(303, &[("Location", "/echo")], ""),
        "/r307" => reply(307, &[("Location", "/echo")], ""),
        "/r308" => reply(308, &[("Location", "/echo")], ""),
        "/loop" => reply(302, &[("Location", "/loop")], ""),
        "/to-file" => reply(302, &[("Location", "file:///etc/passwd")], ""),
        "/to-about" => reply(302, &[("Location", "about:blank")], ""),
        "/chain/0" => reply(200, &[], "end"),
        "/chain/1" => reply(302, &[("Location", "/chain/0")], ""),
        "/chain/2" => reply(302, &[("Location", "/chain/1")], ""),
        "/chain/3" => reply(302, &[("Location", "/chain/2")], ""),
        _ => reply(404, &[], "not found"),
    }));
    let client = NetClient::new(client_config(None)).unwrap();

    let post_body = b"a=1&b=2".to_vec();
    let content_type = "application/x-www-form-urlencoded";

    let response = client
        .fetch_blocking(FetchRequest::get(server.url("/r302")))
        .unwrap();
    assert_eq!(response.url, server.url("/echo"));
    assert_eq!(response.body, b"GET||");

    for path in ["/r302", "/r303"] {
        let response = client
            .fetch_blocking(FetchRequest::post(
                server.url(path),
                post_body.clone(),
                content_type,
            ))
            .unwrap();
        assert_eq!(response.url, server.url("/echo"));
        assert_eq!(response.body, b"GET||");
    }

    for path in ["/r307", "/r308"] {
        let response = client
            .fetch_blocking(FetchRequest::post(
                server.url(path),
                post_body.clone(),
                content_type,
            ))
            .unwrap();
        assert_eq!(
            response.body,
            format!("POST|{content_type}|a=1&b=2").as_bytes()
        );
    }

    let error = client
        .fetch_blocking(FetchRequest::get(server.url("/loop")))
        .unwrap_err();
    assert!(matches!(error, NetError::Network(message) if message.contains("loop")));

    let error = client
        .fetch_blocking(FetchRequest::get(server.url("/to-file")))
        .unwrap_err();
    assert!(matches!(error, NetError::Security(_)));

    let error = client
        .fetch_blocking(FetchRequest::get(server.url("/to-about")))
        .unwrap_err();
    assert!(matches!(error, NetError::Security(_)));

    // Redirect limit: 2 redirects allowed, the third fails.
    let limited = NetClient::new(NetConfig {
        max_redirects: 2,
        ..client_config(None)
    })
    .unwrap();
    let response = limited
        .fetch_blocking(FetchRequest::get(server.url("/chain/2")))
        .unwrap();
    assert_eq!(response.body, b"end");
    assert_eq!(response.url, server.url("/chain/0"));
    let error = limited
        .fetch_blocking(FetchRequest::get(server.url("/chain/3")))
        .unwrap_err();
    assert!(matches!(error, NetError::Network(message) if message.contains("redirects")));
}

// ---------------------------------------------------------------------------
// Blocker integration
// ---------------------------------------------------------------------------

#[test]
fn blocker_blocks_before_any_socket_and_allowlist_works() {
    let server = TestServer::start(handler_sync(|_| reply(200, &[], "allowed")));
    let rules = "||127.0.0.1^\n##.ad-slot\nexample.com##.promo\n";
    let engine = BlockerEngine::from_rules_text(rules).unwrap();
    let client = NetClient::with_blocker(client_config(None), engine, None).unwrap();

    let error = client
        .fetch_blocking(
            FetchRequest::get(server.url("/ads.js")).with_resource_type(ResourceType::Script),
        )
        .unwrap_err();
    assert!(matches!(error, NetError::Blocked { rule_id: Some(_) }));
    assert_eq!(server.connection_count(), 0);
    assert_eq!(server.request_count(), 0);

    assert_eq!(client.blocker_rule_count(), 3);
    assert_eq!(client.blocker().rule_count(), 3);
    let css = client.cosmetic_css_for("example.com");
    assert!(css.contains(".ad-slot"));
    assert!(css.contains(".promo"));
    assert!(css.contains("display: none !important"));
    assert_eq!(
        client.cosmetic_css_for("other.test"),
        ".ad-slot { display: none !important; }"
    );

    client.set_host_allowlisted("127.0.0.1", true);
    assert!(client.is_host_allowlisted("127.0.0.1"));
    let response = client
        .fetch_blocking(FetchRequest::get(server.url("/allowed")))
        .unwrap();
    assert_eq!(response.body, b"allowed");
    assert_eq!(server.connection_count(), 1);

    // Built-in rules are compiled when no explicit blocker is supplied.
    let builtin = NetClient::new(client_config(None)).unwrap();
    assert!(builtin.blocker_rule_count() > 0);
    let error = builtin
        .fetch_blocking(
            FetchRequest::get(Url::parse("https://doubleclick.net/ad.js").unwrap())
                .with_resource_type(ResourceType::Script)
                .with_source_url(Url::parse("https://example.com/").unwrap()),
        )
        .unwrap_err();
    assert!(matches!(error, NetError::Blocked { .. }));
}

#[test]
fn frame_requests_use_html_accept_referer_and_document_blocker_rules() {
    let server = TestServer::start(handler_sync(|_| {
        reply(
            200,
            &[("Content-Type", "text/html; charset=Shift_JIS")],
            "<frameset></frameset>",
        )
    }));
    let rules = "/subdoc$subdocument\n/denied$document\n";
    let engine = BlockerEngine::from_rules_text(rules).unwrap();
    let client = NetClient::with_blocker(client_config(None), engine, None).unwrap();
    let parent = server.url("/parent");
    let response = client
        .fetch_blocking(
            FetchRequest::frame(server.url("/child"))
                .with_source_url(parent.clone())
                .with_referrer(parent.clone()),
        )
        .unwrap();
    assert_eq!(response.body, b"<frameset></frameset>");
    assert_eq!(response.content_type.as_deref(), Some("text/html"));
    assert_eq!(response.charset.as_deref(), Some("Shift_JIS"));

    let recorded = server.recorded();
    assert_eq!(recorded.len(), 1);
    assert_eq!(
        recorded[0].header("accept"),
        Some("text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8")
    );
    assert_eq!(recorded[0].header("referer"), Some(parent.as_str()));

    // `$subdocument` and `$document` rules both block frame documents before I/O.
    for path in ["/subdoc", "/denied"] {
        let error = client
            .fetch_blocking(FetchRequest::frame(server.url(path)).with_source_url(parent.clone()))
            .unwrap_err();
        assert!(matches!(error, NetError::Blocked { .. }), "path {path}");
    }
    assert_eq!(server.request_count(), 1);
}

// ---------------------------------------------------------------------------
// Cookies
// ---------------------------------------------------------------------------

#[test]
fn cookies_set_send_redirect_and_third_party_policy() {
    let server = TestServer::start(handler_sync(|req| match req.target.as_str() {
        "/set" => reply(
            200,
            &[
                ("Set-Cookie", "a=1; Path=/"),
                ("Set-Cookie", "b=2; Path=/; HttpOnly; Max-Age=3600"),
                ("Set-Cookie", "sec=3; Path=/; Secure"),
            ],
            "set",
        ),
        "/set-redirect" => reply(
            302,
            &[("Location", "/check"), ("Set-Cookie", "r=9; Path=/")],
            "",
        ),
        "/check" => reply(
            200,
            &[("Cache-Control", "no-store")],
            req.header("cookie")
                .unwrap_or("none")
                .to_string()
                .into_bytes(),
        ),
        _ => reply(404, &[], "missing"),
    }));
    let client = NetClient::new(client_config(None)).unwrap();

    let response = client
        .fetch_blocking(FetchRequest::get(server.url("/set")))
        .unwrap();
    assert_eq!(response.status, 200);

    let response = client
        .fetch_blocking(FetchRequest::get(server.url("/check")))
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&response.body), "a=1; b=2");

    // Third-party cookies are blocked by default.
    let response = client
        .fetch_blocking(
            FetchRequest::get(server.url("/check"))
                .with_source_url(Url::parse("https://other.example/").unwrap()),
        )
        .unwrap();
    assert!(response.is_third_party);
    assert_eq!(response.body, b"none");

    // Cookies set on a redirect response are attached to the next hop.
    let response = client
        .fetch_blocking(FetchRequest::get(server.url("/set-redirect")))
        .unwrap();
    let body = String::from_utf8_lossy(&response.body).into_owned();
    assert!(body.contains("a=1"));
    assert!(body.contains("b=2"));
    assert!(body.contains("r=9"));
    assert!(!body.contains("sec=3"));

    let check_requests = server.recorded_for("/check");
    let cookie_headers: Vec<&str> = check_requests
        .iter()
        .filter_map(|request| request.header("cookie"))
        .collect();
    assert_eq!(cookie_headers.len(), 2);
    assert_eq!(cookie_headers[0], "a=1; b=2");
    assert!(cookie_headers[1].contains("r=9"));
}

#[test]
fn manual_redirect_response_does_not_store_cookies() {
    let server = TestServer::start(handler_sync(|req| match req.target.as_str() {
        "/manual" => reply(
            301,
            &[("Location", "/check"), ("Set-Cookie", "manual=1; Path=/")],
            "",
        ),
        "/check" => reply(
            200,
            &[("Cache-Control", "no-store")],
            req.header("cookie")
                .unwrap_or("none")
                .to_string()
                .into_bytes(),
        ),
        _ => reply(404, &[], "missing"),
    }));
    let client = NetClient::new(client_config(None)).unwrap();
    let response = client
        .fetch_blocking(
            FetchRequest::get(server.url("/manual")).with_redirect_mode(RedirectMode::Manual),
        )
        .unwrap();
    assert_eq!(response.status, 301);
    // Like Chrome's opaque redirect response, Set-Cookie on a manual redirect
    // must not enter the cookie jar.
    let response = client
        .fetch_blocking(FetchRequest::get(server.url("/check")))
        .unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(String::from_utf8_lossy(&response.body), "none");
}

#[test]
fn persistent_cookies_roundtrip_through_storage() {
    let server = TestServer::start(handler_sync(|req| match req.target.as_str() {
        "/set" => reply(
            200,
            &[
                ("Set-Cookie", "persist=yes; Path=/; Max-Age=3600"),
                ("Set-Cookie", "session=no; Path=/"),
            ],
            "ok",
        ),
        _ => reply(
            200,
            &[],
            req.header("cookie")
                .unwrap_or("none")
                .to_string()
                .into_bytes(),
        ),
    }));
    let temp = TempDir::new("cookie-storage");
    let db_path = temp.path().join("browser.sqlite3");

    {
        let storage = Storage::open(&db_path).unwrap();
        let client = NetClient::with_storage(client_config(None), storage).unwrap();
        let response = client
            .fetch_blocking(FetchRequest::get(server.url("/set")))
            .unwrap();
        assert_eq!(response.status, 200);
    }
    {
        let storage = Storage::open(&db_path).unwrap();
        let stored = storage.cookies_for_host("127.0.0.1").unwrap();
        assert!(stored.iter().any(|cookie| cookie.name == "persist"));
        assert!(!stored.iter().any(|cookie| cookie.name == "session"));

        let client = NetClient::with_storage(client_config(None), storage).unwrap();
        let response = client
            .fetch_blocking(FetchRequest::get(server.url("/check")))
            .unwrap();
        assert_eq!(response.body, b"persist=yes");
    }
}

#[test]
fn concurrent_async_fetches_hydrate_and_persist_cookies() {
    let server = TestServer::start(handler_sync(|req| match req.target.as_str() {
        "/set/1" => reply(200, &[("Set-Cookie", "c1=v1; Path=/; Max-Age=3600")], "ok"),
        "/set/2" => reply(200, &[("Set-Cookie", "c2=v2; Path=/; Max-Age=3600")], "ok"),
        "/set/3" => reply(200, &[("Set-Cookie", "c3=v3; Path=/; Max-Age=3600")], "ok"),
        _ => reply(
            200,
            &[],
            req.header("cookie")
                .unwrap_or("none")
                .to_string()
                .into_bytes(),
        ),
    }));
    let temp = TempDir::new("cookie-concurrent");
    let db_path = temp.path().join("browser.sqlite3");
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    {
        let storage = Storage::open(&db_path).unwrap();
        storage
            .upsert_cookie(&CookieRecord {
                host: "127.0.0.1".to_string(),
                path: "/".to_string(),
                name: "pre".to_string(),
                value: "loaded".to_string(),
                expires_at: Some(i64::try_from(now + 3600).unwrap_or(i64::MAX)),
                secure: false,
                http_only: false,
                same_site: "Lax".to_string(),
            })
            .unwrap();
    }
    let storage = Storage::open(&db_path).unwrap();
    let client = NetClient::with_storage(client_config(None), storage).unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let results = runtime.block_on(async {
        let mut tasks = Vec::new();
        for index in 1..=3 {
            let client = client.clone();
            let url = server.url(&format!("/set/{index}"));
            tasks.push(tokio::spawn(async move {
                client
                    .fetch(FetchRequest::get(url))
                    .await
                    .map(|response| response.body)
            }));
        }
        for _ in 0..3 {
            let client = client.clone();
            let url = server.url("/echo");
            tasks.push(tokio::spawn(async move {
                client
                    .fetch(FetchRequest::get(url))
                    .await
                    .map(|response| response.body)
            }));
        }
        let mut results = Vec::new();
        for task in tasks {
            results.push(task.await.unwrap().unwrap());
        }
        results
    });
    drop(runtime);
    drop(client);
    assert_eq!(results.len(), 6);
    assert!(results[3..].iter().all(|body| {
        let text = String::from_utf8_lossy(body);
        text.contains("pre=loaded")
    }));
    let storage = Storage::open(&db_path).unwrap();
    let stored = storage.cookies_for_host("127.0.0.1").unwrap();
    for name in ["c1", "c2", "c3", "pre"] {
        assert!(
            stored.iter().any(|cookie| cookie.name == name),
            "missing persisted cookie {name}"
        );
    }
}

#[test]
fn background_cookie_persistence_preserves_fifo_order_and_flushes_on_drop() {
    let server = TestServer::start(handler_sync(|req| {
        let index = req.target.trim_start_matches("/set/").to_string();
        let headers = [
            (
                "Set-Cookie",
                format!("c{index}=v{index}; Path=/; Max-Age=3600"),
            ),
            ("Set-Cookie", format!("last={index}; Path=/; Max-Age=3600")),
        ];
        let header_refs: Vec<(&str, &str)> = headers
            .iter()
            .map(|(name, value)| (*name, value.as_str()))
            .collect();
        reply(200, &header_refs, "ok")
    }));
    let temp = TempDir::new("cookie-order");
    let db_path = temp.path().join("browser.sqlite3");
    {
        let storage = Storage::open(&db_path).unwrap();
        let client = NetClient::with_storage(client_config(None), storage).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            for index in 1..=8 {
                let response = client
                    .fetch(FetchRequest::get(server.url(&format!("/set/{index}"))))
                    .await
                    .unwrap();
                assert_eq!(response.status, 200);
            }
        });
        // Dropping the client joins the background writer before returning.
    }
    let storage = Storage::open(&db_path).unwrap();
    let stored = storage.cookies_for_host("127.0.0.1").unwrap();
    for index in 1..=8 {
        let name = format!("c{index}");
        assert!(
            stored.iter().any(|cookie| cookie.name == name),
            "missing persisted cookie {name}"
        );
    }
    let last = stored
        .iter()
        .find(|cookie| cookie.name == "last")
        .expect("last cookie");
    assert_eq!(last.value, "8", "FIFO ordering must preserve last write");
}

#[test]
fn cookie_writer_coalesces_repeated_set_cookie_updates_and_deletions() {
    let server = TestServer::start(handler_sync(|req| {
        if req.target == "/delete" {
            return reply(
                200,
                &[("Set-Cookie", "shared=; Path=/; Max-Age=0")],
                "deleted",
            );
        }
        let batch: usize = req.target.trim_start_matches("/set/").parse().unwrap_or(0);
        let mut builder = Response::builder()
            .status(200)
            .header("Content-Type", "text/plain");
        for index in 0..10 {
            builder = builder.header(
                "Set-Cookie",
                format!("b{batch}c{index}=v; Path=/; Max-Age=3600"),
            );
        }
        for index in 0..5 {
            builder = builder.header(
                "Set-Cookie",
                format!("shared=v{batch}-{index}; Path=/; Max-Age=3600"),
            );
        }
        builder.body(Full::new(Bytes::from_static(b"ok"))).unwrap()
    }));
    let temp = TempDir::new("cookie-coalesce");
    let db_path = temp.path().join("browser.sqlite3");
    {
        let storage = Storage::open(&db_path).unwrap();
        let client = NetClient::with_storage(client_config(None), storage).unwrap();
        for batch in 0..40 {
            let response = client
                .fetch_blocking(FetchRequest::get(server.url(&format!("/set/{batch}"))))
                .unwrap();
            assert_eq!(response.status, 200);
        }
        let response = client
            .fetch_blocking(FetchRequest::get(server.url("/delete")))
            .unwrap();
        assert_eq!(response.status, 200);
    }
    let storage = Storage::open(&db_path).unwrap();
    let stored = storage.cookies_for_host("127.0.0.1").unwrap();
    assert_eq!(stored.len(), 400);
    assert!(stored.iter().any(|cookie| cookie.name == "b0c0"));
    assert!(stored.iter().any(|cookie| cookie.name == "b39c9"));
    assert!(
        !stored.iter().any(|cookie| cookie.name == "shared"),
        "deletion must win over earlier queued updates"
    );
}

#[test]
fn document_cookie_api_shares_jar_with_network_and_storage() {
    let server = TestServer::start(handler_sync(|req| match req.target.as_str() {
        "/set" => reply(
            200,
            &[
                ("Set-Cookie", "net=1; Path=/; Max-Age=3600"),
                ("Set-Cookie", "httponly=2; Path=/; HttpOnly; Max-Age=3600"),
                ("Set-Cookie", "session=3; Path=/"),
            ],
            "set",
        ),
        "/echo" => reply(
            200,
            &[],
            req.header("cookie")
                .unwrap_or("none")
                .to_string()
                .into_bytes(),
        ),
        _ => reply(404, &[], "missing"),
    }));
    let temp = TempDir::new("document-cookie");
    let db_path = temp.path().join("browser.sqlite3");
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    {
        let storage = Storage::open(&db_path).unwrap();
        let client = NetClient::with_storage(client_config(None), storage).unwrap();
        let page = server.url("/dir/page");
        assert_eq!(client.document_cookie(&page, now), "");
        assert!(client.set_document_cookie(&page, "doc=4; Max-Age=3600", now));
        assert!(client.set_document_cookie(&page, "root=5; Path=/; Max-Age=3600", now));
        assert!(client.set_document_cookie(&page, "script=6; Path=/; HttpOnly; Max-Age=3600", now));
        assert!(!client.set_document_cookie(&page, "bad=1; Path=/; SameSite=None", now));
        assert!(!client.set_document_cookie(&page, "bad name=1", now));

        let cookie = client.document_cookie(&page, now);
        assert!(cookie.contains("doc=4"), "{cookie}");
        assert!(cookie.contains("root=5"), "{cookie}");
        assert!(cookie.contains("script=6"), "{cookie}");
        // Default path is the request directory.
        assert!(
            !client
                .document_cookie(&server.url("/other"), now)
                .contains("doc=4")
        );

        // Network `Set-Cookie` is visible to script unless HttpOnly.
        let response = client
            .fetch_blocking(FetchRequest::get(server.url("/set")))
            .unwrap();
        assert_eq!(response.status, 200);
        let cookie = client.document_cookie(&server.url("/"), now);
        assert!(cookie.contains("net=1"), "{cookie}");
        assert!(cookie.contains("session=3"), "{cookie}");
        assert!(!cookie.contains("httponly=2"), "{cookie}");

        let response = client
            .fetch_blocking(FetchRequest::get(server.url("/echo")))
            .unwrap();
        let sent = String::from_utf8_lossy(&response.body).into_owned();
        for expected in ["net=1", "httponly=2", "session=3", "root=5"] {
            assert!(sent.contains(expected), "missing {expected} in {sent}");
        }
        // `doc=4` used the default path `/dir`, so it is not sent to `/echo`.
        assert!(!sent.contains("doc=4"), "{sent}");

        // Secure cookies require https and SameSite=None requires Secure.
        let https = Url::parse("https://example.test/a").unwrap();
        assert!(client.set_document_cookie(
            &https,
            "sec=1; Secure; SameSite=None; Max-Age=3600",
            now
        ));
        assert_eq!(client.document_cookie(&https, now), "sec=1");
        assert_eq!(
            client.document_cookie(&Url::parse("http://example.test/a").unwrap(), now),
            ""
        );
        assert!(!client.set_document_cookie(&https, "bad=1; SameSite=None", now));

        // Deletion through document.cookie removes the persistent row.
        assert!(client.set_document_cookie(&server.url("/"), "net=; Path=/; Max-Age=0", now));
        assert!(
            !client
                .document_cookie(&server.url("/"), now)
                .contains("net=1")
        );
    }
    {
        let storage = Storage::open(&db_path).unwrap();
        let client = NetClient::with_storage(client_config(None), storage).unwrap();
        let cookie = client.document_cookie(&server.url("/dir/page"), now);
        assert!(cookie.contains("doc=4"), "{cookie}");
        assert!(cookie.contains("root=5"), "{cookie}");
        assert!(cookie.contains("script=6"), "{cookie}");
        assert!(!cookie.contains("httponly=2"), "{cookie}");
        assert!(!cookie.contains("session=3"), "{cookie}");
        assert!(!cookie.contains("net=1"), "{cookie}");

        let response = client
            .fetch_blocking(FetchRequest::get(server.url("/echo")))
            .unwrap();
        let sent = String::from_utf8_lossy(&response.body).into_owned();
        assert!(sent.contains("httponly=2"), "{sent}");
        assert!(sent.contains("root=5"), "{sent}");
        assert!(!sent.contains("doc=4"), "{sent}");
        assert!(!sent.contains("session=3"), "{sent}");
        assert!(!sent.contains("net=1"), "{sent}");
    }
}

#[test]
fn net_client_is_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<NetClient>();
}

// ---------------------------------------------------------------------------
// CORS
// ---------------------------------------------------------------------------

#[test]
fn cors_simple_get_filters_headers_and_requires_acao() {
    let server = TestServer::start(handler_sync(|req| match req.target.as_str() {
        "/wild" => reply(
            200,
            &[
                ("Access-Control-Allow-Origin", "*"),
                ("Access-Control-Expose-Headers", "X-Custom"),
                ("X-Custom", "yes"),
                ("X-Hidden", "no"),
                ("Set-Cookie", "s=1; Path=/"),
                ("Content-Type", "text/plain"),
            ],
            "wild",
        ),
        "/missing" => reply(200, &[("Content-Type", "text/plain")], "no"),
        "/exact" => reply(
            200,
            &[
                ("Access-Control-Allow-Origin", "https://app.example"),
                ("Access-Control-Allow-Credentials", "true"),
                ("X-Custom", "yes"),
                ("Content-Type", "text/plain"),
            ],
            "exact",
        ),
        _ => reply(404, &[], "missing"),
    }));
    let client = NetClient::new(client_config(None)).unwrap();
    let app = "https://app.example";

    let wild = FetchRequest::get(server.url("/wild")).with_cors(CorsRequest::new(
        CorsMode::Cors,
        CredentialsMode::SameOrigin,
        app,
    ));
    let response = client.fetch_blocking(wild.clone()).unwrap();
    assert_eq!(response.body, b"wild");
    assert_eq!(response.header("x-custom"), Some("yes"));
    assert_eq!(response.header("x-hidden"), None);
    assert_eq!(response.header("set-cookie"), None);
    assert_eq!(response.content_type.as_deref(), Some("text/plain"));
    let recorded = server.recorded_for("/wild");
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].header("origin"), Some(app));
    assert_eq!(recorded[0].header("cookie"), None);

    // CORS responses bypass the shared cache for now.
    let _ = client.fetch_blocking(wild).unwrap();
    assert_eq!(server.recorded_for("/wild").len(), 2);

    let missing = FetchRequest::get(server.url("/missing")).with_cors(CorsRequest::new(
        CorsMode::Cors,
        CredentialsMode::SameOrigin,
        app,
    ));
    assert!(matches!(
        client.fetch_blocking(missing).unwrap_err(),
        NetError::Cors(_)
    ));

    let exact = FetchRequest::get(server.url("/exact")).with_cors(CorsRequest::new(
        CorsMode::Cors,
        CredentialsMode::Include,
        app,
    ));
    assert_eq!(client.fetch_blocking(exact).unwrap().body, b"exact");

    let wild_credentials = FetchRequest::get(server.url("/wild")).with_cors(CorsRequest::new(
        CorsMode::Cors,
        CredentialsMode::Include,
        app,
    ));
    assert!(matches!(
        client.fetch_blocking(wild_credentials).unwrap_err(),
        NetError::Cors(_)
    ));

    // Non-CORS requests keep raw headers and do not send Origin.
    let raw = client
        .fetch_blocking(FetchRequest::get(server.url("/wild")))
        .unwrap();
    assert_eq!(raw.header("x-hidden"), Some("no"));
    assert!(raw.header("set-cookie").is_some());
    assert_eq!(
        server
            .recorded_for("/wild")
            .last()
            .and_then(|req| req.header("origin")),
        None
    );
}

#[test]
fn cors_preflight_for_put_custom_headers_and_cache() {
    let server = TestServer::start(handler_sync(|req| match req.target.as_str() {
        "/api" | "/deny" => {
            if req.method == "OPTIONS" {
                if req.target == "/deny" {
                    reply(
                        204,
                        &[
                            ("Access-Control-Allow-Origin", "https://app.example"),
                            ("Access-Control-Allow-Methods", "GET"),
                            ("Access-Control-Allow-Headers", "content-type, x-token"),
                            ("Access-Control-Max-Age", "60"),
                        ],
                        "",
                    )
                } else {
                    reply(
                        204,
                        &[
                            ("Access-Control-Allow-Origin", "https://app.example"),
                            ("Access-Control-Allow-Methods", "PUT"),
                            ("Access-Control-Allow-Headers", "content-type, x-token"),
                            ("Access-Control-Max-Age", "60"),
                        ],
                        "",
                    )
                }
            } else if req.method == "PUT" {
                reply(
                    200,
                    &[
                        ("Access-Control-Allow-Origin", "https://app.example"),
                        ("Content-Type", "text/plain"),
                    ],
                    "put-ok",
                )
            } else {
                reply(405, &[], "no")
            }
        }
        _ => reply(404, &[], "missing"),
    }));
    let client = NetClient::new(client_config(None)).unwrap();
    let app = "https://app.example";
    let request = || {
        FetchRequest::get(server.url("/api"))
            .with_method(HttpMethod::Put)
            .with_body(b"{\"a\":1}".to_vec())
            .with_header("content-type", "application/json")
            .with_header("x-token", "secret")
            .with_cors(CorsRequest::new(
                CorsMode::Cors,
                CredentialsMode::SameOrigin,
                app,
            ))
    };
    let response = client.fetch_blocking(request()).unwrap();
    assert_eq!(response.body, b"put-ok");
    let requests = server.recorded_for("/api");
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].method, "OPTIONS");
    assert_eq!(
        requests[0].header("access-control-request-method"),
        Some("PUT")
    );
    let acrh = requests[0]
        .header("access-control-request-headers")
        .unwrap_or("");
    assert!(acrh.contains("content-type"), "{acrh}");
    assert!(acrh.contains("x-token"), "{acrh}");
    assert_eq!(requests[0].header("origin"), Some(app));
    assert_eq!(requests[0].header("cookie"), None);
    assert_eq!(requests[1].method, "PUT");
    assert_eq!(requests[1].header("x-token"), Some("secret"));
    assert_eq!(requests[1].header("content-type"), Some("application/json"));
    assert_eq!(requests[1].header("origin"), Some(app));
    assert_eq!(requests[1].body, b"{\"a\":1}");

    // Cached preflight: the second PUT skips OPTIONS.
    assert_eq!(client.fetch_blocking(request()).unwrap().body, b"put-ok");
    let requests = server.recorded_for("/api");
    assert_eq!(
        requests
            .iter()
            .filter(|req| req.method == "OPTIONS")
            .count(),
        1
    );
    assert_eq!(requests.iter().filter(|req| req.method == "PUT").count(), 2);

    // Denied preflight stops before the actual request.
    let denied = FetchRequest::get(server.url("/deny"))
        .with_method(HttpMethod::Put)
        .with_header("x-token", "secret")
        .with_cors(CorsRequest::new(
            CorsMode::Cors,
            CredentialsMode::SameOrigin,
            app,
        ));
    assert!(matches!(
        client.fetch_blocking(denied).unwrap_err(),
        NetError::Cors(_)
    ));
    let requests = server.recorded_for("/deny");
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "OPTIONS");
}

#[test]
fn cors_preflight_cache_separates_credentials() {
    let server = TestServer::start(handler_sync(|req| match req.target.as_str() {
        "/cred" => {
            if req.method == "OPTIONS" {
                reply(
                    204,
                    &[
                        ("Access-Control-Allow-Origin", "https://app.example"),
                        ("Access-Control-Allow-Credentials", "true"),
                        ("Access-Control-Allow-Methods", "PUT"),
                        ("Access-Control-Allow-Headers", "x-token"),
                        ("Access-Control-Max-Age", "60"),
                    ],
                    "",
                )
            } else {
                reply(
                    200,
                    &[
                        ("Access-Control-Allow-Origin", "https://app.example"),
                        ("Access-Control-Allow-Credentials", "true"),
                        ("Content-Type", "text/plain"),
                    ],
                    "cred-ok",
                )
            }
        }
        _ => reply(404, &[], "missing"),
    }));
    let client = NetClient::new(client_config(None)).unwrap();
    let app = "https://app.example";
    let request = |credentials| {
        FetchRequest::get(server.url("/cred"))
            .with_method(HttpMethod::Put)
            .with_header("x-token", "secret")
            .with_cors(CorsRequest::new(CorsMode::Cors, credentials, app))
    };
    assert_eq!(
        client
            .fetch_blocking(request(CredentialsMode::Include))
            .unwrap()
            .body,
        b"cred-ok"
    );
    assert_eq!(
        client
            .fetch_blocking(request(CredentialsMode::Omit))
            .unwrap()
            .body,
        b"cred-ok"
    );
    assert_eq!(
        client
            .fetch_blocking(request(CredentialsMode::Omit))
            .unwrap()
            .body,
        b"cred-ok"
    );
    let requests = server.recorded_for("/cred");
    assert_eq!(
        requests
            .iter()
            .filter(|req| req.method == "OPTIONS")
            .count(),
        2
    );
    assert_eq!(requests.iter().filter(|req| req.method == "PUT").count(), 3);
}

#[test]
fn cors_credentials_and_modes() {
    let server = TestServer::start(handler_sync(|req| match req.target.as_str() {
        "/set" => reply(200, &[("Set-Cookie", "sid=1; Path=/")], "set"),
        "/echo" => reply(
            200,
            &[
                ("Access-Control-Allow-Origin", "*"),
                ("Content-Type", "text/plain"),
            ],
            req.header("cookie")
                .unwrap_or("none")
                .to_string()
                .into_bytes(),
        ),
        "/cred" => reply(
            200,
            &[
                ("Access-Control-Allow-Origin", "https://app.example"),
                ("Access-Control-Allow-Credentials", "true"),
                ("Content-Type", "text/plain"),
            ],
            req.header("cookie")
                .unwrap_or("none")
                .to_string()
                .into_bytes(),
        ),
        _ => reply(404, &[], "missing"),
    }));
    let client = NetClient::new(client_config(None)).unwrap();
    let _ = client
        .fetch_blocking(FetchRequest::get(server.url("/set")))
        .unwrap();
    let target_origin = origin_of(&server.url("/")).unwrap();

    let omit = FetchRequest::get(server.url("/echo")).with_cors(CorsRequest::new(
        CorsMode::Cors,
        CredentialsMode::Omit,
        target_origin.clone(),
    ));
    assert_eq!(client.fetch_blocking(omit).unwrap().body, b"none");

    let same_origin = FetchRequest::get(server.url("/echo")).with_cors(CorsRequest::new(
        CorsMode::Cors,
        CredentialsMode::SameOrigin,
        target_origin.clone(),
    ));
    assert_eq!(client.fetch_blocking(same_origin).unwrap().body, b"sid=1");

    let include = FetchRequest::get(server.url("/cred")).with_cors(CorsRequest::new(
        CorsMode::Cors,
        CredentialsMode::Include,
        "https://app.example",
    ));
    assert_eq!(client.fetch_blocking(include).unwrap().status, 200);

    let wildcard_include = FetchRequest::get(server.url("/echo")).with_cors(CorsRequest::new(
        CorsMode::Cors,
        CredentialsMode::Include,
        "https://app.example",
    ));
    assert!(matches!(
        client.fetch_blocking(wildcard_include).unwrap_err(),
        NetError::Cors(_)
    ));

    // Same-origin mode rejects cross-origin requests before any I/O.
    let before = server.request_count();
    let blocked = FetchRequest::get(server.url("/echo")).with_cors(CorsRequest::new(
        CorsMode::SameOrigin,
        CredentialsMode::SameOrigin,
        "https://app.example",
    ));
    assert!(matches!(
        client.fetch_blocking(blocked).unwrap_err(),
        NetError::Cors(_)
    ));
    assert_eq!(server.request_count(), before);

    // Cross-origin no-cors GET yields an opaque response without Origin.
    let no_cors = FetchRequest::get(server.url("/echo")).with_cors(CorsRequest::new(
        CorsMode::NoCors,
        CredentialsMode::SameOrigin,
        "https://app.example",
    ));
    let response = client.fetch_blocking(no_cors).unwrap();
    assert_eq!(response.status, 0);
    assert!(response.headers.is_empty());
    assert!(response.body.is_empty());
    let last = server
        .recorded_for("/echo")
        .last()
        .cloned()
        .unwrap_or_else(|| panic!("no /echo request recorded"));
    assert_eq!(last.header("origin"), None);

    // no-cors rejects non-simple methods before I/O.
    let before = server.request_count();
    let no_cors_put = FetchRequest::get(server.url("/echo"))
        .with_method(HttpMethod::Put)
        .with_cors(CorsRequest::new(
            CorsMode::NoCors,
            CredentialsMode::SameOrigin,
            "https://app.example",
        ));
    assert!(matches!(
        client.fetch_blocking(no_cors_put).unwrap_err(),
        NetError::Cors(_)
    ));
    assert_eq!(server.request_count(), before);
}

#[test]
fn cors_redirects_are_validated_per_hop() {
    let other = TestServer::start(handler_sync(|req| match req.target.as_str() {
        "/final" => reply(
            200,
            &[
                ("Access-Control-Allow-Origin", "https://app.example"),
                ("Content-Type", "text/plain"),
            ],
            "final",
        ),
        "/final-noacao" => reply(200, &[("Content-Type", "text/plain")], "no"),
        "/final-wild" => reply(
            200,
            &[
                ("Access-Control-Allow-Origin", "*"),
                ("Content-Type", "text/plain"),
            ],
            "wild-final",
        ),
        _ => reply(404, &[], "missing"),
    }));
    let other_final = other.url("/final");
    let other_noacao = other.url("/final-noacao");
    let other_wild = other.url("/final-wild");
    let server = TestServer::start(handler_sync(move |req| match req.target.as_str() {
        "/start" => reply(
            302,
            &[
                ("Location", other_final.as_str()),
                ("Access-Control-Allow-Origin", "https://app.example"),
            ],
            "",
        ),
        "/start-noacao" => reply(302, &[("Location", other_final.as_str())], ""),
        "/start-final-noacao" => reply(
            302,
            &[
                ("Location", other_noacao.as_str()),
                ("Access-Control-Allow-Origin", "https://app.example"),
            ],
            "",
        ),
        "/same-start" => reply(302, &[("Location", other_final.as_str())], ""),
        "/same-wild" => reply(302, &[("Location", other_wild.as_str())], ""),
        _ => reply(404, &[], "missing"),
    }));
    let client = NetClient::new(client_config(None)).unwrap();
    let app = "https://app.example";

    let ok = FetchRequest::get(server.url("/start")).with_cors(CorsRequest::new(
        CorsMode::Cors,
        CredentialsMode::SameOrigin,
        app,
    ));
    assert_eq!(client.fetch_blocking(ok).unwrap().body, b"final");
    assert_eq!(other.recorded_for("/final").len(), 1);

    let bad_redirect = FetchRequest::get(server.url("/start-noacao")).with_cors(CorsRequest::new(
        CorsMode::Cors,
        CredentialsMode::SameOrigin,
        app,
    ));
    assert!(matches!(
        client.fetch_blocking(bad_redirect).unwrap_err(),
        NetError::Cors(_)
    ));
    assert_eq!(other.recorded_for("/final").len(), 1);

    let bad_final = FetchRequest::get(server.url("/start-final-noacao")).with_cors(
        CorsRequest::new(CorsMode::Cors, CredentialsMode::SameOrigin, app),
    );
    assert!(matches!(
        client.fetch_blocking(bad_final).unwrap_err(),
        NetError::Cors(_)
    ));
    assert_eq!(other.recorded_for("/final-noacao").len(), 1);

    // Same-origin mode must not follow a cross-origin redirect.
    let target_origin = origin_of(&server.url("/")).unwrap();
    let same = FetchRequest::get(server.url("/same-start")).with_cors(CorsRequest::new(
        CorsMode::SameOrigin,
        CredentialsMode::SameOrigin,
        target_origin.clone(),
    ));
    assert!(matches!(
        client.fetch_blocking(same).unwrap_err(),
        NetError::Cors(_)
    ));
    assert_eq!(other.recorded_for("/final").len(), 1);

    // A same-origin redirect response is basic and needs no ACAO; the final
    // cross-origin response is validated (wildcard allowed with omitted
    // cross-origin credentials).
    let same_wild = FetchRequest::get(server.url("/same-wild")).with_cors(CorsRequest::new(
        CorsMode::Cors,
        CredentialsMode::SameOrigin,
        target_origin,
    ));
    assert_eq!(
        client.fetch_blocking(same_wild).unwrap().body,
        b"wild-final"
    );
    assert_eq!(other.recorded_for("/final-wild").len(), 1);
}

// ---------------------------------------------------------------------------
// HTTP cache
// ---------------------------------------------------------------------------

#[test]
fn cache_freshness_revalidation_and_stats() {
    let counter = Arc::new(AtomicUsize::new(0));
    let counter_for_handler = Arc::clone(&counter);
    let server = TestServer::start(handler_sync(move |req| match req.target.as_str() {
        "/fresh" => {
            counter_for_handler.fetch_add(1, Ordering::SeqCst);
            reply(
                200,
                &[
                    ("Cache-Control", "max-age=60"),
                    ("Content-Type", "text/plain"),
                ],
                "fresh-body",
            )
        }
        "/etag" => {
            if req.header("if-none-match") == Some("\"v1\"") {
                reply(
                    304,
                    &[
                        ("Cache-Control", "max-age=60"),
                        ("ETag", "\"v1\""),
                        ("X-Refreshed", "yes"),
                    ],
                    "",
                )
            } else {
                counter_for_handler.fetch_add(1, Ordering::SeqCst);
                reply(
                    200,
                    &[
                        ("Cache-Control", "no-cache"),
                        ("ETag", "\"v1\""),
                        ("Content-Type", "text/plain"),
                        ("X-Initial", "yes"),
                    ],
                    "etag-body",
                )
            }
        }
        "/nostore" => {
            counter_for_handler.fetch_add(1, Ordering::SeqCst);
            reply(
                200,
                &[
                    ("Cache-Control", "no-store"),
                    ("Content-Type", "text/plain"),
                ],
                "nostore-body",
            )
        }
        "/expires" => {
            counter_for_handler.fetch_add(1, Ordering::SeqCst);
            reply(
                200,
                &[
                    ("Expires", "Wed, 31 Dec 2099 23:59:59 GMT"),
                    ("Content-Type", "text/plain"),
                ],
                "expires-body",
            )
        }
        "/past-expires" => {
            counter_for_handler.fetch_add(1, Ordering::SeqCst);
            reply(
                200,
                &[
                    ("Expires", "Wed, 21 Oct 2015 07:28:00 GMT"),
                    ("Last-Modified", "Wed, 21 Oct 2015 07:28:00 GMT"),
                    ("Cache-Control", "must-revalidate"),
                ],
                "past",
            )
        }
        _ => reply(404, &[], "missing"),
    }));
    let client = NetClient::new(client_config(None)).unwrap();

    // Fresh cache hit: no second request, from_cache applied.
    let first = client
        .fetch_blocking(FetchRequest::get(server.url("/fresh")))
        .unwrap();
    assert!(!first.from_cache);
    let second = client
        .fetch_blocking(FetchRequest::get(server.url("/fresh")))
        .unwrap();
    assert!(second.from_cache);
    assert_eq!(second.body, b"fresh-body");
    assert_eq!(second.content_type.as_deref(), Some("text/plain"));
    assert_eq!(server.recorded_for("/fresh").len(), 1);

    // bypass_cache forces a network refresh.
    let bypassed = client
        .fetch_blocking(FetchRequest::get(server.url("/fresh")).with_bypass_cache(true))
        .unwrap();
    assert!(!bypassed.from_cache);
    assert_eq!(server.recorded_for("/fresh").len(), 2);
    let cached_again = client
        .fetch_blocking(FetchRequest::get(server.url("/fresh")))
        .unwrap();
    assert!(cached_again.from_cache);

    // Stale entry revalidated with If-None-Match -> 304 refreshes expiry.
    let initial = client
        .fetch_blocking(FetchRequest::get(server.url("/etag")))
        .unwrap();
    assert!(!initial.from_cache);
    assert_eq!(initial.body, b"etag-body");
    let revalidated = client
        .fetch_blocking(FetchRequest::get(server.url("/etag")))
        .unwrap();
    assert!(revalidated.from_cache);
    assert_eq!(revalidated.status, 200);
    assert_eq!(revalidated.body, b"etag-body");
    assert_eq!(revalidated.header("x-initial"), Some("yes"));
    assert_eq!(revalidated.header("x-refreshed"), Some("yes"));
    assert_eq!(revalidated.content_type.as_deref(), Some("text/plain"));
    let etag_requests = server.recorded_for("/etag");
    assert_eq!(etag_requests.len(), 2);
    assert_eq!(etag_requests[1].header("if-none-match"), Some("\"v1\""));
    // Refreshed max-age makes the next request a fresh hit (no third request).
    let fresh_again = client
        .fetch_blocking(FetchRequest::get(server.url("/etag")))
        .unwrap();
    assert!(fresh_again.from_cache);
    assert_eq!(server.recorded_for("/etag").len(), 2);

    // no-store is never cached.
    for _ in 0..2 {
        let response = client
            .fetch_blocking(FetchRequest::get(server.url("/nostore")))
            .unwrap();
        assert!(!response.from_cache);
    }
    assert_eq!(server.recorded_for("/nostore").len(), 2);

    // Expires in the future is fresh.
    let first = client
        .fetch_blocking(FetchRequest::get(server.url("/expires")))
        .unwrap();
    assert!(!first.from_cache);
    let second = client
        .fetch_blocking(FetchRequest::get(server.url("/expires")))
        .unwrap();
    assert!(second.from_cache);
    assert_eq!(server.recorded_for("/expires").len(), 1);

    // Expired + Last-Modified revalidates unconditionally when the server
    // answers 200.
    let first = client
        .fetch_blocking(FetchRequest::get(server.url("/past-expires")))
        .unwrap();
    assert!(!first.from_cache);
    let second = client
        .fetch_blocking(FetchRequest::get(server.url("/past-expires")))
        .unwrap();
    assert!(!second.from_cache);
    let past_requests = server.recorded_for("/past-expires");
    assert_eq!(past_requests.len(), 2);
    assert!(past_requests[1].header("if-modified-since").is_some());

    let stats = client.cache_stats();
    assert!(stats.memory_entries > 0);
    assert!(stats.memory_bytes <= client.config().memory_cache_bytes);
    client.trim_memory();
    assert!(client.cache_stats().memory_bytes <= client.config().memory_cache_bytes);

    client.clear_http_cache();
    assert_eq!(client.cache_stats().memory_entries, 0);
    assert_eq!(client.cache_stats().disk_entries, 0);
    let after_clear = client
        .fetch_blocking(FetchRequest::get(server.url("/fresh")))
        .unwrap();
    assert!(!after_clear.from_cache);
    assert_eq!(server.recorded_for("/fresh").len(), 3);
    assert!(counter.load(Ordering::SeqCst) >= 6);
}

#[test]
fn client_construct_does_not_scan_disk_cache_but_first_fetch_hits() {
    let counter = Arc::new(AtomicUsize::new(0));
    let counter_for_handler = Arc::clone(&counter);
    let server = TestServer::start(handler_sync(move |_| {
        counter_for_handler.fetch_add(1, Ordering::SeqCst);
        reply(
            200,
            &[
                ("Cache-Control", "max-age=60"),
                ("Content-Type", "text/plain"),
            ],
            "lazy-disk",
        )
    }));
    let temp = TempDir::new("lazy-disk-cache");
    let cache_dir = temp.path().join("http");
    let config = || NetConfig {
        memory_cache_bytes: 0,
        disk_cache_bytes: 4 * 1024 * 1024,
        cache_dir: Some(cache_dir.clone()),
        ..client_config(None)
    };
    {
        let client = NetClient::new(config()).unwrap();
        let response = client
            .fetch_blocking(FetchRequest::get(server.url("/lazy")))
            .unwrap();
        assert!(!response.from_cache);
    }
    let corrupt_meta = cache_dir.join("ffffffffffffffff.meta");
    std::fs::write(&corrupt_meta, b"{corrupt").unwrap();

    let client = NetClient::new(config()).unwrap();
    assert!(
        corrupt_meta.is_file(),
        "constructing NetClient must not scan the disk cache"
    );
    let response = client
        .fetch_blocking(FetchRequest::get(server.url("/lazy")))
        .unwrap();
    assert!(response.from_cache);
    assert_eq!(response.body, b"lazy-disk");
    assert_eq!(counter.load(Ordering::SeqCst), 1);
    assert!(
        !corrupt_meta.exists(),
        "first cache lookup must index and prune corrupt metadata"
    );
    assert_eq!(client.cache_stats().disk_entries, 1);
}

#[test]
fn disk_cache_persists_across_clients_and_blocker_index_is_saved() {
    let counter = Arc::new(AtomicUsize::new(0));
    let counter_for_handler = Arc::clone(&counter);
    let server = TestServer::start(handler_sync(move |_| {
        counter_for_handler.fetch_add(1, Ordering::SeqCst);
        reply(
            200,
            &[
                ("Cache-Control", "max-age=60"),
                ("Content-Type", "text/plain"),
            ],
            "persisted",
        )
    }));
    let temp = TempDir::new("disk-cache");
    let cache_dir = temp.path().join("http");

    {
        let config = NetConfig {
            memory_cache_bytes: 0,
            disk_cache_bytes: 4 * 1024 * 1024,
            cache_dir: Some(cache_dir.clone()),
            ..client_config(None)
        };
        let client = NetClient::new(config).unwrap();
        assert!(temp.path().join("blocker-index.bin").is_file());
        let response = client
            .fetch_blocking(FetchRequest::get(server.url("/disk")))
            .unwrap();
        assert!(!response.from_cache);
        let stats = client.cache_stats();
        assert_eq!(stats.memory_entries, 0);
        assert_eq!(stats.disk_entries, 1);
        assert!(stats.disk_bytes > 0);
    }
    assert_eq!(counter.load(Ordering::SeqCst), 1);

    {
        let config = NetConfig {
            memory_cache_bytes: 0,
            disk_cache_bytes: 4 * 1024 * 1024,
            cache_dir: Some(cache_dir.clone()),
            ..client_config(None)
        };
        let client = NetClient::new(config).unwrap();
        assert_eq!(client.cache_stats().disk_entries, 1);
        let response = client
            .fetch_blocking(FetchRequest::get(server.url("/disk")))
            .unwrap();
        assert!(response.from_cache);
        assert_eq!(response.body, b"persisted");
        assert_eq!(counter.load(Ordering::SeqCst), 1);

        client.clear_http_cache();
        assert_eq!(client.cache_stats().disk_entries, 0);
        let response = client
            .fetch_blocking(FetchRequest::get(server.url("/disk")))
            .unwrap();
        assert!(!response.from_cache);
        assert_eq!(counter.load(Ordering::SeqCst), 2);
    }
}

// ---------------------------------------------------------------------------
// Compression and size caps
// ---------------------------------------------------------------------------

#[test]
fn decompression_and_size_limits() {
    let gzip = gzip_bytes(b"hello gzip");
    let deflate = {
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(b"hello deflate").unwrap();
        encoder.finish().unwrap()
    };
    let brotli = {
        let mut out = Vec::new();
        {
            let mut writer = brotli::CompressorWriter::new(&mut out, 4096, 5, 22);
            writer.write_all(b"hello brotli").unwrap();
        }
        out
    };
    let bomb = gzip_bytes(&vec![b'a'; 5000]);
    let huge = vec![b'x'; 2000];
    let server = TestServer::start(handler_sync(move |req| match req.target.as_str() {
        "/gzip" => reply(
            200,
            &[
                ("Content-Encoding", "gzip"),
                ("Content-Type", "text/plain"),
                ("X-Keep", "1"),
            ],
            gzip.clone(),
        ),
        "/deflate" => reply(200, &[("Content-Encoding", "deflate")], deflate.clone()),
        "/br" => reply(200, &[("Content-Encoding", "br")], brotli.clone()),
        "/bomb" => reply(200, &[("Content-Encoding", "gzip")], bomb.clone()),
        "/huge" => reply(
            200,
            &[("Content-Type", "application/octet-stream")],
            huge.clone(),
        ),
        _ => reply(404, &[], "missing"),
    }));

    let client = NetClient::new(client_config(None)).unwrap();
    let response = client
        .fetch_blocking(FetchRequest::get(server.url("/gzip")))
        .unwrap();
    assert_eq!(response.body, b"hello gzip");
    assert_eq!(response.header("content-encoding"), None);
    assert_eq!(response.header("content-length"), None);
    assert_eq!(response.header("x-keep"), Some("1"));
    assert_eq!(response.content_type.as_deref(), Some("text/plain"));

    let response = client
        .fetch_blocking(FetchRequest::get(server.url("/deflate")))
        .unwrap();
    assert_eq!(response.body, b"hello deflate");
    let response = client
        .fetch_blocking(FetchRequest::get(server.url("/br")))
        .unwrap();
    assert_eq!(response.body, b"hello brotli");

    let limited = NetClient::new(NetConfig {
        max_response_bytes: 500,
        max_decompressed_bytes: 500,
        ..client_config(None)
    })
    .unwrap();
    let error = limited
        .fetch_blocking(FetchRequest::get(server.url("/huge")))
        .unwrap_err();
    assert!(matches!(error, NetError::TooLarge));
    let error = limited
        .fetch_blocking(FetchRequest::get(server.url("/bomb")))
        .unwrap_err();
    assert!(matches!(error, NetError::TooLarge));
}

// ---------------------------------------------------------------------------
// Cancellation and timeouts
// ---------------------------------------------------------------------------

#[test]
fn cancellation_and_request_timeout() {
    let server = TestServer::start(Arc::new(|_req| {
        Box::pin(async move {
            tokio::time::sleep(Duration::from_millis(1_500)).await;
            reply(200, &[], "late")
        })
    }));
    let client = NetClient::new(client_config(None)).unwrap();

    let token = CancellationToken::new();
    let token_for_cancel = token.clone();
    let canceller = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(150));
        token_for_cancel.cancel();
    });
    let started = Instant::now();
    let error = client
        .fetch_blocking(FetchRequest::get(server.url("/slow")).with_cancellation(token))
        .unwrap_err();
    assert!(matches!(error, NetError::Cancelled));
    assert!(started.elapsed() < Duration::from_millis(1_200));
    canceller.join().unwrap();

    let timeout_client = NetClient::new(NetConfig {
        request_timeout_ms: 200,
        ..client_config(None)
    })
    .unwrap();
    let started = Instant::now();
    let error = timeout_client
        .fetch_blocking(FetchRequest::get(server.url("/slow-timeout")))
        .unwrap_err();
    assert!(matches!(error, NetError::Timeout));
    assert!(started.elapsed() < Duration::from_millis(1_200));
}

#[test]
fn cancellation_aborts_stalled_and_dripping_responses() {
    let server = DripServer::start();
    let client = NetClient::new(client_config(None)).unwrap();

    // Async fetch while the server drips a chunked body.
    let token = CancellationToken::new();
    let fetch_token = token.clone();
    let url = server.url("/drip");
    let fetch_client = client.clone();
    let fetch_thread = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(fetch_client.fetch(FetchRequest::get(url).with_cancellation(fetch_token)))
    });
    server.wait_for_response();
    let cancelled_at = Instant::now();
    token.cancel();
    let error = fetch_thread.join().unwrap().unwrap_err();
    assert!(matches!(error, NetError::Cancelled), "{error:?}");
    assert!(
        cancelled_at.elapsed() < Duration::from_millis(1_500),
        "async fetch took {:?} after cancellation",
        cancelled_at.elapsed()
    );

    // fetch_blocking inside a Tokio runtime while the server stalls after
    // sending response headers.
    let token = CancellationToken::new();
    let fetch_token = token.clone();
    let url = server.url("/stall");
    let fetch_client = client.clone();
    let fetch_thread = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let task = tokio::spawn(async move {
                fetch_client.fetch_blocking(FetchRequest::get(url).with_cancellation(fetch_token))
            });
            task.await.unwrap()
        })
    });
    server.wait_for_response();
    let cancelled_at = Instant::now();
    token.cancel();
    let error = fetch_thread.join().unwrap().unwrap_err();
    assert!(matches!(error, NetError::Cancelled), "{error:?}");
    assert!(
        cancelled_at.elapsed() < Duration::from_millis(1_500),
        "fetch_blocking took {:?} after cancellation",
        cancelled_at.elapsed()
    );
}

// ---------------------------------------------------------------------------
// HTTPS-First fallback
// ---------------------------------------------------------------------------

#[test]
fn https_first_falls_back_to_http_on_tls_failure() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server_thread = std::thread::spawn(move || {
        // First connection: the HTTPS-First attempt; drop it mid-handshake.
        if let Ok((mut first, _)) = listener.accept() {
            let mut buffer = [0u8; 2048];
            let _ = first.read(&mut buffer);
            drop(first);
        }
        // Second connection: the plain HTTP fallback.
        if let Ok((mut second, _)) = listener.accept() {
            let mut buffer = [0u8; 4096];
            let _ = second.read(&mut buffer);
            let body = "fallback-ok";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = second.write_all(response.as_bytes());
            let _ = second.flush();
        }
    });

    let config = NetConfig {
        https_first: true,
        https_first_exempt_local: false,
        ..client_config(None)
    };
    let client = NetClient::new(config).unwrap();
    let url = Url::parse(&format!("http://{addr}/page")).unwrap();
    let response = client.fetch_blocking(FetchRequest::get(url)).unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.body, b"fallback-ok");
    assert_eq!(response.url.as_str(), format!("http://{addr}/page"));
    assert_eq!(response.security, SecurityState::Local);
    assert!(response.https_fallback);
    server_thread.join().unwrap();
}

// ---------------------------------------------------------------------------
// data:, file: and about: schemes
// ---------------------------------------------------------------------------

#[test]
fn data_file_and_about_schemes() {
    let client = NetClient::new(client_config(None)).unwrap();

    let response = client
        .fetch_blocking(FetchRequest::get(
            Url::parse("data:text/plain;base64,aGVsbG8=").unwrap(),
        ))
        .unwrap();
    assert_eq!(response.body, b"hello");
    assert_eq!(response.content_type.as_deref(), Some("text/plain"));
    assert_eq!(response.security, SecurityState::Internal);
    assert_eq!(response.status, 200);

    let response = client
        .fetch_blocking(FetchRequest::get(Url::parse("about:blank").unwrap()))
        .unwrap();
    assert!(response.body.is_empty());
    assert_eq!(response.security, SecurityState::Internal);

    let response = client
        .fetch_blocking(FetchRequest::get(Url::parse("about:newtab").unwrap()))
        .unwrap();
    let html = String::from_utf8(response.body).unwrap();
    assert!(html.starts_with("<!DOCTYPE html>"));
    assert!(html.contains("New Tab"));

    let response = client
        .fetch_blocking(FetchRequest::get(Url::parse("about:settings").unwrap()))
        .unwrap();
    let html = String::from_utf8(response.body).unwrap();
    assert!(html.contains("General"));
    assert!(html.contains("Privacy"));

    let response = client
        .fetch_blocking(FetchRequest::get(Url::parse("about:memory").unwrap()))
        .unwrap();
    let html = String::from_utf8(response.body).unwrap();
    assert!(html.contains("HTTP cache"));
    assert!(html.contains("Resident set size"));

    let temp = TempDir::new("file-scheme");
    let file_path = temp.path().join("page.html");
    std::fs::write(&file_path, b"<h1>local</h1>").unwrap();
    let file_url = Url::from_file_path(&file_path).unwrap();

    // Top-level navigation (no source URL) is allowed.
    let response = client
        .fetch_blocking(FetchRequest::get(file_url.clone()))
        .unwrap();
    assert_eq!(response.body, b"<h1>local</h1>");
    assert_eq!(response.content_type.as_deref(), Some("text/html"));
    assert_eq!(response.charset.as_deref(), Some("utf-8"));
    assert_eq!(response.security, SecurityState::Local);

    // Web-originated file requests are denied.
    let error = client
        .fetch_blocking(
            FetchRequest::get(file_url.clone())
                .with_source_url(Url::parse("https://example.com/").unwrap()),
        )
        .unwrap_err();
    assert!(matches!(error, NetError::Security(_)));

    let error = client
        .fetch_blocking(FetchRequest::get(
            Url::parse("ftp://example.com/x").unwrap(),
        ))
        .unwrap_err();
    assert!(matches!(error, NetError::UnsupportedScheme(scheme) if scheme == "ftp"));

    let error = client
        .fetch_blocking(FetchRequest::get(Url::parse("about:unknown").unwrap()))
        .unwrap_err();
    assert!(matches!(error, NetError::InvalidUrl(_)));
}

// ---------------------------------------------------------------------------
// Downloads
// ---------------------------------------------------------------------------

#[test]
fn download_streams_to_disk_with_events_and_content_disposition_name() {
    let body: Vec<u8> = (0..150_000usize).map(|index| (index % 251) as u8).collect();
    let body_for_handler = body.clone();
    let server = TestServer::start(handler_sync(move |_| {
        reply(
            200,
            &[
                ("Content-Type", "application/octet-stream"),
                ("Content-Disposition", "attachment; filename=\"report.bin\""),
            ],
            body_for_handler.clone(),
        )
    }));
    let client = NetClient::new(client_config(None)).unwrap();
    let temp = TempDir::new("dl-complete");
    let manager = DownloadManager::new(client, temp.path().to_path_buf());
    let mut receiver = manager.subscribe();
    let id = manager
        .start(server.url("/files/ignored-name?x=1"), None, None)
        .unwrap();
    let snapshot = wait_for_terminal(&manager, id);
    let expected_path = temp.path().join("report.bin");
    assert_eq!(snapshot.state, DownloadState::Completed);
    assert_eq!(snapshot.file_path, expected_path);
    assert_eq!(snapshot.received_bytes, body.len() as u64);
    assert_eq!(std::fs::read(&expected_path).unwrap(), body);
    assert!(!temp.path().join("report.bin.part").exists());
    assert!(manager.list_active().is_empty());
    assert!(!manager.cancel(id));

    let mut events = Vec::new();
    while let Ok(event) = receiver.try_recv() {
        events.push(event);
    }
    assert!(events.iter().any(|event| matches!(
        event,
        DownloadEvent::Started {
            id: started_id,
            file_path,
            total_bytes: Some(total),
            ..
        } if *started_id == id && file_path == &expected_path && *total == body.len() as u64
    )));
    assert!(events.iter().any(|event| matches!(
        event,
        DownloadEvent::Progress { id: progress_id, received, .. }
            if *progress_id == id && *received > 0
    )));
    assert!(events.iter().any(|event| matches!(
        event,
        DownloadEvent::Completed { id: completed_id, file_path, total_bytes }
            if *completed_id == id
                && file_path == &expected_path
                && *total_bytes == body.len() as u64
    )));
}

#[test]
fn download_cancel_cleans_up_part_file() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server_thread = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buffer = [0u8; 4096];
            let _ = stream.read(&mut buffer);
            let headers = "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 100000\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(headers.as_bytes());
            let _ = stream.write_all(&vec![b'A'; 1000]);
            let _ = stream.flush();
            std::thread::sleep(Duration::from_millis(1_500));
            let _ = stream.write_all(&vec![b'A'; 99_000]);
        }
    });
    let client = NetClient::new(client_config(None)).unwrap();
    let temp = TempDir::new("dl-cancel");
    let manager = DownloadManager::new(client, temp.path().to_path_buf());
    let mut receiver = manager.subscribe();
    let url = Url::parse(&format!("http://{addr}/slow.bin")).unwrap();
    let id = manager
        .start(url, Some("slow.bin".to_string()), None)
        .unwrap();

    let mut received_some = false;
    for _ in 0..500 {
        if let Some(snapshot) = manager.status(id)
            && snapshot.received_bytes > 0
            && !snapshot.file_path.as_os_str().is_empty()
        {
            received_some = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(received_some, "expected progress before cancelling");
    assert!(manager.cancel(id));
    let snapshot = wait_for_terminal(&manager, id);
    assert_eq!(snapshot.state, DownloadState::Cancelled);
    assert!(!temp.path().join("slow.bin").exists());
    assert!(!temp.path().join("slow.bin.part").exists());

    let mut events = Vec::new();
    while let Ok(event) = receiver.try_recv() {
        events.push(event);
    }
    assert!(events
        .iter()
        .any(|event| matches!(event, DownloadEvent::Cancelled { id: cancelled_id } if *cancelled_id == id)));
    let _ = server_thread.join();
}

#[test]
fn download_records_storage_and_blocker_applies() {
    let server = TestServer::start(handler_sync(|_| {
        reply(
            200,
            &[
                ("Content-Type", "text/plain"),
                ("Content-Disposition", "attachment; filename=\"saved.txt\""),
            ],
            "saved-content",
        )
    }));
    let temp = TempDir::new("dl-storage");
    let shared = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
    let client = NetClient::new(client_config(None)).unwrap();
    let manager =
        DownloadManager::with_storage(client, temp.path().to_path_buf(), Arc::clone(&shared));
    let id = manager.start(server.url("/file"), None, None).unwrap();
    let snapshot = wait_for_terminal(&manager, id);
    assert_eq!(snapshot.state, DownloadState::Completed);
    assert_eq!(
        std::fs::read(&snapshot.file_path).unwrap(),
        b"saved-content"
    );

    let records = {
        let storage = shared.lock().unwrap_or_else(|poison| poison.into_inner());
        storage.list_downloads(10).unwrap()
    };
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].status, StorageDownloadStatus::Completed);
    assert_eq!(
        records[0].file_path,
        snapshot.file_path.to_string_lossy().into_owned()
    );
    assert_eq!(records[0].total_bytes, Some(13));

    let blocked_server = TestServer::start(handler_sync(|_| reply(200, &[], "never")));
    let engine = BlockerEngine::from_rules_text("||127.0.0.1^").unwrap();
    let blocked_client = NetClient::with_blocker(client_config(None), engine, None).unwrap();
    let blocked_manager = DownloadManager::new(blocked_client, temp.path().join("blocked"));
    let error = blocked_manager
        .start(blocked_server.url("/x"), None, None)
        .unwrap_err();
    assert!(matches!(error, NetError::Blocked { .. }));
    assert_eq!(blocked_server.connection_count(), 0);
}

// ---------------------------------------------------------------------------
// Streaming HTTP responses (fetch / ReadableStream foundation)
// ---------------------------------------------------------------------------

fn start_stream_channel(
    client: &NetClient,
    request: FetchRequest,
) -> (
    crate::StreamControl,
    std::sync::mpsc::Receiver<crate::NetStreamEvent>,
) {
    let (tx, rx) = std::sync::mpsc::channel();
    let tx = Arc::new(Mutex::new(tx));
    let sink = Arc::new(move |event| {
        let _ = tx
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .send(event);
    });
    let control = client.start_stream(request, sink).unwrap();
    (control, rx)
}

#[test]
fn streaming_backpressure_and_cancel_stop_network() {
    let server = DripServer::start();
    let client = NetClient::new(client_config(None)).unwrap();
    let (control, rx) = start_stream_channel(&client, FetchRequest::get(server.url("/drip")));
    let mut headers = None;
    let mut chunks = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(3);
    while chunks.len() < 4 && Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(crate::NetStreamEvent::Headers(value)) => headers = Some(value),
            Ok(crate::NetStreamEvent::Chunk(bytes)) => chunks.push(bytes),
            Ok(other) => panic!("unexpected stream event before backpressure: {other:?}"),
            Err(_) => break,
        }
    }
    let headers = headers.expect("stream headers");
    assert_eq!(headers.status, 200);
    assert_eq!(chunks.len(), 4, "initial permit budget must bound chunks");
    assert!(
        rx.recv_timeout(Duration::from_millis(250)).is_err(),
        "network task must pause until JS pulls"
    );
    control.pull();
    let next = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("chunk after pull");
    assert!(
        matches!(next, crate::NetStreamEvent::Chunk(_)),
        "expected chunk after pull, got {next:?}"
    );
    control.cancel();
    assert!(control.is_cancelled());
    while let Ok(event) = rx.recv_timeout(Duration::from_millis(200)) {
        assert!(
            !matches!(
                event,
                crate::NetStreamEvent::End | crate::NetStreamEvent::Error { .. }
            ),
            "cancel must suppress terminal events, got {event:?}"
        );
    }
}

#[test]
fn streaming_decompresses_gzip_and_strips_encoding_headers() {
    let payload = b"streamed gzip payload ".repeat(200);
    let compressed = gzip_bytes(&payload);
    let server = TestServer::start(handler_sync(move |_| {
        reply(
            200,
            &[
                ("Content-Type", "text/plain"),
                ("Content-Encoding", "gzip"),
                ("X-Test", "yes"),
            ],
            compressed.clone(),
        )
    }));
    let client = NetClient::new(client_config(None)).unwrap();
    let (_control, rx) = start_stream_channel(&client, FetchRequest::get(server.url("/gzip")));
    let mut headers = None;
    let mut body = Vec::new();
    let mut ended = false;
    while let Ok(event) = rx.recv_timeout(Duration::from_secs(3)) {
        match event {
            crate::NetStreamEvent::Headers(value) => headers = Some(value),
            crate::NetStreamEvent::Chunk(bytes) => body.extend_from_slice(&bytes),
            crate::NetStreamEvent::End => {
                ended = true;
                break;
            }
            crate::NetStreamEvent::Error { message, .. } => panic!("stream error: {message}"),
        }
    }
    assert!(ended, "stream did not end");
    let headers = headers.expect("stream headers");
    assert!(
        headers
            .headers
            .iter()
            .all(|(name, _)| !name.eq_ignore_ascii_case("content-encoding")
                && !name.eq_ignore_ascii_case("content-length")
                && !name.eq_ignore_ascii_case("transfer-encoding")),
        "encoding headers must be stripped: {:?}",
        headers.headers
    );
    assert!(
        headers
            .headers
            .iter()
            .any(|(name, value)| name.eq_ignore_ascii_case("x-test") && value == "yes")
    );
    assert_eq!(body, payload);
}

#[test]
fn streaming_decompressed_limit_returns_too_large() {
    let payload = vec![b'a'; 2048];
    let compressed = gzip_bytes(&payload);
    let server = TestServer::start(handler_sync(move |_| {
        reply(
            200,
            &[("Content-Type", "text/plain"), ("Content-Encoding", "gzip")],
            compressed.clone(),
        )
    }));
    let client = NetClient::new(NetConfig {
        max_decompressed_bytes: 512,
        ..client_config(None)
    })
    .unwrap();
    let (_control, rx) = start_stream_channel(&client, FetchRequest::get(server.url("/gzip")));
    let mut error = None;
    let mut ended = false;
    while let Ok(event) = rx.recv_timeout(Duration::from_secs(3)) {
        match event {
            crate::NetStreamEvent::Headers(_) | crate::NetStreamEvent::Chunk(_) => {}
            crate::NetStreamEvent::End => {
                ended = true;
                break;
            }
            crate::NetStreamEvent::Error { message, aborted } => {
                error = Some((message, aborted));
                break;
            }
        }
    }
    assert!(!ended, "oversized stream must not end successfully");
    let (message, aborted) = error.expect("oversized stream error");
    assert!(!aborted);
    assert!(
        message.contains("resource too large"),
        "unexpected error message: {message}"
    );
}

#[test]
fn streaming_respects_blocker_and_allowlist() {
    let server = TestServer::start(handler_sync(|_| {
        reply(200, &[("Content-Type", "text/plain")], "ok")
    }));
    let engine = BlockerEngine::from_rules_text("||127.0.0.1^").unwrap();
    let client = NetClient::with_blocker(client_config(None), engine, None).unwrap();
    let (_control, rx) = start_stream_channel(&client, FetchRequest::get(server.url("/x")));
    let event = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("blocked event");
    match event {
        crate::NetStreamEvent::Error { message, aborted } => {
            assert!(!aborted);
            assert!(
                message.contains("blocked by content blocker"),
                "unexpected blocker message: {message}"
            );
        }
        other => panic!("expected blocker error, got {other:?}"),
    }
    assert_eq!(server.connection_count(), 0);

    client.set_host_allowlisted("127.0.0.1", true);
    let (_control, rx) = start_stream_channel(&client, FetchRequest::get(server.url("/x")));
    let mut body = Vec::new();
    let mut ended = false;
    while let Ok(event) = rx.recv_timeout(Duration::from_secs(2)) {
        match event {
            crate::NetStreamEvent::Headers(headers) => assert_eq!(headers.status, 200),
            crate::NetStreamEvent::Chunk(bytes) => body.extend_from_slice(&bytes),
            crate::NetStreamEvent::End => {
                ended = true;
                break;
            }
            crate::NetStreamEvent::Error { message, .. } => panic!("allowlisted error: {message}"),
        }
    }
    assert!(ended);
    assert_eq!(body, b"ok");
}

#[test]
fn streaming_follows_redirects_and_reports_final_url() {
    let server = TestServer::start(handler_sync(|req| match req.target.as_str() {
        "/redirect" => reply(302, &[("Location", "/final")], ""),
        "/final" => reply(200, &[("Content-Type", "text/plain")], "final"),
        _ => reply(404, &[], "missing"),
    }));
    let client = NetClient::new(client_config(None)).unwrap();
    let (_control, rx) = start_stream_channel(&client, FetchRequest::get(server.url("/redirect")));
    let mut headers = None;
    let mut body = Vec::new();
    let mut ended = false;
    while let Ok(event) = rx.recv_timeout(Duration::from_secs(2)) {
        match event {
            crate::NetStreamEvent::Headers(value) => headers = Some(value),
            crate::NetStreamEvent::Chunk(bytes) => body.extend_from_slice(&bytes),
            crate::NetStreamEvent::End => {
                ended = true;
                break;
            }
            crate::NetStreamEvent::Error { message, .. } => panic!("redirect error: {message}"),
        }
    }
    assert!(ended);
    let headers = headers.expect("headers");
    assert_eq!(headers.status, 200);
    assert!(headers.redirected);
    assert!(
        headers.url.ends_with("/final"),
        "final url: {}",
        headers.url
    );
    assert_eq!(body, b"final");
}
