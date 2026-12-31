//! `/Link` annotations with a `/URI` action → span URI tags.
//!
//! Internal `/GoTo` and `/Dest` links are ignored: Markdown has no PDF
//! named-destination or page-coordinate target to point at.

use crate::pdf::{Dictionary, Document, Object, ObjectId};

use super::layout::{PageLayout, Span, SpanKind};
use super::orient::PageMap;

const MAX_PAGE_LINKS: usize = 4_096;
const MAX_ANNOT_DEPTH: u32 = 8;

struct UriLink {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    uri: String,
}

pub(super) fn page_link_rects(doc: &Document<'_>, page_id: ObjectId) -> Vec<(f32, f32, f32, f32)> {
    page_uri_links(doc, page_id)
        .into_iter()
        .map(|l| (l.x0, l.y0, l.x1, l.y1))
        .collect()
}

/// Tag (and split) text spans whose boxes fall inside a URI link `/Rect`.
pub(super) fn attach_uri_links(
    doc: &Document<'_>,
    page_id: ObjectId,
    layout: &mut PageLayout,
    map: PageMap,
) {
    let mut links = page_uri_links(doc, page_id);
    if links.is_empty() || layout.spans.is_empty() {
        return;
    }
    for link in &mut links {
        let (x0, y0, x1, y1) = map.map_box(link.x0, link.y0, link.x1, link.y1);
        link.x0 = x0;
        link.y0 = y0;
        link.x1 = x1;
        link.y1 = y1;
    }
    let mut spans = Vec::with_capacity(layout.spans.len());
    for span in layout.spans.drain(..) {
        tag_span_with_links(span, &links, &mut spans);
    }
    layout.spans = spans;
}

