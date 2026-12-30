//! WOFF1 (Web Open Font Format 1) and WOFF2 web-font decoding.
//!
//! WOFF1 wraps a raw sfnt (TrueType/OpenType) font: table data is either
//! stored uncompressed or zlib-compressed. WOFF2 stores all tables as one
//! Brotli stream with `glyf`/`loca` (and optionally `hmtx`) transforms and is
//! decoded by the pure-Rust `wuff` crate. Both decoders reconstruct a plain
//! sfnt byte stream that `fontdb`/`cosmic-text` can register directly.

use std::io::Read;

use flate2::read::ZlibDecoder;

use crate::error::GfxError;

const WOFF1_SIGNATURE: &[u8; 4] = b"wOFF";
const WOFF2_SIGNATURE: &[u8; 4] = b"wOF2";
const WOFF1_HEADER_LEN: usize = 44;
const WOFF1_DIR_ENTRY_LEN: usize = 20;
/// Fixed WOFF2 header size: signature, flavor, length, numTables, reserved,
/// totalSfntSize, totalCompressedSize, version and metadata/private fields.
const WOFF2_HEADER_LEN: usize = 48;
/// Upper bound on tables in a WOFF1 file (`numTables * 16` must fit `u16`).
const MAX_WOFF_TABLES: usize = 4095;

struct WoffTable {
    tag: [u8; 4],
    offset: usize,
    comp_len: usize,
    orig_len: usize,
    checksum: u32,
}

