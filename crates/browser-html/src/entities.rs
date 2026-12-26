//! HTML character reference (entity) decoding.
//!
//! Named entities are stored in a sorted static table for binary search;
//! numeric references support `&#...;` / `&#x...;` with the Windows-1252 C1
//! remapping table and replacement-character handling for NUL/surrogates/out of
//! range code points.

/// `(name_with_semicolon, replacement)` sorted by name.
const NAMED: &[(&str, &str)] = &[
    ("AElig;", "\u{00C6}"),
    ("AMP;", "&"),
    ("Aacute;", "\u{00C1}"),
    ("Acirc;", "\u{00C2}"),
    ("Agrave;", "\u{00C0}"),
    ("Aring;", "\u{00C5}"),
    ("Atilde;", "\u{00C3}"),
    ("Auml;", "\u{00C4}"),
    ("Beta;", "\u{0392}"),
    ("COPY;", "\u{00A9}"),
    ("Ccedil;", "\u{00C7}"),
    ("Chi;", "\u{03A7}"),
    ("Dagger;", "\u{2021}"),
    ("Delta;", "\u{0394}"),
    ("ETH;", "\u{00D0}"),
    ("Eacute;", "\u{00C9}"),
    ("Ecirc;", "\u{00CA}"),
    ("Egrave;", "\u{00C8}"),
    ("Epsilon;", "\u{0395}"),
    ("Eta;", "\u{0397}"),
    ("Euml;", "\u{00CB}"),
    ("Euro;", "\u{20AC}"),
    ("GT;", ">"),
    ("Gamma;", "\u{0393}"),
    ("Iacute;", "\u{00CD}"),
    ("Icirc;", "\u{00CE}"),
    ("Igrave;", "\u{00CC}"),
    ("Iota;", "\u{0399}"),
    ("Iuml;", "\u{00CF}"),
    ("Kappa;", "\u{039A}"),
    ("LT;", "<"),
    ("Lambda;", "\u{039B}"),
    ("Mu;", "\u{039C}"),
    ("Ntilde;", "\u{00D1}"),
    ("Nu;", "\u{039D}"),
    ("OElig;", "\u{0152}"),
    ("Oacute;", "\u{00D3}"),
    ("Ocirc;", "\u{00D4}"),
    ("Ograve;", "\u{00D2}"),
    ("Omega;", "\u{03A9}"),
    ("Omicron;", "\u{039F}"),
    ("Oslash;", "\u{00D8}"),
    ("Otilde;", "\u{00D5}"),
    ("Ouml;", "\u{00D6}"),
    ("Phi;", "\u{03A6}"),
    ("Pi;", "\u{03A0}"),
    ("Prime;", "\u{2033}"),
    ("Psi;", "\u{03A8}"),
    ("QUOT;", "\""),
    ("REG;", "\u{00AE}"),
    ("Sigma;", "\u{03A3}"),
    ("THORN;", "\u{00DE}"),
    ("Tau;", "\u{03A4}"),
    ("Theta;", "\u{0398}"),
    ("Uacute;", "\u{00DA}"),
    ("Ucirc;", "\u{00DB}"),
    ("Ugrave;", "\u{00D9}"),
    ("Upsilon;", "\u{03A5}"),
    ("Uuml;", "\u{00DC}"),
    ("Xi;", "\u{039E}"),
    ("Yacute;", "\u{00DD}"),
    ("Yuml;", "\u{0178}"),
    ("Zeta;", "\u{0396}"),
    ("aacute;", "\u{00E1}"),
    ("acirc;", "\u{00E2}"),
    ("acute;", "\u{00B4}"),
    ("aelig;", "\u{00E6}"),
    ("agrave;", "\u{00E0}"),
    ("alefsym;", "\u{2135}"),
    ("alpha;", "\u{03B1}"),
    ("amp;", "&"),
    ("and;", "\u{2227}"),
    ("ang;", "\u{2220}"),
    ("apos;", "'"),
    ("aring;", "\u{00E5}"),
    ("asymp;", "\u{2248}"),
    ("atilde;", "\u{00E3}"),
    ("auml;", "\u{00E4}"),
    ("bdquo;", "\u{201E}"),
    ("beta;", "\u{03B2}"),
    ("brvbar;", "\u{00A6}"),
    ("bull;", "\u{2022}"),
    ("cap;", "\u{2229}"),
    ("ccedil;", "\u{00E7}"),
    ("cedil;", "\u{00B8}"),
    ("cent;", "\u{00A2}"),
    ("chi;", "\u{03C7}"),
    ("circ;", "\u{02C6}"),
    ("clubs;", "\u{2663}"),
    ("cong;", "\u{2245}"),
    ("copy;", "\u{00A9}"),
    ("curren;", "\u{00A4}"),
    ("dArr;", "\u{21D3}"),
    ("dagger;", "\u{2020}"),
    ("darr;", "\u{2193}"),
    ("deg;", "\u{00B0}"),
    ("delta;", "\u{03B4}"),
    ("diams;", "\u{2666}"),
    ("divide;", "\u{00F7}"),
    ("eacute;", "\u{00E9}"),
    ("ecirc;", "\u{00EA}"),
    ("egrave;", "\u{00E8}"),
    ("empty;", "\u{2205}"),
    ("emsp;", "\u{2003}"),
    ("ensp;", "\u{2002}"),
    ("epsilon;", "\u{03B5}"),
    ("equiv;", "\u{2261}"),
    ("eta;", "\u{03B7}"),
    ("eth;", "\u{00F0}"),
    ("euml;", "\u{00EB}"),
    ("euro;", "\u{20AC}"),
    ("exist;", "\u{2203}"),
    ("fnof;", "\u{0192}"),
    ("forall;", "\u{2200}"),
    ("frac12;", "\u{00BD}"),
    ("frac14;", "\u{00BC}"),
    ("frac34;", "\u{00BE}"),
    ("frasl;", "\u{2044}"),
    ("gamma;", "\u{03B3}"),
    ("ge;", "\u{2265}"),
    ("gt;", ">"),
    ("hArr;", "\u{21D4}"),
    ("harr;", "\u{2194}"),
    ("hearts;", "\u{2665}"),
    ("hellip;", "\u{2026}"),
    ("iacute;", "\u{00ED}"),
    ("icirc;", "\u{00EE}"),
    ("iexcl;", "\u{00A1}"),
    ("igrave;", "\u{00EC}"),
    ("image;", "\u{2111}"),
    ("infin;", "\u{221E}"),
    ("int;", "\u{222B}"),
    ("iota;", "\u{03B9}"),
    ("iquest;", "\u{00BF}"),
    ("isin;", "\u{2208}"),
    ("iuml;", "\u{00EF}"),
    ("kappa;", "\u{03BA}"),
    ("lArr;", "\u{21D0}"),
    ("lambda;", "\u{03BB}"),
    ("lang;", "\u{27E8}"),
    ("laquo;", "\u{00AB}"),
    ("larr;", "\u{2190}"),
    ("lceil;", "\u{2308}"),
    ("ldquo;", "\u{201C}"),
    ("le;", "\u{2264}"),
    ("lfloor;", "\u{230A}"),
    ("lowast;", "\u{2217}"),
    ("loz;", "\u{25CA}"),
    ("lrm;", "\u{200E}"),
    ("lsaquo;", "\u{2039}"),
    ("lsquo;", "\u{2018}"),
    ("lt;", "<"),
    ("macr;", "\u{00AF}"),
    ("mdash;", "\u{2014}"),
    ("micro;", "\u{00B5}"),
    ("middot;", "\u{00B7}"),
    ("minus;", "\u{2212}"),
    ("mu;", "\u{03BC}"),
    ("nabla;", "\u{2207}"),
    ("nbsp;", "\u{00A0}"),
    ("ndash;", "\u{2013}"),
    ("ne;", "\u{2260}"),
    ("ni;", "\u{220B}"),
    ("not;", "\u{00AC}"),
    ("notin;", "\u{2209}"),
    ("nsub;", "\u{2284}"),
    ("ntilde;", "\u{00F1}"),
    ("nu;", "\u{03BD}"),
    ("oacute;", "\u{00F3}"),
    ("ocirc;", "\u{00F4}"),
    ("oelig;", "\u{0153}"),
    ("ograve;", "\u{00F2}"),
    ("oline;", "\u{203E}"),
    ("omega;", "\u{03C9}"),
    ("omicron;", "\u{03BF}"),
    ("oplus;", "\u{2295}"),
    ("or;", "\u{2228}"),
    ("ordf;", "\u{00AA}"),
    ("ordm;", "\u{00BA}"),
    ("oslash;", "\u{00F8}"),
    ("otilde;", "\u{00F5}"),
    ("otimes;", "\u{2297}"),
    ("ouml;", "\u{00F6}"),
    ("para;", "\u{00B6}"),
    ("part;", "\u{2202}"),
    ("permil;", "\u{2030}"),
    ("perp;", "\u{22A5}"),
    ("phi;", "\u{03C6}"),
    ("pi;", "\u{03C0}"),
    ("piv;", "\u{03D6}"),
    ("plusmn;", "\u{00B1}"),
    ("pound;", "\u{00A3}"),
    ("prime;", "\u{2032}"),
    ("prod;", "\u{220F}"),
    ("prop;", "\u{221D}"),
    ("psi;", "\u{03C8}"),
    ("quot;", "\""),
    ("rArr;", "\u{21D2}"),
    ("radic;", "\u{221A}"),
    ("rang;", "\u{27E9}"),
    ("raquo;", "\u{00BB}"),
    ("rarr;", "\u{2192}"),
    ("rceil;", "\u{2309}"),
    ("rdquo;", "\u{201D}"),
    ("real;", "\u{211C}"),
    ("reg;", "\u{00AE}"),
    ("rfloor;", "\u{230B}"),
    ("rho;", "\u{03C1}"),
    ("rlm;", "\u{200F}"),
    ("rsaquo;", "\u{203A}"),
    ("rsquo;", "\u{2019}"),
    ("sbquo;", "\u{201A}"),
    ("scaron;", "\u{0161}"),
    ("sdot;", "\u{22C5}"),
    ("sect;", "\u{00A7}"),
    ("shy;", "\u{00AD}"),
    ("sigma;", "\u{03C3}"),
    ("sigmaf;", "\u{03C2}"),
    ("sim;", "\u{223C}"),
    ("spades;", "\u{2660}"),
    ("sub;", "\u{2282}"),
    ("sube;", "\u{2286}"),
    ("sum;", "\u{2211}"),
    ("sup1;", "\u{00B9}"),
    ("sup2;", "\u{00B2}"),
    ("sup3;", "\u{00B3}"),
    ("sup;", "\u{2283}"),
    ("supe;", "\u{2287}"),
    ("szlig;", "\u{00DF}"),
    ("tau;", "\u{03C4}"),
    ("there4;", "\u{2234}"),
    ("theta;", "\u{03B8}"),
    ("thetasym;", "\u{03D1}"),
    ("thinsp;", "\u{2009}"),
    ("thorn;", "\u{00FE}"),
    ("tilde;", "\u{02DC}"),
    ("times;", "\u{00D7}"),
    ("trade;", "\u{2122}"),
    ("uArr;", "\u{21D1}"),
    ("uacute;", "\u{00FA}"),
    ("uarr;", "\u{2191}"),
    ("ucirc;", "\u{00FB}"),
    ("ugrave;", "\u{00F9}"),
    ("uml;", "\u{00A8}"),
    ("upsih;", "\u{03D2}"),
    ("upsilon;", "\u{03C5}"),
    ("uuml;", "\u{00FC}"),
    ("weierp;", "\u{2118}"),
    ("xi;", "\u{03BE}"),
    ("yacute;", "\u{00FD}"),
    ("yen;", "\u{00A5}"),
    ("yuml;", "\u{00FF}"),
    ("zeta;", "\u{03B6}"),
    ("zwj;", "\u{200D}"),
    ("zwnj;", "\u{200C}"),
];

