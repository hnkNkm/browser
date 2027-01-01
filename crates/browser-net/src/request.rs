//! Fetch request/response types and cooperative cancellation.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use browser_common::{ResourceType, SecurityState, Url};
use tokio::sync::watch;

use crate::cors::CorsRequest;
use crate::error::NetError;
use crate::util::{
    parse_content_disposition_filename, parse_content_disposition_type, parse_content_type,
};

/// How the network layer handles HTTP redirects for a fetch request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum RedirectMode {
    /// Follow redirects (default browser navigation/fetch behavior).
    #[default]
    Follow,
    /// Return the redirect response without following it (fetch `redirect: "manual"`).
    Manual,
    /// Treat a redirect response as a network error (`redirect: "error"`).
    Error,
}

/// HTTP method supported by the fetcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HttpMethod {
    /// GET request.
    Get,
    /// POST request.
    Post,
    /// HEAD request.
    Head,
    /// PUT request.
    Put,
    /// DELETE request.
    Delete,
    /// PATCH request.
    Patch,
    /// OPTIONS request (used for CORS preflight).
    Options,
}

impl HttpMethod {
    /// Method name as sent on the wire.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Head => "HEAD",
            Self::Put => "PUT",
            Self::Delete => "DELETE",
            Self::Patch => "PATCH",
            Self::Options => "OPTIONS",
        }
    }

    /// Whether this method may carry a request body.
    pub const fn allows_body(self) -> bool {
        !matches!(self, Self::Get | Self::Head)
    }

    /// Whether this method is CORS-safelisted (does not trigger a preflight).
    pub const fn is_simple_cors(self) -> bool {
        matches!(self, Self::Get | Self::Head | Self::Post)
    }
}

/// Cooperative cancellation token shared by a tab and its in-flight requests.
#[derive(Clone)]
pub struct CancellationToken {
    inner: Arc<TokenInner>,
}

struct TokenInner {
    cancelled: AtomicBool,
    sender: watch::Sender<bool>,
}

impl CancellationToken {
    /// Create a fresh, uncancelled token.
    pub fn new() -> Self {
        let (sender, _receiver) = watch::channel(false);
        Self {
            inner: Arc::new(TokenInner {
                cancelled: AtomicBool::new(false),
                sender,
            }),
        }
    }

    /// Cancel the token and wake every waiter. Idempotent.
    pub fn cancel(&self) {
        if !self.inner.cancelled.swap(true, Ordering::SeqCst) {
            self.inner.sender.send_replace(true);
        }
    }

    /// Whether [`Self::cancel`] has been called.
    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::SeqCst)
    }

    /// Resolve as soon as the token is cancelled (immediately if already
    /// cancelled).
    pub async fn wait(&self) {
        if self.is_cancelled() {
            return;
        }
        let mut receiver = self.inner.sender.subscribe();
        if self.is_cancelled() {
            return;
        }
        let _ = receiver.changed().await;
    }
}

impl Default for CancellationToken {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for CancellationToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CancellationToken")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

/// Return [`NetError::Cancelled`] when an optional token is already cancelled.
pub(crate) fn check_cancelled(token: Option<&CancellationToken>) -> Result<(), NetError> {
    match token {
        Some(token) if token.is_cancelled() => Err(NetError::Cancelled),
        _ => Ok(()),
    }
}

/// Poll `future` unless `token` is cancelled first.
pub(crate) async fn cancellable<T>(
    token: Option<&CancellationToken>,
    future: impl Future<Output = T>,
) -> Result<T, NetError> {
    match token {
        Some(token) => tokio::select! {
            biased;
            _ = token.wait() => Err(NetError::Cancelled),
            output = future => Ok(output),
        },
        None => Ok(future.await),
    }
}

/// A resource request passed to [`crate::NetClient::fetch`].
#[derive(Debug, Clone)]
pub struct FetchRequest {
    /// Target URL.
    pub url: Url,
    /// Request method.
    pub method: HttpMethod,
    /// Extra request headers (override defaults).
    pub headers: Vec<(String, String)>,
    /// Request body for POST requests.
    pub body: Option<Vec<u8>>,
    /// Resource classification for the blocker and CSP.
    pub resource_type: ResourceType,
    /// URL of the document that initiated the request.
    pub source_url: Option<Url>,
    /// Explicit HTTP Referer value. Falls back to `source_url` for http(s).
    pub referrer: Option<Url>,
    /// Skip serving from cache (still refreshes the cache from the network).
    pub bypass_cache: bool,
    /// Allow HTTPS-First upgrade attempts.
    pub upgrade_https: bool,
    /// Attach cookies from the cookie jar and store `Set-Cookie`.
    pub use_credentials: bool,
    /// Optional CORS policy. `None` keeps non-CORS internal request behavior.
    pub cors: Option<CorsRequest>,
    /// Redirect handling mode (`follow` by default).
    pub redirect_mode: RedirectMode,
    /// Optional cancellation token.
    pub cancellation: Option<CancellationToken>,
}

impl FetchRequest {
    /// A GET request for a document.
    pub fn get(url: Url) -> Self {
        Self::new_with_method(url, HttpMethod::Get)
    }

