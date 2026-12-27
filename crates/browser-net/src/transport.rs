//! HTTP/1.1 and HTTP/2 transport over `tokio` + `rustls`, with TLS
//! verification always enabled and a small keep-alive connection pool.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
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

/// Maximum number of idle pooled connections.
const MAX_POOLED_CONNECTIONS: usize = 64;
/// Idle connections older than this are closed (docs/04 §1.2).
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);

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
    /// Return the connection to the pool when `keep_alive` is true and the
    /// connection is still healthy; otherwise close it.
    pub(crate) fn finish(mut self, keep_alive: bool) {
        if let Some(conn) = self.conn.take() {
            if keep_alive {
                self.transport.release(self.key.clone(), conn);
            }
        }
    }
}

/// TLS configuration + pooled connection cache.
pub(crate) struct Transport {
    tls: TlsConnector,
    pool: Mutex<HashMap<PoolKey, Vec<PooledConnection>>>,
}

impl Transport {
    /// Build the transport. Certificate verification is never disabled; roots
    /// come from the OS trust store plus bundled `webpki-roots`.
    pub(crate) fn new() -> Result<Self, NetError> {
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

        Ok(Self {
            tls: TlsConnector::from(Arc::new(config)),
            pool: Mutex::new(HashMap::new()),
        })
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
                    None => {
                        let conn = self
                            .connect(url, &host_for_key, port, tls, connect_timeout, cancellation)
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

    fn take_pooled(&self, key: &PoolKey) -> Option<Conn> {
        let mut pool = self
            .pool
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let now = Instant::now();
        let mut conn = None;
        if let Some(list) = pool.get_mut(key) {
            while let Some(pooled) = list.pop() {
                if now.duration_since(pooled.since) < IDLE_TIMEOUT && !pooled.conn.is_closed() {
                    conn = Some(pooled.conn);
                    break;
                }
            }
            if list.is_empty() {
                pool.remove(key);
            }
        }
        // Opportunistically drop expired entries for other hosts.
        for list in pool.values_mut() {
            list.retain(|pooled| {
                now.duration_since(pooled.since) < IDLE_TIMEOUT && !pooled.conn.is_closed()
            });
        }
        pool.retain(|_, list| !list.is_empty());
        conn
    }

    fn release(&self, key: PoolKey, conn: Conn) {
        if conn.is_closed() {
            return;
        }
        let mut pool = self
            .pool
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let now = Instant::now();
        for list in pool.values_mut() {
            list.retain(|pooled| {
                now.duration_since(pooled.since) < IDLE_TIMEOUT && !pooled.conn.is_closed()
            });
        }
        pool.retain(|_, list| !list.is_empty());
        let total: usize = pool.values().map(Vec::len).sum();
        if total >= MAX_POOLED_CONNECTIONS {
            return;
        }
        pool.entry(key)
            .or_default()
            .push(PooledConnection { conn, since: now });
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
        let address = if let Ok(ip) = host.parse::<IpAddr>() {
            SocketAddr::new(ip, port)
        } else {
            let lookup = tokio::net::lookup_host((host, port));
            let lookup =
                cancellable(cancellation, maybe_timeout(connect_timeout, lookup)).await??;
            let mut addresses = lookup
                .map_err(|error| {
                    NetError::Network(format!("DNS lookup failed for {host}: {error}"))
                })?
                .collect::<Vec<SocketAddr>>();
            if addresses.is_empty() {
                return Err(NetError::Network(format!(
                    "DNS lookup returned no addresses for {host}"
                )));
            }
            addresses.swap_remove(0)
        };

        let connect = async {
            match TcpStream::connect(address).await {
                Ok(stream) => {
                    let _ = stream.set_nodelay(true);
                    Ok(stream)
                }
                Err(error) => Err(error),
            }
        };
        let stream = cancellable(cancellation, maybe_timeout(connect_timeout, connect))
            .await??
            .map_err(|error| {
                NetError::Network(format!("connect to {host}:{port} failed: {error}"))
            })?;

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
        let tls_stream = cancellable(
            cancellation,
            maybe_timeout(connect_timeout, self.tls.connect(server_name, stream)),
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
        cancellable(cancellation, handshake_io(tls_stream, use_h2)).await?
    }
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
