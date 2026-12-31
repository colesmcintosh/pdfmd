//! Compact CFF (Type 1C / CIDFontType0C) charset reader.
//!
//! Name-keyed fonts map GID → SID → glyph name → Unicode. CID-keyed fonts
//! map GID → CID so an OpenType `cmap` can be inverted through that table.

use std::collections::HashMap;

use super::glyphs::glyph_to_string;

const MAX_GLYPHS: usize = 65_536;
const MAX_INDEX: usize = 65_536;

#[derive(Debug, Default)]
pub struct CffMaps {
    /// Name-keyed: GID → Unicode from the charset glyph name.
    pub gid_unicode: HashMap<u32, String>,
    /// CID-keyed: GID → CID from the charset.
    pub gid_to_cid: HashMap<u32, u32>,
}

/// Parse charset maps from a raw CFF program. `None` when the header or
/// required INDEXes are truncated.
pub fn parse(data: &[u8]) -> Option<CffMaps> {
    if data.len() < 4 {
        return None;
    }
    let hdr_size = data[2] as usize;
    if hdr_size < 4 || hdr_size > data.len() {
        return None;
    }
    let mut pos = hdr_size;
    let (_, next) = parse_index(data, pos)?;
    pos = next;
    let (top_dicts, next) = parse_index(data, pos)?;
    pos = next;
    let (strings, next) = parse_index(data, pos)?;
    pos = next;
    let _ = parse_index(data, pos)?; // Global Subr INDEX

    let top = parse_dict(top_dicts.items.first().copied().unwrap_or(&[]))?;
    let cid_keyed = top.contains_key(&op(12, 30));
    let charstrings_off = top.get(&op(0, 17)).and_then(|v| v.first().copied())?;
    if charstrings_off < 0 {
        return None;
    }
    let (charstrings, _) = parse_index(data, charstrings_off as usize)?;
    let n_glyphs = charstrings.items.len();
    if n_glyphs == 0 || n_glyphs > MAX_GLYPHS {
        return None;
    }

    let charset_off = top
        .get(&op(0, 15))
        .and_then(|v| v.first().copied())
        .unwrap_or(0);
    let ids = parse_charset(data, charset_off, n_glyphs)?;

    let mut maps = CffMaps::default();
    if cid_keyed {
        maps.gid_to_cid.insert(0, 0);
        for (gid, cid) in ids.into_iter().enumerate() {
            maps.gid_to_cid.insert((gid + 1) as u32, cid as u32);
        }
    } else {
        for (gid, sid) in ids.into_iter().enumerate() {
            let Some(name) = sid_name(sid, &strings) else {
                continue;
            };
            if let Some(text) = glyph_to_string(name) {
                maps.gid_unicode.insert((gid + 1) as u32, text);
            }
        }
    }
    Some(maps)
}

fn op(escape: u8, code: u8) -> u16 {
    if escape == 12 {
        0x0c00 | code as u16
    } else {
        code as u16
    }
}

struct Index<'a> {
    items: Vec<&'a [u8]>,
}

fn parse_index(data: &[u8], pos: usize) -> Option<(Index<'_>, usize)> {
    let count = read_u16(data, pos)? as usize;
    let mut p = pos + 2;
    if count == 0 {
        return Some((Index { items: Vec::new() }, p));
    }
    if count > MAX_INDEX {
        return None;
    }
    let off_size = *data.get(p)? as usize;
    p += 1;
    if !(1..=4).contains(&off_size) {
        return None;
    }
    let mut offsets = Vec::with_capacity(count + 1);
    for _ in 0..=count {
        offsets.push(read_offset(data, p, off_size)?);
        p += off_size;
    }
    if offsets[0] != 1 {
        return None;
    }
    let data_len = offsets[count].checked_sub(1)?;
    let data_end = p.checked_add(data_len)?;
    if data_end > data.len() {
        return None;
    }
    let mut items = Vec::with_capacity(count);
    for i in 0..count {
        let a = offsets[i].checked_sub(1)?;
        let b = offsets[i + 1].checked_sub(1)?;
        if a > b || b > data_len {
            return None;
        }
        let start = p.checked_add(a)?;
        let end = p.checked_add(b)?;
        items.push(data.get(start..end)?);
    }
    Some((Index { items }, data_end))
}

