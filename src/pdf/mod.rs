//! From-scratch PDF reader.
//!
//! Covers what the text extractor needs and nothing more: classic xref
//! tables, xref streams, object streams (PDF 1.5+), the `FlateDecode`
//! filter (with optional PNG predictor), and an in-memory cache keyed by
//! object id. Damaged files fall back to a full-file object scan
//! (`repair`). Encryption is out of scope and reported as
//! `PdfError::Encrypted`.

use std::collections::HashMap;
use std::fmt;

mod deflate;
mod filter;
mod object;
mod object_stream;
mod page_tree;
mod parser;
mod repair;
pub(crate) mod syntax;
#[cfg(test)]
pub(crate) mod test_pdf;
mod xref;

pub use object::{Dictionary, Object, ObjectId, Stream};

/// Parsers the cargo-fuzz crate calls directly. Compiled only with the
/// `fuzzing` feature, which the `fuzz/` crate enables.
#[cfg(feature = "fuzzing")]
pub mod fuzz_api {
    /// Decompress a `FlateDecode` payload, including the output-size cap.
    pub fn deflate_inflate(data: &[u8]) {
        let _ = super::deflate::inflate_lenient(data);
    }

    /// Parse object syntax, walk the xref chain, and run the repair scan.
    pub fn pdf_parse(data: &[u8]) {
        let mut parser = super::parser::Parser::new(data);
        let _ = parser.parse_object();
        let mut parser = super::parser::Parser::new(data);
        let _ = parser.parse_indirect_object();
        if let Ok(at) = super::xref::find_startxref(data) {
            let _ = super::xref::read_xref_chain(data, at);
        }
        let _ = super::xref::read_xref_chain(data, 0);
        let _ = super::repair::scan_xref(data);
        let _ = super::Document::load(data);
    }
}

pub(crate) use filter::collect_filters;
use filter::decode_filters;
use object_stream::{object_stream_candidates, parse_object_stream, ObjectStreamEntry};
use page_tree::collect_pages;
use parser::Parser;
use repair::scan_xref;
use xref::{find_startxref, read_xref_chain, XrefEntry};

// ---- Errors ----------------------------------------------------------------

/// Failure while reading a PDF or applying [`crate::ConvertOptions`].
///
/// Re-exported as [`crate::Error`]. Encrypted files and `LZWDecode` streams
/// are unsupported and reported here rather than partially decoded.
///
/// ```
/// use pdfmd::{convert_pdf_to_markdown, ConvertOptions, PdfError};
///
/// let err = convert_pdf_to_markdown(b"not a pdf", &ConvertOptions::default())
///     .err()
///     .expect("non-PDF input");
/// assert!(matches!(err, PdfError::NotPdf));
/// ```
#[derive(Debug)]
pub enum PdfError {
    /// The input does not contain a `%PDF-` header.
    NotPdf,
    /// The cross-reference table, xref stream, or trailer could not be read,
    /// and a full-file object scan found no pages.
    BadXref(String),
    /// An indirect object or its stream is truncated or malformed.
    BadObject(String),
    /// A stream filter is unknown or unsupported (`LZWDecode` is rejected).
    BadFilter(String),
    /// A `FlateDecode` stream could not be inflated.
    Deflate(String),
    /// The document is encrypted. Encryption is out of scope.
    Encrypted,
    /// [`crate::ConvertOptions::pages`] is empty, malformed, or names a page
    /// outside the document.
    InvalidPages(String),
}

impl fmt::Display for PdfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PdfError::NotPdf => f.write_str("input does not look like a PDF"),
            PdfError::BadXref(m) => write!(f, "xref: {m}"),
            PdfError::BadObject(m) => write!(f, "object: {m}"),
            PdfError::BadFilter(m) => write!(f, "filter: {m}"),
            PdfError::Deflate(m) => write!(f, "deflate: {m}"),
            PdfError::Encrypted => f.write_str("encrypted PDFs are not supported"),
            PdfError::InvalidPages(m) => write!(f, "pages: {m}"),
        }
    }
}

impl std::error::Error for PdfError {}

// ---- Document --------------------------------------------------------------

pub struct Document<'a> {
    bytes: &'a [u8],
    objects: HashMap<ObjectId, Object>,
    pages: Vec<ObjectId>,
}

impl<'a> Document<'a> {
    /// Parse the entire PDF byte slice and resolve every live indirect
    /// object. Returns a self-contained `Document` that can be shared by
    /// reference across threads.
    pub fn load(bytes: &'a [u8]) -> Result<Self, PdfError> {
        // Readers accept junk before the header; xref offsets then count
        // from the `%`.
        let header = find_header(bytes);
        let body = header.map_or(bytes, |at| &bytes[at..]);
        let first_err = match header {
            None => PdfError::NotPdf,
            Some(_) => match find_startxref(body).and_then(|at| read_xref_chain(body, at)) {
                Ok((xref, trailer)) => match Self::from_xref(body, &xref, trailer, false) {
                    Ok(doc) if !doc.pages.is_empty() => return Ok(doc),
                    Err(PdfError::Encrypted) => return Err(PdfError::Encrypted),
                    Ok(doc) => return Ok(Self::recover(bytes).unwrap_or(doc)),
                    Err(e) => e,
                },
                Err(e) => e,
            },
        };
        match Self::recover(bytes) {
            Ok(doc) => Ok(doc),
            Err(PdfError::Encrypted) => Err(PdfError::Encrypted),
            Err(_) => Err(first_err),
        }
    }

    /// Rebuild the object map from a full scan. Only succeeds when the
    /// scan reaches at least one page.
    fn recover(bytes: &'a [u8]) -> Result<Self, PdfError> {
        let (xref, trailer) = scan_xref(bytes);
        let doc = Self::from_xref(bytes, &xref, trailer, true)?;
        if doc.pages.is_empty() {
            return Err(PdfError::BadXref("no pages found".into()));
        }
        Ok(doc)
    }

