//! Filter options parsing and host/party classification helpers.

use std::net::IpAddr;

use browser_common::{ResourceType, Url};

/// Bit for `ResourceType::Document` (includes `$document` and `$subdocument`).
pub(crate) const TYPE_DOCUMENT: u8 = 1 << 0;
pub(crate) const TYPE_STYLESHEET: u8 = 1 << 1;
pub(crate) const TYPE_SCRIPT: u8 = 1 << 2;
pub(crate) const TYPE_IMAGE: u8 = 1 << 3;
pub(crate) const TYPE_FONT: u8 = 1 << 4;
pub(crate) const TYPE_XHR: u8 = 1 << 5;
pub(crate) const TYPE_OTHER: u8 = 1 << 6;
pub(crate) const TYPE_ALL: u8 =
    TYPE_DOCUMENT | TYPE_STYLESHEET | TYPE_SCRIPT | TYPE_IMAGE | TYPE_FONT | TYPE_XHR | TYPE_OTHER;

/// Map a browser resource type to its filter option bit.
pub(crate) fn resource_type_bit(resource_type: ResourceType) -> u8 {
    match resource_type {
        // Frame documents follow the same `$document` / `$subdocument` rules.
        ResourceType::Document | ResourceType::Frame => TYPE_DOCUMENT,
        ResourceType::Stylesheet => TYPE_STYLESHEET,
        ResourceType::Script => TYPE_SCRIPT,
        ResourceType::Image => TYPE_IMAGE,
        ResourceType::Font => TYPE_FONT,
        ResourceType::Xhr => TYPE_XHR,
        ResourceType::Other => TYPE_OTHER,
    }
}

/// Parsed `$` options of a network filter rule.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RuleOptions {
    /// `None` = any party, `Some(true)` = third-party only, `Some(false)` = first-party only.
    pub(crate) third_party: Option<bool>,
    /// Positive resource type options; 0 means no positive restriction.
    pub(crate) positive_types: u8,
    /// Negated resource type options (`~script`).
    pub(crate) negative_types: u8,
    pub(crate) match_case: bool,
    pub(crate) domains: Option<Box<DomainList>>,
}

/// `$domain=a.com|~b.com` include/exclude lists, stored lowercased.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct DomainList {
    pub(crate) include: Vec<String>,
    pub(crate) exclude: Vec<String>,
}

impl RuleOptions {
    /// Allowed resource type mask after applying positive and negative type options.
    pub(crate) fn allowed_types(&self) -> u8 {
        if self.positive_types != 0 {
            self.positive_types & !self.negative_types
        } else {
            TYPE_ALL & !self.negative_types
        }
    }
}

fn type_option_bit(name: &str) -> Option<u8> {
    Some(match name {
        "script" => TYPE_SCRIPT,
        "image" | "images" => TYPE_IMAGE,
        "stylesheet" | "css" => TYPE_STYLESHEET,
        "xmlhttprequest" | "xhr" => TYPE_XHR,
        "document" | "doc" | "subdocument" => TYPE_DOCUMENT,
        "font" => TYPE_FONT,
        "other" | "object" | "media" | "ping" | "websocket" => TYPE_OTHER,
        _ => return None,
    })
}

/// Normalize a host: lowercase, strip trailing dot and a plain `:port` suffix.
pub fn normalize_host(host: &str) -> String {
    let mut trimmed = host.trim().trim_end_matches('.');
    if !trimmed.starts_with('[')
        && trimmed.matches(':').count() == 1
        && let Some((before_port, port)) = trimmed.rsplit_once(':')
        && !port.is_empty()
        && port.bytes().all(|b| b.is_ascii_digit())
    {
        trimmed = before_port;
    }
    trimmed.trim_end_matches('.').to_ascii_lowercase()
}

fn is_valid_domain_text(domain: &str) -> bool {
    !domain.is_empty()
        && domain.len() <= 253
        && !domain.contains('/')
        && !domain.contains('*')
        && !domain.contains(' ')
        && !domain.contains('\t')
}