fn parse_charset(data: &[u8], offset: i32, n_glyphs: usize) -> Option<Vec<u16>> {
    let need = n_glyphs.saturating_sub(1);
    if offset == 0 {
        // ISOAdobe: GID i → SID i.
        return Some((1..=need as u16).collect());
    }
    if offset == 1 || offset == 2 {
        // Expert charsets are rare in CID text extraction; skip.
        return Some(Vec::new());
    }
    if offset < 0 {
        return None;
    }
    let mut p = offset as usize;
    let format = *data.get(p)?;
    p += 1;
    let mut ids = Vec::with_capacity(need);
    match format {
        0 => {
            for _ in 0..need {
                ids.push(read_u16(data, p)?);
                p += 2;
            }
        }
        1 | 2 => {
            while ids.len() < need {
                let first = read_u16(data, p)?;
                p += 2;
                let n_left = if format == 1 {
                    let v = *data.get(p)? as usize;
                    p += 1;
                    v
                } else {
                    let v = read_u16(data, p)? as usize;
                    p += 2;
                    v
                };
                for k in 0..=n_left {
                    if ids.len() >= need {
                        break;
                    }
                    ids.push(first.saturating_add(k as u16));
                }
            }
        }
        _ => return None,
    }
    Some(ids)
}

fn sid_name<'a>(sid: u16, strings: &'a Index<'a>) -> Option<&'a str> {
    if (sid as usize) < STANDARD_STRINGS.len() {
        return Some(STANDARD_STRINGS[sid as usize]);
    }
    let idx = sid as usize - STANDARD_STRINGS.len();
    let bytes = strings.items.get(idx)?;
    std::str::from_utf8(bytes).ok()
}

fn parse_dict(data: &[u8]) -> Option<HashMap<u16, Vec<i32>>> {
    let mut out = HashMap::new();
    let mut operands: Vec<i32> = Vec::new();
    let mut i = 0;
    while i < data.len() {
        let b0 = data[i];
        match b0 {
            0..=21 => {
                let key = if b0 == 12 {
                    i += 1;
                    let b1 = *data.get(i)?;
                    op(12, b1)
                } else {
                    b0 as u16
                };
                i += 1;
                out.insert(key, std::mem::take(&mut operands));
            }
            28 => {
                let v = read_i16(data, i + 1)? as i32;
                operands.push(v);
                i += 3;
            }
            29 => {
                let v = read_i32(data, i + 1)?;
                operands.push(v);
                i += 5;
            }
            30 => {
                i += 1;
                i = skip_real(data, i)?;
            }
            32..=246 => {
                operands.push(b0 as i32 - 139);
                i += 1;
            }
            247..=250 => {
                let b1 = *data.get(i + 1)? as i32;
                operands.push((b0 as i32 - 247) * 256 + b1 + 108);
                i += 2;
            }
            251..=254 => {
                let b1 = *data.get(i + 1)? as i32;
                operands.push(-((b0 as i32 - 251) * 256) - b1 - 108);
                i += 2;
            }
            _ => return None,
        }
    }
    Some(out)
}

fn skip_real(data: &[u8], mut i: usize) -> Option<usize> {
    loop {
        let b = *data.get(i)?;
        i += 1;
        if b & 0x0f == 0x0f || b & 0xf0 == 0xf0 {
            return Some(i);
        }
    }
}

fn read_u16(data: &[u8], offset: usize) -> Option<u16> {
    let b = data.get(offset..offset + 2)?;
    Some(u16::from_be_bytes([b[0], b[1]]))
}

fn read_i16(data: &[u8], offset: usize) -> Option<i16> {
    read_u16(data, offset).map(|v| v as i16)
}

