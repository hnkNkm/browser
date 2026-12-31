//! HTTP/1.1 and HTTP/2 transport over `tokio` + `rustls`, with TLS
//! verification always enabled and a small keep-alive connection pool.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue, Method, Request, Response, Uri};
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::client::conn::{http1, http2};
use hyper_util::rt::{TokioExecutor, TokioIo};
use rustls::ClientConfig;
use rustls_pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

use browser_common::Url;

use crate::error::NetError;
use crate::request::{CancellationToken, HttpMethod, cancellable, check_cancelled};

/// Maximum number of idle pooled HTTP/1.1 connections.
const MAX_POOLED_CONNECTIONS: usize = 64;
/// Idle HTTP/1.1 connections older than this are closed (docs/04 §1.2).
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
/// DNS cache entry TTL.
const DNS_CACHE_TTL: Duration = Duration::from_secs(60);
/// Maximum number of cached DNS entries.
const DNS_CACHE_MAX_ENTRIES: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PoolKey {
    tls: bool,
    host: String,
    port: u16,
}

enum Conn {
    Http1(http1::SendRequest<Full<Bytes>>),
    Http2(http2::SendRequest<Full<Bytes>>),
}

impl Conn {
    fn is_closed(&self) -> bool {
        match self {
            Self::Http1(sender) => sender.is_closed(),
            Self::Http2(sender) => sender.is_closed(),
        }
    }

    async fn ready(&mut self) -> Result<(), String> {
        match self {
            Self::Http1(sender) => sender.ready().await.map_err(|error| error.to_string()),
            Self::Http2(sender) => sender.ready().await.map_err(|error| error.to_string()),
        }
    }

    async fn send(&mut self, request: Request<Full<Bytes>>) -> Result<Response<Incoming>, String> {
        match self {
            Self::Http1(sender) => sender
                .send_request(request)
                .await
                .map_err(|error| error.to_string()),
            Self::Http2(sender) => sender
                .send_request(request)
                .await
                .map_err(|error| error.to_string()),
        }
    }
}

struct PooledConnection {
    conn: Conn,
    since: Instant,
}

/// Lease on a live connection. Dropping it without calling
/// [`ConnLease::finish`] closes the connection instead of returning it to the
/// pool (used for errors, cancellation and partial bodies).
pub(crate) struct ConnLease {
    transport: Arc<Transport>,
    key: PoolKey,
    conn: Option<Conn>,
}

impl ConnLease {
    /// Return an HTTP/1.1 connection to the pool when `keep_alive` is true and
    /// healthy; HTTP/2 senders remain multiplexed in `h2_pool` directly.
    pub(crate) fn finish(mut self, keep_alive: bool) {
        if let Some(conn) = self.conn.take()
            && keep_alive
            && matches!(conn, Conn::Http1(_))
        {
            self.transport.release_h1(self.key.clone(), conn);
        }
    }
}

#[derive(Default)]
struct H1Pool {
    map: HashMap<PoolKey, Vec<PooledConnection>>,
    total_idle: usize,
}

impl H1Pool {
    fn prune_expired(&mut self, now: Instant) {
        let mut removed = 0usize;
        for list in self.map.values_mut() {
            let before = list.len();
            list.retain(|pooled| {
                now.duration_since(pooled.since) < IDLE_TIMEOUT && !pooled.conn.is_closed()
            });
            removed += before - list.len();
        }
        self.total_idle = self.total_idle.saturating_sub(removed);
        self.map.retain(|_, list| !list.is_empty());
    }

    fn evict_oldest(&mut self) {
        let oldest = self
            .map
            .iter()
            .flat_map(|(k, list)| {
                list.iter()
                    .enumerate()
                    .map(move |(i, entry)| (k.clone(), i, entry.since))
            })
            .min_by_key(|(_, _, since)| *since);
        if let Some((key, idx, _)) = oldest
            && let Some(list) = self.map.get_mut(&key)
        {
            list.swap_remove(idx);
            self.total_idle = self.total_idle.saturating_sub(1);
            if list.is_empty() {
                self.map.remove(&key);
            }
        }
    }
}

/// TLS configuration, pooled HTTP/1.1 & multiplexed HTTP/2 connections, cold
/// TLS handshake singleflight, and a bounded DNS cache.
type DnsCache = HashMap<(String, u16), (Vec<IpAddr>, Instant)>;

