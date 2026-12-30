//! RFC 6265-style cookie parsing, matching and an in-memory jar.
//!
//! Third-party cookies are blocked by default; when blocking is disabled only
//! `SameSite=None; Secure` cookies are sent on cross-site requests.
//! `SameSite=None` without `Secure` is rejected when parsing and storing.

use std::collections::HashMap;
use std::net::IpAddr;

use browser_common::Url;

use crate::util::{now_epoch_secs, parse_http_date};

const MAX_COOKIE_SIZE: usize = 4096;
const MAX_COOKIES_PER_DOMAIN: usize = 180;
const MAX_TOTAL_COOKIES: usize = 3000;

/// Common multi-label public suffixes rejected as cookie `Domain` attributes.
const PUBLIC_SUFFIXES: &[&str] = &[
    "co.jp", "ne.jp", "or.jp", "go.jp", "ac.jp", "com.au", "net.au", "org.au", "co.uk", "org.uk",
    "ac.uk", "gov.uk", "com.br", "com.cn", "com.tw", "co.kr", "co.in",
];

/// Cookie `SameSite` policy. Defaults to `Lax` per docs/04 §1.4.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SameSite {
    /// Sent for same-site requests only (and top-level GET navigations).
    #[default]
    Lax,
    /// Sent for same-site requests only.
    Strict,
    /// Sent for cross-site requests, but requires `Secure`.
    None,
}

impl SameSite {
    /// Canonical string stored in `browser-storage`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lax => "Lax",
            Self::Strict => "Strict",
            Self::None => "None",
        }
    }

    /// Parse a stored policy string, defaulting to `Lax`.
    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "strict" => Self::Strict,
            "none" => Self::None,
            _ => Self::Lax,
        }
    }
}

/// A stored cookie.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cookie {
    /// Cookie name.
    pub name: String,
    /// Cookie value (unquoted).
    pub value: String,
    /// Lowercased domain without a leading dot.
    pub domain: String,
    /// Path prefix (always starts with `/`).
    pub path: String,
    /// Expiry as Unix epoch seconds; `None` for session cookies.
    pub expires: Option<u64>,
    /// HTTPS-only flag.
    pub secure: bool,
    /// Hidden from scripts.
    pub http_only: bool,
    /// SameSite policy.
    pub same_site: SameSite,
    /// True when the cookie applies only to the exact request host.
    pub host_only: bool,
}

/// In-memory cookie jar with RFC 6265 domain/path/secure matching.
#[derive(Debug, Clone)]
pub struct CookieJar {
    cookies: Vec<Cookie>,
    /// Domain -> indices into `cookies` for O(labels + matches) lookup.
    domain_index: HashMap<String, Vec<usize>>,
    /// Block all cookies on third-party requests (docs/04 §1.4).
    pub block_third_party_cookies: bool,
}

impl Default for CookieJar {
    fn default() -> Self {
        Self {
            cookies: Vec::new(),
            domain_index: HashMap::new(),
            block_third_party_cookies: true,
        }
    }
}

impl CookieJar {
    /// Create an empty jar with third-party cookies blocked.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of cookies currently in the jar.
    pub fn len(&self) -> usize {
        self.cookies.len()
    }

    /// Whether the jar is empty.
    pub fn is_empty(&self) -> bool {
        self.cookies.is_empty()
    }

    /// Read-only view of stored cookies.
    pub fn cookies(&self) -> &[Cookie] {
        &self.cookies
    }

    /// Parse one `Set-Cookie` header value using the current clock.
    pub fn parse_set_cookie(header: &str, request_url: &Url) -> Option<Cookie> {
        Self::parse_set_cookie_at(header, request_url, now_epoch_secs())
    }

