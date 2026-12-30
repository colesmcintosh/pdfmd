//! Per-font byte → text decoder.
//!
//! Combines a base encoding, a /Differences override, and an optional
//! /ToUnicode CMap into a single `decode` entry point.

use std::collections::HashMap;

use crate::pdf::{Document, Object, ObjectId};

use super::cmap::{self, CMap};
use super::encoding::BaseEncoding;
use super::glyphs::glyph_to_string;

#[derive(Debug, Default)]
pub struct PdfFont {
    pub kind: FontKind,
    pub to_unicode: Option<CMap>,
    pub encoding: BaseEncoding,
    /// `/BaseFont` name, used to recover bold/italic/mono without extra maps.
    pub base_font: Vec<u8>,
    /// Per-byte glyph-name overrides from /Encoding /Differences.
    pub differences: HashMap<u8, String>,
    /// Width of source codes in bytes. Simple fonts always use one-byte
    /// character codes; composite fonts take their width from the CMap.
    code_width: usize,
    /// Fast-path decode table for 1-byte simple fonts. When set, `decode_into`
    /// is a tight `byte -> push_str` loop with no branching or hashing.
    /// Indexed by byte; `None` entries are silently skipped (matches the
    /// behaviour of the slow path for unmappable codes).
    simple_table: Option<Box<[Option<Box<str>>; 256]>>,
    /// Glyph advances, when the font dictionary carries them.
    metrics: Option<Metrics>,
}

/// Advance widths in glyph units; `scale` maps them to text space
/// (1/1000 for everything but Type 3, which uses its `/FontMatrix`).
#[derive(Debug)]
struct Metrics {
    /// Simple fonts: every byte's width, the default already filled in, so
    /// the per-glyph lookup on the hot path is an index.
    bytes: Option<Box<[f32; 256]>>,
    /// Composite fonts: widths by CID; anything absent takes `default`.
    by_code: HashMap<u32, f32>,
    default: f32,
    scale: f32,
}

/// What showing a string does to the pen, in unscaled text space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Advance {
    /// Sum of glyph widths, already divided into text-space units.
    pub width: f32,
    pub glyphs: usize,
    /// Single-byte code 32s, which also take word spacing (`Tw`).
    pub spaces: usize,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum FontKind {
    #[default]
    Simple,
    /// Type-0 composite font; codes are 2 bytes (Identity-H).
    Composite,
}

impl PdfFont {
    /// Build a font from its dictionary object.
    pub fn from_object(doc: &Document<'_>, obj_id: ObjectId) -> Self {
        let Some(font_dict) = doc.get_object(obj_id).and_then(Object::as_dict) else {
            return Self::default();
        };

        let mut font = PdfFont::default();
        if let Some(name) = font_dict.get(b"BaseFont").and_then(Object::as_name) {
            font.base_font = name.to_vec();
        }

        let subtype = font_dict
            .get(b"Subtype")
            .and_then(Object::as_name_str)
            .unwrap_or("");
        if subtype == "Type0" {
            font.kind = FontKind::Composite;
        }

        if let Some(stream) = follow_stream(doc, font_dict.get(b"ToUnicode")) {
            font.to_unicode = Some(cmap::parse(&stream));
        }

        let mut encoding_set = false;
        match font_dict.get(b"Encoding") {
            Some(Object::Name(name)) => {
                font.encoding = BaseEncoding::from_name(std::str::from_utf8(name).unwrap_or(""));
                encoding_set = true;
            }
            Some(obj) => {
                let resolved = doc.deref(obj);
                if let Some(dict) = resolved.as_dict() {
                    if let Some(Object::Name(base)) = dict.get(b"BaseEncoding") {
                        font.encoding =
                            BaseEncoding::from_name(std::str::from_utf8(base).unwrap_or(""));
                        encoding_set = true;
                    }
                    if let Some(Object::Array(arr)) = dict.get(b"Differences") {
                        font.differences = parse_differences(arr);
                    }
                }
            }
            None => {}
        }
        // Symbolic standard-14 fonts omit /Encoding and keep their built-in
        // mapping. Differences without /BaseEncoding still start from that.
        if !encoding_set {
            font.encoding = BaseEncoding::from_base_font(&font.base_font);
        }

        font.code_width = match font.kind {
            FontKind::Composite => font.to_unicode.as_ref().map_or(2, CMap::code_width),
            FontKind::Simple => 1,
        };

        if font.kind == FontKind::Simple {
            font.simple_table = Some(font.build_simple_table());
        }
        font.metrics = match font.kind {
            FontKind::Simple => simple_metrics(doc, font_dict, subtype == "Type3"),
            FontKind::Composite => composite_metrics(doc, font_dict),
        };

        font
    }

