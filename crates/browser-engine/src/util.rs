//! Small shared helpers: clocks, escaping, charset decoding and URL utilities.

use std::time::{SystemTime, UNIX_EPOCH};

use browser_common::Url;
use browser_common::url::normalize_user_input;
use browser_css::MediaQuery;

/// Current wall-clock time as Unix epoch milliseconds (0 before the epoch).
pub(crate) fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// An `about:blank` URL without panicking constructors.
pub(crate) fn about_blank_url() -> Url {
    normalize_user_input("about:blank", "")
}

/// HTML-escape text for error/internal pages.
pub(crate) fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

/// Decode CSS/JS text bytes using an optional charset hint, falling back to
/// UTF-8 lossy decoding.
pub(crate) fn decode_text_bytes(bytes: &[u8], charset: Option<&str>) -> String {
    let label = charset
        .map(|value| value.trim().trim_matches('"').trim_matches('\''))
        .filter(|value| !value.is_empty());
    if let Some(encoding) =
        label.and_then(|value| encoding_rs::Encoding::for_label(value.as_bytes()))
    {
        let (decoded, _, _) = encoding.decode(bytes);
        return decoded.into_owned();
    }
    // Strip a UTF-8 BOM when present.
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    String::from_utf8_lossy(bytes).into_owned()
}

/// Percent-decode a URL component (used for fragment anchor lookup).
pub(crate) fn percent_decode(input: &str) -> String {
    fn hex(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) = (hex(bytes[index + 1]), hex(bytes[index + 2])) {
                out.push((high << 4) | low);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Normalize a host key for site-settings storage and maps.
pub(crate) fn normalize_host(host: &str) -> String {
    host.trim().trim_end_matches('.').to_ascii_lowercase()
}

/// Serialize a parsed media query back to CSS (used when inlining `@import`).
pub(crate) fn media_query_to_css(query: &MediaQuery) -> String {
    match query {
        MediaQuery::Always => "all".to_string(),
        MediaQuery::Never => "not all".to_string(),
        MediaQuery::MediaType(name) => name.clone(),
        MediaQuery::Feature { name, value } => match value {
            Some(value) => format!("({name}: {value})"),
            None => format!("({name})"),
        },
        MediaQuery::Not(inner) => format!("not {}", media_query_to_css(inner)),
        MediaQuery::And(parts) => parts
            .iter()
            .map(media_query_to_css)
            .collect::<Vec<_>>()
            .join(" and "),
        MediaQuery::Or(parts) => parts
            .iter()
            .map(media_query_to_css)
            .collect::<Vec<_>>()
            .join(", "),
    }
}
