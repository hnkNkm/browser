//! Streaming HTTP(S) response delivery for JS `fetch()` / `ReadableStream`.
//!
//! Reuses the normal request pipeline (`open_stream`: blocker, cookies,
//! HTTPS-First, redirects, CORS preflight) and adds incremental body delivery
//! with bounded backpressure, cancellation and streaming decompression.
//! Blocking `fetch_blocking` remains unchanged for XHR, modules and other
//! non-streaming callers.

use std::io::{self, Read};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use http_body_util::BodyExt;
use hyper::body::Incoming;
use tokio::sync::{Semaphore, mpsc};

use crate::client::{StreamingResponse, collect_headers, connection_close};
use crate::cors;
use crate::request::{CancellationToken, FetchRequest, ResourceResponse};
use crate::{NetClient, NetError};
use browser_common::{SecurityState, Url};

/// Number of chunks the network task may deliver before JS pulls more.
const STREAM_INITIAL_PERMITS: usize = 4;
/// Bounded raw/decoded channel capacities for streaming decompression.
const DECODE_CHANNEL_CAPACITY: usize = 2;
const DECODE_BUFFER_BYTES: usize = 16 * 1024;

/// Response metadata delivered before body chunks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamHeaders {
    pub url: String,
    pub status: u16,
    pub status_text: String,
    pub content_type: Option<String>,
    pub headers: Vec<(String, String)>,
    pub ok: bool,
    pub response_type: String,
    pub redirected: bool,
}

/// Event delivered to a streaming fetch consumer.
#[derive(Debug)]
pub enum NetStreamEvent {
    Headers(StreamHeaders),
    Chunk(Vec<u8>),
    End,
    Error { message: String, aborted: bool },
}

struct StreamControlInner {
    cancelled: AtomicBool,
    token: CancellationToken,
    permits: Semaphore,
}

/// Handle for an in-flight streaming response. Cheap to clone and `Send`.
#[derive(Clone)]
pub struct StreamControl {
    inner: Arc<StreamControlInner>,
}

impl StreamControl {
    fn new(token: CancellationToken) -> Self {
        Self {
            inner: Arc::new(StreamControlInner {
                cancelled: AtomicBool::new(false),
                token,
                permits: Semaphore::new(STREAM_INITIAL_PERMITS),
            }),
        }
    }

    /// Cancel the network request/body read. Idempotent.
    pub fn cancel(&self) {
        self.inner.cancelled.store(true, Ordering::SeqCst);
        self.inner.token.cancel();
    }

    /// Whether the stream was cancelled.
    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::SeqCst)
    }

    /// Grant one additional chunk of backpressure budget (called when JS
    /// consumes a chunk from the `ReadableStream`).
    pub fn pull(&self) {
        self.inner.permits.add_permits(1);
    }

    fn wait_cancelled(&self) -> impl Future<Output = ()> + '_ {
        self.inner.token.wait()
    }

    async fn acquire_permit(&self) -> bool {
        if self.is_cancelled() {
            return false;
        }
        tokio::select! {
            biased;
            _ = self.inner.token.wait() => false,
            permit = self.inner.permits.acquire() => match permit {
                Ok(permit) => {
                    // Consume the permit permanently: JS must call `pull()` to
                    // replenish budget as it reads chunks.
                    permit.forget();
                    true
                }
                Err(_) => false,
            }
        }
    }
}

impl NetClient {
    /// Start a streaming request. Returns a control handle immediately; the
    /// task runs on the client's Tokio runtime and reports
    /// [`NetStreamEvent`]s to `sink`.
    ///
    /// `Headers` is emitted once the response status/headers pass blocker,
    /// redirect and CORS validation. Body chunks follow (decompressed when
    /// `Content-Encoding` is gzip/deflate/br) with bounded backpressure;
    /// `pull()` grants more chunk budget and `cancel()` aborts the request.
    pub fn start_stream(
        &self,
        req: FetchRequest,
        sink: Arc<dyn Fn(NetStreamEvent) + Send + Sync>,
    ) -> Result<StreamControl, NetError> {
        let token = CancellationToken::new();
        let control = StreamControl::new(token);
        let client = self.clone();
        let task_control = control.clone();
        let task_sink = Arc::clone(&sink);
        let request_cancellation = req.cancellation.clone();
        let linked_token = control.inner.token.clone();
        let spawned = self.spawn(async move {
            let result = client
                .run_stream(req, task_control.clone(), Arc::clone(&task_sink))
                .await;
            if let Err(error) = result
                && !task_control.is_cancelled()
            {
                let aborted = matches!(error, NetError::Cancelled);
                task_sink(NetStreamEvent::Error {
                    message: error.to_string(),
                    aborted,
                });
            }
        });
        if spawned.is_none() {
            return Err(NetError::Other("network client is shut down".to_string()));
        }
        if let Some(request_cancellation) = request_cancellation {
            // Page-level cancellation (Stop, navigation, tab close) must also
            // abort an in-flight response body read, not only request setup.
            let _ = self.spawn(async move {
                request_cancellation.wait().await;
                linked_token.cancel();
            });
        }
        Ok(control)
    }

