//! `NetClient`: the full fetch pipeline (blocker -> cache -> cookies ->
//! HTTPS-First -> hyper/rustls -> decompress -> cache/cookie storage).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::Duration;

use browser_blocker::{BlockDecision, BlockerEngine, RequestContext};
use browser_common::url::{is_local_host, is_private_ipv4, origin_of};
use browser_common::{ResourceType, SecurityState, Url};
use browser_storage::{CookieRecord, Storage, StorageError};
use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue};
use http_body_util::BodyExt;
use hyper::body::Incoming;
use tokio::runtime::{Builder, Runtime};
use tokio::task::JoinHandle;

use crate::about::{AboutContext, about_page};
use crate::cache::{
    CacheEntry, CacheLookup, CacheStats, HttpCache, request_cache_flags, response_cache_policy,
};
use crate::config::NetConfig;
use crate::cookies::{Cookie, CookieJar, SameSite};
use crate::cors::{self, CorsMode, CorsRequest, CredentialsMode, MAX_PREFLIGHT_CACHE_ENTRIES};
use crate::data_url::load_data_url;
use crate::decompress::decompress_response;
use crate::error::NetError;
use crate::file_loader::load_file;
use crate::request::{
    CancellationToken, FetchRequest, HttpMethod, ResourceResponse, cancellable, check_cancelled,
};
use crate::transport::{ConnLease, Transport};
use crate::util::{header_value, now_epoch_secs, parse_http_date, timeout_from_ms};

pub(crate) struct Inner {
    pub(crate) config: NetConfig,
    /// `None` only while `Inner` is being dropped.
    runtime: Option<Runtime>,
    blocker: RwLock<BlockerEngine>,
    cache: Arc<HttpCache>,
    cookies: Mutex<CookieJar>,
    storage: Option<Arc<Mutex<Storage>>>,
    /// Bounded background writer for persistent cookie SQLite writes.
    cookie_writer: Option<CookieWriter>,
    transport: Arc<Transport>,
    cookie_hosts: Mutex<HashSet<String>>,
    preflight_cache: Mutex<HashMap<PreflightKey, u64>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PreflightKey {
    origin: String,
    url: String,
    method: HttpMethod,
    headers: Vec<String>,
    credentials: CredentialsMode,
}

/// Response returned by [`NetClient::open_stream`] for streaming consumers
/// (downloads): raw body, not buffered or decompressed.
pub(crate) struct StreamingResponse {
    pub(crate) final_url: Url,
    pub(crate) response: hyper::Response<Incoming>,
    pub(crate) lease: ConnLease,
    pub(crate) https_fallback: bool,
    pub(crate) redirected: bool,
}

/// Thread-safe, cheaply cloneable network client.
///
/// Cloning shares the same runtime, cache, cookie jar and blocker. Call
/// [`NetClient::fetch`] from async code or [`NetClient::fetch_blocking`] from
/// OS worker threads. `fetch_blocking` safely offloads to a short-lived OS
/// thread when the calling thread is already inside a Tokio runtime.
#[derive(Clone)]
pub struct NetClient {
    inner: Arc<Inner>,
}

impl NetClient {
    /// Create a client with the built-in blocker rules and no persistent
    /// storage.
    pub fn new(config: NetConfig) -> Result<Self, NetError> {
        let blocker = load_or_build_blocker(&config);
        Self::with_blocker(config, blocker, None)
    }

    /// Create a client with the built-in blocker and persistent cookie storage.
    pub fn with_storage(config: NetConfig, storage: Storage) -> Result<Self, NetError> {
        let blocker = load_or_build_blocker(&config);
        Self::with_blocker(config, blocker, Some(storage))
    }

    /// Create a client with an explicit blocker engine and optional storage.
    pub fn with_blocker(
        config: NetConfig,
        blocker: BlockerEngine,
        storage: Option<Storage>,
    ) -> Result<Self, NetError> {
        let runtime = Builder::new_multi_thread()
            .worker_threads(4)
            .thread_name("browser-net")
            .enable_all()
            .build()
            .map_err(|error| {
                NetError::Other(format!("failed to start network runtime: {error}"))
            })?;
        let transport = Arc::new(Transport::new()?);
        let cache = Arc::new(HttpCache::new(
            config.memory_cache_bytes,
            config.disk_cache_bytes,
            config.cache_dir.clone(),
        ));
        let mut jar = CookieJar::new();
        jar.block_third_party_cookies = config.block_third_party_cookies;
        let storage = storage.map(|storage| Arc::new(Mutex::new(storage)));
        let cookie_writer = storage
            .as_ref()
            .and_then(|storage| CookieWriter::spawn(Arc::clone(storage)));
        let inner = Inner {
            config,
            runtime: Some(runtime),
            blocker: RwLock::new(blocker),
            cache,
            cookies: Mutex::new(jar),
            storage,
            cookie_writer,
            transport,
            cookie_hosts: Mutex::new(HashSet::new()),
            preflight_cache: Mutex::new(HashMap::new()),
        };
        Ok(Self {
            inner: Arc::new(inner),
        })
    }

    /// Borrow the configuration this client was created with.
    pub fn config(&self) -> &NetConfig {
        &self.inner.config
    }

    /// Whether the transport has initialized its TLS root store yet.
    #[cfg(test)]
    pub(crate) fn tls_initialized(&self) -> bool {
        self.inner.transport.tls_initialized()
    }

    /// Fetch a resource asynchronously.
    pub async fn fetch(&self, req: FetchRequest) -> Result<ResourceResponse, NetError> {
        if req
            .cancellation
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            return Err(NetError::Cancelled);
        }
        match req.url.scheme() {
            "about" => {
                let context = AboutContext {
                    config: None,
                    stats: None,
                    rss_bytes: browser_platform::rss_bytes(),
                    cache_stats: Some(self.cache_stats_async().await),
                    suffix: None,
                };
                about_page(&req.url, &context).ok_or_else(|| {
                    NetError::InvalidUrl(format!("unsupported about page: {}", req.url))
                })
            }
            "file" => {
                let url = req.url.clone();
                let source_url = req.source_url.clone();
                tokio::task::spawn_blocking(move || load_file(&url, source_url.as_ref()))
                    .await
                    .map_err(|error| NetError::Other(format!("file loader task failed: {error}")))?
            }
            "data" => load_data_url(&req.url, self.inner.config.max_response_bytes),
            "http" | "https" => self.fetch_network(req).await,
            other => Err(NetError::UnsupportedScheme(other.to_string())),
        }
    }

    /// Blocking fetch for OS worker threads.
    ///
    /// When called from a thread that is already inside a Tokio runtime, the
    /// work is offloaded to a short-lived OS thread so a nested `block_on`
    /// never panics.
    pub fn fetch_blocking(&self, req: FetchRequest) -> Result<ResourceResponse, NetError> {
        if tokio::runtime::Handle::try_current().is_ok() {
            let client = self.clone();
            let joined = std::thread::scope(|scope| {
                let spawned = std::thread::Builder::new()
                    .name("browser-net-blocking".to_string())
                    .spawn_scoped(scope, move || {
                        let Some(runtime) = client.inner.runtime.as_ref() else {
                            return Err(NetError::Other("network client is shut down".to_string()));
                        };
                        runtime.block_on(client.fetch(req))
                    });
                match spawned {
                    Ok(handle) => handle
                        .join()
                        .map_err(|_| NetError::Other("network fetch thread panicked".to_string())),
                    Err(error) => Err(NetError::Other(format!(
                        "failed to spawn fetch thread: {error}"
                    ))),
                }
            });
            joined?
        } else {
            let Some(runtime) = self.inner.runtime.as_ref() else {
                return Err(NetError::Other("network client is shut down".to_string()));
            };
            runtime.block_on(self.fetch(req))
        }
    }

    /// Fetch multiple resources concurrently on the client's runtime, bounded
    /// by `max_concurrency` (clamped to `1..=32`), returning results in the
    /// exact input order.
    pub fn fetch_many_blocking(
        &self,
        requests: Vec<FetchRequest>,
        max_concurrency: usize,
    ) -> Vec<Result<ResourceResponse, NetError>> {
        if requests.is_empty() {
            return Vec::new();
        }
        let count = requests.len();
        let max_c = max_concurrency.clamp(1, 32);
        let run = |client: &NetClient| -> Vec<Result<ResourceResponse, NetError>> {
            let Some(runtime) = client.inner.runtime.as_ref() else {
                return (0..count)
                    .map(|_| Err(NetError::Other("network client is shut down".to_string())))
                    .collect();
            };
            runtime.block_on(async {
                let sem = Arc::new(tokio::sync::Semaphore::new(max_c));
                let mut handles = Vec::with_capacity(requests.len());
                for req in requests {
                    let c = client.clone();
                    let s = Arc::clone(&sem);
                    handles.push(tokio::spawn(async move {
                        let permit = s.acquire_owned().await;
                        let result = c.fetch(req).await;
                        drop(permit);
                        result
                    }));
                }
                let mut out = Vec::with_capacity(handles.len());
                for handle in handles {
                    out.push(handle.await.unwrap_or_else(|_| {
                        Err(NetError::Other("fetch task panicked".to_string()))
                    }));
                }
                out
            })
        };
        if tokio::runtime::Handle::try_current().is_ok() {
            let client = self.clone();
            std::thread::scope(|scope| {
                let spawned = std::thread::Builder::new()
                    .name("browser-net-batch".to_string())
                    .spawn_scoped(scope, move || run(&client));
                match spawned {
                    Ok(handle) => handle.join().unwrap_or_else(|_| {
                        (0..count)
                            .map(|_| {
                                Err(NetError::Other("network batch thread panicked".to_string()))
                            })
                            .collect()
                    }),
                    Err(error) => (0..count)
                        .map(|_| {
                            Err(NetError::Other(format!(
                                "failed to spawn batch thread: {error}"
                            )))
                        })
                        .collect(),
                }
            })
        } else {
            run(self)
        }
    }