fn page_uri_links(doc: &Document<'_>, page_id: ObjectId) -> Vec<UriLink> {
    let Some(page) = doc.get_object(page_id).and_then(Object::as_dict) else {
        return Vec::new();
    };
    let Some(annots) = page.get(b"Annots") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    collect_annots(doc, annots, 0, &mut out);
    // Smaller rects win when two links overlap the same glyphs.
    out.sort_by(|a, b| {
        let aa = (a.x1 - a.x0) * (a.y1 - a.y0);
        let bb = (b.x1 - b.x0) * (b.y1 - b.y0);
        aa.partial_cmp(&bb).unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

fn collect_annots(doc: &Document<'_>, obj: &Object, depth: u32, out: &mut Vec<UriLink>) {
    if depth > MAX_ANNOT_DEPTH || out.len() >= MAX_PAGE_LINKS {
        return;
    }
    match doc.deref(obj) {
        Object::Array(items) => {
            for item in items {
                collect_annots(doc, item, depth + 1, out);
                if out.len() >= MAX_PAGE_LINKS {
                    break;
                }
            }
        }
        Object::Dictionary(dict) => {
            if let Some(link) = uri_link(doc, dict) {
                out.push(link);
            }
        }
        _ => {}
    }
}

fn uri_link(doc: &Document<'_>, dict: &Dictionary) -> Option<UriLink> {
    if dict.get(b"Subtype").and_then(Object::as_name) != Some(b"Link".as_slice()) {
        return None;
    }
    let uri = action_uri(doc, dict)?;
    let (x0, y0, x1, y1) = annot_rect(doc, dict)?;
    if (x1 - x0).abs() < 0.5 || (y1 - y0).abs() < 0.5 {
        return None;
    }
    Some(UriLink {
        x0,
        y0,
        x1,
        y1,
        uri,
    })
}

fn action_uri(doc: &Document<'_>, dict: &Dictionary) -> Option<String> {
    let action = dict.get(b"A").map(|obj| doc.deref(obj))?;
    let action = action.as_dict()?;
    if action.get(b"S").and_then(Object::as_name) != Some(b"URI".as_slice()) {
        return None;
    }
    let raw = doc.deref(action.get(b"URI")?).as_string()?;
    allowed_markdown_uri(&pdf_text_string(raw))
}

/// Keep `http`, `https`, and `mailto` only. Hostile PDFs otherwise emit
/// `javascript:` and similar destinations that become live links in Markdown.
fn allowed_markdown_uri(uri: &str) -> Option<String> {
    let uri = uri.trim_start_matches(|c: char| c.is_whitespace() || c.is_control());
    let uri = uri.trim_end();
    let colon = uri.find(':')?;
    let scheme = &uri[..colon];
    if scheme.is_empty()
        || !(scheme.eq_ignore_ascii_case("http")
            || scheme.eq_ignore_ascii_case("https")
            || scheme.eq_ignore_ascii_case("mailto"))
    {
        return None;
    }
    Some(uri.to_string())
}

fn annot_rect(doc: &Document<'_>, dict: &Dictionary) -> Option<(f32, f32, f32, f32)> {
    let arr = doc.deref(dict.get(b"Rect")?).as_array()?;
    if arr.len() < 4 {
        return None;
    }
    let mut nums = [0.0f32; 4];
    for (slot, obj) in nums.iter_mut().zip(arr.iter()) {
        *slot = as_f32(doc.deref(obj))?;
    }
    let x0 = nums[0].min(nums[2]);
    let x1 = nums[0].max(nums[2]);
    let y0 = nums[1].min(nums[3]);
    let y1 = nums[1].max(nums[3]);
    Some((x0, y0, x1, y1))
}

fn as_f32(obj: &Object) -> Option<f32> {
    match obj {
        Object::Integer(i) => Some(*i as f32),
        Object::Real(r) => Some(*r),
        _ => None,
    }
}

fn pdf_text_string(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return utf16_string(&bytes[2..], true).unwrap_or_default();
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return utf16_string(&bytes[2..], false).unwrap_or_default();
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    bytes.iter().map(|&b| b as char).collect()
}

fn utf16_string(bytes: &[u8], big_endian: bool) -> Option<String> {
    if bytes.len() % 2 != 0 {
        return None;
    }
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| {
            if big_endian {
                u16::from_be_bytes([c[0], c[1]])
            } else {
                u16::from_le_bytes([c[0], c[1]])
            }
        })
        .collect();
    String::from_utf16(&units).ok()
}

fn tag_span_with_links(span: Span, links: &[UriLink], out: &mut Vec<Span>) {
    let mut pending = vec![span];
    let mut steps = 0usize;
    while let Some(span) = pending.pop() {
        steps += 1;
        if steps > 10_000 {
            out.push(span);
            out.append(&mut pending);
            return;
        }
        if span.kind != SpanKind::Text || span.uri.is_some() || span.text.is_empty() {
            out.push(span);
            continue;
        }
        let Some(link) = best_link(&span, links) else {
            out.push(span);
            continue;
        };
        if (span_inside_link(&span, link) || overlap_covers_span(&span, link))
            && !span_sticks_out(&span, link)
        {
            let mut tagged = span;
            tagged.uri = Some(link.uri.clone());
            out.push(tagged);
            continue;
        }
        // A content-stream span can cover both linked and unlinked glyphs on
        // one line; split on estimated character x so only the overlap is tagged.
        let pieces = split_span_by_overlap(&span, link);
        let progressed = pieces.iter().any(|p| p.uri.is_some())
            && pieces
                .iter()
                .filter(|p| p.uri.is_none())
                .all(|p| p.text.len() < span.text.len());
        if !progressed {
            out.push(span);
            continue;
        }
        // Untagged remnants may still overlap a later (larger) link.
        for piece in pieces.into_iter().rev() {
            pending.push(piece);
        }
    }
}

fn span_box(span: &Span) -> (f32, f32, f32, f32) {
    let h = span.height.max(span.font_size).max(0.1);
    let w = span.width.max(if span.width < span.font_size * 0.25 {
        // Rotated margin stamps have near-zero horizontal extent.
        h
    } else {
        0.1
    });
    let x0 = span.x;
    let y0 = span.y - h * 0.25;
    (x0, y0, x0 + w, span.y + h * 0.85)
}

fn best_link<'a>(span: &Span, links: &'a [UriLink]) -> Option<&'a UriLink> {
    links
        .iter()
        .filter(|link| span_overlaps_link(span, link))
        .max_by(|a, b| {
            match overlap_area(span, a)
                .partial_cmp(&overlap_area(span, b))
                .unwrap_or(std::cmp::Ordering::Equal)
            {
                std::cmp::Ordering::Equal => {
                    // Same coverage: the tighter annotation is the intended target.
                    let aa = (a.x1 - a.x0) * (a.y1 - a.y0);
                    let bb = (b.x1 - b.x0) * (b.y1 - b.y0);
                    bb.partial_cmp(&aa).unwrap_or(std::cmp::Ordering::Equal)
                }
                other => other,
            }
        })
}

