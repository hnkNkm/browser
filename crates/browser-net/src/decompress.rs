//! Streaming-style response decompression with a hard output size cap.

use std::io::{Cursor, Read, Write};

use flate2::read::{DeflateDecoder, GzDecoder, ZlibDecoder};

use crate::error::NetError;
use crate::request::{CancellationToken, check_cancelled};

type Headers = Vec<(String, String)>;
type DecodedResponse = (Headers, Vec<u8>);

/// Decode `raw` according to the `Content-Encoding` headers, enforcing
/// `max_decompressed_bytes` while writing.
///
/// On success with an actual encoding applied, `Content-Encoding`,
/// `Content-Length` and `Transfer-Encoding` are removed from the returned
/// headers so they stay consistent with the decoded body.
pub(crate) fn decompress_response(
    headers: Headers,
    raw: Vec<u8>,
    max_decompressed_bytes: usize,
    cancellation: Option<&CancellationToken>,
) -> Result<DecodedResponse, NetError> {
    check_cancelled(cancellation)?;
    let encoding_header = headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("content-encoding"))
        .map(|(_, value)| value.as_str())
        .collect::<Vec<_>>()
        .join(",");
    let encodings: Vec<String> = encoding_header
        .split(',')
        .map(|part| part.trim().to_ascii_lowercase())
        .filter(|part| !part.is_empty() && part != "identity")
        .collect();
    if encodings.is_empty() {
        return Ok((headers, raw));
    }
    if raw.is_empty() {
        return Ok((strip_encoding_headers(headers), Vec::new()));
    }

    let mut data = raw;
    for encoding in encodings.iter().rev() {
        check_cancelled(cancellation)?;
        data = match encoding.as_str() {
            "gzip" | "x-gzip" => decode_with(
                GzDecoder::new(Cursor::new(&data)),
                max_decompressed_bytes,
                cancellation,
            )
            .map_err(|failure| failure.into_net_error("gzip"))?,
            "deflate" => {
                match decode_with(
                    ZlibDecoder::new(Cursor::new(&data)),
                    max_decompressed_bytes,
                    cancellation,
                ) {
                    Ok(decoded) => decoded,
                    Err(DecodeFailure::TooLarge) => return Err(NetError::TooLarge),
                    Err(DecodeFailure::Cancelled) => return Err(NetError::Cancelled),
                    Err(DecodeFailure::Io(_)) => {
                        // Some servers send raw deflate without the zlib wrapper.
                        decode_with(
                            DeflateDecoder::new(Cursor::new(&data)),
                            max_decompressed_bytes,
                            cancellation,
                        )
                        .map_err(|failure| failure.into_net_error("deflate"))?
                    }
                }
            }
            "br" => decode_with(
                brotli::Decompressor::new(Cursor::new(&data), 4096),
                max_decompressed_bytes,
                cancellation,
            )
            .map_err(|failure| failure.into_net_error("brotli"))?,
            other => {
                return Err(NetError::Network(format!(
                    "unsupported content-encoding: {other}"
                )));
            }
        };
    }

    check_cancelled(cancellation)?;
    Ok((strip_encoding_headers(headers), data))
}

fn strip_encoding_headers(headers: Headers) -> Headers {
    headers
        .into_iter()
        .filter(|(name, _)| {
            !name.eq_ignore_ascii_case("content-encoding")
                && !name.eq_ignore_ascii_case("content-length")
                && !name.eq_ignore_ascii_case("transfer-encoding")
        })
        .collect()
}

enum DecodeFailure {
    TooLarge,
    Cancelled,
    Io(String),
}

impl DecodeFailure {
    fn into_net_error(self, encoding: &str) -> NetError {
        match self {
            Self::TooLarge => NetError::TooLarge,
            Self::Cancelled => NetError::Cancelled,
            Self::Io(message) => {
                NetError::Network(format!("failed to decode {encoding} response: {message}"))
            }
        }
    }
}

struct LimitedWriter {
    buf: Vec<u8>,
    limit: usize,
    exceeded: bool,
}