/// Legacy named references that may appear without a trailing semicolon.
const LEGACY: &[&str] = &[
    "AElig", "AMP", "Aacute", "Acirc", "Agrave", "Aring", "Atilde", "Auml", "COPY", "Ccedil",
    "ETH", "Eacute", "Ecirc", "Egrave", "Euml", "GT", "Iacute", "Icirc", "Igrave", "Iuml", "LT",
    "Ntilde", "Oacute", "Ocirc", "Ograve", "Oslash", "Otilde", "Ouml", "QUOT", "REG", "THORN",
    "Uacute", "Ucirc", "Ugrave", "Uuml", "Yacute", "aacute", "acirc", "acute", "aelig", "agrave",
    "amp", "aring", "atilde", "auml", "brvbar", "ccedil", "cedil", "cent", "copy", "curren", "deg",
    "divide", "eacute", "ecirc", "egrave", "eth", "euml", "frac12", "frac14", "frac34", "gt",
    "iacute", "icirc", "iexcl", "igrave", "iquest", "iuml", "laquo", "lt", "macr", "micro",
    "middot", "nbsp", "not", "ntilde", "oacute", "ocirc", "ograve", "ordf", "ordm", "oslash",
    "otilde", "ouml", "para", "plusmn", "pound", "quot", "raquo", "reg", "sect", "shy", "sup1",
    "sup2", "sup3", "szlig", "thorn", "times", "trade", "uacute", "ucirc", "ugrave", "uml", "uuml",
    "yacute", "yen", "yuml",
];