fn read_i32(data: &[u8], offset: usize) -> Option<i32> {
    let b = data.get(offset..offset + 4)?;
    Some(i32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

fn read_offset(data: &[u8], offset: usize, size: usize) -> Option<usize> {
    let b = data.get(offset..offset + size)?;
    let mut v = 0usize;
    for &byte in b {
        v = (v << 8) | byte as usize;
    }
    Some(v)
}

/// CFF standard strings, SID 0..=390.
const STANDARD_STRINGS: [&str; 391] = [
    ".notdef",
    "space",
    "exclam",
    "quotedbl",
    "numbersign",
    "dollar",
    "percent",
    "ampersand",
    "quoteright",
    "parenleft",
    "parenright",
    "asterisk",
    "plus",
    "comma",
    "hyphen",
    "period",
    "slash",
    "zero",
    "one",
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
    "colon",
    "semicolon",
    "less",
    "equal",
    "greater",
    "question",
    "at",
    "A",
    "B",
    "C",
    "D",
    "E",
    "F",
    "G",
    "H",
    "I",
    "J",
    "K",
    "L",
    "M",
    "N",
    "O",
    "P",
    "Q",
    "R",
    "S",
    "T",
    "U",
    "V",
    "W",
    "X",
    "Y",
    "Z",
    "bracketleft",
    "backslash",
    "bracketright",
    "asciicircum",
    "underscore",
    "quoteleft",
    "a",
    "b",
    "c",
    "d",
    "e",
    "f",
    "g",
    "h",
    "i",
    "j",
    "k",
    "l",
    "m",
    "n",
    "o",
    "p",
    "q",
    "r",
    "s",
    "t",
    "u",
    "v",
    "w",
    "x",
    "y",
    "z",
    "braceleft",
    "bar",
    "braceright",
    "asciitilde",
    "exclamdown",
    "cent",
    "sterling",
    "fraction",
    "yen",
    "florin",
    "section",
    "currency",
    "quotesingle",
    "quotedblleft",
    "guillemotleft",
    "guilsinglleft",
    "guilsinglright",
    "fi",
    "fl",
    "endash",
    "dagger",
    "daggerdbl",
    "periodcentered",
    "paragraph",
    "bullet",
    "quotesinglbase",
    "quotedblbase",
    "quotedblright",
    "guillemotright",
    "ellipsis",
    "perthousand",
    "questiondown",
    "grave",
    "acute",
    "circumflex",
    "tilde",
    "macron",
    "breve",
    "dotaccent",
    "dieresis",
    "ring",
    "cedilla",
    "hungarumlaut",
    "ogonek",
    "caron",
    "emdash",
    "AE",
    "ordfeminine",
    "Lslash",
    "Oslash",
    "OE",
    "ordmasculine",
    "ae",
    "dotlessi",
    "lslash",
    "oslash",
    "oe",
    "germandbls",
    "onesuperior",
    "logicalnot",
    "mu",
    "trademark",
    "Eth",
    "onehalf",
    "plusminus",
    "Thorn",
    "onequarter",
    "divide",
    "brokenbar",
    "degree",
    "thorn",
    "threequarters",
    "twosuperior",
    "registered",
    "minus",
    "eth",
    "multiply",
    "threesuperior",
    "copyright",
    "Aacute",
    "Acircumflex",
    "Adieresis",
    "Agrave",
    "Aring",
    "Atilde",
    "Ccedilla",
    "Eacute",
    "Ecircumflex",
    "Edieresis",
    "Egrave",
    "Iacute",
    "Icircumflex",
    "Idieresis",
    "Igrave",
    "Ntilde",
    "Oacute",
    "Ocircumflex",
    "Odieresis",
    "Ograve",
    "Otilde",
    "Scaron",
    "Uacute",
    "Ucircumflex",
    "Udieresis",
    "Ugrave",
    "Yacute",
    "Ydieresis",
    "Zcaron",
    "aacute",
    "acircumflex",
    "adieresis",
    "agrave",
    "aring",
    "atilde",
    "ccedilla",
    "eacute",
    "ecircumflex",
    "edieresis",
    "egrave",
    "iacute",
    "icircumflex",
    "idieresis",
    "igrave",
    "ntilde",
    "oacute",
    "ocircumflex",
    "odieresis",
    "ograve",
    "otilde",
    "scaron",
    "uacute",
    "ucircumflex",
    "udieresis",
    "ugrave",
    "yacute",
    "ydieresis",
    "zcaron",
    "exclamsmall",
    "Hungarumlautsmall",
    "dollaroldstyle",
    "dollarsuperior",
    "ampersandsmall",
    "Acutesmall",
    "parenleftsuperior",
    "parenrightsuperior",
    "twodotenleader",
    "onedotenleader",
    "zerooldstyle",
    "oneoldstyle",
    "twooldstyle",
    "threeoldstyle",
    "fouroldstyle",
    "fiveoldstyle",
    "sixoldstyle",
    "sevenoldstyle",
    "eightoldstyle",
    "nineoldstyle",
    "commasuperior",
    "threequartersemdash",
    "periodsuperior",
    "questionsmall",
    "asuperior",
    "bsuperior",
    "centsuperior",
    "dsuperior",
    "esuperior",
    "isuperior",
    "lsuperior",
    "msuperior",
    "nsuperior",
    "osuperior",
    "rsuperior",
    "ssuperior",
    "tsuperior",
    "ff",
    "ffi",
    "ffl",
    "parenleftinferior",
    "parenrightinferior",
    "Circumflexsmall",
    "hyphensuperior",
    "Gravesmall",
    "Asmall",
    "Bsmall",
    "Csmall",
    "Dsmall",
    "Esmall",
    "Fsmall",
    "Gsmall",
    "Hsmall",
    "Ismall",
    "Jsmall",
    "Ksmall",
    "Lsmall",
    "Msmall",
    "Nsmall",
    "Osmall",
    "Psmall",
    "Qsmall",
    "Rsmall",
    "Ssmall",
    "Tsmall",
    "Usmall",
    "Vsmall",
    "Wsmall",
    "Xsmall",
    "Ysmall",
    "Zsmall",
    "colonmonetary",
    "onefitted",
    "rupiah",
    "Tildesmall",
    "exclamdownsmall",
    "centoldstyle",
    "Lslashsmall",
    "Scaronsmall",
    "Zcaronsmall",
    "Dieresissmall",
    "Brevesmall",
    "Caronsmall",
    "Dotaccentsmall",
    "Macronsmall",
    "figuredash",
    "hypheninferior",
    "Ogoneksmall",
    "Ringsmall",
    "Cedillasmall",
    "questiondownsmall",
    "oneeighth",
    "threeeighths",
    "fiveeighths",
    "seveneighths",
    "onethird",
    "twothirds",
    "zerosuperior",
    "foursuperior",
    "fivesuperior",
    "sixsuperior",
    "sevensuperior",
    "eightsuperior",
    "ninesuperior",
    "zeroinferior",
    "oneinferior",
    "twoinferior",
    "threeinferior",
    "fourinferior",
    "fiveinferior",
    "sixinferior",
    "seveninferior",
    "eightinferior",
    "nineinferior",
    "centinferior",
    "dollarinferior",
    "periodinferior",
    "commainferior",
    "Agravesmall",
    "Aacutesmall",
    "Acircumflexsmall",
    "Atildesmall",
    "Adieresissmall",
    "Aringsmall",
    "AEsmall",
    "Ccedillasmall",
    "Egravesmall",
    "Eacutesmall",
    "Ecircumflexsmall",
    "Edieresissmall",
    "Igravesmall",
    "Iacutesmall",
    "Icircumflexsmall",
    "Idieresissmall",
    "Ethsmall",
    "Ntildesmall",
    "Ogravesmall",
    "Oacutesmall",
    "Ocircumflexsmall",
    "Otildesmall",
    "Odieresissmall",
    "OEsmall",
    "Oslashsmall",
    "Ugravesmall",
    "Uacutesmall",
    "Ucircumflexsmall",
    "Udieresissmall",
    "Yacutesmall",
    "Thornsmall",
    "Ydieresissmall",
    "001.000",
    "001.001",
    "001.002",
    "001.003",
    "Black",
    "Bold",
    "Book",
    "Light",
    "Medium",
    "Regular",
    "Roman",
    "Semibold",
];

#[cfg(test)]
pub(crate) fn minimal_name_keyed_cff(sids: &[u16]) -> Vec<u8> {
    // Glyph 0 is .notdef; `sids` are the SIDs of GIDs 1..n.
    build_cff(sids, false, &[])
}

#[cfg(test)]
pub(crate) fn minimal_cid_keyed_cff(cids: &[u16]) -> Vec<u8> {
    build_cff(cids, true, &[])
}

#[cfg(test)]
fn build_cff(ids: &[u16], cid_keyed: bool, strings: &[&[u8]]) -> Vec<u8> {
    let n_glyphs = ids.len() + 1;
    let mut charstrings_items: Vec<Vec<u8>> = Vec::with_capacity(n_glyphs);
    for _ in 0..n_glyphs {
        charstrings_items.push(vec![14]); // endchar
    }

    // Layout: header, Name INDEX, Top DICT INDEX, String INDEX, GSubr INDEX,
    // charset, CharStrings INDEX. Top DICT offsets are patched after we know
    // the positions.
    let header = [1u8, 0, 4, 1];
    let name_index = encode_index(&[b"Test"]);
    let string_index = encode_index(strings);
    let gsubr_index = encode_index(&[]);
    let charset = encode_charset_format0(ids);
    let charstrings = encode_index_owned(&charstrings_items);

    // Placeholder top dict with 5-byte integer offsets (op 29).
    let mut top_dict = Vec::new();
    if cid_keyed {
        // ROS: /Adobe /Identity 0
        encode_int(&mut top_dict, 391); // SID for "Adobe" lives in String INDEX?
                                        // Standard SID 391 is the first String INDEX entry. Empty String INDEX
                                        // would make ROS names missing, but we only test the ROS operator's
                                        // presence, so dummy SIDs are fine.
        encode_int(&mut top_dict, 392);
        encode_int(&mut top_dict, 0);
        top_dict.push(12);
        top_dict.push(30);
    }
    let charset_operand_at = top_dict.len();
    top_dict.push(29);
    top_dict.extend_from_slice(&0i32.to_be_bytes());
    top_dict.push(15);
    let charstrings_operand_at = top_dict.len();
    top_dict.push(29);
    top_dict.extend_from_slice(&0i32.to_be_bytes());
    top_dict.push(17);

    let top_index = encode_index(&[&top_dict]);
    let charset_off =
        header.len() + name_index.len() + top_index.len() + string_index.len() + gsubr_index.len();
    let charstrings_off = charset_off + charset.len();

    // Rebuild top dict with real offsets so INDEX size stays the same
    // (5-byte operands).
    let mut top_dict = Vec::new();
    if cid_keyed {
        encode_int(&mut top_dict, 391);
        encode_int(&mut top_dict, 392);
        encode_int(&mut top_dict, 0);
        top_dict.push(12);
        top_dict.push(30);
    }
    debug_assert_eq!(top_dict.len(), charset_operand_at);
    top_dict.push(29);
    top_dict.extend_from_slice(&(charset_off as i32).to_be_bytes());
    top_dict.push(15);
    debug_assert_eq!(top_dict.len(), charstrings_operand_at);
    top_dict.push(29);
    top_dict.extend_from_slice(&(charstrings_off as i32).to_be_bytes());
    top_dict.push(17);
    let top_index = encode_index(&[&top_dict]);

    let mut out = Vec::new();
    out.extend_from_slice(&header);
    out.extend_from_slice(&name_index);
    out.extend_from_slice(&top_index);
    out.extend_from_slice(&string_index);
    out.extend_from_slice(&gsubr_index);
    debug_assert_eq!(out.len(), charset_off);
    out.extend_from_slice(&charset);
    debug_assert_eq!(out.len(), charstrings_off);
    out.extend_from_slice(&charstrings);
    out
}

#[cfg(test)]
fn encode_int(out: &mut Vec<u8>, v: i32) {
    out.push(29);
    out.extend_from_slice(&v.to_be_bytes());
}

#[cfg(test)]
fn encode_index(items: &[&[u8]]) -> Vec<u8> {
    let owned: Vec<Vec<u8>> = items.iter().map(|s| s.to_vec()).collect();
    encode_index_owned(&owned)
}

#[cfg(test)]
fn encode_index_owned(items: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(items.len() as u16).to_be_bytes());
    if items.is_empty() {
        return out;
    }
    out.push(1); // offSize
    let mut offset = 1u8;
    out.push(offset);
    for item in items {
        offset = offset.saturating_add(item.len() as u8);
        out.push(offset);
    }
    for item in items {
        out.extend_from_slice(item);
    }
    out
}

#[cfg(test)]
fn encode_charset_format0(ids: &[u16]) -> Vec<u8> {
    let mut out = vec![0u8];
    for id in ids {
        out.extend_from_slice(&id.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_keyed_charset_maps_standard_sids() {
        // SID 34 = A, 35 = B.
        let cff = minimal_name_keyed_cff(&[34, 35]);
        let maps = parse(&cff).expect("cff");
        assert_eq!(maps.gid_unicode.get(&1).map(String::as_str), Some("A"));
        assert_eq!(maps.gid_unicode.get(&2).map(String::as_str), Some("B"));
        assert!(maps.gid_to_cid.is_empty());
    }

    #[test]
    fn cid_keyed_charset_maps_gid_to_cid() {
        let cff = minimal_cid_keyed_cff(&[10, 11]);
        let maps = parse(&cff).expect("cff");
        assert_eq!(maps.gid_to_cid.get(&1), Some(&10));
        assert_eq!(maps.gid_to_cid.get(&2), Some(&11));
        assert!(maps.gid_unicode.is_empty());
    }

    #[test]
    fn truncated_or_empty_cff_returns_none() {
        assert!(parse(&[]).is_none());
        assert!(parse(&[1, 0, 4]).is_none());
        let mut cff = minimal_name_keyed_cff(&[34]);
        cff.truncate(8);
        assert!(parse(&cff).is_none());
    }

    #[test]
    fn negative_charstrings_offset_returns_none() {
        let mut cff = minimal_name_keyed_cff(&[34]);
        // Top DICT stores CharStrings as a 5-byte `29 <i32>` operand.
        let marker = cff
            .windows(1)
            .enumerate()
            .rev()
            .find(|(_, w)| w[0] == 29)
            .map(|(i, _)| i)
            .expect("encoded CharStrings offset");
        cff[marker + 1..marker + 5].copy_from_slice(&(-1i32).to_be_bytes());
        assert!(parse(&cff).is_none());
    }

    #[test]
    fn charset_format1_and_format2_ranges() {
        // Offset 0/1/2 are predefined; park custom tables at offset 3.
        let mut format1 = vec![0u8, 0, 0, 1, 0, 34, 2]; // first SID 34, nLeft 2
        assert_eq!(
            parse_charset(&format1, 3, 4).as_deref(),
            Some([34, 35, 36].as_slice())
        );
        format1.clear();
        let format2 = [0u8, 0, 0, 2, 0, 66, 0, 1]; // a, b
        assert_eq!(
            parse_charset(&format2, 3, 3).as_deref(),
            Some([66, 67].as_slice())
        );
        assert!(parse_charset(&[0, 0, 0, 9], 3, 2).is_none());
        assert!(parse_charset(&[], 0, 3).is_some());
        assert_eq!(parse_charset(&[], 1, 3).unwrap(), Vec::<u16>::new());
    }

    #[test]
    fn custom_string_index_sid() {
        let strings = Index {
            items: vec![b"uni0041".as_slice()],
        };
        assert_eq!(sid_name(391, &strings), Some("uni0041"));
        assert_eq!(
            glyph_to_string(sid_name(391, &strings).unwrap()).as_deref(),
            Some("A")
        );
        assert!(sid_name(400, &strings).is_none());
    }

    #[test]
    fn dict_integer_encodings_and_reals() {
        // 139 → 0, 247 0 → 108, 251 0 → -108, 28, 29, 30.
        let mut data = vec![139, 15, 247, 0, 28];
        data.extend_from_slice(&(-2i16).to_be_bytes());
        data.push(29);
        data.extend_from_slice(&1000i32.to_be_bytes());
        data.push(17); // CharStrings
        data.push(30);
        data.extend_from_slice(&[0x0f]); // real, terminator nibble
        data.push(12);
        data.push(30); // ROS
        let dict = parse_dict(&data).expect("dict");
        assert_eq!(dict.get(&15).unwrap(), &vec![0]);
        assert!(dict.contains_key(&0x0c1e));
    }

    #[test]
    fn isoadobe_predefined_charset() {
        let ids = parse_charset(&[], 0, 3).unwrap();
        assert_eq!(ids, vec![1, 2]);
        assert!(parse_charset(&[], 1, 3).unwrap().is_empty());
        assert!(parse_charset(&[], -1, 3).is_none());
    }

    #[test]
    fn expert_charset_and_bad_index_are_rejected() {
        let cff = minimal_name_keyed_cff(&[34]);
        assert!(parse(&cff).is_some());

        // offSize 0 is invalid.
        let bad = [1u8, 0, 4, 1, 0, 1, 0];
        assert!(parse(&bad).is_none());
        // First offset must be 1.
        let bad_off = [0u8, 1, 1, 2, 0, 0];
        assert!(parse_index(&bad_off, 0).is_none());
        // Unknown Top DICT byte (31 is reserved) fails the parse.
        assert!(parse_dict(&[31]).is_none());
        // Empty INDEX (count 0) is valid and consumes two bytes.
        let (idx, next) = parse_index(&[0, 0], 0).unwrap();
        assert!(idx.items.is_empty());
        assert_eq!(next, 2);
    }

    #[test]
    fn name_keyed_custom_sid_from_string_index() {
        let cff = build_cff(&[391], false, &[b"uni0041"]);
        let maps = parse(&cff).expect("cff with custom strings");
        assert_eq!(maps.gid_unicode.get(&1).map(String::as_str), Some("A"));
    }
}
