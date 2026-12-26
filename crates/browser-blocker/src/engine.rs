//! Compiled blocker engine: indexes, request evaluation, cosmetics, allowlist.

use std::ops::Range;

use browser_common::{MemoryUsage, ResourceType, Url};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use crate::options::{
    DomainList, host_matches_domain, is_third_party, normalize_host, resource_type_bit,
};
use crate::parser::{CompiledRule, CosmeticRule, ParsedLine, is_safe_selector, parse_compiled};
use crate::pattern::{match_pattern, pattern_token_hashes, url_token_hashes};

/// A network rule identifier (index into the block rule table).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RuleId(pub u32);

/// Outcome of evaluating a request against the blocker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockDecision {
    Allow,
    Block { rule_id: RuleId },
}

/// Request information supplied to the blocker before network I/O.
#[derive(Debug, Clone, Copy)]
pub struct RequestContext<'a> {
    pub url: &'a Url,
    /// URL of the document that initiated the request.
    pub source_url: &'a Url,
    pub resource_type: ResourceType,
}

/// Blocker interface consumed by the network layer.
pub trait ContentBlocker: Send + Sync {
    fn check_request(&self, ctx: &RequestContext<'_>) -> BlockDecision;
    fn cosmetic_selectors_for(&self, host: &str) -> Vec<&str>;
    fn set_host_allowlisted(&mut self, host: &str, allow: bool);
}

/// Host suffix index: maps a domain to rules matching that domain or subdomains.
#[derive(Debug, Clone, Default)]
pub(crate) struct DomainSuffixTrie {
    map: FxHashMap<Box<str>, SmallVec<[RuleId; 4]>>,
}

impl DomainSuffixTrie {
    pub(crate) fn insert(&mut self, domain: &str, id: RuleId) {
        match self.map.get_mut(domain) {
            Some(ids) => ids.push(id),
            None => {
                let mut ids = SmallVec::new();
                ids.push(id);
                self.map.insert(domain.into(), ids);
            }
        }
    }

    pub(crate) fn candidates(&self, host: &str, out: &mut SmallVec<[RuleId; 64]>) {
        if self.map.is_empty() || host.is_empty() {
            return;
        }
        let mut suffix = host;
        loop {
            if let Some(ids) = self.map.get(suffix) {
                out.extend_from_slice(ids);
            }
            match suffix.find('.') {
                Some(pos) => suffix = &suffix[pos + 1..],
                None => break,
            }
        }
    }
}

/// One side of the matcher: block rules or exception rules.
#[derive(Debug, Clone, Default)]
pub(crate) struct RuleBucket {
    pub(crate) rules: Vec<CompiledRule>,
    pub(crate) domain: DomainSuffixTrie,
    pub(crate) tokens: FxHashMap<u32, SmallVec<[RuleId; 4]>>,
    pub(crate) untokenized: Vec<RuleId>,
}

impl RuleBucket {
    /// Rebuild domain/token indexes using the `token` fields already stored on
    /// each rule (used when loading a binary index).
    pub(crate) fn rebuild_indexes_from_tokens(&mut self) {
        self.domain.map.clear();
        self.tokens.clear();
        self.untokenized.clear();
        for (index, rule) in self.rules.iter().enumerate() {
            let id = RuleId(index as u32);
            if rule.pattern.host_only {
                match rule.pattern.host_only_domain() {
                    Some(domain) => self.domain.insert(domain, id),
                    None => self.untokenized.push(id),
                }
            } else if rule.token != 0 {
                match self.tokens.get_mut(&rule.token) {
                    Some(ids) => ids.push(id),
                    None => {
                        let mut ids = SmallVec::new();
                        ids.push(id);
                        self.tokens.insert(rule.token, ids);
                    }
                }
            } else {
                self.untokenized.push(id);
            }
        }
    }