    /// Response/decompression byte limits for streaming responses.
    pub(crate) fn stream_limits(&self) -> (usize, usize) {
        (
            self.inner.config.max_response_bytes,
            self.inner.config.max_decompressed_bytes,
        )
    }

    /// Spawn a task on the client's runtime (used by the download manager).
    pub(crate) fn spawn<F>(&self, future: F) -> Option<JoinHandle<F::Output>>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        self.inner
            .runtime
            .as_ref()
            .map(|runtime| runtime.spawn(future))
    }

    /// Allowlist or un-allowlist a host in the blocker.
    pub fn set_host_allowlisted(&self, host: &str, allow: bool) {
        let mut blocker = self
            .inner
            .blocker
            .write()
            .unwrap_or_else(|poison| poison.into_inner());
        blocker.set_host_allowlisted(host, allow);
    }

    /// Whether `host` (or a parent domain) is allowlisted.
    pub fn is_host_allowlisted(&self, host: &str) -> bool {
        let blocker = self
            .inner
            .blocker
            .read()
            .unwrap_or_else(|poison| poison.into_inner());
        blocker.is_allowlisted(host)
    }

    /// Clone a snapshot of the blocker engine (for cosmetic CSS).
    pub fn blocker(&self) -> BlockerEngine {
        let blocker = self
            .inner
            .blocker
            .read()
            .unwrap_or_else(|poison| poison.into_inner());
        blocker.clone()
    }

    /// Cosmetic hiding CSS for `host`.
    pub fn cosmetic_css_for(&self, host: &str) -> String {
        let blocker = self
            .inner
            .blocker
            .read()
            .unwrap_or_else(|poison| poison.into_inner());
        blocker.cosmetic_css_for(host)
    }

    /// Number of compiled blocker rules.
    pub fn blocker_rule_count(&self) -> usize {
        let blocker = self
            .inner
            .blocker
            .read()
            .unwrap_or_else(|poison| poison.into_inner());
        blocker.rule_count()
    }

    /// Current HTTP cache usage.
    pub fn cache_stats(&self) -> CacheStats {
        self.inner.cache.stats()
    }

    /// Cache stats without blocking a Tokio worker on the lazy disk index scan.
    async fn cache_stats_async(&self) -> CacheStats {
        let cache = Arc::clone(&self.inner.cache);
        if !cache.uses_disk() || cache.disk_index_loaded() {
            return cache.stats();
        }
        match tokio::task::spawn_blocking(move || cache.stats()).await {
            Ok(stats) => stats,
            Err(error) => {
                tracing::warn!(%error, "HTTP cache stats task failed");
                CacheStats::default()
            }
        }
    }

    /// Cache lookup without blocking a Tokio worker on disk index/body I/O.
    async fn cache_lookup(&self, key: &str, now: u64) -> CacheLookup {
        let cache = Arc::clone(&self.inner.cache);
        if !cache.uses_disk() {
            return cache.get(key, now);
        }
        let key = key.to_string();
        match tokio::task::spawn_blocking(move || cache.get(&key, now)).await {
            Ok(lookup) => lookup,
            Err(error) => {
                tracing::warn!(%error, "HTTP cache lookup task failed");
                CacheLookup::Miss
            }
        }
    }

    /// Persist a cache entry without blocking a Tokio worker. Once the lazy
    /// disk index is loaded (and the background writer is running), `put` is
    /// purely in-memory bookkeeping + a condvar notify, so call it directly.
    async fn cache_store(&self, key: String, entry: CacheEntry) {
        let cache = Arc::clone(&self.inner.cache);
        if cache.put_is_nonblocking() {
            cache.put(&key, entry);
            return;
        }
        let _ = tokio::task::spawn_blocking(move || {
            cache.put(&key, entry);
        })
        .await;
    }

    /// Clear both cache tiers and delete disk cache files.
    pub fn clear_http_cache(&self) {
        self.inner.cache.clear();
    }

    /// Evict L1 memory cache entries beyond the configured budget.
    pub fn trim_memory(&self) {
        self.inner.cache.trim_memory();
    }

    /// Change the third-party cookie blocking policy at runtime.
    pub fn set_block_third_party_cookies(&self, block: bool) {
        let mut jar = self
            .inner
            .cookies
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        jar.block_third_party_cookies = block;
    }

    /// Return the script-visible `document.cookie` string for `url`.
    ///
    /// Persistent cookies for the URL's host are hydrated from storage first
    /// so cache-hit pages see cookies written by earlier sessions. `HttpOnly`
    /// cookies are excluded; `Secure`, domain, path and expiry matching use
    /// the same jar rules as network requests. Non-HTTP(S) URLs return an
    /// empty string.
    pub fn document_cookie(&self, url: &Url, now: u64) -> String {
        if !matches!(url.scheme(), "http" | "https") {
            return String::new();
        }
        self.hydrate_cookies_at(url, now);
        let jar = self
            .inner
            .cookies
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        jar.document_cookie_header(url, now).unwrap_or_default()
    }

    /// Apply one `document.cookie` setter value for `url`.
    ///
    /// Returns `true` when `raw` parsed and was applied (stored or deleted via
    /// an expired `Max-Age`/`Expires`), or `false` for unsupported schemes,
    /// malformed input or a rejected cookie. The `HttpOnly` attribute is
    /// ignored because scripts cannot create `HttpOnly` cookies; persistent
    /// non-session cookies are written through to SQLite storage.
    pub fn set_document_cookie(&self, url: &Url, raw: &str, now: u64) -> bool {
        if !matches!(url.scheme(), "http" | "https") {
            return false;
        }
        self.hydrate_cookies_at(url, now);
        let Some(mut cookie) = CookieJar::parse_set_cookie_at(raw, url, now) else {
            return false;
        };
        // `document.cookie` cannot create HttpOnly cookies (RFC 6265 §5.3
        // ignores the attribute for script-set cookies).
        cookie.http_only = false;
        self.store_and_persist_cookie(cookie, now)
    }

    pub(crate) fn check_blocked(
        &self,
        url: &Url,
        source_url: &Url,
        resource_type: ResourceType,
    ) -> Result<(), NetError> {
        let blocker = self
            .inner
            .blocker
            .read()
            .unwrap_or_else(|poison| poison.into_inner());
        match blocker.check_request(&RequestContext {
            url,
            source_url,
            resource_type,
        }) {
            BlockDecision::Allow => Ok(()),
            BlockDecision::Block { rule_id } => Err(NetError::Blocked {
                rule_id: Some(rule_id.0),
            }),
        }
    }

    pub(crate) fn request_timeout(&self) -> Option<Duration> {
        timeout_from_ms(self.inner.config.request_timeout_ms)
    }

    async fn fetch_network(&self, req: FetchRequest) -> Result<ResourceResponse, NetError> {
        let timeout = self.request_timeout();
        let cancel = req.cancellation.clone();
        let future = self.fetch_network_inner(req);
        let run = async {
            match timeout {
                Some(duration) => tokio::time::timeout(duration, future)
                    .await
                    .map_err(|_| NetError::Timeout)?,
                None => future.await,
            }
        };
        match cancel {
            Some(token) => tokio::select! {
                biased;
                _ = token.wait() => Err(NetError::Cancelled),
                result = run => result,
            },
            None => run.await,
        }
    }

    async fn fetch_network_inner(&self, req: FetchRequest) -> Result<ResourceResponse, NetError> {
        let now = now_epoch_secs();
        let document_source = req.source_url.clone();
        let blocker_source = req.source_url.clone().unwrap_or_else(|| req.url.clone());

        // Blocker runs before cache lookup and before any socket is opened.
        self.check_blocked(&req.url, &blocker_source, req.resource_type)?;

        let (mut bypass_cache, allow_store) = request_cache_flags(&req.headers);
        // CORS responses are origin-sensitive; skip the shared HTTP cache
        // until cache keys are partitioned by CORS origin/credentials.
        let allow_store = allow_store && req.cors.is_none();
        if req.bypass_cache || req.cors.is_some() {
            bypass_cache = true;
        }

        let cache_key = req.url.as_str().to_string();
        let mut stale_entry: Option<Arc<CacheEntry>> = None;
        if req.method == HttpMethod::Get && !bypass_cache {
            match self.cache_lookup(&cache_key, now).await {
                CacheLookup::Fresh(entry) => {
                    return Ok(self.response_from_cache(&req, &entry, document_source.as_ref()));
                }
                CacheLookup::Stale(entry) => {
                    if entry.can_revalidate() {
                        stale_entry = Some(entry);
                    }
                }
                CacheLookup::Miss => {}
            }
        }

        let conditional: Vec<(String, String)> = stale_entry
            .as_ref()
            .map(|entry| {
                let mut headers = Vec::new();
                if let Some(etag) = &entry.etag {
                    headers.push(("if-none-match".to_string(), etag.clone()));
                }
                if let Some(last_modified) = &entry.last_modified {
                    headers.push(("if-modified-since".to_string(), last_modified.clone()));
                }
                headers
            })
            .unwrap_or_default();

        self.execute_chain(
            &cache_key,
            &req,
            document_source.as_ref(),
            &blocker_source,
            &conditional,
            stale_entry.as_ref(),
            now,
            allow_store,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_chain(
        &self,
        key: &str,
        req: &FetchRequest,
        document_source: Option<&Url>,
        blocker_source: &Url,
        conditional: &[(String, String)],
        stale_entry: Option<&Arc<CacheEntry>>,
        now: u64,
        allow_store: bool,
    ) -> Result<ResourceResponse, NetError> {
        let config = &self.inner.config;
        let stream = self
            .open_stream(req, conditional, document_source, blocker_source)
            .await?;
        let StreamingResponse {
            final_url,
            response,
            lease,
            https_fallback,
            redirected,
        } = stream;
        let status = response.status().as_u16();
        let headers = collect_headers(response.headers());
        let keep_alive = !connection_close(&headers);
        let body_stream = response.into_body();

        // 304 Not Modified revalidation of a stale cache entry.
        if status == 304
            && !redirected
            && !conditional.is_empty()
            && let Some(entry) = stale_entry
        {
            let _ = read_raw_body(
                body_stream,
                config.max_response_bytes,
                None,
                req.cancellation.as_ref(),
            )
            .await?;
            lease.finish(keep_alive);
            let merged = merge_304_headers(&entry.headers, &headers);
            let etag = header_value(&merged, "etag")
                .map(str::to_string)
                .or_else(|| entry.etag.clone());
            let last_modified = header_value(&merged, "last-modified")
                .map(str::to_string)
                .or_else(|| entry.last_modified.clone());
            if allow_store {
                let policy = response_cache_policy(
                    &merged,
                    last_modified.as_deref().and_then(parse_http_date),
                    now,
                );
                if policy.store {
                    let refreshed = CacheEntry {
                        url: key.to_string(),
                        final_url: final_url.as_str().to_string(),
                        status: 200,
                        headers: merged.clone(),
                        body: entry.body.clone(),
                        stored_at: now,
                        expires_at: now.saturating_add(policy.lifetime_secs),
                        etag: etag.clone(),
                        last_modified: last_modified.clone(),
                    };
                    self.cache_store(key.to_string(), refreshed).await;
                }
            }
            let security = security_for_url(&final_url);
            let is_third_party = is_third_party_url(&final_url, document_source);
            let mut response = ResourceResponse {
                url: final_url,
                status: 200,
                headers: merged,
                content_type: None,
                charset: None,
                body: entry.body.to_vec(),
                from_cache: true,
                security,
                is_third_party,
                https_fallback,
            };
            response.apply_content_type();
            cors::apply_cors_response(req, &mut response)?;
            return Ok(response);
        }

        if let Some(length) = header_value(&headers, "content-length")
            .and_then(|value| value.trim().parse::<u64>().ok())
            && length > config.max_response_bytes as u64
        {
            return Err(NetError::TooLarge);
        }
        let hint = header_value(&headers, "content-length")
            .and_then(|value| value.trim().parse::<usize>().ok());
        let raw = read_raw_body(
            body_stream,
            config.max_response_bytes,
            hint,
            req.cancellation.as_ref(),
        )
        .await?;
        lease.finish(keep_alive);

        let (headers, body) =
            if raw.len() > 64 * 1024 && header_value(&headers, "content-encoding").is_some() {
                let max_bytes = config.max_decompressed_bytes;
                let cancel = req.cancellation.clone();
                tokio::task::spawn_blocking(move || {
                    decompress_response(headers, raw, max_bytes, cancel.as_ref())
                })
                .await
                .map_err(|_| NetError::Other("decompression task panicked".to_string()))??
            } else {
                decompress_response(
                    headers,
                    raw,
                    config.max_decompressed_bytes,
                    req.cancellation.as_ref(),
                )?
            };
        let security = security_for_url(&final_url);
        let is_third_party = is_third_party_url(&final_url, document_source);
        let mut response = ResourceResponse {
            url: final_url.clone(),
            status,
            headers,
            content_type: None,
            charset: None,
            body,
            from_cache: false,
            security,
            is_third_party,
            https_fallback,
        };
        response.apply_content_type();
        cors::apply_cors_response(req, &mut response)?;

        if req.method == HttpMethod::Get && allow_store && status == 200 {
            let cache_headers: Vec<(String, String)> = response
                .headers
                .iter()
                .filter(|(name, _)| !name.eq_ignore_ascii_case("set-cookie"))
                .cloned()
                .collect();
            let policy = response_cache_policy(&cache_headers, None, now);
            if policy.store {
                let etag = header_value(&cache_headers, "etag").map(str::to_string);
                let last_modified =
                    header_value(&cache_headers, "last-modified").map(str::to_string);
                let entry = CacheEntry {
                    url: key.to_string(),
                    final_url: final_url.as_str().to_string(),
                    status: 200,
                    headers: cache_headers,
                    body: Bytes::from(response.body.clone()),
                    stored_at: now,
                    expires_at: now.saturating_add(policy.lifetime_secs),
                    etag,
                    last_modified,
                };
                self.cache_store(key.to_string(), entry).await;
            }
        }

        Ok(response)
    }

    /// Open a streaming response: runs blocker, cookies, HTTPS-First and
    /// redirect handling, but does not buffer or decompress the body.
    pub(crate) async fn open_stream(
        &self,
        req: &FetchRequest,
        conditional: &[(String, String)],
        document_source: Option<&Url>,
        blocker_source: &Url,
    ) -> Result<StreamingResponse, NetError> {
        let config = &self.inner.config;
        let now = now_epoch_secs();
        let mut current_url = req.url.clone();
        let mut method = req.method;
        let mut body: Option<Vec<u8>> = req.body.clone();
        let mut custom_headers = req.headers.clone();
        let mut redirects: u8 = 0;
        let mut visited: HashSet<String> = HashSet::new();
        visited.insert(current_url.as_str().to_string());
        let mut https_fallback = false;

        loop {
            check_cancelled(req.cancellation.as_ref())?;
            self.check_blocked(&current_url, blocker_source, req.resource_type)?;
            let upgraded = if req.upgrade_https
                && config.https_first
                && current_url.scheme() == "http"
                && !https_first_exempt(&current_url, config.https_first_exempt_local)
            {
                upgrade_https_url(&current_url)
            } else {
                None
            };
            if let Some(upgraded_url) = &upgraded {
                self.check_blocked(upgraded_url, blocker_source, req.resource_type)?;
            }

            let hop_conditional: &[(String, String)] =
                if redirects == 0 && method == HttpMethod::Get {
                    conditional
                } else {
                    &[]
                };
            let primary_url = upgraded.as_ref().unwrap_or(&current_url);
            if let Some(cors) = &req.cors {
                self.prepare_cors_hop(primary_url, req, method, &custom_headers, cors)
                    .await?;
            }
            let opened = self
                .open_hop(
                    primary_url,
                    req,
                    method,
                    &custom_headers,
                    hop_conditional,
                    document_source,
                    body.as_deref(),
                )
                .await;
            let (used_url, response, lease, hop_fallback) = match opened {
                Ok((response, lease)) => (primary_url.clone(), response, lease, false),
                Err(error) if upgraded.is_some() && is_upgrade_fallback_error(&error) => {
                    tracing::warn!(
                        %error,
                        url = %primary_url,
                        "HTTPS-First upgrade failed; falling back to http://"
                    );
                    if let Some(cors) = &req.cors {
                        self.prepare_cors_hop(&current_url, req, method, &custom_headers, cors)
                            .await?;
                    }
                    let (response, lease) = self
                        .open_hop(
                            &current_url,
                            req,
                            method,
                            &custom_headers,
                            hop_conditional,
                            document_source,
                            body.as_deref(),
                        )
                        .await?;
                    (current_url.clone(), response, lease, true)
                }
                Err(error) => return Err(error),
            };
            if hop_fallback {
                https_fallback = true;
            }
            check_cancelled(req.cancellation.as_ref())?;

            let status = response.status().as_u16();
            let headers = collect_headers(response.headers());
            // Fetch `redirect: "manual"` exposes an opaque redirect response;
            // browsers do not store Set-Cookie from it (YouTube's cookieless
            // `youtube.com/` 301 would otherwise overwrite the identity cookie
            // with one inconsistent with the visitor cookie).
            if !(is_redirect_status(status) && req.redirect_mode == crate::RedirectMode::Manual) {
                for (name, value) in &headers {
                    if name.eq_ignore_ascii_case("set-cookie") {
                        self.handle_set_cookie(value, &used_url, now);
                    }
                }
            }

            if is_redirect_status(status) && req.redirect_mode != crate::RedirectMode::Follow {
                if req.redirect_mode == crate::RedirectMode::Error {
                    return Err(NetError::Network(
                        "redirect blocked by redirect mode".to_string(),
                    ));
                }
                // Manual: return the redirect response without following Location.
            } else if is_redirect_status(status)
                && let Some(location) = header_value(&headers, "location").map(str::to_string)
            {
                drop(response);
                drop(lease);
                if redirects >= config.max_redirects {
                    return Err(NetError::Network(format!(
                        "too many redirects (max {})",
                        config.max_redirects
                    )));
                }
                let next = used_url.join(location.trim()).map_err(|error| {
                    NetError::InvalidUrl(format!("invalid redirect location {location:?}: {error}"))
                })?;
                if !matches!(next.scheme(), "http" | "https") {
                    return Err(NetError::Security(format!(
                        "redirect to forbidden scheme: {}",
                        next.scheme()
                    )));
                }
                if !visited.insert(next.as_str().to_string()) {
                    return Err(NetError::Network("redirect loop detected".to_string()));
                }
                if req.cors.is_some() {
                    cors::check_redirect_cors(&headers, req, &used_url, &next)?;
                }
                match status {
                    303 if !matches!(method, HttpMethod::Get | HttpMethod::Head) => {
                        method = HttpMethod::Get;
                        body = None;
                        strip_body_headers(&mut custom_headers);
                    }
                    301 | 302 if method == HttpMethod::Post => {
                        method = HttpMethod::Get;
                        body = None;
                        strip_body_headers(&mut custom_headers);
                    }
                    _ => {}
                }
                // Custom cookies must not leak across hops; jar cookies
                // are recomputed for each target URL.
                custom_headers.retain(|(name, _)| !name.eq_ignore_ascii_case("cookie"));
                let cross_origin_redirect = match (origin_of(&used_url), origin_of(&next)) {
                    (Some(from), Some(to)) => !from.eq_ignore_ascii_case(&to),
                    _ => true,
                };
                if cross_origin_redirect {
                    custom_headers.retain(|(name, _)| {
                        !name.eq_ignore_ascii_case("authorization")
                            && !name.eq_ignore_ascii_case("proxy-authorization")
                    });
                }
                redirects += 1;
                current_url = next;
                continue;
            }

            return Ok(StreamingResponse {
                final_url: used_url,
                response,
                lease,
                https_fallback,
                redirected: redirects > 0,
            });
        }
    }

    async fn prepare_cors_hop(
        &self,
        url: &Url,
        req: &FetchRequest,
        method: HttpMethod,
        custom_headers: &[(String, String)],
        cors: &CorsRequest,
    ) -> Result<(), NetError> {
        if cors.mode == CorsMode::SameOrigin && !cors.is_same_origin(url) {
            return Err(NetError::Cors(format!(
                "blocked by CORS policy: {url} is not same-origin"
            )));
        }
        if cors.mode == CorsMode::NoCors && !cors::is_simple_request(method, custom_headers) {
            return Err(NetError::Cors(
                "blocked by CORS policy: non-simple request in no-cors mode".to_string(),
            ));
        }
        self.ensure_cors_preflight(url, req, method, custom_headers, cors)
            .await
    }

    async fn ensure_cors_preflight(
        &self,
        url: &Url,
        req: &FetchRequest,
        method: HttpMethod,
        custom_headers: &[(String, String)],
        cors: &CorsRequest,
    ) -> Result<(), NetError> {
        if cors.mode != CorsMode::Cors
            || cors.is_same_origin(url)
            || cors::is_simple_request(method, custom_headers)
        {
            return Ok(());
        }
        let requested_headers = cors::non_simple_request_headers(custom_headers);
        let effective = cors::effective_credentials(req, url);
        let key = PreflightKey {
            origin: cors.serialized_origin().to_string(),
            url: url.as_str().to_string(),
            method,
            headers: requested_headers.clone(),
            credentials: effective,
        };
        let now = now_epoch_secs();
        {
            let mut cache = self
                .inner
                .preflight_cache
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if let Some(expires_at) = cache.get(&key).copied() {
                if expires_at > now {
                    return Ok(());
                }
                cache.remove(&key);
            }
        }

        let config = &self.inner.config;
        let mut headers: Vec<(String, String)> = Vec::new();
        set_header(&mut headers, "user-agent", &config.user_agent);
        set_header(&mut headers, "accept", "*/*");
        set_header(&mut headers, "accept-encoding", "gzip, deflate, br");
        if config.send_dnt {
            set_header(&mut headers, "dnt", "1");
        }
        for (name, value) in
            cors::preflight_request_headers(cors.serialized_origin(), method, &requested_headers)
        {
            set_header(&mut headers, &name, &value);
        }
        let header_map = build_header_map(&headers);
        let (response, lease) = self
            .inner
            .transport
            .request(
                url,
                HttpMethod::Options,
                &header_map,
                None,
                timeout_from_ms(config.connect_timeout_ms),
                req.cancellation.as_ref(),
            )
            .await?;
        let status = response.status().as_u16();
        let response_headers = collect_headers(response.headers());
        let keep_alive = !connection_close(&response_headers);
        let _ = read_raw_body(
            response.into_body(),
            config.max_response_bytes,
            None,
            req.cancellation.as_ref(),
        )
        .await?;
        lease.finish(keep_alive);
        if !(200..300).contains(&status) {
            return Err(NetError::Cors(format!(
                "preflight failed with HTTP status {status}"
            )));
        }
        let max_age = cors::validate_preflight_response(
            &response_headers,
            cors.serialized_origin(),
            method,
            &requested_headers,
            effective,
        )
        .map_err(|message| {
            NetError::Cors(format!("blocked by CORS policy: preflight: {message}"))
        })?;
        if max_age > 0 {
            let mut cache = self
                .inner
                .preflight_cache
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            cache.retain(|_, expires_at| *expires_at > now);
            if cache.len() >= MAX_PREFLIGHT_CACHE_ENTRIES
                && let Some(oldest) = cache
                    .iter()
                    .min_by_key(|(_, expires_at)| **expires_at)
                    .map(|(key, _)| key.clone())
            {
                cache.remove(&oldest);
            }
            cache.insert(key, now.saturating_add(max_age));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn open_hop(
        &self,
        url: &Url,
        req: &FetchRequest,
        method: HttpMethod,
        custom_headers: &[(String, String)],
        conditional: &[(String, String)],
        document_source: Option<&Url>,
        body: Option<&[u8]>,
    ) -> Result<(hyper::Response<Incoming>, ConnLease), NetError> {
        let headers = self
            .build_request_headers(
                url,
                req,
                method,
                custom_headers,
                conditional,
                document_source,
            )
            .await;
        let header_map = build_header_map(&headers);
        let bytes = if method.allows_body() {
            body.map(Bytes::copy_from_slice)
        } else {
            None
        };
        self.inner
            .transport
            .request(
                url,
                method,
                &header_map,
                bytes,
                timeout_from_ms(self.inner.config.connect_timeout_ms),
                req.cancellation.as_ref(),
            )
            .await
    }

    async fn build_request_headers(
        &self,
        attempt_url: &Url,
        req: &FetchRequest,
        method: HttpMethod,
        custom_headers: &[(String, String)],
        conditional: &[(String, String)],
        document_source: Option<&Url>,
    ) -> Vec<(String, String)> {
        let config = &self.inner.config;
        let mut headers: Vec<(String, String)> = Vec::new();
        set_header(&mut headers, "user-agent", &config.user_agent);
        let accept = if matches!(
            req.resource_type,
            ResourceType::Document | ResourceType::Frame
        ) {
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"
        } else {
            "*/*"
        };
        set_header(&mut headers, "accept", accept);
        set_header(&mut headers, "accept-encoding", "gzip, deflate, br");
        if config.send_dnt {
            set_header(&mut headers, "dnt", "1");
        }
        let referer = req
            .referrer
            .as_ref()
            .or_else(|| document_source.filter(|url| matches!(url.scheme(), "http" | "https")));
        if let Some(referer) = referer {
            let mut referer = referer.clone();
            referer.set_fragment(None);
            set_header(&mut headers, "referer", referer.as_str());
        }
        let cors = req.cors.as_ref();
        let effective_credentials = cors::effective_credentials(req, attempt_url);
        for (name, value) in custom_headers {
            if cors.is_some() {
                let lower = name.trim().to_ascii_lowercase();
                if matches!(
                    lower.as_str(),
                    "origin" | "cookie" | "host" | "content-length"
                ) {
                    continue;
                }
            }
            if let Some((name, value)) = sanitize_header(name, value) {
                set_header(&mut headers, &name, &value);
            }
        }
        if let Some(cors) = cors
            && cors.mode == CorsMode::Cors
            && let Some((name, value)) = sanitize_header("origin", cors.serialized_origin())
        {
            set_header(&mut headers, &name, &value);
        }
        if method == HttpMethod::Get {
            for (name, value) in conditional {
                set_header(&mut headers, name, value);
            }
        }
        if effective_credentials != CredentialsMode::Omit
            && !headers
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("cookie"))
        {
            self.hydrate_cookies_async(attempt_url).await;
            let is_third_party = is_third_party_url(attempt_url, document_source);
            let cookie = {
                let jar = self
                    .inner
                    .cookies
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                jar.cookie_header(attempt_url, is_third_party, now_epoch_secs())
            };
            if let Some(cookie) = cookie {
                set_header(&mut headers, "cookie", &cookie);
            }
        }
        headers
    }

    async fn hydrate_cookies_async(&self, url: &Url) {
        self.hydrate_cookies_at_async(url, now_epoch_secs()).await;
    }

    fn hydrate_cookies_at(&self, url: &Url, now: u64) {
        let Some(storage) = &self.inner.storage else {
            return;
        };
        let Some(host) = url_host_for_cookies(url) else {
            return;
        };
        if self.cookie_host_loaded(&host) {
            return;
        }
        let records = {
            let storage = storage.lock().unwrap_or_else(|poison| poison.into_inner());
            storage.cookies_for_host(&host)
        };
        self.apply_hydrated_cookies(&host, records, now);
    }

    async fn hydrate_cookies_at_async(&self, url: &Url, now: u64) {
        let Some(storage) = self.inner.storage.clone() else {
            return;
        };
        let Some(host) = url_host_for_cookies(url) else {
            return;
        };
        if self.cookie_host_loaded(&host) {
            return;
        }
        let host_for_task = host.clone();
        let records = tokio::task::spawn_blocking(move || {
            let storage = storage.lock().unwrap_or_else(|poison| poison.into_inner());
            storage.cookies_for_host(&host_for_task)
        })
        .await;
        match records {
            Ok(records) => self.apply_hydrated_cookies(&host, records, now),
            Err(error) => {
                tracing::warn!(%error, %host, "failed to load cookies from storage");
                self.mark_cookie_host_loaded(&host);
            }
        }
    }

    fn cookie_host_loaded(&self, host: &str) -> bool {
        let loaded = self
            .inner
            .cookie_hosts
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        loaded.contains(host)
    }

    fn mark_cookie_host_loaded(&self, host: &str) {
        let mut loaded = self
            .inner
            .cookie_hosts
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        loaded.insert(host.to_string());
    }

    fn apply_hydrated_cookies(
        &self,
        host: &str,
        records: Result<Vec<CookieRecord>, StorageError>,
        now: u64,
    ) {
        match records {
            Ok(records) => {
                {
                    let mut jar = self
                        .inner
                        .cookies
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner());
                    for record in records {
                        if let Some(cookie) = cookie_from_record(record) {
                            jar.store(cookie, now);
                        }
                    }
                }
                // Mark loaded only after the jar is updated so concurrent
                // requests never observe a loaded host with missing cookies.
                self.mark_cookie_host_loaded(host);
            }
            Err(error) => {
                tracing::warn!(%error, %host, "failed to load cookies from storage");
                self.mark_cookie_host_loaded(host);
            }
        }
    }

    fn handle_set_cookie(&self, header: &str, request_url: &Url, now: u64) {
        let Some(cookie) = CookieJar::parse_set_cookie_at(header, request_url, now) else {
            return;
        };
        let (_, persist) = self.store_cookie_in_jar(cookie, now);
        if let Some((cookie, expired)) = persist {
            self.persist_cookie_queued(&cookie, expired);
        }
    }

    fn store_cookie_in_jar(&self, cookie: Cookie, now: u64) -> (bool, Option<(Cookie, bool)>) {
        let expired = cookie.expires.is_some_and(|expires| expires <= now);
        let stored = {
            let mut jar = self
                .inner
                .cookies
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            jar.store(cookie.clone(), now)
        };
        if expired {
            (true, Some((cookie, true)))
        } else if stored {
            (stored, Some((cookie, false)))
        } else {
            (stored, None)
        }
    }

    /// Store a parsed cookie in the shared jar and persist non-session
    /// cookies (including deletion directives) through SQLite storage.
    fn store_and_persist_cookie(&self, cookie: Cookie, now: u64) -> bool {
        let (result, persist) = self.store_cookie_in_jar(cookie, now);
        if let Some((cookie, expired)) = persist {
            self.persist_cookie(&cookie, expired);
        }
        result
    }

    /// Persist a cookie without blocking the response path: enqueue it on the
    /// coalescing writer (first-insertion FIFO ordering preserved per client).
    /// The synchronous fallback only runs when the writer is unavailable or
    /// closed; normal saturation never blocks the caller.
    fn persist_cookie_queued(&self, cookie: &Cookie, expired: bool) {
        let Some(storage) = &self.inner.storage else {
            return;
        };
        let Some(plan) = CookiePersistPlan::new(cookie, expired) else {
            return;
        };
        if let Some(writer) = &self.inner.cookie_writer {
            if let Some(plan) = writer.enqueue(plan) {
                apply_cookie_plan(storage, &plan);
            }
        } else {
            apply_cookie_plan(storage, &plan);
        }
    }

    /// Synchronous `document.cookie` write path: enqueue then flush so the
    /// write is durable and ordered before the call returns.
    fn persist_cookie(&self, cookie: &Cookie, expired: bool) {
        let Some(storage) = &self.inner.storage else {
            return;
        };
        let Some(plan) = CookiePersistPlan::new(cookie, expired) else {
            return;
        };
        if let Some(writer) = &self.inner.cookie_writer {
            if let Some(plan) = writer.enqueue(plan) {
                // The worker is gone/closed; apply synchronously so the
                // document.cookie write still lands before returning.
                apply_cookie_plan(storage, &plan);
            }
            writer.flush();
        } else {
            apply_cookie_plan(storage, &plan);
        }
    }

    fn response_from_cache(
        &self,
        req: &FetchRequest,
        entry: &CacheEntry,
        document_source: Option<&Url>,
    ) -> ResourceResponse {
        let final_url = Url::parse(&entry.final_url).unwrap_or_else(|_| req.url.clone());
        let security = security_for_url(&final_url);
        let is_third_party = is_third_party_url(&final_url, document_source);
        let mut response = ResourceResponse {
            url: final_url,
            status: entry.status,
            headers: entry.headers.clone(),
            content_type: None,
            charset: None,
            body: entry.body.to_vec(),
            from_cache: true,
            security,
            is_third_party,
            https_fallback: false,
        };
        response.apply_content_type();
        response
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        let Some(runtime) = self.runtime.take() else {
            return;
        };
        // Dropping a Tokio runtime inside an async context panics. When the
        // last client handle is dropped on a runtime thread, hand the runtime
        // to a short-lived OS thread so shutdown is always safe.
        if tokio::runtime::Handle::try_current().is_ok() {
            let _ = std::thread::Builder::new()
                .name("browser-net-shutdown".to_string())
                .spawn(move || drop(runtime));
        } else {
            drop(runtime);
        }
    }
}

impl std::fmt::Debug for NetClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NetClient")
            .field("config", &self.inner.config)
            .finish()
    }
}