/// Parse the `$` options portion of a filter rule. Returns `None` if the rule
/// uses an unsupported positive option or malformed option syntax.
pub(crate) fn parse_options(raw: &str) -> Option<RuleOptions> {
    if raw.is_empty() {
        return None;
    }
    let mut options = RuleOptions::default();

    for part in raw.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let lower = part.to_ascii_lowercase();
        let (negated, name) = match lower.strip_prefix('~') {
            Some(rest) => (true, rest),
            None => (false, lower.as_str()),
        };

        if let Some(domain_value) = name.strip_prefix("domain=") {
            if negated {
                // `~domain=` is not a valid/known option; ignore negated unknown options.
                continue;
            }
            if domain_value.is_empty() {
                return None;
            }
            let mut list = DomainList::default();
            for item in domain_value.split('|') {
                let item = item.trim();
                if item.is_empty() {
                    continue;
                }
                let (exclude, domain) = match item.strip_prefix('~') {
                    Some(rest) => (true, rest),
                    None => (false, item),
                };
                let domain = normalize_host(domain);
                if !is_valid_domain_text(&domain) {
                    return None;
                }
                if exclude {
                    list.exclude.push(domain);
                } else {
                    list.include.push(domain);
                }
            }
            if list.include.is_empty() && list.exclude.is_empty() {
                return None;
            }
            // Merge with a previous domain= option if present.
            match &mut options.domains {
                Some(existing) => {
                    existing.include.extend(list.include);
                    existing.exclude.extend(list.exclude);
                }
                None => options.domains = Some(Box::new(list)),
            }
            continue;
        }

        match name {
            "third-party" => options.third_party = Some(!negated),
            "match-case" if !negated => options.match_case = true,
            // `$important` still behaves as a normal block rule for our subset.
            "important" if !negated => {}
            _ => {
                if let Some(bit) = type_option_bit(name) {
                    if negated {
                        options.negative_types |= bit;
                    } else {
                        options.positive_types |= bit;
                    }
                } else if !negated {
                    // Unsupported positive options (popup, redirect, csp, ...) skip the rule.
                    return None;
                }
                // Unknown negated options are ignored for forward compatibility.
            }
        }
    }

    Some(options)
}

/// Public suffixes that need three labels for the registrable domain.
const MULTI_LABEL_SUFFIXES: &[&str] = &[
    "co.jp", "ne.jp", "or.jp", "go.jp", "ac.jp", "com.au", "net.au", "org.au", "co.uk", "org.uk",
    "ac.uk", "gov.uk", "com.br", "com.cn", "com.tw", "co.kr", "co.in",
];

/// Registrable domain (eTLD+1) of a host.
///
/// IP literals and single-label hosts are returned normalized unchanged.
pub fn registrable_domain(host: &str) -> String {
    let host = normalize_host(host);
    if host.is_empty() {
        return host;
    }
    let unbracketed = host
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(&host);
    if unbracketed.parse::<IpAddr>().is_ok() || host.contains(':') {
        return host;
    }
    // Trim consecutive dots logically and find label boundaries without Vec allocation.
    let s = host.trim_matches('.');
    if s.is_empty() {
        return host;
    }
    let mut dot_count = 0usize;
    let mut last_dot = 0usize;
    let mut prev2_dot = 0usize;
    let mut prev3_dot = 0usize;
    let bytes = s.as_bytes();
    let mut prev_dot = false;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'.' {
            if !prev_dot {
                dot_count += 1;
                prev3_dot = prev2_dot;
                prev2_dot = last_dot;
                last_dot = i;
                prev_dot = true;
            }
        } else {
            prev_dot = false;
        }
    }
    if dot_count == 0 {
        return host;
    }
    for suffix in MULTI_LABEL_SUFFIXES {
        if s == *suffix
            || (s.len() > suffix.len()
                && s.ends_with(suffix)
                && bytes[s.len() - suffix.len() - 1] == b'.')
        {
            if dot_count >= 2 {
                let start = if dot_count == 2 { 0 } else { prev3_dot + 1 };
                return s[start..].to_string();
            }
            return host;
        }
    }
    let start = if dot_count == 1 { 0 } else { prev2_dot + 1 };
    s[start..].to_string()
}

/// Whether `host` equals `domain` or is a subdomain of it. Both must be normalized.
pub(crate) fn host_matches_domain(host: &str, domain: &str) -> bool {
    if host.is_empty() || domain.is_empty() {
        return false;
    }
    if host == domain {
        return true;
    }
    host.len() > domain.len()
        && host.ends_with(domain)
        && host.as_bytes()[host.len() - domain.len() - 1] == b'.'
}

/// First-party check comparing registrable domains of target and source.
///
/// A source without a host (`about:`, `file:`, `data:`) or a target without a
/// host is treated as first-party.
pub(crate) fn is_third_party(url: &Url, source_url: &Url) -> bool {
    let target_host = url.host_str().map(normalize_host).filter(|h| !h.is_empty());
    let source_host = source_url
        .host_str()
        .map(normalize_host)
        .filter(|h| !h.is_empty());
    match (target_host, source_host) {
        (Some(target), Some(source)) => registrable_domain(&target) != registrable_domain(&source),
        _ => false,
    }
}