pub(crate) struct Transport {
    /// Lazily built on the first TLS handshake so plain HTTP and `file:`/
    /// `about:` startup never pays for loading the OS root store.
    tls: OnceLock<Result<TlsConnector, NetError>>,
    h2_pool: Mutex<HashMap<PoolKey, http2::SendRequest<Full<Bytes>>>>,
    h1_pool: Mutex<H1Pool>,
    inflight_tls: Mutex<HashMap<PoolKey, Arc<tokio::sync::Mutex<()>>>>,
    dns_cache: Mutex<DnsCache>,
}

impl Transport {
    /// Build the transport. Certificate verification is never disabled; roots
    /// come from the OS trust store plus bundled `webpki-roots`, loaded on the
    /// first TLS use.
    pub(crate) fn new() -> Result<Self, NetError> {
        Ok(Self {
            tls: OnceLock::new(),
            h2_pool: Mutex::new(HashMap::new()),
            h1_pool: Mutex::new(H1Pool::default()),
            inflight_tls: Mutex::new(HashMap::new()),
            dns_cache: Mutex::new(HashMap::new()),
        })
    }

    /// Return the TLS connector, building it (and loading the native root
    /// store) on first use. The build runs on the blocking pool so loading the
    /// OS trust store never stalls a Tokio worker. The result, including
    /// configuration errors, is cached so concurrent and repeated TLS
    /// handshakes share one connector.
    async fn tls_connector(&self) -> Result<TlsConnector, NetError> {
        if let Some(result) = self.tls.get() {
            return result.as_ref().cloned().map_err(Clone::clone);
        }
        let built = tokio::task::spawn_blocking(build_tls_connector)
            .await
            .map_err(|error| NetError::Other(format!("TLS connector task failed: {error}")))?;
        let result = self.tls.get_or_init(|| built);
        result.as_ref().cloned().map_err(Clone::clone)
    }

    /// Whether the TLS root store / connector has been initialized yet.
    #[cfg(test)]
    pub(crate) fn tls_initialized(&self) -> bool {
        self.tls.get().is_some()
    }

    /// Send a request to `url` and return the response together with a
    /// connection lease.
    pub(crate) async fn request(
        self: &Arc<Self>,
        url: &Url,
        method: HttpMethod,
        headers: &HeaderMap,
        body: Option<Bytes>,
        connect_timeout: Option<Duration>,
        cancellation: Option<&CancellationToken>,
    ) -> Result<(Response<Incoming>, ConnLease), NetError> {
        check_cancelled(cancellation)?;
        let scheme = url.scheme();
        let tls = match scheme {
            "https" => true,
            "http" => false,
            other => return Err(NetError::UnsupportedScheme(other.to_string())),
        };
        let host_raw = url
            .host_str()
            .ok_or_else(|| NetError::InvalidUrl(format!("URL has no host: {url}")))?;
        let host_for_uri = if host_raw.starts_with('[') {
            host_raw.to_string()
        } else if host_raw.contains(':') {
            format!("[{host_raw}]")
        } else {
            host_raw.to_string()
        };
        let host_for_key = host_raw
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_ascii_lowercase();
        let port = url
            .port_or_known_default()
            .ok_or_else(|| NetError::InvalidUrl(format!("URL has no known port: {url}")))?;
        let authority = match url.port() {
            Some(port) => format!("{host_for_uri}:{port}"),
            None => host_for_uri.clone(),
        };
        let path = if url.path().is_empty() {
            "/"
        } else {
            url.path()
        };
        let path_and_query = match url.query() {
            Some(query) => format!("{path}?{query}"),
            None => path.to_string(),
        };
        let absolute_uri = format!("{scheme}://{authority}{path_and_query}");
        let key = PoolKey {
            tls,
            host: host_for_key.clone(),
            port,
        };
        let body = body.unwrap_or_default();

        let mut tried_pooled = false;
        for _attempt in 0..2 {
            check_cancelled(cancellation)?;
            let (mut conn, from_pool) = if !tried_pooled {
                tried_pooled = true;
                match self.take_pooled(&key) {
                    Some(conn) => (conn, true),
                    None if tls => {
                        let gate = self.acquire_tls_gate(&key);
                        let _guard = cancellable(cancellation, gate.lock()).await?;
                        // Re-check after acquiring the singleflight gate: if the
                        // leader negotiated HTTP/2, reuse its multiplexed sender.
                        let res = match self.take_pooled(&key) {
                            Some(conn) => Ok((conn, true)),
                            None => self
                                .connect(
                                    url,
                                    &host_for_key,
                                    port,
                                    true,
                                    connect_timeout,
                                    cancellation,
                                )
                                .await
                                .map(|conn| (conn, false)),
                        };
                        drop(_guard);
                        self.release_tls_gate(&key, &gate);
                        res?
                    }
                    None => {
                        let conn = self
                            .connect(
                                url,
                                &host_for_key,
                                port,
                                false,
                                connect_timeout,
                                cancellation,
                            )
                            .await?;
                        (conn, false)
                    }
                }
            } else {
                let conn = self
                    .connect(url, &host_for_key, port, tls, connect_timeout, cancellation)
                    .await?;
                (conn, false)
            };

            let ready = cancellable(cancellation, conn.ready()).await?;
            if let Err(error) = ready {
                if matches!(conn, Conn::Http2(_)) {
                    self.evict_h2_if_closed(&key);
                }
                if from_pool {
                    tracing::debug!(%error, "discarding stale pooled connection");
                    continue;
                }
                return Err(NetError::Network(format!("connection not ready: {error}")));
            }

            let request = match build_request(
                &conn,
                method,
                &authority,
                &path_and_query,
                &absolute_uri,
                headers,
                body.clone(),
            ) {
                Ok(request) => request,
                Err(error) => {
                    if from_pool {
                        continue;
                    }
                    return Err(error);
                }
            };

            let sent = cancellable(cancellation, conn.send(request)).await?;
            match sent {
                Ok(response) => {
                    let lease = ConnLease {
                        transport: Arc::clone(self),
                        key,
                        conn: Some(conn),
                    };
                    return Ok((response, lease));
                }
                Err(error) => {
                    if matches!(conn, Conn::Http2(_)) {
                        self.evict_h2_if_closed(&key);
                    }
                    if from_pool {
                        tracing::debug!(%error, "pooled connection send failed; retrying fresh");
                        continue;
                    }
                    return Err(NetError::Network(format!("request failed: {error}")));
                }
            }
        }
        Err(NetError::Network("request failed after retry".to_string()))
    }

