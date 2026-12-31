//! From-scratch PDF text extractor.

use std::collections::{BTreeSet, HashMap, HashSet};

use crate::pdf::{Dictionary, Document, Object, ObjectId, PdfError};

mod cff;
mod cmap;
mod content;
mod encoding;
mod font;
mod glyphs;
mod image;
pub(crate) mod layout;
mod links;
mod orient;
mod parser;
mod sfnt;
pub(crate) mod structure;

use layout::SpanKind;
use orient::{normalize_rotate, PageGeom};

pub(crate) use content::{IMAGE_ALT_MARK, IMAGE_MARK};
pub use layout::PageLayout;
pub(crate) use structure::RoleMap;

/// Parsers the cargo-fuzz crate calls directly. Compiled only with the
/// `fuzzing` feature, which the `fuzz/` crate enables.
#[cfg(feature = "fuzzing")]
pub mod fuzz_api {
    /// Reverse a TrueType / OpenType `cmap` into GID → Unicode.
    pub fn sfnt_gid_to_unicode(data: &[u8]) {
        let _ = super::sfnt::gid_to_unicode(data);
        let _ = super::sfnt::table(data, b"cmap");
        let _ = super::sfnt::table(data, b"CFF ");
    }

    /// Parse a CFF charset (name-keyed Unicode or CID-keyed GID → CID).
    pub fn cff_parse(data: &[u8]) {
        let _ = super::cff::parse(data);
    }

    /// Parse a ToUnicode CMap and a Type 0 `/Encoding` CMap.
    pub fn cmap_parse(data: &[u8]) {
        let _ = super::cmap::parse(data);
        let _ = super::cmap::parse_encoding(data);
    }

    /// Tokenize a PDF content stream, including inline-image data after `BI`.
    pub fn content_tokenize(data: &[u8]) {
        let mut parser = super::parser::Parser::new(data);
        loop {
            match parser.next_token() {
                super::parser::Token::Op(op) if op == b"BI" => loop {
                    match parser.next_token() {
                        super::parser::Token::Op(op) if op == b"ID" => {
                            parser.skip_inline_image();
                            break;
                        }
                        super::parser::Token::Eof => return,
                        _ => {}
                    }
                },
                super::parser::Token::Eof => break,
                _ => {}
            }
        }
    }
}

use content::{page_font_refs, ImageFilenames, PageFonts};
use font::PdfFont;
use image::{extract_image, page_xobject_refs};

const MAX_COLLECTED_FORMS: usize = 4_096;
const MAX_COLLECTED_FORM_BYTES: usize = 64 * 1024 * 1024;
const MAX_FORM_RESOURCE_CANDIDATES: usize = 16_384;
const MAX_FORM_IMAGE_CANDIDATES: usize = 16_384;

#[derive(Clone, Copy)]
struct FormCollectionLimits {
    count: usize,
    decoded_bytes: usize,
    candidates: usize,
}

const FORM_COLLECTION_LIMITS: FormCollectionLimits = FormCollectionLimits {
    count: MAX_COLLECTED_FORMS,
    decoded_bytes: MAX_COLLECTED_FORM_BYTES,
    candidates: MAX_FORM_RESOURCE_CANDIDATES,
};

pub use image::ExtractedImage;

/// One unit of per-page extraction work: page id plus font and XObject
/// resource maps. Pre-built once and shipped across the worker pool so the
/// hot loop touches only borrowed references.
type PageJob<'a> = (
    ObjectId,
    &'a HashMap<Vec<u8>, ObjectId>,
    &'a HashMap<Vec<u8>, ObjectId>,
);

/// Decoded Form XObject plus its optional local resource maps. Forms with no
/// `/Resources` entry use the resource context from the `Do` that invokes
/// them, as required for older producer output.
pub(super) struct FormXObject {
    content: Vec<u8>,
    font_refs: Option<HashMap<Vec<u8>, ObjectId>>,
    xobject_refs: Option<HashMap<Vec<u8>, ObjectId>>,
}

struct PreparedForms<'a, 'fonts> {
    xobjects: &'a HashMap<ObjectId, FormXObject>,
    fonts: &'a HashMap<ObjectId, PageFonts<'fonts>>,
    images: &'a ImageFilenames<'a>,
}

/// Layouts, original 0-based page indices, images, roles, and total page count.
pub(crate) struct ExtractedDocument {
    pub(crate) layouts: Vec<PageLayout>,
    pub(crate) page_indices: Vec<usize>,
    pub(crate) images: Vec<ExtractedImage>,
    pub(crate) roles: RoleMap,
    pub(crate) page_count: usize,
}

/// Extract positioned page layouts plus the tagged-PDF role map used by
/// layout-aware markdown formatting.
pub(crate) fn extract_document(
    pdf_bytes: &[u8],
    extract_images: bool,
    pages: Option<&str>,
) -> Result<ExtractedDocument, PdfError> {
    extract_document_inner(pdf_bytes, extract_images, false, pages)
}

