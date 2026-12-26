//! Flat binary index cache: magic, version, checksum, counts and length-prefixed
//! strings/arrays. Loading validates every length against remaining bytes.

use std::path::Path;

use crate::engine::{BlockerEngine, CosmeticSet, DomainSuffixTrie, RuleBucket};
use crate::options::{DomainList, RuleOptions, TYPE_ALL};
use crate::parser::{CompiledRule, CosmeticRule, MAX_RULES};
use crate::pattern::{Anchor, CompiledPattern, host_only_domain_text};

/// Magic bytes at the start of a blocker index cache file.
pub const INDEX_MAGIC: &[u8; 8] = b"BRWBLKR1";
/// Binary format version.
pub const INDEX_VERSION: u32 = 1;

const HEADER_LEN: usize = 8 + 4 + 8;
const MAX_INDEX_BYTES: u64 = 256 * 1024 * 1024;
const MAX_STRING_BYTES: usize = 1024 * 1024;
const MAX_LIST_ITEMS: usize = 10_000;
const MIN_RULE_BYTES: usize = 17;
const MIN_COSMETIC_BYTES: usize = 12;

const FLAG_MATCH_CASE: u8 = 1 << 0;
const FLAG_END_ANCHORED: u8 = 1 << 1;
const FLAG_HOST_ONLY: u8 = 1 << 2;
const FLAG_MASK: u8 = FLAG_MATCH_CASE | FLAG_END_ANCHORED | FLAG_HOST_ONLY;

pub(crate) fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn put_u8(out: &mut Vec<u8>, value: u8) {
    out.push(value);
}

fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_str(out: &mut Vec<u8>, value: &str) {
    let bytes = value.as_bytes();
    put_u32(out, bytes.len() as u32);
    out.extend_from_slice(bytes);
}

fn put_str_list(out: &mut Vec<u8>, values: &[String]) {
    put_u32(out, values.len() as u32);
    for value in values {
        put_str(out, value);
    }
}

fn encode_rule(out: &mut Vec<u8>, rule: &CompiledRule) {
    put_str(out, &rule.pattern.text);
    put_u8(out, rule.pattern.anchor as u8);
    let mut flags = 0u8;
    if rule.pattern.match_case {
        flags |= FLAG_MATCH_CASE;
    }
    if rule.pattern.end_anchored {
        flags |= FLAG_END_ANCHORED;
    }
    if rule.pattern.host_only {
        flags |= FLAG_HOST_ONLY;
    }
    put_u8(out, flags);
    let third_party_code = match rule.options.third_party {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    };
    put_u8(out, third_party_code);
    put_u8(out, rule.options.positive_types);
    put_u8(out, rule.options.negative_types);
    put_u32(out, rule.token);
    match &rule.options.domains {
        Some(domains) => {
            put_u8(out, 1);
            put_str_list(out, &domains.include);
            put_str_list(out, &domains.exclude);
        }
        None => put_u8(out, 0),
    }
}

fn encode_bucket(out: &mut Vec<u8>, bucket: &RuleBucket) {
    put_u32(out, bucket.rules.len() as u32);
    for rule in &bucket.rules {
        encode_rule(out, rule);
    }
}

fn encode_cosmetic_rule(out: &mut Vec<u8>, rule: &CosmeticRule) {
    put_str(out, &rule.selector);
    put_str_list(out, &rule.include);
    put_str_list(out, &rule.exclude);
}

fn encode_cosmetics(out: &mut Vec<u8>, cosmetics: &CosmeticSet) {
    put_u32(out, cosmetics.rules.len() as u32);
    for rule in &cosmetics.rules {
        encode_cosmetic_rule(out, rule);
    }
    put_u32(out, cosmetics.exceptions.len() as u32);
    for rule in &cosmetics.exceptions {
        encode_cosmetic_rule(out, rule);
    }
}