    async fn run_stream(
        &self,
        req: FetchRequest,
        control: StreamControl,
        sink: Arc<dyn Fn(NetStreamEvent) + Send + Sync>,
    ) -> Result<(), NetError> {
        if !matches!(req.url.scheme(), "http" | "https") {
            return self.run_non_http_stream(req, sink).await;
        }
        let document_source = req.source_url.clone();
        let blocker_source = req.source_url.clone().unwrap_or_else(|| req.url.clone());
        let StreamingResponse {
            final_url,
            response,
            lease,
            https_fallback: _,
            redirected,
        } = self
            .open_stream(&req, &[], document_source.as_ref(), &blocker_source)
            .await?;
        let status = response.status().as_u16();
        let headers = collect_headers(response.headers());
        let keep_alive = !connection_close(&headers);
        let body = response.into_body();
        let (max_response_bytes, max_decompressed_bytes) = self.stream_limits();
        if let Some(length) = header_value(&headers, "content-length")
            .and_then(|value| value.trim().parse::<u64>().ok())
            && length > max_response_bytes as u64
        {
            drop(body);
            drop(lease);
            return Err(NetError::TooLarge);
        }
        let mut shell = ResourceResponse {
            url: final_url.clone(),
            status,
            headers,
            content_type: None,
            charset: None,
            body: Vec::new(),
            from_cache: false,
            security: SecurityState::Internal,
            is_third_party: false,
            https_fallback: false,
        };
        shell.apply_content_type();
        cors::apply_cors_response(&req, &mut shell)?;
        let response_type = classify_response_type(&req, &final_url);
        if response_type == "opaque" || response_type == "opaqueredirect" {
            let opaque = StreamHeaders {
                url: String::new(),
                status: 0,
                status_text: String::new(),
                content_type: None,
                headers: Vec::new(),
                ok: false,
                response_type: response_type.clone(),
                redirected,
            };
            sink(NetStreamEvent::Headers(opaque));
            drop(body);
            lease.finish(keep_alive);
            sink(NetStreamEvent::End);
            return Ok(());
        }
        let encodings = parse_encodings(&shell.headers);
        if let Some(unsupported) = encodings
            .iter()
            .find(|encoding| !matches!(encoding.as_str(), "gzip" | "x-gzip" | "deflate" | "br"))
        {
            drop(body);
            drop(lease);
            return Err(NetError::Network(format!(
                "unsupported content-encoding: {unsupported}"
            )));
        }
        let event_headers = if encodings.is_empty() {
            shell.headers.clone()
        } else {
            strip_encoding_headers(&shell.headers)
        };
        let status_text = hyper::StatusCode::from_u16(shell.status)
            .ok()
            .and_then(|code| code.canonical_reason())
            .unwrap_or("")
            .to_string();
        sink(NetStreamEvent::Headers(StreamHeaders {
            url: final_url.to_string(),
            status: shell.status,
            status_text,
            content_type: shell.content_type.clone(),
            headers: event_headers,
            ok: (200..300).contains(&shell.status),
            response_type,
            redirected,
        }));
        let result = if encodings.is_empty() {
            read_identity_body(body, max_response_bytes, control.clone(), Arc::clone(&sink)).await
        } else {
            read_decompressed_body(
                body,
                max_response_bytes,
                max_decompressed_bytes,
                encodings,
                control.clone(),
                Arc::clone(&sink),
            )
            .await
        };
        if result.is_ok() {
            lease.finish(keep_alive);
            sink(NetStreamEvent::End);
        } else {
            drop(lease);
        }
        result
    }

