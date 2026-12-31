//! Document outline (`/Outlines` bookmarks) → heading titles and levels.
//!
//! Parsed once per document. Matching against page text happens later in
//! the heuristics pass, and only when the structure tree has no heading
//! roles, so tagged PDFs keep their `/StructTreeRoot` behavior.

use std::collections::{HashMap, HashSet};

use crate::pdf::{Dictionary, Document, Object, ObjectId};

use super::parser::decode_pdf_text_string;

const MAX_OUTLINE_ITEMS: usize = 4_096;
const MAX_OUTLINE_DEPTH: u32 = 16;
const MAX_DEST_HOPS: u32 = 8;
const MAX_NAME_TREE_NODES: usize = 4_096;

/// One bookmark after walking `/First` / `/Next`, with a cheap dest page
/// when the destination resolves to a page in this document.
#[derive(Debug, Clone)]
struct OutlineEntry {
    page: Option<usize>,
    normalized: String,
    level: u8,
}

/// Outline titles that can promote a page line to a heading.
///
/// `level_for` matches dest-constrained titles on that page first, then
/// titles whose destination was missing or too expensive to resolve.
#[derive(Debug, Default, Clone)]
pub struct OutlineHeadings {
    entries: Vec<OutlineEntry>,
}

impl OutlineHeadings {
    #[cfg(test)]
    pub(crate) fn from_titles(items: &[(Option<usize>, &str, u8)]) -> Self {
        Self {
            entries: items
                .iter()
                .map(|(page, title, level)| OutlineEntry {
                    page: *page,
                    normalized: normalize_title(title),
                    level: *level,
                })
                .collect(),
        }
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Heading level 1–6 when `text` matches an outline title.
    pub fn level_for(&self, page: usize, text: &str) -> Option<usize> {
        if self.entries.is_empty() {
            return None;
        }
        let key = normalize_title(text);
        if key.is_empty() {
            return None;
        }
        let mut fallback = None;
        for e in &self.entries {
            if e.normalized != key {
                continue;
            }
            match e.page {
                Some(p) if p == page => return Some(e.level as usize),
                None if fallback.is_none() => fallback = Some(e.level as usize),
                _ => {}
            }
        }
        fallback
    }
}

/// Walk `/Outlines` from the catalog. Broken links and cycles stop that
/// branch; they do not fail the document.
pub fn parse(doc: &Document<'_>) -> OutlineHeadings {
    let mut out = OutlineHeadings::default();
    let Some(catalog) = doc.catalog() else {
        return out;
    };
    let Some(root) = catalog.get(b"Outlines") else {
        return out;
    };
    let page_index: HashMap<ObjectId, usize> = doc
        .pages()
        .iter()
        .enumerate()
        .map(|(i, id)| (*id, i))
        .collect();
    let mut visited = HashSet::new();
    let mut walk = Walk {
        doc,
        page_index: &page_index,
        visited: &mut visited,
        out: &mut out,
    };
    if let Some(first) = doc.deref(root).as_dict().and_then(|d| d.get(b"First")) {
        walk_siblings(&mut walk, first, 1);
    }
    out
}

struct Walk<'a, 'b> {
    doc: &'a Document<'a>,
    page_index: &'a HashMap<ObjectId, usize>,
    visited: &'b mut HashSet<ObjectId>,
    out: &'b mut OutlineHeadings,
}

fn walk_siblings<'a>(walk: &mut Walk<'a, '_>, first: &'a Object, depth: u32) {
    if depth > MAX_OUTLINE_DEPTH || walk.out.entries.len() >= MAX_OUTLINE_ITEMS {
        return;
    }
    let mut current = Some(first);
    let mut hops = 0usize;
    while let Some(obj) = current {
        hops += 1;
        if hops > MAX_OUTLINE_ITEMS || walk.out.entries.len() >= MAX_OUTLINE_ITEMS {
            break;
        }
        let Some(dict) = resolve_item(walk, obj) else {
            break;
        };
        emit_item(walk, dict, depth);
        current = dict.get(b"Next");
    }
}

