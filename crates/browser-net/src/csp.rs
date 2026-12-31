//! Basic `Content-Security-Policy` parsing and URL matching (docs/07 §4.3).
//!
//! All `Content-Security-Policy` headers and all comma-separated policies
//! within a header are parsed; every policy must allow an action. Supported
//! directives: `default-src`, `script-src`, `style-src`, `img-src`,
//! `connect-src`, `font-src`, `frame-src`, `child-src` and `frame-ancestors`.
//! Inline scripts honor `'unsafe-inline'`, `'nonce-...'` and
//! `'sha256-...'`/`'sha384-...'`/`'sha512-...'` sources.

use browser_common::url::origin_of;
use browser_common::{ResourceType, Url};

/// One source expression in a CSP directive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CspSource {
    /// `'none'` — matches nothing.
    None,
    /// `'self'` — matches the document origin.
    SelfSource,
    /// `*` — matches any network-scheme URL.
    Wildcard,
    /// `https:` — matches any URL with the given scheme.
    Scheme(String),
    /// `host`, `*.host`, `scheme://host[:port]`.
    Host {
        /// Optional scheme constraint (`https` for `https://host`).
        scheme: Option<String>,
        /// Lowercased host without wildcard prefix.
        host: String,
        /// Whether a leading `*.` requires a subdomain.
        wildcard_subdomains: bool,
        /// Optional explicit port.
        port: Option<u16>,
    },
    /// `data:`.
    Data,
    /// `blob:`.
    Blob,
    /// `'unsafe-inline'` (engine handles inline content).
    UnsafeInline,
    /// `'unsafe-eval'`.
    UnsafeEval,
    /// `'nonce-...'`.
    Nonce(String),
    /// `'sha256-...'` / `'sha384-...'` / `'sha512-...'`.
    Hash(String),
    /// Any other source expression kept verbatim.
    Other(String),
}

/// Parsed policy for the directives consulted by the engine.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CspPolicy {
    /// `default-src` fallback for all resource types.
    pub default_src: Option<Vec<CspSource>>,
    /// `script-src`.
    pub script_src: Option<Vec<CspSource>>,
    /// `style-src`.
    pub style_src: Option<Vec<CspSource>>,
    /// `img-src`.
    pub img_src: Option<Vec<CspSource>>,
    /// `connect-src` (XHR / fetch).
    pub connect_src: Option<Vec<CspSource>>,
    /// `font-src`.
    pub font_src: Option<Vec<CspSource>>,
    /// `frame-src` (nested browsing context documents).
    pub frame_src: Option<Vec<CspSource>>,
    /// `child-src` (fallback for `frame-src` and workers).
    pub child_src: Option<Vec<CspSource>>,
    /// `frame-ancestors`.
    pub frame_ancestors: Option<Vec<CspSource>>,
    /// Additional policies that must also allow an action (comma-separated
    /// policies in one header or multiple CSP response headers).
    extra: Vec<CspPolicy>,
}

impl CspPolicy {
    fn parse_single(value: &str) -> Option<Self> {
        let mut policy = Self::default();
        let mut recognized = 0usize;

        for directive in value.split(';') {
            let mut tokens = directive.split_whitespace();
            let Some(name) = tokens.next() else {
                continue;
            };
            let sources: Vec<CspSource> = tokens.map(parse_source).collect();
            let slot = match name.to_ascii_lowercase().as_str() {
                "default-src" => &mut policy.default_src,
                "script-src" => &mut policy.script_src,
                "style-src" => &mut policy.style_src,
                "img-src" => &mut policy.img_src,
                "connect-src" => &mut policy.connect_src,
                "font-src" => &mut policy.font_src,
                "frame-src" => &mut policy.frame_src,
                "child-src" => &mut policy.child_src,
                "frame-ancestors" => &mut policy.frame_ancestors,
                _ => continue,
            };
            // Duplicate directives: the first occurrence wins.
            if slot.is_none() {
                *slot = Some(sources);
                recognized += 1;
            }
        }
        if recognized == 0 { None } else { Some(policy) }
    }