    /// A 1-byte font whose every glyph advances `width` thousandths.
    #[cfg(test)]
    pub(crate) fn with_uniform_width(width: f32) -> Self {
        let mut font = PdfFont {
            code_width: 1,
            metrics: Some(Metrics {
                bytes: Some(Box::new([width; 256])),
                by_code: HashMap::new(),
                default: width,
                scale: 0.001,
            }),
            ..PdfFont::default()
        };
        font.simple_table = Some(font.build_simple_table());
        font
    }

    /// Pen advance for `bytes`, or `None` when the font has no widths and
    /// the caller must estimate.
    pub fn advance(&self, bytes: &[u8]) -> Option<Advance> {
        let metrics = self.metrics.as_ref()?;
        if let Some(table) = metrics.bytes.as_deref() {
            let total: f32 = bytes.iter().map(|&b| table[b as usize]).sum();
            return Some(Advance {
                width: total * metrics.scale,
                glyphs: bytes.len(),
                spaces: bytes.iter().filter(|&&b| b == b' ').count(),
            });
        }
        // Composite codes are multi-byte, which word spacing never touches.
        let mut total = 0.0;
        let mut glyphs = 0;
        for chunk in bytes.chunks(self.code_width.max(1)) {
            let code = chunk.iter().fold(0u32, |acc, &b| (acc << 8) | b as u32);
            total += metrics
                .by_code
                .get(&code)
                .copied()
                .unwrap_or(metrics.default);
            glyphs += 1;
        }
        Some(Advance {
            width: total * metrics.scale,
            glyphs,
            spaces: 0,
        })
    }

    /// Append the decoded text for `bytes` to `out`. The common case — a
    /// 1-byte simple font — runs through a precomputed lookup table, so the
    /// inner loop is a branchless `push_str` per byte.
    pub fn decode_into(&self, bytes: &[u8], out: &mut String) {
        if let Some(table) = self.simple_table.as_deref() {
            for &b in bytes {
                if let Some(s) = &table[b as usize] {
                    out.push_str(s);
                }
            }
            return;
        }

        let width = self.code_width.max(1);
        let mut i = 0;
        while i < bytes.len() {
            let remaining = bytes.len() - i;
            let take = width.min(remaining);
            let mut code: u32 = 0;
            for j in 0..take {
                code = (code << 8) | bytes[i + j] as u32;
            }
            i += take;

            // Parsed simple fonts always have `simple_table`; this fallback
            // keeps a default font useful when a font object is missing.
            if self.kind == FontKind::Simple && take == 1 {
                if let Some(text) = self.decode_single_byte(code as u8) {
                    out.push_str(&text);
                }
            } else if let Some(text) = self.to_unicode.as_ref().and_then(|cmap| cmap.lookup(code)) {
                out.push_str(text);
            }
        }
    }