fn load_or_build_blocker(config: &NetConfig) -> BlockerEngine {
    let Some(path) = blocker_index_path(config) else {
        return BlockerEngine::with_builtin_rules();
    };
    match BlockerEngine::load_index(&path) {
        Ok(engine) => engine,
        Err(error) => {
            tracing::debug!(%error, path = %path.display(), "compiling built-in blocker rules");
            let engine = BlockerEngine::with_builtin_rules();
            if let Some(parent) = path.parent()
                && !parent.as_os_str().is_empty()
            {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Err(save_error) = engine.save_index(&path) {
                tracing::debug!(%save_error, "failed to save blocker index cache");
            }
            engine
        }
    }
}

fn blocker_index_path(config: &NetConfig) -> Option<std::path::PathBuf> {
    let dir = config.cache_dir.as_ref()?;
    if dir.file_name().and_then(|name| name.to_str()) == Some("http")
        && let Some(parent) = dir.parent()
        && !parent.as_os_str().is_empty()
    {
        return Some(parent.join("blocker-index.bin"));
    }
    Some(dir.join("blocker-index.bin"))
}

fn set_header(headers: &mut Vec<(String, String)>, name: &str, value: &str) {
    headers.retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
    headers.push((name.to_ascii_lowercase(), value.to_string()));
}

fn sanitize_header(name: &str, value: &str) -> Option<(String, String)> {
    let name = HeaderName::from_bytes(name.trim().as_bytes()).ok()?;
    let value = HeaderValue::from_str(value).ok()?;
    let value = String::from_utf8_lossy(value.as_bytes()).into_owned();
    Some((name.as_str().to_string(), value))
}

fn build_header_map(headers: &[(String, String)]) -> HeaderMap {
    let mut map = HeaderMap::new();
    for (name, value) in headers {
        let Ok(name) = HeaderName::from_bytes(name.as_bytes()) else {
            continue;
        };
        let Ok(value) = HeaderValue::from_str(value) else {
            continue;
        };
        map.insert(name, value);
    }
    map
}

pub(crate) fn collect_headers(headers: &HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|(name, value)| {
            (
                name.as_str().to_string(),
                String::from_utf8_lossy(value.as_bytes()).into_owned(),
            )
        })
        .collect()
}