    fn parse_values<'a>(values: impl IntoIterator<Item = &'a str>) -> Option<Self> {
        let mut policies = Vec::new();
        for value in values {
            for raw in value.split(',') {
                let raw = raw.trim();
                if raw.is_empty() {
                    continue;
                }
                if let Some(policy) = Self::parse_single(raw) {
                    policies.push(policy);
                }
            }
        }
        let mut iter = policies.into_iter();
        let mut primary = iter.next()?;
        primary.extra = iter.collect();
        Some(primary)
    }

    /// Parse a `Content-Security-Policy` header value. Returns `None` when the
    /// value is empty or contains no recognized directive. Comma-separated
    /// policies in the value are all enforced.
    pub fn parse_header(value: &str) -> Option<Self> {
        Self::parse_values(std::iter::once(value))
    }

    /// Parse all `Content-Security-Policy` header values (multiple headers
    /// and comma-separated policies are all enforced).
    pub fn parse_headers<'a>(values: impl IntoIterator<Item = &'a str>) -> Option<Self> {
        Self::parse_values(values)
    }

    /// Parse every `Content-Security-Policy` header from a wire response.
    pub fn from_response_headers(headers: &[(String, String)]) -> Option<Self> {
        Self::parse_headers(
            headers
                .iter()
                .filter(|(name, _)| name.eq_ignore_ascii_case("content-security-policy"))
                .map(|(_, value)| value.as_str()),
        )
    }

    /// Whether `url` may be loaded for `resource_type` by a document at
    /// `source_url`.
    pub fn allows(&self, resource_type: ResourceType, url: &Url, source_url: &Url) -> bool {
        let sources = match resource_type {
            ResourceType::Script => self.script_src.as_ref_or(self.default_src.as_ref()),
            ResourceType::Stylesheet => self.style_src.as_ref_or(self.default_src.as_ref()),
            ResourceType::Image => self.img_src.as_ref_or(self.default_src.as_ref()),
            ResourceType::Font => self.font_src.as_ref_or(self.default_src.as_ref()),
            ResourceType::Xhr => self.connect_src.as_ref_or(self.default_src.as_ref()),
            // frame-src -> child-src -> default-src.
            ResourceType::Frame => self
                .frame_src
                .as_ref_or(self.child_src.as_ref_or(self.default_src.as_ref())),
            ResourceType::Document | ResourceType::Other => self.default_src.as_ref(),
        };
        let primary_allows = match sources {
            None => true,
            Some(sources) if sources.is_empty() => false,
            Some(sources) => sources
                .iter()
                .any(|source| source_matches(source, url, source_url)),
        };
        primary_allows
            && self
                .extra
                .iter()
                .all(|policy| policy.allows(resource_type, url, source_url))
    }

    /// Whether an external script URL is permitted, taking an optional HTML
    /// `nonce` attribute into account. Every policy must allow the script.
    pub fn allows_script(&self, url: &Url, source_url: &Url, nonce: Option<&str>) -> bool {
        let allows_one = |policy: &CspPolicy| {
            let sources = policy.script_src.as_ref_or(policy.default_src.as_ref());
            let Some(sources) = sources else {
                return true;
            };
            if sources.is_empty() {
                return false;
            }
            if sources
                .iter()
                .any(|source| source_matches(source, url, source_url))
            {
                return true;
            }
            nonce.is_some_and(|value| {
                sources
                    .iter()
                    .any(|source| matches!(source, CspSource::Nonce(expected) if expected == value))
            })
        };
        allows_one(self) && self.extra.iter().all(allows_one)
    }

    fn allows_inline_one(policy: &CspPolicy, nonce: Option<&str>, source: &str) -> bool {
        let sources = policy.script_src.as_ref_or(policy.default_src.as_ref());
        let Some(sources) = sources else {
            return true;
        };
        if sources.is_empty() {
            return false;
        }
        // Per CSP, a nonce/hash source makes 'unsafe-inline' ineffective.
        let has_nonce_or_hash = sources
            .iter()
            .any(|source| matches!(source, CspSource::Nonce(_) | CspSource::Hash(_)));
        sources.iter().any(|source_expr| match source_expr {
            CspSource::UnsafeInline => !has_nonce_or_hash,
            CspSource::Nonce(expected) => nonce.is_some_and(|value| value == expected),
            CspSource::Hash(expected) => hash_matches_source(expected, source),
            _ => false,
        })
    }

    /// Whether an inline `<script>` with `nonce` and `source` is permitted by
    /// `script-src`/`default-src`. Every policy must allow it.
    pub fn allows_inline_script_with(&self, nonce: Option<&str>, source: &str) -> bool {
        Self::allows_inline_one(self, nonce, source)
            && self
                .extra
                .iter()
                .all(|policy| Self::allows_inline_one(policy, nonce, source))
    }

    /// Whether an inline `<script>` is permitted by `script-src`/`default-src`
    /// without a nonce or source hash.
    pub fn allows_inline_script(&self) -> bool {
        self.allows_inline_script_with(None, "")
    }

    /// Whether inline style attributes/`<style>` are permitted.
    pub fn allows_inline_style(&self) -> bool {
        let allows_one = |policy: &CspPolicy| {
            let sources = policy.style_src.as_ref_or(policy.default_src.as_ref());
            match sources {
                Some(sources) => sources
                    .iter()
                    .any(|source| matches!(source, CspSource::UnsafeInline)),
                None => true,
            }
        };
        allows_one(self) && self.extra.iter().all(allows_one)
    }

    /// Whether `ancestor_url` is allowed to embed a document at `document_url`
    /// according to `frame-ancestors`.
    pub fn allows_frame_ancestor(&self, ancestor_url: &Url, document_url: &Url) -> bool {
        let allows_one = |policy: &CspPolicy| {
            let Some(sources) = &policy.frame_ancestors else {
                return true;
            };
            if sources.is_empty() {
                return false;
            }
            sources
                .iter()
                .any(|source| source_matches(source, ancestor_url, document_url))
        };
        allows_one(self) && self.extra.iter().all(allows_one)
    }
}

