//! URL parsing, omnibox input normalization and HTTPS-First helpers.

pub use ::url::Url;
use std::net::{Ipv4Addr, Ipv6Addr};

const DEFAULT_SEARCH_FALLBACK: &str = "https://html.duckduckgo.com/html/";

/// Convert raw omnibox/address-bar input into a navigable [`Url`].
///
/// Rules (docs/06):
/// 1. Empty/whitespace input becomes `about:blank`.
/// 2. Input with an explicit URL scheme is parsed as-is (e.g. `https://…`,
///    `about:blank`, `file:///…`). A `host:port` form such as `localhost:8080`
///    is not mistaken for a scheme.
/// 3. Input without whitespace that looks like a host (contains a dot, or is
///    `localhost`/`*.localhost`, an IP literal, or IPv6 bracket form) gets a
///    scheme prepended: `http://` for local/private hosts, otherwise `https://`.
/// 4. Everything else is searched by replacing `{query}` in
///    `search_engine_url` with the percent-encoded query.
pub fn normalize_user_input(input: &str, search_engine_url: &str) -> Url {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return about_blank();
    }

    if has_explicit_scheme(trimmed) {
        return match Url::parse(trimmed) {
            Ok(url) => url,
            Err(_) => search_fallback(trimmed, search_engine_url),
        };
    }

    if looks_like_host_input(trimmed) {
        if let Ok(http_url) = Url::parse(&format!("http://{trimmed}")) {
            let is_local = http_url
                .host_str()
                .is_some_and(|host| is_local_host(host) || is_private_ipv4(host));
            if is_local {
                return http_url;
            }
            if let Ok(https_url) = Url::parse(&format!("https://{trimmed}")) {
                return https_url;
            }
            return http_url;
        }
    }

    search_fallback(trimmed, search_engine_url)
}

/// Whether raw CLI/omnibox input is explicitly path-like rather than free-form
/// text or a host name.
///
/// Matches absolute Unix paths (`/...`), explicit relative paths (`.`, `..`,
/// `./`, `../`, `.\`, `..\`), home paths (`~`, `~/`, `~\`), Windows UNC /
/// backslash paths (`\...`), and Windows drive-prefixed paths (`C:`,
/// `C:\...`, `C:/...`).
pub fn looks_like_local_path(input: &str) -> bool {
    if input == "."
        || input == ".."
        || input == "~"
        || input.starts_with('/')
        || input.starts_with("./")
        || input.starts_with("../")
        || input.starts_with("~/")
        || input.starts_with("~\\")
        || input.starts_with(".\\")
        || input.starts_with("..\\")
        || input.starts_with('\\')
    {
        return true;
    }
    let bytes = input.as_bytes();
    bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes.len() == 2 || !bytes[2].is_ascii_whitespace())
}

/// Whether `host` (optionally with a port) is localhost, `*.localhost`, or a
/// loopback IP literal (`127.0.0.0/8`, `::1`).
pub fn is_local_host(host: &str) -> bool {
    let host = strip_port(host.trim());
    let host = host.trim_end_matches('.');
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let lower = host.to_ascii_lowercase();
    if lower.ends_with(".localhost") {
        return true;
    }
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return ip.is_loopback();
    }
    if let Ok(ip) = host.parse::<Ipv6Addr>() {
        return ip.is_loopback();
    }
    false
}

/// Whether `host` is an RFC 1918 private IPv4 literal
/// (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`).
pub fn is_private_ipv4(host: &str) -> bool {
    let host = strip_port(host.trim());
    let Ok(ip) = host.parse::<Ipv4Addr>() else {
        return false;
    };
    let [a, b, _, _] = ip.octets();
    a == 10 || (a == 172 && (16..=31).contains(&b)) || (a == 192 && b == 168)
}

