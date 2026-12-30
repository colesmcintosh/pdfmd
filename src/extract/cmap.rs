//! Parser for the subset of CMap syntax used in PDF `ToUnicode` streams
//! and Type 0 `/Encoding` CMaps.
//!
//! Reference: Adobe Tech Note #5411 ("ToUnicode Mapping File Tutorial")
//! and Adobe Tech Note #5014 (CMap resources). ToUnicode needs
//! `beginbfchar` / `beginbfrange`; an encoding CMap needs `begincidchar` /
//! `begincidrange`. Both share `begincodespacerange` so we can learn
//! whether source codes are 1- or 2-byte.

use std::collections::HashMap;

use crate::pdf::syntax::{decode_hex_strict, is_ws, is_ws_or_delim};

/// Upper bound on the size of a single `beginbfrange` mapping. A malformed
/// CMap can declare `<0000> <FFFFFFFF>` which expands to ~4 billion entries
/// — without this cap we'd OOM cloning a `Vec`/`String` per iteration. The
/// largest legitimate range in practice is one Unicode plane (0x10000).
const MAX_BFRANGE_SIZE: u64 = 0x10000;

#[derive(Debug, Default, Clone)]
pub struct CMap {
    /// Width of source codes in bytes (1 for simple fonts, 2 for CID fonts).
    pub code_width: usize,
    map: HashMap<u32, String>,
}

impl CMap {
    pub fn lookup(&self, code: u32) -> Option<&str> {
        self.map.get(&code).map(String::as_str)
    }