/// Decode WOFF1 bytes into a raw sfnt (TTF/OTF) font.
///
/// `max_output_bytes` bounds the reconstructed font size (and each table) so
/// malformed or hostile inputs cannot force an unbounded allocation.
pub fn decode_woff1(data: &[u8], max_output_bytes: usize) -> Result<Vec<u8>, GfxError> {
    if data.get(0..4) == Some(WOFF2_SIGNATURE.as_slice()) {
        return Err(GfxError::Unsupported("WOFF2".to_string()));
    }
    if data.len() < WOFF1_HEADER_LEN {
        return Err(GfxError::Decode("WOFF1 header truncated".to_string()));
    }
    if data.get(0..4) != Some(WOFF1_SIGNATURE.as_slice()) {
        return Err(GfxError::Decode("invalid WOFF1 signature".to_string()));
    }
    if max_output_bytes == 0 {
        return Err(GfxError::TooLarge(
            "web font budget is exhausted".to_string(),
        ));
    }
    let flavor = read_u32(data, 4)?;
    let length = usize::try_from(read_u32(data, 8)?)
        .map_err(|_| GfxError::Decode("invalid WOFF1 length".to_string()))?;
    let num_tables = usize::from(read_u16(data, 12)?);
    let total_sfnt_size = usize::try_from(read_u32(data, 16)?)
        .map_err(|_| GfxError::TooLarge("WOFF1 font too large".to_string()))?;
    if length < WOFF1_HEADER_LEN || length > data.len() {
        return Err(GfxError::Decode("invalid WOFF1 length".to_string()));
    }
    if num_tables == 0 || num_tables > MAX_WOFF_TABLES {
        return Err(GfxError::Decode("invalid WOFF1 table count".to_string()));
    }
    let directory_len = num_tables
        .checked_mul(WOFF1_DIR_ENTRY_LEN)
        .and_then(|bytes| bytes.checked_add(WOFF1_HEADER_LEN))
        .ok_or_else(|| GfxError::Decode("WOFF1 table directory overflow".to_string()))?;
    if directory_len > length {
        return Err(GfxError::Decode(
            "WOFF1 table directory truncated".to_string(),
        ));
    }
    if total_sfnt_size > max_output_bytes {
        return Err(GfxError::TooLarge(
            "WOFF1 font exceeds size limit".to_string(),
        ));
    }

    let mut tables = Vec::with_capacity(num_tables);
    for index in 0..num_tables {
        let base = WOFF1_HEADER_LEN + index * WOFF1_DIR_ENTRY_LEN;
        let tag_slice = data
            .get(base..base + 4)
            .ok_or_else(|| GfxError::Decode("WOFF1 table tag truncated".to_string()))?;
        let tag = [tag_slice[0], tag_slice[1], tag_slice[2], tag_slice[3]];
        let offset = usize::try_from(read_u32(data, base + 4)?)
            .map_err(|_| GfxError::Decode("WOFF1 table offset invalid".to_string()))?;
        let comp_len = usize::try_from(read_u32(data, base + 8)?)
            .map_err(|_| GfxError::Decode("WOFF1 table length invalid".to_string()))?;
        let orig_len = usize::try_from(read_u32(data, base + 12)?)
            .map_err(|_| GfxError::Decode("WOFF1 table length invalid".to_string()))?;
        let checksum = read_u32(data, base + 16)?;
        if offset > length || comp_len > length - offset {
            return Err(GfxError::Decode(
                "WOFF1 table data out of bounds".to_string(),
            ));
        }
        if comp_len > orig_len {
            return Err(GfxError::Decode(
                "WOFF1 compressed table larger than original".to_string(),
            ));
        }
        if orig_len > max_output_bytes {
            return Err(GfxError::TooLarge(
                "WOFF1 table exceeds size limit".to_string(),
            ));
        }
        tables.push(WoffTable {
            tag,
            offset,
            comp_len,
            orig_len,
            checksum,
        });
    }
    tables.sort_by_key(|table| table.tag);
    if tables.windows(2).any(|pair| pair[0].tag == pair[1].tag) {
        return Err(GfxError::Decode("duplicate WOFF1 table tag".to_string()));
    }

    let header_len = 12usize
        .checked_add(
            num_tables
                .checked_mul(16)
                .ok_or_else(|| GfxError::Decode("WOFF1 sfnt header overflow".to_string()))?,
        )
        .ok_or_else(|| GfxError::Decode("WOFF1 sfnt header overflow".to_string()))?;
    let mut placements = Vec::with_capacity(num_tables);
    let mut cursor = header_len;
    let mut computed_total = header_len;
    for table in &tables {
        let aligned = align4(cursor)
            .ok_or_else(|| GfxError::TooLarge("WOFF1 font exceeds size limit".to_string()))?;
        let end = aligned
            .checked_add(table.orig_len)
            .ok_or_else(|| GfxError::TooLarge("WOFF1 font exceeds size limit".to_string()))?;
        placements.push(aligned);
        computed_total = align4(end)
            .ok_or_else(|| GfxError::TooLarge("WOFF1 font exceeds size limit".to_string()))?;
        cursor = end;
    }
    if computed_total > max_output_bytes {
        return Err(GfxError::TooLarge(
            "WOFF1 font exceeds size limit".to_string(),
        ));
    }
    if total_sfnt_size != 0 && total_sfnt_size != computed_total {
        // Some encoders record a slightly different size; reject only when the
        // declared size is smaller than the tables require.
        if total_sfnt_size < computed_total {
            return Err(GfxError::Decode(
                "WOFF1 totalSfntSize is smaller than its tables".to_string(),
            ));
        }
    }

    let mut out = vec![0u8; computed_total];
    write_u32(&mut out, 0, flavor)?;
    write_u16(
        &mut out,
        4,
        u16::try_from(num_tables)
            .map_err(|_| GfxError::Decode("invalid WOFF1 table count".to_string()))?,
    )?;
    let max_power = highest_power_of_two(num_tables);
    let search_range = max_power * 16;
    let range_shift = num_tables * 16 - search_range;
    write_u16(&mut out, 6, search_range as u16)?;
    write_u16(&mut out, 8, max_power.trailing_zeros() as u16)?;
    write_u16(&mut out, 10, range_shift as u16)?;
    for (index, table) in tables.iter().enumerate() {
        let record = 12 + index * 16;
        let tag_slot = out
            .get_mut(record..record + 4)
            .ok_or_else(|| GfxError::Decode("WOFF1 sfnt header too small".to_string()))?;
        tag_slot.copy_from_slice(&table.tag);
        write_u32(&mut out, record + 4, table.checksum)?;
        let offset = u32::try_from(placements[index])
            .map_err(|_| GfxError::TooLarge("WOFF1 font offset overflow".to_string()))?;
        let length = u32::try_from(table.orig_len)
            .map_err(|_| GfxError::TooLarge("WOFF1 table length overflow".to_string()))?;
        write_u32(&mut out, record + 8, offset)?;
        write_u32(&mut out, record + 12, length)?;
    }
    for (index, table) in tables.iter().enumerate() {
        let out_offset = placements[index];
        let out_end = out_offset
            .checked_add(table.orig_len)
            .ok_or_else(|| GfxError::TooLarge("WOFF1 table offset overflow".to_string()))?;
        let src_end = table
            .offset
            .checked_add(table.comp_len)
            .ok_or_else(|| GfxError::Decode("WOFF1 table bounds overflow".to_string()))?;
        let src = data
            .get(table.offset..src_end)
            .ok_or_else(|| GfxError::Decode("WOFF1 table data truncated".to_string()))?;
        let dst = out
            .get_mut(out_offset..out_end)
            .ok_or_else(|| GfxError::Decode("WOFF1 output table truncated".to_string()))?;
        if table.comp_len == table.orig_len {
            dst.copy_from_slice(src);
        } else {
            let decoder = ZlibDecoder::new(src);
            let mut limited = decoder.take(u64::try_from(table.orig_len).unwrap_or(u64::MAX) + 1);
            let mut decoded = Vec::with_capacity(table.orig_len.min(1024 * 1024));
            limited
                .read_to_end(&mut decoded)
                .map_err(|error| GfxError::Decode(format!("WOFF1 zlib decode failed: {error}")))?;
            if decoded.len() != table.orig_len {
                return Err(GfxError::Decode(
                    "WOFF1 decompressed table size mismatch".to_string(),
                ));
            }
            dst.copy_from_slice(&decoded);
        }
    }
    Ok(out)
}

