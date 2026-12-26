//! Anchor parsing, wildcard/separator matching and token extraction.

use smallvec::SmallVec;

/// Leading/trailing anchor style of a URL filter pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Anchor {
    /// Unanchored substring match against the full URL.
    None = 0,
    /// `||` domain anchor: match the host or one of its subdomains.
    Domain = 1,
    /// `|` start anchor: match at the beginning of the full URL.
    Start = 2,
}

impl Anchor {
    pub(crate) fn from_u8(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::None),
            1 => Some(Self::Domain),
            2 => Some(Self::Start),
            _ => None,
        }
    }
}

/// A parsed URL pattern (anchors stripped, text normalized for matching).
#[derive(Debug, Clone)]
pub(crate) struct CompiledPattern {
    /// Pattern text without anchors. Lowercased unless `match_case`.
    pub(crate) text: Box<str>,
    pub(crate) anchor: Anchor,
    pub(crate) match_case: bool,
    pub(crate) end_anchored: bool,
    /// True for pure host rules such as `||doubleclick.net^`.
    pub(crate) host_only: bool,
}

impl CompiledPattern {
    /// Domain text for a host-only rule (without the trailing `^`).
    pub(crate) fn host_only_domain(&self) -> Option<&str> {
        if !self.host_only {
            return None;
        }
        self.text.strip_suffix('^').filter(|d| !d.is_empty())
    }
}

/// Split a raw pattern into anchors and pattern text.
pub(crate) fn split_anchors(raw: &str) -> (Anchor, bool, &str) {
    let mut rest = raw;
    let mut anchor = Anchor::None;
    let mut end_anchored = false;

    if let Some(stripped) = rest.strip_prefix("||") {
        anchor = Anchor::Domain;
        rest = stripped;
    } else if let Some(stripped) = rest.strip_prefix('|') {
        anchor = Anchor::Start;
        rest = stripped;
    }

    if let Some(stripped) = rest.strip_suffix('|') {
        end_anchored = true;
        rest = stripped;
    }

    (anchor, end_anchored, rest)
}

/// Returns the domain text if `text` is a bare `domain^` host-only pattern.
pub(crate) fn host_only_domain_text(text: &str) -> Option<&str> {
    let domain = text.strip_suffix('^')?;
    if domain.is_empty() || domain.len() > 253 {
        return None;
    }
    if domain.starts_with('.') || domain.ends_with('.') {
        return None;
    }
    let valid = domain
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'));
    if valid { Some(domain) } else { None }
}

/// A separator matches any non-alphanumeric character except `_`, `-`, `.`, `%`.
#[inline]
pub(crate) fn is_separator(byte: u8) -> bool {
    if byte.is_ascii() {
        !(byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b'%'))
    } else {
        false
    }
}

/// Glob match of `pattern` starting at `start` in `subject`.
///
/// `*` matches any sequence, `^` matches one separator or end-of-string.
/// Byte-oriented matching: filter patterns are ASCII and URLs are normalized.
pub(crate) fn match_glob(pattern: &[u8], subject: &[u8], start: usize, end_anchored: bool) -> bool {
    let mut pi = 0usize;
    let mut si = start.min(subject.len());
    let mut star: Option<usize> = None;
    let mut star_si = 0usize;

    loop {
        if pi == pattern.len() {
            if end_anchored && si != subject.len() {
                if let Some(sp) = star {
                    if star_si < subject.len() {
                        star_si += 1;
                        si = star_si;
                        pi = sp + 1;
                        continue;
                    }
                }
                return false;
            }
            return true;
        }

        match pattern[pi] {
            b'*' => {
                star = Some(pi);
                star_si = si;
                pi += 1;
            }
            b'^' => {
                if si == subject.len() {
                    // A separator also matches end-of-string (zero width).
                    pi += 1;
                } else if is_separator(subject[si]) {
                    si += 1;
                    pi += 1;
                } else if let Some(sp) = star {
                    if star_si < subject.len() {
                        star_si += 1;
                        si = star_si;
                        pi = sp + 1;
                    } else {
                        return false;
                    }
                } else {
                    return false;
                }
            }
            byte => {
                if si < subject.len() && subject[si] == byte {
                    si += 1;
                    pi += 1;
                } else if let Some(sp) = star {
                    if star_si < subject.len() {
                        star_si += 1;
                        si = star_si;
                        pi = sp + 1;
                    } else {
                        return false;
                    }
                } else {
                    return false;
                }
            }
        }
    }
}

