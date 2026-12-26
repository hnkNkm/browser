//! Text filter list parser for the supported ABP/uBlock subset.

use crate::options::{RuleOptions, parse_options};
use crate::pattern::{Anchor, CompiledPattern, host_only_domain_text, split_anchors};

/// Maximum number of rules accepted from a filter list / engine.
pub const MAX_RULES: usize = 500_000;

/// A compiled network filter rule.
#[derive(Debug, Clone)]
pub(crate) struct CompiledRule {
    pub(crate) pattern: CompiledPattern,
    pub(crate) options: RuleOptions,
    /// Token index key chosen during index construction; 0 = untokenized.
    pub(crate) token: u32,
}

/// A compiled cosmetic hide rule (`##` / `#@#`). Stored once and referenced by
/// the generic and per-domain indices.
#[derive(Debug, Clone)]
pub(crate) struct CosmeticRule {
    pub(crate) selector: String,
    /// Positive domain includes; empty means generic.
    pub(crate) include: Vec<String>,
    /// Negative domains (`~example.com`).
    pub(crate) exclude: Vec<String>,
}

/// Result of parsing one valid filter line.
#[derive(Debug, Clone)]
pub(crate) enum ParsedLine {
    Network { exception: bool, rule: CompiledRule },
    Cosmetic { exception: bool, rule: CosmeticRule },
}

/// Parsed rule lists produced by [`crate::parse_rules`].
///
/// Each list contains trimmed source lines (without comments or headers).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedRules {
    /// Generic URL block rules (no `||` host anchor).
    pub generic: Vec<String>,
    /// Host-anchored (`||`) block rules, including pure `||domain^` rules.
    pub domain: Vec<String>,
    /// Network exception (`@@`) rules (generic and host-anchored).
    pub exceptions: Vec<String>,
    /// Element hiding rules (`##selector`).
    pub cosmetic: Vec<String>,
    /// Element hiding exceptions (`#@#selector`).
    pub cosmetic_exceptions: Vec<String>,
    /// Lines skipped because of syntax errors, unsupported options, or the rule cap.
    pub skipped: usize,
}

impl ParsedRules {
    /// Total number of parsed (non-skipped) rules across all categories.
    pub fn len(&self) -> usize {
        self.generic.len()
            + self.domain.len()
            + self.exceptions.len()
            + self.cosmetic.len()
            + self.cosmetic_exceptions.len()
    }

    /// Whether no rules were parsed.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

fn is_ignored_line(trimmed: &str) -> bool {
    trimmed.is_empty()
        || trimmed.starts_with('!')
        || (trimmed.starts_with('[') && trimmed.ends_with(']'))
}

/// Validate a cosmetic selector before accepting it into the engine.
pub(crate) fn is_safe_selector(selector: &str) -> bool {
    let trimmed = selector.trim();
    if trimmed.is_empty() || trimmed.starts_with('@') {
        return false;
    }
    !trimmed
        .chars()
        .any(|c| c.is_control() || matches!(c, '{' | '}' | ';' | '<'))
}

fn parse_cosmetic_domains(part: &str) -> Option<Vec<&str>> {
    if part.is_empty() {
        return Some(Vec::new());
    }
    let mut domains = Vec::new();
    for item in part.split(',') {
        let item = item.trim();
        if item.is_empty() {
            return None;
        }
        domains.push(item);
    }
    Some(domains)
}

fn build_cosmetic_rule(part: &str, selector: &str) -> Option<CosmeticRule> {
    let selector = selector.trim();
    if !is_safe_selector(selector) {
        return None;
    }
    let domains = parse_cosmetic_domains(part.trim())?;
    let mut include = Vec::new();
    let mut exclude = Vec::new();
    for raw_domain in domains {
        let (is_exclude, domain) = match raw_domain.strip_prefix('~') {
            Some(rest) => (true, rest),
            None => (false, raw_domain),
        };
        let domain = crate::options::normalize_host(domain);
        if domain.is_empty() || domain.contains('/') || domain.contains('*') || domain.contains(' ')
        {
            return None;
        }
        if is_exclude {
            exclude.push(domain);
        } else {
            include.push(domain);
        }
    }
    Some(CosmeticRule {
        selector: selector.to_string(),
        include,
        exclude,
    })
}

const COSMETIC_MARKERS: &[&str] = &["#@?#", "#@$#", "#@%#", "#?#", "#$#", "#%#", "##", "#@#"];

fn parse_cosmetic_line(line: &str) -> Option<Option<ParsedLine>> {
    let mut best: Option<(usize, &str)> = None;
    for marker in COSMETIC_MARKERS {
        if let Some(pos) = line.find(marker) {
            match best {
                Some((best_pos, best_marker))
                    if best_pos < pos || (best_pos == pos && best_marker.len() >= marker.len()) => {
                }
                _ => best = Some((pos, marker)),
            }
        }
    }
    let (pos, marker) = best?;
    // Unsupported procedural/extended cosmetic syntax is skipped.
    if marker != "##" && marker != "#@#" {
        return Some(None);
    }
    let exception = marker == "#@#";
    let domain_part = &line[..pos];
    let selector = &line[pos + marker.len()..];
    let Some(rule) = build_cosmetic_rule(domain_part, selector) else {
        return Some(None);
    };
    Some(Some(ParsedLine::Cosmetic { exception, rule }))
}

fn parse_network_line(line: &str) -> Option<Option<ParsedLine>> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }

    let (exception, body) = match trimmed.strip_prefix("@@") {
        Some(rest) => (true, rest),
        None => (false, trimmed),
    };

    let (pattern_raw, options_raw) = match body.find('$') {
        Some(pos) => (&body[..pos], Some(&body[pos + 1..])),
        None => (body, None),
    };
    let pattern_raw = pattern_raw.trim();
    if pattern_raw.is_empty() || pattern_raw.chars().any(char::is_whitespace) {
        return Some(None);
    }

    let options = match options_raw {
        Some(raw) => match parse_options(raw) {
            Some(opts) => opts,
            None => return Some(None),
        },
        None => RuleOptions::default(),
    };

    let (anchor, end_anchored, stripped) = split_anchors(pattern_raw);
    if stripped.is_empty() || stripped.chars().any(char::is_whitespace) {
        return Some(None);
    }

    let lower = stripped.to_ascii_lowercase();
    let match_case = options.match_case;
    let mut host_only = false;
    let text: String = if anchor == Anchor::Domain && !end_anchored {
        match host_only_domain_text(&lower) {
            Some(domain) => {
                host_only = true;
                // Host-only rules always match lowercase hosts.
                format!("{domain}^")
            }
            None => {
                if match_case {
                    stripped.to_string()
                } else {
                    lower
                }
            }
        }
    } else if match_case {
        stripped.to_string()
    } else {
        lower
    };

    let rule = CompiledRule {
        pattern: CompiledPattern {
            text: text.into_boxed_str(),
            anchor,
            match_case,
            end_anchored,
            host_only,
        },
        options,
        token: 0,
    };
    Some(Some(ParsedLine::Network { exception, rule }))
}

