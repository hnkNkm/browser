//! CORS request/response policy for `fetch`, `XMLHttpRequest` and modules.
//!
//! [`CorsRequest`] is attached to a [`crate::FetchRequest`] only by callers
//! that need browser-style CORS enforcement. Internal navigations, images,
//! stylesheets and other subresources leave `FetchRequest::cors` as `None`
//! and keep the existing pipeline behavior.

use browser_common::Url;
use browser_common::url::origin_of;

use crate::error::NetError;
use crate::request::{FetchRequest, HttpMethod, ResourceResponse};
use crate::util::header_joined;

/// Maximum `Access-Control-Max-Age` accepted and cached (2 hours).
pub(crate) const MAX_PREFLIGHT_AGE_SECS: u64 = 7200;
/// Default preflight cache lifetime when `Access-Control-Max-Age` is absent.
pub(crate) const DEFAULT_PREFLIGHT_AGE_SECS: u64 = 5;
/// Maximum number of cached preflight decisions per client.
pub(crate) const MAX_PREFLIGHT_CACHE_ENTRIES: usize = 256;

/// Fetch request mode with respect to cross-origin access.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CorsMode {
    /// Cross-origin requests require CORS response headers.
    Cors,
    /// No CORS response validation; cross-origin responses are opaque.
    NoCors,
    /// Only same-origin requests are allowed; cross-origin requests fail.
    SameOrigin,
}

/// Fetch credentials mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CredentialsMode {
    /// Never send or expose credentials (cookies/Authorization).
    Omit,
    /// Send credentials only for same-origin requests.
    SameOrigin,
    /// Send credentials for same-origin and cross-origin requests; requires
    /// an exact `Access-Control-Allow-Origin` and
    /// `Access-Control-Allow-Credentials: true`.
    Include,
}

/// CORS policy attached to a [`FetchRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorsRequest {
    /// Request mode.
    pub mode: CorsMode,
    /// Credentials mode.
    pub credentials: CredentialsMode,
    /// Serialized origin of the requesting document (`"null"` when opaque).
    pub origin: String,
}

impl CorsRequest {
    /// Build a CORS policy, normalizing an empty origin to `"null"`.
    pub fn new(mode: CorsMode, credentials: CredentialsMode, origin: impl Into<String>) -> Self {
        let raw = origin.into();
        let trimmed = raw.trim();
        let origin = if trimmed.is_empty() {
            "null".to_string()
        } else {
            trimmed.to_string()
        };
        Self {
            mode,
            credentials,
            origin,
        }
    }

    /// Serialized origin used in the `Origin` header and ACAO comparisons.
    pub fn serialized_origin(&self) -> &str {
        let trimmed = self.origin.trim();
        if trimmed.is_empty() { "null" } else { trimmed }
    }

    /// Whether `url` has the same tuple origin as this request's origin.
    pub fn is_same_origin(&self, url: &Url) -> bool {
        origin_of(url).is_some_and(|origin| origin.eq_ignore_ascii_case(self.serialized_origin()))
    }

    /// Effective credentials mode for a request to an origin with the given
    /// same-origin relationship.
    pub fn effective_credentials(&self, same_origin: bool) -> CredentialsMode {
        match self.credentials {
            CredentialsMode::Omit => CredentialsMode::Omit,
            CredentialsMode::SameOrigin => {
                if same_origin {
                    CredentialsMode::Include
                } else {
                    CredentialsMode::Omit
                }
            }
            CredentialsMode::Include => CredentialsMode::Include,
        }
    }
}

/// Effective credentials mode for a request to `url`, combining the optional
/// CORS policy with the legacy `FetchRequest::use_credentials` flag.
pub(crate) fn effective_credentials(req: &FetchRequest, url: &Url) -> CredentialsMode {
    match &req.cors {
        Some(cors) => {
            if !req.use_credentials {
                CredentialsMode::Omit
            } else {
                cors.effective_credentials(cors.is_same_origin(url))
            }
        }
        None => {
            if req.use_credentials {
                CredentialsMode::Include
            } else {
                CredentialsMode::Omit
            }
        }
    }
}

const SAFELISTED_REQUEST_HEADERS: &[&str] = &["accept", "accept-language", "content-language"];

/// Headers controlled by the browser/network layer rather than author code.
/// They never trigger a preflight and are not listed in
/// `Access-Control-Request-Headers`.
const BROWSER_CONTROLLED_HEADERS: &[&str] = &[
    "accept-encoding",
    "connection",
    "content-length",
    "cookie",
    "dnt",
    "host",
    "origin",
    "referer",
    "user-agent",
];