/// Whether the pattern can match starting at some boundary of a domain-anchored subject.
pub(crate) fn match_domain_anchored(
    pattern: &[u8],
    host_and_rest: &[u8],
    end_anchored: bool,
) -> bool {
    if match_glob(pattern, host_and_rest, 0, end_anchored) {
        return true;
    }
    // Host ends at the first port/slash/query/fragment delimiter.
    let host_end = host_and_rest
        .iter()
        .position(|&b| matches!(b, b':' | b'/' | b'?' | b'#'))
        .unwrap_or(host_and_rest.len());
    for pos in 1..host_end {
        if host_and_rest[pos - 1] == b'.' && match_glob(pattern, host_and_rest, pos, end_anchored) {
            return true;
        }
    }
    false
}

/// Find `needle` in `haystack`.
#[inline]
fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    if needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Unanchored substring match: try the literal prefix at every occurrence.
pub(crate) fn match_unanchored(pattern: &[u8], subject: &[u8], end_anchored: bool) -> bool {
    // Strip redundant leading wildcards.
    let mut start_index = 0usize;
    while start_index < pattern.len() && pattern[start_index] == b'*' {
        start_index += 1;
    }
    let pattern = &pattern[start_index..];
    if pattern.is_empty() {
        return true;
    }

    let literal_end = pattern
        .iter()
        .position(|&b| b == b'*' || b == b'^')
        .unwrap_or(pattern.len());
    let prefix = &pattern[..literal_end];

    if prefix.is_empty() {
        for pos in 0..=subject.len() {
            if match_glob(pattern, subject, pos, end_anchored) {
                return true;
            }
        }
        return false;
    }

    let mut search_from = 0usize;
    while search_from <= subject.len() {
        let Some(rel) = find_bytes(&subject[search_from..], prefix) else {
            return false;
        };
        let pos = search_from + rel;
        if match_glob(pattern, subject, pos, end_anchored) {
            return true;
        }
        search_from = pos + 1;
    }
    false
}

/// Match a compiled pattern against the request subjects.
pub(crate) fn match_pattern(
    pattern: &CompiledPattern,
    full_url: &[u8],
    host_and_rest: &[u8],
) -> bool {
    let pat = pattern.text.as_bytes();
    match pattern.anchor {
        Anchor::None => match_unanchored(pat, full_url, pattern.end_anchored),
        Anchor::Start => match_glob(pat, full_url, 0, pattern.end_anchored),
        Anchor::Domain => match_domain_anchored(pat, host_and_rest, pattern.end_anchored),
    }
}

/// FNV-1a 32-bit hash used for token index keys (never returns 0).
#[inline]
pub(crate) fn token_hash(bytes: &[u8]) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for &b in bytes {
        hash ^= u32::from(b);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    if hash == 0 { 1 } else { hash }
}

/// Extract alphanumeric tokens of length >= 3 from ASCII text.
pub(crate) fn for_each_token(text: &str, mut f: impl FnMut(&[u8], u32)) {
    let bytes = text.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i <= bytes.len() {
        if i == bytes.len() || !bytes[i].is_ascii_alphanumeric() {
            if i - start >= 3 {
                let slice = &bytes[start..i];
                f(slice, token_hash(slice));
            }
            start = i + 1;
        }
        i += 1;
    }
}

/// Tokens of a lowercase URL used to probe the inverted index.
pub(crate) fn url_token_hashes(lower_url: &str) -> SmallVec<[u32; 16]> {
    let mut tokens = SmallVec::new();
    for_each_token(lower_url, |_, hash| tokens.push(hash));
    tokens
}

/// Tokens of a rule pattern (used during index construction).
pub(crate) fn pattern_token_hashes(pattern: &str) -> SmallVec<[u32; 8]> {
    let mut tokens = SmallVec::new();
    // Patterns are already lowercased for matching unless match-case; hash the
    // ASCII-lowercased form so token probing is always case-insensitive.
    if pattern.bytes().any(|b| b.is_ascii_uppercase()) {
        let buffer = pattern.to_ascii_lowercase();
        for_each_token(&buffer, |_, hash| tokens.push(hash));
    } else {
        for_each_token(pattern, |_, hash| tokens.push(hash));
    }
    tokens
}
