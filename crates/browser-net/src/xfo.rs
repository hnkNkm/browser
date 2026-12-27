//! `X-Frame-Options` response header parsing and embedding checks.
//!
//! The helper is only consulted for nested browsing contexts; top-level
//! navigations are never restricted by `X-Frame-Options`.

use browser_common::Url;
use browser_common::url::origin_of;

/// Recognized `X-Frame-Options` policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum XFrameOptions {
    /// `DENY`: the document must not be embedded by any ancestor.
    Deny,
    /// `SAMEORIGIN`: every ancestor must share the document's origin.
    SameOrigin,
}

impl XFrameOptions {
    /// Parse one `X-Frame-Options` header value.
    ///
    /// Matching is ASCII case-insensitive and ignores surrounding whitespace.
    /// Unknown values and the obsolete `ALLOW-FROM` directive are ignored
    /// (returning `None`), matching modern browser behavior.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "deny" => Some(Self::Deny),
            "sameorigin" => Some(Self::SameOrigin),
            _ => None,
        }
    }

    /// Parse the effective policy from response headers.
    ///
    /// Header names are matched case-insensitively. Recognized values are
    /// combined conservatively: any `DENY` wins over `SAMEORIGIN`; unknown
    /// values and `ALLOW-FROM` are ignored. Returns `None` when no recognized
    /// policy is present.
    pub fn from_headers(headers: &[(String, String)]) -> Option<Self> {
        let mut policy = None;
        for (name, value) in headers {
            if !name.eq_ignore_ascii_case("x-frame-options") {
                continue;
            }
            match Self::parse(value) {
                Some(Self::Deny) => return Some(Self::Deny),
                Some(other) if policy.is_none() => policy = Some(other),
                _ => {}
            }
        }
        policy
    }

    /// Whether this policy allows embedding by a document whose effective
    /// origin is `document_origin` under the given ancestor origins.
    ///
    /// Origins are serialized tuple origins (`scheme://host[:port]`); `None`
    /// denotes an opaque origin. An empty ancestor slice represents a
    /// top-level navigation, which is never restricted.
    pub fn allows_embedding_origins(
        &self,
        document_origin: Option<&str>,
        ancestor_origins: &[Option<&str>],
    ) -> bool {
        if ancestor_origins.is_empty() {
            return true;
        }
        match self {
            Self::Deny => false,
            Self::SameOrigin => {
                let Some(document_origin) = document_origin else {
                    return false;
                };
                ancestor_origins
                    .iter()
                    .all(|origin| *origin == Some(document_origin))
            }
        }
    }

    /// Whether this policy allows embedding a document at `document_url` by
    /// the given ancestor chain.
    ///
    /// `ancestors` must contain every embedding ancestor (root first, through
    /// the direct parent). An empty chain represents a top-level navigation
    /// and is never restricted.
    pub fn allows_embedding(&self, document_url: &Url, ancestors: &[Url]) -> bool {
        if ancestors.is_empty() {
            return true;
        }
        let document_origin = origin_of(document_url);
        let ancestor_origins: Vec<Option<String>> = ancestors.iter().map(origin_of).collect();
        let ancestor_refs: Vec<Option<&str>> =
            ancestor_origins.iter().map(Option::as_deref).collect();
        self.allows_embedding_origins(document_origin.as_deref(), &ancestor_refs)
    }
}