    fn acquire_tls_gate(&self, key: &PoolKey) -> Arc<tokio::sync::Mutex<()>> {
        let mut inflight = self
            .inflight_tls
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        Arc::clone(
            inflight
                .entry(key.clone())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }

    fn release_tls_gate(&self, key: &PoolKey, gate: &Arc<tokio::sync::Mutex<()>>) {
        let mut inflight = self
            .inflight_tls
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if inflight
            .get(key)
            .is_some_and(|entry| Arc::ptr_eq(entry, gate) && Arc::strong_count(entry) <= 2)
        {
            inflight.remove(key);
        }
    }

    fn evict_h2_if_closed(&self, key: &PoolKey) {
        let mut h2 = self
            .h2_pool
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if h2.get(key).is_some_and(http2::SendRequest::is_closed) {
            h2.remove(key);
        }
    }

    fn take_pooled(&self, key: &PoolKey) -> Option<Conn> {
        {
            let mut h2 = self
                .h2_pool
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if let Some(sender) = h2.get(key) {
                if !sender.is_closed() {
                    return Some(Conn::Http2(sender.clone()));
                }
                h2.remove(key);
            }
        }
        let mut pool = self
            .h1_pool
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let now = Instant::now();
        let mut conn = None;
        let mut popped = 0usize;
        if let Some(list) = pool.map.get_mut(key) {
            while let Some(pooled) = list.pop() {
                popped += 1;
                if now.duration_since(pooled.since) < IDLE_TIMEOUT && !pooled.conn.is_closed() {
                    conn = Some(pooled.conn);
                    break;
                }
            }
            if list.is_empty() {
                pool.map.remove(key);
            }
        }
        pool.total_idle = pool.total_idle.saturating_sub(popped);
        pool.prune_expired(now);
        conn
    }

    fn release_h1(&self, key: PoolKey, conn: Conn) {
        if conn.is_closed() {
            return;
        }
        let mut pool = self
            .h1_pool
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let now = Instant::now();
        pool.prune_expired(now);
        while pool.total_idle >= MAX_POOLED_CONNECTIONS {
            pool.evict_oldest();
        }
        pool.map
            .entry(key)
            .or_default()
            .push(PooledConnection { conn, since: now });
        pool.total_idle = pool.total_idle.saturating_add(1);
    }

    async fn resolve_ips(
        &self,
        host: &str,
        port: u16,
        connect_timeout: Option<Duration>,
        cancellation: Option<&CancellationToken>,
    ) -> Result<(Vec<IpAddr>, bool), NetError> {
        if let Ok(ip) = host.parse::<IpAddr>() {
            return Ok((vec![ip], false));
        }
        let key = (host.to_string(), port);
        {
            let cache = self
                .dns_cache
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if let Some((ips, cached_at)) = cache.get(&key)
                && cached_at.elapsed() < DNS_CACHE_TTL
                && !ips.is_empty()
            {
                return Ok((ips.clone(), true));
            }
        }
        let lookup = tokio::net::lookup_host((host, port));
        let lookup = cancellable(cancellation, maybe_timeout(connect_timeout, lookup)).await??;
        let ips: Vec<IpAddr> = lookup
            .map_err(|error| NetError::Network(format!("DNS lookup failed for {host}: {error}")))?
            .map(|addr| addr.ip())
            .collect();
        if ips.is_empty() {
            return Err(NetError::Network(format!(
                "DNS lookup returned no addresses for {host}"
            )));
        }
        let mut cache = self
            .dns_cache
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if cache.len() >= DNS_CACHE_MAX_ENTRIES && !cache.contains_key(&key) {
            let now = Instant::now();
            cache.retain(|_, (_, at)| now.duration_since(*at) < DNS_CACHE_TTL);
            if cache.len() >= DNS_CACHE_MAX_ENTRIES
                && let Some(evict_key) = cache.keys().next().cloned()
            {
                cache.remove(&evict_key);
            }
        }
        cache.insert(key, (ips.clone(), Instant::now()));
        Ok((ips, false))
    }

    fn evict_dns(&self, host: &str, port: u16) {
        let mut cache = self
            .dns_cache
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        cache.remove(&(host.to_string(), port));
    }

    async fn connect(
        &self,
        url: &Url,
        host: &str,
        port: u16,
        tls: bool,
        connect_timeout: Option<Duration>,
        cancellation: Option<&CancellationToken>,
    ) -> Result<Conn, NetError> {
        check_cancelled(cancellation)?;
        let (ips, from_cache) = self
            .resolve_ips(host, port, connect_timeout, cancellation)
            .await?;

        let mut connected_stream: Option<TcpStream> = None;
        let mut last_error: Option<std::io::Error> = None;
        for ip in ips {
            check_cancelled(cancellation)?;
            let address = SocketAddr::new(ip, port);
            let connect = async {
                match TcpStream::connect(address).await {
                    Ok(stream) => {
                        let _ = stream.set_nodelay(true);
                        Ok(stream)
                    }
                    Err(error) => Err(error),
                }
            };
            match cancellable(cancellation, maybe_timeout(connect_timeout, connect)).await?? {
                Ok(stream) => {
                    connected_stream = Some(stream);
                    break;
                }
                Err(error) => {
                    last_error = Some(error);
                }
            }
        }
        let Some(stream) = connected_stream else {
            if from_cache {
                self.evict_dns(host, port);
            }
            let detail = last_error
                .map(|error| error.to_string())
                .unwrap_or_else(|| "no reachable address".to_string());
            return Err(NetError::Network(format!(
                "connect to {host}:{port} failed: {detail}"
            )));
        };

        if !tls {
            return cancellable(cancellation, handshake_io(stream, false)).await?;
        }

        let server_name: ServerName<'static> = if let Ok(ip) = host.parse::<IpAddr>() {
            ServerName::IpAddress(ip.into())
        } else {
            ServerName::try_from(host.to_string()).map_err(|error| {
                NetError::InvalidUrl(format!("invalid TLS server name {host}: {error}"))
            })?
        };
        let tls = self.tls_connector().await?;
        let tls_stream = cancellable(
            cancellation,
            maybe_timeout(connect_timeout, tls.connect(server_name, stream)),
        )
        .await??
        .map_err(|error| {
            let certificate_error = error
                .get_ref()
                .and_then(|inner| inner.downcast_ref::<rustls::Error>())
                .is_some_and(|rustls_error| {
                    matches!(rustls_error, rustls::Error::InvalidCertificate(_))
                });
            if certificate_error {
                NetError::Security(format!("TLS certificate error for {url}: {error}"))
            } else {
                NetError::Network(format!("TLS handshake failed for {url}: {error}"))
            }
        })?;
        let use_h2 = tls_stream
            .get_ref()
            .1
            .alpn_protocol()
            .is_some_and(|protocol| protocol == b"h2");
        let conn = cancellable(cancellation, handshake_io(tls_stream, use_h2)).await??;
        if let Conn::Http2(sender) = &conn {
            let pool_key = PoolKey {
                tls: true,
                host: host.to_string(),
                port,
            };
            let mut h2 = self
                .h2_pool
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            h2.insert(pool_key, sender.clone());
        }
        Ok(conn)
    }
}