fn resolve_item<'a>(walk: &mut Walk<'a, '_>, obj: &'a Object) -> Option<&'a Dictionary> {
    match obj {
        Object::Reference(id) => {
            if !walk.visited.insert(*id) {
                return None;
            }
            walk.doc.get_object(*id).and_then(Object::as_dict)
        }
        Object::Dictionary(dict) => Some(dict),
        other => walk.doc.deref(other).as_dict(),
    }
}

fn emit_item<'a>(walk: &mut Walk<'a, '_>, dict: &'a Dictionary, depth: u32) {
    let level = depth.clamp(1, 6) as u8;
    if let Some(title) = dict
        .get(b"Title")
        .and_then(|t| walk.doc.deref(t).as_string().map(decode_pdf_text_string))
    {
        let normalized = normalize_title(&title);
        if !normalized.is_empty() {
            let page =
                item_dest(walk.doc, dict).and_then(|d| dest_page(walk.doc, d, walk.page_index, 0));
            walk.out.entries.push(OutlineEntry {
                page,
                normalized,
                level,
            });
        }
    }
    if let Some(first) = dict.get(b"First") {
        walk_siblings(walk, first, depth.saturating_add(1));
    }
}

fn item_dest<'a>(doc: &'a Document<'a>, dict: &'a Dictionary) -> Option<&'a Object> {
    if let Some(dest) = dict.get(b"Dest") {
        return Some(dest);
    }
    let action = dict.get(b"A")?;
    let action = doc.deref(action).as_dict()?;
    match action.get(b"S").and_then(Object::as_name) {
        Some(b"GoTo") | None => action.get(b"D"),
        _ => None,
    }
}

fn dest_page(
    doc: &Document<'_>,
    dest: &Object,
    page_index: &HashMap<ObjectId, usize>,
    hops: u32,
) -> Option<usize> {
    if hops > MAX_DEST_HOPS {
        return None;
    }
    match dest {
        Object::Reference(id) => {
            let resolved = doc.get_object(*id)?;
            dest_page(doc, resolved, page_index, hops.saturating_add(1))
        }
        Object::Array(items) => page_from_dest_array(doc, items, page_index),
        Object::Dictionary(dict) => dict
            .get(b"D")
            .and_then(|d| dest_page(doc, d, page_index, hops.saturating_add(1))),
        Object::String(name) | Object::Name(name) => {
            named_dest(doc, name, page_index, hops.saturating_add(1))
        }
        _ => None,
    }
}

fn page_from_dest_array(
    doc: &Document<'_>,
    items: &[Object],
    page_index: &HashMap<ObjectId, usize>,
) -> Option<usize> {
    let first = items.first()?;
    match first {
        Object::Reference(id) => page_index.get(id).copied(),
        Object::Integer(n) if *n >= 0 => {
            let n = *n as usize;
            (n < doc.pages().len()).then_some(n)
        }
        other => match doc.deref(other) {
            Object::Integer(n) if *n >= 0 => {
                let n = *n as usize;
                (n < doc.pages().len()).then_some(n)
            }
            _ => None,
        },
    }
}

fn named_dest(
    doc: &Document<'_>,
    name: &[u8],
    page_index: &HashMap<ObjectId, usize>,
    hops: u32,
) -> Option<usize> {
    if hops > MAX_DEST_HOPS {
        return None;
    }
    let catalog = doc.catalog()?;
    if let Some(dests) = catalog.get(b"Dests") {
        if let Some(dict) = doc.deref(dests).as_dict() {
            if let Some(dest) = dict.get(name) {
                return dest_page(doc, dest, page_index, hops.saturating_add(1));
            }
        }
    }
    let names = catalog.get(b"Names").and_then(|n| doc.deref(n).as_dict())?;
    let dests = names.get(b"Dests")?;
    let mut visited = HashSet::new();
    lookup_name_tree(doc, dests, name, page_index, &mut visited, hops)
}