const MAX_NAME_LEN: usize = 32;

fn lookup_named_without_semicolon(name: &str) -> Option<&'static str> {
    let mut key = String::with_capacity(name.len() + 1);
    key.push_str(name);
    key.push(';');
    let idx = NAMED
        .binary_search_by(|(k, _)| (*k).cmp(key.as_str()))
        .ok()?;
    NAMED.get(idx).map(|(_, v)| *v)
}

/// Attempts to decode a character reference starting at `amp_pos` (which must
/// point at `&`). On success the replacement is appended to `out` and the
/// number of consumed input bytes (including `&`, and `;` when consumed) is
/// returned. Returns `0` when the text is not a valid reference.
pub fn decode_into(input: &str, amp_pos: usize, in_attr: bool, out: &mut String) -> usize {
    let bytes = input.as_bytes();
    if bytes.get(amp_pos) != Some(&b'&') {
        return 0;
    }
    let start = amp_pos + 1;
    let Some(&first) = bytes.get(start) else {
        return 0;
    };
    if first == b'#' {
        return decode_numeric(bytes, amp_pos, out);
    }
    // Named character reference: read up to MAX_NAME_LEN ASCII alphanumerics.
    let mut end = start;
    while end < bytes.len() && end - start < MAX_NAME_LEN && bytes[end].is_ascii_alphanumeric() {
        end += 1;
    }
    if end == start {
        return 0;
    }
    if bytes.get(end) == Some(&b';') {
        if let Some(value) = lookup_named_without_semicolon(&input[start..end]) {
            out.push_str(value);
            return (end + 1) - amp_pos;
        }
    }
    // Legacy reference without semicolon: longest prefix match.
    let available = end - start;
    for len in (1..=available).rev() {
        let candidate = &input[start..start + len];
        if LEGACY.binary_search(&candidate).is_ok() {
            if in_attr {
                if let Some(&next) = bytes.get(start + len) {
                    if next == b'=' || next.is_ascii_alphanumeric() {
                        return 0;
                    }
                }
            }
            if let Some(value) = lookup_named_without_semicolon(candidate) {
                out.push_str(value);
                return (start + len) - amp_pos;
            }
        }
    }
    0
}