pub(crate) fn connection_close(headers: &[(String, String)]) -> bool {
    header_value(headers, "connection")
        .map(|value| {
            value
                .split(',')
                .any(|token| token.trim().eq_ignore_ascii_case("close"))
        })
        .unwrap_or(false)
}

fn strip_body_headers(custom_headers: &mut Vec<(String, String)>) {
    custom_headers.retain(|(name, _)| {
        !name.eq_ignore_ascii_case("content-type")
            && !name.eq_ignore_ascii_case("content-length")
            && !name.eq_ignore_ascii_case("content-encoding")
    });
}

fn is_redirect_status(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

fn is_upgrade_fallback_error(error: &NetError) -> bool {
    matches!(error, NetError::Network(_) | NetError::Timeout)
}

fn https_first_exempt(url: &Url, exempt_local: bool) -> bool {
    if !exempt_local {
        return false;
    }
    url.host_str()
        .is_some_and(|host| is_local_host(host) || is_private_ipv4(host))
}

fn upgrade_https_url(url: &Url) -> Option<Url> {
    if url.scheme() != "http" {
        return None;
    }
    let mut upgraded = url.clone();
    upgraded.set_scheme("https").ok()?;
    if upgraded.port() == Some(80) {
        upgraded.set_port(None).ok()?;
    }
    Some(upgraded)
}

fn security_for_url(url: &Url) -> SecurityState {
    match url.scheme() {
        "https" => {
            if url
                .host_str()
                .is_some_and(|host| is_local_host(host) || is_private_ipv4(host))
            {
                SecurityState::Local
            } else {
                SecurityState::Secure
            }
        }
        "http" => {
            if url
                .host_str()
                .is_some_and(|host| is_local_host(host) || is_private_ipv4(host))
            {
                SecurityState::Local
            } else {
                SecurityState::Insecure
            }
        }
        "file" => SecurityState::Local,
        "about" | "data" => SecurityState::Internal,
        _ => SecurityState::Insecure,
    }
}

pub(crate) fn is_third_party_url(target: &Url, document_source: Option<&Url>) -> bool {
    let Some(source) = document_source else {
        return false;
    };
    let target_host = target.host_str().map(browser_blocker::normalize_host);
    let source_host = source.host_str().map(browser_blocker::normalize_host);
    match (target_host, source_host) {
        (Some(target), Some(source)) if !target.is_empty() && !source.is_empty() => {
            browser_blocker::registrable_domain(&target)
                != browser_blocker::registrable_domain(&source)
        }
        _ => false,
    }
}

fn url_host_for_cookies(url: &Url) -> Option<String> {
    let host = url.host_str()?.trim().to_ascii_lowercase();
    let host = host
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(&host)
        .trim_end_matches('.')
        .to_string();
    if host.is_empty() { None } else { Some(host) }
}

fn cookie_from_record(record: CookieRecord) -> Option<Cookie> {
    let host_only = !record.host.starts_with('.');
    let domain = record
        .host
        .trim_start_matches('.')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if domain.is_empty() || record.name.is_empty() {
        return None;
    }
    Some(Cookie {
        name: record.name,
        value: record.value,
        domain,
        path: record.path,
        expires: record
            .expires_at
            .and_then(|expires| u64::try_from(expires).ok()),
        secure: record.secure,
        http_only: record.http_only,
        same_site: SameSite::parse(&record.same_site),
        host_only,
    })
}

/// Soft cap for distinct cookie keys pending in memory. Repeated updates for
/// one key coalesce, so normal browsing stays far below this. Above the soft
/// cap the queue keeps growing (bounded by the hard cap) instead of evicting
/// or blocking the caller.
const COOKIE_PENDING_SOFT_CAPACITY: usize = 4096;

/// Hard cap for distinct cookie keys pending in memory. If the queue reaches
/// this many keys, the oldest non-in-flight pending plan is dropped with a
/// warning to bound memory; the newest write for that key is lost. This is a
/// last-resort backstop for a stalled storage layer and is never expected in
/// normal browsing (the worker drains batches continuously).
const COOKIE_PENDING_HARD_CAPACITY: usize = 16384;

/// Semantic cookie identity `(domain, path, name)`: updates (including
/// host-only vs domain cookie flips and deletions) coalesce to the latest
/// plan for the same cookie.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CookieKey {
    domain: String,
    path: String,
    name: String,
}