/// Parse a single filter line.
///
/// `Ok(None)` means the line is a comment/header/blank line and is ignored.
/// `Err(())` means the line is invalid or unsupported and should be skipped.
fn parse_line(line: &str) -> Result<Option<ParsedLine>, ()> {
    let line = line.trim();
    if is_ignored_line(line) {
        return Ok(None);
    }
    if COSMETIC_MARKERS.iter().any(|marker| line.contains(marker)) {
        match parse_cosmetic_line(line) {
            Some(Some(parsed)) => return Ok(Some(parsed)),
            Some(None) => return Err(()),
            None => {}
        }
    }
    match parse_network_line(line) {
        Some(Some(parsed)) => Ok(Some(parsed)),
        Some(None) => Err(()),
        None => Ok(None),
    }
}

/// Parse filter text into compiled engine pieces, enforcing `max_rules`.
///
/// Returns `Err(())` if more than `max_rules` valid rules are present.
pub(crate) fn parse_compiled(text: &str, max_rules: usize) -> Result<(Vec<ParsedLine>, usize), ()> {
    let mut parsed = Vec::new();
    let mut skipped = 0usize;
    for line in text.lines() {
        match parse_line(line) {
            Ok(None) => {}
            Ok(Some(item)) => {
                if parsed.len() >= max_rules {
                    return Err(());
                }
                parsed.push(item);
            }
            Err(()) => skipped += 1,
        }
    }
    Ok((parsed, skipped))
}

/// Parse filter text into categorized rule lists without compiling an engine.
///
/// Comments, headers, blank lines and invalid lines are skipped gracefully.
/// Parsing stops adding rules after [`MAX_RULES`] accepted rules.
pub fn parse_rules(text: &str) -> ParsedRules {
    let mut result = ParsedRules::default();
    for line in text.lines() {
        let trimmed = line.trim();
        if is_ignored_line(trimmed) {
            continue;
        }
        match parse_line(trimmed) {
            Ok(None) => {}
            Ok(Some(item)) => {
                if result.len() >= MAX_RULES {
                    result.skipped += 1;
                    continue;
                }
                match item {
                    ParsedLine::Network {
                        exception: true, ..
                    } => {
                        result.exceptions.push(trimmed.to_string());
                    }
                    ParsedLine::Network {
                        exception: false,
                        rule,
                    } => {
                        if rule.pattern.anchor == Anchor::Domain {
                            result.domain.push(trimmed.to_string());
                        } else {
                            result.generic.push(trimmed.to_string());
                        }
                    }
                    ParsedLine::Cosmetic {
                        exception: false, ..
                    } => result.cosmetic.push(trimmed.to_string()),
                    ParsedLine::Cosmetic {
                        exception: true, ..
                    } => result.cosmetic_exceptions.push(trimmed.to_string()),
                }
            }
            Err(()) => result.skipped += 1,
        }
    }
    result
}