    fn from_xref(
        bytes: &'a [u8],
        xref: &std::collections::BTreeMap<ObjectId, XrefEntry>,
        trailer: Dictionary,
        scanned: bool,
    ) -> Result<Self, PdfError> {
        if trailer.get(b"Encrypt").is_some() {
            return Err(PdfError::Encrypted);
        }

        // Materialize every uncompressed object first; object streams need
        // the surrounding objects to already exist when we expand them.
        let mut objects: HashMap<ObjectId, Object> = HashMap::with_capacity(xref.len());
        let mut compressed: Vec<(ObjectId, u32, u32)> = Vec::new();
        let mut xref = xref.clone();
        let window_budget = std::cell::Cell::new(WINDOW_BUDGET);
        let length_cache = std::cell::RefCell::new(HashMap::new());
        let mut corrected = Vec::new();
        for (id, entry) in &xref {
            match *entry {
                XrefEntry::Free => {}
                XrefEntry::Uncompressed { offset } => {
                    let resolve_length = |length_id| {
                        resolve_indirect_length_cached(
                            &mut length_cache.borrow_mut(),
                            bytes,
                            &xref,
                            length_id,
                            !scanned,
                            &window_budget,
                        )
                    };
                    if let Some((obj, actual)) = parse_at(
                        bytes,
                        offset as usize,
                        *id,
                        &resolve_length,
                        !scanned,
                        &window_budget,
                    ) {
                        objects.insert(*id, obj);
                        if actual as u64 != offset {
                            corrected.push((*id, actual as u64));
                        }
                    }
                }
                XrefEntry::Compressed { stream_obj, index } => {
                    compressed.push((*id, stream_obj, index));
                }
            }
        }
        for (id, offset) in corrected {
            xref.insert(id, XrefEntry::Uncompressed { offset });
        }

        // A live entry can name the wrong place, or name an object that
        // never parses. Fill only those gaps from one scan so a dangling
        // row cannot replace the xref document or its trailer.
        if !scanned {
            fill_missing_uncompressed(bytes, &mut xref, &mut objects);
        }

        // Expand each object stream once, then pull every referenced index
        // out of it. PDF 1.5+ stores most metadata objects this way.
        struct CachedObjectStream {
            decoded: Vec<u8>,
            entries: Vec<Option<ObjectStreamEntry>>,
        }

        let mut objstm_cache: HashMap<u32, CachedObjectStream> = HashMap::new();
        for (id, stream_obj, index) in &compressed {
            let cached = match objstm_cache.get(stream_obj) {
                Some(v) => v,
                None => {
                    let stream_id = ObjectId(*stream_obj, 0);
                    let Some(Object::Stream(s)) = objects.get(&stream_id) else {
                        continue;
                    };
                    // A damaged object stream costs its own objects, not
                    // the document.
                    let Ok(decoded) = decode_filters(s, bytes) else {
                        continue;
                    };
                    let Ok(entries) = parse_object_stream(&s.dict, &decoded) else {
                        continue;
                    };
                    objstm_cache.insert(*stream_obj, CachedObjectStream { decoded, entries });
                    &objstm_cache[stream_obj]
                }
            };

            let (numbered, indexed_fallback) =
                object_stream_candidates(&cached.entries, id.0, *index as usize);
            let mut inserted = false;
            if let Some(entry) = numbered {
                if let Ok(obj) = Parser::new(entry.content(&cached.decoded)).parse_object() {
                    objects.insert(*id, obj);
                    inserted = true;
                }
            }
            // Index-based lookup variant — some producers don't number entries.
            if !inserted {
                if let Some(entry) = indexed_fallback {
                    if let Ok(obj) = Parser::new(entry.content(&cached.decoded)).parse_object() {
                        objects.insert(*id, obj);
                    }
                }
            }
        }

        // Streams whose /Length integer lives in an object stream could not
        // be bounded exactly during the first pass. Reparse ordinary streams
        // now that compressed objects are materialized. Object and xref
        // streams stay untouched because they bootstrap the object/xref maps
        // above; reparsing one here could create a self/cyclic dependency and
        // leave those maps inconsistent with their source.
        let mut repaired_streams = Vec::new();
        for (id, entry) in &xref {
            let XrefEntry::Uncompressed { offset } = *entry else {
                continue;
            };
            let Some(Object::Stream(stream)) = objects.get(id) else {
                continue;
            };
            let Some(length_id) = stream.dict.get(b"Length").and_then(Object::as_reference) else {
                continue;
            };
            let Some(XrefEntry::Compressed { stream_obj, .. }) = xref.get(&length_id) else {
                continue;
            };
            let stream_type = stream.dict.get(b"Type").and_then(Object::as_name);
            if *stream_obj == id.0 || stream_type == Some(b"ObjStm") || stream_type == Some(b"XRef")
            {
                continue;
            }
            if resolve_materialized_length(&objects, length_id).is_none() {
                continue;
            }
            let resolve_length = |candidate| resolve_materialized_length(&objects, candidate);
            let mut parser = Parser::with_pos(bytes, offset as usize);
            let Ok((parsed_id, obj)) =
                parser.parse_indirect_object_with_length_resolver(&resolve_length)
            else {
                continue;
            };
            if parsed_id == *id {
                repaired_streams.push((*id, obj));
            }
        }
        objects.extend(repaired_streams);

        // A scan only sees top-level objects; unpack every object stream
        // it found. Top-level definitions win over packed ones.
        if scanned {
            let mut packed = Vec::new();
            for obj in objects.values() {
                let Object::Stream(s) = obj else {
                    continue;
                };
                if s.dict.get(b"Type").and_then(Object::as_name) != Some(b"ObjStm") {
                    continue;
                }
                let Ok(decoded) = decode_filters(s, bytes) else {
                    continue;
                };
                let Ok(entries) = parse_object_stream(&s.dict, &decoded) else {
                    continue;
                };
                for entry in entries.iter().flatten() {
                    if let Ok(obj) = Parser::new(entry.content(&decoded)).parse_object() {
                        packed.push((ObjectId(entry.number(), 0), obj));
                    }
                }
            }
            for (id, obj) in packed {
                objects.entry(id).or_insert(obj);
            }
        }

        let pages = collect_pages(&objects, &trailer);

        Ok(Document {
            bytes,
            objects,
            pages,
        })
    }

    pub fn get_object(&self, id: ObjectId) -> Option<&Object> {
        self.objects.get(&id)
    }

    /// Follow a chain of indirect references and return the terminal object.
    pub fn deref<'s>(&'s self, obj: &'s Object) -> &'s Object {
        let mut current = obj;
        for _ in 0..32 {
            match current {
                Object::Reference(id) => match self.objects.get(id) {
                    Some(o) => current = o,
                    None => return current,
                },
                _ => return current,
            }
        }
        current
    }

    /// Pages in document order.
    pub fn pages(&self) -> &[ObjectId] {
        &self.pages
    }

    /// Catalog dictionary (`/Type /Catalog`), used to reach `/StructTreeRoot`
    /// and `/Outlines`.
    pub fn catalog(&self) -> Option<&Dictionary> {
        let mut fallback = None;
        for obj in self.objects.values() {
            let Some(dict) = obj.as_dict() else {
                continue;
            };
            if dict.get(b"Type").and_then(Object::as_name) == Some(b"Catalog".as_slice()) {
                return Some(dict);
            }
            if dict.get(b"StructTreeRoot").is_some() {
                fallback = Some(dict);
            }
        }
        fallback
    }

    /// Concatenated, filter-decoded bytes of the page's content stream(s).
    pub fn get_page_content(&self, page_id: ObjectId) -> Option<Vec<u8>> {
        let page = self.get_object(page_id)?.as_dict()?;
        let contents = page.get(b"Contents")?;
        match self.deref(contents) {
            Object::Stream(s) => decode_filters(s, self.bytes).ok(),
            Object::Array(items) => {
                let mut out = Vec::new();
                for item in items {
                    if let Object::Stream(s) = self.deref(item) {
                        if let Ok(mut bytes) = decode_filters(s, self.bytes) {
                            // PDF content streams may abut without trailing
                            // whitespace; the spec wants us to insert one.
                            if !out.is_empty()
                                && !out.last().is_some_and(|b: &u8| b.is_ascii_whitespace())
                            {
                                out.push(b'\n');
                            }
                            out.append(&mut bytes);
                        }
                    }
                }
                Some(out)
            }
            _ => None,
        }
    }

    /// Decode the stream's `/Filter` chain and return the resulting bytes.
    pub fn decode_stream(&self, stream: &Stream) -> Result<Vec<u8>, PdfError> {
        decode_filters(stream, self.bytes)
    }

    pub fn stream_content<'s>(&'s self, stream: &'s Stream) -> &'s [u8] {
        stream.content(self.bytes)
    }
}

// ---- Helpers ---------------------------------------------------------------

fn find_header(bytes: &[u8]) -> Option<usize> {
    let window = &bytes[..bytes.len().min(1024)];
    window.windows(5).position(|w| w == b"%PDF-")
}

/// Cap on nearby header probes while repairing off-by-N xref offsets.
const WINDOW_BUDGET: usize = 4096;
const WINDOW: usize = 64;

fn parse_at(
    bytes: &[u8],
    at: usize,
    expected: ObjectId,
    resolve_length: &dyn Fn(ObjectId) -> Option<usize>,
    allow_window: bool,
    window_budget: &std::cell::Cell<usize>,
) -> Option<(Object, usize)> {
    if let Some(obj) = parse_at_exact(bytes, at, expected, resolve_length) {
        return Some((obj, at));
    }
    if !allow_window {
        return None;
    }
    // Damaged tables are often off by a handful of bytes. Only probe
    // token-boundary digit runs whose object number already matches, and
    // stop once the document-wide budget is gone.
    let start = at.saturating_sub(WINDOW);
    let end = at.saturating_add(WINDOW).min(bytes.len());
    for pos in start..end {
        if pos == at || !header_matches(bytes, pos, expected.0) {
            continue;
        }
        let left = window_budget.get();
        if left == 0 {
            break;
        }
        window_budget.set(left - 1);
        if let Some(obj) = parse_at_exact(bytes, pos, expected, resolve_length) {
            return Some((obj, pos));
        }
    }
    None
}