/// Build the rustls connector. Certificate verification is never disabled;
/// roots come from the OS trust store plus bundled `webpki-roots`.
fn build_tls_connector() -> Result<TlsConnector, NetError> {
    let mut roots = rustls::RootCertStore::empty();
    let native = rustls_native_certs::load_native_certs();
    let (added, _) = roots.add_parsable_certificates(native.certs);
    for error in &native.errors {
        tracing::debug!(%error, "rustls-native-certs warning");
    }
    roots
        .roots
        .extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    tracing::debug!(
        native_roots = added,
        total_roots = roots.roots.len(),
        "TLS root store ready"
    );

    let provider = default_crypto_provider();
    let builder = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| NetError::Security(format!("TLS configuration error: {error}")))?;
    let mut config = builder.with_root_certificates(roots).with_no_client_auth();
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];

    Ok(TlsConnector::from(Arc::new(config)))
}

#[allow(deprecated)]
fn default_crypto_provider() -> Arc<rustls::crypto::CryptoProvider> {
    match rustls::crypto::CryptoProvider::get_default() {
        Some(provider) => Arc::clone(provider),
        None => Arc::new(rustls::crypto::ring::default_provider()),
    }
}

async fn handshake_io<T>(io: T, use_h2: bool) -> Result<Conn, NetError>
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let io = TokioIo::new(io);
    if use_h2 {
        let (sender, connection) = http2::handshake(TokioExecutor::new(), io)
            .await
            .map_err(|error| NetError::Network(format!("HTTP/2 handshake failed: {error}")))?;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        Ok(Conn::Http2(sender))
    } else {
        let (sender, connection) = http1::handshake(io)
            .await
            .map_err(|error| NetError::Network(format!("HTTP/1.1 handshake failed: {error}")))?;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        Ok(Conn::Http1(sender))
    }
}