    fn rebuild_indexes(&mut self) {
        self.domain.map.clear();
        self.tokens.clear();
        self.untokenized.clear();

        // Pass 1: document frequency of tokens across rules.
        let mut frequencies: FxHashMap<u32, u32> = FxHashMap::default();
        for rule in &self.rules {
            if rule.pattern.host_only {
                continue;
            }
            let mut hashes = pattern_token_hashes(&rule.pattern.text);
            hashes.sort_unstable();
            hashes.dedup();
            for hash in hashes {
                *frequencies.entry(hash).or_insert(0) += 1;
            }
        }

        // Pass 2: pick the rarest token per rule and populate the buckets.
        let mut chosen = Vec::with_capacity(self.rules.len());
        for rule in &self.rules {
            if rule.pattern.host_only {
                chosen.push(0);
                continue;
            }
            let mut best: Option<(u32, u32)> = None;
            for hash in pattern_token_hashes(&rule.pattern.text) {
                let freq = frequencies.get(&hash).copied().unwrap_or(u32::MAX);
                match best {
                    Some((_, best_freq)) if best_freq <= freq => {}
                    _ => best = Some((hash, freq)),
                }
            }
            chosen.push(best.map_or(0, |(hash, _)| hash));
        }

        for (index, (rule, token)) in self.rules.iter_mut().zip(chosen).enumerate() {
            let id = RuleId(index as u32);
            rule.token = token;
            if rule.pattern.host_only {
                match rule.pattern.host_only_domain() {
                    Some(domain) => self.domain.insert(domain, id),
                    None => self.untokenized.push(id),
                }
            } else if token != 0 {
                match self.tokens.get_mut(&token) {
                    Some(ids) => ids.push(id),
                    None => {
                        let mut ids = SmallVec::new();
                        ids.push(id);
                        self.tokens.insert(token, ids);
                    }
                }
            } else {
                self.untokenized.push(id);
            }
        }
    }

    fn collect_candidates(&self, host: &str, url_tokens: &[u32], out: &mut SmallVec<[RuleId; 64]>) {
        out.clear();
        self.domain.candidates(host, out);
        for &token in url_tokens {
            if let Some(ids) = self.tokens.get(&token) {
                out.extend_from_slice(ids);
            }
        }
        out.extend_from_slice(&self.untokenized);
        out.sort_unstable_by_key(|id| id.0);
        out.dedup();
    }
}

/// Cosmetic rules plus generic/per-domain lookup indexes.
#[derive(Debug, Clone, Default)]
pub(crate) struct CosmeticSet {
    pub(crate) rules: Vec<CosmeticRule>,
    pub(crate) exceptions: Vec<CosmeticRule>,
    pub(crate) generic_ids: Vec<u32>,
    pub(crate) cond_generic_ids: Vec<u32>,
    pub(crate) by_domain: FxHashMap<Box<str>, SmallVec<[u32; 4]>>,
    pub(crate) ex_generic_ids: Vec<u32>,
    pub(crate) ex_cond_generic_ids: Vec<u32>,
    pub(crate) ex_by_domain: FxHashMap<Box<str>, SmallVec<[u32; 4]>>,
}

fn rebuild_cosmetic_index(
    rules: &[CosmeticRule],
    generic_ids: &mut Vec<u32>,
    cond_generic_ids: &mut Vec<u32>,
    by_domain: &mut FxHashMap<Box<str>, SmallVec<[u32; 4]>>,
) {
    generic_ids.clear();
    cond_generic_ids.clear();
    by_domain.clear();
    for (index, rule) in rules.iter().enumerate() {
        let id = index as u32;
        if rule.include.is_empty() {
            if rule.exclude.is_empty() {
                generic_ids.push(id);
            } else {
                cond_generic_ids.push(id);
            }
        } else {
            for domain in &rule.include {
                match by_domain.get_mut(domain.as_str()) {
                    Some(ids) => ids.push(id),
                    None => {
                        let mut ids = SmallVec::new();
                        ids.push(id);
                        by_domain.insert(domain.as_str().into(), ids);
                    }
                }
            }
        }
    }
}

impl CosmeticSet {
    pub(crate) fn rebuild_indexes(&mut self) {
        rebuild_cosmetic_index(
            &self.rules,
            &mut self.generic_ids,
            &mut self.cond_generic_ids,
            &mut self.by_domain,
        );
        rebuild_cosmetic_index(
            &self.exceptions,
            &mut self.ex_generic_ids,
            &mut self.ex_cond_generic_ids,
            &mut self.ex_by_domain,
        );
    }
}

fn any_excluded(host: &str, exclude: &[String]) -> bool {
    exclude
        .iter()
        .any(|domain| host_matches_domain(host, domain))
}

fn collect_matching_cosmetic_ids(
    rules: &[CosmeticRule],
    host: &str,
    generic_ids: &[u32],
    cond_generic_ids: &[u32],
    by_domain: &FxHashMap<Box<str>, SmallVec<[u32; 4]>>,
    out: &mut SmallVec<[u32; 32]>,
) {
    out.clear();
    out.extend_from_slice(generic_ids);
    for &id in cond_generic_ids {
        if let Some(rule) = rules.get(id as usize) {
            if !any_excluded(host, &rule.exclude) {
                out.push(id);
            }
        }
    }
    if by_domain.is_empty() || host.is_empty() {
        return;
    }
    let mut suffix = host;
    loop {
        if let Some(ids) = by_domain.get(suffix) {
            for &id in ids {
                if let Some(rule) = rules.get(id as usize) {
                    if !any_excluded(host, &rule.exclude) {
                        out.push(id);
                    }
                }
            }
        }
        match suffix.find('.') {
            Some(pos) => suffix = &suffix[pos + 1..],
            None => break,
        }
    }
}

/// Compiled ad/tracker blocker with domain-suffix and token inverted indexes.
#[derive(Debug, Clone, Default)]
pub struct BlockerEngine {
    pub(crate) block: RuleBucket,
    pub(crate) exceptions: RuleBucket,
    pub(crate) cosmetics: CosmeticSet,
    pub(crate) allowlisted_hosts: FxHashSet<String>,
}

impl BlockerEngine {
    /// Create an empty engine that allows every request.
    pub fn new() -> Self {
        Self::default()
    }