    pub fn code_width(&self) -> usize {
        self.code_width.max(1)
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

/// Character-code → CID map from a Type 0 `/Encoding` CMap stream.
#[derive(Debug, Default, Clone)]
pub struct EncodingCMap {
    pub code_width: usize,
    map: HashMap<u32, u32>,
}

impl EncodingCMap {
    pub fn lookup(&self, code: u32) -> Option<u32> {
        self.map.get(&code).copied()
    }

    pub fn code_width(&self) -> usize {
        self.code_width.max(1)
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

/// Unicode encoding form of a predefined Adobe CJK CMap. Character codes
/// *are* Unicode, so extraction does not need the tables that map those
/// codes onto CIDs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnicodeCMap {
    /// UCS-2, two-byte BMP codes. Surrogate code units are not valid.
    Ucs2,
    Utf8,
    /// UTF-16BE. BMP codes are two bytes; supplementary planes are a
    /// four-byte surrogate pair.
    Utf16,
    Utf32,
}

impl UnicodeCMap {
    /// Nominal source-code width. UTF-16 supplementary codes and UTF-8
    /// multi-byte sequences are longer; callers that need the real length
    /// walk with [`walk_unicode_cmap`].
    pub fn code_width(self) -> usize {
        match self {
            Self::Utf8 => 1,
            Self::Ucs2 | Self::Utf16 => 2,
            Self::Utf32 => 4,
        }
    }
}

/// Classify a Type 0 `/Encoding` name as a predefined Unicode CJK CMap.
/// Names such as `GBK-EUC-H` need large CID tables and return `None`.
pub fn predefined_unicode_cmap(name: &[u8]) -> Option<UnicodeCMap> {
    if name.len() < 8 || !name.starts_with(b"Uni") {
        return None;
    }
    if !(name.ends_with(b"-H") || name.ends_with(b"-V")) {
        return None;
    }
    if name_contains(name, b"-UTF16-") {
        Some(UnicodeCMap::Utf16)
    } else if name_contains(name, b"-UTF32-") {
        Some(UnicodeCMap::Utf32)
    } else if name_contains(name, b"-UTF8-") {
        Some(UnicodeCMap::Utf8)
    } else if name_contains(name, b"-UCS2-") {
        Some(UnicodeCMap::Ucs2)
    } else {
        None
    }
}

fn name_contains(name: &[u8], needle: &[u8]) -> bool {
    name.windows(needle.len()).any(|w| w == needle)
}

/// Decode a showing-string whose character codes use a predefined Unicode
/// CMap. Invalid units and C0/C1 controls are skipped; the walk always
/// advances so a truncated sequence cannot stall extraction.
pub fn decode_predefined_unicode(kind: UnicodeCMap, bytes: &[u8], out: &mut String) {
    walk_unicode_cmap(kind, bytes, |ch, _| {
        if let Some(ch) = ch {
            if !ch.is_control() {
                out.push(ch);
            }
        }
    });
}

/// Invoke `on_code` once per character code. The scalar is `None` when the
/// code is truncated or not a Unicode scalar; `nbytes` is how far the walk
/// advanced and is always at least 1.
pub fn walk_unicode_cmap(
    kind: UnicodeCMap,
    bytes: &[u8],
    mut on_code: impl FnMut(Option<char>, usize),
) {
    let mut i = 0;
    while i < bytes.len() {
        let (ch, n) = next_unicode_cmap_unit(kind, &bytes[i..]);
        let n = n.max(1).min(bytes.len() - i);
        i += n;
        on_code(ch, n);
    }
}

fn next_unicode_cmap_unit(kind: UnicodeCMap, bytes: &[u8]) -> (Option<char>, usize) {
    match kind {
        UnicodeCMap::Ucs2 => next_ucs2(bytes),
        UnicodeCMap::Utf16 => next_utf16be(bytes),
        UnicodeCMap::Utf32 => next_utf32be(bytes),
        UnicodeCMap::Utf8 => next_utf8(bytes),
    }
}

fn next_ucs2(bytes: &[u8]) -> (Option<char>, usize) {
    if bytes.len() < 2 {
        return (None, bytes.len());
    }
    let unit = u16::from_be_bytes([bytes[0], bytes[1]]);
    // Surrogates are outside the UCS-2 codespace (`<0000>-<D7FF>`, `<E000>-<FFFF>`).
    if (0xD800..=0xDFFF).contains(&unit) {
        return (None, 2);
    }
    (char::from_u32(unit as u32), 2)
}

fn next_utf16be(bytes: &[u8]) -> (Option<char>, usize) {
    if bytes.len() < 2 {
        return (None, bytes.len());
    }
    let unit = u16::from_be_bytes([bytes[0], bytes[1]]);
    if (0xD800..=0xDBFF).contains(&unit) {
        if bytes.len() < 4 {
            return (None, bytes.len());
        }
        let low = u16::from_be_bytes([bytes[2], bytes[3]]);
        if (0xDC00..=0xDFFF).contains(&low) {
            let cp = 0x10000 + (((unit as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
            return (char::from_u32(cp), 4);
        }
        return (None, 2);
    }
    if (0xDC00..=0xDFFF).contains(&unit) {
        return (None, 2);
    }
    (char::from_u32(unit as u32), 2)
}

fn next_utf32be(bytes: &[u8]) -> (Option<char>, usize) {
    if bytes.len() < 4 {
        return (None, bytes.len());
    }
    let cp = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    (char::from_u32(cp), 4)
}

fn next_utf8(bytes: &[u8]) -> (Option<char>, usize) {
    let lead = bytes[0];
    let want = match lead {
        0x00..=0x7F => 1,
        0xC2..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF4 => 4,
        _ => return (None, 1),
    };
    if bytes.len() < want {
        return (None, bytes.len());
    }
    match std::str::from_utf8(&bytes[..want]) {
        Ok(s) => (s.chars().next(), want),
        Err(_) => (None, 1),
    }
}

/// Parse the body of a `ToUnicode` stream.
pub fn parse(data: &[u8]) -> CMap {
    let mut cmap = CMap {
        code_width: 1,
        map: HashMap::new(),
    };
    let tokens = tokenize(data);
    let mut i = 0;
    while i < tokens.len() {
        let Token::Keyword(kw) = &tokens[i] else {
            i += 1;
            continue;
        };
        i += 1;
        match kw.as_str() {
            "begincodespacerange" => {
                // Only the source-code width matters; the range itself doesn't.
                while in_block(&tokens, &mut i, "endcodespacerange") {
                    let Some((lo, _)) = take_hex_pair(&tokens, &mut i) else {
                        break;
                    };
                    cmap.code_width = cmap.code_width.max(lo.len());
                }
            }
            "beginbfchar" => {
                while in_block(&tokens, &mut i, "endbfchar") {
                    let Some((src, dst)) = take_hex_pair(&tokens, &mut i) else {
                        break;
                    };
                    if let (Some(code), Some(text)) = (bytes_to_u32(&src), utf16be_to_string(&dst))
                    {
                        cmap.map.insert(code, text);
                    }
                }
            }
            "beginbfrange" => {
                while in_block(&tokens, &mut i, "endbfrange") {
                    if !parse_bfrange_entry(&tokens, &mut i, &mut cmap) {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    cmap
}

/// Parse a Type 0 `/Encoding` CMap: codespace width plus `cidchar` /
/// `cidrange`. `bfchar` / `bfrange` in the same stream are ignored here;
/// callers that want those mappings run [`parse`] as well.
pub fn parse_encoding(data: &[u8]) -> EncodingCMap {
    let mut cmap = EncodingCMap {
        code_width: 1,
        map: HashMap::new(),
    };
    let tokens = tokenize(data);
    let mut i = 0;
    while i < tokens.len() {
        let Token::Keyword(kw) = &tokens[i] else {
            i += 1;
            continue;
        };
        i += 1;
        match kw.as_str() {
            "begincodespacerange" => {
                while in_block(&tokens, &mut i, "endcodespacerange") {
                    let Some((lo, _)) = take_hex_pair(&tokens, &mut i) else {
                        break;
                    };
                    cmap.code_width = cmap.code_width.max(lo.len());
                }
            }
            "begincidchar" => {
                while in_block(&tokens, &mut i, "endcidchar") {
                    let Some(src) = take_hex(&tokens, &mut i) else {
                        break;
                    };
                    let Some(cid) = take_cid(&tokens, &mut i) else {
                        break;
                    };
                    if let Some(code) = bytes_to_u32(&src) {
                        cmap.map.insert(code, cid);
                    }
                }
            }
            "begincidrange" => {
                while in_block(&tokens, &mut i, "endcidrange") {
                    if !parse_cidrange_entry(&tokens, &mut i, &mut cmap) {
                        break;
                    }
                }
            }
            "beginnotdefchar" => {
                while in_block(&tokens, &mut i, "endnotdefchar") {
                    if take_hex(&tokens, &mut i).is_none() || take_cid(&tokens, &mut i).is_none() {
                        break;
                    }
                }
            }
            "beginnotdefrange" => {
                while in_block(&tokens, &mut i, "endnotdefrange") {
                    if take_hex(&tokens, &mut i).is_none()
                        || take_hex(&tokens, &mut i).is_none()
                        || take_cid(&tokens, &mut i).is_none()
                    {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    cmap
}

fn parse_cidrange_entry(tokens: &[Token], i: &mut usize, cmap: &mut EncodingCMap) -> bool {
    let (Some(lo), Some(hi)) = (take_hex(tokens, i), take_hex(tokens, i)) else {
        return false;
    };
    let Some(start_cid) = take_cid(tokens, i) else {
        return false;
    };
    let (Some(lo_code), Some(hi_code)) = (bytes_to_u32(&lo), bytes_to_u32(&hi)) else {
        return true;
    };
    let oversized = hi_code < lo_code || (hi_code as u64 - lo_code as u64) >= MAX_BFRANGE_SIZE;
    if !oversized {
        for (offset, code) in (lo_code..=hi_code).enumerate() {
            cmap.map
                .insert(code, start_cid.saturating_add(offset as u32));
        }
    }
    true
}

fn take_cid(tokens: &[Token], i: &mut usize) -> Option<u32> {
    while let Some(tok) = tokens.get(*i) {
        match tok {
            Token::Number(n) if *n >= 0 => {
                *i += 1;
                // A CID wider than u32 is not a usable mapping. Stop the
                // block rather than truncating into a different character.
                return u32::try_from(*n).ok();
            }
            Token::Keyword(_) => return None,
            _ => *i += 1,
        }
    }
    None
}

/// Are we still inside a `begin…`/`end…` block? Consumes the terminator.
fn in_block(tokens: &[Token], i: &mut usize, end: &str) -> bool {
    match tokens.get(*i) {
        None => false,
        Some(Token::Keyword(k)) if k == end => {
            *i += 1;
            false
        }
        _ => true,
    }
}

/// One `<lo> <hi> <dst>` entry. Returns `false` when the block is malformed
/// and the caller should stop scanning it.
fn parse_bfrange_entry(tokens: &[Token], i: &mut usize, cmap: &mut CMap) -> bool {
    let (Some(lo), Some(hi)) = (take_hex(tokens, i), take_hex(tokens, i)) else {
        return false;
    };
    let (Some(lo_code), Some(hi_code)) = (bytes_to_u32(&lo), bytes_to_u32(&hi)) else {
        return true;
    };
    // Reject ranges that would iterate billions of times — a malformed CMap
    // could otherwise turn a few bytes of input into a DoS. The destination
    // payload is still consumed so the caller resumes at the next entry.
    let oversized = hi_code < lo_code || (hi_code as u64 - lo_code as u64) >= MAX_BFRANGE_SIZE;
    match tokens.get(*i) {
        Some(Token::Hex(dst)) => {
            let dst = dst.clone();
            *i += 1;
            // Sequential range: increment the final Unicode code point for
            // each source code in [lo, hi].
            if !oversized {
                for (offset, code) in (lo_code..=hi_code).enumerate() {
                    let mut shifted = dst.clone();
                    add_to_last_u16(&mut shifted, offset as u32);
                    if let Some(text) = utf16be_to_string(&shifted) {
                        cmap.map.insert(code, text);
                    }
                }
            }
        }
        Some(Token::ArrayStart) => {
            *i += 1;
            let mut entries: Vec<Vec<u8>> = Vec::new();
            while let Some(tok) = tokens.get(*i) {
                *i += 1;
                match tok {
                    Token::Hex(h) => entries.push(h.clone()),
                    Token::ArrayEnd => break,
                    _ => {}
                }
            }
            if !oversized {
                for (offset, code) in (lo_code..=hi_code).enumerate() {
                    let Some(text) = entries.get(offset).and_then(|b| utf16be_to_string(b)) else {
                        continue;
                    };
                    cmap.map.insert(code, text);
                }
            }
        }
        _ => *i += 1,
    }
    true
}

/// Convenience: consume the next hex string from the token stream.
fn take_hex(tokens: &[Token], i: &mut usize) -> Option<Vec<u8>> {
    while let Some(tok) = tokens.get(*i) {
        match tok {
            Token::Hex(bytes) => {
                let out = bytes.clone();
                *i += 1;
                return Some(out);
            }
            Token::Keyword(_) => return None, // hit a block end
            _ => *i += 1,
        }
    }
    None
}

/// Convenience: consume two consecutive hex strings (a `bfchar` entry).
fn take_hex_pair(tokens: &[Token], i: &mut usize) -> Option<(Vec<u8>, Vec<u8>)> {
    let a = take_hex(tokens, i)?;
    let b = take_hex(tokens, i)?;
    Some((a, b))
}

fn bytes_to_u32(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() || bytes.len() > 4 {
        return None;
    }
    let mut v: u32 = 0;
    for b in bytes {
        v = (v << 8) | *b as u32;
    }
    Some(v)
}

fn utf16be_to_string(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        return None;
    }
    // Some PDF producers emit a single byte as the destination of a bfchar.
    // Treat that as Latin-1.
    if bytes.len() == 1 {
        return Some((bytes[0] as char).to_string());
    }
    if bytes.len() % 2 != 0 {
        return None;
    }
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| u16::from_be_bytes([c[0], c[1]]))
        .collect();
    String::from_utf16(&units).ok()
}

fn add_to_last_u16(bytes: &mut [u8], offset: u32) {
    if bytes.len() < 2 {
        return;
    }
    let n = bytes.len();
    let last = (u16::from_be_bytes([bytes[n - 2], bytes[n - 1]]) as u32).wrapping_add(offset);
    let last = (last & 0xFFFF) as u16;
    let new_bytes = last.to_be_bytes();
    bytes[n - 2] = new_bytes[0];
    bytes[n - 1] = new_bytes[1];
}

#[derive(Debug, Clone)]
enum Token {
    Keyword(String),
    Hex(Vec<u8>),
    Number(i64),
    ArrayStart,
    ArrayEnd,
    /// Anything else we don't care about (names, strings).
    Other,
}

fn tokenize(data: &[u8]) -> Vec<Token> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < data.len() {
        let b = data[i];
        match b {
            _ if is_ws(b) => i += 1,
            b'%' => {
                // PostScript line comment.
                while i < data.len() && data[i] != b'\n' && data[i] != b'\r' {
                    i += 1;
                }
            }
            b'<' => {
                i += 1;
                // Skip dict literal `<<`.
                if i < data.len() && data[i] == b'<' {
                    i += 1;
                    out.push(Token::Other);
                    continue;
                }
                let start = i;
                while i < data.len() && data[i] != b'>' {
                    i += 1;
                }
                let hex = &data[start..i];
                if i < data.len() {
                    i += 1; // skip '>'
                }
                if let Some(bytes) = decode_hex_strict(hex) {
                    out.push(Token::Hex(bytes));
                } else {
                    out.push(Token::Other);
                }
            }
            b'>' => {
                i += 1;
                if i < data.len() && data[i] == b'>' {
                    i += 1; // dict literal `>>`
                    out.push(Token::Other);
                }
            }
            b'[' => {
                out.push(Token::ArrayStart);
                i += 1;
            }
            b']' => {
                out.push(Token::ArrayEnd);
                i += 1;
            }
            b'(' => {
                // Literal string: skip with paren balance.
                let mut depth = 1;
                i += 1;
                while i < data.len() && depth > 0 {
                    match data[i] {
                        b'\\' => i += 2,
                        b'(' => {
                            depth += 1;
                            i += 1;
                        }
                        b')' => {
                            depth -= 1;
                            i += 1;
                        }
                        _ => i += 1,
                    }
                }
                out.push(Token::Other);
            }
            b'/' => {
                // Name: `/Foo`.
                i += 1;
                while i < data.len() && !is_ws_or_delim(data[i]) {
                    i += 1;
                }
                out.push(Token::Other);
            }
            _ => {
                let start = i;
                while i < data.len() && !is_ws_or_delim(data[i]) {
                    i += 1;
                }
                // Stray `)`, `{`, `}`: consume so the loop always advances.
                if i == start {
                    i += 1;
                }
                let word = std::str::from_utf8(&data[start..i])
                    .unwrap_or("")
                    .to_string();
                if is_relevant_keyword(&word) {
                    out.push(Token::Keyword(word));
                } else if let Ok(n) = word.parse::<i64>() {
                    out.push(Token::Number(n));
                } else {
                    out.push(Token::Other);
                }
            }
        }
    }
    out
}

fn is_relevant_keyword(s: &str) -> bool {
    matches!(
        s,
        "begincodespacerange"
            | "endcodespacerange"
            | "beginbfchar"
            | "endbfchar"
            | "beginbfrange"
            | "endbfrange"
            | "begincidchar"
            | "endcidchar"
            | "begincidrange"
            | "endcidrange"
            | "beginnotdefchar"
            | "endnotdefchar"
            | "beginnotdefrange"
            | "endnotdefrange"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenizer_skips_stray_delimiters() {
        let cmap = parse(b") { } 1 beginbfchar <01> <0041> endbfchar");
        assert_eq!(cmap.lookup(0x01), Some("A"));
    }

    #[test]
    fn parses_bfchar() {
        let src = b"\
            2 beginbfchar
            <01> <0041>
            <02> <0042>
            endbfchar
        ";
        let cmap = parse(src);
        assert_eq!(cmap.lookup(0x01), Some("A"));
        assert_eq!(cmap.lookup(0x02), Some("B"));
    }

    #[test]
    fn parses_bfrange_sequential() {
        let src = b"\
            1 beginbfrange
            <10> <12> <0061>
            endbfrange
        ";
        let cmap = parse(src);
        assert_eq!(cmap.lookup(0x10), Some("a"));
        assert_eq!(cmap.lookup(0x11), Some("b"));
        assert_eq!(cmap.lookup(0x12), Some("c"));
    }

    #[test]
    fn bfrange_oversized_range_is_skipped_without_iterating() {
        // A range spanning the full 32-bit space would, naively, allocate
        // billions of entries. The guard should skip both the sequential
        // and array destination payloads, leaving the map empty without
        // hanging or OOMing.
        let src = b"\
            1 beginbfrange
            <0000> <FFFFFFFF> <0041>
            <0000> <FFFFFFFF> [<0042>]
            endbfrange
        ";
        let cmap = parse(src);
        assert_eq!(cmap.lookup(0x00), None);
        assert_eq!(cmap.lookup(0xFFFF_FFFF), None);
    }

    #[test]
    fn oversized_bfrange_with_unknown_destination_advances() {
        let src = b"\
            1 beginbfrange
            <0000> <FFFFFFFF> /SkipMe
            <01> <01> <0041>
            endbfrange
        ";
        let cmap = parse(src);
        assert_eq!(cmap.lookup(0x01), Some("A"));
    }

    #[test]
    fn parses_bfrange_array() {
        let src = b"\
            1 beginbfrange
            <20> <22> [<0058> <0059> <005A>]
            endbfrange
        ";
        let cmap = parse(src);
        assert_eq!(cmap.lookup(0x20), Some("X"));
        assert_eq!(cmap.lookup(0x21), Some("Y"));
        assert_eq!(cmap.lookup(0x22), Some("Z"));
    }

    #[test]
    fn bfrange_array_shorter_than_range_leaves_tail_unmapped() {
        let src = b"\
            1 beginbfrange
            <20> <22> [<0058>]
            endbfrange
        ";
        let cmap = parse(src);
        assert_eq!(cmap.lookup(0x20), Some("X"));
        assert!(cmap.lookup(0x21).is_none());
        assert!(cmap.lookup(0x22).is_none());
    }

    #[test]
    fn picks_up_codespace_width() {
        let src = b"\
            1 begincodespacerange
            <0000> <FFFF>
            endcodespacerange
        ";
        let cmap = parse(src);
        assert_eq!(cmap.code_width, 2);
    }

    #[test]
    fn ligature_mapping() {
        // bfchar value with multiple UTF-16 units (the 'fi' ligature).
        let src = b"\
            1 beginbfchar
            <01> <00660069>
            endbfchar
        ";
        let cmap = parse(src);
        assert_eq!(cmap.lookup(0x01), Some("fi"));
    }

    #[test]
    fn bytes_to_u32_rejects_empty_and_overlong() {
        assert!(bytes_to_u32(&[]).is_none());
        assert!(bytes_to_u32(&[0u8; 5]).is_none());
        assert_eq!(bytes_to_u32(&[0x01, 0x02]), Some(0x0102));
    }

    #[test]
    fn utf16be_to_string_handles_each_length_case() {
        assert!(utf16be_to_string(&[]).is_none());
        // Single byte treated as Latin-1.
        assert_eq!(utf16be_to_string(&[0x41]).as_deref(), Some("A"));
        // Odd length > 1 is invalid.
        assert!(utf16be_to_string(&[0x00, 0x41, 0x42]).is_none());
        // Valid 4-byte UTF-16 surrogate pair (U+1F600).
        let smile = [0xD8, 0x3D, 0xDE, 0x00];
        assert!(utf16be_to_string(&smile).is_some());
        // Lone high surrogate is invalid.
        let bad = [0xD8, 0x00, 0x00, 0x41];
        assert!(utf16be_to_string(&bad).is_none());
    }

    #[test]
    fn add_to_last_u16_is_no_op_for_short_buffers() {
        let mut bytes = vec![0x10];
        add_to_last_u16(&mut bytes, 5);
        assert_eq!(bytes, vec![0x10]);
        // With 2 bytes, the last u16 should be incremented.
        let mut bytes = vec![0x00, 0x10];
        add_to_last_u16(&mut bytes, 5);
        assert_eq!(bytes, vec![0x00, 0x15]);
        // Overflow wraps mod 2^16.
        let mut bytes = vec![0xFF, 0xFF];
        add_to_last_u16(&mut bytes, 1);
        assert_eq!(bytes, vec![0x00, 0x00]);
    }

    #[test]
    fn codespace_width_detects_two_byte_codes() {
        let src = b"1 begincodespacerange <0000> <FFFF> endcodespacerange";
        let cmap = parse(src);
        assert_eq!(cmap.code_width(), 2);
    }

    #[test]
    fn unrecognized_keywords_are_skipped() {
        // CIDInit/PostScript noise before the real data must not throw the
        // parser off course.
        let src = b"\
            /CIDInit /ProcSet findresource begin 12 dict begin begincmap
            1 beginbfchar
            <01> <0041>
            endbfchar
            endcmap end end
        ";
        let cmap = parse(src);
        assert_eq!(cmap.lookup(0x01), Some("A"));
    }

    #[test]
    fn comments_and_literal_strings_are_ignored() {
        let src = b"\
            % a comment line
            (a literal string)
            /Name 1
            1 beginbfchar
            <02> <0042>
            endbfchar
        ";
        let cmap = parse(src);
        assert_eq!(cmap.lookup(0x02), Some("B"));
    }

    #[test]
    fn bfchar_unterminated_block_bails_cleanly() {
        let src = b"1 beginbfchar <01>";
        let cmap = parse(src);
        // We at least don't panic; the lone hex without a destination is
        // discarded.
        assert!(cmap.lookup(0x01).is_none());
    }

    #[test]
    fn bfrange_with_non_hex_destination_falls_through() {
        // Destination isn't a hex string or array — parser should advance
        // past the `lo hi` pair without inserting anything.
        let src = b"\
            1 beginbfrange
            <10> <12> /SomeName
            endbfrange
        ";
        let cmap = parse(src);
        assert!(cmap.lookup(0x10).is_none());
    }

    #[test]
    fn bfrange_unterminated_lo_or_hi_bails() {
        // Missing the `hi` half.
        let src = b"1 beginbfrange <10>";
        let cmap = parse(src);
        assert!(cmap.lookup(0x10).is_none());
        // Missing both halves.
        let src = b"1 beginbfrange";
        let _ = parse(src);
    }

    #[test]
    fn bfrange_array_with_array_inner_skips_unknown_tokens() {
        // Array body with stray hex strings + an unknown token; the parser
        // should still pick up the hex strings in order.
        let src = b"\
            1 beginbfrange
            <20> <21> [/Skip <0041> <0042>]
            endbfrange
        ";
        let cmap = parse(src);
        // Only 2 entries because the skipped name pushes the alignment.
        assert!(cmap.lookup(0x20).is_some());
    }

    #[test]
    fn codespace_with_unterminated_pair_bails() {
        let src = b"1 begincodespacerange <00>";
        // Should not panic.
        let _ = parse(src);
    }

    #[test]
    fn bfchar_with_oversized_source_code_skips_entry() {
        // Source code is 5 bytes (>4) so bytes_to_u32 returns None and the
        // bfchar entry is silently dropped.
        let src = b"1 beginbfchar <0102030405> <0041> endbfchar";
        let cmap = parse(src);
        assert!(cmap.lookup(0x01).is_none());
    }

    #[test]
    fn bfrange_with_array_continuing_on_bad_codes() {
        // bfrange where the source range bytes are too long → bytes_to_u32
        // returns None, and we `continue` the loop without inserting.
        let src = b"1 beginbfrange <0102030405> <0102030406> [<0041>] endbfrange";
        let cmap = parse(src);
        assert!(cmap.lookup(0x01).is_none());
    }

    #[test]
    fn decode_hex_skips_whitespace_and_pads_odd_nibble() {
        // Whitespace inside the hex string is ignored, and a trailing odd
        // nibble is padded with zero.
        let src = b"1 beginbfchar <0 1> <004 1> endbfchar";
        let cmap = parse(src);
        // bytes_to_u32(<01>) = 1 → mapping should land for code 1.
        assert!(cmap.lookup(1).is_some());
    }

    #[test]
    fn hex_digit_uppercase_and_lowercase() {
        let src = b"1 beginbfchar <0a> <00aF> endbfchar";
        let cmap = parse(src);
        // 0x0A → U+00AF = MACRON.
        assert_eq!(cmap.lookup(0x0A), Some("\u{00AF}"));
    }

    #[test]
    fn cmap_dict_literal_inside_token_stream_is_skipped() {
        // CMap producers commonly include `<<` / `>>` dict literals
        // surrounding their bfchar tables. The parser should walk past
        // them without confusing them for hex strings.
        let src = b"<</Some/Dict>> 1 beginbfchar <03> <0043> endbfchar";
        let cmap = parse(src);
        assert_eq!(cmap.lookup(0x03), Some("C"));
    }

    #[test]
    fn tokenizer_handles_stray_close_dict() {
        // A `>>` without an opening `<<` is just emitted as Other and the
        // parser keeps going.
        let src = b">> 1 beginbfchar <04> <0044> endbfchar";
        let cmap = parse(src);
        assert_eq!(cmap.lookup(0x04), Some("D"));
    }

    #[test]
    fn tokenizer_handles_literal_strings_with_escapes_and_parens() {
        // Literal strings inside a CMap should be skipped even when they
        // contain backslash escapes and nested parens.
        let src = b"(escape\\)test) 1 beginbfchar <05> <0045> endbfchar";
        let cmap = parse(src);
        assert_eq!(cmap.lookup(0x05), Some("E"));
    }

    #[test]
    fn bfrange_with_lonely_lo_bails() {
        // Only the `lo` hex is provided — the second take_hex returns None.
        let src = b"1 beginbfrange <01> endbfrange";
        let _ = parse(src);
    }

    #[test]
    fn bfrange_followed_by_unexpected_keyword_breaks_loop() {
        // Right after `beginbfrange` we drop another block-opening
        // keyword, which take_hex(lo) treats as Keyword(not-our-end) →
        // returns None → break out of the bfrange loop.
        let src = b"1 beginbfrange beginbfchar <01> <0041> endbfchar";
        let cmap = parse(src);
        // The bfchar entry still landed.
        assert_eq!(cmap.lookup(0x01), Some("A"));
    }

    #[test]
    fn bfrange_with_hi_keyword_breaks_loop() {
        // Lo parses, but hi resolves to a keyword — second take_hex
        // returns None and we break.
        let src = b"1 beginbfrange <01> beginbfchar <02> <0042> endbfchar";
        let cmap = parse(src);
        assert_eq!(cmap.lookup(0x02), Some("B"));
    }

    #[test]
    fn bfchar_with_only_one_hex_breaks_loop() {
        // The pair half fails for the second token → take_hex_pair
        // returns None → break.
        let src = b"1 beginbfchar <01> beginbfrange <02> <02> <0042> endbfrange";
        let cmap = parse(src);
        assert_eq!(cmap.lookup(0x02), Some("B"));
    }

    #[test]
    fn codespace_with_keyword_in_pair_breaks_loop() {
        let src = b"1 begincodespacerange <00> beginbfchar <01> <0041> endbfchar";
        let cmap = parse(src);
        assert_eq!(cmap.lookup(0x01), Some("A"));
    }

    #[test]
    fn cmap_tokenizer_handles_non_hex_string() {
        // The `<XY>` style: tokenizer sees a `<...>` but decode_hex fails
        // → emit Token::Other instead of Hex.
        let src = b"<XY> 1 beginbfchar <01> <0041> endbfchar";
        let cmap = parse(src);
        assert_eq!(cmap.lookup(0x01), Some("A"));
    }

    #[test]
    fn cmap_tokenizer_handles_unterminated_hex_string() {
        // Hex string at EOF without a closing `>` — the `if i < data.len()`
        // arm skips past the (missing) close.
        let src = b"<41";
        let _ = parse(src);
    }

    #[test]
    fn cmap_tokenizer_handles_nested_literal_string_parens() {
        // Literal string with nested parens exercises the depth increment.
        let src = b"(outer(inner)outer) 1 beginbfchar <02> <0042> endbfchar";
        let cmap = parse(src);
        assert_eq!(cmap.lookup(0x02), Some("B"));
    }

    #[test]
    fn parse_encoding_cidchar_and_cidrange() {
        let src = b"\
            1 begincodespacerange
            <0000> <FFFF>
            endcodespacerange
            2 begincidchar
            <0001> 10
            <0002> 11
            endcidchar
            1 begincidrange
            <0010> <0012> 20
            endcidrange
        ";
        let cmap = parse_encoding(src);
        assert_eq!(cmap.code_width(), 2);
        assert_eq!(cmap.lookup(0x0001), Some(10));
        assert_eq!(cmap.lookup(0x0002), Some(11));
        assert_eq!(cmap.lookup(0x0010), Some(20));
        assert_eq!(cmap.lookup(0x0011), Some(21));
        assert_eq!(cmap.lookup(0x0012), Some(22));
        assert!(cmap.lookup(0x0003).is_none());
        assert!(!cmap.is_empty());
    }

    #[test]
    fn parse_encoding_skips_cid_wider_than_u32() {
        let src = b"\
            1 begincidchar
            <0001> 4294967296
            <0002> 11
            endcidchar
        ";
        let cmap = parse_encoding(src);
        assert!(cmap.lookup(0x0001).is_none());
        assert!(cmap.lookup(0x0002).is_none());
    }

    #[test]
    fn parse_encoding_skips_notdef_and_oversized_ranges() {
        let src = b"\
            1 beginnotdefchar
            <0000> 0
            endnotdefchar
            1 beginnotdefrange
            <00f0> <00f2> 0
            endnotdefrange
            1 begincidrange
            <0000> <FFFFFFFF> 1
            <0005> <0005> 7
            endcidrange
        ";
        let cmap = parse_encoding(src);
        assert!(cmap.lookup(0).is_none());
        assert_eq!(cmap.lookup(0x0005), Some(7));
    }

    #[test]
    fn parse_encoding_unterminated_cidchar_bails() {
        let cmap = parse_encoding(b"1 begincidchar <0001>");
        assert!(cmap.is_empty());
        let cmap = parse_encoding(b"1 begincidrange <0001> <0002>");
        assert!(cmap.is_empty());
        let cmap = parse_encoding(b"1 beginnotdefchar <0001>");
        assert!(cmap.is_empty());
        let cmap = parse_encoding(b"1 beginnotdefrange <0001> <0002>");
        assert!(cmap.is_empty());
    }

    #[test]
    fn cmap_is_empty_tracks_bf_mappings() {
        assert!(parse(b"1 begincodespacerange <00> <ff> endcodespacerange").is_empty());
        assert!(!parse(b"1 beginbfchar <01> <0041> endbfchar").is_empty());
    }

    #[test]
    fn predefined_unicode_cmap_classifies_adobe_names() {
        assert_eq!(
            predefined_unicode_cmap(b"UniGB-UCS2-H"),
            Some(UnicodeCMap::Ucs2)
        );
        assert_eq!(
            predefined_unicode_cmap(b"UniGB-UCS2-V"),
            Some(UnicodeCMap::Ucs2)
        );
        assert_eq!(
            predefined_unicode_cmap(b"UniJIS-UCS2-HW-H"),
            Some(UnicodeCMap::Ucs2)
        );
        assert_eq!(
            predefined_unicode_cmap(b"UniJIS-UTF16-H"),
            Some(UnicodeCMap::Utf16)
        );
        assert_eq!(
            predefined_unicode_cmap(b"UniCNS-UTF16-V"),
            Some(UnicodeCMap::Utf16)
        );
        assert_eq!(
            predefined_unicode_cmap(b"UniKS-UTF16-H"),
            Some(UnicodeCMap::Utf16)
        );
        assert_eq!(
            predefined_unicode_cmap(b"UniGB-UTF32-H"),
            Some(UnicodeCMap::Utf32)
        );
        assert_eq!(
            predefined_unicode_cmap(b"UniJISX0213-UTF32-V"),
            Some(UnicodeCMap::Utf32)
        );
        assert_eq!(
            predefined_unicode_cmap(b"UniGB-UTF8-H"),
            Some(UnicodeCMap::Utf8)
        );
        assert_eq!(
            predefined_unicode_cmap(b"UniJIS2004-UTF16-H"),
            Some(UnicodeCMap::Utf16)
        );
        // Table-based CJK CMaps and Identity encodings are not Unicode forms.
        assert_eq!(predefined_unicode_cmap(b"GBK-EUC-H"), None);
        assert_eq!(predefined_unicode_cmap(b"GB-EUC-H"), None);
        assert_eq!(predefined_unicode_cmap(b"90ms-RKSJ-H"), None);
        assert_eq!(predefined_unicode_cmap(b"ETen-B5-H"), None);
        assert_eq!(predefined_unicode_cmap(b"KSCms-UHC-H"), None);
        assert_eq!(predefined_unicode_cmap(b"Identity-H"), None);
        assert_eq!(predefined_unicode_cmap(b"UniGB-UCS2"), None);
        assert_eq!(predefined_unicode_cmap(b"UniGB-UCS2-X"), None);
        assert_eq!(UnicodeCMap::Ucs2.code_width(), 2);
        assert_eq!(UnicodeCMap::Utf16.code_width(), 2);
        assert_eq!(UnicodeCMap::Utf32.code_width(), 4);
        assert_eq!(UnicodeCMap::Utf8.code_width(), 1);
    }

    fn decode_unicode(kind: UnicodeCMap, bytes: &[u8]) -> String {
        let mut out = String::new();
        decode_predefined_unicode(kind, bytes, &mut out);
        out
    }

    #[test]
    fn ucs2_decodes_bmp_and_skips_surrogates_controls_and_truncation() {
        // 'A', 中 (U+4E2D), C0 NUL skipped, truncated trailing byte ignored.
        assert_eq!(
            decode_unicode(
                UnicodeCMap::Ucs2,
                &[0x00, 0x41, 0x4E, 0x2D, 0x00, 0x00, 0x4E]
            ),
            "A中"
        );
        // High surrogate is not a UCS-2 scalar.
        assert_eq!(
            decode_unicode(UnicodeCMap::Ucs2, &[0xD8, 0x42, 0xDF, 0xB7]),
            ""
        );
    }

    #[test]
    fn utf16be_decodes_bmp_and_surrogate_pairs() {
        // 你好 + 𠮷 (U+20BB7 as D842 DFB7)
        assert_eq!(
            decode_unicode(
                UnicodeCMap::Utf16,
                &[0x4F, 0x60, 0x59, 0x7D, 0xD8, 0x42, 0xDF, 0xB7]
            ),
            "你好𠮷"
        );
        // Unpaired high surrogate, then 'A'.
        assert_eq!(
            decode_unicode(UnicodeCMap::Utf16, &[0xD8, 0x42, 0x00, 0x41]),
            "A"
        );
        // Unpaired low surrogate is skipped.
        assert_eq!(
            decode_unicode(UnicodeCMap::Utf16, &[0xDC, 0x00, 0x00, 0x42]),
            "B"
        );
        // Truncated surrogate pair at end of string.
        assert_eq!(decode_unicode(UnicodeCMap::Utf16, &[0xD8, 0x42, 0xDF]), "");
        // Truncated BMP unit.
        assert_eq!(decode_unicode(UnicodeCMap::Utf16, &[0x00]), "");
    }

    #[test]
    fn utf32be_decodes_supplementary_scalars() {
        assert_eq!(
            decode_unicode(
                UnicodeCMap::Utf32,
                &[0x00, 0x00, 0x4E, 0x2D, 0x00, 0x02, 0x0B, 0xB7]
            ),
            "中𠮷"
        );
        // Not a scalar, then truncated tail.
        assert_eq!(
            decode_unicode(UnicodeCMap::Utf32, &[0x00, 0x11, 0x00, 0x00, 0x00, 0x00]),
            ""
        );
    }

    #[test]
    fn utf8_decodes_multibyte_and_skips_invalid_leads() {
        assert_eq!(
            decode_unicode(UnicodeCMap::Utf8, "A中𠮷".as_bytes()),
            "A中𠮷"
        );
        // Lone continuation, overlong-looking lead 0xC0, truncated 3-byte seq.
        assert_eq!(
            decode_unicode(UnicodeCMap::Utf8, &[0x80, 0xC0, b'A', 0xE4, 0xB8]),
            "A"
        );
        // Invalid continuation after a 2-byte lead: skip the lead, keep 'A'.
        assert_eq!(decode_unicode(UnicodeCMap::Utf8, &[0xC2, b'A']), "A");
        // C0 control skipped.
        assert_eq!(decode_unicode(UnicodeCMap::Utf8, &[0x00, b'Z']), "Z");
    }

    #[test]
    fn walk_unicode_cmap_counts_every_code_including_skipped() {
        let mut n = 0;
        walk_unicode_cmap(UnicodeCMap::Utf16, &[0x00, 0x41, 0xD8, 0x42], |_, _| {
            n += 1;
        });
        assert_eq!(n, 2);
    }
}