/// HTTPS-First upgrade helper.
///
/// Returns `Some(url)` with scheme `https` when `url` is an `http://` URL for a
/// non-local, non-private host. Local/private hosts are exempt (docs/07) and
/// non-`http` schemes return `None`.
pub fn upgrade_to_https(url: &Url) -> Option<Url> {
    if url.scheme() != "http" {
        return None;
    }
    if let Some(host) = url.host_str() {
        if is_local_host(host) || is_private_ipv4(host) {
            return None;
        }
    }
    let mut upgraded = url.clone();
    upgraded.set_scheme("https").ok()?;
    if upgraded.port() == Some(80) {
        upgraded.set_port(None).ok()?;
    }
    Some(upgraded)
}

/// Stable site-settings key for `url`.
///
/// Host-based URLs use the lowercased host (matching the engine's
/// normalization); opaque origins such as `file:` use a scheme-based key
/// (`file://`) so per-site JavaScript settings work for local pages too.
pub fn site_key(url: &Url) -> String {
    if let Some(host) = url.host_str() {
        let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
        if !host.is_empty() {
            return host;
        }
    }
    match url.scheme() {
        "file" => "file://".to_string(),
        "about" => "about:".to_string(),
        "data" => "data:".to_string(),
        scheme => format!("{scheme}:"),
    }
}

/// Serialized origin `scheme://host[:port]` for tuple-origin URLs.
///
/// Returns `None` for opaque origins (`file://`, `about:`, `data:`, …).
pub fn origin_of(url: &Url) -> Option<String> {
    let origin = url.origin();
    if !origin.is_tuple() {
        return None;
    }
    let serialized = origin.ascii_serialization();
    if serialized == "null" {
        None
    } else {
        Some(serialized)
    }
}

fn about_blank() -> Url {
    Url::parse("about:blank").unwrap_or_else(|_| unreachable!("about:blank is a valid URL"))
}

fn search_fallback(query: &str, search_engine_url: &str) -> Url {
    let encoded: String = ::url::form_urlencoded::byte_serialize(query.as_bytes()).collect();
    let template = search_engine_url.trim();
    let candidate = if template.contains("{query}") {
        template.replace("{query}", &encoded)
    } else if template.is_empty() {
        format!("{DEFAULT_SEARCH_FALLBACK}?q={encoded}")
    } else {
        let separator = if template.contains('?') { '&' } else { '?' };
        format!("{template}{separator}q={encoded}")
    };
    Url::parse(&candidate)
        .or_else(|_| Url::parse(&format!("{DEFAULT_SEARCH_FALLBACK}?q={encoded}")))
        .unwrap_or_else(|_| about_blank())
}

/// Detect an explicit URI scheme while rejecting `host:port` forms.
fn has_explicit_scheme(input: &str) -> bool {
    let Some((scheme, rest)) = input.split_once(':') else {
        return false;
    };
    let mut chars = scheme.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphabetic() {
        return false;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) {
        return false;
    }
    !is_port_like(rest)
}

fn is_port_like(rest: &str) -> bool {
    let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 {
        return false;
    }
    let after = &rest[digits..];
    after.is_empty() || after.starts_with('/') || after.starts_with('?') || after.starts_with('#')
}

fn looks_like_host_input(input: &str) -> bool {
    if input.chars().any(char::is_whitespace) {
        return false;
    }
    let authority = input.split(['/', '?', '#']).next().unwrap_or(input);
    if authority.is_empty() {
        return false;
    }
    if authority.starts_with('[') {
        return authority.contains(']');
    }
    let host = strip_port(authority);
    if host.is_empty() {
        return false;
    }
    if is_local_host(host) {
        return true;
    }
    if host.parse::<Ipv4Addr>().is_ok() {
        return true;
    }
    host.contains('.') && host.bytes().any(|b| b.is_ascii_alphanumeric())
}