    /// Create an engine compiled from the small built-in MIT ruleset.
    pub fn with_builtin_rules() -> Self {
        match Self::from_rules_text(crate::BUILTIN_RULES) {
            Ok(engine) => engine,
            Err(_) => Self::new(),
        }
    }

    /// Compile a complete filter list into a new engine.
    pub fn from_rules_text(text: &str) -> Result<Self, crate::BlockerError> {
        let mut engine = Self::new();
        engine.add_rules_text(text)?;
        Ok(engine)
    }

    /// Append another filter list to this engine and recompile the indexes.
    ///
    /// Returns the number of accepted rules (network + cosmetic). On error the
    /// engine is left unchanged.
    pub fn add_rules_text(&mut self, text: &str) -> Result<usize, crate::BlockerError> {
        let current = self.rule_count();
        let remaining = crate::parser::MAX_RULES.saturating_sub(current);
        let (parsed, _skipped) =
            parse_compiled(text, remaining).map_err(|()| crate::BlockerError::RuleCapExceeded {
                max: crate::parser::MAX_RULES,
            })?;
        let added = parsed.len();
        for item in parsed {
            match item {
                ParsedLine::Network {
                    exception: true,
                    rule,
                } => self.exceptions.rules.push(rule),
                ParsedLine::Network {
                    exception: false,
                    rule,
                } => self.block.rules.push(rule),
                ParsedLine::Cosmetic {
                    exception: true,
                    rule,
                } => self.cosmetics.exceptions.push(rule),
                ParsedLine::Cosmetic {
                    exception: false,
                    rule,
                } => self.cosmetics.rules.push(rule),
            }
        }
        if added > 0 {
            self.rebuild_indexes();
        }
        Ok(added)
    }

    fn rebuild_indexes(&mut self) {
        self.block.rebuild_indexes();
        self.exceptions.rebuild_indexes();
        self.cosmetics.rebuild_indexes();
    }

    /// Total compiled rule count (network block, network exception and cosmetic).
    pub fn rule_count(&self) -> usize {
        self.block.rules.len()
            + self.exceptions.rules.len()
            + self.cosmetics.rules.len()
            + self.cosmetics.exceptions.len()
    }

    /// Number of compiled network rules (block + exception).
    pub fn network_rule_count(&self) -> usize {
        self.block.rules.len() + self.exceptions.rules.len()
    }

    /// Number of compiled cosmetic rules (hide + exception).
    pub fn cosmetic_rule_count(&self) -> usize {
        self.cosmetics.rules.len() + self.cosmetics.exceptions.len()
    }