fn lookup_name_tree(
    doc: &Document<'_>,
    node: &Object,
    name: &[u8],
    page_index: &HashMap<ObjectId, usize>,
    visited: &mut HashSet<ObjectId>,
    hops: u32,
) -> Option<usize> {
    if hops > MAX_DEST_HOPS || visited.len() >= MAX_NAME_TREE_NODES {
        return None;
    }
    let dict = match node {
        Object::Reference(id) => {
            if !visited.insert(*id) {
                return None;
            }
            doc.get_object(*id)?.as_dict()?
        }
        other => other.as_dict().or_else(|| doc.deref(other).as_dict())?,
    };
    if let Some(names) = dict.get(b"Names").and_then(|n| doc.deref(n).as_array()) {
        let mut i = 0;
        while i + 1 < names.len() {
            let key = name_tree_key(doc, &names[i]);
            if key == Some(name) {
                return dest_page(doc, &names[i + 1], page_index, hops.saturating_add(1));
            }
            i += 2;
        }
    }
    let kids = dict.get(b"Kids").and_then(|k| doc.deref(k).as_array())?;
    for kid in kids {
        if visited.len() >= MAX_NAME_TREE_NODES {
            break;
        }
        if let Some(page) =
            lookup_name_tree(doc, kid, name, page_index, visited, hops.saturating_add(1))
        {
            return Some(page);
        }
    }
    None
}

fn name_tree_key<'a>(doc: &'a Document<'a>, obj: &'a Object) -> Option<&'a [u8]> {
    match doc.deref(obj) {
        Object::String(s) | Object::Name(s) => Some(s.as_slice()),
        _ => None,
    }
}

