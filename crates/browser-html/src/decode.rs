//! Byte-stream charset detection and decoding (`encoding_rs`).

use encoding_rs::{Encoding, UTF_8, UTF_16BE, UTF_16LE};

/// Maximum number of leading bytes scanned for `<meta charset>`.
const PRESCAN_BYTES: usize = 1024;

/// Decodes raw HTML bytes into a `String`.
///
/// Precedence: BOM > `charset_hint` (HTTP `Content-Type`) > `<meta charset>` /
/// `<meta http-equiv="content-type">` prescan in the first 1024 bytes > UTF-8.
/// The BOM is never present in the returned string, and malformed input bytes
/// are replaced rather than causing an error or panic.
pub fn decode_html_bytes(bytes: &[u8], charset_hint: Option<&str>) -> String {
    let (encoding, slice): (&'static Encoding, &[u8]) =
        if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
            (UTF_8, rest)
        } else if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
            (UTF_16LE, rest)
        } else if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
            (UTF_16BE, rest)
        } else if let Some(enc) = charset_hint.and_then(encoding_from_hint) {
            (enc, bytes)
        } else if let Some(enc) = prescan_meta(bytes) {
            (enc, bytes)
        } else {
            (UTF_8, bytes)
        };

    let (decoded, _encoding, _had_errors) = encoding.decode(slice);
    let owned = decoded.into_owned();
    match owned.strip_prefix('\u{FEFF}') {
        Some(stripped) => stripped.to_string(),
        None => owned,
    }
}

fn encoding_from_hint(hint: &str) -> Option<&'static Encoding> {
    let trimmed = hint.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(label) = extract_charset_param(trimmed.as_bytes()) {
        return meta_encoding(label);
    }
    meta_encoding(trimmed)
}

/// Resolves a label; labels declaring UTF-16 are remapped to UTF-8 for byte
/// streams without a BOM, matching the HTML encoding sniffing spec.
fn meta_encoding(label: &str) -> Option<&'static Encoding> {
    let label = label.trim().trim_matches(|c| c == '"' || c == '\'');
    if label.is_empty() {
        return None;
    }
    if label.eq_ignore_ascii_case("utf-16")
        || label.eq_ignore_ascii_case("utf-16le")
        || label.eq_ignore_ascii_case("utf-16be")
    {
        return Some(UTF_8);
    }
    Encoding::for_label(label.as_bytes())
}

fn extract_charset_param(bytes: &[u8]) -> Option<&str> {
    let pos = find_ascii_ci(bytes, b"charset")?;
    let mut i = pos + b"charset".len();
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if bytes.get(i) == Some(&b'=') {
        i += 1;
    } else {
        return None;
    }
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    let quote = match bytes.get(i) {
        Some(&b'"') | Some(&b'\'') => {
            let q = bytes[i];
            i += 1;
            Some(q)
        }
        _ => None,
    };
    let start = i;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                break;
            }
        } else if b.is_ascii_whitespace() || b == b';' || b == b'"' || b == b'\'' {
            break;
        }
        i += 1;
    }
    if i <= start {
        return None;
    }
    std::str::from_utf8(&bytes[start..i]).ok()
}

fn find_ascii_ci(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    for i in 0..=(haystack.len() - needle.len()) {
        if haystack[i..i + needle.len()].eq_ignore_ascii_case(needle) {
            return Some(i);
        }
    }
    None
}

fn prescan_meta(bytes: &[u8]) -> Option<&'static Encoding> {
    let head = &bytes[..bytes.len().min(PRESCAN_BYTES)];
    let mut i = 0usize;
    while i < head.len() {
        if head[i] != b'<' {
            i += 1;
            continue;
        }
        if head[i..].starts_with(b"<!--") {
            let end = find_bytes(&head[i + 4..], b"-->")?;
            i = i + 4 + end + 3;
            continue;
        }
        if is_meta_at(head, i) {
            let tag_end = find_tag_end(head, i + 5);
            let attrs = parse_meta_attrs(&head[i + 5..tag_end]);
            let charset = attrs
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("charset"))
                .map(|(_, v)| v.clone());
            if let Some(label) = charset {
                if let Some(enc) = meta_encoding(&label) {
                    return Some(enc);
                }
            } else if let Some(content) = attrs
                .iter()
                .find(|(k, v)| k.eq_ignore_ascii_case("http-equiv") && v_eq_ci(v, "content-type"))
                .and_then(|_| {
                    attrs
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("content"))
                })
                .map(|(_, v)| v.clone())
            {
                if let Some(label) = extract_charset_param(content.as_bytes()) {
                    if let Some(enc) = meta_encoding(label) {
                        return Some(enc);
                    }
                }
            }
            i = tag_end.saturating_add(1);
            continue;
        }
        i += 1;
    }
    None
}

fn v_eq_ci(v: &str, expected: &str) -> bool {
    v.trim().eq_ignore_ascii_case(expected)
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    for i in 0..=(haystack.len() - needle.len()) {
        if &haystack[i..i + needle.len()] == needle {
            return Some(i);
        }
    }
    None
}

fn is_meta_at(bytes: &[u8], i: usize) -> bool {
    const META: &[u8] = b"<meta";
    let Some(slice) = bytes.get(i..i + META.len()) else {
        return false;
    };
    if !slice.eq_ignore_ascii_case(META) {
        return false;
    }
    matches!(
        bytes.get(i + META.len()),
        None | Some(b' ' | b'\t' | b'\n' | b'\r' | b'\x0c' | b'/' | b'>')
    )
}

fn find_tag_end(bytes: &[u8], from: usize) -> usize {
    let mut i = from;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => return i,
            None => {}
        }
        i += 1;
    }
    bytes.len()
}

fn parse_meta_attrs(bytes: &[u8]) -> Vec<(String, String)> {
    let mut attrs = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
            && bytes[i] != b'>'
        {
            i += 1;
        }
        if i == name_start {
            i += 1;
            continue;
        }
        let name = String::from_utf8_lossy(&bytes[name_start..i]).to_ascii_lowercase();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut value = String::new();
        if bytes.get(i) == Some(&b'=') {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            match bytes.get(i).copied() {
                Some(q @ (b'"' | b'\'')) => {
                    i += 1;
                    let start = i;
                    while i < bytes.len() && bytes[i] != q {
                        i += 1;
                    }
                    value = String::from_utf8_lossy(&bytes[start..i]).into_owned();
                    if i < bytes.len() {
                        i += 1;
                    }
                }
                Some(_) => {
                    let start = i;
                    while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                        i += 1;
                    }
                    value = String::from_utf8_lossy(&bytes[start..i]).into_owned();
                }
                None => {}
            }
        }
        attrs.push((name, value));
    }
    attrs
}