    /// Evaluate a request. Allowlist is checked first for both the target host
    /// (and its parents) and the source document host (and its parents).
    /// Exceptions override block rules regardless of rule order.
    pub fn check_request(&self, ctx: &RequestContext<'_>) -> BlockDecision {
        let target_host = ctx.url.host_str().map(normalize_host).unwrap_or_default();
        let source_host = ctx
            .source_url
            .host_str()
            .map(normalize_host)
            .filter(|host| !host.is_empty());

        if self.is_normalized_allowlisted(&target_host) {
            return BlockDecision::Allow;
        }
        if let Some(source) = source_host.as_deref() {
            if self.is_normalized_allowlisted(source) {
                return BlockDecision::Allow;
            }
        }

        if self.block.rules.is_empty() && self.exceptions.rules.is_empty() {
            return BlockDecision::Allow;
        }

        let full_original = ctx.url.as_str();
        let full_lower = full_original.to_ascii_lowercase();
        let range = host_and_rest_range(full_original);
        let host_rest_original = full_original.get(range.clone()).unwrap_or("");
        let host_rest_lower = full_lower.get(range.clone()).unwrap_or("");
        let eval = EvalContext {
            target_host: &target_host,
            source_host: source_host.as_deref(),
            third_party: is_third_party(ctx.url, ctx.source_url),
            type_bit: resource_type_bit(ctx.resource_type),
            full_original,
            full_lower: &full_lower,
            host_rest_original,
            host_rest_lower,
        };

        let url_tokens = url_token_hashes(&full_lower);
        let mut candidates: SmallVec<[RuleId; 64]> = SmallVec::new();

        if !self.exceptions.rules.is_empty() {
            self.exceptions
                .collect_candidates(&target_host, &url_tokens, &mut candidates);
            for id in &candidates {
                if let Some(rule) = self.exceptions.rules.get(id.0 as usize) {
                    if rule_matches(rule, &eval) {
                        return BlockDecision::Allow;
                    }
                }
            }
        }

        if !self.block.rules.is_empty() {
            self.block
                .collect_candidates(&target_host, &url_tokens, &mut candidates);
            for id in &candidates {
                if let Some(rule) = self.block.rules.get(id.0 as usize) {
                    if rule_matches(rule, &eval) {
                        return BlockDecision::Block { rule_id: *id };
                    }
                }
            }
        }

        BlockDecision::Allow
    }

    /// Element-hiding selectors applicable to `host` (generic + domain-scoped,
    /// including subdomains), with matching `#@#` exceptions applied. Returns
    /// an empty list for allowlisted hosts.
    pub fn cosmetic_selectors_for(&self, host: &str) -> Vec<&str> {
        let host = normalize_host(host);
        if host.is_empty() || self.is_normalized_allowlisted(&host) {
            return Vec::new();
        }

        let mut ids: SmallVec<[u32; 32]> = SmallVec::new();
        let mut exception_selectors: FxHashSet<&str> = FxHashSet::default();
        if !self.cosmetics.exceptions.is_empty() {
            collect_matching_cosmetic_ids(
                &self.cosmetics.exceptions,
                &host,
                &self.cosmetics.ex_generic_ids,
                &self.cosmetics.ex_cond_generic_ids,
                &self.cosmetics.ex_by_domain,
                &mut ids,
            );
            for id in &ids {
                if let Some(rule) = self.cosmetics.exceptions.get(*id as usize) {
                    exception_selectors.insert(rule.selector.as_str());
                }
            }
        }

        let mut selectors = Vec::new();
        if self.cosmetics.rules.is_empty() {
            return selectors;
        }
        collect_matching_cosmetic_ids(
            &self.cosmetics.rules,
            &host,
            &self.cosmetics.generic_ids,
            &self.cosmetics.cond_generic_ids,
            &self.cosmetics.by_domain,
            &mut ids,
        );
        let mut seen_ids: FxHashSet<u32> = FxHashSet::default();
        let mut seen_selectors: FxHashSet<&str> = FxHashSet::default();
        for id in ids {
            if !seen_ids.insert(id) {
                continue;
            }
            let Some(rule) = self.cosmetics.rules.get(id as usize) else {
                continue;
            };
            let selector = rule.selector.as_str();
            if exception_selectors.contains(selector) {
                continue;
            }
            if seen_selectors.insert(selector) {
                selectors.push(selector);
            }
        }
        selectors
    }

    /// Build a CSS snippet hiding the applicable cosmetic selectors.
    ///
    /// Unsafe/invalid selectors (control characters, `{}`, `;`, `<`, at-rules)
    /// are omitted so filter-list content cannot break out of the CSS rule.
    pub fn cosmetic_css_for(&self, host: &str) -> String {
        let selectors: Vec<&str> = self
            .cosmetic_selectors_for(host)
            .into_iter()
            .filter(|selector| is_safe_selector(selector))
            .collect();
        if selectors.is_empty() {
            return String::new();
        }
        format!("{} {{ display: none !important; }}", selectors.join(", "))
    }

