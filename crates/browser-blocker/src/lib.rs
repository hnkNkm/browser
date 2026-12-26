#![forbid(unsafe_code)]
//! Ad and tracker blocker: filter parsing, fast URL matcher, cosmetic rules,
//! binary index cache and per-host allowlist.
//!
//! Supported filter subset (docs/04 §2):
//! - `||domain^` domain anchors (host and subdomains), `|prefix`, `suffix|`, `*` wildcards
//!   and `^` separators.
//! - `@@` exception rules (always override block rules).
//! - `$third-party`, `$~third-party`, resource type options and negations,
//!   `$domain=a.com|~b.com`, `$match-case`, `$important`.
//! - Cosmetic `##selector`, `domain##selector`, `domain,~ex##selector`, `#@#` exceptions.
//! - Comments (`!`), `[Adblock Plus 2.0]` headers and blank lines are ignored.

mod engine;
mod index;
mod options;
mod parser;
mod pattern;

#[cfg(test)]
mod tests;

pub use engine::{BlockDecision, BlockerEngine, ContentBlocker, RequestContext, RuleId};
pub use index::{INDEX_MAGIC, INDEX_VERSION};
pub use options::{normalize_host, registrable_domain};
pub use parser::{MAX_RULES, ParsedRules, parse_rules};

/// Self-written minimal MIT ruleset bundled as an offline fallback.
///
/// Not derived from EasyList / EasyPrivacy (licence separation, docs/04 §2.3).
pub const BUILTIN_RULES: &str = include_str!("../assets/builtin_rules.txt");

/// Errors produced while parsing, compiling or loading blocker data.
#[derive(Debug, thiserror::Error)]
pub enum BlockerError {
    /// File I/O failure while reading/writing an index cache.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// Invalid or corrupt binary index format.
    #[error("invalid blocker index: {0}")]
    Format(String),
    /// Filter text parse error.
    #[error("parse error: {0}")]
    Parse(String),
    /// The compiled rule count would exceed [`MAX_RULES`].
    #[error("rule limit exceeded (maximum {max} rules)")]
    RuleCapExceeded { max: usize },
}