    /// Deterministic variant of [`Self::parse_set_cookie`] with an explicit
    /// `now` (Unix epoch seconds) for `Max-Age` handling.
    pub fn parse_set_cookie_at(header: &str, request_url: &Url, now: u64) -> Option<Cookie> {
        if header.is_empty() || header.len() > MAX_COOKIE_SIZE {
            return None;
        }
        let request_host = normalized_request_host(request_url)?;
        let mut parts = header.split(';');
        let pair = parts.next()?.trim();
        let (name, raw_value) = pair.split_once('=')?;
        let name = name.trim();
        if !is_valid_cookie_name(name) {
            return None;
        }
        let value = normalize_cookie_value(raw_value.trim())?;
        if name.len() + value.len() > MAX_COOKIE_SIZE {
            return None;
        }

        let mut domain_attr: Option<String> = None;
        let mut path_attr: Option<String> = None;
        let mut expires_attr: Option<u64> = None;
        let mut max_age_expires: Option<u64> = None;
        let mut has_max_age = false;
        let mut secure = false;
        let mut http_only = false;
        let mut same_site = SameSite::Lax;

        for attribute in parts {
            let attribute = attribute.trim();
            if attribute.is_empty() {
                continue;
            }
            let (key, raw) = match attribute.split_once('=') {
                Some((key, value)) => (key.trim(), Some(value.trim())),
                None => (attribute, None),
            };
            match key.to_ascii_lowercase().as_str() {
                "expires" => {
                    if let Some(value) = raw
                        && let Some(parsed) = parse_http_date(value.trim_matches('"'))
                    {
                        expires_attr = Some(parsed);
                    }
                }
                "max-age" => {
                    if let Some(value) = raw
                        && let Ok(seconds) = value.trim_matches('"').parse::<i64>()
                    {
                        has_max_age = true;
                        max_age_expires = if seconds <= 0 {
                            Some(0)
                        } else {
                            Some(now.saturating_add(seconds as u64))
                        };
                    }
                }
                "domain" => {
                    if let Some(value) = raw {
                        let cleaned = normalize_domain_attr(value);
                        if !cleaned.is_empty() {
                            domain_attr = Some(cleaned);
                        }
                    }
                }
                "path" => {
                    if let Some(value) = raw {
                        let cleaned = value.trim().trim_matches('"');
                        if cleaned.starts_with('/') {
                            path_attr = Some(cleaned.to_string());
                        }
                    }
                }
                "secure" => secure = true,
                "httponly" => http_only = true,
                "samesite" => {
                    if let Some(value) = raw {
                        same_site = SameSite::parse(value.trim_matches('"'));
                    }
                }
                _ => {}
            }
        }

        // RFC 6265bis: `SameSite=None` requires the `Secure` attribute.
        if same_site == SameSite::None && !secure {
            return None;
        }

        let (domain, host_only) = match domain_attr {
            Some(attr_domain) => {
                let host_is_ip = is_ip_literal(&request_host);
                let attr_is_ip = is_ip_literal(&attr_domain);
                if host_is_ip || attr_is_ip {
                    if attr_domain == request_host {
                        (attr_domain, true)
                    } else {
                        return None;
                    }
                } else if attr_domain == request_host && !request_host.contains('.') {
                    // Single-label host (e.g. localhost): exact-only.
                    (attr_domain, true)
                } else {
                    // Simple public-suffix rejection: bare TLDs and known
                    // multi-label suffixes are never acceptable Domain values.
                    if !attr_domain.contains('.') || is_public_suffix(&attr_domain) {
                        return None;
                    }
                    if !domain_matches(&request_host, &attr_domain) {
                        return None;
                    }
                    (attr_domain, false)
                }
            }
            None => (request_host, true),
        };

        let path = path_attr.unwrap_or_else(|| default_path(request_url.path()));
        let expires = if has_max_age {
            max_age_expires
        } else {
            expires_attr
        };

        Some(Cookie {
            name: name.to_string(),
            value,
            domain,
            path,
            expires,
            secure,
            http_only,
            same_site,
            host_only,
        })
    }