impl Write for LimitedWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        if data.len() > self.limit.saturating_sub(self.buf.len()) {
            self.exceeded = true;
            return Err(std::io::Error::other("decompressed size limit exceeded"));
        }
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn decode_with<R: Read>(
    mut reader: R,
    limit: usize,
    cancellation: Option<&CancellationToken>,
) -> Result<Vec<u8>, DecodeFailure> {
    let mut writer = LimitedWriter {
        buf: Vec::new(),
        limit,
        exceeded: false,
    };
    let mut buffer = [0u8; 16 * 1024];
    loop {
        if cancellation.is_some_and(CancellationToken::is_cancelled) {
            return Err(DecodeFailure::Cancelled);
        }
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                if let Err(error) = writer.write_all(&buffer[..read]) {
                    if writer.exceeded {
                        return Err(DecodeFailure::TooLarge);
                    }
                    return Err(DecodeFailure::Io(error.to_string()));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(DecodeFailure::Io(error.to_string())),
        }
    }
    if writer.exceeded {
        return Err(DecodeFailure::TooLarge);
    }
    Ok(writer.buf)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::{GzEncoder, ZlibEncoder};

    fn headers(encoding: &str) -> Vec<(String, String)> {
        vec![
            ("content-type".into(), "text/plain".into()),
            ("content-encoding".into(), encoding.into()),
            ("content-length".into(), "999".into()),
            ("x-keep".into(), "1".into()),
        ]
    }

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    fn zlib(data: &[u8]) -> Vec<u8> {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    fn raw_deflate(data: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::DeflateEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    fn brotli(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut writer = brotli::CompressorWriter::new(&mut out, 4096, 5, 22);
            writer.write_all(data).unwrap();
        }
        out
    }

    #[test]
    fn identity_passthrough() {
        let original = headers("identity");
        let (out_headers, body) =
            decompress_response(original.clone(), b"raw".to_vec(), 100, None).unwrap();
        assert_eq!(out_headers, original);
        assert_eq!(body, b"raw");
        let (no_headers, body) = decompress_response(vec![], b"raw".to_vec(), 100, None).unwrap();
        assert!(no_headers.is_empty());
        assert_eq!(body, b"raw");
    }

    #[test]
    fn gzip_deflate_raw_deflate_and_brotli() {
        let payload = b"hello compressed world ".repeat(100);

        let (out_headers, body) =
            decompress_response(headers("gzip"), gzip(&payload), 100_000, None).unwrap();
        assert_eq!(body, payload);
        assert!(
            out_headers
                .iter()
                .all(|(name, _)| name != "content-encoding")
        );
        assert!(out_headers.iter().all(|(name, _)| name != "content-length"));
        assert!(
            out_headers
                .iter()
                .any(|(name, value)| name == "x-keep" && value == "1")
        );

        let (_, body) =
            decompress_response(headers("deflate"), zlib(&payload), 100_000, None).unwrap();
        assert_eq!(body, payload);

        let (_, body) =
            decompress_response(headers("deflate"), raw_deflate(&payload), 100_000, None).unwrap();
        assert_eq!(body, payload);

        let (_, body) =
            decompress_response(headers("br"), brotli(&payload), 100_000, None).unwrap();
        assert_eq!(body, payload);
    }

    #[test]
    fn enforces_decompression_limit() {
        let bomb = gzip(&vec![b'a'; 50_000]);
        assert!(matches!(
            decompress_response(headers("gzip"), bomb.clone(), 1000, None),
            Err(NetError::TooLarge)
        ));
        let bomb = brotli(&vec![b'a'; 50_000]);
        assert!(matches!(
            decompress_response(headers("br"), bomb, 1000, None),
            Err(NetError::TooLarge)
        ));
    }

    #[test]
    fn rejects_corrupt_and_unknown_encodings() {
        assert!(matches!(
            decompress_response(headers("gzip"), b"not gzip".to_vec(), 1000, None),
            Err(NetError::Network(_))
        ));
        assert!(matches!(
            decompress_response(headers("zstd"), b"raw".to_vec(), 1000, None),
            Err(NetError::Network(_))
        ));
    }

    #[test]
    fn decodes_multiple_encodings_in_reverse_order() {
        // Applied gzip first, then brotli.
        let payload = b"chained encoding payload".repeat(20);
        let encoded = brotli(&gzip(&payload));
        let (_, body) = decompress_response(headers("gzip, br"), encoded, 100_000, None).unwrap();
        assert_eq!(body, payload);
    }
}