fn decode_numeric(bytes: &[u8], amp_pos: usize, out: &mut String) -> usize {
    let mut i = amp_pos + 2; // skip "&#"
    let Some(&next) = bytes.get(i) else {
        return 0;
    };
    let (base, start_digits) = if next == b'x' || next == b'X' {
        (16u32, i + 1)
    } else {
        (10u32, i)
    };
    i = start_digits;
    let mut value: u32 = 0;
    let mut overflow = false;
    let mut digits = 0usize;
    while let Some(&b) = bytes.get(i) {
        let digit = match b {
            b'0'..=b'9' => u32::from(b - b'0'),
            b'a'..=b'f' if base == 16 => u32::from(b - b'a') + 10,
            b'A'..=b'F' if base == 16 => u32::from(b - b'A') + 10,
            _ => break,
        };
        if digit >= base {
            break;
        }
        value = value.saturating_mul(base).saturating_add(digit);
        if value > 0x10_FFFF {
            overflow = true;
        }
        digits += 1;
        i += 1;
    }
    if digits == 0 {
        return 0;
    }
    let consumed = if bytes.get(i) == Some(&b';') {
        i + 1
    } else {
        i
    };
    let resolved = if overflow {
        '\u{FFFD}'
    } else {
        numeric_to_char(value)
    };
    out.push(resolved);
    consumed - amp_pos
}

