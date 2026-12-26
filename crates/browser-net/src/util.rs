//! Small parsing and formatting helpers shared across the crate.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Current Unix time in whole seconds.
pub(crate) fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

/// Convert milliseconds to an optional timeout (`0` disables the deadline).
pub(crate) fn timeout_from_ms(ms: u64) -> Option<Duration> {
    if ms == 0 {
        None
    } else {
        Some(Duration::from_millis(ms))
    }
}

/// Deterministic 64-bit FNV-1a hash (used for disk cache filenames).
pub(crate) fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Percent-decode bytes (`%XX`); invalid escapes are kept literally.
pub(crate) fn percent_decode(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) =
                (hex_value(bytes[index + 1]), hex_value(bytes[index + 2]))
            {
                out.push((high << 4) | low);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    out
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Case-insensitive lookup of the first header with `name`.
pub(crate) fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

/// All values of a header joined with `", "`.
pub(crate) fn header_joined(headers: &[(String, String)], name: &str) -> Option<String> {
    let values: Vec<&str> = headers
        .iter()
        .filter(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
        .collect();
    if values.is_empty() {
        None
    } else {
        Some(values.join(", "))
    }
}

/// Split a `Content-Type` header into lowercased MIME type and charset.
pub(crate) fn parse_content_type(value: &str) -> (Option<String>, Option<String>) {
    let mut parts = value.split(';');
    let mime = parts
        .next()
        .map(|part| part.trim().to_ascii_lowercase())
        .filter(|part| !part.is_empty());
    let mut charset = None;
    for part in parts {
        let part = part.trim();
        let Some((key, val)) = part.split_once('=') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case("charset") {
            let cleaned = val.trim().trim_matches('"').trim();
            if !cleaned.is_empty() {
                charset = Some(cleaned.to_string());
            }
        }
    }
    (mime, charset)
}

/// Extract the disposition type (`attachment`, `inline`, ...) from a
/// `Content-Disposition` header value, lowercased.
pub(crate) fn parse_content_disposition_type(value: &str) -> Option<String> {
    split_parameters(value)
        .into_iter()
        .next()
        .map(|kind| kind.trim().to_ascii_lowercase())
        .filter(|kind| !kind.is_empty())
}

/// Extract the filename from a `Content-Disposition` header value.
///
/// Supports RFC 5987 `filename*=UTF-8''...` (preferred) and plain
/// `filename="..."` / `filename=token`.
pub(crate) fn parse_content_disposition_filename(value: &str) -> Option<String> {
    let mut plain: Option<String> = None;
    let mut extended: Option<String> = None;

    for part in split_parameters(value).into_iter().skip(1) {
        let part = part.trim();
        let Some((key, raw)) = part.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let raw = raw.trim();
        if key.eq_ignore_ascii_case("filename*") {
            let decoded = decode_rfc5987(raw);
            if let Some(name) = decoded.filter(|name| !name.is_empty()) {
                extended = Some(name);
            }
        } else if key.eq_ignore_ascii_case("filename") && plain.is_none() {
            let unquoted = unquote(raw);
            if !unquoted.is_empty() {
                plain = Some(unquoted);
            }
        }
    }

    extended.or(plain)
}

fn decode_rfc5987(raw: &str) -> Option<String> {
    let value = unquote(raw);
    // Format: charset'language'percent-encoded-value
    let mut parts = value.splitn(3, '\'');
    let charset = parts.next()?;
    let _language = parts.next()?;
    let encoded = parts.next()?;
    let bytes = percent_decode(encoded);
    if charset.eq_ignore_ascii_case("utf-8") || charset.is_empty() {
        Some(String::from_utf8_lossy(&bytes).into_owned())
    } else {
        let encoding =
            encoding_rs::Encoding::for_label(charset.as_bytes()).unwrap_or(encoding_rs::UTF_8);
        let (decoded, _, _) = encoding.decode(&bytes);
        Some(decoded.into_owned())
    }
}

/// Split a header value on `;` while respecting quoted segments.
fn split_parameters(value: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let bytes = value.as_bytes();
    let mut start = 0usize;
    let mut in_quotes = false;
    let mut escaped = false;
    for (index, &byte) in bytes.iter().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        match byte {
            b'\\' if in_quotes => escaped = true,
            b'"' => in_quotes = !in_quotes,
            b';' if !in_quotes => {
                parts.push(&value[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(&value[start..]);
    parts
}

fn unquote(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed.strip_prefix('"') {
        let inner = inner.strip_suffix('"').unwrap_or(inner);
        let mut out = String::with_capacity(inner.len());
        let mut escaped = false;
        for ch in inner.chars() {
            if escaped {
                out.push(ch);
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else {
                out.push(ch);
            }
        }
        out
    } else {
        trimmed.to_string()
    }
}

/// Escape text for inclusion in HTML element content or attribute values.
pub(crate) fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Parse an HTTP date (RFC 1123 IMF-fixdate, RFC 850, or asctime) into Unix
/// epoch seconds.
pub(crate) fn parse_http_date(value: &str) -> Option<u64> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    let (day, month, year, time) = if let Some((_weekday, rest)) = trimmed.split_once(',') {
        let rest_tokens: Vec<&str> = rest.split_whitespace().collect();
        match rest_tokens.as_slice() {
            // "21 Oct 2015 07:28:00 GMT"
            [day, month, year, time, _zone] => (*day, *month, *year, *time),
            // RFC 850: "06-Nov-94 08:49:37 GMT"
            [date, time, _zone] => {
                let mut date_parts = date.split('-');
                let day = date_parts.next()?;
                let month = date_parts.next()?;
                let year = date_parts.next()?;
                (day, month, year, *time)
            }
            _ => return None,
        }
    } else {
        // asctime: "Sun Nov  6 08:49:37 1994"
        match tokens.as_slice() {
            [_weekday, month, day, time, year] => (*day, *month, *year, *time),
            _ => return None,
        }
    };

    let day: i64 = day.trim().parse().ok()?;
    let year: i64 = parse_year(year)?;
    let month: i64 = match month.to_ascii_lowercase().as_str() {
        "jan" => 1,
        "feb" => 2,
        "mar" => 3,
        "apr" => 4,
        "may" => 5,
        "jun" => 6,
        "jul" => 7,
        "aug" => 8,
        "sep" => 9,
        "oct" => 10,
        "nov" => 11,
        "dec" => 12,
        _ => return None,
    };
    let mut time_parts = time.split(':');
    let hour: i64 = time_parts.next()?.parse().ok()?;
    let minute: i64 = time_parts.next()?.parse().ok()?;
    let second: i64 = time_parts.next()?.trim_end_matches('Z').parse().ok()?;
    if !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return None;
    }
    let days = days_from_civil(year, month, day);
    if days < 0 {
        return None;
    }
    let seconds = days
        .checked_mul(86_400)?
        .checked_add(hour * 3_600 + minute * 60 + second)?;
    u64::try_from(seconds).ok()
}

fn parse_year(raw: &str) -> Option<i64> {
    let value: i64 = raw.parse().ok()?;
    if raw.len() == 2 {
        // RFC 850 two-digit year: 70-99 => 1970-1999, 00-69 => 2000-2069.
        Some(if value >= 70 {
            1900 + value
        } else {
            2000 + value
        })
    } else {
        Some(value)
    }
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's
/// algorithm).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn fnv_is_deterministic() {
        assert_eq!(fnv1a64(b"hello"), fnv1a64(b"hello"));
        assert_ne!(fnv1a64(b"hello"), fnv1a64(b"world"));
    }

    #[test]
    fn percent_decoding() {
        assert_eq!(percent_decode("a%20b%2Fc"), b"a b/c");
        assert_eq!(percent_decode("100%"), b"100%");
        assert_eq!(percent_decode("%zz"), b"%zz");
    }

    #[test]
    fn content_type_parsing() {
        assert_eq!(
            parse_content_type("Text/HTML; charset=\"UTF-8\""),
            (Some("text/html".into()), Some("UTF-8".into()))
        );
        assert_eq!(
            parse_content_type("application/json"),
            (Some("application/json".into()), None)
        );
        assert_eq!(parse_content_type(""), (None, None));
    }

    #[test]
    fn content_disposition_parsing() {
        assert_eq!(
            parse_content_disposition_type("Attachment; filename=\"report.pdf\"").as_deref(),
            Some("attachment")
        );
        assert_eq!(
            parse_content_disposition_type("inline; filename=plain.txt").as_deref(),
            Some("inline")
        );
        assert_eq!(parse_content_disposition_type(""), None);
        assert_eq!(
            parse_content_disposition_filename("attachment; filename=\"report.pdf\"").as_deref(),
            Some("report.pdf")
        );
        assert_eq!(
            parse_content_disposition_filename("inline; filename=plain.txt; size=3").as_deref(),
            Some("plain.txt")
        );
        assert_eq!(
            parse_content_disposition_filename(
                "attachment; filename=\"fallback.txt\"; filename*=UTF-8''%E6%97%A5%E6%9C%AC%E8%AA%9E.txt"
            )
            .as_deref(),
            Some("日本語.txt")
        );
        assert_eq!(
            parse_content_disposition_filename("attachment; filename=\"semi;colon.txt\"")
                .as_deref(),
            Some("semi;colon.txt")
        );
        assert_eq!(parse_content_disposition_filename("attachment"), None);
    }

    #[test]
    fn http_date_parsing() {
        // Wed, 21 Oct 2015 07:28:00 GMT
        assert_eq!(
            parse_http_date("Wed, 21 Oct 2015 07:28:00 GMT"),
            Some(1_445_412_480)
        );
        assert_eq!(
            parse_http_date("Sunday, 06-Nov-94 08:49:37 GMT"),
            Some(784_111_777)
        );
        assert_eq!(
            parse_http_date("Sun Nov  6 08:49:37 1994"),
            Some(784_111_777)
        );
        assert_eq!(parse_http_date("not a date"), None);
    }

    #[test]
    fn html_escaping() {
        assert_eq!(
            escape_html("<script>\"&'</script>"),
            "&lt;script&gt;&quot;&amp;&#39;&lt;/script&gt;"
        );
    }
}