fn extract_document_inner(
    pdf_bytes: &[u8],
    extract_images: bool,
    keep_text: bool,
    page_spec: Option<&str>,
) -> Result<ExtractedDocument, PdfError> {
    let doc = Document::load(pdf_bytes)?;
    let all_pages = doc.pages();
    let page_count = all_pages.len();
    // Resolve the selection before walking resources so unselected pages
    // never enter font parsing, form collection, or content extraction.
    let page_indices = match page_spec {
        None => (0..page_count).collect(),
        Some(spec) => crate::pages::parse_page_selection(spec, page_count)?,
    };
    let pages: Vec<ObjectId> = page_indices.iter().map(|&i| all_pages[i]).collect();

    let resources: Vec<Option<Dictionary>> = pages
        .iter()
        .map(|&page_id| page_resources(&doc, page_id))
        .collect();

    // Serial pre-pass: walk each page's /Resources/Font to collect
    // (name → ObjectId) maps. Cheap because no font is parsed yet, and it
    // lets us deduplicate fonts shared across pages.
    let page_font_refs_per_page: Vec<HashMap<Vec<u8>, ObjectId>> = resources
        .iter()
        .map(|r| {
            r.as_ref()
                .map(|r| page_font_refs(&doc, r))
                .unwrap_or_default()
        })
        .collect();

    let page_xobject_refs_per_page: Vec<HashMap<Vec<u8>, ObjectId>> = resources
        .iter()
        .map(|r| {
            r.as_ref()
                .map(|r| page_xobject_refs(&doc, r))
                .unwrap_or_default()
        })
        .collect();

    // Decode every reachable Form XObject once. Its content is interpreted
    // at each `Do`, but shared decoding and resource discovery stay out of
    // the parallel page hot path.
    let forms = collect_forms(&doc, &page_xobject_refs_per_page, FORM_COLLECTION_LIMITS);

    // Parse each unique font exactly once, in parallel.
    let unique_ids: Vec<ObjectId> = page_font_refs_per_page
        .iter()
        .flat_map(|m| m.values().copied())
        .chain(
            forms
                .values()
                .filter_map(|form| form.font_refs.as_ref())
                .flat_map(|m| m.values().copied()),
        )
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let font_cache: HashMap<ObjectId, PdfFont> =
        crate::util::parallel_map(&unique_ids, |_, &id| (id, PdfFont::from_object(&doc, id)))
            .into_iter()
            .collect();

    let form_fonts: HashMap<ObjectId, PageFonts<'_>> = forms
        .iter()
        .filter_map(|(&id, form)| {
            form.font_refs.as_ref().map(|refs| {
                let fonts = refs
                    .iter()
                    .filter_map(|(name, font_id)| {
                        font_cache.get(font_id).map(|font| (name.clone(), font))
                    })
                    .collect();
                (id, fonts)
            })
        })
        .collect();
    // Image pre-pass. Only runs when the caller asked for images; otherwise
    // the object-to-filename map stays empty and every image `Do` is ignored.
    let (images, image_filenames) = if extract_images {
        collect_images(
            &doc,
            &page_xobject_refs_per_page,
            &forms,
            MAX_FORM_IMAGE_CANDIDATES,
        )
    } else {
        (Vec::new(), HashMap::new())
    };
    let image_names: ImageFilenames<'_> = image_filenames
        .iter()
        .map(|(&id, filename)| (id, filename.as_str()))
        .collect();
    let prepared_forms = PreparedForms {
        xobjects: &forms,
        fonts: &form_fonts,
        images: &image_names,
    };

    // Fan out per-page text extraction across worker threads.
    let inputs: Vec<PageJob<'_>> = pages
        .iter()
        .zip(page_font_refs_per_page.iter())
        .zip(page_xobject_refs_per_page.iter())
        .map(|((page_id, font_refs), xobject_refs)| (*page_id, font_refs, xobject_refs))
        .collect();
    let mut page_layouts: Vec<PageLayout> =
        crate::util::parallel_map(&inputs, |_, (page_id, font_refs, xobject_refs)| {
            extract_one_page(
                &doc,
                *page_id,
                font_refs,
                xobject_refs,
                &font_cache,
                &prepared_forms,
                keep_text,
            )
        });
    let (roles, figure_alts) = structure::structure_maps(&doc);
    apply_figure_alts(&mut page_layouts, &page_indices, &figure_alts);

    Ok(ExtractedDocument {
        layouts: page_layouts,
        page_indices,
        images,
        roles,
        page_count,
    })
}

/// Fill image-span `/Alt` from `/Figure` structure elements when the content
/// stream did not already supply one on the marked-content property list.
fn apply_figure_alts(layouts: &mut [PageLayout], page_indices: &[usize], alts: &structure::AltMap) {
    if alts.is_empty() {
        return;
    }
    for (layout, &page_idx) in layouts.iter_mut().zip(page_indices) {
        for span in &mut layout.spans {
            if span.kind != SpanKind::Image || span.alt.is_some() {
                continue;
            }
            if let Some(mcid) = span.mcid {
                if let Some(alt) = alts.get(&(page_idx, mcid)) {
                    span.alt = Some(alt.clone());
                }
            }
        }
    }
}

/// Extract the textual content of a PDF document. Pages are returned as
/// independent strings so callers don't pay for a join/split round trip.
#[cfg(test)]
pub fn extract_text(
    pdf_bytes: &[u8],
    extract_images: bool,
) -> Result<(Vec<String>, Vec<ExtractedImage>), PdfError> {
    let extracted = extract_document_inner(pdf_bytes, extract_images, true, None)?;
    Ok((
        extracted.layouts.into_iter().map(|p| p.text).collect(),
        extracted.images,
    ))
}

/// Walk the XObject resource graph and prepare every reachable Form. The
/// visited set prevents malformed resource cycles from making this pre-pass
/// loop forever; invocation cycles are handled separately by the interpreter.
fn collect_forms(
    doc: &Document<'_>,
    page_xobjects: &[HashMap<Vec<u8>, ObjectId>],
    limits: FormCollectionLimits,
) -> HashMap<ObjectId, FormXObject> {
    let mut visited = HashSet::new();
    let mut pending = BTreeSet::new();
    for id in page_xobjects.iter().flat_map(|refs| refs.values().copied()) {
        retain_form_candidate(doc, id, limits.candidates, &visited, &mut pending);
    }
    let mut forms = HashMap::new();
    let mut decoded_bytes = 0usize;

    while forms.len() < limits.count && decoded_bytes < limits.decoded_bytes {
        let Some(id) = pending.iter().next().copied() else {
            break;
        };
        pending.remove(&id);
        if !visited.insert(id) {
            continue;
        }
        let Some(stream) = doc.get_object(id).and_then(Object::as_stream) else {
            continue;
        };
        if stream.dict.get(b"Subtype").and_then(Object::as_name) != Some(b"Form".as_slice()) {
            continue;
        }

        let resource_dict = stream
            .dict
            .get(b"Resources")
            .and_then(|obj| doc.deref(obj).as_dict());
        let font_refs = resource_dict.map(|r| page_font_refs(doc, r));
        let xobject_refs = resource_dict.map(|r| page_xobject_refs(doc, r));

        let Ok(content) = doc.decode_stream(stream) else {
            continue;
        };
        if content.len() > limits.decoded_bytes.saturating_sub(decoded_bytes) {
            continue;
        }
        decoded_bytes += content.len();
        if let Some(refs) = &xobject_refs {
            for id in refs.values().copied() {
                retain_form_candidate(doc, id, limits.candidates, &visited, &mut pending);
            }
        }
        forms.insert(
            id,
            FormXObject {
                content,
                font_refs,
                xobject_refs,
            },
        );
    }

    forms
}