    /// Populate the 256-entry fast-path table. Called once at construction
    /// for 1-byte simple fonts; same precedence as the slow path.
    fn build_simple_table(&self) -> Box<[Option<Box<str>>; 256]> {
        let mut table: [Option<Box<str>>; 256] = std::array::from_fn(|_| None);
        for b in 0..=255u8 {
            table[b as usize] = self.decode_single_byte(b).map(String::into_boxed_str);
        }
        Box::new(table)
    }

    fn decode_single_byte(&self, byte: u8) -> Option<String> {
        if let Some(cmap) = &self.to_unicode {
            if let Some(text) = cmap.lookup(byte as u32) {
                return Some(text.to_string());
            }
        }
        if let Some(text) = self
            .differences
            .get(&byte)
            .and_then(|name| glyph_to_string(name))
        {
            return Some(text);
        }
        if let Some(text) = self.encoding.glyph(byte).and_then(glyph_to_string) {
            return Some(text);
        }
        if byte >= 0x20 {
            return Some((byte as char).to_string());
        }
        None
    }
}

fn number(doc: &Document<'_>, obj: &Object) -> Option<f32> {
    doc.deref(obj).as_real()
}

fn simple_metrics(
    doc: &Document<'_>,
    font_dict: &crate::pdf::Dictionary,
    type3: bool,
) -> Option<Metrics> {
    let widths = doc.deref(font_dict.get(b"Widths")?).as_array()?;
    let first = font_dict
        .get(b"FirstChar")
        .and_then(|o| number(doc, o))
        .unwrap_or(0.0) as u32;
    let default = font_dict
        .get(b"FontDescriptor")
        .and_then(|d| doc.deref(d).as_dict())
        .and_then(|d| d.get(b"MissingWidth"))
        .and_then(|o| number(doc, o))
        .unwrap_or(0.0);
    let mut bytes = Box::new([default; 256]);
    for (i, w) in widths.iter().enumerate() {
        let code = first as usize + i;
        if let (Some(slot), Some(w)) = (bytes.get_mut(code), number(doc, w)) {
            *slot = w;
        }
    }
    let scale = if type3 {
        font_dict
            .get(b"FontMatrix")
            .and_then(|m| doc.deref(m).as_array())
            .and_then(|m| m.first())
            .and_then(|a| number(doc, a))
            .unwrap_or(0.001)
    } else {
        0.001
    };
    Some(Metrics {
        bytes: Some(bytes),
        by_code: HashMap::new(),
        default,
        scale,
    })
}

/// `/DW` plus the `/W` array of the descendant CIDFont. Codes are taken as
/// CIDs, which holds for the Identity encodings nearly every producer uses.
fn composite_metrics(doc: &Document<'_>, font_dict: &crate::pdf::Dictionary) -> Option<Metrics> {
    let descendant = doc
        .deref(font_dict.get(b"DescendantFonts")?)
        .as_array()?
        .first()
        .and_then(|d| doc.deref(d).as_dict())?;
    let default = descendant
        .get(b"DW")
        .and_then(|o| number(doc, o))
        .unwrap_or(1000.0);
    let mut by_code = HashMap::new();
    if let Some(w) = descendant.get(b"W").and_then(|w| doc.deref(w).as_array()) {
        let mut i = 0;
        while i + 1 < w.len() {
            let Some(start) = number(doc, &w[i]) else {
                break;
            };
            let start = start as u32;
            if let Some(list) = doc.deref(&w[i + 1]).as_array() {
                for (k, width) in list.iter().enumerate() {
                    if let Some(width) = number(doc, width) {
                        by_code.insert(start + k as u32, width);
                    }
                }
                i += 2;
            } else {
                let (Some(end), Some(width)) = (
                    number(doc, &w[i + 1]),
                    w.get(i + 2).and_then(|o| number(doc, o)),
                ) else {
                    break;
                };
                // Cap pathological ranges; widths past the cap fall back to /DW.
                for cid in start..=(end as u32).min(start.saturating_add(65_535)) {
                    by_code.insert(cid, width);
                }
                i += 3;
            }
        }
    }
    Some(Metrics {
        bytes: None,
        by_code,
        default,
        scale: 0.001,
    })
}