#[derive(Default)]
struct CookieQueue {
    pending: HashMap<CookieKey, CookiePersistPlan>,
    /// FIFO of keys in `pending` (first insertion order; coalesced updates
    /// keep their original slot).
    order: VecDeque<CookieKey>,
    /// Keys currently being applied by the worker. In-flight keys are
    /// removed from `pending` when a batch starts, so hard-cap eviction can
    /// never touch an in-flight key and a newer write cannot race ahead of
    /// an older in-flight write for the same key.
    in_flight: HashSet<CookieKey>,
    /// Approximate bytes held by `pending` plans, used for memory accounting
    /// and hard-cap diagnostics.
    pending_bytes: usize,
    /// Number of plans dropped because the hard cap was reached.
    dropped: usize,
    /// Whether crossing the soft cap has already been logged.
    soft_cap_warned: bool,
    flush_waiters: Vec<SyncSender<()>>,
    shutdown: bool,
    closed: bool,
}

impl CookieQueue {
    /// Queue `plan`, coalescing by semantic cookie key. Returns `Some` only
    /// when the queue is closed (the worker is gone), so callers must apply
    /// the plan synchronously. Normal saturation never returns a plan: the
    /// queue grows from the soft cap to the hard cap, and past the hard cap
    /// the oldest non-in-flight pending write is dropped with a warning.
    fn enqueue(&mut self, plan: CookiePersistPlan) -> Option<CookiePersistPlan> {
        if self.closed {
            return Some(plan);
        }
        let key = plan.key();
        let plan_bytes = plan.estimated_bytes();
        if let Some(previous) = self.pending.get(&key) {
            self.pending_bytes = self
                .pending_bytes
                .saturating_sub(previous.estimated_bytes())
                .saturating_add(plan_bytes);
            self.pending.insert(key, plan);
            return None;
        }
        if self.pending.len() >= COOKIE_PENDING_HARD_CAPACITY {
            let mut skipped = Vec::new();
            let mut evicted = None;
            while let Some(old_key) = self.order.pop_front() {
                if self.in_flight.contains(&old_key) {
                    skipped.push(old_key);
                    continue;
                }
                if let Some(old_plan) = self.pending.remove(&old_key) {
                    self.pending_bytes = self
                        .pending_bytes
                        .saturating_sub(old_plan.estimated_bytes());
                    evicted = Some(old_key);
                    break;
                }
            }
            for skipped_key in skipped.into_iter().rev() {
                self.order.push_front(skipped_key);
            }
            match evicted {
                Some(old_key) => {
                    self.dropped = self.dropped.saturating_add(1);
                    tracing::warn!(
                        key = ?old_key,
                        pending = self.pending.len(),
                        pending_bytes = self.pending_bytes,
                        dropped = self.dropped,
                        "cookie pending queue reached hard cap; dropped oldest pending write"
                    );
                }
                None => {
                    self.dropped = self.dropped.saturating_add(1);
                    tracing::warn!(
                        pending = self.pending.len(),
                        pending_bytes = self.pending_bytes,
                        dropped = self.dropped,
                        "cookie pending queue reached hard cap with no evictable entry; dropped new write"
                    );
                    return None;
                }
            }
        } else if self.pending.len() >= COOKIE_PENDING_SOFT_CAPACITY && !self.soft_cap_warned {
            self.soft_cap_warned = true;
            tracing::warn!(
                pending = self.pending.len(),
                pending_bytes = self.pending_bytes,
                "cookie pending queue above soft cap; growing toward hard cap"
            );
        }
        self.pending_bytes = self.pending_bytes.saturating_add(plan_bytes);
        self.pending.insert(key.clone(), plan);
        self.order.push_back(key);
        None
    }
}

