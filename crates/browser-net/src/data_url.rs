//! `data:` URL decoding (percent-encoded and base64 payloads).

use browser_common::{SecurityState, Url};

use crate::error::NetError;
use crate::request::ResourceResponse;
use crate::util::percent_decode;

/// Decode a `data:` URL into a resource response.
pub(crate) fn load_data_url(url: &Url, max_bytes: usize) -> Result<ResourceResponse, NetError> {
    if !url.scheme().eq_ignore_ascii_case("data") {
        return Err(NetError::UnsupportedScheme(url.scheme().to_string()));
    }
    let raw = url.as_str();
    let body_part = raw
        .get(5..)
        .ok_or_else(|| NetError::InvalidUrl("malformed data URL".to_string()))?;
    let Some((meta, payload)) = body_part.split_once(',') else {
        return Err(NetError::InvalidUrl(
            "data URL is missing ',' separator".to_string(),
        ));
    };

    let mut media_type: Option<String> = None;
    let mut charset: Option<String> = None;
    let mut is_base64 = false;
    for (index, part) in meta.split(';').enumerate() {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if part.eq_ignore_ascii_case("base64") {
            is_base64 = true;
            continue;
        }
        if let Some((key, value)) = part.split_once('=') {
            if key.trim().eq_ignore_ascii_case("charset") {
                let cleaned = value.trim().trim_matches('"');
                if !cleaned.is_empty() {
                    charset = Some(cleaned.to_string());
                }
            }
            continue;
        }
        if index == 0 && part.contains('/') {
            media_type = Some(part.to_ascii_lowercase());
        }
    }

    let (content_type, charset) = match media_type {
        Some(mime) => (mime, charset),
        None => (
            "text/plain".to_string(),
            charset.or_else(|| Some("US-ASCII".to_string())),
        ),
    };

    let body = if is_base64 {
        base64_decode(payload, max_bytes)?
    } else {
        let decoded = percent_decode(payload);
        if decoded.len() > max_bytes {
            return Err(NetError::TooLarge);
        }
        decoded
    };

    let header_value = match &charset {
        Some(charset) => format!("{content_type}; charset={charset}"),
        None => content_type.clone(),
    };
    Ok(ResourceResponse {
        url: url.clone(),
        status: 200,
        headers: vec![("content-type".to_string(), header_value)],
        content_type: Some(content_type),
        charset,
        body,
        from_cache: false,
        security: SecurityState::Internal,
        is_third_party: false,
        https_fallback: false,
    })
}

fn base64_decode(input: &str, max_bytes: usize) -> Result<Vec<u8>, NetError> {
    let mut out = Vec::with_capacity(input.len() / 4 * 3 + 3);
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    for byte in input.bytes() {
        if byte.is_ascii_whitespace() {
            continue;
        }
        if byte == b'=' {
            break;
        }
        let value = match byte {
            b'A'..=b'Z' => u32::from(byte - b'A'),
            b'a'..=b'z' => u32::from(byte - b'a') + 26,
            b'0'..=b'9' => u32::from(byte - b'0') + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => {
                return Err(NetError::InvalidUrl(
                    "invalid base64 payload in data URL".to_string(),
                ));
            }
        };
        buffer = (buffer << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            if out.len() >= max_bytes {
                return Err(NetError::TooLarge);
            }
            out.push(((buffer >> bits) & 0xff) as u8);
            buffer &= (1 << bits) - 1;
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
    fn percent_encoded_text() {
        let response = load_data_url(&url("data:text/html,%3Cp%3Ehi%3C/p%3E"), 1024).unwrap();
        assert_eq!(response.content_type.as_deref(), Some("text/html"));
        assert_eq!(response.charset, None);
        assert_eq!(response.body, b"<p>hi</p>");
        assert_eq!(response.status, 200);
        assert_eq!(response.security, SecurityState::Internal);
        assert_eq!(response.mime(), "text/html");
    }

    #[test]
    fn base64_png_and_defaults() {
        let response = load_data_url(&url("data:image/png;base64,iVBORw0KGgo="), 1024).unwrap();
        assert_eq!(response.content_type.as_deref(), Some("image/png"));
        assert_eq!(response.body, b"\x89PNG\r\n\x1a\n");

        let response = load_data_url(&url("data:,hello%20world"), 1024).unwrap();
        assert_eq!(response.content_type.as_deref(), Some("text/plain"));
        assert_eq!(response.charset.as_deref(), Some("US-ASCII"));
        assert_eq!(response.body, b"hello world");
    }

    #[test]
    fn charset_parameter_and_cap() {
        let response =
            load_data_url(&url("data:text/plain;charset=UTF-8;base64,aGk="), 1024).unwrap();
        assert_eq!(response.charset.as_deref(), Some("UTF-8"));
        assert_eq!(response.body, b"hi");

        assert!(matches!(
            load_data_url(&url("data:text/plain,abcdef"), 3),
            Err(NetError::TooLarge)
        ));
        assert!(matches!(
            load_data_url(&url("data:text/plain;base64,AAAAAA=="), 2),
            Err(NetError::TooLarge)
        ));
    }

    #[test]
    fn rejects_malformed() {
        assert!(matches!(
            load_data_url(&url("data:text/plain;base64,@@@@"), 1024),
            Err(NetError::InvalidUrl(_))
        ));
        assert!(matches!(
            load_data_url(&url("data:no-comma"), 1024),
            Err(NetError::InvalidUrl(_))
        ));
        assert!(matches!(
            load_data_url(&url("https://example.com/"), 1024),
            Err(NetError::UnsupportedScheme(_))
        ));
    }
}