fn encode_payload(engine: &BlockerEngine) -> Vec<u8> {
    let mut out = Vec::new();
    encode_bucket(&mut out, &engine.block);
    encode_bucket(&mut out, &engine.exceptions);
    encode_cosmetics(&mut out, &engine.cosmetics);
    put_u32(&mut out, engine.allowlisted_hosts.len() as u32);
    for host in &engine.allowlisted_hosts {
        put_str(&mut out, host);
    }
    out
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], crate::BlockerError> {
        if len > self.remaining() {
            return Err(crate::BlockerError::Format(
                "truncated index payload".to_string(),
            ));
        }
        let start = self.pos;
        let end = start + len;
        self.pos = end;
        self.data
            .get(start..end)
            .ok_or_else(|| crate::BlockerError::Format("truncated index payload".to_string()))
    }

    fn read_u8(&mut self) -> Result<u8, crate::BlockerError> {
        let bytes = self.read_bytes(1)?;
        bytes
            .first()
            .copied()
            .ok_or_else(|| crate::BlockerError::Format("truncated index payload".to_string()))
    }

    fn read_u32(&mut self) -> Result<u32, crate::BlockerError> {
        let bytes = self.read_bytes(4)?;
        let mut array = [0u8; 4];
        array.copy_from_slice(bytes);
        Ok(u32::from_le_bytes(array))
    }

    fn read_count(&self, max: usize, min_item_bytes: usize) -> Result<usize, crate::BlockerError> {
        let count = self.peek_u32()? as usize;
        if count > max {
            return Err(crate::BlockerError::Format(format!(
                "count {count} exceeds limit {max}"
            )));
        }
        let minimum = count.saturating_mul(min_item_bytes);
        if minimum > self.remaining() {
            return Err(crate::BlockerError::Format(format!(
                "count {count} exceeds remaining payload"
            )));
        }
        Ok(count)
    }

    fn peek_u32(&self) -> Result<u32, crate::BlockerError> {
        if self.remaining() < 4 {
            return Err(crate::BlockerError::Format(
                "truncated index payload".to_string(),
            ));
        }
        let mut array = [0u8; 4];
        let Some(slice) = self.data.get(self.pos..self.pos + 4) else {
            return Err(crate::BlockerError::Format(
                "truncated index payload".to_string(),
            ));
        };
        array.copy_from_slice(slice);
        Ok(u32::from_le_bytes(array))
    }

    fn read_string(&mut self) -> Result<String, crate::BlockerError> {
        let len = self.read_u32()? as usize;
        if len > MAX_STRING_BYTES {
            return Err(crate::BlockerError::Format(format!(
                "string length {len} exceeds limit {MAX_STRING_BYTES}"
            )));
        }
        let bytes = self.read_bytes(len)?;
        std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|_| crate::BlockerError::Format("invalid UTF-8 string in index".to_string()))
    }

    fn read_str_list(&mut self) -> Result<Vec<String>, crate::BlockerError> {
        let count = self.read_count(MAX_LIST_ITEMS, 4)?;
        self.pos += 4; // consume the count
        let mut values = Vec::with_capacity(count);
        for _ in 0..count {
            values.push(self.read_string()?);
        }
        Ok(values)
    }
}