    async fn run_non_http_stream(
        &self,
        req: FetchRequest,
        sink: Arc<dyn Fn(NetStreamEvent) + Send + Sync>,
    ) -> Result<(), NetError> {
        let mut response = self.fetch(req.clone()).await?;
        cors::apply_cors_response(&req, &mut response)?;
        let response_type = classify_response_type(&req, &response.url);
        let opaque = response_type == "opaque" || response_type == "opaqueredirect";
        let headers = if opaque {
            Vec::new()
        } else {
            response.headers.clone()
        };
        let content_type = if opaque {
            None
        } else {
            response.content_type.clone()
        };
        let url = if opaque {
            String::new()
        } else {
            response.url.to_string()
        };
        let status = if opaque { 0 } else { response.status };
        let status_text = if opaque {
            String::new()
        } else {
            hyper::StatusCode::from_u16(status)
                .ok()
                .and_then(|code| code.canonical_reason())
                .unwrap_or("")
                .to_string()
        };
        sink(NetStreamEvent::Headers(StreamHeaders {
            url,
            status,
            status_text,
            content_type,
            headers,
            ok: !opaque && (200..300).contains(&status),
            response_type,
            redirected: response.url.as_str() != req.url.as_str(),
        }));
        if !opaque && !response.body.is_empty() {
            sink(NetStreamEvent::Chunk(response.body));
        }
        sink(NetStreamEvent::End);
        Ok(())
    }
}

async fn read_identity_body(
    mut body: Incoming,
    max_bytes: usize,
    control: StreamControl,
    sink: Arc<dyn Fn(NetStreamEvent) + Send + Sync>,
) -> Result<(), NetError> {
    let mut total = 0usize;
    loop {
        if control.is_cancelled() {
            return Err(NetError::Cancelled);
        }
        let frame = tokio::select! {
            biased;
            _ = control.wait_cancelled() => return Err(NetError::Cancelled),
            frame = body.frame() => frame,
        };
        let Some(frame) = frame else {
            break;
        };
        let frame =
            frame.map_err(|error| NetError::Network(format!("response body error: {error}")))?;
        if let Ok(data) = frame.into_data() {
            if data.is_empty() {
                continue;
            }
            total = total.checked_add(data.len()).ok_or(NetError::TooLarge)?;
            if total > max_bytes {
                return Err(NetError::TooLarge);
            }
            if !control.acquire_permit().await {
                return Err(NetError::Cancelled);
            }
            sink(NetStreamEvent::Chunk(data.to_vec()));
        }
    }
    Ok(())
}

enum RawMsg {
    Chunk(Vec<u8>),
    End,
    Error(String),
}

enum DecodedMsg {
    Chunk(Vec<u8>),
    End,
    Error(String),
}

/// Blocking `Read` over a bounded async channel of raw response chunks.
struct ChannelReader {
    rx: mpsc::Receiver<RawMsg>,
    current: Vec<u8>,
    pos: usize,
    done: bool,
}

impl ChannelReader {
    fn new(rx: mpsc::Receiver<RawMsg>) -> Self {
        Self {
            rx,
            current: Vec::new(),
            pos: 0,
            done: false,
        }
    }
}

impl Read for ChannelReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.pos < self.current.len() {
                let available = &self.current[self.pos..];
                let n = available.len().min(buf.len());
                buf[..n].copy_from_slice(&available[..n]);
                self.pos += n;
                return Ok(n);
            }
            if self.done {
                return Ok(0);
            }
            match self.rx.blocking_recv() {
                Some(RawMsg::Chunk(chunk)) => {
                    self.current = chunk;
                    self.pos = 0;
                }
                Some(RawMsg::End) | None => {
                    self.done = true;
                }
                Some(RawMsg::Error(message)) => {
                    self.done = true;
                    return Err(io::Error::other(message));
                }
            }
        }
    }
}