fn normalize_title(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut pending_space = false;
    for c in s.chars() {
        if c.is_whitespace() {
            pending_space = !out.is_empty();
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        for lower in c.to_lowercase() {
            out.push(lower);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdf::test_pdf::build_xref_pdf;
    use crate::pdf::Document;
    use crate::{convert_pdf_to_markdown, ConvertOptions};

    fn load(body: &str) -> Document<'static> {
        let bytes = Box::leak(build_xref_pdf(body.as_bytes()).into_boxed_slice());
        Document::load(bytes).expect("load")
    }

    fn convert(body: &str) -> String {
        let bytes = build_xref_pdf(body.as_bytes());
        convert_pdf_to_markdown(&bytes, &ConvertOptions::default())
            .expect("convert")
            .markdown
    }

    fn page_objects(catalog_extra: &str, contents: &str) -> String {
        format!(
            "\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R{catalog_extra}>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<</Font<</F1 5 0 R>>>>/MediaBox[0 0 200 200]/Contents 4 0 R>> endobj
4 0 obj <</Length {len}>>
stream
{contents}
endstream
endobj
5 0 obj <</Type/Font/Subtype/Type1/BaseFont/Helvetica>> endobj
",
            len = contents.len()
        )
    }

    #[test]
    fn empty_without_outlines() {
        let doc = load(
            "%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
",
        );
        assert!(parse(&doc).is_empty());
    }

    #[test]
    fn nested_items_with_page_dests() {
        let doc = load(
            "%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R/Outlines 10 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
10 0 obj <</Type/Outlines/First 11 0 R/Last 12 0 R/Count 2>> endobj
11 0 obj <</Title(Background)/Parent 10 0 R/First 12 0 R/Last 12 0 R/Next 99 0 R/Dest[3 0 R /Fit]>> endobj
12 0 obj <</Title(Data Collection)/Parent 11 0 R/Dest[3 0 R /Fit]>> endobj
",
        );
        let headings = parse(&doc);
        assert_eq!(headings.level_for(0, "Background"), Some(1));
        assert_eq!(headings.level_for(0, "  DATA   collection "), Some(2));
        assert_eq!(headings.level_for(0, "missing"), None);
        // Broken /Next does not invent siblings or hang.
        assert_eq!(headings.level_for(0, "Orphan"), None);
    }

    #[test]
    fn missing_dest_matches_any_page() {
        let doc = load(
            "%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R/Outlines 10 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R 4 0 R]/Count 2>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
4 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
10 0 obj <</Type/Outlines/First 11 0 R>> endobj
11 0 obj <</Title(No Dest Title)/Parent 10 0 R>> endobj
",
        );
        let headings = parse(&doc);
        assert_eq!(headings.level_for(0, "No Dest Title"), Some(1));
        assert_eq!(headings.level_for(1, "no dest title"), Some(1));
    }

    #[test]
    fn dest_page_constrains_match() {
        let doc = load(
            "%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R/Outlines 10 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R 4 0 R]/Count 2>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
4 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
10 0 obj <</Type/Outlines/First 11 0 R>> endobj
11 0 obj <</Title(Background)/Parent 10 0 R/Dest[3 0 R /Fit]>> endobj
",
        );
        let headings = parse(&doc);
        assert_eq!(headings.level_for(0, "Background"), Some(1));
        assert_eq!(headings.level_for(1, "Background"), None);
    }

    #[test]
    fn cycles_do_not_hang() {
        let doc = load(
            "%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R/Outlines 10 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
10 0 obj <</Type/Outlines/First 11 0 R>> endobj
11 0 obj <</Title(Loop)/Parent 10 0 R/Next 11 0 R/First 11 0 R/Dest[3 0 R /Fit]>> endobj
",
        );
        let headings = parse(&doc);
        assert_eq!(headings.level_for(0, "Loop"), Some(1));
        assert_eq!(headings.entries.len(), 1);
    }

    #[test]
    fn goto_action_and_named_dests() {
        let doc = load(
            "%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R/Outlines 10 0 R/Dests 20 0 R/Names 21 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
10 0 obj <</Type/Outlines/First 11 0 R>> endobj
11 0 obj <</Title(Via Action)/Parent 10 0 R/Next 12 0 R/A<</S/GoTo/D[3 0 R /XYZ 0 0 0]>>>> endobj
12 0 obj <</Title(Via Dests)/Parent 10 0 R/Next 13 0 R/Dest/sec.1>> endobj
13 0 obj <</Title(Via Names)/Parent 10 0 R/Dest(tree.1)>> endobj
20 0 obj <</sec.1[3 0 R /Fit]>> endobj
21 0 obj <</Dests 22 0 R>> endobj
22 0 obj <</Kids[23 0 R]>> endobj
23 0 obj <</Names[(tree.1)<</D[3 0 R /Fit]>>]>> endobj
",
        );
        let headings = parse(&doc);
        assert_eq!(headings.level_for(0, "Via Action"), Some(1));
        assert_eq!(headings.level_for(0, "Via Dests"), Some(1));
        assert_eq!(headings.level_for(0, "Via Names"), Some(1));
    }

    #[test]
    fn integer_page_dest_and_utf16_title() {
        let doc = load(
            "%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R/Outlines 10 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
10 0 obj <</Type/Outlines/First 11 0 R>> endobj
11 0 obj <</Title<FEFF00410042>/Parent 10 0 R/Dest[0 /Fit]>> endobj
",
        );
        let headings = parse(&doc);
        assert_eq!(headings.level_for(0, "AB"), Some(1));
    }

    #[test]
    fn nested_depth_clamps_at_h6() {
        let doc = load(
            "%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R/Outlines 10 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
10 0 obj <</Type/Outlines/First 11 0 R>> endobj
11 0 obj <</Title(L1)/First 12 0 R>> endobj
12 0 obj <</Title(L2)/First 13 0 R>> endobj
13 0 obj <</Title(L3)/First 14 0 R>> endobj
14 0 obj <</Title(L4)/First 15 0 R>> endobj
15 0 obj <</Title(L5)/First 16 0 R>> endobj
16 0 obj <</Title(L6)/First 17 0 R>> endobj
17 0 obj <</Title(L7)>> endobj
",
        );
        let headings = parse(&doc);
        assert_eq!(headings.level_for(0, "L1"), Some(1));
        assert_eq!(headings.level_for(0, "L6"), Some(6));
        assert_eq!(headings.level_for(0, "L7"), Some(6));
    }

    fn heading_lines(md: &str) -> Vec<&str> {
        md.lines().filter(|l| l.starts_with('#')).collect()
    }

    #[test]
    fn convert_uses_outline_depth_for_untagged_lines() {
        // Two-line preamble so title promotion cannot create a false H1.
        let contents = "\
BT /F1 12 Tf
1 0 0 1 50 740 Tm (Preamble line one that is long enough.) Tj
1 0 0 1 50 726 Tm (Preamble line two continues here.) Tj
1 0 0 1 50 680 Tm (Background) Tj
1 0 0 1 50 660 Tm (Data Collection) Tj
1 0 0 1 50 620 Tm (This is a paragraph of body text that should remain a paragraph.) Tj
ET";
        let body = format!(
            "{}
10 0 obj <</Type/Outlines/First 11 0 R/Last 11 0 R>> endobj
11 0 obj <</Title(Background)/Parent 10 0 R/First 12 0 R/Last 12 0 R/Dest[3 0 R /Fit]>> endobj
12 0 obj <</Title(Data Collection)/Parent 11 0 R/Dest[3 0 R /Fit]>> endobj
",
            page_objects("/Outlines 10 0 R", contents)
        );
        let md = convert(&body);
        let headings = heading_lines(&md);
        assert!(headings.contains(&"# Background"), "{md}");
        assert!(headings.contains(&"## Data Collection"), "{md}");
        assert!(
            md.contains("This is a paragraph of body text that should remain a paragraph."),
            "{md}"
        );
        assert!(!headings.iter().any(|h| h.contains("paragraph")), "{md}");
    }

    #[test]
    fn convert_matches_missing_dest_by_title() {
        let contents = "\
BT /F1 12 Tf
1 0 0 1 50 740 Tm (Preamble line one that is long enough.) Tj
1 0 0 1 50 726 Tm (Preamble line two continues here.) Tj
1 0 0 1 50 680 Tm (No Dest Title) Tj
1 0 0 1 50 640 Tm (This is a paragraph of body text that should remain a paragraph.) Tj
ET";
        let body = format!(
            "{}
10 0 obj <</Type/Outlines/First 11 0 R>> endobj
11 0 obj <</Title(No Dest Title)/Parent 10 0 R>> endobj
",
            page_objects("/Outlines 10 0 R", contents)
        );
        let md = convert(&body);
        assert!(heading_lines(&md).contains(&"# No Dest Title"), "{md}");
    }

    #[test]
    fn convert_tagged_heading_roles_win_over_outline() {
        let contents = "\
BT /F1 12 Tf /H1 <</MCID 0>> BDC
1 0 0 1 50 700 Tm (Background) Tj
EMC
1 0 0 1 50 650 Tm (This is a paragraph of body text that should remain a paragraph.) Tj
ET";
        let body = format!(
            "{}
6 0 obj <</Type/StructTreeRoot/K 7 0 R>> endobj
7 0 obj <</Type/StructElem/S/H2/Pg 3 0 R/K 0>> endobj
10 0 obj <</Type/Outlines/First 11 0 R>> endobj
11 0 obj <</Title(Background)/Parent 10 0 R/Dest[3 0 R /Fit]>> endobj
",
            page_objects("/StructTreeRoot 6 0 R/Outlines 10 0 R", contents)
        );
        let md = convert(&body);
        let headings = heading_lines(&md);
        assert!(headings.contains(&"## Background"), "{md}");
        assert!(!headings.contains(&"# Background"), "{md}");
    }

    #[test]
    fn convert_struct_tree_without_headings_still_uses_outline() {
        let contents = "\
BT /F1 12 Tf
1 0 0 1 50 740 Tm (Preamble line one that is long enough.) Tj
1 0 0 1 50 726 Tm (Preamble line two continues here.) Tj
1 0 0 1 50 680 Tm (Background) Tj
1 0 0 1 50 640 Tm (This is a paragraph of body text that should remain a paragraph.) Tj
ET";
        let body = format!(
            "{}
6 0 obj <</Type/StructTreeRoot/K 7 0 R>> endobj
7 0 obj <</Type/StructElem/S/P/Pg 3 0 R/K 0>> endobj
10 0 obj <</Type/Outlines/First 11 0 R>> endobj
11 0 obj <</Title(Background)/Parent 10 0 R/Dest[3 0 R /Fit]>> endobj
",
            page_objects("/StructTreeRoot 6 0 R/Outlines 10 0 R", contents)
        );
        let md = convert(&body);
        assert!(heading_lines(&md).contains(&"# Background"), "{md}");
    }

    #[test]
    fn convert_cycles_and_broken_links_still_emit() {
        let contents = "\
BT /F1 12 Tf
1 0 0 1 50 740 Tm (Preamble line one that is long enough.) Tj
1 0 0 1 50 726 Tm (Preamble line two continues here.) Tj
1 0 0 1 50 680 Tm (Loop) Tj
1 0 0 1 50 640 Tm (This is a paragraph of body text that should remain a paragraph.) Tj
ET";
        let body = format!(
            "{}
10 0 obj <</Type/Outlines/First 11 0 R>> endobj
11 0 obj <</Title(Loop)/Parent 10 0 R/Next 11 0 R/First 99 0 R/Dest[3 0 R /Fit]>> endobj
",
            page_objects("/Outlines 10 0 R", contents)
        );
        let md = convert(&body);
        assert!(heading_lines(&md).contains(&"# Loop"), "{md}");
    }

    #[test]
    fn convert_dest_page_does_not_mark_the_same_title_on_other_pages() {
        let page = |text: &str, content_id: u32| {
            let content = format!(
                "BT /F1 12 Tf
1 0 0 1 50 740 Tm (Preamble line one that is long enough.) Tj
1 0 0 1 50 726 Tm (Preamble line two continues here.) Tj
1 0 0 1 50 680 Tm ({text}) Tj
1 0 0 1 50 640 Tm (This is a paragraph of body text that should remain a paragraph.) Tj
ET"
            );
            format!(
                "{content_id} 0 obj <</Length {}>>\nstream\n{content}\nendstream\nendobj\n",
                content.len()
            )
        };
        let mut body = String::from(
            "\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R/Outlines 10 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R 6 0 R]/Count 2>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<</Font<</F1 5 0 R>>>>/MediaBox[0 0 200 200]/Contents 4 0 R>> endobj
5 0 obj <</Type/Font/Subtype/Type1/BaseFont/Helvetica>> endobj
6 0 obj <</Type/Page/Parent 2 0 R/Resources<</Font<</F1 5 0 R>>>>/MediaBox[0 0 200 200]/Contents 7 0 R>> endobj
10 0 obj <</Type/Outlines/First 11 0 R>> endobj
11 0 obj <</Title(Background)/Parent 10 0 R/Dest[3 0 R /Fit]>> endobj
",
        );
        body.push_str(&page("Background", 4));
        body.push_str(&page("Background", 7));
        let md = convert(&body);
        let headings = heading_lines(&md);
        assert_eq!(
            headings.iter().filter(|h| h.contains("Background")).count(),
            1,
            "{md}"
        );
        assert!(headings.contains(&"# Background"), "{md}");
        assert!(
            md.matches("Background").count() >= 2,
            "both pages still have the title text: {md}"
        );
    }

    #[test]
    fn normalize_title_collapses_whitespace_and_case() {
        assert_eq!(normalize_title("  Data   Collection\n"), "data collection");
        assert_eq!(normalize_title(""), "");
        assert_eq!(normalize_title("   "), "");
    }
}