fn numeric_to_char(value: u32) -> char {
    match value {
        0x00 => '\u{FFFD}',
        0x80..=0x9F => {
            c1_to_char(value).unwrap_or_else(|| char::from_u32(value).unwrap_or('\u{FFFD}'))
        }
        0xD800..=0xDFFF => '\u{FFFD}',
        0x110000..=u32::MAX => '\u{FFFD}',
        other => char::from_u32(other).unwrap_or('\u{FFFD}'),
    }
}

fn c1_to_char(value: u32) -> Option<char> {
    let mapped = match value {
        0x80 => 0x20AC,
        0x82 => 0x201A,
        0x83 => 0x0192,
        0x84 => 0x201E,
        0x85 => 0x2026,
        0x86 => 0x2020,
        0x87 => 0x2021,
        0x88 => 0x02C6,
        0x89 => 0x2030,
        0x8A => 0x0160,
        0x8B => 0x2039,
        0x8C => 0x0152,
        0x8E => 0x017D,
        0x91 => 0x2018,
        0x92 => 0x2019,
        0x93 => 0x201C,
        0x94 => 0x201D,
        0x95 => 0x2022,
        0x96 => 0x2013,
        0x97 => 0x2014,
        0x98 => 0x02DC,
        0x99 => 0x2122,
        0x9A => 0x0161,
        0x9B => 0x203A,
        0x9C => 0x0153,
        0x9E => 0x017E,
        0x9F => 0x0178,
        _ => return None,
    };
    char::from_u32(mapped)
}

#[cfg(test)]
pub(crate) fn named_table_size() -> usize {
    NAMED.len()
}

#[cfg(test)]
pub(crate) fn is_sorted() -> bool {
    NAMED.windows(2).all(|w| w[0].0 < w[1].0)
}

#[cfg(test)]
pub(crate) fn legacy_sorted() -> bool {
    LEGACY.windows(2).all(|w| w[0] < w[1])
}

#[cfg(test)]
pub(crate) fn legacy_values_exist() -> bool {
    LEGACY
        .iter()
        .all(|name| lookup_named_without_semicolon(name).is_some())
}