async fn feed_raw_body(
    mut body: Incoming,
    raw_tx: mpsc::Sender<RawMsg>,
    max_bytes: usize,
    control: StreamControl,
) -> Result<(), NetError> {
    let mut total = 0usize;
    loop {
        if control.is_cancelled() {
            return Err(NetError::Cancelled);
        }
        let frame = tokio::select! {
            biased;
            _ = control.wait_cancelled() => return Err(NetError::Cancelled),
            frame = body.frame() => frame,
        };
        let Some(frame) = frame else {
            break;
        };
        let frame = match frame {
            Ok(frame) => frame,
            Err(error) => {
                let err = NetError::Network(format!("response body error: {error}"));
                let _ = raw_tx.send(RawMsg::Error(err.to_string())).await;
                return Err(err);
            }
        };
        if let Ok(data) = frame.into_data() {
            if data.is_empty() {
                continue;
            }
            total = total.checked_add(data.len()).ok_or(NetError::TooLarge)?;
            if total > max_bytes {
                let _ = raw_tx
                    .send(RawMsg::Error("resource too large".to_string()))
                    .await;
                return Err(NetError::TooLarge);
            }
            tokio::select! {
                biased;
                _ = control.wait_cancelled() => return Err(NetError::Cancelled),
                sent = raw_tx.send(RawMsg::Chunk(data.to_vec())) => {
                    if sent.is_err() {
                        return Ok(());
                    }
                }
            }
        }
    }
    let _ = raw_tx.send(RawMsg::End).await;
    Ok(())
}

fn build_decoder(
    reader: ChannelReader,
    encodings: &[String],
) -> Result<Box<dyn Read + Send>, String> {
    let mut decoder: Box<dyn Read + Send> = Box::new(reader);
    for encoding in encodings.iter().rev() {
        decoder = match encoding.as_str() {
            "gzip" | "x-gzip" => Box::new(flate2::read::GzDecoder::new(decoder)),
            "deflate" => Box::new(flate2::read::ZlibDecoder::new(decoder)),
            "br" => Box::new(brotli::Decompressor::new(decoder, 4096)),
            other => return Err(format!("unsupported content-encoding: {other}")),
        };
    }
    Ok(decoder)
}

fn decode_thread(
    raw_rx: mpsc::Receiver<RawMsg>,
    out_tx: mpsc::Sender<DecodedMsg>,
    encodings: Vec<String>,
    max_decompressed_bytes: usize,
) {
    let reader = ChannelReader::new(raw_rx);
    let mut decoder = match build_decoder(reader, &encodings) {
        Ok(decoder) => decoder,
        Err(message) => {
            let _ = out_tx.blocking_send(DecodedMsg::Error(message));
            return;
        }
    };
    let mut buf = vec![0u8; DECODE_BUFFER_BYTES];
    let mut total = 0usize;
    loop {
        match decoder.read(&mut buf) {
            Ok(0) => {
                let _ = out_tx.blocking_send(DecodedMsg::End);
                return;
            }
            Ok(n) => {
                total = match total.checked_add(n) {
                    Some(total) => total,
                    None => {
                        let _ = out_tx
                            .blocking_send(DecodedMsg::Error("resource too large".to_string()));
                        return;
                    }
                };
                if total > max_decompressed_bytes {
                    let _ =
                        out_tx.blocking_send(DecodedMsg::Error("resource too large".to_string()));
                    return;
                }
                if out_tx
                    .blocking_send(DecodedMsg::Chunk(buf[..n].to_vec()))
                    .is_err()
                {
                    return;
                }
            }
            Err(error) => {
                let _ = out_tx.blocking_send(DecodedMsg::Error(format!(
                    "failed to decode response: {error}"
                )));
                return;
            }
        }
    }
}

async fn forward_decoded_body(
    mut out_rx: mpsc::Receiver<DecodedMsg>,
    control: StreamControl,
    sink: Arc<dyn Fn(NetStreamEvent) + Send + Sync>,
) -> Result<(), NetError> {
    loop {
        let msg = tokio::select! {
            biased;
            _ = control.wait_cancelled() => return Err(NetError::Cancelled),
            msg = out_rx.recv() => msg,
        };
        match msg {
            Some(DecodedMsg::Chunk(chunk)) => {
                if !control.acquire_permit().await {
                    return Err(NetError::Cancelled);
                }
                sink(NetStreamEvent::Chunk(chunk));
            }
            Some(DecodedMsg::End) => return Ok(()),
            None => {
                return Err(NetError::Network(
                    "response decoder terminated unexpectedly".to_string(),
                ));
            }
            Some(DecodedMsg::Error(message)) => {
                if message == "resource too large" {
                    return Err(NetError::TooLarge);
                }
                return Err(NetError::Network(message));
            }
        }
    }
}