trait OptionAsRefExt<T> {
    fn as_ref_or<'a>(&'a self, fallback: Option<&'a Vec<T>>) -> Option<&'a Vec<T>>;
}

impl<T> OptionAsRefExt<T> for Option<Vec<T>> {
    fn as_ref_or<'a>(&'a self, fallback: Option<&'a Vec<T>>) -> Option<&'a Vec<T>> {
        self.as_ref().or(fallback)
    }
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = chunk.get(1).copied().map(u32::from);
        let b2 = chunk.get(2).copied().map(u32::from);
        let n = (b0 << 16) | (b1.unwrap_or(0) << 8) | b2.unwrap_or(0);
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        if b1.is_some() {
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if b2.is_some() {
            out.push(TABLE[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn hash_matches_source(expected: &str, source: &str) -> bool {
    let Some((algorithm, encoded)) = expected.split_once('-') else {
        return false;
    };
    let digest = match algorithm {
        "sha256" => ring::digest::digest(&ring::digest::SHA256, source.as_bytes()),
        "sha384" => ring::digest::digest(&ring::digest::SHA384, source.as_bytes()),
        "sha512" => ring::digest::digest(&ring::digest::SHA512, source.as_bytes()),
        _ => return false,
    };
    base64_encode(digest.as_ref()) == encoded
}

fn source_matches(source: &CspSource, url: &Url, source_url: &Url) -> bool {
    match source {
        CspSource::None
        | CspSource::UnsafeInline
        | CspSource::UnsafeEval
        | CspSource::Nonce(_)
        | CspSource::Hash(_)
        | CspSource::Other(_) => false,
        CspSource::Wildcard => !matches!(
            url.scheme(),
            "data" | "blob" | "filesystem" | "javascript" | "about"
        ),
        CspSource::SelfSource => match (origin_of(url), origin_of(source_url)) {
            (Some(url_origin), Some(source_origin)) => url_origin == source_origin,
            _ => false,
        },
        CspSource::Scheme(scheme) => url.scheme().eq_ignore_ascii_case(scheme),
        CspSource::Data => url.scheme().eq_ignore_ascii_case("data"),
        CspSource::Blob => url.scheme().eq_ignore_ascii_case("blob"),
        CspSource::Host {
            scheme,
            host,
            wildcard_subdomains,
            port,
        } => host_source_matches(
            scheme.as_deref(),
            host,
            *wildcard_subdomains,
            *port,
            url,
            source_url,
        ),
    }
}

fn host_source_matches(
    scheme: Option<&str>,
    host: &str,
    wildcard_subdomains: bool,
    port: Option<u16>,
    url: &Url,
    source_url: &Url,
) -> bool {
    let scheme_ok = match scheme {
        Some(required) => url.scheme().eq_ignore_ascii_case(required),
        None => {
            let protected = source_url.scheme();
            if matches!(protected, "http" | "https") {
                url.scheme().eq_ignore_ascii_case(protected)
            } else {
                true
            }
        }
    };
    if !scheme_ok {
        return false;
    }
    let Some(url_host) = url.host_str() else {
        return false;
    };
    let url_host = url_host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let host_ok = if wildcard_subdomains {
        url_host.len() > host.len()
            && url_host.ends_with(host)
            && url_host.as_bytes()[url_host.len() - host.len() - 1] == b'.'
    } else {
        url_host == host
    };
    if !host_ok {
        return false;
    }
    match port {
        Some(required) => url.port_or_known_default() == Some(required),
        None => url.port().is_none() || url.port() == default_port_for_scheme(url.scheme()),
    }
}

fn default_port_for_scheme(scheme: &str) -> Option<u16> {
    match scheme {
        "http" | "ws" => Some(80),
        "https" | "wss" => Some(443),
        "ftp" => Some(21),
        _ => None,
    }
}

fn parse_source(token: &str) -> CspSource {
    let lower = token.to_ascii_lowercase();
    match lower.as_str() {
        "'none'" => return CspSource::None,
        "'self'" => return CspSource::SelfSource,
        "*" => return CspSource::Wildcard,
        "data:" => return CspSource::Data,
        "blob:" => return CspSource::Blob,
        "'unsafe-inline'" => return CspSource::UnsafeInline,
        "'unsafe-eval'" => return CspSource::UnsafeEval,
        _ => {}
    }
    // Nonces and hashes are case-sensitive base64 values; match the prefix
    // case-insensitively but preserve the original value bytes.
    if lower.starts_with("'nonce-") && lower.ends_with('\'') && token.len() >= 8 {
        return CspSource::Nonce(token[7..token.len() - 1].to_string());
    }
    for (lower_prefix, len) in [("'sha256-", 8usize), ("'sha384-", 8), ("'sha512-", 8)] {
        if lower.starts_with(lower_prefix) && lower.ends_with('\'') && token.len() > len + 1 {
            return CspSource::Hash(format!(
                "{}-{}",
                &lower[1..len - 1],
                &token[len..token.len() - 1]
            ));
        }
    }
    if let Some(scheme) = lower.strip_suffix(':')
        && !scheme.is_empty()
        && scheme
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
    {
        return CspSource::Scheme(scheme.to_string());
    }
    parse_host_source(token).unwrap_or_else(|| CspSource::Other(token.to_string()))
}

fn parse_host_source(token: &str) -> Option<CspSource> {
    let lower = token.to_ascii_lowercase();
    let (scheme, rest) = match lower.find("://") {
        Some(index) => {
            let scheme = &lower[..index];
            if scheme.is_empty() {
                return None;
            }
            (Some(scheme.to_string()), &lower[index + 3..])
        }
        None => (None, lower.as_str()),
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    if authority.is_empty() {
        return None;
    }
    let (host_part, port) = split_host_port(authority)?;
    if host_part.is_empty() {
        return None;
    }
    let (wildcard_subdomains, host) = match host_part.strip_prefix("*.") {
        Some(rest) => (true, rest),
        None => (false, host_part.as_str()),
    };
    let host = host.trim_end_matches('.');
    if host.is_empty() || host.contains('*') {
        return None;
    }
    Some(CspSource::Host {
        scheme,
        host: host.to_string(),
        wildcard_subdomains,
        port,
    })
}

fn split_host_port(authority: &str) -> Option<(String, Option<u16>)> {
    if let Some(rest) = authority.strip_prefix('[') {
        let end = rest.find(']')?;
        let host = format!("[{}]", &rest[..end]);
        let after = &rest[end + 1..];
        let port = if let Some(port_part) = after.strip_prefix(':') {
            if port_part == "*" {
                None
            } else {
                Some(port_part.parse::<u16>().ok()?)
            }
        } else if after.is_empty() {
            None
        } else {
            return None;
        };
        let host = host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_string();
        return Some((host, port));
    }
    if let Some((host, port_part)) = authority.rsplit_once(':') {
        if port_part == "*" {
            return Some((host.to_string(), None));
        }
        let port = port_part.parse::<u16>().ok()?;
        return Some((host.to_string(), Some(port)));
    }
    Some((authority.to_string(), None))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn url(value: &str) -> Url {
        Url::parse(value).unwrap()
    }

    const PAGE: &str = "https://example.com/page";

    #[test]
    fn parses_directives_and_matches_sources() {
        let policy = CspPolicy::parse_header(
            "default-src 'self'; script-src 'self' https://cdn.example.com; img-src * data: blob:; frame-ancestors 'none'",
        )
        .unwrap();
        let page = url(PAGE);

        assert!(policy.allows(ResourceType::Document, &url("https://example.com/a"), &page));
        assert!(!policy.allows(ResourceType::Document, &url("https://other.com/a"), &page));
        assert!(!policy.allows(ResourceType::Document, &url("http://example.com/a"), &page));

        assert!(policy.allows(
            ResourceType::Script,
            &url("https://example.com/app.js"),
            &page
        ));
        assert!(policy.allows(
            ResourceType::Script,
            &url("https://cdn.example.com/app.js"),
            &page
        ));
        assert!(!policy.allows(ResourceType::Script, &url("https://evil.com/app.js"), &page));
        // Script directive falls back to default-src for styles.
        assert!(policy.allows(
            ResourceType::Stylesheet,
            &url("https://example.com/a.css"),
            &page
        ));
        assert!(!policy.allows(
            ResourceType::Stylesheet,
            &url("https://evil.com/a.css"),
            &page
        ));

        assert!(policy.allows(
            ResourceType::Image,
            &url("https://any.example/x.png"),
            &page
        ));
        assert!(policy.allows(
            ResourceType::Image,
            &url("data:image/png;base64,AAAA"),
            &page
        ));
        assert!(policy.allows(
            ResourceType::Image,
            &url("blob:https://example.com/x"),
            &page
        ));

        assert!(
            !policy.allows_frame_ancestor(&url("https://other.com/"), &url("https://example.com/"))
        );
    }

    #[test]
    fn header_parsing_edge_cases() {
        assert!(CspPolicy::parse_header("").is_none());
        assert!(CspPolicy::parse_header("unknown-directive foo").is_none());
        assert!(CspPolicy::parse_header("   ; ; ").is_none());

        // Multiple policies: the first is used.
        let policy = CspPolicy::parse_header("script-src 'none', script-src *").unwrap();
        assert!(policy.script_src.is_some());
        assert!(!policy.allows(
            ResourceType::Script,
            &url("https://example.com/x.js"),
            &url(PAGE)
        ));

        // Duplicate directives: first wins.
        let policy = CspPolicy::parse_header("img-src data:; img-src *").unwrap();
        assert!(!policy.allows(
            ResourceType::Image,
            &url("https://example.com/x.png"),
            &url(PAGE)
        ));
        assert!(policy.allows(
            ResourceType::Image,
            &url("data:image/png;base64,AAAA"),
            &url(PAGE)
        ));
    }

    #[test]
    fn absent_directives_allow_everything() {
        let policy = CspPolicy::parse_header("script-src 'self'").unwrap();
        assert!(policy.allows(
            ResourceType::Image,
            &url("https://anything.example/x.png"),
            &url(PAGE)
        ));
        assert!(policy.allows(
            ResourceType::Document,
            &url("https://anything.example/"),
            &url(PAGE)
        ));
        assert!(!policy.allows_inline_script());
        assert!(policy.allows_inline_style());
        assert!(policy.allows_frame_ancestor(&url("https://anything.example/"), &url(PAGE)));
    }

    #[test]
    fn wildcard_subdomains_ports_and_schemes() {
        let policy = CspPolicy::parse_header(
            "default-src *.example.com https://secure.example.net http://port.example.org:8080",
        )
        .unwrap();
        let page = url(PAGE);
        assert!(policy.allows(
            ResourceType::Image,
            &url("https://sub.example.com/x"),
            &page
        ));
        assert!(policy.allows(
            ResourceType::Image,
            &url("https://a.b.example.com/x"),
            &page
        ));
        assert!(!policy.allows(ResourceType::Image, &url("https://example.com/x"), &page));
        assert!(policy.allows(
            ResourceType::Image,
            &url("https://secure.example.net/x"),
            &page
        ));
        assert!(!policy.allows(
            ResourceType::Image,
            &url("http://secure.example.net/x"),
            &page
        ));
        assert!(policy.allows(
            ResourceType::Image,
            &url("http://port.example.org:8080/x"),
            &page
        ));
        assert!(!policy.allows(
            ResourceType::Image,
            &url("http://port.example.org:8081/x"),
            &page
        ));

        let scheme_policy = CspPolicy::parse_header("img-src https:").unwrap();
        assert!(scheme_policy.allows(
            ResourceType::Image,
            &url("https://anywhere.example/x"),
            &page
        ));
        assert!(!scheme_policy.allows(
            ResourceType::Image,
            &url("http://anywhere.example/x"),
            &page
        ));
    }

    #[test]
    fn direct_host_port_and_self_origin() {
        let policy =
            CspPolicy::parse_header("default-src example.com:8443 https://example.com").unwrap();
        let page = url("https://example.com:8443/page");
        assert!(policy.allows(
            ResourceType::Document,
            &url("https://example.com:8443/x"),
            &page
        ));
        assert!(policy.allows(ResourceType::Document, &url("https://example.com/x"), &page));
        assert!(!policy.allows(
            ResourceType::Document,
            &url("http://example.com:8443/x"),
            &page
        ));
    }

    #[test]
    fn frame_src_child_src_fallback_order() {
        let page = url(PAGE);

        // frame-src takes precedence over child-src and default-src.
        let policy = CspPolicy::parse_header(
            "default-src 'self'; child-src https://child.example; frame-src https://frames.example",
        )
        .unwrap();
        assert!(policy.frame_src.is_some());
        assert!(policy.child_src.is_some());
        assert!(policy.allows(ResourceType::Frame, &url("https://frames.example/a"), &page));
        assert!(!policy.allows(ResourceType::Frame, &url("https://child.example/a"), &page));
        assert!(!policy.allows(ResourceType::Frame, &url("https://example.com/a"), &page));
        // Non-frame types are unaffected by frame-src/child-src.
        assert!(policy.allows(ResourceType::Document, &url("https://example.com/a"), &page));

        // child-src is used when frame-src is absent.
        let policy =
            CspPolicy::parse_header("default-src 'self'; child-src https://child.example").unwrap();
        assert!(policy.frame_src.is_none());
        assert!(policy.allows(ResourceType::Frame, &url("https://child.example/a"), &page));
        assert!(!policy.allows(ResourceType::Frame, &url("https://example.com/a"), &page));

        // default-src is the final fallback.
        let policy = CspPolicy::parse_header("default-src 'self'").unwrap();
        assert!(policy.allows(ResourceType::Frame, &url("https://example.com/a"), &page));
        assert!(!policy.allows(ResourceType::Frame, &url("https://other.com/a"), &page));

        // An empty frame-src denies all frames without falling back.
        let policy = CspPolicy::parse_header("default-src *; frame-src").unwrap();
        assert!(!policy.allows(ResourceType::Frame, &url("https://example.com/a"), &page));
        assert!(policy.allows(ResourceType::Image, &url("https://example.com/a"), &page));

        // No frame directive at all allows frames.
        let policy = CspPolicy::parse_header("script-src 'self'").unwrap();
        assert!(policy.allows(ResourceType::Frame, &url("https://any.example/a"), &page));
    }

    #[test]
    fn inline_flags_and_none() {
        let policy =
            CspPolicy::parse_header("default-src 'none'; style-src 'unsafe-inline'").unwrap();
        assert!(!policy.allows_inline_script());
        assert!(policy.allows_inline_style());
        assert!(!policy.allows(
            ResourceType::Script,
            &url("https://example.com/x.js"),
            &url(PAGE)
        ));
    }

    #[test]
    fn nonce_or_hash_disables_unsafe_inline() {
        let policy = CspPolicy::parse_header("script-src 'nonce-abc' 'unsafe-inline'").unwrap();
        assert!(!policy.allows_inline_script_with(None, "x"));
        assert!(!policy.allows_inline_script_with(Some("wrong"), "x"));
        assert!(policy.allows_inline_script_with(Some("abc"), "x"));
        let hash_policy = CspPolicy::parse_header(
            "script-src 'sha256-LPJNul+wow4m6DsqxINc2Bo/0yQhD4i3/2Gm/1/8=' 'unsafe-inline'",
        )
        .unwrap();
        assert!(!hash_policy.allows_inline_script_with(None, "unmatched"));
    }

    #[test]
    fn inline_nonce_and_hash_matching() {
        let policy = CspPolicy::parse_header("script-src 'nonce-AbC123'").unwrap();
        assert!(!policy.allows_inline_script());
        assert!(policy.allows_inline_script_with(Some("AbC123"), "x"));
        assert!(!policy.allows_inline_script_with(Some("abc123"), "x"));
        assert!(!policy.allows_inline_script_with(None, "x"));

        let source = "document.title='ok';";
        for (alg, digest) in [
            ("sha256", "lDfK4barWErLZA/AddRRMhh6DZ0Jqh4uGyzKZ3IMR8U="),
            (
                "sha384",
                "iCEu1l0gIrrLMme/iedQNtOxM2Bg8Lv+YjdFvZsOSMzrAHgRqqsPltZaHcXp2FDP",
            ),
            (
                "sha512",
                "79Z3g1I6GT/e0bO/lrOTkmxEwVrgTJ7wHCphS7UguwIRbI9eGUWCUGu+LCpn97C50QO2jbH+5KniAQZOw7KU9g==",
            ),
        ] {
            let policy = CspPolicy::parse_header(&format!("script-src '{alg}-{digest}'")).unwrap();
            assert!(policy.allows_inline_script_with(None, source), "{alg}");
            assert!(!policy.allows_inline_script_with(None, "other"), "{alg}");
        }

        // External script nonce allows a script URL not matched by host sources.
        let policy = CspPolicy::parse_header("script-src 'nonce-AbC123'").unwrap();
        assert!(!policy.allows(
            ResourceType::Script,
            &url("https://example.com/x.js"),
            &url(PAGE)
        ));
        assert!(policy.allows_script(&url("https://example.com/x.js"), &url(PAGE), Some("AbC123")));
        assert!(!policy.allows_script(&url("https://example.com/x.js"), &url(PAGE), Some("wrong")));
    }

    #[test]
    fn multiple_headers_and_policies_all_enforced() {
        // Multiple CSP response headers: every policy must allow.
        let policy = CspPolicy::parse_headers([
            "require-trusted-types-for 'script'",
            "script-src 'self' 'unsafe-inline'",
        ])
        .unwrap();
        assert!(policy.allows_inline_script());
        assert!(policy.allows_script(&url("https://example.com/x.js"), &url(PAGE), None));

        let policy =
            CspPolicy::parse_headers(["script-src 'unsafe-inline'", "script-src 'none'"]).unwrap();
        assert!(!policy.allows_inline_script());
        assert!(!policy.allows_script(&url("https://example.com/x.js"), &url(PAGE), None));

        // Comma-separated policies in one header are also all enforced.
        let policy =
            CspPolicy::parse_header("script-src 'unsafe-inline', script-src 'none'").unwrap();
        assert!(!policy.allows_inline_script());
        let policy = CspPolicy::parse_header("script-src 'unsafe-inline', img-src data:").unwrap();
        assert!(policy.allows_inline_script());
        assert!(!policy.allows(
            ResourceType::Image,
            &url("https://example.com/x.png"),
            &url(PAGE)
        ));
        assert!(policy.allows(
            ResourceType::Image,
            &url("data:image/png;base64,AAAA"),
            &url(PAGE)
        ));

        // from_response_headers reads every CSP header and ignores unrelated headers.
        let headers = vec![
            ("content-type".to_string(), "text/html".to_string()),
            (
                "Content-Security-Policy".to_string(),
                "require-trusted-types-for 'script'".to_string(),
            ),
            (
                "content-security-policy".to_string(),
                "script-src 'nonce-abc'".to_string(),
            ),
        ];
        let policy = CspPolicy::from_response_headers(&headers).unwrap();
        assert!(policy.allows_inline_script_with(Some("abc"), "x"));
        assert!(!policy.allows_inline_script());
    }
}