async fn maybe_timeout<F: Future>(
    timeout: Option<Duration>,
    future: F,
) -> Result<F::Output, NetError> {
    match timeout {
        Some(duration) => tokio::time::timeout(duration, future)
            .await
            .map_err(|_| NetError::Timeout),
        None => Ok(future.await),
    }
}

fn build_request(
    conn: &Conn,
    method: HttpMethod,
    authority: &str,
    path_and_query: &str,
    absolute_uri: &str,
    headers: &HeaderMap,
    body: Bytes,
) -> Result<Request<Full<Bytes>>, NetError> {
    let method = match method {
        HttpMethod::Get => Method::GET,
        HttpMethod::Post => Method::POST,
        HttpMethod::Head => Method::HEAD,
        HttpMethod::Put => Method::PUT,
        HttpMethod::Delete => Method::DELETE,
        HttpMethod::Patch => Method::PATCH,
        HttpMethod::Options => Method::OPTIONS,
    };
    let mut request = Request::new(Full::new(body));
    *request.method_mut() = method;
    match conn {
        Conn::Http1(_) => {
            let uri = path_and_query.parse::<Uri>().map_err(|error| {
                NetError::InvalidUrl(format!("invalid request target {path_and_query}: {error}"))
            })?;
            *request.uri_mut() = uri;
            let mut headers = headers.clone();
            if !headers.contains_key(http::header::HOST) {
                let value = HeaderValue::from_str(authority).map_err(|error| {
                    NetError::InvalidUrl(format!("invalid Host value {authority}: {error}"))
                })?;
                headers.insert(http::header::HOST, value);
            }
            *request.headers_mut() = headers;
        }
        Conn::Http2(_) => {
            let uri = absolute_uri.parse::<Uri>().map_err(|error| {
                NetError::InvalidUrl(format!("invalid request URI {absolute_uri}: {error}"))
            })?;
            *request.uri_mut() = uri;
            let mut headers = headers.clone();
            for name in [
                "connection",
                "keep-alive",
                "proxy-connection",
                "transfer-encoding",
                "upgrade",
                "host",
            ] {
                headers.remove(HeaderName::from_static(name));
            }
            *request.headers_mut() = headers;
        }
    }
    Ok(request)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn tls_connector_is_built_lazily() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let transport = Transport::new().unwrap();
        assert!(!transport.tls_initialized());
        let first = runtime.block_on(transport.tls_connector()).unwrap();
        assert!(transport.tls_initialized());
        // A second call reuses the cached connector rather than failing or
        // reloading the root store.
        let second = runtime.block_on(transport.tls_connector()).unwrap();
        assert!(transport.tls_initialized());
        drop((first, second));
    }
}
