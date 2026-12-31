//! Streaming parser for PDF content streams.
//!
//! Replaces `lopdf::content::Content::decode`. The latter materialises every
//! operator and its operands into heap-allocated `String` / `Vec<Object>`
//! values up front, even for operators we ignore (path painting, colour,
//! graphics state). At ~12 000 operators for a typical paper PDF that
//! dominates extraction cost.
//!
//! This parser walks the byte stream once and yields one `Token` at a time.
//! Names and clean literal strings are returned as borrowed slices of the
//! input; only escaped literal strings and hex strings allocate.
//!
//! Out of scope: rendering state, graphics paths, encryption, anything not
//! needed by the text extractor. Tokens for those operators are still
//! produced — the caller discards them on dispatch.

use std::borrow::Cow;

use crate::pdf::syntax::{
    decode_hex, is_delim, is_ws, is_ws_or_delim, simple_escape,
    skip_ws_and_comments as skip_ws_comments,
};

pub struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
    /// `/MCID` captured from the last skipped `<< >>` dict, consumed by `BDC`.
    pub pending_mcid: Option<u32>,
    /// `/ActualText` from the last skipped dict, already decoded to Unicode.
    pub pending_actual_text: Option<String>,
    /// `/Alt` from the last skipped dict, already decoded to Unicode.
    pub pending_alt: Option<String>,
}