/// Strip `:port` or IPv6 brackets from an authority fragment.
fn strip_port(authority: &str) -> &str {
    if let Some(rest) = authority.strip_prefix('[') {
        return match rest.find(']') {
            Some(end) => &rest[..end],
            None => authority,
        };
    }
    if let Some((host, port)) = authority.rsplit_once(':') {
        if !host.contains(':') && !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) {
            return host;
        }
    }
    authority
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    const SEARCH: &str = "https://html.duckduckgo.com/html/?q={query}";

    #[test]
    fn normalize_scheme_and_domains() {
        let url = normalize_user_input("https://example.com/path?q=1", SEARCH);
        assert_eq!(url.as_str(), "https://example.com/path?q=1");

        let url = normalize_user_input("http://example.com/", SEARCH);
        assert_eq!(url.as_str(), "http://example.com/");

        let url = normalize_user_input("example.com", SEARCH);
        assert_eq!(url.as_str(), "https://example.com/");

        let url = normalize_user_input("  example.com/docs  ", SEARCH);
        assert_eq!(url.as_str(), "https://example.com/docs");

        let url = normalize_user_input("example.com:8080/x", SEARCH);
        assert_eq!(url.as_str(), "https://example.com:8080/x");

        let url = normalize_user_input("about:blank", SEARCH);
        assert_eq!(url.as_str(), "about:blank");

        let url = normalize_user_input("", SEARCH);
        assert_eq!(url.as_str(), "about:blank");
    }

    #[test]
    fn normalize_local_and_private_hosts_use_http() {
        assert_eq!(
            normalize_user_input("localhost:8080", SEARCH).as_str(),
            "http://localhost:8080/"
        );
        assert_eq!(
            normalize_user_input("localhost", SEARCH).as_str(),
            "http://localhost/"
        );
        assert_eq!(
            normalize_user_input("127.0.0.1:8000/x", SEARCH).as_str(),
            "http://127.0.0.1:8000/x"
        );
        assert_eq!(
            normalize_user_input("192.168.0.10", SEARCH).as_str(),
            "http://192.168.0.10/"
        );
        assert_eq!(
            normalize_user_input("172.16.5.4", SEARCH).as_str(),
            "http://172.16.5.4/"
        );
        assert_eq!(
            normalize_user_input("172.32.0.1", SEARCH).as_str(),
            "https://172.32.0.1/"
        );
        assert_eq!(
            normalize_user_input("8.8.8.8", SEARCH).as_str(),
            "https://8.8.8.8/"
        );
        assert_eq!(
            normalize_user_input("[::1]:8080", SEARCH).as_str(),
            "http://[::1]:8080/"
        );
    }

    #[test]
    fn normalize_search_fallback() {
        let url = normalize_user_input("rust web browser", SEARCH);
        assert_eq!(url.host_str(), Some("html.duckduckgo.com"));
        assert_eq!(url.path(), "/html/");
        assert_eq!(
            url.query_pairs().collect::<Vec<_>>(),
            vec![("q".into(), "rust web browser".into())]
        );

        let url = normalize_user_input("日本語", "https://search.example/?q={query}");
        assert_eq!(url.host_str(), Some("search.example"));
        assert_eq!(
            url.query_pairs().collect::<Vec<_>>(),
            vec![("q".into(), "日本語".into())]
        );

        // Template without placeholder still produces a usable search URL.
        let url = normalize_user_input("hello", "https://search.example/");
        assert_eq!(url.as_str(), "https://search.example/?q=hello");
    }

    #[test]
    fn local_path_detection() {
        for input in [
            "/",
            "/tmp/page.html",
            ".",
            "..",
            "./page.html",
            "../page.html",
            "~",
            "~/page.html",
            "~\\page.html",
            ".\\page.html",
            "..\\page.html",
            "\\\\server\\share\\page.html",
            "C:",
            "C:\\page.html",
            "D:/page.html",
        ] {
            assert!(looks_like_local_path(input), "expected local path: {input}");
        }
        for input in [
            "example.com",
            "localhost:8080",
            "https://example.com/",
            "rust browser",
            "C: search text",
            "",
        ] {
            assert!(!looks_like_local_path(input), "expected non-path: {input}");
        }
    }

    #[test]
    fn local_host_detection() {
        assert!(is_local_host("localhost"));
        assert!(is_local_host("LOCALHOST"));
        assert!(is_local_host("localhost:8080"));
        assert!(is_local_host("app.localhost"));
        assert!(is_local_host("127.0.0.1"));
        assert!(is_local_host("127.1.2.3"));
        assert!(is_local_host("::1"));
        assert!(is_local_host("[::1]"));
        assert!(is_local_host("[::1]:8080"));
        assert!(!is_local_host("example.com"));
        assert!(!is_local_host("localhost.example.com"));
        assert!(!is_local_host("notlocalhost"));
        assert!(!is_local_host("192.168.1.1"));
        assert!(!is_local_host("8.8.8.8"));
        assert!(!is_local_host(""));
    }

    #[test]
    fn private_ipv4_detection() {
        assert!(is_private_ipv4("10.0.0.1"));
        assert!(is_private_ipv4("10.255.255.255"));
        assert!(is_private_ipv4("172.16.0.1"));
        assert!(is_private_ipv4("172.31.255.255"));
        assert!(is_private_ipv4("192.168.1.1"));
        assert!(is_private_ipv4("10.0.0.1:80"));
        assert!(!is_private_ipv4("172.15.0.1"));
        assert!(!is_private_ipv4("172.32.0.1"));
        assert!(!is_private_ipv4("192.169.1.1"));
        assert!(!is_private_ipv4("8.8.8.8"));
        assert!(!is_private_ipv4("localhost"));
        assert!(!is_private_ipv4("example.com"));
    }

    #[test]
    fn https_upgrade_and_exemptions() {
        let http = Url::parse("http://example.com/path").unwrap();
        assert_eq!(
            upgrade_to_https(&http).unwrap().as_str(),
            "https://example.com/path"
        );

        let http_port = Url::parse("http://example.com:8080/").unwrap();
        assert_eq!(
            upgrade_to_https(&http_port).unwrap().as_str(),
            "https://example.com:8080/"
        );

        let http_default_port = Url::parse("http://example.com:80/").unwrap();
        assert_eq!(
            upgrade_to_https(&http_default_port).unwrap().as_str(),
            "https://example.com/"
        );

        assert!(upgrade_to_https(&Url::parse("https://example.com/").unwrap()).is_none());
        assert!(upgrade_to_https(&Url::parse("http://localhost:3000/").unwrap()).is_none());
        assert!(upgrade_to_https(&Url::parse("http://192.168.1.5/").unwrap()).is_none());
        assert!(upgrade_to_https(&Url::parse("about:blank").unwrap()).is_none());
    }

    #[test]
    fn site_keys_cover_hosts_and_file_urls() {
        assert_eq!(
            site_key(&Url::parse("https://Example.COM./a").unwrap()),
            "example.com"
        );
        assert_eq!(
            site_key(&Url::parse("http://127.0.0.1:8080/x").unwrap()),
            "127.0.0.1"
        );
        assert_eq!(
            site_key(&Url::parse("file:///tmp/page.html").unwrap()),
            "file://"
        );
        assert_eq!(site_key(&Url::parse("about:blank").unwrap()), "about:");
    }

    #[test]
    fn origins() {
        let url = Url::parse("https://example.com/a/b?c=d").unwrap();
        assert_eq!(origin_of(&url).as_deref(), Some("https://example.com"));

        let url = Url::parse("http://example.com:8080/").unwrap();
        assert_eq!(origin_of(&url).as_deref(), Some("http://example.com:8080"));

        assert_eq!(
            origin_of(&Url::parse("https://example.com:443/").unwrap()).as_deref(),
            Some("https://example.com")
        );
        assert!(origin_of(&Url::parse("file:///tmp/x").unwrap()).is_none());
        assert!(origin_of(&Url::parse("about:blank").unwrap()).is_none());
    }
}