/// Evaluate `X-Frame-Options` response headers for embedding a document at
/// `document_url` under `ancestors`.
///
/// Returns `true` when embedding is allowed: no recognized header is present,
/// the ancestor chain is empty (top-level navigation), or the recognized
/// policy allows every ancestor.
pub fn x_frame_options_allows(
    headers: &[(String, String)],
    document_url: &Url,
    ancestors: &[Url],
) -> bool {
    match XFrameOptions::from_headers(headers) {
        Some(policy) => policy.allows_embedding(document_url, ancestors),
        None => true,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn url(value: &str) -> Url {
        Url::parse(value).unwrap()
    }

    fn headers(values: &[(&str, &str)]) -> Vec<(String, String)> {
        values
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect()
    }

    #[test]
    fn parses_deny_sameorigin_and_ignores_unknown_values() {
        assert_eq!(XFrameOptions::parse("DENY"), Some(XFrameOptions::Deny));
        assert_eq!(XFrameOptions::parse("  deny  "), Some(XFrameOptions::Deny));
        assert_eq!(
            XFrameOptions::parse("SameOrigin"),
            Some(XFrameOptions::SameOrigin)
        );
        assert_eq!(
            XFrameOptions::parse("sameorigin"),
            Some(XFrameOptions::SameOrigin)
        );
        assert_eq!(XFrameOptions::parse(""), None);
        assert_eq!(XFrameOptions::parse("bogus"), None);
        assert_eq!(
            XFrameOptions::parse("ALLOW-FROM https://example.com/"),
            None
        );
        assert_eq!(
            XFrameOptions::parse("allow-from https://example.com/"),
            None
        );
    }

    #[test]
    fn headers_select_most_restrictive_policy() {
        assert_eq!(
            XFrameOptions::from_headers(&headers(&[("X-Frame-Options", "DENY")])),
            Some(XFrameOptions::Deny)
        );
        assert_eq!(
            XFrameOptions::from_headers(&headers(&[("x-frame-options", "SAMEORIGIN")])),
            Some(XFrameOptions::SameOrigin)
        );
        assert_eq!(
            XFrameOptions::from_headers(&headers(&[("X-Frame-Options", "ALLOW-FROM https://x")])),
            None
        );
        assert_eq!(
            XFrameOptions::from_headers(&headers(&[("Content-Type", "text/html")])),
            None
        );
        // DENY wins when multiple recognized headers are present.
        assert_eq!(
            XFrameOptions::from_headers(&headers(&[
                ("X-Frame-Options", "SAMEORIGIN"),
                ("X-Frame-Options", "DENY"),
            ])),
            Some(XFrameOptions::Deny)
        );
    }

    #[test]
    fn deny_rejects_all_embeds_but_not_top_level() {
        let doc = url("https://example.com/frame");
        let parent = url("https://example.com/parent");
        let policy = XFrameOptions::Deny;
        assert!(!policy.allows_embedding(&doc, std::slice::from_ref(&parent)));
        assert!(policy.allows_embedding(&doc, &[]));
        assert!(x_frame_options_allows(
            &headers(&[("X-Frame-Options", "DENY")]),
            &doc,
            &[]
        ));
        assert!(!x_frame_options_allows(
            &headers(&[("X-Frame-Options", "DENY")]),
            &doc,
            &[parent]
        ));
    }

    #[test]
    fn sameorigin_checks_every_ancestor() {
        let doc = url("https://example.com/frame");
        let same_root = url("https://example.com/");
        let same_parent = url("https://example.com/dir/parent");
        let other = url("https://other.example/");
        let policy = XFrameOptions::SameOrigin;

        assert!(policy.allows_embedding(&doc, &[same_root.clone(), same_parent.clone()]));
        assert!(!policy.allows_embedding(&doc, &[same_root.clone(), other.clone()]));
        assert!(!policy.allows_embedding(&doc, &[other.clone(), same_parent.clone()]));
        assert!(!policy.allows_embedding(&doc, &[url("http://example.com/parent")]));
        assert!(!policy.allows_embedding(&doc, &[url("https://example.com:8443/")]));
        // Top-level navigations are unaffected.
        assert!(policy.allows_embedding(&doc, &[]));

        // Opaque document origins cannot satisfy SAMEORIGIN.
        assert!(!policy.allows_embedding(&url("about:blank"), std::slice::from_ref(&same_root)));
        assert!(
            !policy.allows_embedding(&url("data:text/html,x"), std::slice::from_ref(&same_root))
        );
    }

    #[test]
    fn origin_based_and_header_evaluation() {
        let doc = url("https://example.com/frame");
        let parent = url("https://example.com/parent");
        let other = url("https://other.example/");

        // Unknown and ALLOW-FROM headers do not block embedding.
        assert!(x_frame_options_allows(
            &headers(&[("X-Frame-Options", "ALLOW-FROM https://example.com/")]),
            &doc,
            std::slice::from_ref(&other)
        ));
        assert!(x_frame_options_allows(
            &headers(&[("X-Frame-Options", "unknown")]),
            &doc,
            std::slice::from_ref(&other)
        ));
        assert!(x_frame_options_allows(
            &headers(&[("Content-Security-Policy", "frame-ancestors 'none'")]),
            &doc,
            std::slice::from_ref(&other)
        ));

        let policy = XFrameOptions::SameOrigin;
        assert!(policy.allows_embedding_origins(
            Some("https://example.com"),
            &[Some("https://example.com"), Some("https://example.com")]
        ));
        assert!(!policy.allows_embedding_origins(
            Some("https://example.com"),
            &[Some("https://example.com"), Some("https://other.example")]
        ));
        assert!(!policy.allows_embedding_origins(None, &[Some("https://example.com")]));
        assert!(policy.allows_embedding_origins(None, &[]));

        assert!(x_frame_options_allows(
            &headers(&[("X-Frame-Options", "SAMEORIGIN")]),
            &doc,
            &[parent]
        ));
        assert!(!x_frame_options_allows(
            &headers(&[("X-Frame-Options", "SAMEORIGIN")]),
            &doc,
            &[other]
        ));
    }
}