/// Decode WOFF2 bytes into a raw sfnt (TTF/OTF) font.
///
/// The WOFF2 header's `totalSfntSize` is checked against `max_output_bytes`
/// before calling the `wuff` decoder, and the reconstructed output is checked
/// again afterwards. This lets the 8 MiB web-font cache budget reject
/// oversized fonts before decompression in the common case; `wuff` additionally
/// enforces its own 128 MiB output and 100x compression-ratio caps.
pub fn decode_woff2(data: &[u8], max_output_bytes: usize) -> Result<Vec<u8>, GfxError> {
    if max_output_bytes == 0 {
        return Err(GfxError::TooLarge(
            "web font budget is exhausted".to_string(),
        ));
    }
    if data.get(0..4) == Some(WOFF1_SIGNATURE.as_slice()) {
        return Err(GfxError::Unsupported("WOFF1".to_string()));
    }
    if data.len() < WOFF2_HEADER_LEN {
        return Err(GfxError::Decode("WOFF2 header truncated".to_string()));
    }
    if data.get(0..4) != Some(WOFF2_SIGNATURE.as_slice()) {
        return Err(GfxError::Decode("invalid WOFF2 signature".to_string()));
    }
    let length = usize::try_from(read_u32(data, 8)?)
        .map_err(|_| GfxError::Decode("invalid WOFF2 length".to_string()))?;
    if length < WOFF2_HEADER_LEN || length != data.len() {
        return Err(GfxError::Decode("invalid WOFF2 length".to_string()));
    }
    if read_u16(data, 12)? == 0 {
        return Err(GfxError::Decode("invalid WOFF2 table count".to_string()));
    }
    let total_sfnt_size = usize::try_from(read_u32(data, 16)?)
        .map_err(|_| GfxError::TooLarge("WOFF2 font too large".to_string()))?;
    if total_sfnt_size < 12 {
        return Err(GfxError::Decode("invalid WOFF2 totalSfntSize".to_string()));
    }
    if total_sfnt_size > max_output_bytes {
        return Err(GfxError::TooLarge(
            "WOFF2 font exceeds size limit".to_string(),
        ));
    }
    let total_compressed_size = usize::try_from(read_u32(data, 20)?)
        .map_err(|_| GfxError::Decode("invalid WOFF2 compressed size".to_string()))?;
    if total_compressed_size == 0 || total_compressed_size > data.len() {
        return Err(GfxError::Decode(
            "invalid WOFF2 compressed size".to_string(),
        ));
    }
    let decoded = wuff::decompress_woff2(data)
        .map_err(|_| GfxError::Decode("WOFF2 decompression failed".to_string()))?;
    if decoded.is_empty() || decoded.len() > max_output_bytes {
        return Err(GfxError::TooLarge(
            "WOFF2 font exceeds size limit".to_string(),
        ));
    }
    if !has_sfnt_magic(&decoded) {
        return Err(GfxError::Decode(
            "WOFF2 decoded output is not sfnt".to_string(),
        ));
    }
    Ok(decoded)
}