    /// Store a cookie, replacing any cookie with the same
    /// `(name, domain, path)`.
    ///
    /// Returns `true` when the cookie is present after the call, or `false`
    /// when it was rejected (empty domain) or expired (a deletion cookie
    /// removes any existing cookie with the same key).
    pub fn store(&mut self, cookie: Cookie, now: u64) -> bool {
        let mut cookie = cookie;
        cookie.domain = normalized_domain_attr(&cookie.domain);
        if cookie.domain.is_empty() {
            return false;
        }
        if cookie.path.is_empty() || !cookie.path.starts_with('/') {
            cookie.path = "/".to_string();
        }
        if cookie.same_site == SameSite::None && !cookie.secure {
            return false;
        }
        self.purge_expired(now);

        let expired = cookie.expires.is_some_and(|expires| expires <= now);
        let same_key = |existing: &Cookie| {
            existing.name == cookie.name
                && existing.domain == cookie.domain
                && existing.path == cookie.path
        };
        if expired {
            let before = self.cookies.len();
            self.cookies.retain(|existing| !same_key(existing));
            if self.cookies.len() != before {
                self.rebuild_domain_index();
            }
            return false;
        }

        let before = self.cookies.len();
        self.cookies.retain(|existing| !same_key(existing));
        let mut need_rebuild = self.cookies.len() != before;
        let domain = cookie.domain.clone();
        let new_idx = self.cookies.len();
        self.cookies.push(cookie);
        if !need_rebuild {
            self.domain_index
                .entry(domain.clone())
                .or_default()
                .push(new_idx);
        }

        // Per-domain cap: evict oldest cookies for this domain.
        let mut domain_count = self
            .cookies
            .iter()
            .filter(|existing| existing.domain == domain)
            .count();
        let mut index = 0;
        while domain_count > MAX_COOKIES_PER_DOMAIN && index < self.cookies.len() {
            if self.cookies[index].domain == domain {
                self.cookies.remove(index);
                domain_count -= 1;
                need_rebuild = true;
            } else {
                index += 1;
            }
        }
        // Global cap: evict oldest overall.
        while self.cookies.len() > MAX_TOTAL_COOKIES {
            self.cookies.remove(0);
            need_rebuild = true;
        }
        if need_rebuild {
            self.rebuild_domain_index();
        }
        true
    }

    fn rebuild_domain_index(&mut self) {
        self.domain_index.clear();
        for (idx, cookie) in self.cookies.iter().enumerate() {
            self.domain_index
                .entry(cookie.domain.clone())
                .or_default()
                .push(idx);
        }
    }

    /// Remove expired cookies and return how many were removed.
    pub fn purge_expired(&mut self, now: u64) -> usize {
        let before = self.cookies.len();
        self.cookies
            .retain(|cookie| !cookie.expires.is_some_and(|expires| expires <= now));
        let removed = before - self.cookies.len();
        if removed > 0 {
            self.rebuild_domain_index();
        }
        removed
    }

    /// Build the `Cookie` request header for `url`.
    ///
    /// - Secure cookies are only sent over `https`.
    /// - Expired cookies are ignored.
    /// - When `is_third_party` is true and `block_third_party_cookies` is set,
    ///   no cookies are returned. Otherwise third-party requests only receive
    ///   `SameSite=None; Secure` cookies.
    pub fn cookie_header(&self, url: &Url, is_third_party: bool, now: u64) -> Option<String> {
        let matched = self.matching_cookies(url, is_third_party, now, true);
        format_cookie_header(&matched)
    }

    /// Build the `document.cookie` string for `url`.
    ///
    /// `HttpOnly` cookies are excluded, matching the script-visible view of
    /// the jar. Domain, path, expiry and `Secure` matching are the same as
    /// for network requests; third-party blocking does not apply because
    /// `document.cookie` is always scoped to the current document's origin.
    pub fn document_cookie_header(&self, url: &Url, now: u64) -> Option<String> {
        let matched = self.matching_cookies(url, false, now, false);
        format_cookie_header(&matched)
    }