fn header_lower(name: &str) -> String {
    name.trim().to_ascii_lowercase()
}

fn is_browser_controlled(lower: &str) -> bool {
    BROWSER_CONTROLLED_HEADERS.contains(&lower)
}

fn is_simple_content_type(value: &str) -> bool {
    let essence = value
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    matches!(
        essence.as_str(),
        "application/x-www-form-urlencoded" | "multipart/form-data" | "text/plain"
    )
}

fn is_safelisted_range(value: &str) -> bool {
    let trimmed = value.trim();
    let lower = trimmed.to_ascii_lowercase();
    let Some(rest) = lower.strip_prefix("bytes=") else {
        return false;
    };
    if rest.contains(',') {
        return false;
    }
    let Some((start, end)) = rest.split_once('-') else {
        return false;
    };
    if start.is_empty() || !start.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    end.is_empty() || end.bytes().all(|byte| byte.is_ascii_digit())
}

fn header_is_safelisted(lower: &str, value: &str) -> bool {
    if SAFELISTED_REQUEST_HEADERS.contains(&lower) {
        return true;
    }
    match lower {
        "content-type" => is_simple_content_type(value),
        "range" => is_safelisted_range(value),
        _ => false,
    }
}

/// Whether a request with `method` and author-supplied `headers` is a CORS
/// simple request (no preflight required).
pub(crate) fn is_simple_request(method: HttpMethod, headers: &[(String, String)]) -> bool {
    if !method.is_simple_cors() {
        return false;
    }
    headers.iter().all(|(name, value)| {
        let lower = header_lower(name);
        if lower.is_empty() || is_browser_controlled(&lower) {
            return true;
        }
        header_is_safelisted(&lower, value)
    })
}

/// Lowercased, sorted names of author headers that require a preflight.
pub(crate) fn non_simple_request_headers(headers: &[(String, String)]) -> Vec<String> {
    let mut out = Vec::new();
    for (name, value) in headers {
        let lower = header_lower(name);
        if lower.is_empty() || is_browser_controlled(&lower) {
            continue;
        }
        if header_is_safelisted(&lower, value) {
            continue;
        }
        if !out.contains(&lower) {
            out.push(lower);
        }
    }
    out.sort();
    out
}

fn header_values<'a>(headers: &'a [(String, String)], name: &str) -> Vec<&'a str> {
    headers
        .iter()
        .filter(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
        .collect()
}

fn single_header<'a>(
    headers: &'a [(String, String)],
    name: &str,
) -> Result<Option<&'a str>, String> {
    let values = header_values(headers, name);
    match values.as_slice() {
        [] => Ok(None),
        [value] => Ok(Some(*value)),
        _ => Err(format!("multiple {name} headers")),
    }
}

/// Validate `Access-Control-Allow-Origin` and, for credentialed requests,
/// `Access-Control-Allow-Credentials`.
pub(crate) fn check_cors_response(
    headers: &[(String, String)],
    origin: &str,
    credentials: CredentialsMode,
) -> Result<(), String> {
    let origin = origin.trim();
    let origin = if origin.is_empty() { "null" } else { origin };
    let allow = single_header(headers, "access-control-allow-origin")?
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "missing Access-Control-Allow-Origin header".to_string())?;
    let credentials_include = credentials == CredentialsMode::Include;
    if allow == "*" {
        if credentials_include {
            return Err(
                "Access-Control-Allow-Origin '*' is not allowed for credentialed requests"
                    .to_string(),
            );
        }
    } else if !allow.eq_ignore_ascii_case(origin) {
        return Err(format!(
            "Access-Control-Allow-Origin {allow:?} does not match origin {origin:?}"
        ));
    }
    if credentials_include {
        let allow_credentials = single_header(headers, "access-control-allow-credentials")?
            .map(str::trim)
            .is_some_and(|value| value.eq_ignore_ascii_case("true"));
        if !allow_credentials {
            return Err(
                "Access-Control-Allow-Credentials must be 'true' for credentialed requests"
                    .to_string(),
            );
        }
    }
    Ok(())
}