fn has_sfnt_magic(data: &[u8]) -> bool {
    let Some(magic) = data.get(0..4) else {
        return false;
    };
    matches!(magic, [0x00, 0x01, 0x00, 0x00])
        || magic == b"OTTO".as_slice()
        || magic == b"true".as_slice()
        || magic == b"ttcf".as_slice()
}

fn align4(value: usize) -> Option<usize> {
    value.checked_add(3).map(|aligned| aligned & !3)
}

fn highest_power_of_two(value: usize) -> usize {
    let mut power = 1usize;
    while power.saturating_mul(2) <= value {
        power *= 2;
    }
    power
}

fn read_u16(data: &[u8], offset: usize) -> Result<u16, GfxError> {
    let end = offset
        .checked_add(2)
        .ok_or_else(|| GfxError::Decode("WOFF1 offset overflow".to_string()))?;
    let bytes: [u8; 2] = data
        .get(offset..end)
        .ok_or_else(|| GfxError::Decode("WOFF1 header truncated".to_string()))?
        .try_into()
        .map_err(|_| GfxError::Decode("WOFF1 header truncated".to_string()))?;
    Ok(u16::from_be_bytes(bytes))
}

fn read_u32(data: &[u8], offset: usize) -> Result<u32, GfxError> {
    let end = offset
        .checked_add(4)
        .ok_or_else(|| GfxError::Decode("WOFF1 offset overflow".to_string()))?;
    let bytes: [u8; 4] = data
        .get(offset..end)
        .ok_or_else(|| GfxError::Decode("WOFF1 header truncated".to_string()))?
        .try_into()
        .map_err(|_| GfxError::Decode("WOFF1 header truncated".to_string()))?;
    Ok(u32::from_be_bytes(bytes))
}

fn write_u16(out: &mut [u8], offset: usize, value: u16) -> Result<(), GfxError> {
    let end = offset
        .checked_add(2)
        .ok_or_else(|| GfxError::Decode("WOFF1 offset overflow".to_string()))?;
    let slot = out
        .get_mut(offset..end)
        .ok_or_else(|| GfxError::Decode("WOFF1 sfnt header too small".to_string()))?;
    slot.copy_from_slice(&value.to_be_bytes());
    Ok(())
}