    fn matching_cookies(
        &self,
        url: &Url,
        is_third_party: bool,
        now: u64,
        include_http_only: bool,
    ) -> Vec<&Cookie> {
        if is_third_party && self.block_third_party_cookies {
            return Vec::new();
        }
        let Some(host) = normalized_request_host(url) else {
            return Vec::new();
        };
        let is_https = url.scheme().eq_ignore_ascii_case("https");
        let path = {
            let path = url.path();
            if path.is_empty() { "/" } else { path }
        };

        let mut candidate_indices: Vec<usize> = Vec::new();
        let mut suffix = host.as_str();
        let mut steps = 0usize;
        while !suffix.is_empty() && steps < 16 {
            steps += 1;
            if let Some(indices) = self.domain_index.get(suffix) {
                candidate_indices.extend_from_slice(indices);
            }
            if is_ip_literal(&host) {
                break;
            }
            match suffix.find('.') {
                Some(idx) => suffix = &suffix[idx + 1..],
                None => break,
            }
        }
        candidate_indices.sort_unstable();

        let mut matched: Vec<&Cookie> = candidate_indices
            .into_iter()
            .filter_map(|idx| self.cookies.get(idx))
            .filter(|cookie| {
                if !include_http_only && cookie.http_only {
                    return false;
                }
                if cookie.expires.is_some_and(|expires| expires <= now) {
                    return false;
                }
                if cookie.secure && !is_https {
                    return false;
                }
                let domain_ok = if cookie.host_only {
                    cookie.domain == host
                } else {
                    domain_matches(&host, &cookie.domain)
                };
                if !domain_ok || !path_matches(path, &cookie.path) {
                    return false;
                }
                if is_third_party && (cookie.same_site != SameSite::None || !cookie.secure) {
                    return false;
                }
                true
            })
            .collect();

        // Longer paths first; stable order preserves creation order on ties.
        matched.sort_by_key(|cookie| std::cmp::Reverse(cookie.path.len()));
        matched
    }
}

fn format_cookie_header(matched: &[&Cookie]) -> Option<String> {
    if matched.is_empty() {
        return None;
    }
    Some(
        matched
            .iter()
            .map(|cookie| format!("{}={}", cookie.name, cookie.value))
            .collect::<Vec<_>>()
            .join("; "),
    )
}

fn normalized_request_host(url: &Url) -> Option<String> {
    let host = url.host_str()?.trim().to_ascii_lowercase();
    let host = host
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(&host)
        .trim_end_matches('.')
        .to_string();
    if host.is_empty() { None } else { Some(host) }
}

fn normalize_domain_attr(raw: &str) -> String {
    let raw = raw.trim().trim_matches('"');
    let raw = raw
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(raw);
    raw.trim_start_matches('.')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

fn normalized_domain_attr(raw: &str) -> String {
    normalize_domain_attr(raw)
}

fn is_ip_literal(host: &str) -> bool {
    let unbracketed = host
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(host);
    unbracketed.parse::<IpAddr>().is_ok()
}

fn is_public_suffix(domain: &str) -> bool {
    PUBLIC_SUFFIXES.contains(&domain)
}

fn default_path(path: &str) -> String {
    if !path.starts_with('/') {
        return "/".to_string();
    }
    match path.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(index) => path[..index].to_string(),
    }
}

fn domain_matches(host: &str, domain: &str) -> bool {
    if host.is_empty() || domain.is_empty() {
        return false;
    }
    if host == domain {
        return true;
    }
    if is_ip_literal(host) || is_ip_literal(domain) {
        return false;
    }
    host.len() > domain.len()
        && host.ends_with(domain)
        && host.as_bytes()[host.len() - domain.len() - 1] == b'.'
}