struct CookieWriterShared {
    queue: Mutex<CookieQueue>,
    wake: Condvar,
}

/// Coalescing background writer for persistent cookie SQLite updates.
///
/// `enqueue` never blocks: repeated updates for the same `(domain, path, name)`
/// overwrite the pending plan so the latest write wins. Cross-key ordering is
/// FIFO by first insertion, which is sufficient because SQLite rows are keyed
/// independently by `(host, path, name)`; a host-only/domain flip or deletion
/// touches the same semantic key and therefore coalesces in order. Distinct
/// pending keys grow from a soft cap (4096) to a hard cap (16384); only at the
/// hard cap is the oldest non-in-flight plan dropped (with a warning), never
/// the caller blocked.
struct CookieWriter {
    shared: Arc<CookieWriterShared>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl CookieWriter {
    fn spawn(storage: Arc<Mutex<Storage>>) -> Option<Self> {
        let shared = Arc::new(CookieWriterShared {
            queue: Mutex::new(CookieQueue::default()),
            wake: Condvar::new(),
        });
        let thread_shared = Arc::clone(&shared);
        let handle = std::thread::Builder::new()
            .name("browser-net-cookie".to_string())
            .spawn(move || run_cookie_writer(storage, thread_shared));
        match handle {
            Ok(handle) => Some(Self {
                shared,
                handle: Some(handle),
            }),
            Err(error) => {
                tracing::warn!(?error, "failed to start cookie writer thread");
                None
            }
        }
    }

    /// Enqueue a write without blocking. Returns a plan back only when the
    /// queue is closed (the worker is gone) so the caller must apply it
    /// synchronously. Normal saturation never blocks: the queue grows from the
    /// soft cap to the hard cap, and at the hard cap the oldest non-in-flight
    /// pending plan is dropped with a warning.
    fn enqueue(&self, plan: CookiePersistPlan) -> Option<CookiePersistPlan> {
        let result = {
            let mut queue = self
                .shared
                .queue
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            queue.enqueue(plan)
        };
        if result.is_none() {
            self.shared.wake.notify_one();
        }
        result
    }

    /// Block until every previously enqueued write has been applied.
    fn flush(&self) {
        let (ack_tx, ack_rx) = sync_channel::<()>(1);
        {
            let mut queue = self
                .shared
                .queue
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if queue.closed {
                return;
            }
            queue.flush_waiters.push(ack_tx);
        }
        self.shared.wake.notify_all();
        let _ = ack_rx.recv();
    }
}

impl Drop for CookieWriter {
    fn drop(&mut self) {
        // The worker drains pending writes before exiting, so joining makes
        // pending persistence durable before storage is released.
        {
            let mut queue = self
                .shared
                .queue
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            queue.shutdown = true;
            queue.closed = true;
            self.shared.wake.notify_all();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

enum CookieWork {
    Batch(Vec<CookiePersistPlan>),
    Flush(Vec<SyncSender<()>>),
}

fn run_cookie_writer(storage: Arc<Mutex<Storage>>, shared: Arc<CookieWriterShared>) {
    loop {
        let work = {
            let mut queue = shared
                .queue
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            loop {
                if !queue.order.is_empty() {
                    let mut batch = Vec::new();
                    let mut keys = Vec::new();
                    while let Some(key) = queue.order.pop_front() {
                        if let Some(plan) = queue.pending.remove(&key) {
                            queue.pending_bytes =
                                queue.pending_bytes.saturating_sub(plan.estimated_bytes());
                            keys.push(key);
                            batch.push(plan);
                        }
                    }
                    if !batch.is_empty() {
                        queue.in_flight.extend(keys);
                        break CookieWork::Batch(batch);
                    }
                }
                if !queue.flush_waiters.is_empty() {
                    break CookieWork::Flush(std::mem::take(&mut queue.flush_waiters));
                }
                if queue.shutdown {
                    return;
                }
                queue = shared
                    .wake
                    .wait(queue)
                    .unwrap_or_else(|poison| poison.into_inner());
            }
        };
        match work {
            CookieWork::Batch(plans) => {
                apply_cookie_batch(&storage, &plans);
                let mut queue = shared
                    .queue
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                for plan in &plans {
                    queue.in_flight.remove(&plan.key());
                }
            }
            CookieWork::Flush(waiters) => {
                for ack in waiters {
                    let _ = ack.send(());
                }
            }
        }
    }
}

fn apply_cookie_batch(storage: &Mutex<Storage>, plans: &[CookiePersistPlan]) {
    let mut ops: Vec<(CookieRecord, bool)> = Vec::with_capacity(plans.len() * 2);
    for plan in plans {
        ops.extend(plan.batch_ops());
    }
    let result = {
        let storage = storage.lock().unwrap_or_else(|poison| poison.into_inner());
        storage.persist_cookies_batch(&ops)
    };
    if let Err(error) = result {
        tracing::warn!(%error, "failed to persist cookies to storage");
    }
}

fn apply_cookie_plan(storage: &Mutex<Storage>, plan: &CookiePersistPlan) {
    let result = {
        let storage = storage.lock().unwrap_or_else(|poison| poison.into_inner());
        plan.apply(&storage)
    };
    if let Err(error) = result {
        tracing::warn!(%error, "failed to persist cookie to storage");
    }
}

/// Prepared SQLite write for one persistent cookie (or deletion directive).
struct CookiePersistPlan {
    canonical_host: String,
    alternate_host: String,
    record: CookieRecord,
    expired: bool,
}

impl CookiePersistPlan {
    fn new(cookie: &Cookie, expired: bool) -> Option<Self> {
        // Session cookies stay in memory only.
        let expires = cookie.expires?;
        let bare_host = cookie.domain.clone();
        let dotted_host = format!(".{}", cookie.domain);
        let canonical_host = if cookie.host_only {
            bare_host.clone()
        } else {
            dotted_host.clone()
        };
        let alternate_host = if cookie.host_only {
            dotted_host
        } else {
            bare_host
        };
        let record = CookieRecord {
            host: canonical_host.clone(),
            path: cookie.path.clone(),
            name: cookie.name.clone(),
            value: cookie.value.clone(),
            expires_at: Some(i64::try_from(expires).unwrap_or(i64::MAX)),
            secure: cookie.secure,
            http_only: cookie.http_only,
            same_site: cookie.same_site.as_str().to_string(),
        };
        Some(Self {
            canonical_host,
            alternate_host,
            record,
            expired,
        })
    }

    fn key(&self) -> CookieKey {
        CookieKey {
            domain: self.record.host.trim_start_matches('.').to_string(),
            path: self.record.path.clone(),
            name: self.record.name.clone(),
        }
    }

    /// Approximate heap footprint of this pending plan for queue accounting.
    fn estimated_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.canonical_host.len()
            + self.alternate_host.len()
            + self.record.host.len()
            + self.record.path.len()
            + self.record.name.len()
            + self.record.value.len()
            + self.record.same_site.len()
    }

    /// SQLite operations for this plan: upsert canonical + delete alternate,
    /// or delete both rows for a deletion directive.
    fn batch_ops(&self) -> [(CookieRecord, bool); 2] {
        let alternate = CookieRecord {
            host: self.alternate_host.clone(),
            ..self.record.clone()
        };
        if self.expired {
            [
                (
                    CookieRecord {
                        host: self.canonical_host.clone(),
                        ..self.record.clone()
                    },
                    true,
                ),
                (alternate, true),
            ]
        } else {
            [(self.record.clone(), false), (alternate, true)]
        }
    }

    fn apply(&self, storage: &Storage) -> Result<(), StorageError> {
        if self.expired {
            let first =
                storage.delete_cookie(&self.canonical_host, &self.record.path, &self.record.name);
            let second =
                storage.delete_cookie(&self.alternate_host, &self.record.path, &self.record.name);
            first.and(second.map(|_| ()))
        } else {
            match storage.upsert_cookie(&self.record) {
                Ok(()) => storage
                    .delete_cookie(&self.alternate_host, &self.record.path, &self.record.name)
                    .map(|_| ()),
                Err(error) => Err(error),
            }
        }
    }
}

fn merge_304_headers(
    cached: &[(String, String)],
    update: &[(String, String)],
) -> Vec<(String, String)> {
    let mut merged = cached.to_vec();
    for (name, value) in update {
        if name.eq_ignore_ascii_case("content-length")
            || name.eq_ignore_ascii_case("transfer-encoding")
            || name.eq_ignore_ascii_case("content-encoding")
            || name.eq_ignore_ascii_case("connection")
            || name.eq_ignore_ascii_case("keep-alive")
            || name.eq_ignore_ascii_case("set-cookie")
        {
            continue;
        }
        merged.retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
        merged.push((name.clone(), value.clone()));
    }
    merged
}

pub(crate) async fn read_raw_body(
    mut body: Incoming,
    max_bytes: usize,
    size_hint: Option<usize>,
    cancellation: Option<&CancellationToken>,
) -> Result<Vec<u8>, NetError> {
    // Do not trust a server-provided Content-Length for large reservations.
    let reserve = size_hint.unwrap_or(0).min(max_bytes).min(1024 * 1024);
    let mut out = Vec::with_capacity(reserve);
    loop {
        check_cancelled(cancellation)?;
        let Some(frame) = cancellable(cancellation, body.frame()).await? else {
            break;
        };
        let frame =
            frame.map_err(|error| NetError::Network(format!("response body error: {error}")))?;
        if let Ok(data) = frame.into_data() {
            if data.is_empty() {
                continue;
            }
            let new_len = out
                .len()
                .checked_add(data.len())
                .ok_or(NetError::TooLarge)?;
            if new_len > max_bytes {
                return Err(NetError::TooLarge);
            }
            out.extend_from_slice(&data);
        }
    }
    Ok(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn url(value: &str) -> Url {
        Url::parse(value).unwrap()
    }

    #[test]
    fn https_upgrade_and_exemption_rules() {
        let http = url("http://example.com/a?b=1");
        assert_eq!(
            upgrade_https_url(&http).unwrap().as_str(),
            "https://example.com/a?b=1"
        );
        assert!(upgrade_https_url(&url("https://example.com/")).is_none());
        assert!(upgrade_https_url(&url("about:blank")).is_none());

        assert!(https_first_exempt(&url("http://localhost:3000/"), true));
        assert!(https_first_exempt(&url("http://127.0.0.1/"), true));
        assert!(https_first_exempt(&url("http://192.168.1.4/"), true));
        assert!(!https_first_exempt(&url("http://example.com/"), true));
        assert!(!https_first_exempt(&url("http://localhost:3000/"), false));
    }

    #[test]
    fn third_party_and_security_classification() {
        let source = url("https://www.example.com/page");
        assert!(!is_third_party_url(
            &url("https://cdn.example.com/x.js"),
            Some(&source)
        ));
        assert!(is_third_party_url(
            &url("https://tracker.other.com/x.js"),
            Some(&source)
        ));
        assert!(!is_third_party_url(
            &url("https://tracker.other.com/"),
            None
        ));

        assert_eq!(
            security_for_url(&url("https://example.com/")),
            SecurityState::Secure
        );
        assert_eq!(
            security_for_url(&url("http://example.com/")),
            SecurityState::Insecure
        );
        assert_eq!(
            security_for_url(&url("http://localhost/")),
            SecurityState::Local
        );
        assert_eq!(
            security_for_url(&url("https://127.0.0.1/")),
            SecurityState::Local
        );
        assert_eq!(
            security_for_url(&url("file:///tmp/a")),
            SecurityState::Local
        );
        assert_eq!(
            security_for_url(&url("about:blank")),
            SecurityState::Internal
        );
        assert_eq!(
            security_for_url(&url("data:text/plain,hi")),
            SecurityState::Internal
        );
    }

    #[test]
    fn upgrade_fallback_error_classification() {
        assert!(is_upgrade_fallback_error(&NetError::Network(
            "refused".into()
        )));
        assert!(is_upgrade_fallback_error(&NetError::Timeout));
        assert!(!is_upgrade_fallback_error(&NetError::Security(
            "cert".into()
        )));
        assert!(!is_upgrade_fallback_error(&NetError::Cancelled));
        assert!(!is_upgrade_fallback_error(&NetError::Blocked {
            rule_id: None
        }));
    }

    #[test]
    fn header_helpers() {
        let headers = vec![
            ("Content-Type".to_string(), "text/plain".to_string()),
            ("Connection".to_string(), "keep-alive, close".to_string()),
        ];
        assert!(connection_close(&headers));
        assert_eq!(header_value(&headers, "content-type"), Some("text/plain"));

        let mut custom = vec![
            ("Content-Type".to_string(), "application/json".to_string()),
            ("X-Keep".to_string(), "1".to_string()),
        ];
        strip_body_headers(&mut custom);
        assert_eq!(custom, vec![("X-Keep".to_string(), "1".to_string())]);

        let mut list = Vec::new();
        set_header(&mut list, "Accept", "a");
        set_header(&mut list, "accept", "b");
        assert_eq!(list, vec![("accept".to_string(), "b".to_string())]);
        assert!(sanitize_header("bad header", "x").is_none());
        assert!(sanitize_header("x-test", "bad\nvalue").is_none());
        let map = build_header_map(&list);
        assert_eq!(map.get("accept").and_then(|v| v.to_str().ok()), Some("b"));
    }

    #[test]
    fn merge_304_headers_preserves_body_headers() {
        let cached = vec![
            ("content-type".to_string(), "text/plain".to_string()),
            ("content-length".to_string(), "5".to_string()),
            ("x-old".to_string(), "1".to_string()),
        ];
        let update = vec![
            ("content-type".to_string(), "text/html".to_string()),
            ("content-length".to_string(), "0".to_string()),
            ("x-new".to_string(), "2".to_string()),
            ("etag".to_string(), "\"v2\"".to_string()),
        ];
        let merged = merge_304_headers(&cached, &update);
        assert_eq!(header_value(&merged, "content-type"), Some("text/html"));
        assert_eq!(header_value(&merged, "content-length"), Some("5"));
        assert_eq!(header_value(&merged, "x-old"), Some("1"));
        assert_eq!(header_value(&merged, "x-new"), Some("2"));
        assert_eq!(header_value(&merged, "etag"), Some("\"v2\""));
    }

    fn cookie_plan(domain: &str, name: &str, value: &str, expired: bool) -> CookiePersistPlan {
        let cookie = Cookie {
            name: name.to_string(),
            value: value.to_string(),
            domain: domain.to_string(),
            path: "/".to_string(),
            expires: Some(1_900_000_000),
            secure: false,
            http_only: false,
            same_site: SameSite::Lax,
            host_only: true,
        };
        CookiePersistPlan::new(&cookie, expired).unwrap()
    }

    fn writer_without_worker() -> CookieWriter {
        CookieWriter {
            shared: Arc::new(CookieWriterShared {
                queue: Mutex::new(CookieQueue::default()),
                wake: Condvar::new(),
            }),
            handle: None,
        }
    }

    #[test]
    fn cookie_writer_coalesces_per_key_and_bounds_pending() {
        // Without a running worker, queue behavior is deterministic.
        let writer = writer_without_worker();
        for index in 0..300 {
            assert!(
                writer
                    .enqueue(cookie_plan(
                        "example.com",
                        "sid",
                        &format!("v{index}"),
                        false
                    ))
                    .is_none()
            );
        }
        {
            let queue = writer.shared.queue.lock().unwrap();
            assert_eq!(queue.pending.len(), 1);
            let plan = queue.pending.values().next().unwrap();
            assert_eq!(plan.record.value, "v299");
        }
        // A deletion for the same key supersedes the pending upsert.
        assert!(
            writer
                .enqueue(cookie_plan("example.com", "sid", "", true))
                .is_none()
        );
        {
            let queue = writer.shared.queue.lock().unwrap();
            assert_eq!(queue.pending.len(), 1);
            assert!(queue.pending.values().next().unwrap().expired);
        }
        // Beyond the old 1024 cap the queue grows instead of returning plans
        // for synchronous application.
        for index in 0..5000 {
            let plan = cookie_plan("example.com", &format!("c{index}"), "v", false);
            assert!(
                writer.enqueue(plan).is_none(),
                "saturation must never return a sync plan before close"
            );
        }
        {
            let queue = writer.shared.queue.lock().unwrap();
            assert_eq!(queue.pending.len(), 5001);
            assert_eq!(queue.order.len(), 5001);
            assert_eq!(queue.dropped, 0);
            assert!(queue.pending_bytes > 0);
        }
        // Hard cap: oldest non-in-flight plans are dropped with a warning, but
        // the caller is never handed a plan to apply synchronously.
        let extra = COOKIE_PENDING_HARD_CAPACITY - 5001 + 100;
        for index in 0..extra {
            let plan = cookie_plan("example.com", &format!("d{index}"), "v", false);
            assert!(writer.enqueue(plan).is_none());
        }
        {
            let queue = writer.shared.queue.lock().unwrap();
            assert_eq!(queue.pending.len(), COOKIE_PENDING_HARD_CAPACITY);
            assert_eq!(queue.order.len(), COOKIE_PENDING_HARD_CAPACITY);
            assert_eq!(queue.dropped, 100);
            assert!(queue.pending_bytes > 0);
            assert!(!queue.pending.contains_key(&CookieKey {
                domain: "example.com".to_string(),
                path: "/".to_string(),
                name: "c0".to_string(),
            }));
            assert!(queue.pending.contains_key(&CookieKey {
                domain: "example.com".to_string(),
                path: "/".to_string(),
                name: "d99".to_string(),
            }));
        }
        // Once closed, the plan is returned for synchronous application.
        writer.shared.queue.lock().unwrap().closed = true;
        assert!(
            writer
                .enqueue(cookie_plan("example.com", "late", "v", false))
                .is_some()
        );
        drop(writer);

        // A real worker drains the coalesced latest plan to SQLite and keeps
        // the deletion semantics.
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "browser-net-cookie-writer-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("cookies.sqlite3");
        let storage = Arc::new(Mutex::new(Storage::open(&db).unwrap()));
        let writer = CookieWriter::spawn(Arc::clone(&storage)).unwrap();
        for index in 0..300 {
            assert!(
                writer
                    .enqueue(cookie_plan(
                        "example.com",
                        "sid",
                        &format!("v{index}"),
                        false
                    ))
                    .is_none()
            );
        }
        let _ = writer.enqueue(cookie_plan("example.com", "gone", "1", false));
        let _ = writer.enqueue(cookie_plan("example.com", "gone", "", true));
        writer.flush();
        drop(writer);
        let storage = Storage::open(&db).unwrap();
        let stored = storage.cookies_for_host("example.com").unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].name, "sid");
        assert_eq!(stored[0].value, "v299");
        drop(storage);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cookie_writer_in_flight_key_not_evicted_or_reordered() {
        let mut queue = CookieQueue::default();
        let key_a = CookieKey {
            domain: "example.com".to_string(),
            path: "/".to_string(),
            name: "a".to_string(),
        };
        // Enqueue A, then simulate the worker taking A into an in-flight batch.
        assert!(
            queue
                .enqueue(cookie_plan("example.com", "a", "v1", false))
                .is_none()
        );
        assert!(queue.order.pop_front().is_some());
        let taken = queue.pending.remove(&key_a).unwrap();
        queue.pending_bytes = queue.pending_bytes.saturating_sub(taken.estimated_bytes());
        queue.in_flight.insert(key_a.clone());
        // A newer write for A while A is in flight queues as a fresh pending
        // plan at the back of the FIFO.
        assert!(
            queue
                .enqueue(cookie_plan("example.com", "a", "v2", false))
                .is_none()
        );
        assert_eq!(queue.pending.get(&key_a).unwrap().record.value, "v2");
        // Fill to the hard cap; eviction drops oldest other keys, never A's
        // in-flight entry or its newer pending write.
        let fill = COOKIE_PENDING_HARD_CAPACITY + 50;
        for index in 0..fill {
            assert!(
                queue
                    .enqueue(cookie_plan("example.com", &format!("k{index}"), "v", false))
                    .is_none()
            );
        }
        assert!(queue.in_flight.contains(&key_a));
        assert_eq!(queue.pending.get(&key_a).unwrap().record.value, "v2");
        assert!(queue.pending.len() <= COOKIE_PENDING_HARD_CAPACITY);
        assert!(queue.dropped > 0);
        // Coalesced latest-wins still holds for a key after eviction pressure.
        assert!(
            queue
                .enqueue(cookie_plan("example.com", "a", "v3", false))
                .is_none()
        );
        assert_eq!(queue.pending.get(&key_a).unwrap().record.value, "v3");
    }

    #[test]
    fn cookie_writer_persists_more_than_old_cap_distinct_keys() {
        // Slow storage: hold the storage mutex so the worker cannot drain
        // while 1500 distinct keys are enqueued. None may be returned for
        // synchronous application, and every key must persist once storage
        // is released.
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "browser-net-cookie-cap-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("cookies.sqlite3");
        let storage = Arc::new(Mutex::new(Storage::open(&db).unwrap()));
        let writer = CookieWriter::spawn(Arc::clone(&storage)).unwrap();
        {
            let _guard = storage.lock().unwrap();
            for index in 0..1500 {
                let plan = cookie_plan("example.com", &format!("c{index}"), "v", false);
                assert!(
                    writer.enqueue(plan).is_none(),
                    "must not fall back to synchronous apply on saturation"
                );
            }
        }
        writer.flush();
        drop(writer);
        let storage = Storage::open(&db).unwrap();
        let stored = storage.cookies_for_host("example.com").unwrap();
        assert_eq!(stored.len(), 1500);
        drop(storage);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn blocker_index_path_is_sibling_of_http_dir() {
        let config = NetConfig {
            cache_dir: Some(std::path::PathBuf::from("/tmp/cache/http")),
            ..NetConfig::default()
        };
        assert_eq!(
            blocker_index_path(&config),
            Some(std::path::PathBuf::from("/tmp/cache/blocker-index.bin"))
        );
        let config = NetConfig {
            cache_dir: None,
            ..NetConfig::default()
        };
        assert_eq!(blocker_index_path(&config), None);
    }
}