async fn read_decompressed_body(
    body: Incoming,
    max_bytes: usize,
    max_decompressed_bytes: usize,
    encodings: Vec<String>,
    control: StreamControl,
    sink: Arc<dyn Fn(NetStreamEvent) + Send + Sync>,
) -> Result<(), NetError> {
    let (raw_tx, raw_rx) = mpsc::channel::<RawMsg>(DECODE_CHANNEL_CAPACITY);
    let (out_tx, out_rx) = mpsc::channel::<DecodedMsg>(DECODE_CHANNEL_CAPACITY);
    let decoder_encodings = encodings.clone();
    std::thread::Builder::new()
        .name("browser-net-decode".to_string())
        .spawn(move || {
            decode_thread(raw_rx, out_tx, decoder_encodings, max_decompressed_bytes);
        })
        .map_err(|error| NetError::Other(format!("failed to spawn decoder thread: {error}")))?;
    let feed_control = control.clone();
    let feed = feed_raw_body(body, raw_tx, max_bytes, feed_control);
    let forward = forward_decoded_body(out_rx, control, sink);
    let (feed_result, forward_result) = tokio::join!(feed, forward);
    // A raw-body limit or cancellation error is authoritative even if the
    // decoder wrapped it in an I/O/decode error after the channel closed.
    if let Err(error @ (NetError::TooLarge | NetError::Cancelled)) = &feed_result {
        return Err(error.clone());
    }
    forward_result?;
    feed_result
}

fn parse_encodings(headers: &[(String, String)]) -> Vec<String> {
    let header = headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("content-encoding"))
        .map(|(_, value)| value.as_str())
        .collect::<Vec<_>>()
        .join(",");
    header
        .split(',')
        .map(|part| part.trim().to_ascii_lowercase())
        .filter(|part| !part.is_empty() && part != "identity")
        .collect()
}

fn strip_encoding_headers(headers: &[(String, String)]) -> Vec<(String, String)> {
    headers
        .iter()
        .filter(|(name, _)| {
            !name.eq_ignore_ascii_case("content-encoding")
                && !name.eq_ignore_ascii_case("content-length")
                && !name.eq_ignore_ascii_case("transfer-encoding")
        })
        .cloned()
        .collect()
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

fn classify_response_type(req: &FetchRequest, final_url: &Url) -> String {
    let is_data = req.url.scheme() == "data";
    if is_data {
        return "basic".to_string();
    }
    let Some(cors) = &req.cors else {
        return "basic".to_string();
    };
    let same_origin = cors.is_same_origin(final_url);
    match cors.mode {
        crate::CorsMode::NoCors if !same_origin => "opaque".to_string(),
        crate::CorsMode::Cors if !same_origin => "cors".to_string(),
        _ => "basic".to_string(),
    }
}

// Re-exported helper for engine stream wake tests without exposing internals.
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn encodings_and_header_stripping() {
        let headers = vec![
            ("Content-Encoding".to_string(), "gzip, br".to_string()),
            ("Content-Length".to_string(), "10".to_string()),
            ("X-Test".to_string(), "yes".to_string()),
        ];
        assert_eq!(parse_encodings(&headers), vec!["gzip", "br"]);
        let stripped = strip_encoding_headers(&headers);
        assert_eq!(stripped, vec![("X-Test".to_string(), "yes".to_string())]);
    }

    #[test]
    fn backpressure_permits_are_consumed_until_pull() {
        let control = StreamControl::new(CancellationToken::new());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async {
            for _ in 0..STREAM_INITIAL_PERMITS {
                assert!(control.acquire_permit().await);
            }
            assert!(
                tokio::time::timeout(
                    std::time::Duration::from_millis(10),
                    control.acquire_permit()
                )
                .await
                .is_err(),
                "permits must be exhausted until pull()"
            );
            control.pull();
            assert!(control.acquire_permit().await);
            control.cancel();
            assert!(!control.acquire_permit().await);
        });
    }
}