#[derive(Debug)]
pub enum Token<'a> {
    /// Numeric operand (integer or real, collapsed to f32).
    Num(f32),
    /// A `/Name`, returned without the leading slash.
    Name(&'a [u8]),
    /// A literal `(...)` or hex `<...>` string, decoded into raw bytes. Most
    /// common-case literals contain no escapes, so they stay borrowed.
    Str(Cow<'a, [u8]>),
    ArrayStart,
    ArrayEnd,
    /// Any keyword the tokenizer doesn't recognise as a literal — this is
    /// where the consumer sees `Tj`, `TJ`, `Tf`, etc.
    Op(&'a [u8]),
    Eof,
}

impl<'a> Parser<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            pos: 0,
            pending_mcid: None,
            pending_actual_text: None,
            pending_alt: None,
        }
    }

    pub fn next_token(&mut self) -> Token<'a> {
        self.skip_ws_and_comments();
        let Some(&b) = self.bytes.get(self.pos) else {
            return Token::Eof;
        };
        match b {
            b'(' => {
                self.pos += 1;
                self.read_literal_string()
            }
            b'<' => {
                self.pos += 1;
                if self.bytes.get(self.pos) == Some(&b'<') {
                    // Dict literal `<<` — defensive: shouldn't appear in
                    // content streams, but skip to the matching `>>` so we
                    // don't tokenize its innards as operands.
                    self.pos += 1;
                    self.skip_dict();
                    return self.next_token();
                }
                self.read_hex_string()
            }
            b'>' => {
                // Stray `>>` from a stripped dict literal. Skip and resync.
                self.pos += 1;
                if self.bytes.get(self.pos) == Some(&b'>') {
                    self.pos += 1;
                }
                self.next_token()
            }
            b'[' => {
                self.pos += 1;
                Token::ArrayStart
            }
            b']' => {
                self.pos += 1;
                Token::ArrayEnd
            }
            b'/' => {
                self.pos += 1;
                self.read_name()
            }
            b'+' | b'-' | b'.' | b'0'..=b'9' => self.read_number_or_keyword(),
            _ => self.read_keyword(),
        }
    }

    /// Skip past an inline-image data block. After the caller consumes the
    /// `BI` and `ID` operators, the raw image bytes follow until a closing
    /// `EI` operator at a token boundary. Naively tokenizing those bytes
    /// would emit garbage (and likely misparse parentheses inside the image
    /// data as strings) so the caller asks us to fast-forward.
    pub fn skip_inline_image(&mut self) {
        let bytes = self.bytes;
        let mut i = self.pos;
        while i + 2 <= bytes.len() {
            // Look for ws+"EI"+ws (or EOF) — that's the operator boundary.
            if is_ws(bytes[i]) && bytes[i + 1] == b'E' && bytes.get(i + 2) == Some(&b'I') {
                let after = bytes.get(i + 3);
                if after.is_none() || matches!(after.copied(), Some(c) if is_ws(c) || is_delim(c)) {
                    self.pos = i + 3;
                    return;
                }
            }
            i += 1;
        }
        // Unterminated — bail to end of stream.
        self.pos = bytes.len();
    }

    fn skip_ws_and_comments(&mut self) {
        skip_ws_comments(self.bytes, &mut self.pos);
    }

    fn read_name(&mut self) -> Token<'a> {
        let start = self.pos;
        while let Some(&b) = self.bytes.get(self.pos) {
            if is_ws_or_delim(b) {
                break;
            }
            self.pos += 1;
        }
        Token::Name(&self.bytes[start..self.pos])
    }

    fn read_keyword(&mut self) -> Token<'a> {
        let start = self.pos;
        while let Some(&b) = self.bytes.get(self.pos) {
            if is_ws_or_delim(b) {
                break;
            }
            self.pos += 1;
        }
        // A stray delimiter (`)`, `{`, `}`) is not a token start; consume it
        // so the caller always makes progress.
        if self.pos == start {
            self.pos += 1;
        }
        Token::Op(&self.bytes[start..self.pos])
    }

    fn read_number_or_keyword(&mut self) -> Token<'a> {
        let start = self.pos;
        if matches!(self.bytes[self.pos], b'+' | b'-') {
            self.pos += 1;
        }
        let int_start = self.pos;
        while let Some(&b) = self.bytes.get(self.pos) {
            if !b.is_ascii_digit() {
                break;
            }
            self.pos += 1;
        }
        let mut has_digits = self.pos > int_start;
        if self.bytes.get(self.pos) == Some(&b'.') {
            self.pos += 1;
            let frac_start = self.pos;
            while let Some(&b) = self.bytes.get(self.pos) {
                if !b.is_ascii_digit() {
                    break;
                }
                self.pos += 1;
            }
            has_digits |= self.pos > frac_start;
        }
        // Either the leading char wasn't really a number (e.g. just `+` or
        // `.`) or the run kept going into letters (e.g. `10x`, which would
        // make the whole thing a single bizarre keyword). Restart as keyword.
        let next = self.bytes.get(self.pos).copied();
        let at_boundary = next.is_none() || matches!(next, Some(b) if is_ws_or_delim(b));
        if !has_digits || !at_boundary {
            self.pos = start;
            return self.read_keyword();
        }
        Token::Num(parse_content_number(&self.bytes[start..self.pos]))
    }

    fn read_literal_string(&mut self) -> Token<'a> {
        let start = self.pos;
        let mut depth: i32 = 1;
        let mut has_escape = false;
        while let Some(&b) = self.bytes.get(self.pos) {
            match b {
                b'(' => {
                    depth += 1;
                    self.pos += 1;
                }
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        let end = self.pos;
                        self.pos += 1;
                        let raw = &self.bytes[start..end];
                        return if has_escape {
                            Token::Str(Cow::Owned(unescape_literal(raw)))
                        } else {
                            Token::Str(Cow::Borrowed(raw))
                        };
                    }
                    self.pos += 1;
                }
                b'\\' => {
                    has_escape = true;
                    self.pos += 1;
                    if self.pos < self.bytes.len() {
                        self.pos += 1;
                    }
                }
                _ => self.pos += 1,
            }
        }
        // Unterminated string — keep what we have. Better to return partial
        // text than to error out and lose the whole page.
        Token::Str(Cow::Borrowed(&self.bytes[start..self.pos]))
    }

    fn read_hex_string(&mut self) -> Token<'a> {
        let start = self.pos;
        while let Some(&b) = self.bytes.get(self.pos) {
            if b == b'>' {
                break;
            }
            self.pos += 1;
        }
        let raw = &self.bytes[start..self.pos];
        if self.bytes.get(self.pos) == Some(&b'>') {
            self.pos += 1;
        }
        Token::Str(Cow::Owned(decode_hex(raw)))
    }

    fn skip_dict(&mut self) {
        let start = self.pos;
        let mut depth: i32 = 1;
        while depth > 0 && self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b'(' => {
                    self.pos += 1;
                    skip_literal_string(self.bytes, &mut self.pos);
                }
                b'<' if self.bytes.get(self.pos + 1) == Some(&b'<') => {
                    depth += 1;
                    self.pos += 2;
                }
                b'<' => {
                    self.pos += 1;
                    skip_hex_string(self.bytes, &mut self.pos);
                }
                b'>' if self.bytes.get(self.pos + 1) == Some(&b'>') => {
                    depth -= 1;
                    self.pos += 2;
                }
                b'%' => skip_comment(self.bytes, &mut self.pos),
                _ => self.pos += 1,
            }
        }
        let dict = &self.bytes[start..self.pos];
        self.pending_mcid = find_mcid(dict);
        self.pending_actual_text = find_dict_text(dict, b"/ActualText");
        self.pending_alt = find_dict_text(dict, b"/Alt");
    }
}

fn skip_literal_string(bytes: &[u8], pos: &mut usize) {
    let mut depth: i32 = 1;
    while let Some(&b) = bytes.get(*pos) {
        match b {
            b'(' => {
                depth += 1;
                *pos += 1;
            }
            b')' => {
                depth -= 1;
                *pos += 1;
                if depth == 0 {
                    return;
                }
            }
            b'\\' => {
                *pos += 1;
                if *pos < bytes.len() {
                    *pos += 1;
                }
            }
            _ => *pos += 1,
        }
    }
}

fn skip_hex_string(bytes: &[u8], pos: &mut usize) {
    while let Some(&b) = bytes.get(*pos) {
        *pos += 1;
        if b == b'>' {
            return;
        }
    }
}

fn skip_comment(bytes: &[u8], pos: &mut usize) {
    while let Some(&b) = bytes.get(*pos) {
        *pos += 1;
        if b == b'\n' || b == b'\r' {
            return;
        }
    }
}