    /// Allowlist or un-allowlist a host. Allowlisting a host disables all
    /// network blocking and cosmetic filtering for that host and its
    /// subdomains, both as a request target and as the source document host.
    pub fn set_host_allowlisted(&mut self, host: &str, allow: bool) {
        let host = normalize_host(host);
        if host.is_empty() {
            return;
        }
        if allow {
            self.allowlisted_hosts.insert(host);
        } else {
            self.allowlisted_hosts.remove(&host);
        }
    }

    /// Whether `host` or one of its parent domains is allowlisted.
    pub fn is_allowlisted(&self, host: &str) -> bool {
        let host = normalize_host(host);
        self.is_normalized_allowlisted(&host)
    }

    pub(crate) fn is_normalized_allowlisted(&self, host: &str) -> bool {
        if self.allowlisted_hosts.is_empty() || host.is_empty() {
            return false;
        }
        let mut suffix = host;
        loop {
            if self.allowlisted_hosts.contains(suffix) {
                return true;
            }
            match suffix.find('.') {
                Some(pos) => suffix = &suffix[pos + 1..],
                None => return false,
            }
        }
    }

    /// Estimated retained memory of the compiled engine in bytes.
    pub fn estimated_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + bucket_bytes(&self.block)
            + bucket_bytes(&self.exceptions)
            + cosmetic_bytes(&self.cosmetics)
            + allowlist_bytes(&self.allowlisted_hosts)
    }
}

impl MemoryUsage for BlockerEngine {
    fn estimated_bytes(&self) -> usize {
        Self::estimated_bytes(self)
    }
}

impl ContentBlocker for BlockerEngine {
    fn check_request(&self, ctx: &RequestContext<'_>) -> BlockDecision {
        Self::check_request(self, ctx)
    }

    fn cosmetic_selectors_for(&self, host: &str) -> Vec<&str> {
        Self::cosmetic_selectors_for(self, host)
    }

    fn set_host_allowlisted(&mut self, host: &str, allow: bool) {
        Self::set_host_allowlisted(self, host, allow);
    }
}

struct EvalContext<'a> {
    target_host: &'a str,
    source_host: Option<&'a str>,
    third_party: bool,
    type_bit: u8,
    full_original: &'a str,
    full_lower: &'a str,
    host_rest_original: &'a str,
    host_rest_lower: &'a str,
}

fn rule_matches(rule: &CompiledRule, eval: &EvalContext<'_>) -> bool {
    if rule.options.allowed_types() & eval.type_bit == 0 {
        return false;
    }
    if let Some(require_third_party) = rule.options.third_party {
        if eval.third_party != require_third_party {
            return false;
        }
    }
    if let Some(domains) = &rule.options.domains {
        if !domains.include.is_empty() {
            let Some(source_host) = eval.source_host else {
                return false;
            };
            if !domains
                .include
                .iter()
                .any(|domain| host_matches_domain(source_host, domain))
            {
                return false;
            }
        }
        if let Some(source_host) = eval.source_host {
            if domains
                .exclude
                .iter()
                .any(|domain| host_matches_domain(source_host, domain))
            {
                return false;
            }
        }
    }

    if rule.pattern.host_only {
        return rule
            .pattern
            .host_only_domain()
            .is_some_and(|domain| host_matches_domain(eval.target_host, domain));
    }

    let (full, host_rest) = if rule.pattern.match_case {
        (eval.full_original, eval.host_rest_original)
    } else {
        (eval.full_lower, eval.host_rest_lower)
    };
    match_pattern(&rule.pattern, full.as_bytes(), host_rest.as_bytes())
}

/// Byte range of `host[:port]/path?query#fragment` inside a full URL string.
pub(crate) fn host_and_rest_range(url: &str) -> Range<usize> {
    if let Some(scheme_end) = url.find("://") {
        let rest_start = scheme_end + 3;
        let rest = &url[rest_start..];
        let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let authority = &rest[..authority_end];
        if let Some(at) = authority.rfind('@') {
            return (rest_start + at + 1)..url.len();
        }
        return rest_start..url.len();
    }
    0..url.len()
}