/// Validate a preflight response and return its cache lifetime in seconds
/// (0 when the response must not be cached).
pub(crate) fn validate_preflight_response(
    headers: &[(String, String)],
    origin: &str,
    method: HttpMethod,
    requested_headers: &[String],
    credentials: CredentialsMode,
) -> Result<u64, String> {
    check_cors_response(headers, origin, credentials)?;
    let wildcard_allowed = credentials != CredentialsMode::Include;

    // CORS-safelisted methods (GET/HEAD/POST) do not need to appear in
    // Access-Control-Allow-Methods even when a header/content-type triggers
    // the preflight.
    if !method.is_simple_cors() {
        let allow_methods =
            header_joined(headers, "access-control-allow-methods").unwrap_or_default();
        let method_allowed = allow_methods.split(',').map(str::trim).any(|candidate| {
            (wildcard_allowed && candidate == "*")
                || candidate.eq_ignore_ascii_case(method.as_str())
        });
        if !method_allowed {
            return Err(format!(
                "method {} is not allowed by Access-Control-Allow-Methods",
                method.as_str()
            ));
        }
    }

    if !requested_headers.is_empty() {
        let allow_headers =
            header_joined(headers, "access-control-allow-headers").unwrap_or_default();
        let allowed: Vec<String> = allow_headers
            .split(',')
            .map(|name| name.trim().to_ascii_lowercase())
            .filter(|name| !name.is_empty())
            .collect();
        let wildcard = wildcard_allowed && allowed.iter().any(|name| name == "*");
        if !wildcard {
            for header in requested_headers {
                let want = header.trim().to_ascii_lowercase();
                if !allowed.iter().any(|name| name == &want) {
                    return Err(format!(
                        "request header {want:?} is not allowed by Access-Control-Allow-Headers"
                    ));
                }
            }
        }
    }

    let max_age = match single_header(headers, "access-control-max-age")? {
        Some(value) => value
            .trim()
            .parse::<u64>()
            .unwrap_or(0)
            .min(MAX_PREFLIGHT_AGE_SECS),
        None => DEFAULT_PREFLIGHT_AGE_SECS,
    };
    Ok(max_age)
}

/// CORS preflight request headers (`Origin`, `Access-Control-Request-Method`
/// and optional `Access-Control-Request-Headers`).
pub(crate) fn preflight_request_headers(
    origin: &str,
    method: HttpMethod,
    requested_headers: &[String],
) -> Vec<(String, String)> {
    let origin = origin.trim();
    let origin = if origin.is_empty() { "null" } else { origin };
    let mut headers = vec![
        ("origin".to_string(), origin.to_string()),
        (
            "access-control-request-method".to_string(),
            method.as_str().to_string(),
        ),
    ];
    if !requested_headers.is_empty() {
        headers.push((
            "access-control-request-headers".to_string(),
            requested_headers.join(", "),
        ));
    }
    headers
}

const SAFELISTED_RESPONSE_HEADERS: &[&str] = &[
    "cache-control",
    "content-language",
    "content-length",
    "content-type",
    "expires",
    "last-modified",
    "pragma",
];

fn is_forbidden_response_header(lower: &str) -> bool {
    matches!(lower, "set-cookie" | "set-cookie2")
}

/// Keep only CORS-safelisted and exposed response headers (never `Set-Cookie`).
pub(crate) fn filter_cors_response_headers(
    headers: &[(String, String)],
    credentials: CredentialsMode,
) -> Vec<(String, String)> {
    let exposed: Vec<String> = header_joined(headers, "access-control-expose-headers")
        .unwrap_or_default()
        .split(',')
        .map(|name| name.trim().to_ascii_lowercase())
        .filter(|name| !name.is_empty())
        .collect();
    let wildcard =
        credentials != CredentialsMode::Include && exposed.iter().any(|name| name == "*");
    headers
        .iter()
        .filter_map(|(name, value)| {
            let lower = name.trim().to_ascii_lowercase();
            if is_forbidden_response_header(&lower) {
                return None;
            }
            if wildcard
                || SAFELISTED_RESPONSE_HEADERS.contains(&lower.as_str())
                || exposed.iter().any(|exposed_name| exposed_name == &lower)
            {
                Some((name.clone(), value.clone()))
            } else {
                None
            }
        })
        .collect()
}

/// Remove forbidden response headers while keeping all other headers.
pub(crate) fn strip_forbidden_response_headers(
    headers: &[(String, String)],
) -> Vec<(String, String)> {
    headers
        .iter()
        .filter(|(name, _)| !is_forbidden_response_header(&name.trim().to_ascii_lowercase()))
        .cloned()
        .collect()
}