fn find_dict_text(bytes: &[u8], needle: &[u8]) -> Option<String> {
    let mut i = 0;
    while i + needle.len() <= bytes.len() {
        match bytes[i] {
            b'(' => {
                i += 1;
                skip_literal_string(bytes, &mut i);
            }
            b'<' if bytes.get(i + 1) != Some(&b'<') => {
                i += 1;
                skip_hex_string(bytes, &mut i);
            }
            b'%' => skip_comment(bytes, &mut i),
            _ if bytes[i..].starts_with(needle) && name_boundary(bytes, i + needle.len()) => {
                let mut j = i + needle.len();
                while j < bytes.len() && is_ws(bytes[j]) {
                    j += 1;
                }
                let raw = parse_pdf_string(bytes, &mut j)?;
                return Some(decode_pdf_text_string(&raw));
            }
            _ => i += 1,
        }
    }
    None
}

fn name_boundary(bytes: &[u8], i: usize) -> bool {
    match bytes.get(i) {
        None => true,
        Some(&b) => is_ws_or_delim(b),
    }
}

fn parse_pdf_string(bytes: &[u8], pos: &mut usize) -> Option<Vec<u8>> {
    match bytes.get(*pos).copied()? {
        b'(' => {
            *pos += 1;
            let start = *pos;
            let mut depth: i32 = 1;
            let mut has_escape = false;
            while let Some(&b) = bytes.get(*pos) {
                match b {
                    b'(' => {
                        depth += 1;
                        *pos += 1;
                    }
                    b')' => {
                        depth -= 1;
                        if depth == 0 {
                            let raw = &bytes[start..*pos];
                            *pos += 1;
                            return Some(if has_escape {
                                unescape_literal(raw)
                            } else {
                                raw.to_vec()
                            });
                        }
                        *pos += 1;
                    }
                    b'\\' => {
                        has_escape = true;
                        *pos += 1;
                        if *pos < bytes.len() {
                            *pos += 1;
                        }
                    }
                    _ => *pos += 1,
                }
            }
            Some(bytes[start..].to_vec())
        }
        b'<' if bytes.get(*pos + 1) != Some(&b'<') => {
            *pos += 1;
            let start = *pos;
            while let Some(&b) = bytes.get(*pos) {
                if b == b'>' {
                    break;
                }
                *pos += 1;
            }
            let raw = decode_hex(&bytes[start..*pos]);
            if bytes.get(*pos) == Some(&b'>') {
                *pos += 1;
            }
            Some(raw)
        }
        _ => None,
    }
}

/// PDF text string: UTF-16BE with BOM, otherwise PDFDocEncoding.
pub(super) fn decode_pdf_text_string(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        if let Some(ch) = pdf_doc_char(b) {
            out.push(ch);
        }
    }
    out
}

fn pdf_doc_char(byte: u8) -> Option<char> {
    let cp = PDF_DOC_ENCODING[byte as usize];
    if cp == 0 && byte != 0 {
        None
    } else {
        char::from_u32(u32::from(cp))
    }
}

/// ISO 32000 PDFDocEncoding. `0` marks an undefined code except for NUL.
const PDF_DOC_ENCODING: [u16; 256] = [
    0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, // 00
    0x0000, 0x0009, 0x000A, 0x0000, 0x0000, 0x000D, 0x0000, 0x0000, // 08
    0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, // 10
    0x02D8, 0x02C7, 0x02C6, 0x02D9, 0x02DD, 0x02DB, 0x02DA, 0x02DC, // 18
    0x0020, 0x0021, 0x0022, 0x0023, 0x0024, 0x0025, 0x0026, 0x0027, // 20
    0x0028, 0x0029, 0x002A, 0x002B, 0x002C, 0x002D, 0x002E, 0x002F, // 28
    0x0030, 0x0031, 0x0032, 0x0033, 0x0034, 0x0035, 0x0036, 0x0037, // 30
    0x0038, 0x0039, 0x003A, 0x003B, 0x003C, 0x003D, 0x003E, 0x003F, // 38
    0x0040, 0x0041, 0x0042, 0x0043, 0x0044, 0x0045, 0x0046, 0x0047, // 40
    0x0048, 0x0049, 0x004A, 0x004B, 0x004C, 0x004D, 0x004E, 0x004F, // 48
    0x0050, 0x0051, 0x0052, 0x0053, 0x0054, 0x0055, 0x0056, 0x0057, // 50
    0x0058, 0x0059, 0x005A, 0x005B, 0x005C, 0x005D, 0x005E, 0x005F, // 58
    0x0060, 0x0061, 0x0062, 0x0063, 0x0064, 0x0065, 0x0066, 0x0067, // 60
    0x0068, 0x0069, 0x006A, 0x006B, 0x006C, 0x006D, 0x006E, 0x006F, // 68
    0x0070, 0x0071, 0x0072, 0x0073, 0x0074, 0x0075, 0x0076, 0x0077, // 70
    0x0078, 0x0079, 0x007A, 0x007B, 0x007C, 0x007D, 0x007E, 0x0000, // 78
    0x2022, 0x2020, 0x2021, 0x2026, 0x2014, 0x2013, 0x0192, 0x2044, // 80
    0x2039, 0x203A, 0x2212, 0x2030, 0x201E, 0x201C, 0x201D, 0x2018, // 88
    0x2019, 0x201A, 0x2122, 0xFB01, 0xFB02, 0x0141, 0x0152, 0x0160, // 90
    0x0178, 0x017D, 0x0131, 0x0142, 0x0153, 0x0161, 0x017E, 0x0000, // 98
    0x20AC, 0x00A1, 0x00A2, 0x00A3, 0x00A4, 0x00A5, 0x00A6, 0x00A7, // A0
    0x00A8, 0x00A9, 0x00AA, 0x00AB, 0x00AC, 0x0000, 0x00AE, 0x00AF, // A8
    0x00B0, 0x00B1, 0x00B2, 0x00B3, 0x00B4, 0x00B5, 0x00B6, 0x00B7, // B0
    0x00B8, 0x00B9, 0x00BA, 0x00BB, 0x00BC, 0x00BD, 0x00BE, 0x00BF, // B8
    0x00C0, 0x00C1, 0x00C2, 0x00C3, 0x00C4, 0x00C5, 0x00C6, 0x00C7, // C0
    0x00C8, 0x00C9, 0x00CA, 0x00CB, 0x00CC, 0x00CD, 0x00CE, 0x00CF, // C8
    0x00D0, 0x00D1, 0x00D2, 0x00D3, 0x00D4, 0x00D5, 0x00D6, 0x00D7, // D0
    0x00D8, 0x00D9, 0x00DA, 0x00DB, 0x00DC, 0x00DD, 0x00DE, 0x00DF, // D8
    0x00E0, 0x00E1, 0x00E2, 0x00E3, 0x00E4, 0x00E5, 0x00E6, 0x00E7, // E0
    0x00E8, 0x00E9, 0x00EA, 0x00EB, 0x00EC, 0x00ED, 0x00EE, 0x00EF, // E8
    0x00F0, 0x00F1, 0x00F2, 0x00F3, 0x00F4, 0x00F5, 0x00F6, 0x00F7, // F0
    0x00F8, 0x00F9, 0x00FA, 0x00FB, 0x00FC, 0x00FD, 0x00FE, 0x00FF, // F8
];