fn write_u32(out: &mut [u8], offset: usize, value: u32) -> Result<(), GfxError> {
    let end = offset
        .checked_add(4)
        .ok_or_else(|| GfxError::Decode("WOFF1 offset overflow".to_string()))?;
    let slot = out
        .get_mut(offset..end)
        .ok_or_else(|| GfxError::Decode("WOFF1 sfnt header too small".to_string()))?;
    slot.copy_from_slice(&value.to_be_bytes());
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::io::Write;

    fn build_woff1(tables: &[(&[u8; 4], &[u8], bool)]) -> Vec<u8> {
        let mut sorted: Vec<&(&[u8; 4], &[u8], bool)> = tables.iter().collect();
        sorted.sort_by_key(|(tag, _, _)| **tag);
        let mut directory = Vec::new();
        let mut payload = Vec::new();
        let header_len = WOFF1_HEADER_LEN + sorted.len() * WOFF1_DIR_ENTRY_LEN;
        let mut mut_offset = header_len;
        for (tag, data, compress) in &sorted {
            let stored = if *compress {
                let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
                encoder.write_all(data).unwrap();
                encoder.finish().unwrap()
            } else {
                data.to_vec()
            };
            directory.extend_from_slice(*tag);
            directory.extend_from_slice(&(mut_offset as u32).to_be_bytes());
            directory.extend_from_slice(&(stored.len() as u32).to_be_bytes());
            directory.extend_from_slice(&(data.len() as u32).to_be_bytes());
            directory.extend_from_slice(&0u32.to_be_bytes());
            payload.extend_from_slice(&stored);
            while payload.len() % 4 != 0 {
                payload.push(0);
            }
            mut_offset = header_len + payload.len();
        }
        let total_len = header_len + payload.len();
        let mut out = Vec::new();
        out.extend_from_slice(WOFF1_SIGNATURE);
        out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        out.extend_from_slice(&(total_len as u32).to_be_bytes());
        out.extend_from_slice(&(sorted.len() as u16).to_be_bytes());
        out.extend_from_slice(&0u16.to_be_bytes());
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&0u16.to_be_bytes());
        out.extend_from_slice(&0u16.to_be_bytes());
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&directory);
        out.extend_from_slice(&payload);
        out
    }

    fn table_record(sfnt: &[u8], tag: &[u8; 4]) -> (usize, usize, u32) {
        let count = u16::from_be_bytes([sfnt[4], sfnt[5]]) as usize;
        for index in 0..count {
            let record = 12 + index * 16;
            if &sfnt[record..record + 4] == tag {
                let offset = u32::from_be_bytes(sfnt[record + 8..record + 12].try_into().unwrap());
                let length = u32::from_be_bytes(sfnt[record + 12..record + 16].try_into().unwrap());
                let checksum = u32::from_be_bytes(sfnt[record + 4..record + 8].try_into().unwrap());
                return (offset as usize, length as usize, checksum);
            }
        }
        panic!("table {tag:?} not found");
    }

    #[test]
    fn decodes_compressed_and_uncompressed_tables() {
        let head = [1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        let name = b"hello woff1 font data, hello woff1 font data";
        let woff = build_woff1(&[(b"name", name, true), (b"head", &head, false)]);
        let sfnt = decode_woff1(&woff, 1024 * 1024).unwrap();
        assert_eq!(&sfnt[0..4], &0x0001_0000u32.to_be_bytes());
        assert_eq!(u16::from_be_bytes([sfnt[4], sfnt[5]]), 2);
        assert_eq!(u16::from_be_bytes([sfnt[6], sfnt[7]]), 32);
        assert_eq!(u16::from_be_bytes([sfnt[8], sfnt[9]]), 1);
        assert_eq!(u16::from_be_bytes([sfnt[10], sfnt[11]]), 0);
        let (head_offset, head_len, _) = table_record(&sfnt, b"head");
        let (name_offset, name_len, _) = table_record(&sfnt, b"name");
        assert_eq!(head_len, head.len());
        assert_eq!(&sfnt[head_offset..head_offset + head_len], &head);
        assert_eq!(name_len, name.len());
        assert_eq!(&sfnt[name_offset..name_offset + name_len], name);
        // Records must be sorted by tag for binary search in font parsers.
        assert!(sfnt[12..16] < sfnt[28..32]);
    }

    const ABEL_WOFF2: &[u8] = include_bytes!("../tests/fixtures/Abel.google.woff2");

    #[test]
    fn decodes_woff2_fixture_to_sfnt_and_registers() {
        // Abel Regular (SIL OFL 1.1) compressed with Google's woff2 encoder;
        // see tests/fixtures/Abel-OFL.txt for the license notice.
        let declared_size = u32::from_be_bytes(ABEL_WOFF2[16..20].try_into().unwrap()) as usize;
        assert!(declared_size > 0);
        let sfnt = decode_woff2(ABEL_WOFF2, declared_size).unwrap();
        assert!(
            sfnt.starts_with(&[0x00, 0x01, 0x00, 0x00]) || sfnt.starts_with(b"OTTO"),
            "unexpected sfnt magic: {:?}",
            sfnt.get(0..4)
        );
        assert!(sfnt.windows(4).any(|window| window == b"glyf"));
        assert_eq!(sfnt.len(), declared_size);

        let mut engine = crate::text::TextEngine::new();
        let actual = engine
            .register_web_font("Abel Test", sfnt.clone())
            .expect("decoded WOFF2 should register with fontdb");
        assert!(
            actual.to_ascii_lowercase().contains("abel"),
            "actual family: {actual}"
        );
        assert!(engine.has_font_family("Abel Test"));
        assert_eq!(engine.web_font_bytes(), sfnt.len());
        let style = crate::text::TextStyle {
            font_family: vec!["Abel Test".into()].into(),
            ..crate::text::TextStyle::default()
        };
        let metrics = engine.measure("Abel", &style);
        assert!(metrics.width > 0.0);
    }

    #[test]
    fn woff2_rejects_bad_headers_and_output_limits() {
        let declared_size = u32::from_be_bytes(ABEL_WOFF2[16..20].try_into().unwrap()) as usize;
        assert!(matches!(
            decode_woff2(ABEL_WOFF2, declared_size - 1),
            Err(GfxError::TooLarge(_))
        ));
        assert!(matches!(
            decode_woff2(ABEL_WOFF2, 0),
            Err(GfxError::TooLarge(_))
        ));
        assert!(matches!(decode_woff2(b"", 1024), Err(GfxError::Decode(_))));
        assert!(matches!(
            decode_woff2(b"wOF2", 1024),
            Err(GfxError::Decode(_))
        ));
        assert!(matches!(
            decode_woff2(b"nope-not-a-font", 1024),
            Err(GfxError::Decode(_))
        ));
        assert!(matches!(
            decode_woff2(b"wOFF-not-woff2", 1024),
            Err(GfxError::Unsupported(_))
        ));
        let mut bad_length = ABEL_WOFF2.to_vec();
        bad_length[8..12].copy_from_slice(&((ABEL_WOFF2.len() - 4) as u32).to_be_bytes());
        assert!(matches!(
            decode_woff2(&bad_length, declared_size),
            Err(GfxError::Decode(_))
        ));
        let mut bad_tables = ABEL_WOFF2.to_vec();
        bad_tables[12..14].copy_from_slice(&0u16.to_be_bytes());
        assert!(matches!(
            decode_woff2(&bad_tables, declared_size),
            Err(GfxError::Decode(_))
        ));
        let mut zero_size = ABEL_WOFF2.to_vec();
        zero_size[16..20].copy_from_slice(&0u32.to_be_bytes());
        assert!(matches!(
            decode_woff2(&zero_size, declared_size),
            Err(GfxError::Decode(_))
        ));
        // A header that lies about a smaller totalSfntSize must still be
        // caught by the post-decompression budget check.
        let mut lying_size = ABEL_WOFF2.to_vec();
        lying_size[16..20].copy_from_slice(&12u32.to_be_bytes());
        assert!(matches!(
            decode_woff2(&lying_size, 1024),
            Err(GfxError::TooLarge(_))
        ));
    }

    #[test]
    fn rejects_woff2_bad_bounds_and_oversized_output() {
        assert!(matches!(
            decode_woff1(b"wOF2xxxxxxxx", 1024),
            Err(GfxError::Unsupported(_))
        ));
        assert!(matches!(
            decode_woff1(b"nope", 1024),
            Err(GfxError::Decode(_))
        ));
        let head = [0u8; 16];
        let woff = build_woff1(&[(b"head", &head, false)]);
        assert!(matches!(decode_woff1(&woff, 8), Err(GfxError::TooLarge(_))));
        let mut truncated = woff.clone();
        truncated.truncate(truncated.len() - 4);
        assert!(matches!(
            decode_woff1(&truncated, 1024),
            Err(GfxError::Decode(_))
        ));
        let mut corrupt = woff.clone();
        // Corrupt the compressed-table flag path by making compLen > origLen.
        corrupt[44 + 8..44 + 12].copy_from_slice(&100u32.to_be_bytes());
        assert!(matches!(
            decode_woff1(&corrupt, 1024),
            Err(GfxError::Decode(_))
        ));
    }
}