/// Validate a redirect response for CORS and same-origin mode restrictions.
pub(crate) fn check_redirect_cors(
    headers: &[(String, String)],
    req: &FetchRequest,
    current_url: &Url,
    next_url: &Url,
) -> Result<(), NetError> {
    let Some(cors) = &req.cors else {
        return Ok(());
    };
    match cors.mode {
        CorsMode::NoCors => Ok(()),
        CorsMode::SameOrigin => {
            if cors.is_same_origin(next_url) {
                Ok(())
            } else {
                Err(NetError::Cors(format!(
                    "blocked by CORS policy: cross-origin redirect to {next_url} in same-origin mode"
                )))
            }
        }
        CorsMode::Cors => {
            // A same-origin redirect response is a basic response and does not
            // need CORS headers; a cross-origin redirect response does. The
            // next hop's final response is validated separately by
            // `apply_cors_response`.
            if cors.is_same_origin(current_url) {
                return Ok(());
            }
            let effective = effective_credentials(req, current_url);
            check_cors_response(headers, cors.serialized_origin(), effective).map_err(|message| {
                NetError::Cors(format!(
                    "blocked by CORS policy: redirect response: {message}"
                ))
            })
        }
    }
}

/// Apply final CORS validation and header filtering to a buffered response.
pub(crate) fn apply_cors_response(
    req: &FetchRequest,
    response: &mut ResourceResponse,
) -> Result<(), NetError> {
    let Some(cors) = &req.cors else {
        return Ok(());
    };
    let same_origin = cors.is_same_origin(&response.url);
    match cors.mode {
        CorsMode::SameOrigin => {
            if !same_origin {
                return Err(NetError::Cors(format!(
                    "blocked by CORS policy: {} is not same-origin",
                    response.url
                )));
            }
            response.headers = strip_forbidden_response_headers(&response.headers);
        }
        CorsMode::NoCors => {
            if same_origin {
                response.headers = strip_forbidden_response_headers(&response.headers);
            } else {
                // Cross-origin `no-cors` responses are opaque.
                response.status = 0;
                response.headers.clear();
                response.content_type = None;
                response.charset = None;
                response.body.clear();
                return Ok(());
            }
        }
        CorsMode::Cors => {
            if same_origin {
                response.headers = strip_forbidden_response_headers(&response.headers);
            } else {
                let effective = effective_credentials(req, &response.url);
                check_cors_response(&response.headers, cors.serialized_origin(), effective)
                    .map_err(|message| {
                        NetError::Cors(format!("blocked by CORS policy: {message}"))
                    })?;
                response.headers = filter_cors_response_headers(&response.headers, effective);
            }
        }
    }
    response.apply_content_type();
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn header(name: &str, value: &str) -> (String, String) {
        (name.to_string(), value.to_string())
    }

    #[test]
    fn simple_request_detection() {
        assert!(is_simple_request(HttpMethod::Get, &[]));
        assert!(is_simple_request(HttpMethod::Head, &[]));
        assert!(is_simple_request(
            HttpMethod::Post,
            &[header("content-type", "text/plain; charset=utf-8")]
        ));
        assert!(is_simple_request(
            HttpMethod::Post,
            &[header("content-type", "application/x-www-form-urlencoded")]
        ));
        assert!(is_simple_request(
            HttpMethod::Get,
            &[
                header("accept-language", "en"),
                header("range", "bytes=0-10")
            ]
        ));
        assert!(!is_simple_request(HttpMethod::Put, &[]));
        assert!(!is_simple_request(HttpMethod::Delete, &[]));
        assert!(!is_simple_request(
            HttpMethod::Post,
            &[header("content-type", "application/json")]
        ));
        assert!(!is_simple_request(
            HttpMethod::Get,
            &[header("x-token", "abc")]
        ));
        assert!(!is_simple_request(
            HttpMethod::Get,
            &[header("authorization", "Bearer x")]
        ));
        assert!(!is_simple_request(
            HttpMethod::Get,
            &[header("range", "bytes=0-10, 20-30")]
        ));
    }

    #[test]
    fn non_simple_header_names_are_sorted_and_deduped() {
        let headers = vec![
            header("X-Token", "a"),
            header("content-type", "application/json"),
            header("Accept", "*/*"),
            header("x-token", "b"),
            header("Cookie", "a=1"),
            header("Origin", "https://app.example"),
        ];
        assert_eq!(
            non_simple_request_headers(&headers),
            vec!["content-type".to_string(), "x-token".to_string()]
        );
    }

    #[test]
    fn cors_response_validation_and_credentials() {
        let headers = vec![header("access-control-allow-origin", "*")];
        assert!(
            check_cors_response(&headers, "https://app.example", CredentialsMode::Omit).is_ok()
        );
        assert!(
            check_cors_response(&headers, "https://app.example", CredentialsMode::SameOrigin)
                .is_ok()
        );
        assert!(
            check_cors_response(&headers, "https://app.example", CredentialsMode::Include).is_err()
        );

        let exact = vec![
            header("access-control-allow-origin", "https://app.example"),
            header("access-control-allow-credentials", "true"),
        ];
        assert!(
            check_cors_response(&exact, "https://app.example", CredentialsMode::Include).is_ok()
        );
        // Opaque origins serialize as "null".
        let null_request = CorsRequest::new(CorsMode::Cors, CredentialsMode::Omit, "");
        assert_eq!(null_request.serialized_origin(), "null");
        assert!(!null_request.is_same_origin(&Url::parse("https://app.example/").unwrap()));
        let null_acao = vec![header("access-control-allow-origin", "null")];
        assert!(
            check_cors_response(
                &null_acao,
                null_request.serialized_origin(),
                CredentialsMode::Omit
            )
            .is_ok()
        );

        let missing_acac = vec![header("access-control-allow-origin", "https://app.example")];
        assert!(
            check_cors_response(
                &missing_acac,
                "https://app.example",
                CredentialsMode::Include
            )
            .is_err()
        );
        let wrong_origin = vec![header(
            "access-control-allow-origin",
            "https://other.example",
        )];
        assert!(
            check_cors_response(&wrong_origin, "https://app.example", CredentialsMode::Omit)
                .is_err()
        );
        let missing = vec![header("content-type", "text/plain")];
        assert!(
            check_cors_response(&missing, "https://app.example", CredentialsMode::Omit).is_err()
        );
    }

    #[test]
    fn preflight_validation() {
        let headers = vec![
            header("access-control-allow-origin", "https://app.example"),
            header("access-control-allow-methods", "GET, PUT"),
            header("access-control-allow-headers", "Content-Type, X-Token"),
            header("access-control-max-age", "120"),
        ];
        let requested = vec!["content-type".to_string(), "x-token".to_string()];
        // A safelisted POST does not require Access-Control-Allow-Methods.
        let header_only = vec![
            header("access-control-allow-origin", "https://app.example"),
            header("access-control-allow-headers", "content-type"),
        ];
        assert!(
            validate_preflight_response(
                &header_only,
                "https://app.example",
                HttpMethod::Post,
                &["content-type".to_string()],
                CredentialsMode::SameOrigin,
            )
            .is_ok()
        );
        assert_eq!(
            validate_preflight_response(
                &headers,
                "https://app.example",
                HttpMethod::Put,
                &requested,
                CredentialsMode::SameOrigin,
            )
            .unwrap(),
            120
        );
        assert!(
            validate_preflight_response(
                &headers,
                "https://app.example",
                HttpMethod::Delete,
                &requested,
                CredentialsMode::SameOrigin,
            )
            .is_err()
        );
        assert!(
            validate_preflight_response(
                &headers,
                "https://app.example",
                HttpMethod::Put,
                &[header("x-extra", "1").0],
                CredentialsMode::SameOrigin,
            )
            .is_err()
        );

        // Wildcards are only accepted without credentials.
        let wildcard = vec![
            header("access-control-allow-origin", "*"),
            header("access-control-allow-methods", "*"),
            header("access-control-allow-headers", "*"),
        ];
        assert!(
            validate_preflight_response(
                &wildcard,
                "https://app.example",
                HttpMethod::Put,
                &requested,
                CredentialsMode::Omit,
            )
            .is_ok()
        );
        assert!(
            validate_preflight_response(
                &wildcard,
                "https://app.example",
                HttpMethod::Put,
                &requested,
                CredentialsMode::Include,
            )
            .is_err()
        );
    }

    #[test]
    fn response_header_filtering_exposes_safelisted_and_listed_only() {
        let headers = vec![
            header("content-type", "application/json"),
            header("cache-control", "no-cache"),
            header("x-custom", "yes"),
            header("x-hidden", "no"),
            header("access-control-expose-headers", "X-Custom"),
            header("set-cookie", "sid=1"),
        ];
        let filtered = filter_cors_response_headers(&headers, CredentialsMode::SameOrigin);
        assert!(filtered.iter().any(|(name, _)| name == "content-type"));
        assert!(filtered.iter().any(|(name, _)| name == "cache-control"));
        assert!(filtered.iter().any(|(name, _)| name == "x-custom"));
        assert!(!filtered.iter().any(|(name, _)| name == "x-hidden"));
        assert!(!filtered.iter().any(|(name, _)| name == "set-cookie"));

        let mut wildcard = headers.clone();
        wildcard[4] = header("access-control-expose-headers", "*");
        let filtered = filter_cors_response_headers(&wildcard, CredentialsMode::Omit);
        assert!(filtered.iter().any(|(name, _)| name == "x-hidden"));
        assert!(!filtered.iter().any(|(name, _)| name == "set-cookie"));
        let filtered = filter_cors_response_headers(&wildcard, CredentialsMode::Include);
        assert!(!filtered.iter().any(|(name, _)| name == "x-hidden"));
    }
}