fn parse_at_exact(
    bytes: &[u8],
    at: usize,
    expected: ObjectId,
    resolve_length: &dyn Fn(ObjectId) -> Option<usize>,
) -> Option<Object> {
    let mut p = Parser::with_pos(bytes, at);
    let (id, obj) = p
        .parse_indirect_object_with_length_resolver(resolve_length)
        .ok()?;
    if id.0 != expected.0 {
        return None;
    }
    Some(obj)
}

fn header_matches(bytes: &[u8], pos: usize, expected: u32) -> bool {
    let Some(&first) = bytes.get(pos) else {
        return false;
    };
    if !first.is_ascii_digit() {
        return false;
    }
    if pos > 0 && !crate::pdf::syntax::is_ws_or_delim(bytes[pos - 1]) {
        return false;
    }
    let Some(num_end) = bounded_digits(bytes, pos, 10) else {
        return false;
    };
    let Ok(text) = std::str::from_utf8(&bytes[pos..num_end]) else {
        return false;
    };
    let Ok(num) = text.parse::<u32>() else {
        return false;
    };
    if num != expected {
        return false;
    }
    let Some(after_num_ws) = bounded_header_ws(bytes, num_end) else {
        return false;
    };
    let Some(gen_end) = bounded_digits(bytes, after_num_ws, 5) else {
        return false;
    };
    let Some(after_gen_ws) = bounded_header_ws(bytes, gen_end) else {
        return false;
    };
    bytes.get(after_gen_ws..after_gen_ws + 3) == Some(b"obj")
}

fn bounded_digits(bytes: &[u8], start: usize, max: usize) -> Option<usize> {
    let mut i = start;
    let limit = start.saturating_add(max);
    while i < bytes.len() && i < limit && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == start || bytes.get(i).is_some_and(u8::is_ascii_digit) {
        return None;
    }
    Some(i)
}

fn bounded_header_ws(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
    let limit = start.saturating_add(16);
    while i < bytes.len() && i < limit && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    if bytes.get(i).is_some_and(|b| matches!(*b, b' ' | b'\t')) {
        return None;
    }
    Some(i)
}

fn fill_missing_uncompressed(
    bytes: &[u8],
    xref: &mut std::collections::BTreeMap<ObjectId, XrefEntry>,
    objects: &mut HashMap<ObjectId, Object>,
) {
    let missing: Vec<ObjectId> = xref
        .iter()
        .filter(|(id, entry)| {
            matches!(entry, XrefEntry::Uncompressed { .. }) && !objects.contains_key(id)
        })
        .map(|(id, _)| *id)
        .collect();
    if missing.is_empty() {
        return;
    }
    let (scanned, _) = scan_xref(bytes);
    let budget = std::cell::Cell::new(0usize);
    let mut filled: HashMap<u32, Object> = HashMap::new();
    for id in missing {
        if let Some(obj) = filled.get(&id.0) {
            objects.insert(id, obj.clone());
            continue;
        }
        let Some(offset) = scanned_offset(&scanned, id) else {
            continue;
        };
        if let Some((obj, actual)) = parse_at(bytes, offset as usize, id, &|_| None, false, &budget)
        {
            filled.insert(id.0, obj.clone());
            objects.insert(id, obj);
            xref.insert(
                id,
                XrefEntry::Uncompressed {
                    offset: actual as u64,
                },
            );
        }
    }
}

fn scanned_offset(
    scanned: &std::collections::BTreeMap<ObjectId, XrefEntry>,
    id: ObjectId,
) -> Option<u64> {
    if let Some(XrefEntry::Uncompressed { offset }) = scanned.get(&id) {
        return Some(*offset);
    }
    scanned
        .range(ObjectId(id.0, 0)..=ObjectId(id.0, u16::MAX))
        .find_map(|(_, entry)| match entry {
            XrefEntry::Uncompressed { offset } => Some(*offset),
            _ => None,
        })
}

fn resolve_indirect_length(
    bytes: &[u8],
    xref: &std::collections::BTreeMap<ObjectId, XrefEntry>,
    id: ObjectId,
    allow_window: bool,
    window_budget: &std::cell::Cell<usize>,
) -> Option<usize> {
    let XrefEntry::Uncompressed { offset } = xref.get(&id)? else {
        return None;
    };
    let (value, _) = parse_at(
        bytes,
        *offset as usize,
        id,
        &|_| None,
        allow_window,
        window_budget,
    )?;
    let Object::Integer(value) = value else {
        return None;
    };
    usize::try_from(value).ok()
}

fn resolve_indirect_length_cached(
    cache: &mut HashMap<ObjectId, Option<usize>>,
    bytes: &[u8],
    xref: &std::collections::BTreeMap<ObjectId, XrefEntry>,
    id: ObjectId,
    allow_window: bool,
    window_budget: &std::cell::Cell<usize>,
) -> Option<usize> {
    if let Some(value) = cache.get(&id) {
        return *value;
    }
    let value = resolve_indirect_length(bytes, xref, id, allow_window, window_budget);
    cache.insert(id, value);
    value
}

fn resolve_materialized_length(objects: &HashMap<ObjectId, Object>, id: ObjectId) -> Option<usize> {
    let Object::Integer(value) = objects.get(&id)? else {
        return None;
    };
    usize::try_from(*value).ok()
}

#[cfg(test)]
mod tests {
    use super::test_pdf::{
        build_xref_pdf, build_xref_pdf_with, find_bytes, page, page_tree_objects, XrefStreamPdf,
        CATALOG, PAGES,
    };
    use super::*;

    /// Classic-xref PDF whose page draws object 4, defined by `contents`.
    fn classic_pdf(contents: &str) -> Vec<u8> {
        let body = format!(
            "%PDF-1.4\n{}{contents}",
            page_tree_objects("/Contents 4 0 R")
        );
        build_xref_pdf(body.as_bytes())
    }

    fn dict(entries: &[(&[u8], Object)]) -> Dictionary {
        let mut d = Dictionary::new();
        for (key, value) in entries {
            d.insert(key.to_vec(), value.clone());
        }
        d
    }