fn retain_form_candidate(
    doc: &Document<'_>,
    id: ObjectId,
    limit: usize,
    visited: &HashSet<ObjectId>,
    pending: &mut BTreeSet<ObjectId>,
) {
    if visited.contains(&id) || pending.contains(&id) || xobject_subtype(doc, id) != Some(b"Form") {
        return;
    }
    push_bounded(pending, id, visited.len(), limit);
}

/// Insert `id`, then drop the largest candidate if `seen` plus the queue
/// exceeds `limit`. HashMap iteration order is unspecified, so keeping the
/// smallest IDs is what makes a truncated resource walk stable across runs.
fn push_bounded(pending: &mut BTreeSet<ObjectId>, id: ObjectId, seen: usize, limit: usize) {
    pending.insert(id);
    if seen.saturating_add(pending.len()) > limit {
        pending.pop_last();
    }
}

/// Gather image XObjects reachable from page and Form resource contexts,
/// extract each object once, and assign deterministic filenames by object ID.
fn collect_images(
    doc: &Document<'_>,
    page_xobjects: &[HashMap<Vec<u8>, ObjectId>],
    forms: &HashMap<ObjectId, FormXObject>,
    candidate_limit: usize,
) -> (Vec<ExtractedImage>, HashMap<ObjectId, String>) {
    // Page-direct candidates were historically unlimited. Keep all of them,
    // and bound only the newly supported Form-local expansion so a hostile
    // Form graph cannot evict or suppress an image painted directly by a page.
    let mut page_candidates = BTreeSet::new();
    for id in page_xobjects.iter().flat_map(|refs| refs.values().copied()) {
        if is_image_xobject(doc, id) {
            page_candidates.insert(id);
        }
    }
    let mut form_candidates = BTreeSet::new();
    for id in forms
        .values()
        .filter_map(|form| form.xobject_refs.as_ref())
        .flat_map(|refs| refs.values().copied())
    {
        if !page_candidates.contains(&id) {
            retain_image_candidate(doc, id, candidate_limit, &mut form_candidates);
        }
    }
    page_candidates.extend(form_candidates);

    let mut images = Vec::new();
    let mut filename_by_object = HashMap::new();
    for obj_id in page_candidates {
        if let Some((ext, bytes)) = extract_image(doc, obj_id) {
            let filename = format!("img-{:03}.{}", images.len() + 1, ext);
            filename_by_object.insert(obj_id, filename.clone());
            images.push(ExtractedImage { filename, bytes });
        }
    }
    (images, filename_by_object)
}

fn retain_image_candidate(
    doc: &Document<'_>,
    id: ObjectId,
    limit: usize,
    candidates: &mut BTreeSet<ObjectId>,
) {
    if candidates.contains(&id) || !is_image_xobject(doc, id) {
        return;
    }
    push_bounded(candidates, id, 0, limit);
}

fn is_image_xobject(doc: &Document<'_>, id: ObjectId) -> bool {
    xobject_subtype(doc, id) == Some(b"Image")
}

fn xobject_subtype<'a>(doc: &'a Document<'a>, id: ObjectId) -> Option<&'a [u8]> {
    doc.get_object(id)
        .and_then(Object::as_stream)
        .and_then(|stream| stream.dict.get(b"Subtype"))
        .and_then(Object::as_name)
}

/// `name → ObjectId` map from a `/Resources` sub-dictionary (`/Font`, `/XObject`).
pub(super) fn resource_name_refs(
    doc: &Document<'_>,
    resources: &Dictionary,
    key: &[u8],
) -> HashMap<Vec<u8>, ObjectId> {
    let mut out = HashMap::new();
    let Some(obj) = resources.get(key) else {
        return out;
    };
    let Some(dict) = dict_from_obj(doc, obj) else {
        return out;
    };
    for (name, value) in dict.iter() {
        if let Some(id) = value.as_reference() {
            out.insert(name.to_vec(), id);
        }
    }
    out
}

fn dict_from_obj<'a>(doc: &'a Document<'a>, obj: &'a Object) -> Option<&'a Dictionary> {
    match obj {
        Object::Reference(id) => doc.get_object(*id).and_then(Object::as_dict),
        Object::Dictionary(d) => Some(d),
        _ => None,
    }
}

fn extract_one_page(
    doc: &Document<'_>,
    page_id: ObjectId,
    font_refs: &HashMap<Vec<u8>, ObjectId>,
    xobject_refs: &HashMap<Vec<u8>, ObjectId>,
    font_cache: &HashMap<ObjectId, PdfFont>,
    forms: &PreparedForms<'_, '_>,
    keep_text: bool,
) -> PageLayout {
    let fonts: PageFonts<'_> = font_refs
        .iter()
        .filter_map(|(name, id)| font_cache.get(id).map(|f| (name.clone(), f)))
        .collect();
    let Some(content_bytes) = doc.get_page_content(page_id) else {
        return PageLayout::default();
    };
    let link_rects = links::page_link_rects(doc, page_id);
    let (mut layout, map) = content::extract_page_layout(
        &content_bytes,
        &fonts,
        xobject_refs,
        &content::LayoutForms {
            xobjects: forms.xobjects,
            fonts: forms.fonts,
            images: forms.images,
            link_rects: &link_rects,
            geom: page_geometry(doc, page_id),
        },
        keep_text,
    );
    links::attach_uri_links(doc, page_id, &mut layout, map);
    layout
}

/// Walk up the page tree until we find a `/Resources` dictionary.
fn page_resources(doc: &Document<'_>, page_id: ObjectId) -> Option<Dictionary> {
    inherited_object(doc, page_id, b"Resources").and_then(|obj| dict_from_obj(doc, obj).cloned())
}

/// First value of `key` on the page or an ancestor `/Pages` node.
fn inherited_object<'a>(
    doc: &'a Document<'a>,
    page_id: ObjectId,
    key: &[u8],
) -> Option<&'a Object> {
    let mut current = page_id;
    for _ in 0..64 {
        let dict = doc.get_object(current).and_then(Object::as_dict)?;
        if let Some(value) = dict.get(key) {
            return Some(doc.deref(value));
        }
        current = dict.get(b"Parent").and_then(Object::as_reference)?;
    }
    None
}

fn parse_box(doc: &Document<'_>, obj: &Object) -> Option<[f32; 4]> {
    let items = obj.as_array()?;
    if items.len() < 4 {
        return None;
    }
    Some([
        doc.deref(&items[0]).as_real()?,
        doc.deref(&items[1]).as_real()?,
        doc.deref(&items[2]).as_real()?,
        doc.deref(&items[3]).as_real()?,
    ])
}