fn path_matches(request_path: &str, cookie_path: &str) -> bool {
    if request_path == cookie_path {
        return true;
    }
    if !request_path.starts_with(cookie_path) {
        return false;
    }
    cookie_path.ends_with('/') || request_path[cookie_path.len()..].starts_with('/')
}

fn is_valid_cookie_name(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    name.bytes().all(|byte| {
        byte > 0x20
            && byte < 0x7f
            && !matches!(
                byte,
                b'(' | b')'
                    | b'<'
                    | b'>'
                    | b'@'
                    | b','
                    | b';'
                    | b':'
                    | b'\\'
                    | b'"'
                    | b'/'
                    | b'['
                    | b']'
                    | b'?'
                    | b'='
                    | b'{'
                    | b'}'
            )
    })
}

fn normalize_cookie_value(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let value = if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    };
    if value.bytes().any(|byte| byte < 0x20 || byte == 0x7f) {
        return None;
    }
    Some(value.to_string())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn url(value: &str) -> Url {
        Url::parse(value).unwrap()
    }

    #[test]
    fn parses_attributes_and_defaults() {
        let cookie = CookieJar::parse_set_cookie_at(
            "sid=abc123; Path=/app; Domain=.Example.COM; Secure; HttpOnly; SameSite=Strict",
            &url("https://www.example.com/app/x"),
            1000,
        )
        .unwrap();
        assert_eq!(cookie.name, "sid");
        assert_eq!(cookie.value, "abc123");
        assert_eq!(cookie.domain, "example.com");
        assert!(!cookie.host_only);
        assert_eq!(cookie.path, "/app");
        assert!(cookie.secure);
        assert!(cookie.http_only);
        assert_eq!(cookie.same_site, SameSite::Strict);
        assert_eq!(cookie.expires, None);

        let default = CookieJar::parse_set_cookie_at(
            "theme=dark",
            &url("https://www.example.com/dir/page.html"),
            1000,
        )
        .unwrap();
        assert_eq!(default.domain, "www.example.com");
        assert!(default.host_only);
        assert_eq!(default.path, "/dir");
        assert_eq!(default.same_site, SameSite::Lax);
        assert!(!default.secure);
    }

    #[test]
    fn max_age_overrides_expires_and_zero_deletes() {
        let cookie = CookieJar::parse_set_cookie_at(
            "a=b; Expires=Wed, 21 Oct 2015 07:28:00 GMT; Max-Age=60",
            &url("http://example.com/"),
            1000,
        )
        .unwrap();
        assert_eq!(cookie.expires, Some(1060));

        let deletion =
            CookieJar::parse_set_cookie_at("a=; Max-Age=0", &url("http://example.com/"), 1000)
                .unwrap();
        assert_eq!(deletion.expires, Some(0));

        let expires_only = CookieJar::parse_set_cookie_at(
            "a=b; Expires=Wed, 21 Oct 2015 07:28:00 GMT",
            &url("http://example.com/"),
            1000,
        )
        .unwrap();
        assert_eq!(expires_only.expires, Some(1_445_412_480));
    }

    #[test]
    fn quoted_values_and_validation() {
        let quoted = CookieJar::parse_set_cookie_at(
            "pref=\"a b\"; Path=\"/x\"",
            &url("http://example.com/"),
            0,
        )
        .unwrap();
        assert_eq!(quoted.value, "a b");
        assert_eq!(quoted.path, "/x");

        assert!(CookieJar::parse_set_cookie_at("", &url("http://example.com/"), 0).is_none());
        assert!(
            CookieJar::parse_set_cookie_at("noequals", &url("http://example.com/"), 0).is_none()
        );
        assert!(CookieJar::parse_set_cookie_at("=value", &url("http://example.com/"), 0).is_none());
        assert!(
            CookieJar::parse_set_cookie_at("bad name=v", &url("http://example.com/"), 0).is_none()
        );
        assert!(CookieJar::parse_set_cookie_at("a=b\nc", &url("http://example.com/"), 0).is_none());
        let long = format!("a={}", "x".repeat(5000));
        assert!(CookieJar::parse_set_cookie_at(&long, &url("http://example.com/"), 0).is_none());
    }

    #[test]
    fn domain_rules_reject_public_suffixes_and_foreign_domains() {
        let request = url("https://www.example.com/");
        assert!(CookieJar::parse_set_cookie_at("a=1; Domain=com", &request, 0).is_none());
        assert!(
            CookieJar::parse_set_cookie_at(
                "a=1; Domain=co.uk",
                &url("https://www.example.co.uk/"),
                0
            )
            .is_none()
        );
        assert!(CookieJar::parse_set_cookie_at("a=1; Domain=other.com", &request, 0).is_none());
        assert!(CookieJar::parse_set_cookie_at("a=1; Domain=example.com", &request, 0).is_some());
        // Domain attribute matching the single-label request host is host-only.
        let local = CookieJar::parse_set_cookie_at(
            "a=1; Domain=localhost",
            &url("http://localhost:3000/"),
            0,
        )
        .unwrap();
        assert!(local.host_only);
        // IP literals only match exactly.
        assert!(
            CookieJar::parse_set_cookie_at("a=1; Domain=127.0.0.2", &url("http://127.0.0.1/"), 0)
                .is_none()
        );
        assert!(
            CookieJar::parse_set_cookie_at("a=1; Domain=127.0.0.1", &url("http://127.0.0.1/"), 0)
                .is_some()
        );
    }

    #[test]
    fn store_match_send_and_delete() {
        let mut jar = CookieJar::new();
        let https = url("https://www.example.com/app/page");
        let c1 = CookieJar::parse_set_cookie_at("sid=abc; Path=/; Secure; HttpOnly", &https, 100)
            .unwrap();
        assert!(jar.store(c1, 100));
        let c2 = CookieJar::parse_set_cookie_at("app=1; Path=/app", &https, 100).unwrap();
        assert!(jar.store(c2, 100));
        let c3 = CookieJar::parse_set_cookie_at("dom=1; Domain=example.com; Path=/", &https, 100)
            .unwrap();
        assert!(jar.store(c3, 100));
        let c4 = CookieJar::parse_set_cookie_at("hostonly=1; Path=/", &https, 100).unwrap();
        assert!(jar.store(c4, 100));

        // Secure cookies are not sent over http.
        assert_eq!(
            jar.cookie_header(&url("http://www.example.com/app/page"), false, 200),
            Some("app=1; dom=1; hostonly=1".to_string())
        );
        // Longest path first; stable insertion order on ties.
        assert_eq!(
            jar.cookie_header(&https, false, 200),
            Some("app=1; sid=abc; dom=1; hostonly=1".to_string())
        );
        // Host-only cookie not sent to subdomain; domain cookie is.
        assert_eq!(
            jar.cookie_header(&url("https://sub.example.com/"), false, 200),
            Some("dom=1".to_string())
        );
        assert_eq!(
            jar.cookie_header(&url("https://notexample.com/"), false, 200),
            None
        );
        // Path matching respects segment boundaries.
        assert_eq!(
            jar.cookie_header(&url("https://www.example.com/application"), false, 200),
            Some("sid=abc; dom=1; hostonly=1".to_string())
        );
        // Expired cookies are omitted.
        let expiring = CookieJar::parse_set_cookie_at("old=1; Max-Age=1", &https, 100).unwrap();
        assert!(jar.store(expiring, 100));
        assert_eq!(
            jar.cookie_header(&url("https://www.example.com/application"), false, 101),
            Some("sid=abc; dom=1; hostonly=1".to_string())
        );
        // Deletion cookie removes it.
        let deletion =
            CookieJar::parse_set_cookie_at("sid=; Path=/; Max-Age=0", &https, 200).unwrap();
        assert!(!jar.store(deletion, 200));
        assert_eq!(
            jar.cookie_header(&https, false, 200),
            Some("app=1; dom=1; hostonly=1".to_string())
        );
    }

    #[test]
    fn third_party_cookies_blocked_by_default() {
        let mut jar = CookieJar::new();
        let request = url("https://tracker.example/");
        // SameSite=None without Secure is rejected per RFC 6265bis.
        assert!(CookieJar::parse_set_cookie_at("t=1; SameSite=None", &request, 0).is_none());
        let secure_none =
            CookieJar::parse_set_cookie_at("cross=1; SameSite=None; Secure", &request, 0).unwrap();
        jar.store(secure_none, 0);
        let lax = CookieJar::parse_set_cookie_at("lax=1; SameSite=Lax", &request, 0).unwrap();
        jar.store(lax, 0);

        // First-party gets everything appropriate for https.
        assert_eq!(
            jar.cookie_header(&request, false, 10).as_deref(),
            Some("cross=1; lax=1")
        );
        // Third-party: blocked by default.
        assert_eq!(jar.cookie_header(&request, true, 10), None);

        jar.block_third_party_cookies = false;
        // Only SameSite=None; Secure is sent cross-site.
        assert_eq!(
            jar.cookie_header(&request, true, 10).as_deref(),
            Some("cross=1")
        );

        // Programmatic cookies with SameSite=None must also be Secure.
        let insecure = Cookie {
            name: "bad".to_string(),
            value: "1".to_string(),
            domain: "tracker.example".to_string(),
            path: "/".to_string(),
            expires: None,
            secure: false,
            http_only: false,
            same_site: SameSite::None,
            host_only: true,
        };
        assert!(!jar.store(insecure, 0));
    }

    #[test]
    fn document_cookie_header_excludes_http_only_and_matches_scope() {
        let mut jar = CookieJar::new();
        let https = url("https://www.example.com/app/page");
        for raw in [
            "plain=1; Path=/",
            "httponly=2; Path=/; HttpOnly",
            "scoped=3; Path=/app",
            "dom=4; Domain=example.com; Path=/",
            "sec=5; Path=/; Secure",
            "expired=6; Path=/; Max-Age=1",
        ] {
            let cookie = CookieJar::parse_set_cookie_at(raw, &https, 100).unwrap();
            assert!(jar.store(cookie, 100));
        }
        assert_eq!(
            jar.document_cookie_header(&https, 100).as_deref(),
            Some("scoped=3; plain=1; dom=4; sec=5; expired=6")
        );
        assert_eq!(
            jar.document_cookie_header(&url("http://www.example.com/app/page"), 100)
                .as_deref(),
            Some("scoped=3; plain=1; dom=4; expired=6")
        );
        assert_eq!(
            jar.document_cookie_header(&url("https://www.example.com/application"), 100)
                .as_deref(),
            Some("plain=1; dom=4; sec=5; expired=6")
        );
        assert_eq!(
            jar.document_cookie_header(&url("https://www.example.com/app/page"), 102)
                .as_deref(),
            Some("scoped=3; plain=1; dom=4; sec=5")
        );
        assert_eq!(
            jar.document_cookie_header(&url("https://sub.example.com/app/page"), 100)
                .as_deref(),
            Some("dom=4")
        );
    }

    #[test]
    fn caps_cookie_counts() {
        let mut jar = CookieJar::new();
        for index in 0..(MAX_COOKIES_PER_DOMAIN + 5) {
            let cookie = Cookie {
                name: format!("c{index}"),
                value: "v".to_string(),
                domain: "example.com".to_string(),
                path: "/".to_string(),
                expires: None,
                secure: false,
                http_only: false,
                same_site: SameSite::Lax,
                host_only: true,
            };
            assert!(jar.store(cookie, 0));
        }
        assert_eq!(jar.len(), MAX_COOKIES_PER_DOMAIN);
        // Oldest cookies were evicted.
        assert_eq!(jar.cookies()[0].name, "c5");
    }
}