fn find_mcid(bytes: &[u8]) -> Option<u32> {
    let needle = b"/MCID";
    let mut i = 0;
    while i + needle.len() < bytes.len() {
        if bytes[i..].starts_with(needle) {
            let rest = &bytes[i + needle.len()..];
            let mut j = 0;
            while j < rest.len() && is_ws(rest[j]) {
                j += 1;
            }
            let mut n = 0u32;
            let mut any = false;
            while j < rest.len() && rest[j].is_ascii_digit() {
                any = true;
                n = n.saturating_mul(10).saturating_add((rest[j] - b'0') as u32);
                j += 1;
            }
            if any {
                return Some(n);
            }
        }
        i += 1;
    }
    None
}

fn unescape_literal(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] != b'\\' || i + 1 >= raw.len() {
            out.push(raw[i]);
            i += 1;
            continue;
        }
        let c = raw[i + 1];
        i += 2;
        if let Some(escaped) = simple_escape(c) {
            out.push(escaped);
            continue;
        }
        match c {
            b'\n' => {} // line continuation
            b'\r' => {
                if raw.get(i) == Some(&b'\n') {
                    i += 1;
                }
            }
            b'0'..=b'7' => {
                let mut v = u32::from(c - b'0');
                let mut n = 1;
                while n < 3 && matches!(raw.get(i), Some(b'0'..=b'7')) {
                    v = v * 8 + u32::from(raw[i] - b'0');
                    i += 1;
                    n += 1;
                }
                out.push((v & 0xFF) as u8);
            }
            _ => out.push(c),
        }
    }
    out
}

/// Powers of ten that are exact in `f64` (`10^0` ..= `10^15`).
const POW10_F64: [f64; 16] = [
    1.0,
    10.0,
    100.0,
    1_000.0,
    10_000.0,
    100_000.0,
    1_000_000.0,
    10_000_000.0,
    100_000_000.0,
    1_000_000_000.0,
    10_000_000_000.0,
    100_000_000_000.0,
    1_000_000_000_000.0,
    10_000_000_000_000.0,
    100_000_000_000_000.0,
    1_000_000_000_000_000.0,
];

/// Parse a PDF content-stream number. Short decimals stay on a byte path so
/// the tokenizer does not pay `from_utf8` + `f32::from_str` on every `Td`/`Tm`.
/// Long mantissas fall back to the standard parser so the `f32` value matches.
fn parse_content_number(bytes: &[u8]) -> f32 {
    if let Some(v) = parse_short_number(bytes) {
        return v;
    }
    std::str::from_utf8(bytes)
        .ok()
        .and_then(|s| s.parse::<f32>().ok())
        .unwrap_or(0.0)
}