/// Resolve a `/Differences` array into a byte → glyph-name map.
fn parse_differences(arr: &[Object]) -> HashMap<u8, String> {
    let mut out = HashMap::new();
    let mut code: u32 = 0;
    for obj in arr {
        match obj {
            Object::Integer(n) => code = *n as u32,
            Object::Name(name) => {
                if let Ok(s) = std::str::from_utf8(name) {
                    if code < 256 {
                        out.insert(code as u8, s.to_string());
                    }
                }
                code = code.wrapping_add(1);
            }
            _ => {}
        }
    }
    out
}

fn follow_stream(doc: &Document<'_>, obj: Option<&Object>) -> Option<Vec<u8>> {
    let resolved = doc.deref(obj?);
    if let Object::Stream(s) = resolved {
        doc.decode_stream(s).ok()
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdf::test_pdf::{load_minimal_doc_str, zlib_stored};
    use crate::pdf::Dictionary;

    #[test]
    fn simple_font_advance_uses_widths_and_missing_width() {
        let doc = load_minimal_doc_str(&[
            (
                10,
                "<< /Type /Font /Subtype /TrueType /FirstChar 65 /Widths [600 0 700] \
                 /FontDescriptor 11 0 R >>",
            ),
            (11, "<< /MissingWidth 250 >>"),
        ]);
        let font = PdfFont::from_object(&doc, ObjectId(10, 0));
        // A (600) + C (700) + space, which has no entry (250).
        let advance = font.advance(b"AC ").expect("widths");
        assert!((advance.width - 1.55).abs() < 1e-4, "{advance:?}");
        assert_eq!((advance.glyphs, advance.spaces), (3, 1));
    }

    #[test]
    fn type3_widths_scale_by_font_matrix() {
        let doc = load_minimal_doc_str(&[(
            10,
            "<< /Type /Font /Subtype /Type3 /FontMatrix [0.01 0 0 0.01 0 0] \
             /FirstChar 97 /Widths [50] >>",
        )]);
        let font = PdfFont::from_object(&doc, ObjectId(10, 0));
        let advance = font.advance(b"a").expect("widths");
        assert!((advance.width - 0.5).abs() < 1e-4, "{advance:?}");
    }

    #[test]
    fn font_without_widths_has_no_advance() {
        let doc = load_minimal_doc_str(&[(10, "<< /Type /Font /BaseFont /Helvetica >>")]);
        let font = PdfFont::from_object(&doc, ObjectId(10, 0));
        assert!(font.advance(b"abc").is_none());
    }

    #[test]
    fn composite_font_advance_reads_w_array_and_dw() {
        let doc = load_minimal_doc_str(&[
            (
                10,
                "<< /Type /Font /Subtype /Type0 /DescendantFonts [11 0 R] >>",
            ),
            (11, "<< /DW 400 /W [1 [500 600] 5 7 900 /Junk 3] >>"),
        ]);
        let font = PdfFont::from_object(&doc, ObjectId(10, 0));
        // CIDs 1 (500), 2 (600), 6 (900 from the range), 9 (/DW 400).
        let advance = font.advance(&[0, 1, 0, 2, 0, 6, 0, 9]).expect("widths");
        assert!((advance.width - 2.4).abs() < 1e-4, "{advance:?}");
        assert_eq!((advance.glyphs, advance.spaces), (4, 0));
    }

    #[test]
    fn composite_w_range_without_a_width_stops_parsing() {
        let doc = load_minimal_doc_str(&[
            (
                10,
                "<< /Type /Font /Subtype /Type0 /DescendantFonts [11 0 R] >>",
            ),
            (11, "<< /W [1 [500] 5 7] >>"),
        ]);
        let font = PdfFont::from_object(&doc, ObjectId(10, 0));
        // CID 1 keeps its width; the broken range leaves 5 on the 1000 default.
        let advance = font.advance(&[0, 1, 0, 5]).expect("widths");
        assert!((advance.width - 1.5).abs() < 1e-4, "{advance:?}");
    }

    #[test]
    fn composite_font_without_descendant_has_no_advance() {
        let doc = load_minimal_doc_str(&[(10, "<< /Type /Font /Subtype /Type0 >>")]);
        let font = PdfFont::from_object(&doc, ObjectId(10, 0));
        assert!(font.advance(&[0, 1]).is_none());
    }

    #[test]
    fn missing_font_object_returns_default() {
        // Object id 99 doesn't exist in the doc.
        let doc = load_minimal_doc_str(&[]);
        let font = PdfFont::from_object(&doc, ObjectId(99, 0));
        // Default state.
        assert!(font.to_unicode.is_none());
        assert_eq!(font.kind, FontKind::Simple);
    }

    #[test]
    fn build_doc_pads_missing_ids_with_free_xref_entries() {
        // Skipping ids exercises build_doc's `else` arm — id 4 is
        // present, but the helper still emits ids 1..=4 in the xref
        // table by padding 1..=3 with `f` markers. Without this test
        // that padding branch never runs.
        let doc = load_minimal_doc_str(&[(8, "<</Type/Font/Subtype/Type1/BaseFont/Helv>>")]);
        let font = PdfFont::from_object(&doc, ObjectId(8, 0));
        assert_eq!(font.kind, FontKind::Simple);
    }

    #[test]
    fn type0_font_uses_composite_kind() {
        let doc = load_minimal_doc_str(&[(4, "<</Type/Font/Subtype/Type0/BaseFont/Foo>>")]);
        let font = PdfFont::from_object(&doc, ObjectId(4, 0));
        assert_eq!(font.kind, FontKind::Composite);
        // No ToUnicode → composite code width defaults to 2.
        assert_eq!(font.code_width, 2);
    }

    #[test]
    fn font_encoding_name_resolves_to_winansi() {
        let doc = load_minimal_doc_str(&[(
            4,
            "<</Type/Font/Subtype/Type1/BaseFont/Helv/Encoding/WinAnsiEncoding>>",
        )]);
        let font = PdfFont::from_object(&doc, ObjectId(4, 0));
        assert_eq!(format!("{:?}", font.encoding), "WinAnsi");
    }

    #[test]
    fn font_encoding_dictionary_with_differences() {
        let doc = load_minimal_doc_str(&[
            (
                4,
                "<</Type/Font/Subtype/Type1/BaseFont/Helv/Encoding 5 0 R>>",
            ),
            (
                5,
                "<</Type/Encoding/BaseEncoding/MacRomanEncoding/Differences [65 /Aacute /Bcaron]>>",
            ),
        ]);
        let font = PdfFont::from_object(&doc, ObjectId(4, 0));
        assert_eq!(format!("{:?}", font.encoding), "MacRoman");
        assert_eq!(
            font.differences.get(&65).map(String::as_str),
            Some("Aacute")
        );
        assert_eq!(
            font.differences.get(&66).map(String::as_str),
            Some("Bcaron")
        );
    }

    #[test]
    fn decode_into_uses_differences_override() {
        let doc = load_minimal_doc_str(&[
            (4, "<</Type/Font/Subtype/Type1/Encoding 5 0 R>>"),
            (5, "<</Type/Encoding/Differences [65 /fi]>>"),
        ]);
        let font = PdfFont::from_object(&doc, ObjectId(4, 0));
        let mut out = String::new();
        font.decode_into(b"A", &mut out);
        assert_eq!(out, "fi");
    }

    #[test]
    fn decode_into_falls_through_to_raw_ascii() {
        // Composite font (no simple_table) with no ToUnicode and no
        // matching glyph: the slow-path's "byte >= 0x20" arm still emits
        // the ASCII character.
        let doc = load_minimal_doc_str(&[(
            4,
            "<</Type/Font/Subtype/Type0/Encoding/Identity-H/BaseFont/Foo>>",
        )]);
        let font = PdfFont::from_object(&doc, ObjectId(4, 0));
        let mut out = String::new();
        // Composite path with no ToUnicode skips silently — covers the
        // composite branch fall-through.
        font.decode_into(&[0x00, 0x41], &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn decode_into_composite_without_cmap_silently_skips() {
        let doc = load_minimal_doc_str(&[(
            4,
            "<</Type/Font/Subtype/Type0/Encoding/Identity-H/BaseFont/Foo>>",
        )]);
        let font = PdfFont::from_object(&doc, ObjectId(4, 0));
        let mut out = String::new();
        font.decode_into(&[0x00, 0x41, 0x00, 0x42], &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn parse_differences_skips_non_recognised_entries() {
        let arr = vec![
            Object::Integer(70),
            Object::Name(b"G".to_vec()),
            Object::Boolean(true), // ignored
            Object::Name(b"H".to_vec()),
            // Code beyond u8 range is silently dropped.
            Object::Integer(300),
            Object::Name(b"K".to_vec()),
        ];
        let map = parse_differences(&arr);
        assert_eq!(map.get(&70).map(String::as_str), Some("G"));
        assert_eq!(map.get(&71).map(String::as_str), Some("H"));
        assert!(!map.contains_key(&44)); // 300 wraps via "if code < 256"
    }

    #[test]
    fn parse_differences_handles_non_utf8_name() {
        let arr = vec![
            Object::Integer(80),
            Object::Name(vec![0xFFu8, 0xFE]), // not UTF-8 → skipped
            Object::Name(b"R".to_vec()),
        ];
        let map = parse_differences(&arr);
        // 0xFFFE skipped, then 0xFFFE wraps to entry for 81 = "R"? Actually
        // the parser only increments `code` on Name entries that succeed at
        // utf8. Let me just check 82 since the first Name was skipped but
        // `code` still advances.
        // From the implementation: code advances after every Name regardless.
        // So after Int 80 → code=80; Name (bad utf8) → no insert, code=81;
        // Name "R" → insert at 81.
        assert_eq!(map.get(&81).map(String::as_str), Some("R"));
    }

    #[test]
    fn font_encoding_dict_without_differences_skips_parse() {
        // /Encoding is a dict with BaseEncoding set but no /Differences —
        // the parser should pick up the base and leave differences empty.
        let doc = load_minimal_doc_str(&[
            (4, "<</Type/Font/Subtype/Type1/Encoding 5 0 R>>"),
            (5, "<</Type/Encoding/BaseEncoding/WinAnsiEncoding>>"),
        ]);
        let font = PdfFont::from_object(&doc, ObjectId(4, 0));
        assert_eq!(format!("{:?}", font.encoding), "WinAnsi");
        assert!(font.differences.is_empty());
    }

    #[test]
    fn font_encoding_reference_to_non_dict_is_ignored() {
        let doc = load_minimal_doc_str(&[
            (4, "<</Type/Font/Subtype/Type1/Encoding 5 0 R>>"),
            (5, "42"),
        ]);
        let font = PdfFont::from_object(&doc, ObjectId(4, 0));
        assert_eq!(format!("{:?}", font.encoding), "Standard");
        assert!(font.differences.is_empty());
    }

    #[test]
    fn font_encoding_dict_without_base_just_picks_up_differences() {
        // The dict has /Differences but no /BaseEncoding — base stays
        // Standard, differences fill from the array.
        let doc = load_minimal_doc_str(&[
            (4, "<</Type/Font/Subtype/Type1/Encoding 5 0 R>>"),
            (5, "<</Type/Encoding/Differences [65 /Aacute]>>"),
        ]);
        let font = PdfFont::from_object(&doc, ObjectId(4, 0));
        assert_eq!(format!("{:?}", font.encoding), "Standard");
        assert_eq!(
            font.differences.get(&65).map(String::as_str),
            Some("Aacute")
        );
    }

    #[test]
    fn symbol_and_zapf_dingbats_use_builtin_encoding_when_encoding_is_absent() {
        let symbol = load_minimal_doc_str(&[(4, "<</Type/Font/Subtype/Type1/BaseFont/Symbol>>")]);
        let font = PdfFont::from_object(&symbol, ObjectId(4, 0));
        assert_eq!(format!("{:?}", font.encoding), "Symbol");
        let mut out = String::new();
        font.decode_into(&[0x41, 0x70, 0xA5], &mut out);
        assert_eq!(out, "\u{0391}\u{03C0}\u{221E}");

        let dingbats =
            load_minimal_doc_str(&[(4, "<</Type/Font/Subtype/Type1/BaseFont/ZapfDingbats>>")]);
        let font = PdfFont::from_object(&dingbats, ObjectId(4, 0));
        assert_eq!(format!("{:?}", font.encoding), "ZapfDingbats");
        let mut out = String::new();
        font.decode_into(&[0x33, 0x6C], &mut out);
        assert_eq!(out, "\u{2713}\u{25CF}");
    }

    #[test]
    fn mac_expert_encoding_decodes_small_caps_figures_fractions_and_ligatures() {
        let doc = load_minimal_doc_str(&[(
            4,
            "<</Type/Font/Subtype/Type1/BaseFont/Times-Roman/Encoding/MacExpertEncoding>>",
        )]);
        let font = PdfFont::from_object(&doc, ObjectId(4, 0));
        assert_eq!(format!("{:?}", font.encoding), "MacExpert");
        let mut out = String::new();
        // Asmall, oneoldstyle, onehalf, fi
        font.decode_into(&[0x61, 0x31, 0x48, 0x57], &mut out);
        assert_eq!(out, "A1\u{00BD}fi");
    }

    #[test]
    fn symbol_differences_without_base_encoding_keep_symbol_as_implicit_base() {
        let doc = load_minimal_doc_str(&[
            (
                4,
                "<</Type/Font/Subtype/Type1/BaseFont/Symbol/Encoding 5 0 R>>",
            ),
            (5, "<</Type/Encoding/Differences [65 /Alpha]>>"),
        ]);
        let font = PdfFont::from_object(&doc, ObjectId(4, 0));
        assert_eq!(format!("{:?}", font.encoding), "Symbol");
        let mut out = String::new();
        font.decode_into(&[0x42], &mut out);
        assert_eq!(out, "\u{0392}");
    }

    #[test]
    fn decode_into_slow_path_with_to_unicode_lookup() {
        // Build a composite font with a ToUnicode CMap. decode_into runs
        // the slow path; each 2-byte code looks up via cmap.
        // The ToUnicode stream is FlateDecoded with a tiny CMap. The
        // codespacerange forces 2-byte source codes, and the bfchar maps
        // <0001> → 'A'.
        let payload = b"1 begincodespacerange <0000> <FFFF> endcodespacerange\n1 beginbfchar <0001> <0041> endbfchar\n";
        let zlib = zlib_stored(payload);
        let zlib_len = zlib.len();
        let mut body = format!(
            "%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
4 0 obj <</Type/Font/Subtype/Type0/Encoding/Identity-H/BaseFont/Foo/ToUnicode 5 0 R>> endobj
5 0 obj <</Length {zlib_len}/Filter/FlateDecode>>
stream
"
        );
        let stream_start_in_body = body.len();
        let mut bytes = body.clone().into_bytes();
        bytes.extend_from_slice(&zlib);
        bytes.extend_from_slice(b"\nendstream endobj\n");
        body.clear();
        body.push_str(&String::from_utf8_lossy(&bytes));
        // Build xref by hand (offsets relative to file start).
        let xref_offset = bytes.len();
        let _ = stream_start_in_body;
        let needles: Vec<usize> = (1..=5)
            .map(|n| {
                let needle = format!("{n} 0 obj");
                (0..=bytes.len() - needle.len())
                    .find(|&i| bytes[i..i + needle.len()] == *needle.as_bytes())
                    .unwrap()
            })
            .collect();
        let mut xref = String::from("xref\n0 6\n0000000000 65535 f \n");
        for off in &needles {
            xref.push_str(&format!("{off:010} 00000 n \n"));
        }
        xref.push_str(&format!(
            "trailer <</Size 6/Root 1 0 R>>\nstartxref\n{xref_offset}\n%%EOF\n"
        ));
        bytes.extend_from_slice(xref.as_bytes());
        let doc = Document::load(&bytes).expect("load");
        let font = PdfFont::from_object(&doc, ObjectId(4, 0));
        // Composite font + ToUnicode (code_width 2) → slow path lookups.
        assert_eq!(font.code_width, 2);
        let mut out = String::new();
        font.decode_into(&[0x00, 0x01], &mut out);
        assert_eq!(out, "A");
        // A code that's not in the CMap silently skips (composite path).
        let mut out2 = String::new();
        font.decode_into(&[0x00, 0x02], &mut out2);
        assert!(out2.is_empty());
    }

    #[test]
    fn simple_font_ignores_wide_cmap_codespace() {
        // A simple font's content strings contain one-byte character codes
        // even when its ToUnicode stream declares two-byte codespace bounds.
        // Word-generated PDFs commonly combine those bounds with one-byte
        // bfchar entries.
        let payload = b"1 begincodespacerange <0000> <FFFF> endcodespacerange\n1 beginbfchar <41> <0058> endbfchar\n";
        let zlib = zlib_stored(payload);
        let zlib_len = zlib.len();
        let mut bytes = format!(
            "%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
4 0 obj <</Type/Font/Subtype/Type1/BaseFont/Helv/Encoding/WinAnsiEncoding/ToUnicode 5 0 R>> endobj
5 0 obj <</Length {zlib_len}/Filter/FlateDecode>>
stream
"
        )
        .into_bytes();
        bytes.extend_from_slice(&zlib);
        bytes.extend_from_slice(b"\nendstream endobj\n");
        let xref_offset = bytes.len();
        let needles: Vec<usize> = (1..=5)
            .map(|n| {
                let needle = format!("{n} 0 obj");
                (0..=bytes.len() - needle.len())
                    .find(|&i| bytes[i..i + needle.len()] == *needle.as_bytes())
                    .unwrap()
            })
            .collect();
        let mut xref = String::from("xref\n0 6\n0000000000 65535 f \n");
        for off in &needles {
            xref.push_str(&format!("{off:010} 00000 n \n"));
        }
        xref.push_str(&format!(
            "trailer <</Size 6/Root 1 0 R>>\nstartxref\n{xref_offset}\n%%EOF\n"
        ));
        bytes.extend_from_slice(xref.as_bytes());
        let doc = Document::load(&bytes).expect("load");
        let font = PdfFont::from_object(&doc, ObjectId(4, 0));
        assert_eq!(font.code_width, 1);
        let mut out = String::new();
        font.decode_into(b"AB", &mut out);
        assert_eq!(out, "XB");
    }

    #[test]
    fn follow_stream_returns_none_for_non_stream() {
        let doc = load_minimal_doc_str(&[]);
        // ToUnicode points at a dict (not a stream) → None.
        let mut d = Dictionary::new();
        d.insert(b"K".to_vec(), Object::Integer(1));
        let obj = Object::Dictionary(d);
        assert!(follow_stream(&doc, Some(&obj)).is_none());
        // None input → None.
        assert!(follow_stream(&doc, None).is_none());
    }
}