fn overlap_area(span: &Span, link: &UriLink) -> f32 {
    if is_rotated_span(span) {
        return if origin_in_link(span, link) { 1.0 } else { 0.0 };
    }
    let (x0, y0, x1, y1) = span_box(span);
    let ox = (x1.min(link.x1) - x0.max(link.x0)).max(0.0);
    let oy = (y1.min(link.y1) - y0.max(link.y0)).max(0.0);
    ox * oy
}

fn span_sticks_out(span: &Span, link: &UriLink) -> bool {
    if is_rotated_span(span) {
        return false;
    }
    span.x < link.x0 - 2.0 || span.x + span.width > link.x1 + 2.0
}

fn overlap_covers_span(span: &Span, link: &UriLink) -> bool {
    if is_rotated_span(span) {
        return origin_in_link(span, link);
    }
    let (x0, y0, x1, y1) = span_box(span);
    let area = ((x1 - x0) * (y1 - y0)).max(0.1);
    overlap_area(span, link) >= area * 0.6
}

fn span_overlaps_link(span: &Span, link: &UriLink) -> bool {
    if is_rotated_span(span) {
        return origin_in_link(span, link);
    }
    let (x0, y0, x1, y1) = span_box(span);
    let oy = (y1.min(link.y1) - y0.max(link.y0)).max(0.0);
    let ox = (x1.min(link.x1) - x0.max(link.x0)).max(0.0);
    ox > 0.4 && oy >= (y1 - y0).min(link.y1 - link.y0) * 0.4
}

fn span_inside_link(span: &Span, link: &UriLink) -> bool {
    if is_rotated_span(span) {
        return origin_in_link(span, link);
    }
    let (x0, y0, x1, y1) = span_box(span);
    let pad = 1.5;
    x0 >= link.x0 - pad && x1 <= link.x1 + pad && y0 >= link.y0 - pad && y1 <= link.y1 + pad
}

fn is_rotated_span(span: &Span) -> bool {
    span.width < span.font_size * 0.25 && span.text.trim().chars().count() >= 2
}

fn origin_in_link(span: &Span, link: &UriLink) -> bool {
    let pad = 2.0;
    span.x >= link.x0 - pad
        && span.x <= link.x1 + pad
        && span.y >= link.y0 - pad
        && span.y <= link.y1 + pad
}

fn split_span_by_overlap(span: &Span, link: &UriLink) -> Vec<Span> {
    let chars: Vec<char> = span.text.chars().collect();
    let n = chars.len();
    if n == 0 || span.width <= 0.1 {
        let mut tagged = span.clone();
        tagged.uri = Some(link.uri.clone());
        return vec![tagged];
    }
    let overlap_x0 = span.x.max(link.x0);
    let overlap_x1 = (span.x + span.width).min(link.x1);
    if overlap_x1 - overlap_x0 < 0.4 {
        return vec![span.clone()];
    }
    let i0 = char_index_at(span, overlap_x0, n);
    let i1 = char_index_at(span, overlap_x1, n).max(i0 + 1).min(n);
    let mut out = Vec::new();
    if i0 > 0 {
        out.push(slice_span(span, &chars, 0, i0, None, span.space_before));
    }
    out.push(slice_span(
        span,
        &chars,
        i0,
        i1,
        Some(link.uri.clone()),
        i0 == 0 && span.space_before,
    ));
    if i1 < n {
        out.push(slice_span(span, &chars, i1, n, None, false));
    }
    out
}