/// `/Rotate` (inheritable, snapped to a quadrant), `/MediaBox` (inheritable),
/// and `/CropBox` (page only; defaults to the media box).
fn page_geometry(doc: &Document<'_>, page_id: ObjectId) -> PageGeom {
    let mut geom = PageGeom::upright();
    if let Some(rotate) = inherited_object(doc, page_id, b"Rotate").and_then(Object::as_real) {
        geom.rotate = normalize_rotate(rotate);
    }
    if let Some(media) =
        inherited_object(doc, page_id, b"MediaBox").and_then(|obj| parse_box(doc, obj))
    {
        geom.llx = media[0].min(media[2]);
        geom.lly = media[1].min(media[3]);
        geom.urx = media[0].max(media[2]);
        geom.ury = media[1].max(media[3]);
    }
    if let Some(crop) = doc
        .get_object(page_id)
        .and_then(Object::as_dict)
        .and_then(|d| d.get(b"CropBox"))
        .map(|obj| doc.deref(obj))
        .and_then(|obj| parse_box(doc, obj))
    {
        geom.llx = crop[0].min(crop[2]);
        geom.lly = crop[1].min(crop[3]);
        geom.urx = crop[0].max(crop[2]);
        geom.ury = crop[1].max(crop[3]);
    }
    geom
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdf::test_pdf::build_xref_pdf;

    #[test]
    fn extract_text_propagates_document_load_error() {
        assert!(extract_text(b"not a pdf", false).is_err());
    }

    #[test]
    fn extract_document_skips_unselected_pages() {
        let page = |text: &str, content_id: u32| {
            let content = format!("BT /F1 12 Tf ({text}) Tj ET");
            format!(
                "{content_id} 0 obj <</Length {}>>\nstream\n{content}\nendstream\nendobj\n",
                content.len()
            )
        };
        let mut body = String::from(
            "\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R 4 0 R]/Count 2>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<</Font<</F1 5 0 R>>>>/MediaBox[0 0 200 200]/Contents 6 0 R>> endobj
4 0 obj <</Type/Page/Parent 2 0 R/Resources<</Font<</F1 5 0 R>>>>/MediaBox[0 0 200 200]/Contents 7 0 R>> endobj
5 0 obj <</Type/Font/Subtype/Type1/BaseFont/Helvetica>> endobj
",
        );
        body.push_str(&page("Alpha", 6));
        body.push_str(&page("Bravo", 7));
        let bytes = build_xref_pdf(body.as_bytes());

        let extracted = extract_document(&bytes, false, Some("2")).unwrap();
        assert_eq!(extracted.page_count, 2);
        assert_eq!(extracted.page_indices, vec![1]);
        assert_eq!(extracted.layouts.len(), 1);
        let text: String = extracted.layouts[0]
            .spans
            .iter()
            .map(|span| span.text.as_str())
            .collect();
        assert!(text.contains("Bravo"), "{text}");
        assert!(!text.contains("Alpha"), "{text}");
    }

    #[test]
    fn extract_text_collects_images_only_when_requested() {
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<</XObject<</Im1 4 0 R>>>>/MediaBox[0 0 1 1]>> endobj
4 0 obj <</Subtype/Image/Filter/DCTDecode/Length 3>>
stream
JPG
endstream
endobj
";
        let bytes = build_xref_pdf(pdf);

        let (pages, images) = extract_text(&bytes, false).unwrap();
        assert_eq!(pages, vec![String::new()]);
        assert!(images.is_empty());

        let (pages, images) = extract_text(&bytes, true).unwrap();
        assert_eq!(pages, vec![String::new()]);
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].filename, "img-001.jpg");
    }

    #[test]
    fn forms_preserve_order_resources_reuse_and_cycles() {
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<</Font<</F1 6 0 R>>/XObject<</Fm1 8 0 R>>>>/MediaBox[0 0 100 100]/Contents 4 0 R>> endobj
4 0 obj <</Length 20 0 R>>
stream
BT /F1 12 Tf (A) Tj ET /Fm1 Do BT /F1 12 Tf (A) Tj ET /Fm1 Do
endstream
endobj
6 0 obj <</Type/Font/Subtype/Type1/Encoding<</Differences[65/X]>>>> endobj
7 0 obj <</Type/Font/Subtype/Type1/Encoding<</Differences[65/Y]>>>> endobj
8 0 obj <</Type/XObject/Subtype/Form/BBox[0 0 10 10]/Resources<</Font<</F1 7 0 R>>/XObject<</Nested 10 0 R/Self 8 0 R/Fallback 11 0 R>>>>/Length 20 0 R>>
stream
BT /F1 12 Tf (A) Tj ET /Nested Do /Self Do /Fallback Do
endstream
endobj
9 0 obj <</Type/Font/Subtype/Type1/Encoding<</Differences[65/Z]>>>> endobj
10 0 obj <</Type/XObject/Subtype/Form/BBox[0 0 10 10]/Resources<</Font<</F1 9 0 R>>/XObject<</Back 8 0 R>>>>/Length 20 0 R>>
stream
BT /F1 12 Tf (A) Tj ET /Back Do
endstream
endobj
11 0 obj <</Type/XObject/Subtype/Form/BBox[0 0 10 10]/Length 20 0 R>>
stream
BT /F1 12 Tf (A) Tj ET
endstream
endobj
";
        let bytes = build_xref_pdf(pdf);
        let (pages, images) = extract_text(&bytes, false).unwrap();

        // Page, local form, nested form, and inherited-resource form fonts
        // decode A as X/Y/Z/Y. The active-stack guard drops Self and Back,
        // while popping after each paint lets the second Fm1 run normally.
        assert_eq!(pages, vec!["X Y Z Y X Y Z Y"]);
        assert!(images.is_empty());
    }

    #[test]
    fn resource_less_form_inherits_and_isolates_text_state() {
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<</Font<</F1 6 0 R/F2 7 0 R>>/XObject<</Fm 8 0 R>>>>/MediaBox[0 0 100 100]/Contents 4 0 R>> endobj
4 0 obj <</Length 20 0 R>>
stream
BT /F1 12 Tf 14 TL ET /Fm Do BT 1 0 0 1 0 100 Tm (A) Tj T* (A) Tj ET
endstream
endobj
6 0 obj <</Type/Font/Subtype/Type1/Encoding<</Differences[65/X]>>>> endobj
7 0 obj <</Type/Font/Subtype/Type1/Encoding<</Differences[65/Y]>>>> endobj
8 0 obj <</Type/XObject/Subtype/Form/BBox[0 0 10 10]/Length 20 0 R>>
stream
BT 1 0 0 1 0 100 Tm (A) Tj T* (A) Tj /F2 24 Tf 99 TL ET
endstream
endobj
";
        let bytes = build_xref_pdf(pdf);
        let (pages, _) = extract_text(&bytes, false).unwrap();

        // The Form starts with the page's selected F1/12/14 state, then its
        // F2/24/99 changes stay local. Both inherited 14-unit advances remain
        // normal line breaks and the outer text continues in F1.
        assert_eq!(pages, vec!["X\nX X\nX"]);
    }

    #[test]
    fn forms_extract_local_images_in_paint_order_with_resource_inheritance() {
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<</XObject<</Outer 8 0 R/Im 9 0 R/Empty 14 0 R>>>>/MediaBox[0 0 100 100]/Contents 4 0 R>> endobj
4 0 obj <</Length 20 0 R>>
stream
/Im Do /Outer Do /Empty Do /Outer Do /Im Do
endstream
endobj
8 0 obj <</Type/XObject/Subtype/Form/BBox[0 0 10 10]/Resources<</XObject<</Im 10 0 R/Inherited 11 0 R/Nested 12 0 R>>>>/Length 20 0 R>>
stream
/Im Do /Inherited Do /Nested Do
endstream
endobj
9 0 obj <</Type/XObject/Subtype/Image/Filter/DCTDecode/Length 3>>
stream
PAG
endstream
endobj
10 0 obj <</Type/XObject/Subtype/Image/Filter/DCTDecode/Length 3>>
stream
LOC
endstream
endobj
11 0 obj <</Type/XObject/Subtype/Form/BBox[0 0 10 10]/Length 20 0 R>>
stream
/Im Do
endstream
endobj
12 0 obj <</Type/XObject/Subtype/Form/BBox[0 0 10 10]/Resources<</XObject<</Im 13 0 R>>>>/Length 20 0 R>>
stream
/Im Do
endstream
endobj
13 0 obj <</Type/XObject/Subtype/Image/Filter/DCTDecode/Length 3>>
stream
NST
endstream
endobj
14 0 obj <</Type/XObject/Subtype/Form/BBox[0 0 10 10]/Resources<<>>/Length 20 0 R>>
stream
/Im Do
endstream
endobj
";
        let bytes = build_xref_pdf(pdf);

        let (pages, images) = extract_text(&bytes, false).unwrap();
        assert_eq!(pages, vec![String::new()]);
        assert!(images.is_empty());

        let (pages, images) = extract_text(&bytes, true).unwrap();
        let painted: Vec<&str> = pages[0]
            .split(content::IMAGE_MARK)
            .enumerate()
            .filter_map(|(index, part)| (index % 2 == 1).then_some(part))
            .collect();
        assert_eq!(
            painted,
            vec![
                "img-001.jpg",
                "img-002.jpg",
                "img-002.jpg",
                "img-003.jpg",
                "img-002.jpg",
                "img-002.jpg",
                "img-003.jpg",
                "img-001.jpg",
            ]
        );
        assert_eq!(images.len(), 3);
        assert_eq!(images[0].bytes, b"PAG");
        assert_eq!(images[1].bytes, b"LOC");
        assert_eq!(images[2].bytes, b"NST");
    }

    #[test]
    fn collect_forms_respects_deterministic_count_and_byte_limits() {
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
8 0 obj <</Subtype/Form/Length 4>>
stream
ABCD
endstream
endobj
9 0 obj <</Subtype/Form/Length 3>>
stream
EFG
endstream
endobj
10 0 obj <</Subtype/Form/Length 1>>
stream
H
endstream
endobj
";
        let bytes = build_xref_pdf(pdf);
        let doc = Document::load(&bytes).unwrap();
        let page_xobjects = vec![HashMap::from([
            (b"High".to_vec(), ObjectId(10, 0)),
            (b"Low".to_vec(), ObjectId(8, 0)),
            (b"Middle".to_vec(), ObjectId(9, 0)),
        ])];

        let count_limited = collect_forms(
            &doc,
            &page_xobjects,
            FormCollectionLimits {
                count: 2,
                decoded_bytes: usize::MAX,
                candidates: usize::MAX,
            },
        );
        let mut count_ids: Vec<ObjectId> = count_limited.keys().copied().collect();
        count_ids.sort_unstable();
        assert_eq!(count_ids, vec![ObjectId(8, 0), ObjectId(9, 0)]);

        let byte_limited = collect_forms(
            &doc,
            &page_xobjects,
            FormCollectionLimits {
                count: usize::MAX,
                decoded_bytes: 5,
                candidates: usize::MAX,
            },
        );
        let mut byte_ids: Vec<ObjectId> = byte_limited.keys().copied().collect();
        byte_ids.sort_unstable();
        assert_eq!(byte_ids, vec![ObjectId(8, 0), ObjectId(10, 0)]);
        assert_eq!(
            byte_limited
                .values()
                .map(|form| form.content.len())
                .sum::<usize>(),
            5
        );
    }

    #[test]
    fn collect_forms_bounds_initial_and_nested_candidate_frontiers() {
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
6 0 obj <</Subtype/Image/Length 0>>
stream

endstream
endobj
7 0 obj <</Subtype/Form/Length 0>>
stream

endstream
endobj
8 0 obj <</Subtype/Form/Resources<</XObject<</Nested 7 0 R/NotForm 6 0 R>>>>/Length 0>>
stream

endstream
endobj
9 0 obj <</Subtype/Form/Length 0>>
stream

endstream
endobj
10 0 obj <</Subtype/Form/Length 0>>
stream

endstream
endobj
";
        let bytes = build_xref_pdf(pdf);
        let doc = Document::load(&bytes).unwrap();

        // A lower-numbered image must not consume the single Form slot, and
        // unordered resource-map iteration must still retain the lowest Form.
        let initial = vec![HashMap::from([
            (b"High".to_vec(), ObjectId(10, 0)),
            (b"Low".to_vec(), ObjectId(9, 0)),
            (b"Image".to_vec(), ObjectId(6, 0)),
        ])];
        let initial_limited = collect_forms(
            &doc,
            &initial,
            FormCollectionLimits {
                count: usize::MAX,
                decoded_bytes: usize::MAX,
                candidates: 1,
            },
        );
        let mut initial_ids: Vec<ObjectId> = initial_limited.keys().copied().collect();
        initial_ids.sort_unstable();
        assert_eq!(initial_ids, vec![ObjectId(9, 0)]);

        // The nested lower ID replaces the pending sibling without allowing
        // the combined visited + pending frontier to exceed two candidates.
        let nested = vec![HashMap::from([
            (b"Root".to_vec(), ObjectId(8, 0)),
            (b"Sibling".to_vec(), ObjectId(9, 0)),
        ])];
        let nested_limited = collect_forms(
            &doc,
            &nested,
            FormCollectionLimits {
                count: usize::MAX,
                decoded_bytes: usize::MAX,
                candidates: 2,
            },
        );
        let mut nested_ids: Vec<ObjectId> = nested_limited.keys().copied().collect();
        nested_ids.sort_unstable();
        assert_eq!(nested_ids, vec![ObjectId(7, 0), ObjectId(8, 0)]);
    }

    #[test]
    fn page_resources_inherits_from_parent_pages_node() {
        // Page leaf carries no /Resources but its parent /Pages does.
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1/Resources<</Font<</F1 4 0 R>>>>>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/MediaBox[0 0 1 1]>> endobj
4 0 obj <</Type/Font/Subtype/Type1/BaseFont/Helvetica>> endobj
";
        let bytes = build_xref_pdf(pdf);
        let doc = Document::load(&bytes).unwrap();
        let page = doc.pages()[0];
        let res = page_resources(&doc, page).expect("inherited resources");
        assert!(res.get(b"Font").is_some());
    }

    #[test]
    fn page_resources_returns_none_when_root_loop_exhausts() {
        // A self-referential /Parent chain — the 64-iteration cap kicks in.
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 3 0 R/MediaBox[0 0 1 1]>> endobj
";
        let bytes = build_xref_pdf(pdf);
        let doc = Document::load(&bytes).unwrap();
        let page = doc.pages()[0];
        // No /Resources anywhere along the chain → None (or recursion cap).
        assert!(page_resources(&doc, page).is_none());
    }

    #[test]
    fn page_resources_returns_none_when_page_object_is_missing() {
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[]/Count 0>> endobj
";
        let bytes = build_xref_pdf(pdf);
        let doc = Document::load(&bytes).unwrap();
        assert!(page_resources(&doc, ObjectId(99, 0)).is_none());
    }

    #[test]
    fn page_resources_follows_resources_reference() {
        // /Resources is itself an indirect reference.
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources 4 0 R/MediaBox[0 0 1 1]>> endobj
4 0 obj <</Font<</F1 5 0 R>>>> endobj
5 0 obj <</Type/Font/Subtype/Type1/BaseFont/Helvetica>> endobj
";
        let bytes = build_xref_pdf(pdf);
        let doc = Document::load(&bytes).unwrap();
        let page = doc.pages()[0];
        let res = page_resources(&doc, page).unwrap();
        assert!(res.get(b"Font").is_some());
    }

    #[test]
    fn page_resources_returns_none_for_unsupported_resources_object() {
        // /Resources points at an Integer — neither Reference nor Dictionary.
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources 42/MediaBox[0 0 1 1]>> endobj
";
        let bytes = build_xref_pdf(pdf);
        let doc = Document::load(&bytes).unwrap();
        let page = doc.pages()[0];
        assert!(page_resources(&doc, page).is_none());
    }

    #[test]
    fn page_resources_returns_none_when_resources_reference_misses() {
        // /Resources is a Reference to a non-existent object.
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources 99 0 R/MediaBox[0 0 1 1]>> endobj
";
        let bytes = build_xref_pdf(pdf);
        let doc = Document::load(&bytes).unwrap();
        let page = doc.pages()[0];
        assert!(page_resources(&doc, page).is_none());
    }

    #[test]
    fn page_resources_returns_none_when_parent_is_not_a_reference() {
        // The page has /Parent set to an Integer rather than a Reference.
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 42/MediaBox[0 0 1 1]>> endobj
";
        let bytes = build_xref_pdf(pdf);
        let doc = Document::load(&bytes).unwrap();
        let page = doc.pages()[0];
        assert!(page_resources(&doc, page).is_none());
    }

    #[test]
    fn extract_one_page_returns_empty_when_page_has_no_content() {
        // Page dict without /Contents — get_page_content returns None.
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
";
        let bytes = build_xref_pdf(pdf);
        let doc = Document::load(&bytes).unwrap();
        let page = doc.pages()[0];
        let font_refs = HashMap::new();
        let xobject_refs = HashMap::new();
        let font_cache: HashMap<ObjectId, PdfFont> = HashMap::new();
        let form_xobjects = HashMap::new();
        let form_fonts = HashMap::new();
        let image_names = ImageFilenames::new();
        let forms = PreparedForms {
            xobjects: &form_xobjects,
            fonts: &form_fonts,
            images: &image_names,
        };
        assert!(extract_one_page(
            &doc,
            page,
            &font_refs,
            &xobject_refs,
            &font_cache,
            &forms,
            true
        )
        .text
        .is_empty());
    }

    #[test]
    fn extract_one_page_resolves_image_object_filename() {
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]/Contents 4 0 R>> endobj
4 0 obj <</Length 7>>
stream
/Im1 Do
endstream
endobj
";
        let bytes = build_xref_pdf(pdf);
        let doc = Document::load(&bytes).unwrap();
        let page = doc.pages()[0];
        let font_refs = HashMap::new();
        let image_id = ObjectId(99, 0);
        let xobject_refs = HashMap::from([(b"Im1".to_vec(), image_id)]);
        let font_cache: HashMap<ObjectId, PdfFont> = HashMap::new();
        let form_xobjects = HashMap::new();
        let form_fonts = HashMap::new();
        let image_names = HashMap::from([(image_id, "figs/x.jpg")]);
        let forms = PreparedForms {
            xobjects: &form_xobjects,
            fonts: &form_fonts,
            images: &image_names,
        };
        let out = extract_one_page(
            &doc,
            page,
            &font_refs,
            &xobject_refs,
            &font_cache,
            &forms,
            true,
        );
        // The `Do` operator emits the rewritten filename through the
        // marker; checking for the substring is enough.
        assert!(out.text.contains("figs/x.jpg"));
    }

    #[test]
    fn collect_images_dedupes_across_pages() {
        // Two pages reference the same image XObject through different local
        // names; object identity still produces one payload and filename.
        let page_xobjects = vec![
            HashMap::from([(b"Im1".to_vec(), ObjectId(99, 0))]),
            HashMap::from([(b"Alias".to_vec(), ObjectId(99, 0))]),
        ];
        // We need a doc that has obj 99 as a JPEG image.
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
99 0 obj <</Subtype/Image/Filter/DCTDecode/Length 3>>
stream
JPG
endstream
endobj
";
        let bytes = build_xref_pdf(pdf);
        let doc = Document::load(&bytes).unwrap();
        let forms = HashMap::new();
        let (images, filenames) =
            collect_images(&doc, &page_xobjects, &forms, MAX_FORM_IMAGE_CANDIDATES);
        assert_eq!(images.len(), 1);
        assert_eq!(
            filenames.get(&ObjectId(99, 0)).map(String::as_str),
            Some("img-001.jpg")
        );
    }

    #[test]
    fn collect_images_handles_none_resources_entries() {
        // A page with no XObject resources must not crash.
        let page_xobjects = vec![HashMap::new()];
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
";
        let bytes = build_xref_pdf(pdf);
        let doc = Document::load(&bytes).unwrap();
        let forms = HashMap::new();
        let (images, filenames) =
            collect_images(&doc, &page_xobjects, &forms, MAX_FORM_IMAGE_CANDIDATES);
        assert!(images.is_empty());
        assert!(filenames.is_empty());
    }

    #[test]
    fn collect_images_skips_unsupported_xobjects() {
        let page_xobjects = vec![HashMap::from([(b"Im1".to_vec(), ObjectId(99, 0))])];
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
99 0 obj <</Subtype/Image/Filter/LZWDecode/Length 3>>
stream
BAD
endstream
endobj
";
        let bytes = build_xref_pdf(pdf);
        let doc = Document::load(&bytes).unwrap();
        let forms = HashMap::new();
        let (images, filenames) =
            collect_images(&doc, &page_xobjects, &forms, MAX_FORM_IMAGE_CANDIDATES);
        assert!(images.is_empty());
        assert!(filenames.is_empty());
    }

    #[test]
    fn collect_images_bounds_form_candidates_without_dropping_page_images() {
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
90 0 obj <</Subtype/Image/Filter/DCTDecode/Length 3>>
stream
LOW
endstream
endobj
91 0 obj <</Subtype/Image/Filter/DCTDecode/Length 3>>
stream
MID
endstream
endobj
92 0 obj <</Subtype/Image/Filter/DCTDecode/Length 3>>
stream
HIG
endstream
endobj
";
        let bytes = build_xref_pdf(pdf);
        let doc = Document::load(&bytes).unwrap();
        let page_xobjects = vec![HashMap::from([(b"Page".to_vec(), ObjectId(92, 0))])];
        let form_id = ObjectId(8, 0);
        let forms = HashMap::from([(
            form_id,
            FormXObject {
                content: Vec::new(),
                font_refs: Some(HashMap::new()),
                xobject_refs: Some(HashMap::from([
                    (b"Low".to_vec(), ObjectId(90, 0)),
                    (b"Middle".to_vec(), ObjectId(91, 0)),
                ])),
            },
        )]);

        let (images, filenames) = collect_images(&doc, &page_xobjects, &forms, 1);
        assert_eq!(images.len(), 2);
        assert_eq!(images[0].bytes, b"LOW");
        assert_eq!(images[1].bytes, b"HIG");
        let mut ids: Vec<ObjectId> = filenames.keys().copied().collect();
        ids.sort_unstable();
        assert_eq!(ids, vec![ObjectId(90, 0), ObjectId(92, 0)]);
    }

    fn stream_obj(content: &str) -> String {
        format!(
            "<</Length {}>>\nstream\n{content}\nendstream",
            content.len()
        )
    }

    fn rotated_pdf(
        content: &str,
        media: &str,
        rotate: Option<&str>,
        pages_extra: &str,
        page_extra: &str,
    ) -> Vec<u8> {
        let rot = rotate
            .map(|value| format!("/Rotate {value}"))
            .unwrap_or_default();
        let body = format!(
            "\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1{pages_extra}>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<</Font<</F1 5 0 R>>>>{media}/Contents 4 0 R{rot}{page_extra}>> endobj
4 0 obj {stream} endobj
5 0 obj <</Type/Font/Subtype/Type1/BaseFont/Helvetica>> endobj
",
            stream = stream_obj(content)
        );
        build_xref_pdf(body.as_bytes())
    }

    fn markdown_of(bytes: &[u8]) -> String {
        crate::convert_pdf_to_markdown(bytes, &crate::ConvertOptions::default())
            .unwrap()
            .markdown
    }

    fn assert_three_lines(md: &str) {
        let alpha = md.find("Alpha").expect(md);
        let bravo = md.find("Bravo").expect(md);
        let charlie = md.find("Charlie").expect(md);
        assert!(alpha < bravo && bravo < charlie, "{md}");
        assert!(md.contains("Alpha line"), "{md}");
        assert!(md.contains("Bravo line"), "{md}");
        assert!(md.contains("Charlie line"), "{md}");
    }

    const UPRIGHT_LINES: &str = "\
BT /F1 12 Tf
1 0 0 1 72 720 Tm (Alpha) Tj ( line) Tj
1 0 0 1 72 700 Tm (Bravo) Tj ( line) Tj
1 0 0 1 72 680 Tm (Charlie) Tj ( line) Tj
ET";

    const ROT90_LINES: &str = "\
BT /F1 12 Tf
0 1 -1 0 52 72 Tm (Alpha) Tj ( line) Tj
0 1 -1 0 72 72 Tm (Bravo) Tj ( line) Tj
0 1 -1 0 92 72 Tm (Charlie) Tj ( line) Tj
ET";

    const ROT180_LINES: &str = "\
BT /F1 12 Tf
-1 0 0 -1 540 72 Tm (Alpha) Tj ( line) Tj
-1 0 0 -1 540 92 Tm (Bravo) Tj ( line) Tj
-1 0 0 -1 540 112 Tm (Charlie) Tj ( line) Tj
ET";

    const ROT270_LINES: &str = "\
BT /F1 12 Tf
0 -1 1 0 560 720 Tm (Alpha) Tj ( line) Tj
0 -1 1 0 540 720 Tm (Bravo) Tj ( line) Tj
0 -1 1 0 520 720 Tm (Charlie) Tj ( line) Tj
ET";

    #[test]
    fn rotated_page_dictionaries_keep_reading_order() {
        assert_three_lines(&markdown_of(&rotated_pdf(
            UPRIGHT_LINES,
            "/MediaBox[0 0 612 792]",
            None,
            "",
            "",
        )));
        assert_three_lines(&markdown_of(&rotated_pdf(
            ROT90_LINES,
            "/MediaBox[0 0 612 792]",
            Some("90"),
            "",
            "",
        )));
        assert_three_lines(&markdown_of(&rotated_pdf(
            ROT180_LINES,
            "/MediaBox[0 0 612 792]",
            Some("180"),
            "",
            "",
        )));
        assert_three_lines(&markdown_of(&rotated_pdf(
            ROT270_LINES,
            "/MediaBox[0 0 612 792]",
            Some("270"),
            "",
            "",
        )));
    }

    #[test]
    fn inherited_and_normalized_rotate_keep_reading_order() {
        assert_three_lines(&markdown_of(&rotated_pdf(
            ROT90_LINES,
            "/MediaBox[0 0 612 792]",
            None,
            "/Rotate 90",
            "",
        )));
        assert_three_lines(&markdown_of(&rotated_pdf(
            ROT90_LINES,
            "/MediaBox[0 0 612 792]",
            Some("80"),
            "",
            "",
        )));
        assert_three_lines(&markdown_of(&rotated_pdf(
            ROT90_LINES,
            "/MediaBox[0 0 612 792]",
            Some("450"),
            "",
            "",
        )));
        assert_three_lines(&markdown_of(&rotated_pdf(
            ROT270_LINES,
            "/MediaBox[0 0 612 792]",
            Some("-90"),
            "",
            "",
        )));
        // A leaf `/Rotate 0` wins over the parent and the text is already upright.
        assert_three_lines(&markdown_of(&rotated_pdf(
            UPRIGHT_LINES,
            "/MediaBox[0 0 612 792]",
            Some("0"),
            "/Rotate 90",
            "",
        )));
    }

    #[test]
    fn rotated_text_matrices_and_cm_keep_reading_order() {
        assert_three_lines(&markdown_of(&rotated_pdf(
            ROT90_LINES,
            "/MediaBox[0 0 612 792]",
            None,
            "",
            "",
        )));
        let cm = "\
q
0 1 -1 0 612 0 cm
BT /F1 12 Tf
1 0 0 1 72 560 Tm (Alpha) Tj ( line) Tj
1 0 0 1 72 540 Tm (Bravo) Tj ( line) Tj
1 0 0 1 72 520 Tm (Charlie) Tj ( line) Tj
ET
Q";
        assert_three_lines(&markdown_of(&rotated_pdf(
            cm,
            "/MediaBox[0 0 612 792]",
            None,
            "",
            "",
        )));
        // `/Rotate` with upright user-space text still reads in content order.
        assert_three_lines(&markdown_of(&rotated_pdf(
            UPRIGHT_LINES,
            "/MediaBox[0 0 612 792]",
            Some("90"),
            "",
            "",
        )));
    }

    #[test]
    fn page_geometry_inherits_rotate_and_mediabox() {
        let bytes = rotated_pdf(
            UPRIGHT_LINES,
            "",
            None,
            "/Rotate 90 /MediaBox[0 0 612 792]",
            "/CropBox[10 20 600 780]",
        );
        let doc = Document::load(&bytes).unwrap();
        let geom = page_geometry(&doc, doc.pages()[0]);
        assert_eq!(geom.rotate, 90);
        assert!((geom.llx - 10.0).abs() < 0.01);
        assert!((geom.lly - 20.0).abs() < 0.01);
        assert!((geom.urx - 600.0).abs() < 0.01);
        assert!((geom.ury - 780.0).abs() < 0.01);
    }

    #[test]
    fn page_geometry_defaults_when_boxes_are_missing() {
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/Rotate 12>> endobj
";
        let bytes = build_xref_pdf(pdf);
        let doc = Document::load(&bytes).unwrap();
        let geom = page_geometry(&doc, doc.pages()[0]);
        assert_eq!(geom.rotate, 0);
        assert_eq!(
            (geom.llx, geom.lly, geom.urx, geom.ury),
            (0.0, 0.0, 612.0, 792.0)
        );
        assert!(page_geometry(&doc, ObjectId(99, 0)).rotate == 0);
    }

    #[test]
    fn page_geometry_ignores_malformed_boxes_and_rotate() {
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1/MediaBox[0 0 400]/Rotate /Ninety>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<</Font<</F1 5 0 R>>>>/CropBox 9 9 R/Contents 4 0 R>> endobj
4 0 obj <</Length 0>>
stream
endstream
endobj
5 0 obj <</Type/Font/Subtype/Type1/BaseFont/Helvetica>> endobj
";
        let bytes = build_xref_pdf(pdf);
        let doc = Document::load(&bytes).unwrap();
        let geom = page_geometry(&doc, doc.pages()[0]);
        assert_eq!(geom.rotate, 0);
        assert_eq!((geom.urx, geom.ury), (612.0, 792.0));
        assert!(parse_box(&doc, &Object::Integer(1)).is_none());
        let mut short = Dictionary::new();
        short.insert(
            b"MediaBox".to_vec(),
            Object::Array(vec![Object::Integer(0), Object::Integer(0)]),
        );
        assert!(parse_box(&doc, short.get(b"MediaBox").unwrap()).is_none());
    }
}

#[cfg(all(test, feature = "fuzzing"))]
mod fuzz_api_tests {
    #[test]
    fn fuzz_api_accepts_empty_and_truncated_input() {
        super::fuzz_api::sfnt_gid_to_unicode(&[]);
        super::fuzz_api::sfnt_gid_to_unicode(&[0, 1, 0, 0]);
        super::fuzz_api::cff_parse(&[]);
        super::fuzz_api::cff_parse(&[1, 0, 4, 1]);
        super::fuzz_api::cmap_parse(&[]);
        super::fuzz_api::cmap_parse(b"1 beginbfchar <41> <0041> endbfchar");
        super::fuzz_api::content_tokenize(&[]);
        super::fuzz_api::content_tokenize(b"BT /F1 12 Tf (Hello) Tj ET");
        super::fuzz_api::content_tokenize(b"BI /W 1 /H 1 /CS /G ID \x00 EI");
    }
}