fn parse_short_number(bytes: &[u8]) -> Option<f32> {
    let mut i = 0;
    let mut neg = false;
    match bytes.first().copied() {
        Some(b'+') => i = 1,
        Some(b'-') => {
            neg = true;
            i = 1;
        }
        _ => {}
    }
    let mut mantissa: u64 = 0;
    let mut digits = 0usize;
    let mut seen_dot = false;
    let mut frac_digits = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'0'..=b'9' => {
                digits += 1;
                // 15 digits fit in the f64 mantissa; longer values fall back.
                if digits > 15 {
                    return None;
                }
                mantissa = mantissa * 10 + u64::from(bytes[i] - b'0');
                if seen_dot {
                    frac_digits += 1;
                }
            }
            b'.' if !seen_dot => seen_dot = true,
            _ => return None,
        }
        i += 1;
    }
    if digits == 0 {
        return None;
    }
    let mut value = mantissa as f64;
    if frac_digits > 0 {
        value /= POW10_F64[frac_digits];
    }
    let value = value as f32;
    Some(if neg { -value } else { value })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ops(data: &[u8]) -> Vec<String> {
        let mut p = Parser::new(data);
        let mut out = Vec::new();
        loop {
            match p.next_token() {
                Token::Eof => break,
                Token::Op(b) => out.push(format!("op:{}", std::str::from_utf8(b).unwrap())),
                Token::Num(n) => out.push(format!("num:{n}")),
                Token::Name(n) => out.push(format!("name:{}", std::str::from_utf8(n).unwrap())),
                Token::Str(s) => {
                    out.push(format!("str:{}", std::str::from_utf8(&s).unwrap_or("?")))
                }
                Token::ArrayStart => out.push("[".into()),
                Token::ArrayEnd => out.push("]".into()),
            }
        }
        out
    }

    #[test]
    fn tokenizes_a_text_show_sequence() {
        assert_eq!(
            ops(b"BT /F1 12 Tf 100 200 Td (Hello) Tj ET"),
            [
                "op:BT",
                "name:F1",
                "num:12",
                "op:Tf",
                "num:100",
                "num:200",
                "op:Td",
                "str:Hello",
                "op:Tj",
                "op:ET"
            ]
        );
    }

    #[test]
    fn handles_kerned_tj_array() {
        let got = ops(b"[(He) -50 (llo)] TJ");
        assert_eq!(got, ["[", "str:He", "num:-50", "str:llo", "]", "op:TJ"]);
    }

    #[test]
    fn hex_strings_decode_to_bytes() {
        // <48656C6C6F> is "Hello" in ASCII hex.
        assert_eq!(ops(b"<48656C6C6F> Tj"), ["str:Hello", "op:Tj"]);
    }

    #[test]
    fn comments_are_ignored() {
        assert_eq!(ops(b"% header\n42 % trailing\nTj"), ["num:42", "op:Tj"]);
    }

    #[test]
    fn escape_sequences_in_literal_string() {
        assert_eq!(ops(b"(line1\\nline2) Tj"), ["str:line1\nline2", "op:Tj"]);
    }

    #[test]
    fn balanced_parens_inside_literal() {
        assert_eq!(ops(b"((nested)) Tj"), ["str:(nested)", "op:Tj"]);
    }

    #[test]
    fn signed_and_real_numbers() {
        assert_eq!(
            ops(b"-1.5 +2 .25 100 Tm"),
            ["num:-1.5", "num:2", "num:0.25", "num:100", "op:Tm"]
        );
    }

    #[test]
    fn dict_literal_inside_content_stream_is_skipped() {
        // Real PDFs sometimes embed inline dicts (`<< ... >>`) inside
        // marked-content operators. Our tokenizer should skip past them
        // and resume on the next operator.
        let toks = ops(b"<</K -1>> 42 Tj");
        assert_eq!(toks, ["num:42", "op:Tj"]);
    }

    #[test]
    fn stray_close_dict_does_not_crash() {
        // `>>` outside of a dict literal — we just resync.
        let toks = ops(b">> 7 Tj");
        assert_eq!(toks, ["num:7", "op:Tj"]);
    }

    #[test]
    fn stray_single_close_angle_is_consumed() {
        // A lone `>` (not part of `>>`) takes the false arm of the
        // second-char check and is silently skipped.
        let toks = ops(b"> 7 Tj");
        assert_eq!(toks, ["num:7", "op:Tj"]);
    }

    #[test]
    fn dict_literal_with_nested_dict_is_skipped() {
        // Nested `<<...>>` inside an outer dict literal — exercises
        // skip_dict's depth-increment branch when it sees `<<`.
        let toks = ops(b"<</Outer <</Inner 1>> >> 7 Tj");
        assert_eq!(toks, ["num:7", "op:Tj"]);
    }

    #[test]
    fn skip_dict_captures_mcid() {
        let mut p = Parser::new(b"/P << /MCID 7 >> BDC");
        loop {
            match p.next_token() {
                Token::Op(op) if op == b"BDC" => break,
                Token::Eof => panic!("missing BDC"),
                _ => {}
            }
        }
        assert_eq!(p.pending_mcid, Some(7));
    }

    #[test]
    fn skip_dict_ignores_mcid_without_digits() {
        let mut p = Parser::new(b"/P << /MCID >> BDC");
        loop {
            match p.next_token() {
                Token::Op(op) if op == b"BDC" => break,
                Token::Eof => panic!("missing BDC"),
                _ => {}
            }
        }
        assert_eq!(p.pending_mcid, None);
    }

    #[test]
    fn skip_dict_captures_actual_text_pdfdoc_and_utf16() {
        let mut p = Parser::new(b"/Span << /ActualText (fi) >> BDC");
        loop {
            match p.next_token() {
                Token::Op(op) if op == b"BDC" => break,
                Token::Eof => panic!("missing BDC"),
                _ => {}
            }
        }
        assert_eq!(p.pending_actual_text.as_deref(), Some("fi"));

        let mut p = Parser::new(b"/Span << /ActualText <FEFF03B103C0> >> BDC");
        loop {
            match p.next_token() {
                Token::Op(op) if op == b"BDC" => break,
                Token::Eof => panic!("missing BDC"),
                _ => {}
            }
        }
        assert_eq!(p.pending_actual_text.as_deref(), Some("\u{03B1}\u{03C0}"));
    }

    #[test]
    fn skip_dict_captures_alt_pdfdoc_and_utf16() {
        let mut p = Parser::new(b"/Figure << /Alt (a cat) /MCID 0 >> BDC");
        loop {
            match p.next_token() {
                Token::Op(op) if op == b"BDC" => break,
                Token::Eof => panic!("missing BDC"),
                _ => {}
            }
        }
        assert_eq!(p.pending_alt.as_deref(), Some("a cat"));
        assert_eq!(p.pending_mcid, Some(0));

        let mut p = Parser::new(b"/Figure << /Alt <FEFF0041006C0074> >> BDC");
        loop {
            match p.next_token() {
                Token::Op(op) if op == b"BDC" => break,
                Token::Eof => panic!("missing BDC"),
                _ => {}
            }
        }
        assert_eq!(p.pending_alt.as_deref(), Some("Alt"));

        let mut p = Parser::new(b"/Figure << /Alternate (no) /Alt () >> BDC");
        loop {
            match p.next_token() {
                Token::Op(op) if op == b"BDC" => break,
                Token::Eof => panic!("missing BDC"),
                _ => {}
            }
        }
        assert_eq!(p.pending_alt.as_deref(), Some(""));
    }

    #[test]
    fn skip_dict_keeps_going_when_actual_text_contains_gt() {
        let toks = ops(b"<</ActualText (a>>b)>> 7 Tj");
        assert_eq!(toks, ["num:7", "op:Tj"]);
        let mut p = Parser::new(b"<</ActualText (a>>b)>> BDC");
        loop {
            match p.next_token() {
                Token::Op(op) if op == b"BDC" => break,
                Token::Eof => panic!("missing BDC"),
                _ => {}
            }
        }
        assert_eq!(p.pending_actual_text.as_deref(), Some("a>>b"));
    }

    #[test]
    fn pdfdoc_encoding_maps_high_bytes_and_skips_undefined() {
        assert_eq!(
            decode_pdf_text_string(&[0x80, b'A', 0xA0]),
            "\u{2022}A\u{20AC}"
        );
        assert_eq!(decode_pdf_text_string(&[0x18]), "\u{02D8}");
        assert_eq!(decode_pdf_text_string(&[0x7F, 0xAD]), "");
        assert_eq!(decode_pdf_text_string(&[0x00]), "\0");
        assert_eq!(
            decode_pdf_text_string(&[0xFE, 0xFF, 0xD8, 0x3D, 0xDE, 0x00]),
            "\u{1F600}"
        );
        assert_eq!(decode_pdf_text_string(&[0xFE, 0xFF, 0x00]), "");
    }

    #[test]
    fn skip_dict_reads_escaped_and_hex_actual_text() {
        let mut p = Parser::new(b"<</ActualText (f\\151)>> BDC");
        loop {
            match p.next_token() {
                Token::Op(op) if op == b"BDC" => break,
                Token::Eof => panic!("missing BDC"),
                _ => {}
            }
        }
        assert_eq!(p.pending_actual_text.as_deref(), Some("fi"));

        let mut p = Parser::new(b"<</ActualText /NotAString >> BDC");
        loop {
            match p.next_token() {
                Token::Op(op) if op == b"BDC" => break,
                Token::Eof => panic!("missing BDC"),
                _ => {}
            }
        }
        assert_eq!(p.pending_actual_text, None);
    }

    #[test]
    fn skip_dict_ignores_actual_text_inside_strings_and_comments() {
        let mut p =
            Parser::new(b"<</K (/ActualText (nope)) /ActualText (yes) % /ActualText (no)\n>> BDC");
        loop {
            match p.next_token() {
                Token::Op(op) if op == b"BDC" => break,
                Token::Eof => panic!("missing BDC"),
                _ => {}
            }
        }
        assert_eq!(p.pending_actual_text.as_deref(), Some("yes"));
    }

    #[test]
    fn skip_dict_handles_hex_strings_nested_dicts_and_unterminated_input() {
        let toks = ops(b"<</K <4142> /N <</ActualText (z)>> >> 3 Tj");
        assert_eq!(toks, ["num:3", "op:Tj"]);
        let mut p = Parser::new(b"<</ActualText (hi)");
        assert_eq!(describe(&p.next_token()), "eof");
        let mut p = Parser::new(b"<</ActualText (unterminated");
        let _ = p.next_token();
        let mut p = Parser::new(b"<</K <AB");
        let _ = p.next_token();
        let mut p = Parser::new(b"<</ActualText (a\\)b)>> BDC");
        loop {
            match p.next_token() {
                Token::Op(op) if op == b"BDC" => break,
                Token::Eof => panic!("missing BDC"),
                _ => {}
            }
        }
        assert_eq!(p.pending_actual_text.as_deref(), Some("a)b"));
        let mut p = Parser::new(b"<</ActualText(nested(parens))>> BDC");
        loop {
            match p.next_token() {
                Token::Op(op) if op == b"BDC" => break,
                Token::Eof => panic!("missing BDC"),
                _ => {}
            }
        }
        assert_eq!(p.pending_actual_text.as_deref(), Some("nested(parens)"));
        // `/ActualText` as a prefix of a longer name is ignored.
        let mut p = Parser::new(b"<</ActualTextFoo (no)>> BDC");
        loop {
            match p.next_token() {
                Token::Op(op) if op == b"BDC" => break,
                Token::Eof => panic!("missing BDC"),
                _ => {}
            }
        }
        assert_eq!(p.pending_actual_text, None);
    }

    #[test]
    fn arrays_emit_start_end_tokens() {
        let toks = ops(b"[ 1 2 3 ] TJ");
        assert_eq!(toks, ["[", "num:1", "num:2", "num:3", "]", "op:TJ"]);
    }

    #[test]
    fn unterminated_literal_string_returns_partial_payload() {
        let toks = ops(b"(unclosed forever");
        assert_eq!(toks.len(), 1);
        assert!(toks[0].starts_with("str:"));
        // A trailing backslash at EOF is an escape of nothing, not a hang.
        let toks = ops(b"(ends with \\");
        assert_eq!(toks.len(), 1);
        assert!(toks[0].starts_with("str:"));
    }

    #[test]
    fn literal_string_round_trips_every_escape() {
        // Every match arm in `unescape_literal`.
        let raw = b"(\\n\\r\\t\\b\\f\\\\\\(\\)\\\n\\\r\n\\\rZ\\101\\q)";
        let toks = ops(raw);
        assert_eq!(toks.len(), 1);
        let s = toks[0].trim_start_matches("str:");
        assert!(s.starts_with("\n\r\t"));
    }

    #[test]
    fn hex_string_handles_odd_nibble() {
        // Odd hex string padded with zero — also covers the `if get == >` branch.
        // ops() formats the byte through utf8-or-`?`, so 0x40 ('@') round-trips.
        assert_eq!(ops(b"<4> Tj"), ["str:@", "op:Tj"]);
    }

    #[test]
    fn hex_string_skips_non_hex_bytes() {
        assert_eq!(ops(b"<48 6 9>"), ["str:Hi"]);
    }

    #[test]
    fn hex_string_without_closing_angle() {
        // Tokenizer doesn't fail — it returns what it has and EOFs next.
        assert_eq!(ops(b"<48"), ["str:H"]);
    }

    #[test]
    fn lone_dot_is_a_keyword_not_a_number() {
        // `.` alone isn't a valid number per our tokenizer — falls through.
        let toks = ops(b". Tj");
        assert_eq!(toks, ["op:.", "op:Tj"]);
    }

    #[test]
    fn number_followed_by_letters_is_a_keyword() {
        let toks = ops(b"10x");
        assert_eq!(toks, ["op:10x"]);
    }

    #[test]
    fn decode_hex_pads_odd_trailing_nibble() {
        assert_eq!(decode_hex(b"4"), vec![0x40]);
        assert_eq!(decode_hex(b"48 69"), b"Hi");
        // Non-hex bytes get skipped.
        assert_eq!(decode_hex(b"!!"), Vec::<u8>::new());
    }

    #[test]
    fn unescape_literal_handles_each_escape_arm() {
        let raw = b"\\n\\r\\t\\b\\f\\\\\\(\\)\\\nA\\\r\nB\\\rC\\101D\\?";
        let out = unescape_literal(raw);
        assert!(out.starts_with(b"\n\r\t\x08\x0C\\()"));
    }

    #[test]
    fn unescape_literal_octal_at_eof() {
        // Trailing octal sequence with no following digit must not run past
        // the buffer.
        let out = unescape_literal(b"\\7");
        assert_eq!(out, vec![0x07]);
    }

    #[test]
    fn unescape_literal_trailing_backslash_passes_through() {
        // No following byte to escape — the lone backslash falls into the
        // catch-all `else` and is emitted literally.
        let out = unescape_literal(b"a\\");
        assert_eq!(out, b"a\\");
    }

    #[test]
    fn skip_inline_image_jumps_past_data() {
        // BI dict ID <raw...> EI body — drain tokens up to the `ID`
        // operator using ops(), then exercise skip_inline_image on what's
        // left.
        let stream = b"BI /W 1 /H 1 ID \x00\x01\x02\nEI 99 Tj";
        let mut p = Parser::new(stream);
        // Drain through the `ID` op without leaving an unreachable match arm.
        let mut hit_id = false;
        for _ in 0..16 {
            let tok = p.next_token();
            let tag = describe(&tok);
            if tag == "op:ID" {
                hit_id = true;
                break;
            }
            assert_ne!(tag, "eof", "ran off the end before reaching ID");
        }
        assert!(hit_id);
        p.skip_inline_image();
        // Post-EI we should see `99 Tj` from the rest of the stream.
        let remaining: Vec<String> = (0..2).map(|_| describe(&p.next_token())).collect();
        assert_eq!(remaining, ["num:99", "op:Tj"]);
    }

    #[test]
    fn skip_inline_image_ignores_false_ei_matches_in_data() {
        // The image body legitimately contains an `EI` substring not at an
        // operator boundary — followed by an ASCII letter, so the
        // boundary check returns false and we keep scanning.
        let stream = b"img \nEIabc data \nEI 7 Tj";
        let mut p = Parser::new(stream);
        p.skip_inline_image();
        // After the real EI is consumed, the next tokens are `7 Tj`.
        let toks: Vec<String> = (0..3).map(|_| describe(&p.next_token())).collect();
        assert_eq!(toks, ["num:7", "op:Tj", "eof"]);
    }

    #[test]
    fn skip_inline_image_stops_when_ei_sits_at_end_of_stream() {
        // EI is the very last token in the stream → after.is_none() arm.
        let stream = b"body \nEI";
        let mut p = Parser::new(stream);
        p.skip_inline_image();
        assert_eq!(describe(&p.next_token()), "eof");
    }

    #[test]
    fn skip_inline_image_bails_at_eof_when_unterminated() {
        // No `EI` sequence in the body → skip_inline_image runs off the end.
        let mut p = Parser::new(b"image-bytes-without-the-end-marker");
        p.skip_inline_image();
        assert_eq!(describe(&p.next_token()), "eof");
    }

    #[test]
    fn stray_delimiters_are_consumed_as_ops() {
        let mut p = Parser::new(b") { } Tj");
        for want in ["op:)", "op:{", "op:}", "op:Tj", "eof"] {
            assert_eq!(describe(&p.next_token()), want);
        }
    }

    fn describe(tok: &Token<'_>) -> String {
        match tok {
            Token::Eof => "eof".into(),
            Token::Op(b) => format!("op:{}", std::str::from_utf8(b).unwrap_or("?")),
            Token::Name(n) => format!("name:{}", std::str::from_utf8(n).unwrap_or("?")),
            Token::Num(n) => format!("num:{n}"),
            Token::Str(s) => format!("str:{}", std::str::from_utf8(s).unwrap_or("?")),
            Token::ArrayStart => "[".into(),
            Token::ArrayEnd => "]".into(),
        }
    }

    #[test]
    fn describe_helper_covers_every_token_variant() {
        // A single stream that produces every Token kind so describe's
        // arms all execute at least once.
        let mut p = Parser::new(b"[/N 42 (s) <48> ] op");
        for _ in 0..8 {
            let _ = describe(&p.next_token());
        }
    }

    fn std_parse(bytes: &[u8]) -> f32 {
        std::str::from_utf8(bytes)
            .ok()
            .and_then(|s| s.parse::<f32>().ok())
            .unwrap_or(0.0)
    }

    #[test]
    fn content_number_matches_std_parse() {
        let cases: &[&[u8]] = &[
            b"0",
            b"12",
            b"+12",
            b"-14",
            b"100",
            b"9.9626",
            b"-1.5",
            b"0.25",
            b".5",
            b"5.",
            b"+0.001",
            b"72.0",
            b"3.14159265",
            b"16777216",
            b"16777217",
            b"999999999999999",
            b"0.0000001",
            b"1234567.89",
        ];
        for case in cases {
            assert_eq!(
                parse_content_number(case),
                std_parse(case),
                "{}",
                std::str::from_utf8(case).unwrap()
            );
        }
        // Exhaustive short decimals: every 1-4 digit mantissa with 0-6 frac digits.
        for n in 0..2000u32 {
            for frac in 0..7u32 {
                let s = if frac == 0 {
                    format!("{n}")
                } else {
                    format!("{n:.prec$}", prec = frac as usize)
                };
                let bytes = s.as_bytes();
                assert_eq!(parse_content_number(bytes), std_parse(bytes), "{s}");
                let neg = format!("-{s}");
                assert_eq!(
                    parse_content_number(neg.as_bytes()),
                    std_parse(neg.as_bytes()),
                    "{neg}"
                );
            }
        }
    }

    #[test]
    fn long_content_number_falls_back_to_std_parse() {
        let long = b"1.234567890123456789";
        assert_eq!(parse_content_number(long), std_parse(long));
        assert!(parse_short_number(long).is_none());
        assert!(parse_short_number(b"").is_none());
        assert!(parse_short_number(b"+").is_none());
        assert!(parse_short_number(b".").is_none());
        assert!(parse_short_number(b"1.2.3").is_none());
        assert!(parse_short_number(b"12a").is_none());
        assert_eq!(parse_content_number(b"12a"), 0.0);
    }
}