fn str_vec_bytes(values: &[String]) -> usize {
    std::mem::size_of_val(values) + values.iter().map(|value| value.capacity()).sum::<usize>()
}

fn rule_heap_bytes(rule: &CompiledRule) -> usize {
    let mut bytes = rule.pattern.text.len();
    if let Some(domains) = &rule.options.domains {
        bytes += std::mem::size_of::<DomainList>()
            + domains.include.capacity() * std::mem::size_of::<String>()
            + domains.exclude.capacity() * std::mem::size_of::<String>()
            + domains
                .include
                .iter()
                .map(|domain| domain.capacity())
                .sum::<usize>()
            + domains
                .exclude
                .iter()
                .map(|domain| domain.capacity())
                .sum::<usize>();
    }
    bytes
}

fn smallvec_rule_bytes(values: &SmallVec<[RuleId; 4]>) -> usize {
    if values.spilled() {
        values.capacity() * std::mem::size_of::<RuleId>()
    } else {
        0
    }
}

fn smallvec_u32_bytes(values: &SmallVec<[u32; 4]>) -> usize {
    if values.spilled() {
        values.capacity() * std::mem::size_of::<u32>()
    } else {
        0
    }
}

fn domain_bytes(trie: &DomainSuffixTrie) -> usize {
    let mut bytes = 0usize;
    for (domain, ids) in &trie.map {
        bytes += domain.len() + smallvec_rule_bytes(ids);
    }
    bytes
}

fn bucket_bytes(bucket: &RuleBucket) -> usize {
    let mut bytes = std::mem::size_of::<RuleBucket>();
    bytes += bucket.rules.capacity() * std::mem::size_of::<CompiledRule>();
    bytes += bucket.rules.iter().map(rule_heap_bytes).sum::<usize>();
    bytes += bucket.untokenized.capacity() * std::mem::size_of::<RuleId>();
    bytes += bucket.domain.map.capacity()
        * (std::mem::size_of::<Box<str>>() + std::mem::size_of::<SmallVec<[RuleId; 4]>>() + 1);
    bytes += domain_bytes(&bucket.domain);
    bytes += bucket.tokens.capacity()
        * (std::mem::size_of::<u32>() + std::mem::size_of::<SmallVec<[RuleId; 4]>>() + 1);
    for ids in bucket.tokens.values() {
        bytes += smallvec_rule_bytes(ids);
    }
    bytes
}

fn cosmetic_rule_bytes(rule: &CosmeticRule) -> usize {
    rule.selector.capacity() + str_vec_bytes(&rule.include) + str_vec_bytes(&rule.exclude)
}

fn cosmetic_index_bytes(
    rules: &[CosmeticRule],
    generic_ids: &Vec<u32>,
    cond_generic_ids: &Vec<u32>,
    by_domain: &FxHashMap<Box<str>, SmallVec<[u32; 4]>>,
) -> usize {
    let mut bytes = std::mem::size_of_val(rules);
    bytes += rules.iter().map(cosmetic_rule_bytes).sum::<usize>();
    bytes += generic_ids.capacity() * std::mem::size_of::<u32>();
    bytes += cond_generic_ids.capacity() * std::mem::size_of::<u32>();
    bytes += by_domain.capacity()
        * (std::mem::size_of::<Box<str>>() + std::mem::size_of::<SmallVec<[u32; 4]>>() + 1);
    for (domain, ids) in by_domain {
        bytes += domain.len() + smallvec_u32_bytes(ids);
    }
    bytes
}

fn cosmetic_bytes(cosmetics: &CosmeticSet) -> usize {
    std::mem::size_of::<CosmeticSet>()
        + cosmetic_index_bytes(
            &cosmetics.rules,
            &cosmetics.generic_ids,
            &cosmetics.cond_generic_ids,
            &cosmetics.by_domain,
        )
        + cosmetic_index_bytes(
            &cosmetics.exceptions,
            &cosmetics.ex_generic_ids,
            &cosmetics.ex_cond_generic_ids,
            &cosmetics.ex_by_domain,
        )
}

fn allowlist_bytes(hosts: &FxHashSet<String>) -> usize {
    hosts.capacity() * (std::mem::size_of::<String>() + 1)
        + hosts.iter().map(|host| host.capacity()).sum::<usize>()
}