fn char_index_at(span: &Span, x: f32, n: usize) -> usize {
    let t = ((x - span.x) / span.width).clamp(0.0, 1.0);
    ((t * n as f32).round() as usize).min(n)
}

fn slice_span(
    span: &Span,
    chars: &[char],
    start: usize,
    end: usize,
    uri: Option<String>,
    space_before: bool,
) -> Span {
    let text: String = chars[start..end].iter().collect();
    let n = chars.len().max(1) as f32;
    let x = span.x + span.width * (start as f32 / n);
    let width = span.width * ((end - start) as f32 / n);
    Span {
        text,
        x,
        y: span.y,
        width,
        height: span.height,
        font_size: span.font_size,
        bold: span.bold,
        italic: span.italic,
        mono: span.mono,
        kind: span.kind,
        mcid: span.mcid,
        alt: span.alt.clone(),
        space_before,
        uri,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdf::test_pdf::build_xref_pdf;

    fn convert(pdf: &[u8]) -> String {
        crate::convert_pdf_to_markdown(pdf, &crate::ConvertOptions::default())
            .expect("convert")
            .markdown
    }

    fn page_with_annots(content: &str, annots: &str, extra_objs: &str) -> Vec<u8> {
        let body = format!(
            "\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<</Font<</F1 5 0 R>>>>/MediaBox[0 0 300 200]/Contents 4 0 R/Annots {annots}>> endobj
4 0 obj <</Length {}>>
stream
{content}
endstream
endobj
5 0 obj <</Type/Font/Subtype/Type1/BaseFont/Helvetica>> endobj
{extra_objs}
",
            content.len()
        )
        .into_bytes();
        build_xref_pdf(&body)
    }

    #[test]
    fn uri_link_wraps_covered_text() {
        let pdf = page_with_annots(
            "BT /F1 12 Tf 1 0 0 1 40 100 Tm (See docs here) Tj ET",
            "[6 0 R]",
            "6 0 obj <</Type/Annot/Subtype/Link/Rect[40 96 160 114]/A<</S/URI/URI(https://example.com/docs)>>>> endobj\n",
        );
        let md = convert(&pdf);
        assert!(
            md.contains("[See docs here](https://example.com/docs)"),
            "{md}"
        );
    }

    #[test]
    fn goto_and_dest_links_are_skipped() {
        let pdf = page_with_annots(
            "BT /F1 12 Tf 1 0 0 1 40 100 Tm (Section 2) Tj ET",
            "[6 0 R 7 0 R]",
            "\
6 0 obj <</Type/Annot/Subtype/Link/Rect[40 96 120 114]/A<</S/GoTo/D(section.2)>>>> endobj
7 0 obj <</Type/Annot/Subtype/Link/Rect[40 96 120 114]/Dest(section.2)>> endobj
",
        );
        let md = convert(&pdf);
        assert!(md.contains("Section 2"), "{md}");
        assert!(!md.contains("]("), "{md}");
        assert!(!md.contains("section.2"), "{md}");
    }

    #[test]
    fn multi_span_and_partial_overlap_split() {
        let pdf = page_with_annots(
            "BT /F1 12 Tf 1 0 0 1 40 100 Tm (Hello) Tj ET\nBT /F1 12 Tf 1 0 0 1 90 100 Tm (linked) Tj ET\nBT /F1 12 Tf 1 0 0 1 150 100 Tm (world) Tj ET",
            "[6 0 R]",
            "6 0 obj <</Type/Annot/Subtype/Link/Rect[88 96 145 114]/A<</S/URI/URI(https://example.com/x)>>>> endobj\n",
        );
        let md = convert(&pdf);
        assert!(md.contains("[linked](https://example.com/x)"), "{md}");
        assert!(md.contains("Hello"), "{md}");
        assert!(md.contains("world"), "{md}");
        assert!(!md.contains("[Hello"), "{md}");
    }

    #[test]
    fn multi_line_same_uri_merges_into_one_link() {
        let pdf = page_with_annots(
            "BT /F1 12 Tf 1 0 0 1 40 120 Tm (linked title) Tj 1 0 0 1 40 104 Tm (continues here) Tj ET",
            "[6 0 R 7 0 R]",
            "\
6 0 obj <</Type/Annot/Subtype/Link/Rect[40 116 160 134]/A<</S/URI/URI(https://example.com/paper)>>>> endobj
7 0 obj <</Type/Annot/Subtype/Link/Rect[40 100 160 118]/A<</S/URI/URI(https://example.com/paper)>>>> endobj
",
        );
        let md = convert(&pdf);
        assert!(
            md.contains("[linked title continues here](https://example.com/paper)"),
            "{md}"
        );
    }

    #[test]
    fn visible_url_emits_bracket_link() {
        let pdf = page_with_annots(
            "BT /F1 12 Tf 1 0 0 1 40 100 Tm (https://example.com) Tj ET",
            "[6 0 R]",
            "6 0 obj <</Type/Annot/Subtype/Link/Rect[40 96 200 114]/A<</S/URI/URI(https://example.com)>>>> endobj\n",
        );
        let md = convert(&pdf);
        assert!(
            md.contains("[https://example.com](https://example.com)"),
            "{md}"
        );
    }

    #[test]
    fn destination_and_label_are_escaped() {
        let pdf = page_with_annots(
            "BT /F1 12 Tf 1 0 0 1 40 100 Tm (see \\[docs\\]) Tj ET",
            "[6 0 R]",
            "6 0 obj <</Type/Annot/Subtype/Link/Rect[40 96 160 114]/A<</S/URI/URI(https://example.com/a b)>>>> endobj\n",
        );
        let md = convert(&pdf);
        assert!(md.contains("](<https://example.com/a b>)"), "{md}");
        assert!(md.contains("\\[docs\\]"), "{md}");
    }

    #[test]
    fn indirect_action_and_hex_uri() {
        let pdf = page_with_annots(
            "BT /F1 12 Tf 1 0 0 1 40 100 Tm (Paper) Tj ET",
            "[6 0 R]",
            "\
6 0 obj <</Type/Annot/Subtype/Link/Rect[40 96 100 114]/A 7 0 R>> endobj
7 0 obj <</S/URI/URI <68747470733a2f2f6578616d706c652e636f6d2f68>>> endobj
",
        );
        let md = convert(&pdf);
        assert!(md.contains("[Paper](https://example.com/h)"), "{md}");
    }

    #[test]
    fn utf16_uri_string() {
        let pdf = page_with_annots(
            "BT /F1 12 Tf 1 0 0 1 40 100 Tm (Paper) Tj ET",
            "[6 0 R]",
            "6 0 obj <</Type/Annot/Subtype/Link/Rect[40 96 100 114]/A<</S/URI/URI<FEFF00680074007400700073003A002F002F006500780061006D0070006C0065002E0063006F006D>>>>>> endobj\n",
        );
        let md = convert(&pdf);
        assert!(md.contains("[Paper](https://example.com)"), "{md}");
    }

    #[test]
    fn linked_heading_stays_a_heading() {
        let pdf = page_with_annots(
            "BT /F1 18 Tf 1 0 0 1 40 150 Tm (Introduction) Tj ET\nBT /F1 12 Tf 1 0 0 1 40 120 Tm (Body copy goes here for the median.) Tj ET",
            "[6 0 R]",
            "6 0 obj <</Type/Annot/Subtype/Link/Rect[40 146 180 172]/A<</S/URI/URI(https://example.com/intro)>>>> endobj\n",
        );
        let md = convert(&pdf);
        assert!(
            md.contains("# [Introduction](https://example.com/intro)")
                || md.contains("[Introduction](https://example.com/intro)"),
            "{md}"
        );
        assert!(
            md.lines()
                .any(|l| l.starts_with('#') && l.contains("Introduction")),
            "{md}"
        );
    }

    #[test]
    fn annots_array_can_be_indirect() {
        let pdf = page_with_annots(
            "BT /F1 12 Tf 1 0 0 1 40 100 Tm (Docs) Tj ET",
            "8 0 R",
            "\
6 0 obj <</Type/Annot/Subtype/Link/Rect[40 96 90 114]/A<</S/URI/URI(https://example.com/d)>>>> endobj
8 0 obj [6 0 R] endobj
",
        );
        let md = convert(&pdf);
        assert!(md.contains("[Docs](https://example.com/d)"), "{md}");
    }

    #[test]
    fn empty_and_control_uris_are_ignored() {
        let pdf = page_with_annots(
            "BT /F1 12 Tf 1 0 0 1 40 100 Tm (Docs) Tj ET",
            "[6 0 R]",
            "6 0 obj <</Type/Annot/Subtype/Link/Rect[40 96 90 114]/A<</S/URI/URI()>>>> endobj\n",
        );
        let md = convert(&pdf);
        assert!(md.contains("Docs"), "{md}");
        assert!(!md.contains("]("), "{md}");
    }

    #[test]
    fn disallowed_uri_schemes_stay_plain_text() {
        for uri in [
            "javascript:alert(1)",
            "  JaVaScRiPt:alert(1)",
            "data:text/html,hi",
            "file:///etc/passwd",
            "example.com/relative",
            "/abs/path",
        ] {
            let pdf = page_with_annots(
                "BT /F1 12 Tf 1 0 0 1 40 100 Tm (Click) Tj ET",
                "[6 0 R]",
                &format!(
                    "6 0 obj <</Type/Annot/Subtype/Link/Rect[40 96 90 114]/A<</S/URI/URI({uri})>>>> endobj\n"
                ),
            );
            let md = convert(&pdf);
            assert!(md.contains("Click"), "{uri}: {md}");
            assert!(!md.contains("]("), "{uri}: {md}");
        }
    }

    #[test]
    fn allowed_schemes_and_destination_escaping() {
        let https = page_with_annots(
            "BT /F1 12 Tf 1 0 0 1 40 100 Tm (Docs) Tj ET",
            "[6 0 R]",
            "6 0 obj <</Type/Annot/Subtype/Link/Rect[40 96 90 114]/A<</S/URI/URI(  HTTPS://example.com/a\\) b)>>>> endobj\n",
        );
        let md = convert(&https);
        assert!(md.contains("[Docs](<HTTPS://example.com/a) b>)"), "{md}");

        let mail = page_with_annots(
            "BT /F1 12 Tf 1 0 0 1 40 100 Tm (Mail) Tj ET",
            "[6 0 R]",
            "6 0 obj <</Type/Annot/Subtype/Link/Rect[40 96 90 114]/A<</S/URI/URI(mailto:a@example.com)>>>> endobj\n",
        );
        let md = convert(&mail);
        assert!(md.contains("[Mail](mailto:a@example.com)"), "{md}");
    }

    #[test]
    fn allowed_markdown_uri_trims_and_filters_schemes() {
        assert_eq!(
            allowed_markdown_uri("  https://example.com").as_deref(),
            Some("https://example.com")
        );
        assert_eq!(
            allowed_markdown_uri("MAILTO:a@example.com").as_deref(),
            Some("MAILTO:a@example.com")
        );
        assert!(allowed_markdown_uri("javascript:alert(1)").is_none());
        assert!(allowed_markdown_uri("  JaVaScRiPt:alert(1)").is_none());
        assert!(allowed_markdown_uri("data:text/plain,x").is_none());
        assert!(allowed_markdown_uri("file:///tmp/x").is_none());
        assert!(allowed_markdown_uri("example.com/x").is_none());
        assert!(allowed_markdown_uri("").is_none());
    }

    #[test]
    fn pdf_text_string_decodes_utf16_and_latin1() {
        assert_eq!(pdf_text_string(b"https://a"), "https://a");
        assert_eq!(pdf_text_string(&[0xFE, 0xFF, 0x00, 0x41, 0x00, 0x42]), "AB");
        assert_eq!(pdf_text_string(&[0xFF, 0xFE, 0x41, 0x00]), "A");
        assert_eq!(pdf_text_string(&[0xE9]), "é");
        // Odd-length UTF-16 is not a valid string; keep the page as plain text
        // rather than emitting a truncated URI.
        assert_eq!(pdf_text_string(&[0xFE, 0xFF, 0x00]), "");
        assert_eq!(pdf_text_string(&[0xFF, 0xFE, 0x41]), "");
    }

    #[test]
    fn tiny_rects_non_link_annots_and_short_rect_arrays_are_ignored() {
        let tiny = page_with_annots(
            "BT /F1 12 Tf 1 0 0 1 40 100 Tm (Docs) Tj ET",
            "[6 0 R]",
            "6 0 obj <</Type/Annot/Subtype/Link/Rect[40 96 40.2 114]/A<</S/URI/URI(https://example.com)>>>> endobj\n",
        );
        let md = convert(&tiny);
        assert!(md.contains("Docs"), "{md}");
        assert!(!md.contains("]("), "{md}");

        let highlight = page_with_annots(
            "BT /F1 12 Tf 1 0 0 1 40 100 Tm (Docs) Tj ET",
            "[6 0 R]",
            "6 0 obj <</Type/Annot/Subtype/Highlight/Rect[40 96 160 114]/A<</S/URI/URI(https://example.com)>>>> endobj\n",
        );
        let md = convert(&highlight);
        assert!(md.contains("Docs"), "{md}");
        assert!(!md.contains("]("), "{md}");

        let short_rect = page_with_annots(
            "BT /F1 12 Tf 1 0 0 1 40 100 Tm (Docs) Tj ET",
            "[6 0 R]",
            "6 0 obj <</Type/Annot/Subtype/Link/Rect[40 96]/A<</S/URI/URI(https://example.com)>>>> endobj\n",
        );
        let md = convert(&short_rect);
        assert!(md.contains("Docs"), "{md}");
        assert!(!md.contains("]("), "{md}");
    }

    #[test]
    fn utf16le_uri_and_nested_annot_arrays() {
        let pdf = page_with_annots(
            "BT /F1 12 Tf 1 0 0 1 40 100 Tm (Paper) Tj ET",
            "[6 0 R]",
            "\
6 0 obj <</Type/Annot/Subtype/Link/Rect[40 96 100 114]/A 7 0 R>> endobj
7 0 obj <</S/URI/URI <FFFE680074007400700073003A002F002F006500780061006D0070006C0065002E0063006F006D00>>> endobj
",
        );
        let md = convert(&pdf);
        assert!(md.contains("[Paper](https://example.com)"), "{md}");

        let nested = page_with_annots(
            "BT /F1 12 Tf 1 0 0 1 40 100 Tm (Docs) Tj ET",
            "[[6 0 R]]",
            "6 0 obj <</Type/Annot/Subtype/Link/Rect[40 96 90 114]/A<</S/URI/URI(https://example.com/n)>>>> endobj\n",
        );
        let md = convert(&nested);
        assert!(md.contains("[Docs](https://example.com/n)"), "{md}");
    }

    #[test]
    fn smaller_overlapping_rect_wins() {
        let pdf = page_with_annots(
            "BT /F1 12 Tf 1 0 0 1 40 100 Tm (Click) Tj ET",
            "[6 0 R 7 0 R]",
            "\
6 0 obj <</Type/Annot/Subtype/Link/Rect[0 0 300 200]/A<</S/URI/URI(https://example.com/big)>>>> endobj
7 0 obj <</Type/Annot/Subtype/Link/Rect[40 96 90 114]/A<</S/URI/URI(https://example.com/small)>>>> endobj
",
        );
        let md = convert(&pdf);
        assert!(md.contains("[Click](https://example.com/small)"), "{md}");
        assert!(!md.contains("example.com/big"), "{md}");
    }
}
