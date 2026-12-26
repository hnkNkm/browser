//! Local `file://` loader with origin restrictions and size limits.

use std::path::Path;

use browser_common::{SecurityState, Url};

use crate::error::NetError;
use crate::request::ResourceResponse;

/// Maximum file size loaded into memory (32 MiB, docs/07 §4.2).
pub const MAX_FILE_BYTES: usize = 32 * 1024 * 1024;

/// Load a local `file://` URL.
///
/// Origin restriction (docs/07 §4.3): navigation (`source_url == None`) and
/// `file:`-originated requests are allowed; requests originating from any other
/// scheme (http, https, about, data, …) are denied with
/// [`NetError::Security`].
pub fn load_file(url: &Url, source_url: Option<&Url>) -> Result<ResourceResponse, NetError> {
    if url.scheme() != "file" {
        return Err(NetError::UnsupportedScheme(url.scheme().to_string()));
    }
    if let Some(source) = source_url {
        if source.scheme() != "file" {
            return Err(NetError::Security(format!(
                "file access denied from {} page",
                source.scheme()
            )));
        }
    }
    let path = url
        .to_file_path()
        .map_err(|()| NetError::InvalidUrl(format!("invalid file URL: {url}")))?;

    let metadata = std::fs::metadata(&path)
        .map_err(|error| NetError::FileIo(format!("{}: {error}", path.display())))?;
    if metadata.is_dir() {
        return Err(NetError::FileIo(format!(
            "{}: is a directory",
            path.display()
        )));
    }
    if metadata.len() > MAX_FILE_BYTES as u64 {
        return Err(NetError::TooLarge);
    }
    let body = std::fs::read(&path)
        .map_err(|error| NetError::FileIo(format!("{}: {error}", path.display())))?;
    if body.len() > MAX_FILE_BYTES {
        return Err(NetError::TooLarge);
    }

    let (mime, charset) = mime_for_path(&path);
    let content_type_header = match charset {
        Some(charset) => format!("{mime}; charset={charset}"),
        None => mime.to_string(),
    };
    Ok(ResourceResponse {
        url: url.clone(),
        status: 200,
        headers: vec![("content-type".to_string(), content_type_header)],
        content_type: Some(mime.to_string()),
        charset: charset.map(str::to_string),
        body,
        from_cache: false,
        security: SecurityState::Local,
        is_third_party: false,
        https_fallback: false,
    })
}

fn mime_for_path(path: &Path) -> (&'static str, Option<&'static str>) {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match extension.as_str() {
        "html" | "htm" => ("text/html", Some("utf-8")),
        "css" => ("text/css", Some("utf-8")),
        "js" | "mjs" => ("text/javascript", Some("utf-8")),
        "json" => ("application/json", Some("utf-8")),
        "txt" => ("text/plain", Some("utf-8")),
        "svg" => ("image/svg+xml", Some("utf-8")),
        "png" => ("image/png", None),
        "jpg" | "jpeg" => ("image/jpeg", None),
        "gif" => ("image/gif", None),
        "webp" => ("image/webp", None),
        "ico" => ("image/x-icon", None),
        "pdf" => ("application/pdf", None),
        "woff2" => ("font/woff2", None),
        _ => ("application/octet-stream", None),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(label: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "browser-net-file-{label}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn loads_html_with_mime_and_charset() {
        let dir = temp_dir("html");
        let path = dir.join("page.html");
        std::fs::write(&path, b"<h1>hi</h1>").unwrap();
        let url = Url::from_file_path(&path).unwrap();
        let response = load_file(&url, None).unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"<h1>hi</h1>");
        assert_eq!(response.content_type.as_deref(), Some("text/html"));
        assert_eq!(response.charset.as_deref(), Some("utf-8"));
        assert_eq!(response.security, SecurityState::Local);
        assert_eq!(response.mime(), "text/html");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn origin_restriction_denies_web_sources() {
        let dir = temp_dir("origin");
        let path = dir.join("data.txt");
        std::fs::write(&path, b"secret").unwrap();
        let url = Url::from_file_path(&path).unwrap();

        let web = Url::parse("https://example.com/").unwrap();
        assert!(matches!(
            load_file(&url, Some(&web)),
            Err(NetError::Security(_))
        ));
        let about = Url::parse("about:blank").unwrap();
        assert!(matches!(
            load_file(&url, Some(&about)),
            Err(NetError::Security(_))
        ));
        let file_source = Url::from_file_path(dir.join("index.html")).unwrap();
        assert!(load_file(&url, Some(&file_source)).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn errors_for_missing_and_wrong_scheme() {
        let missing = Url::parse("file:///definitely/not/here-12345.txt").unwrap();
        assert!(matches!(
            load_file(&missing, None),
            Err(NetError::FileIo(_))
        ));
        let http = Url::parse("https://example.com/").unwrap();
        assert!(matches!(
            load_file(&http, None),
            Err(NetError::UnsupportedScheme(_))
        ));
    }

    #[test]
    fn mime_guessing() {
        assert_eq!(mime_for_path(Path::new("a.JPG")), ("image/jpeg", None));
        assert_eq!(
            mime_for_path(Path::new("a.css")),
            ("text/css", Some("utf-8"))
        );
        assert_eq!(mime_for_path(Path::new("a.woff2")), ("font/woff2", None));
        assert_eq!(
            mime_for_path(Path::new("a.unknown")),
            ("application/octet-stream", None)
        );
    }
}