fn read_rule(reader: &mut Reader<'_>) -> Result<CompiledRule, crate::BlockerError> {
    let pattern_text = reader.read_string()?;
    if pattern_text.is_empty() || pattern_text.len() > MAX_STRING_BYTES {
        return Err(crate::BlockerError::Format(
            "invalid rule in index".to_string(),
        ));
    }
    let anchor = Anchor::from_u8(reader.read_u8()?)
        .ok_or_else(|| crate::BlockerError::Format("invalid anchor in index".to_string()))?;
    let flags = reader.read_u8()?;
    if flags & !FLAG_MASK != 0 {
        return Err(crate::BlockerError::Format(
            "invalid rule flags in index".to_string(),
        ));
    }
    let third_party = match reader.read_u8()? {
        0 => None,
        1 => Some(false),
        2 => Some(true),
        _ => {
            return Err(crate::BlockerError::Format(
                "invalid third-party flag in index".to_string(),
            ));
        }
    };
    let positive_types = reader.read_u8()?;
    let negative_types = reader.read_u8()?;
    if positive_types & !TYPE_ALL != 0 || negative_types & !TYPE_ALL != 0 {
        return Err(crate::BlockerError::Format(
            "invalid resource type mask in index".to_string(),
        ));
    }
    let token = reader.read_u32()?;
    let domains = match reader.read_u8()? {
        0 => None,
        1 => {
            let include = reader.read_str_list()?;
            let exclude = reader.read_str_list()?;
            Some(Box::new(DomainList { include, exclude }))
        }
        _ => {
            return Err(crate::BlockerError::Format(
                "invalid domain option marker in index".to_string(),
            ));
        }
    };

    let match_case = flags & FLAG_MATCH_CASE != 0;
    let end_anchored = flags & FLAG_END_ANCHORED != 0;
    let host_only = flags & FLAG_HOST_ONLY != 0;
    if host_only
        && (anchor != Anchor::Domain
            || end_anchored
            || host_only_domain_text(&pattern_text).is_none())
    {
        return Err(crate::BlockerError::Format(
            "invalid host-only rule in index".to_string(),
        ));
    }

    Ok(CompiledRule {
        pattern: CompiledPattern {
            text: pattern_text.into_boxed_str(),
            anchor,
            match_case,
            end_anchored,
            host_only,
        },
        options: RuleOptions {
            third_party,
            positive_types,
            negative_types,
            match_case,
            domains,
        },
        token,
    })
}

fn read_bucket(reader: &mut Reader<'_>) -> Result<RuleBucket, crate::BlockerError> {
    let count = reader.read_count(MAX_RULES, MIN_RULE_BYTES)?;
    reader.pos += 4; // consume count
    let mut rules = Vec::with_capacity(count);
    for _ in 0..count {
        rules.push(read_rule(reader)?);
    }
    let mut bucket = RuleBucket {
        rules,
        domain: DomainSuffixTrie::default(),
        tokens: Default::default(),
        untokenized: Vec::new(),
    };
    bucket.rebuild_indexes_from_tokens();
    Ok(bucket)
}

fn read_cosmetic_rules(reader: &mut Reader<'_>) -> Result<Vec<CosmeticRule>, crate::BlockerError> {
    let count = reader.read_count(MAX_RULES, MIN_COSMETIC_BYTES)?;
    reader.pos += 4;
    let mut rules = Vec::with_capacity(count);
    for _ in 0..count {
        let selector = reader.read_string()?;
        let include = reader.read_str_list()?;
        let exclude = reader.read_str_list()?;
        rules.push(CosmeticRule {
            selector,
            include,
            exclude,
        });
    }
    Ok(rules)
}

fn read_cosmetics(reader: &mut Reader<'_>) -> Result<CosmeticSet, crate::BlockerError> {
    let rules = read_cosmetic_rules(reader)?;
    let exceptions = read_cosmetic_rules(reader)?;
    let mut cosmetics = CosmeticSet {
        rules,
        exceptions,
        ..CosmeticSet::default()
    };
    cosmetics.rebuild_indexes();
    Ok(cosmetics)
}