    /// A document navigation request.
    pub fn document(url: Url) -> Self {
        Self::get(url).with_resource_type(ResourceType::Document)
    }

    /// A nested browsing context (`<frame>` / `<iframe>`) document request.
    ///
    /// The caller should attach the parent document URL with
    /// [`Self::with_source_url`] / [`Self::with_referrer`] and leave `cors`
    /// unset; cookies, blocker rules, cache and the HTML `Accept` header are
    /// handled through the normal document path.
    pub fn frame(url: Url) -> Self {
        Self::get(url).with_resource_type(ResourceType::Frame)
    }

    /// A POST request with a body and content type.
    pub fn post(url: Url, body: Vec<u8>, content_type: &str) -> Self {
        let mut request = Self::new_with_method(url, HttpMethod::Post);
        request.body = Some(body);
        request = request.with_header("content-type", content_type);
        request
    }

    fn new_with_method(url: Url, method: HttpMethod) -> Self {
        Self {
            url,
            method,
            headers: Vec::new(),
            body: None,
            resource_type: ResourceType::Document,
            source_url: None,
            referrer: None,
            bypass_cache: false,
            upgrade_https: true,
            use_credentials: true,
            cors: None,
            redirect_mode: RedirectMode::Follow,
            cancellation: None,
        }
    }

    /// Set the resource type.
    pub fn with_resource_type(mut self, resource_type: ResourceType) -> Self {
        self.resource_type = resource_type;
        self
    }

    /// Set the source document URL.
    pub fn with_source_url(mut self, source_url: Url) -> Self {
        self.source_url = Some(source_url);
        self
    }

    /// Set an explicit Referer.
    pub fn with_referrer(mut self, referrer: Url) -> Self {
        self.referrer = Some(referrer);
        self
    }

    /// Set or replace the request body.
    pub fn with_body(mut self, body: Vec<u8>) -> Self {
        self.body = Some(body);
        self
    }

    /// Set the HTTP method.
    pub fn with_method(mut self, method: HttpMethod) -> Self {
        self.method = method;
        self
    }

    /// Append a request header.
    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    /// Bypass the cache lookup.
    pub fn with_bypass_cache(mut self, bypass: bool) -> Self {
        self.bypass_cache = bypass;
        self
    }

    /// Enable or disable HTTPS-First upgrading for this request.
    pub fn with_upgrade_https(mut self, upgrade: bool) -> Self {
        self.upgrade_https = upgrade;
        self
    }

    /// Enable or disable credentials (cookies) for this request.
    pub fn with_credentials(mut self, use_credentials: bool) -> Self {
        self.use_credentials = use_credentials;
        self
    }

    /// Attach a CORS policy to this request.
    pub fn with_cors(mut self, cors: CorsRequest) -> Self {
        self.cors = Some(cors);
        self
    }

    /// Attach a cancellation token.
    pub fn with_cancellation(mut self, token: CancellationToken) -> Self {
        self.cancellation = Some(token);
        self
    }

    /// Set the HTTP redirect handling mode.
    pub fn with_redirect_mode(mut self, mode: RedirectMode) -> Self {
        self.redirect_mode = mode;
        self
    }
}

/// Buffered response returned by [`crate::NetClient::fetch`].
#[derive(Debug, Clone)]
pub struct ResourceResponse {
    /// Final URL after redirects and HTTPS-First upgrades.
    pub url: Url,
    /// HTTP status code (200 for internal/file/about/data responses).
    pub status: u16,
    /// Response headers in wire order (decompression-only headers removed).
    pub headers: Vec<(String, String)>,
    /// Lowercased MIME type from `Content-Type`, when present.
    pub content_type: Option<String>,
    /// Charset parameter from `Content-Type`, when present.
    pub charset: Option<String>,
    /// Decoded body bytes.
    pub body: Vec<u8>,
    /// Whether the response was served from the HTTP cache.
    pub from_cache: bool,
    /// Transport security classification of [`Self::url`].
    pub security: SecurityState,
    /// Whether the response came from a different site than `source_url`.
    pub is_third_party: bool,
    /// True when HTTPS-First was attempted and the connection fell back to
    /// plain HTTP with an insecure warning.
    pub https_fallback: bool,
}

impl ResourceResponse {
    /// Case-insensitive header lookup returning the first matching value.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// MIME type, falling back to `application/octet-stream`.
    pub fn mime(&self) -> &str {
        self.content_type
            .as_deref()
            .unwrap_or("application/octet-stream")
    }

    /// Filename suggested by the `Content-Disposition` header, if any.
    pub fn content_disposition_filename(&self) -> Option<String> {
        self.header("content-disposition")
            .and_then(parse_content_disposition_filename)
    }

    /// Whether `Content-Disposition` marks this response as an attachment
    /// (rather than `inline` or absent).
    pub fn content_disposition_is_attachment(&self) -> bool {
        self.header("content-disposition")
            .and_then(parse_content_disposition_type)
            .is_some_and(|kind| kind == "attachment")
    }