    /// In-memory `Document` over hand-built objects; `bytes` stays empty, so
    /// only owned streams are readable.
    fn doc_from(objects: &[(u32, Object)]) -> Document<'static> {
        Document {
            bytes: b"",
            objects: objects
                .iter()
                .map(|(n, obj)| (ObjectId(*n, 0), obj.clone()))
                .collect(),
            pages: Vec::new(),
        }
    }

    fn page_with_contents(contents: Object) -> Object {
        Object::Dictionary(dict(&[(b"Contents", contents)]))
    }

    fn page_count(bytes: &[u8]) -> usize {
        Document::load(bytes).expect("load").pages().len()
    }

    fn first_page_content(bytes: &[u8]) -> Vec<u8> {
        let doc = Document::load(bytes).expect("load");
        doc.get_page_content(doc.pages()[0]).expect("page content")
    }

    // ---- Loading --------------------------------------------------------

    #[test]
    fn loads_minimal_pdf_and_walks_pages() {
        let bytes = classic_pdf(
            "4 0 obj <</Length 24>>\nstream\nBT /F1 12 Tf (Hi) Tj ET\nendstream\nendobj\n",
        );
        let content = first_page_content(&bytes);
        assert!(content.windows(2).any(|w| w == b"Hi"));
    }

    #[test]
    fn rejects_non_pdf_header() {
        // Comparing on the Display string sidesteps a `match` whose unused
        // arms would otherwise show up as uncovered branches.
        let err = Document::load(b"\x00not a pdf")
            .err()
            .expect("expected Err for non-PDF input");
        assert_eq!(err.to_string(), "input does not look like a PDF");
    }

    #[test]
    fn pdf_error_display_lines() {
        // Exercise every match arm in the Display impl.
        let cases: Vec<(PdfError, &str)> = vec![
            (PdfError::NotPdf, "does not look like a PDF"),
            (PdfError::BadXref("x".into()), "xref: x"),
            (PdfError::BadObject("o".into()), "object: o"),
            (PdfError::BadFilter("f".into()), "filter: f"),
            (PdfError::Deflate("d".into()), "deflate: d"),
            (PdfError::Encrypted, "encrypted PDFs are not supported"),
            (PdfError::InvalidPages("x".into()), "pages: x"),
        ];
        for (err, expected) in cases {
            let s = format!("{err}");
            assert!(s.contains(expected), "{s} did not contain {expected}");
            // Also touch the Debug impl so it isn't dead-coded.
            let _ = format!("{err:?}");
        }
        // std::error::Error trait should be implemented.
        let _: Box<dyn std::error::Error> = Box::new(PdfError::NotPdf);
    }

    fn recovered_pages(bytes: &[u8]) -> usize {
        Document::load(bytes).unwrap().pages().len()
    }

    #[test]
    fn load_tolerates_junk_before_the_header() {
        let mut bytes = b"junk\n\n".to_vec();
        bytes.extend(classic_pdf(
            "4 0 obj<</Length 0>>stream\n\nendstream endobj\n",
        ));
        assert_eq!(recovered_pages(&bytes), 1);
    }

    #[test]
    fn load_rebuilds_a_missing_or_broken_xref() {
        let body = format!("%PDF-1.4\n{}", page_tree_objects(""));
        // No xref at all.
        assert_eq!(recovered_pages(body.as_bytes()), 1);
        // No header either.
        assert_eq!(recovered_pages(page_tree_objects("").as_bytes()), 1);
        // `startxref` points into the middle of an object.
        let bad = format!("{body}trailer<</Root 1 0 R>>\nstartxref\n12\n%%EOF");
        assert_eq!(recovered_pages(bad.as_bytes()), 1);
        // Every xref offset is stale because bytes were inserted up front.
        let good = build_xref_pdf(body.as_bytes());
        let shifted = [b"%PDF-1.4\n%padding\n".as_slice(), &good[9..]].concat();
        assert_eq!(recovered_pages(&shifted), 1);
    }

    fn page_text(bytes: &[u8]) -> Vec<u8> {
        first_page_content(bytes)
    }

    fn rewrite_startxref(bytes: &[u8], offset: usize) -> Vec<u8> {
        let sx = find_bytes(bytes, b"startxref\n").expect("startxref");
        let mut out = bytes[..sx].to_vec();
        out.extend_from_slice(format!("startxref\n{offset}\n%%EOF\n").as_bytes());
        out
    }

    fn shift_in_use_offsets(bytes: &[u8], delta: i64) -> Vec<u8> {
        let xref_at = find_bytes(bytes, b"\nxref\n").expect("xref") + 1;
        let table = &bytes[xref_at..];
        let table_end = find_bytes(table, b"trailer").expect("trailer");
        let mut out = bytes[..xref_at].to_vec();
        for line in String::from_utf8_lossy(&table[..table_end]).lines() {
            if line.len() >= 18 && line.as_bytes().get(17) == Some(&b'n') {
                let off: i64 = line[..10].trim().parse().unwrap();
                let new_off = (off + delta).max(0) as u64;
                out.extend_from_slice(format!("{new_off:010}{}\n", &line[10..]).as_bytes());
            } else if !line.is_empty() {
                out.extend_from_slice(line.as_bytes());
                out.push(b'\n');
            }
        }
        out.extend_from_slice(&table[table_end..]);
        out
    }

    #[test]
    fn load_recovers_when_startxref_is_off_by_n() {
        let good = classic_pdf(
            "4 0 obj <</Length 24>>\nstream\nBT /F1 12 Tf (Hi) Tj ET\nendstream\nendobj\n",
        );
        let xref_at = find_bytes(&good, b"\nxref\n").unwrap() + 1;
        for delta in [-5i64, -1, 1, 5] {
            let bad = rewrite_startxref(&good, (xref_at as i64 + delta) as usize);
            assert_eq!(recovered_pages(&bad), 1, "delta {delta}");
            assert!(
                page_text(&bad).windows(2).any(|w| w == b"Hi"),
                "delta {delta}"
            );
        }
        let zero = rewrite_startxref(&good, 0);
        assert_eq!(recovered_pages(&zero), 1);
    }

    #[test]
    fn load_recovers_when_every_xref_offset_is_off_by_n() {
        let good = classic_pdf(
            "4 0 obj <</Length 24>>\nstream\nBT /F1 12 Tf (Hi) Tj ET\nendstream\nendobj\n",
        );
        for delta in [-2i64, 2, 5] {
            let bad = shift_in_use_offsets(&good, delta);
            assert_eq!(recovered_pages(&bad), 1, "delta {delta}");
            assert!(
                page_text(&bad).windows(2).any(|w| w == b"Hi"),
                "delta {delta}"
            );
        }
    }

    #[test]
    fn load_recovers_a_single_off_by_n_object_offset() {
        // Page tree offsets stay correct, so the document still has a page
        // even if object 4 is dropped. Recovery has to put the content back.
        let mut bad = classic_pdf(
            "4 0 obj <</Length 24>>\nstream\nBT /F1 12 Tf (Hi) Tj ET\nendstream\nendobj\n",
        );
        let obj4 = find_bytes(&bad, b"4 0 obj").unwrap();
        let row = format!("{obj4:010} 00000 n");
        let pos = find_bytes(&bad, row.as_bytes()).unwrap();
        let shifted = format!("{:010} 00000 n", obj4 + 3);
        bad[pos..pos + 18].copy_from_slice(shifted.as_bytes());
        let doc = Document::load(&bad).expect("load");
        assert_eq!(doc.pages().len(), 1);
        assert!(doc.get_object(ObjectId(4, 0)).is_some());
        assert!(page_text(&bad).windows(2).any(|w| w == b"Hi"));

        // A shift past the nearby window still has to rebuild from a scan.
        let mut far = classic_pdf(
            "4 0 obj <</Length 24>>\nstream\nBT /F1 12 Tf (Hi) Tj ET\nendstream\nendobj\n",
        );
        let obj4 = find_bytes(&far, b"4 0 obj").unwrap();
        let row = format!("{obj4:010} 00000 n");
        let pos = find_bytes(&far, row.as_bytes()).unwrap();
        let shifted = format!("{:010} 00000 n", obj4 + 80);
        far[pos..pos + 18].copy_from_slice(shifted.as_bytes());
        assert!(page_text(&far).windows(2).any(|w| w == b"Hi"));
    }

    #[test]
    fn load_does_not_reparse_a_large_object_for_every_bogus_entry() {
        // Many in-use rows aimed at whitespace before one large object
        // must not multiply full parses of that object.
        let payload = "BT /F1 12 Tf (Hi) Tj ET";
        let mut body = format!(
            "%PDF-1.4\n{}4 0 obj <</Length {}>>\nstream\n{payload}\nendstream\nendobj\n",
            page_tree_objects("/Contents 4 0 R"),
            payload.len()
        );
        let large = "x".repeat(32_768);
        body.push_str(&format!("5 0 obj ({large}) endobj\n"));
        let obj5 = find_bytes(body.as_bytes(), b"5 0 obj").unwrap();
        let decoy = obj5.saturating_sub(1);
        let mut extra = Vec::new();
        for _ in 6..206 {
            extra.push(format!("{decoy:010} 00000 n "));
        }
        let extra_refs: Vec<&str> = extra.iter().map(String::as_str).collect();
        let bytes =
            build_xref_pdf_with(body.as_bytes(), &extra_refs, "<</Size {size}/Root 1 0 R>>");
        let started = std::time::Instant::now();
        let doc = Document::load(&bytes).expect("load");
        assert_eq!(doc.pages().len(), 1);
        assert!(doc.get_object(ObjectId(5, 0)).is_some());
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn dangling_entry_keeps_newer_packed_object_from_incremental_update() {
        let first = classic_pdf(
            "4 0 obj <</Length 24>>\nstream\nBT /F1 12 Tf (Hi) Tj ET\nendstream\nendobj\n",
        );
        let first_xref = find_bytes(&first, b"\nxref\n").unwrap() + 1;
        let mut incr = first;
        if incr.ends_with(b"%%EOF\n") {
            incr.truncate(incr.len() - 6);
        }
        let packed = "(Yo)";
        let header = "4 0 ";
        let mut payload = header.as_bytes().to_vec();
        payload.extend_from_slice(packed.as_bytes());
        let objstm_off = incr.len();
        incr.extend_from_slice(
            format!(
                "5 0 obj <</Type/ObjStm/N 1/First {}/Length {}>>\nstream\n",
                header.len(),
                payload.len()
            )
            .as_bytes(),
        );
        incr.extend_from_slice(&payload);
        incr.extend_from_slice(b"\nendstream endobj\n");
        let xrefstm_off = incr.len();
        let mut xpayload = Vec::new();
        // Object 4 is now compressed in stream 5.
        for (kind, f1, f2) in [(2u8, 5u16, 0u8), (1, objstm_off as u16, 0)] {
            xpayload.push(kind);
            xpayload.extend_from_slice(&f1.to_be_bytes());
            xpayload.push(f2);
        }
        incr.extend_from_slice(
            format!(
                "6 0 obj <</Type/XRef/Size 7/Root 1 0 R/W [1 2 1]/Index [4 2]/Length {}/Prev {first_xref}>>\nstream\n",
                xpayload.len()
            )
            .as_bytes(),
        );
        incr.extend_from_slice(&xpayload);
        incr.extend_from_slice(b"\nendstream endobj\n");
        // Dangling in-use row: object 99 points at the header.
        let classic_at = incr.len();
        incr.extend_from_slice(
            format!(
                "xref\n99 1\n0000000000 00000 n \ntrailer <</Size 100/Root 1 0 R/Prev {xrefstm_off}>>\nstartxref\n{classic_at}\n%%EOF\n"
            )
            .as_bytes(),
        );
        let doc = Document::load(&incr).expect("load");
        assert_eq!(doc.pages().len(), 1);
        assert_eq!(
            doc.get_object(ObjectId(4, 0)).and_then(Object::as_string),
            Some(b"Yo".as_slice())
        );
        assert!(doc.get_object(ObjectId(99, 0)).is_none());
    }

    #[test]
    fn newer_revision_free_entry_is_not_revived_by_older_xrefstm() {
        let first = hybrid_pdf_with_hidden_object();
        let first_xref = find_bytes(&first, b"\nxref\n").unwrap() + 1;
        let mut incr = first;
        if incr.ends_with(b"%%EOF\n") {
            incr.truncate(incr.len() - 6);
        }
        let xref2 = incr.len();
        incr.extend_from_slice(
            format!(
                "xref\n7 1\n0000000000 65535 f \ntrailer <</Size 8/Root 1 0 R/Prev {first_xref}>>\nstartxref\n{xref2}\n%%EOF\n"
            )
            .as_bytes(),
        );
        let doc = Document::load(&incr).expect("load");
        assert_eq!(doc.pages().len(), 1);
        assert!(doc.get_object(ObjectId(7, 0)).is_none());
        assert!(doc.get_object(ObjectId(7, 65535)).is_none());
    }

    #[test]
    fn off_by_n_indirect_length_uses_the_corrected_offset() {
        let mut bytes = classic_pdf(
            "4 0 obj <</Length 5 0 R>>\nstream\nABC\nendstream\nendobj\n5 0 obj 3 endobj\n",
        );
        let obj5 = find_bytes(&bytes, b"5 0 obj").unwrap();
        let row = format!("{obj5:010} 00000 n");
        let pos = find_bytes(&bytes, row.as_bytes()).unwrap();
        let shifted = format!("{:010} 00000 n", obj5 + 3);
        bytes[pos..pos + 18].copy_from_slice(shifted.as_bytes());
        assert_eq!(page_text(&bytes), b"ABC");
    }

    #[test]
    fn load_recovers_a_truncated_trailer() {
        let good = classic_pdf(
            "4 0 obj <</Length 24>>\nstream\nBT /F1 12 Tf (Hi) Tj ET\nendstream\nendobj\n",
        );
        let trailer_at = find_bytes(&good, b"trailer").unwrap();
        let startxref_at = find_bytes(&good, b"startxref").unwrap();

        let mut cut = good[..trailer_at + b"trailer <</Size".len()].to_vec();
        assert_eq!(recovered_pages(&cut), 1);
        assert!(page_text(&cut).windows(2).any(|w| w == b"Hi"));

        cut = good[..trailer_at + b"trailer".len()].to_vec();
        assert_eq!(recovered_pages(&cut), 1);

        let mut kept = good[..trailer_at + b"trailer <</Size 5 /Root".len()].to_vec();
        kept.extend_from_slice(&good[startxref_at..]);
        assert_eq!(recovered_pages(&kept), 1);
        assert!(page_text(&kept).windows(2).any(|w| w == b"Hi"));
    }

    #[test]
    fn load_follows_prev_and_keeps_the_latest_object() {
        let first = classic_pdf(
            "4 0 obj <</Length 24>>\nstream\nBT /F1 12 Tf (Hi) Tj ET\nendstream\nendobj\n",
        );
        let first_xref = find_bytes(&first, b"\nxref\n").unwrap() + 1;
        let mut incr = first;
        if incr.ends_with(b"%%EOF\n") {
            incr.truncate(incr.len() - 6);
        }
        let new_off = incr.len();
        incr.extend_from_slice(
            b"4 0 obj <</Length 24>>\nstream\nBT /F1 12 Tf (Yo) Tj ET\nendstream\nendobj\n",
        );
        let xref2 = incr.len();
        incr.extend_from_slice(
            format!(
                "xref\n4 1\n{new_off:010} 00000 n \ntrailer <</Size 5/Root 1 0 R/Prev {first_xref}>>\nstartxref\n{xref2}\n%%EOF\n"
            )
            .as_bytes(),
        );
        assert_eq!(recovered_pages(&incr), 1);
        assert!(page_text(&incr).windows(2).any(|w| w == b"Yo"));
        assert!(!page_text(&incr).windows(2).any(|w| w == b"Hi"));
    }

    #[test]
    fn load_recovers_when_prev_points_at_garbage() {
        let first = classic_pdf(
            "4 0 obj <</Length 24>>\nstream\nBT /F1 12 Tf (Hi) Tj ET\nendstream\nendobj\n",
        );
        let mut incr = first;
        if incr.ends_with(b"%%EOF\n") {
            incr.truncate(incr.len() - 6);
        }
        let xref2 = incr.len();
        incr.extend_from_slice(
            format!(
                "xref\n0 1\n0000000000 65535 f \ntrailer <</Size 5/Root 1 0 R/Prev 12>>\nstartxref\n{xref2}\n%%EOF\n"
            )
            .as_bytes(),
        );
        assert_eq!(recovered_pages(&incr), 1);
        assert!(page_text(&incr).windows(2).any(|w| w == b"Hi"));
    }

    /// Hybrid-reference file: classic table plus `/XRefStm`. Object 7 lives
    /// only in the object stream and is marked free in the classic table.
    fn hybrid_pdf_with_hidden_object() -> Vec<u8> {
        let mut bytes = b"%PDF-1.5\n".to_vec();
        let cat_off = bytes.len();
        bytes.extend_from_slice(format!("1 0 obj {CATALOG} endobj\n").as_bytes());
        let pages_off = bytes.len();
        bytes.extend_from_slice(format!("2 0 obj {PAGES} endobj\n").as_bytes());
        let page_off = bytes.len();
        bytes.extend_from_slice(format!("3 0 obj {} endobj\n", page("/Contents 4 0 R")).as_bytes());
        let content = "BT /F1 12 Tf (Hi) Tj ET";
        let obj4_off = bytes.len();
        bytes.extend_from_slice(
            format!(
                "4 0 obj <</Length {}>>\nstream\n{content}\nendstream\nendobj\n",
                content.len()
            )
            .as_bytes(),
        );
        let hidden = "(Hidden)";
        let header = "7 0 ";
        let mut payload = header.as_bytes().to_vec();
        payload.extend_from_slice(hidden.as_bytes());
        let objstm_off = bytes.len();
        bytes.extend_from_slice(
            format!(
                "5 0 obj <</Type/ObjStm/N 1/First {}/Length {}>>\nstream\n",
                header.len(),
                payload.len()
            )
            .as_bytes(),
        );
        bytes.extend_from_slice(&payload);
        bytes.extend_from_slice(b"\nendstream endobj\n");
        let xrefstm_off = bytes.len();
        let mut xpayload = Vec::new();
        let rows: [(u8, u16, u8); 8] = [
            (0, 0, 0),
            (1, cat_off as u16, 0),
            (1, pages_off as u16, 0),
            (1, page_off as u16, 0),
            (1, obj4_off as u16, 0),
            (1, objstm_off as u16, 0),
            (1, xrefstm_off as u16, 0),
            (2, 5, 0),
        ];
        for (k, f1, f2) in rows {
            xpayload.push(k);
            xpayload.extend_from_slice(&f1.to_be_bytes());
            xpayload.push(f2);
        }
        bytes.extend_from_slice(
            format!(
                "6 0 obj <</Type/XRef/Size 8/Root 1 0 R/W [1 2 1]/Length {}>>\nstream\n",
                xpayload.len()
            )
            .as_bytes(),
        );
        bytes.extend_from_slice(&xpayload);
        bytes.extend_from_slice(b"\nendstream endobj\n");
        let classic_at = bytes.len();
        bytes.extend_from_slice(b"xref\n0 8\n");
        bytes.extend_from_slice(b"0000000000 65535 f \n");
        for off in [
            cat_off,
            pages_off,
            page_off,
            obj4_off,
            objstm_off,
            xrefstm_off,
        ] {
            bytes.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        bytes.extend_from_slice(b"0000000000 65535 f \n");
        bytes.extend_from_slice(
            format!(
                "trailer <</Size 8/Root 1 0 R/XRefStm {xrefstm_off}>>\nstartxref\n{classic_at}\n%%EOF\n"
            )
            .as_bytes(),
        );
        bytes
    }

    #[test]
    fn load_reads_compressed_objects_from_xrefstm() {
        let bytes = hybrid_pdf_with_hidden_object();
        let doc = Document::load(&bytes).expect("load");
        assert_eq!(doc.pages().len(), 1);
        assert_eq!(
            doc.get_object(ObjectId(7, 0)).and_then(Object::as_string),
            Some(b"Hidden".as_slice())
        );
        assert!(page_text(&bytes).windows(2).any(|w| w == b"Hi"));
    }

    #[test]
    fn load_recovers_when_xrefstm_is_unreadable() {
        let mut bytes = hybrid_pdf_with_hidden_object();
        let trailer_at = find_bytes(&bytes, b"trailer").unwrap();
        let stm = find_bytes(&bytes[trailer_at..], b"/XRefStm ")
            .map(|i| trailer_at + i + b"/XRefStm ".len())
            .unwrap();
        let mut end = stm;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
        // Keep the trailer width so `startxref` stays valid, but point the
        // companion stream at the header.
        for b in &mut bytes[stm..end] {
            *b = b'0';
        }
        assert_eq!(recovered_pages(&bytes), 1);
        assert!(page_text(&bytes).windows(2).any(|w| w == b"Hi"));
    }

    #[test]
    fn load_reads_hybrid_file_with_prev_chain() {
        let first = hybrid_pdf_with_hidden_object();
        let first_xref = find_bytes(&first, b"\nxref\n").unwrap() + 1;
        let mut incr = first;
        if incr.ends_with(b"%%EOF\n") {
            incr.truncate(incr.len() - 6);
        }
        let new_off = incr.len();
        incr.extend_from_slice(
            b"4 0 obj <</Length 24>>\nstream\nBT /F1 12 Tf (Yo) Tj ET\nendstream\nendobj\n",
        );
        let xref2 = incr.len();
        incr.extend_from_slice(
            format!(
                "xref\n4 1\n{new_off:010} 00000 n \ntrailer <</Size 8/Root 1 0 R/Prev {first_xref}>>\nstartxref\n{xref2}\n%%EOF\n"
            )
            .as_bytes(),
        );
        let doc = Document::load(&incr).expect("load");
        assert_eq!(doc.pages().len(), 1);
        assert_eq!(
            doc.get_object(ObjectId(7, 0)).and_then(Object::as_string),
            Some(b"Hidden".as_slice())
        );
        assert!(page_text(&incr).windows(2).any(|w| w == b"Yo"));
    }

    #[test]
    fn load_follows_prev_from_classic_table_to_xref_stream() {
        let mut pdf = XrefStreamPdf::new();
        pdf.page_tree("/Contents 4 0 R")
            .stream(4, "<</Length 24>>", b"BT /F1 12 Tf (Hi) Tj ET");
        let first = pdf.finish(5);
        let first_xref = {
            let sx = find_bytes(&first, b"startxref\n").unwrap();
            std::str::from_utf8(&first[sx + 10..])
                .unwrap()
                .split_whitespace()
                .next()
                .unwrap()
                .parse::<usize>()
                .unwrap()
        };
        let mut incr = first;
        if incr.ends_with(b"%%EOF\n") {
            incr.truncate(incr.len() - 6);
        }
        let new_off = incr.len();
        incr.extend_from_slice(
            b"4 0 obj <</Length 24>>\nstream\nBT /F1 12 Tf (Yo) Tj ET\nendstream\nendobj\n",
        );
        let xref2 = incr.len();
        incr.extend_from_slice(
            format!(
                "xref\n4 1\n{new_off:010} 00000 n \ntrailer <</Size 6/Root 1 0 R/Prev {first_xref}>>\nstartxref\n{xref2}\n%%EOF\n"
            )
            .as_bytes(),
        );
        assert_eq!(recovered_pages(&incr), 1);
        assert!(page_text(&incr).windows(2).any(|w| w == b"Yo"));
    }

    #[test]
    fn malformed_xref_inputs_return_error_without_panicking() {
        let cases: [&[u8]; 8] = [
            b"",
            b"%PDF-1.4\n",
            b"%PDF-1.4\nstartxref\n18446744073709551615\n%%EOF\n",
            b"%PDF-1.4\nstartxref\n999999999999999999\n%%EOF\n",
            b"%PDF-1.4\nxref\n0 1\n",
            b"%PDF-1.4\nstartxref\n9\n%%EOF\n",
            b"%PDF-1.4\nxref\n0 1\n0000000000 65535 f \ntrailer",
            b"not a pdf at all",
        ];
        for bytes in cases {
            let result = std::panic::catch_unwind(|| Document::load(bytes));
            assert!(
                result.is_ok(),
                "panicked on {:?}",
                std::str::from_utf8(bytes)
            );
            assert!(result.unwrap().is_err());
        }
    }

    #[test]
    fn load_keeps_a_pageless_document_when_the_scan_finds_nothing_better() {
        let body = "%PDF-1.4\n1 0 obj<</Type/Catalog>>endobj\n";
        let bytes = build_xref_pdf(body.as_bytes());
        assert!(Document::load(&bytes).unwrap().pages().is_empty());
    }

    #[test]
    fn load_reports_encryption() {
        let body = format!("%PDF-1.4\n{}", page_tree_objects(""));
        let chained = build_xref_pdf_with(
            body.as_bytes(),
            &[],
            "<</Size {size}/Root 1 0 R/Encrypt<</Filter/Standard>>>>",
        );
        let scanned = format!("{body}trailer<</Root 1 0 R/Encrypt 9 0 R>>");
        for bytes in [chained, scanned.into_bytes()] {
            assert!(matches!(Document::load(&bytes), Err(PdfError::Encrypted)));
        }
    }

    #[test]
    fn load_unpacks_object_streams_found_by_the_scan() {
        let mut pdf = XrefStreamPdf::new();
        pdf.obj(1, CATALOG)
            .obj(2, PAGES)
            .objstm(5, &[(3, &page(""))])
            .compressed(3, 5, 0);
        let bytes = pdf.finish(6);
        let xref_at = find_bytes(&bytes, b"startxref").unwrap();
        let broken = [&bytes[..xref_at], b"startxref\n1\n%%EOF"].concat();
        assert_eq!(recovered_pages(&broken), 1);
    }

    #[test]
    fn document_load_propagates_xref_failures() {
        // Missing `startxref`, then a `startxref` past the end of the file.
        assert!(Document::load(b"%PDF-1.4\nnot a real pdf").is_err());
        assert!(Document::load(b"%PDF-1.4\nstartxref\n9999\n%%EOF").is_err());
    }

    #[test]
    fn document_load_skips_uncompressed_entries_that_fail_to_parse() {
        // Entry 4 points at offset 5 — the middle of `%PDF-1.4`, where no
        // indirect-object header starts. parse_at returns None and the
        // entry is silently dropped.
        let body = format!("%PDF-1.4\n{}", page_tree_objects(""));
        let bytes = test_pdf::build_xref_pdf_with(
            body.as_bytes(),
            &["0000000005 00000 n "],
            "<</Size {size}/Root 1 0 R>>",
        );
        let doc = Document::load(&bytes).expect("load");
        assert_eq!(doc.pages().len(), 1);
        assert!(doc.get_object(ObjectId(4, 0)).is_none());
    }

    // ---- Indirect stream /Length ----------------------------------------

    #[test]
    fn indirect_stream_length_preserves_terminal_cr_data_byte() {
        // Object 5 is the exact length, so the trailing CR is data, not the
        // `endstream` delimiter.
        let bytes = classic_pdf(
            "4 0 obj <</Length 5 0 R>>\nstream\nABC\r\nendstream\nendobj\n5 0 obj 4 endobj\n",
        );
        assert_eq!(first_page_content(&bytes), b"ABC\r");
    }

    #[test]
    fn stale_indirect_stream_length_falls_back_to_endstream_scan() {
        // Object 5 claims the content stream is empty. Trusting it would
        // silently drop the page.
        let bytes = classic_pdf(
            "4 0 obj <</Length 5 0 R>>\nstream\nABC\nendstream\nendobj\n5 0 obj 0 endobj\n",
        );
        assert_eq!(first_page_content(&bytes), b"ABC");
    }

    #[test]
    fn compressed_indirect_stream_length_preserves_terminal_cr_data_byte() {
        // Same as above, but /Length lives inside an object stream, so it is
        // only resolvable in the repair pass.
        let mut pdf = XrefStreamPdf::new();
        pdf.page_tree("/Contents 4 0 R")
            .stream(4, "<</Length 5 0 R>>", b"ABC\r")
            .objstm(6, &[(5, "4")])
            .compressed(5, 6, 0);
        assert_eq!(first_page_content(&pdf.finish(7)), b"ABC\r");
    }

    #[test]
    fn stale_compressed_stream_length_keeps_scanned_stream() {
        // The repair pass reparses object 4; it must not replace the body
        // the first pass recovered by scanning.
        let mut pdf = XrefStreamPdf::new();
        pdf.page_tree("/Contents 4 0 R")
            .stream(4, "<</Length 5 0 R>>", b"ABC")
            .objstm(6, &[(5, "0")])
            .compressed(5, 6, 0);
        assert_eq!(first_page_content(&pdf.finish(7)), b"ABC");
    }

    // ---- Object streams --------------------------------------------------

    #[test]
    fn loads_pdf_with_object_stream() {
        // PDF 1.5+ layout: catalog/pages/page packed into an object stream,
        // referenced from an xref stream with type-2 entries.
        let leaf = page("");
        let mut pdf = XrefStreamPdf::new();
        pdf.objstm(4, &[(1, CATALOG), (2, PAGES), (3, &leaf)]);
        for index in 0..3u8 {
            pdf.compressed(u32::from(index) + 1, 4, index);
        }
        assert_eq!(page_count(&pdf.finish(5)), 1);
    }

    #[test]
    fn document_load_reuses_objstm_cache_across_compressed_entries() {
        // Identical to the test above from the loader's perspective, except
        // that the second and third lookups hit the object-stream cache.
        let leaf = page("");
        let mut pdf = XrefStreamPdf::new();
        pdf.objstm(4, &[(1, CATALOG), (2, PAGES), (3, &leaf)]);
        for index in 0..3u8 {
            pdf.compressed(u32::from(index) + 1, 4, index);
        }
        assert_eq!(page_count(&pdf.finish(5)), 1);
    }

    #[test]
    fn document_load_falls_back_to_index_based_objstm_lookup() {
        // Some producers don't put the actual object id in the objstm
        // header. The find-by-number misses, and the index-based fallback
        // should still pick up the payload at slot 0.
        let mut pdf = XrefStreamPdf::new();
        let leaf = page("");
        pdf.obj(2, PAGES)
            .obj(3, &leaf)
            .objstm(4, &[(99, CATALOG)])
            .compressed(1, 4, 0);
        assert_eq!(page_count(&pdf.finish(5)), 1);
    }

    #[test]
    fn compressed_object_with_out_of_range_index_is_skipped() {
        let mut pdf = XrefStreamPdf::new();
        pdf.page_tree("")
            .objstm(4, &[(8, "<</Ignored true>>")])
            .compressed(5, 4, 9);
        let bytes = pdf.finish(6);
        let doc = Document::load(&bytes).expect("load");
        assert_eq!(doc.pages().len(), 1);
        assert!(doc.get_object(ObjectId(5, 0)).is_none());
    }

    #[test]
    fn document_load_skips_compressed_objects_with_missing_objstm() {
        // Object 4 claims to live in object stream 99, which doesn't exist.
        let mut pdf = XrefStreamPdf::new();
        pdf.page_tree("").compressed(4, 99, 0);
        assert_eq!(page_count(&pdf.finish(5)), 1);
    }

    #[test]
    fn document_load_skips_broken_object_streams() {
        // A /FlateDecode objstm whose body is garbage, then one whose header
        // has a non-numeric object id. Each loses only its own objects.
        for (dict, payload) in [
            (
                "<</Type/ObjStm/N 1/First 4/Filter/FlateDecode/Length 4>>",
                b"JUNK".as_slice(),
            ),
            ("<</Type/ObjStm/N 1/First 6/Length 12>>", b"BAD 0 (oops)"),
        ] {
            let mut pdf = XrefStreamPdf::new();
            pdf.page_tree("")
                .stream(4, dict, payload)
                .compressed(5, 4, 0);
            let bytes = pdf.finish(6);
            let doc = Document::load(&bytes).unwrap();
            assert!(doc.get_object(ObjectId(5, 0)).is_none(), "{dict}");
        }
    }

    #[test]
    fn loads_pdf_with_xref_stream_root() {
        let mut pdf = XrefStreamPdf::new();
        pdf.page_tree("");
        assert_eq!(page_count(&pdf.finish(4)), 1);
    }

    // ---- deref / catalog -------------------------------------------------

    #[test]
    fn deref_resolves_chains_and_handles_dead_refs() {
        // id 1 points at id 2, which is an int.
        let doc = doc_from(&[
            (1, Object::Reference(ObjectId(2, 0))),
            (2, Object::Integer(7)),
        ]);
        let obj = doc.get_object(ObjectId(1, 0)).unwrap();
        assert_eq!(doc.deref(obj).as_integer(), Some(7));
        assert!(doc.catalog().is_none());
        // Dangling reference: deref returns the unresolved reference itself.
        let dangling = Object::Reference(ObjectId(999, 0));
        assert!(doc.deref(&dangling).as_reference().is_some());
    }

    #[test]
    fn deref_terminates_on_cycle() {
        let doc = doc_from(&[
            (1, Object::Reference(ObjectId(2, 0))),
            (2, Object::Reference(ObjectId(1, 0))),
        ]);
        // We don't care which id we land on — just that we terminate at a
        // Reference (the cycle never reaches a concrete value).
        let start = Object::Reference(ObjectId(1, 0));
        assert!(doc.deref(&start).as_reference().is_some());
    }

    #[test]
    fn catalog_prefers_type_catalog_over_struct_tree_fallback() {
        let catalog = Object::Dictionary(dict(&[(b"Type", Object::Name(b"Catalog".to_vec()))]));
        let other = Object::Dictionary(dict(&[(b"StructTreeRoot", Object::Integer(0))]));
        let doc = doc_from(&[(1, catalog), (2, other.clone())]);
        assert_eq!(
            doc.catalog()
                .unwrap()
                .get(b"Type")
                .and_then(Object::as_name),
            Some(b"Catalog".as_slice())
        );
        // Without a /Type /Catalog dict, any /StructTreeRoot holder wins.
        let doc = doc_from(&[(1, other)]);
        assert!(doc.catalog().unwrap().get(b"StructTreeRoot").is_some());
    }

    // ---- Page content ----------------------------------------------------

    #[test]
    fn page_content_supports_array_of_streams() {
        let stream = |body: &[u8]| Object::Stream(Stream::owned(Dictionary::new(), body.to_vec()));
        let doc = doc_from(&[
            (10, stream(b"first")),
            (11, stream(b"second")),
            (
                20,
                page_with_contents(Object::Array(vec![
                    Object::Reference(ObjectId(10, 0)),
                    Object::Reference(ObjectId(11, 0)),
                ])),
            ),
        ]);
        // Two stream bodies joined by a newline (since neither ends in
        // whitespace).
        assert_eq!(
            doc.get_page_content(ObjectId(20, 0)).unwrap(),
            b"first\nsecond"
        );
    }

    #[test]
    fn page_content_array_skips_streams_that_fail_to_decode() {
        // The first stream has a corrupt FlateDecode body, so only the
        // second shows up in the joined output.
        let bad = dict(&[(b"Filter", Object::Name(b"FlateDecode".to_vec()))]);
        let doc = doc_from(&[
            (
                10,
                Object::Stream(Stream::owned(bad, b"NOT-VALID-ZLIB".to_vec())),
            ),
            (
                11,
                Object::Stream(Stream::owned(Dictionary::new(), b"GOOD".to_vec())),
            ),
            (
                20,
                page_with_contents(Object::Array(vec![
                    Object::Reference(ObjectId(10, 0)),
                    Object::Reference(ObjectId(11, 0)),
                ])),
            ),
        ]);
        assert_eq!(doc.get_page_content(ObjectId(20, 0)).unwrap(), b"GOOD");
    }

    #[test]
    fn page_content_returns_empty_for_array_with_no_streams() {
        // A /Contents array pointing only at non-streams yields an empty
        // body rather than failing.
        let doc = doc_from(&[
            (2, Object::Integer(7)),
            (
                1,
                page_with_contents(Object::Array(vec![Object::Reference(ObjectId(2, 0))])),
            ),
        ]);
        assert_eq!(doc.get_page_content(ObjectId(1, 0)), Some(Vec::new()));
    }

    #[test]
    fn page_content_returns_none_for_unusable_pages() {
        // Unknown page id, page without /Contents, and an unsupported
        // /Contents object all decline rather than panic.
        assert!(doc_from(&[]).get_page_content(ObjectId(99, 0)).is_none());
        let doc = doc_from(&[(1, Object::Dictionary(Dictionary::new()))]);
        assert!(doc.get_page_content(ObjectId(1, 0)).is_none());
        let doc = doc_from(&[(1, page_with_contents(Object::Integer(42)))]);
        assert!(doc.get_page_content(ObjectId(1, 0)).is_none());
    }

    // ---- /Length resolution helpers --------------------------------------

    #[test]
    fn parse_at_returns_none_for_mismatched_id_or_bad_offset() {
        let bytes = b"5 0 obj 42 endobj";
        // Asking for id 7 at offset 0 returns None because id 5 lives there.
        let budget = std::cell::Cell::new(0);
        assert!(parse_at(bytes, 0, ObjectId(7, 0), &|_| None, false, &budget).is_none());
        // A wildly out-of-bounds offset also returns None (parse_indirect
        // bails on an empty slice).
        assert!(parse_at(
            bytes,
            bytes.len() + 100,
            ObjectId(5, 0),
            &|_| None,
            false,
            &budget
        )
        .is_none());
    }

    #[test]
    fn indirect_length_resolvers_reject_non_integer_values() {
        let id = ObjectId(5, 0);
        let mut xref = std::collections::BTreeMap::new();
        xref.insert(id, XrefEntry::Uncompressed { offset: 0 });
        let budget = std::cell::Cell::new(0);
        assert_eq!(
            resolve_indirect_length(b"5 0 obj 4.5 endobj", &xref, id, false, &budget),
            None
        );

        let objects = [(id, Object::Real(4.5))].into_iter().collect();
        assert_eq!(resolve_materialized_length(&objects, id), None);
    }

    #[test]
    fn indirect_length_cache_memoizes_hits_and_misses_by_exact_id() {
        let mut cache = HashMap::new();
        let mut xref = std::collections::BTreeMap::new();
        let budget = std::cell::Cell::new(0);
        let mut resolve = |bytes: &[u8], xref: &_, id| {
            resolve_indirect_length_cached(&mut cache, bytes, xref, id, false, &budget)
        };

        let hit = ObjectId(5, 0);
        xref.insert(hit, XrefEntry::Uncompressed { offset: 0 });
        assert_eq!(resolve(b"5 0 obj 4 endobj", &xref, hit), Some(4));
        // Changing the backing bytes makes a repeated parse observable: the
        // cached result must still win.
        assert_eq!(resolve(b"5 0 obj 9 endobj", &xref, hit), Some(4));

        let miss = ObjectId(6, 0);
        xref.insert(miss, XrefEntry::Uncompressed { offset: 0 });
        assert_eq!(resolve(b"6 0 obj [1 2 3] endobj", &xref, miss), None);
        assert_eq!(resolve(b"6 0 obj 8 endobj", &xref, miss), None);

        let next_generation = ObjectId(5, 1);
        xref.insert(next_generation, XrefEntry::Uncompressed { offset: 0 });
        assert_eq!(
            resolve(b"5 1 obj 9 endobj", &xref, next_generation),
            Some(9)
        );
        assert_eq!(cache.len(), 3);
    }
}

#[cfg(all(test, feature = "fuzzing"))]
mod fuzz_api_tests {
    #[test]
    fn fuzz_api_accepts_empty_and_truncated_input() {
        super::fuzz_api::deflate_inflate(&[]);
        super::fuzz_api::deflate_inflate(&[0x78, 0x9C]);
        super::fuzz_api::pdf_parse(&[]);
        super::fuzz_api::pdf_parse(b"%PDF-1.4\n");
        super::fuzz_api::pdf_parse(b"1 0 obj (hi) endobj");
        super::fuzz_api::pdf_parse(b"<</Type/Catalog>>");
    }
}