fn decode_payload(payload: &[u8]) -> Result<BlockerEngine, crate::BlockerError> {
    let mut reader = Reader::new(payload);
    let block = read_bucket(&mut reader)?;
    let exceptions = read_bucket(&mut reader)?;
    if block.rules.len() + exceptions.rules.len() > MAX_RULES {
        return Err(crate::BlockerError::RuleCapExceeded { max: MAX_RULES });
    }
    let cosmetics = read_cosmetics(&mut reader)?;
    let network_and_cosmetics = block
        .rules
        .len()
        .saturating_add(exceptions.rules.len())
        .saturating_add(cosmetics.rules.len())
        .saturating_add(cosmetics.exceptions.len());
    if network_and_cosmetics > MAX_RULES {
        return Err(crate::BlockerError::RuleCapExceeded { max: MAX_RULES });
    }
    let host_count = reader.read_count(MAX_RULES, 4)?;
    reader.pos += 4;
    let mut allowlisted_hosts: rustc_hash::FxHashSet<String> = Default::default();
    for _ in 0..host_count {
        let host = reader.read_string()?;
        if !host.is_empty() {
            allowlisted_hosts.insert(host);
        }
    }
    if reader.remaining() != 0 {
        return Err(crate::BlockerError::Format(format!(
            "unexpected {} trailing bytes in index",
            reader.remaining()
        )));
    }
    let total = block
        .rules
        .len()
        .saturating_add(exceptions.rules.len())
        .saturating_add(cosmetics.rules.len())
        .saturating_add(cosmetics.exceptions.len());
    if total > MAX_RULES {
        return Err(crate::BlockerError::RuleCapExceeded { max: MAX_RULES });
    }
    Ok(BlockerEngine {
        block,
        exceptions,
        cosmetics,
        allowlisted_hosts,
    })
}

pub(crate) fn decode_index_bytes(data: &[u8]) -> Result<BlockerEngine, crate::BlockerError> {
    if data.len() as u64 > MAX_INDEX_BYTES {
        return Err(crate::BlockerError::Format(
            "index file exceeds size limit".to_string(),
        ));
    }
    if data.len() < HEADER_LEN {
        return Err(crate::BlockerError::Format(
            "truncated index header".to_string(),
        ));
    }
    let magic = data.get(0..8).unwrap_or(&[]);
    if magic != INDEX_MAGIC.as_slice() {
        return Err(crate::BlockerError::Format(
            "invalid index magic".to_string(),
        ));
    }
    let mut version_bytes = [0u8; 4];
    let Some(version_slice) = data.get(8..12) else {
        return Err(crate::BlockerError::Format(
            "truncated index header".to_string(),
        ));
    };
    version_bytes.copy_from_slice(version_slice);
    let version = u32::from_le_bytes(version_bytes);
    if version != INDEX_VERSION {
        return Err(crate::BlockerError::Format(format!(
            "unsupported index version {version}"
        )));
    }
    let mut checksum_bytes = [0u8; 8];
    let Some(checksum_slice) = data.get(12..20) else {
        return Err(crate::BlockerError::Format(
            "truncated index header".to_string(),
        ));
    };
    checksum_bytes.copy_from_slice(checksum_slice);
    let expected = u64::from_le_bytes(checksum_bytes);
    let payload = data.get(HEADER_LEN..).unwrap_or(&[]);
    if fnv1a64(payload) != expected {
        return Err(crate::BlockerError::Format(
            "index checksum mismatch".to_string(),
        ));
    }
    decode_payload(payload)
}

impl BlockerEngine {
    /// Serialize the compiled engine to the binary index cache format.
    pub fn save_index(&self, path: &Path) -> Result<(), crate::BlockerError> {
        let payload = encode_payload(self);
        let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
        out.extend_from_slice(INDEX_MAGIC);
        out.extend_from_slice(&INDEX_VERSION.to_le_bytes());
        out.extend_from_slice(&0u64.to_le_bytes());
        out.extend_from_slice(&payload);
        let checksum = fnv1a64(&payload);
        if let Some(slot) = out.get_mut(12..20) {
            slot.copy_from_slice(&checksum.to_le_bytes());
        }
        std::fs::write(path, out)?;
        Ok(())
    }

    /// Load a compiled engine from a binary index cache file.
    pub fn load_index(path: &Path) -> Result<Self, crate::BlockerError> {
        let metadata = std::fs::metadata(path)?;
        if metadata.len() > MAX_INDEX_BYTES {
            return Err(crate::BlockerError::Format(
                "index file exceeds size limit".to_string(),
            ));
        }
        let data = std::fs::read(path)?;
        decode_index_bytes(&data)
    }
}