    /// Parse `content_type` / `charset` helpers from headers.
    pub(crate) fn apply_content_type(&mut self) {
        let (mime, charset) = self
            .header("content-type")
            .map(parse_content_type)
            .unwrap_or((None, None));
        self.content_type = mime;
        self.charset = charset;
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn builders_set_fields() {
        let get = FetchRequest::get(url("https://example.com/"));
        assert_eq!(get.method, HttpMethod::Get);
        assert_eq!(get.resource_type, ResourceType::Document);
        assert!(get.upgrade_https);
        assert!(get.use_credentials);
        assert!(!get.bypass_cache);
        assert!(get.cors.is_none());

        let post = FetchRequest::post(
            url("https://example.com/form"),
            b"a=1".to_vec(),
            "application/x-www-form-urlencoded",
        );
        assert_eq!(post.method, HttpMethod::Post);
        assert_eq!(post.body.as_deref(), Some(&b"a=1"[..]));
        assert_eq!(post.headers[0].0, "content-type");

        let frame = FetchRequest::frame(url("https://example.com/child"));
        assert_eq!(frame.method, HttpMethod::Get);
        assert_eq!(frame.resource_type, ResourceType::Frame);
        assert!(frame.use_credentials);
        assert!(frame.cors.is_none());

        let req = FetchRequest::document(url("https://example.com/"))
            .with_resource_type(ResourceType::Image)
            .with_source_url(url("https://example.com/page"))
            .with_referrer(url("https://example.com/ref"))
            .with_header("x-test", "1")
            .with_bypass_cache(true)
            .with_upgrade_https(false)
            .with_credentials(false)
            .with_cancellation(CancellationToken::new());
        assert_eq!(req.resource_type, ResourceType::Image);
        assert_eq!(req.headers.len(), 1);
        assert!(req.bypass_cache);
        assert!(!req.upgrade_https);
        assert!(!req.use_credentials);
        assert!(req.cancellation.is_some());

        let cors = crate::CorsRequest::new(
            crate::CorsMode::Cors,
            crate::CredentialsMode::SameOrigin,
            "https://app.example",
        );
        let put = FetchRequest::get(url("https://api.example/x"))
            .with_method(HttpMethod::Put)
            .with_body(b"{}".to_vec())
            .with_cors(cors.clone());
        assert_eq!(put.method, HttpMethod::Put);
        assert_eq!(put.cors, Some(cors));
        assert!(HttpMethod::Put.allows_body());
        assert!(!HttpMethod::Head.allows_body());
        assert!(!HttpMethod::Put.is_simple_cors());
    }

    #[test]
    fn http_method_names() {
        assert_eq!(HttpMethod::Get.as_str(), "GET");
        assert_eq!(HttpMethod::Post.as_str(), "POST");
        assert_eq!(HttpMethod::Head.as_str(), "HEAD");
        assert_eq!(HttpMethod::Put.as_str(), "PUT");
        assert_eq!(HttpMethod::Delete.as_str(), "DELETE");
        assert_eq!(HttpMethod::Patch.as_str(), "PATCH");
        assert_eq!(HttpMethod::Options.as_str(), "OPTIONS");
    }

    #[test]
    fn response_helpers() {
        let mut response = ResourceResponse {
            url: url("https://example.com/file.bin"),
            status: 200,
            headers: vec![
                ("Content-Type".into(), "text/html; charset=UTF-8".into()),
                (
                    "Content-Disposition".into(),
                    "attachment; filename=\"report.pdf\"".into(),
                ),
            ],
            content_type: None,
            charset: None,
            body: vec![],
            from_cache: false,
            security: SecurityState::Secure,
            is_third_party: false,
            https_fallback: false,
        };
        response.apply_content_type();
        assert_eq!(
            response.header("content-type"),
            Some("text/html; charset=UTF-8")
        );
        assert_eq!(response.mime(), "text/html");
        assert_eq!(response.charset.as_deref(), Some("UTF-8"));
        assert_eq!(
            response.content_disposition_filename().as_deref(),
            Some("report.pdf")
        );
        assert!(response.content_disposition_is_attachment());

        let inline = ResourceResponse {
            headers: vec![(
                "Content-Disposition".into(),
                "inline; filename=\"page.html\"".into(),
            )],
            ..response.clone()
        };
        assert!(!inline.content_disposition_is_attachment());

        let empty = ResourceResponse {
            content_type: None,
            headers: Vec::new(),
            ..response
        };
        assert!(!empty.content_disposition_is_attachment());
        assert_eq!(empty.mime(), "application/octet-stream");
    }

    #[test]
    fn cancelled_token_wakes_waiters() {
        let token = CancellationToken::new();
        assert!(!token.is_cancelled());
        token.cancel();
        assert!(token.is_cancelled());
        // Idempotent.
        token.cancel();
        let clone = token.clone();
        let waited = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap();
            rt.block_on(clone.wait());
            clone.is_cancelled()
        });
        assert!(waited.join().unwrap());
    }
}
