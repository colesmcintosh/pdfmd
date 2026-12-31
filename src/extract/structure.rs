//! Tagged-PDF structure tree → `(page index, MCID) → Role` and figure `/Alt`.

use std::collections::{HashMap, HashSet};

use crate::pdf::{Dictionary, Document, Object, ObjectId};

use super::parser::decode_pdf_text_string;

const MAX_STRUCT_NODES: usize = 65_536;
const MAX_STRUCT_DEPTH: u32 = 64;
const MAX_ROLE_MAP_HOPS: u32 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Heading(u8),
    Table,
    Tr,
    Th,
    Td,
    /// `/L` with 1-based nesting depth (outermost list is 1).
    List(u8),
    /// `/LI` with the 1-based depth of the enclosing `/L`.
    ListItem(u8),
}

pub type RoleMap = HashMap<(usize, u32), Role>;
/// Alternate text from `/Figure` structure elements, keyed like [`RoleMap`].
pub type AltMap = HashMap<(usize, u32), String>;

/// Walk `/StructTreeRoot` and map marked-content IDs to their nearest role.
#[cfg(test)]
pub fn role_map(doc: &Document<'_>) -> RoleMap {
    structure_maps(doc).0
}

/// Roles plus `/Figure` `/Alt` strings, collected in one structure-tree walk.
pub fn structure_maps(doc: &Document<'_>) -> (RoleMap, AltMap) {
    let mut roles = RoleMap::new();
    let mut alts = AltMap::new();
    let Some(catalog) = doc.catalog() else {
        return (roles, alts);
    };
    let Some(root) = catalog.get(b"StructTreeRoot") else {
        return (roles, alts);
    };
    let page_index: HashMap<ObjectId, usize> = doc
        .pages()
        .iter()
        .enumerate()
        .map(|(i, id)| (*id, i))
        .collect();
    let pdf_role_map = load_pdf_role_map(doc, root);
    let mut visited = HashSet::new();
    let mut walk = Walk {
        doc,
        page_index: &page_index,
        pdf_role_map: &pdf_role_map,
        out: &mut roles,
        alts: &mut alts,
        visited: &mut visited,
    };
    walk_kid(&mut walk, root, None, None, None, 0, 0);
    (roles, alts)
}

struct Walk<'a, 'b> {
    doc: &'a Document<'a>,
    page_index: &'a HashMap<ObjectId, usize>,
    pdf_role_map: &'a HashMap<Vec<u8>, Vec<u8>>,
    out: &'b mut RoleMap,
    alts: &'b mut AltMap,
    visited: &'b mut HashSet<ObjectId>,
}

/// `/RoleMap` remaps non-standard structure type names onto standard roles.
fn load_pdf_role_map(doc: &Document<'_>, root: &Object) -> HashMap<Vec<u8>, Vec<u8>> {
    let mut out = HashMap::new();
    let Some(dict) = doc.deref(root).as_dict() else {
        return out;
    };
    let Some(role_map) = dict.get(b"RoleMap") else {
        return out;
    };
    let Some(map) = doc.deref(role_map).as_dict() else {
        return out;
    };
    for (from, to) in map.iter() {
        if let Some(name) = doc.deref(to).as_name() {
            out.insert(from.to_vec(), name.to_vec());
        }
    }
    out
}

fn is_known_struct_name(name: &[u8]) -> bool {
    parse_role(name).is_some() || name == b"L" || name == b"LI" || name == b"Figure"
}

/// Keep standard names; otherwise follow `/RoleMap`, including short chains.
fn resolve_struct_name<'a>(
    name: &'a [u8],
    pdf_role_map: &'a HashMap<Vec<u8>, Vec<u8>>,
) -> &'a [u8] {
    if is_known_struct_name(name) {
        return name;
    }
    let mut current = name;
    for _ in 0..MAX_ROLE_MAP_HOPS {
        let Some(next) = pdf_role_map.get(current) else {
            break;
        };
        if next.as_slice() == current {
            break;
        }
        current = next.as_slice();
        if is_known_struct_name(current) {
            break;
        }
    }
    current
}

fn walk_kid(
    walk: &mut Walk<'_, '_>,
    obj: &Object,
    page: Option<usize>,
    role: Option<Role>,
    alt: Option<&str>,
    depth: u32,
    list_depth: u8,
) {
    if depth > MAX_STRUCT_DEPTH || walk.visited.len() > MAX_STRUCT_NODES {
        return;
    }
    let resolved = match obj {
        Object::Reference(id) => {
            if !walk.visited.insert(*id) {
                return;
            }
            match walk.doc.get_object(*id) {
                Some(o) => o,
                None => return,
            }
        }
        other => other,
    };
    match resolved {
        Object::Integer(n) if *n >= 0 => {
            record_mcid(walk, page, *n, role, alt);
        }
        Object::Array(items) => {
            for item in items {
                walk_kid(
                    walk,
                    item,
                    page,
                    role,
                    alt,
                    depth.saturating_add(1),
                    list_depth,
                );
            }
        }
        Object::Dictionary(dict) => {
            if dict.get(b"Type").and_then(Object::as_name) == Some(b"MCR".as_slice()) {
                let page = dict
                    .get(b"Pg")
                    .and_then(Object::as_reference)
                    .and_then(|id| walk.page_index.get(&id).copied())
                    .or(page);
                if let Some(mcid) = dict.get(b"MCID").and_then(Object::as_integer) {
                    record_mcid(walk, page, mcid, role, alt);
                }
                return;
            }
            walk_elem(
                walk,
                dict,
                page,
                role,
                alt,
                depth.saturating_add(1),
                list_depth,
            );
        }
        _ => {}
    }
}

fn record_mcid(
    walk: &mut Walk<'_, '_>,
    page: Option<usize>,
    mcid: i64,
    role: Option<Role>,
    alt: Option<&str>,
) {
    if mcid < 0 {
        return;
    }
    let Some(p) = page else {
        return;
    };
    let key = (p, mcid as u32);
    if let Some(r) = role {
        walk.out.entry(key).or_insert(r);
    }
    if let Some(text) = alt {
        walk.alts.entry(key).or_insert_with(|| text.to_string());
    }
}

fn walk_elem(
    walk: &mut Walk<'_, '_>,
    dict: &Dictionary,
    page: Option<usize>,
    parent_role: Option<Role>,
    parent_alt: Option<&str>,
    depth: u32,
    parent_list_depth: u8,
) {
    if depth > MAX_STRUCT_DEPTH || walk.visited.len() > MAX_STRUCT_NODES {
        return;
    }
    let page = dict
        .get(b"Pg")
        .and_then(Object::as_reference)
        .and_then(|id| walk.page_index.get(&id).copied())
        .or(page);
    let name = dict
        .get(b"S")
        .and_then(Object::as_name)
        .map(|n| resolve_struct_name(n, walk.pdf_role_map));
    let list_depth = if name == Some(b"L".as_slice()) {
        parent_list_depth.saturating_add(1).max(1)
    } else {
        parent_list_depth
    };
    let role = match name {
        Some(b"L") => Some(Role::List(list_depth.max(1))),
        Some(b"LI") => Some(Role::ListItem(list_depth.max(1))),
        Some(n) => parse_role(n).or(parent_role),
        None => parent_role,
    };
    let owned_alt;
    let alt = if name == Some(b"Figure".as_slice()) {
        owned_alt = struct_elem_alt(walk.doc, dict);
        owned_alt.as_deref()
    } else {
        parent_alt
    };
    let Some(kids) = dict.get(b"K") else {
        return;
    };
    walk_kid(
        walk,
        kids,
        page,
        role,
        alt,
        depth.saturating_add(1),
        list_depth,
    );
}

fn struct_elem_alt(doc: &Document<'_>, dict: &Dictionary) -> Option<String> {
    dict.get(b"Alt")
        .and_then(|obj| doc.deref(obj).as_string())
        .map(decode_pdf_text_string)
}

fn parse_role(name: &[u8]) -> Option<Role> {
    if let Some(level) = heading_level_from_name(name) {
        return Some(Role::Heading(level));
    }
    Some(match name {
        b"Table" => Role::Table,
        b"TR" => Role::Tr,
        b"TH" => Role::Th,
        b"TD" => Role::Td,
        b"L" => Role::List(1),
        b"LI" => Role::ListItem(1),
        _ => return None,
    })
}

/// Standard `/H` `/H1`–`/H6`, plus producer names such as LibreOffice `/Heading 1`.
fn heading_level_from_name(name: &[u8]) -> Option<u8> {
    Some(match name {
        b"H" | b"Title" | b"Heading" => 1,
        b"H1" | b"Heading1" | b"Heading 1" => 1,
        b"H2" | b"Heading2" | b"Heading 2" => 2,
        b"H3" | b"Heading3" | b"Heading 3" => 3,
        b"H4" | b"Heading4" | b"Heading 4" => 4,
        b"H5" | b"Heading5" | b"Heading 5" => 5,
        b"H6" | b"Heading6" | b"Heading 6" => 6,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdf::test_pdf::build_xref_pdf;
    use crate::pdf::Document;

    #[test]
    fn empty_without_struct_tree() {
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
";
        let bytes = build_xref_pdf(pdf);
        let doc = Document::load(&bytes).unwrap();
        assert!(role_map(&doc).is_empty());
    }

    #[test]
    fn maps_heading_mcid_and_mcr_table_cell() {
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R/StructTreeRoot 5 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
5 0 obj <</Type/StructTreeRoot/K[6 0 R 7 0 R]>> endobj
6 0 obj <</Type/StructElem/S/H1/Pg 3 0 R/K 0>> endobj
7 0 obj <</Type/StructElem/S/Table/K 8 0 R>> endobj
8 0 obj <</Type/StructElem/S/TD/K<</Type/MCR/Pg 3 0 R/MCID 2>>>> endobj
";
        let bytes = build_xref_pdf(pdf);
        let doc = Document::load(&bytes).unwrap();
        let map = role_map(&doc);
        assert_eq!(map.get(&(0, 0)), Some(&Role::Heading(1)));
        assert_eq!(map.get(&(0, 2)), Some(&Role::Td));
    }

    #[test]
    fn ignores_cycles_and_unknown_roles() {
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R/StructTreeRoot 5 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
5 0 obj <</Type/StructTreeRoot/K 6 0 R>> endobj
6 0 obj <</Type/StructElem/S/P/K[6 0 R 1]>> endobj
";
        let bytes = build_xref_pdf(pdf);
        let doc = Document::load(&bytes).unwrap();
        assert!(role_map(&doc).is_empty());
    }

    #[test]
    fn parse_role_covers_standard_names() {
        assert_eq!(parse_role(b"H2"), Some(Role::Heading(2)));
        assert_eq!(parse_role(b"H3"), Some(Role::Heading(3)));
        assert_eq!(parse_role(b"H4"), Some(Role::Heading(4)));
        assert_eq!(parse_role(b"H5"), Some(Role::Heading(5)));
        assert_eq!(parse_role(b"H6"), Some(Role::Heading(6)));
        assert_eq!(parse_role(b"H"), Some(Role::Heading(1)));
        assert_eq!(parse_role(b"Title"), Some(Role::Heading(1)));
        assert_eq!(parse_role(b"Heading"), Some(Role::Heading(1)));
        assert_eq!(parse_role(b"Heading 1"), Some(Role::Heading(1)));
        assert_eq!(parse_role(b"Heading2"), Some(Role::Heading(2)));
        assert_eq!(parse_role(b"Heading 6"), Some(Role::Heading(6)));
        assert_eq!(parse_role(b"Table"), Some(Role::Table));
        assert_eq!(parse_role(b"TR"), Some(Role::Tr));
        assert_eq!(parse_role(b"TH"), Some(Role::Th));
        assert_eq!(parse_role(b"L"), Some(Role::List(1)));
        assert_eq!(parse_role(b"LI"), Some(Role::ListItem(1)));
        assert_eq!(parse_role(b"P"), None);
        assert_eq!(parse_role(b"Chapter"), None);
    }

    #[test]
    fn heading_space_name_maps_mcid() {
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R/StructTreeRoot 5 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
5 0 obj <</Type/StructTreeRoot/K 6 0 R>> endobj
6 0 obj <</Type/StructElem/S/Heading#201/Pg 3 0 R/K 0>> endobj
";
        let bytes = build_xref_pdf(pdf);
        let doc = Document::load(&bytes).unwrap();
        assert_eq!(role_map(&doc).get(&(0, 0)), Some(&Role::Heading(1)));
    }

    #[test]
    fn rolemap_maps_custom_tag_to_heading() {
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R/StructTreeRoot 5 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
5 0 obj <</Type/StructTreeRoot/RoleMap<</Chapter/H1/SectHead/H2>>/K[6 0 R 7 0 R]>> endobj
6 0 obj <</Type/StructElem/S/Chapter/Pg 3 0 R/K 0>> endobj
7 0 obj <</Type/StructElem/S/SectHead/Pg 3 0 R/K 1>> endobj
";
        let bytes = build_xref_pdf(pdf);
        let doc = Document::load(&bytes).unwrap();
        let map = role_map(&doc);
        assert_eq!(map.get(&(0, 0)), Some(&Role::Heading(1)));
        assert_eq!(map.get(&(0, 1)), Some(&Role::Heading(2)));
    }

    #[test]
    fn rolemap_follows_chain_and_indirect_dict() {
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R/StructTreeRoot 5 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
5 0 obj <</Type/StructTreeRoot/RoleMap 8 0 R/K 6 0 R>> endobj
6 0 obj <</Type/StructElem/S/Chapter/Pg 3 0 R/K 0>> endobj
8 0 obj <</Chapter/Section/Section/H3>> endobj
";
        let bytes = build_xref_pdf(pdf);
        let doc = Document::load(&bytes).unwrap();
        assert_eq!(role_map(&doc).get(&(0, 0)), Some(&Role::Heading(3)));
    }

    #[test]
    fn rolemap_cycle_does_not_hang() {
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R/StructTreeRoot 5 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
5 0 obj <</Type/StructTreeRoot/RoleMap<</Foo/Bar/Bar/Foo>>/K 6 0 R>> endobj
6 0 obj <</Type/StructElem/S/Foo/Pg 3 0 R/K 0>> endobj
";
        let bytes = build_xref_pdf(pdf);
        let doc = Document::load(&bytes).unwrap();
        assert!(role_map(&doc).is_empty());
    }

    #[test]
    fn heading_name_is_kept_when_rolemap_points_at_paragraph() {
        // LibreOffice maps /Heading 1 to /P; the original heading name still wins.
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R/StructTreeRoot 5 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
5 0 obj <</Type/StructTreeRoot/RoleMap<</Heading#201/P>>/K 6 0 R>> endobj
6 0 obj <</Type/StructElem/S/Heading#201/Pg 3 0 R/K 0>> endobj
";
        let bytes = build_xref_pdf(pdf);
        let doc = Document::load(&bytes).unwrap();
        assert_eq!(role_map(&doc).get(&(0, 0)), Some(&Role::Heading(1)));
    }

    #[test]
    fn rolemap_maps_custom_list_tag() {
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R/StructTreeRoot 5 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
5 0 obj <</Type/StructTreeRoot/RoleMap<</BulletList/L/BulletItem/LI>>/K 6 0 R>> endobj
6 0 obj <</Type/StructElem/S/BulletList/Pg 3 0 R/K 7 0 R>> endobj
7 0 obj <</Type/StructElem/S/BulletItem/Pg 3 0 R/K 0>> endobj
";
        let bytes = build_xref_pdf(pdf);
        let doc = Document::load(&bytes).unwrap();
        assert_eq!(role_map(&doc).get(&(0, 0)), Some(&Role::ListItem(1)));
    }

    #[test]
    fn rolemap_self_loop_missing_object_and_negative_mcid_are_ignored() {
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R/StructTreeRoot 5 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
5 0 obj <</Type/StructTreeRoot/RoleMap<</Foo/Foo>>/K[6 0 R 99 0 R 7 0 R]>> endobj
6 0 obj <</Type/StructElem/S/Foo/Pg 3 0 R/K 0>> endobj
7 0 obj <</Type/StructElem/S/H2/Pg 3 0 R/K<</Type/MCR/Pg 3 0 R/MCID -1>>>> endobj
";
        let bytes = build_xref_pdf(pdf);
        let doc = Document::load(&bytes).unwrap();
        assert!(role_map(&doc).is_empty());
    }

    #[test]
    fn mcr_inherits_page_from_parent_and_heading3_names() {
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R/StructTreeRoot 5 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
5 0 obj <</Type/StructTreeRoot/K 6 0 R>> endobj
6 0 obj <</Type/StructElem/S/Heading#203/Pg 3 0 R/K<</Type/MCR/MCID 4>>>> endobj
";
        let bytes = build_xref_pdf(pdf);
        let doc = Document::load(&bytes).unwrap();
        assert_eq!(role_map(&doc).get(&(0, 4)), Some(&Role::Heading(3)));
    }

    #[test]
    fn nested_list_roles_carry_depth() {
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R/StructTreeRoot 5 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
5 0 obj <</Type/StructTreeRoot/K 6 0 R>> endobj
6 0 obj <</Type/StructElem/S/L/Pg 3 0 R/K[7 0 R 8 0 R]>> endobj
7 0 obj <</Type/StructElem/S/LI/Pg 3 0 R/K 0>> endobj
8 0 obj <</Type/StructElem/S/LI/Pg 3 0 R/K[9 0 R 10 0 R]>> endobj
9 0 obj <</Type/StructElem/S/L/Pg 3 0 R/K 11 0 R>> endobj
10 0 obj <</Type/StructElem/S/P/Pg 3 0 R/K 1>> endobj
11 0 obj <</Type/StructElem/S/LI/Pg 3 0 R/K 2>> endobj
";
        let bytes = build_xref_pdf(pdf);
        let doc = Document::load(&bytes).unwrap();
        let map = role_map(&doc);
        assert_eq!(map.get(&(0, 0)), Some(&Role::ListItem(1)));
        assert_eq!(map.get(&(0, 1)), Some(&Role::ListItem(1)));
        assert_eq!(map.get(&(0, 2)), Some(&Role::ListItem(2)));
    }

    fn figure_alts_of(pdf: &[u8]) -> AltMap {
        let bytes = build_xref_pdf(pdf);
        let doc = Document::load(&bytes).unwrap();
        structure_maps(&doc).1
    }

    #[test]
    fn figure_alt_maps_mcid_and_mcr_kids() {
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R/StructTreeRoot 5 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
5 0 obj <</Type/StructTreeRoot/K[6 0 R 7 0 R]>> endobj
6 0 obj <</Type/StructElem/S/Figure/Alt (a cat)/Pg 3 0 R/K 0>> endobj
7 0 obj <</Type/StructElem/S/Figure/Alt (via mcr)/K<</Type/MCR/Pg 3 0 R/MCID 2>>>> endobj
";
        let alts = figure_alts_of(pdf);
        assert_eq!(alts.get(&(0, 0)).map(String::as_str), Some("a cat"));
        assert_eq!(alts.get(&(0, 2)).map(String::as_str), Some("via mcr"));
    }

    #[test]
    fn figure_without_or_empty_alt_is_empty_or_missing() {
        let missing = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R/StructTreeRoot 5 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
5 0 obj <</Type/StructTreeRoot/K 6 0 R>> endobj
6 0 obj <</Type/StructElem/S/Figure/Pg 3 0 R/K 0>> endobj
";
        assert!(figure_alts_of(missing).is_empty());

        let empty = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R/StructTreeRoot 5 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
5 0 obj <</Type/StructTreeRoot/K 6 0 R>> endobj
6 0 obj <</Type/StructElem/S/Figure/Alt()/Pg 3 0 R/K 0>> endobj
";
        assert_eq!(
            figure_alts_of(empty).get(&(0, 0)).map(String::as_str),
            Some("")
        );
    }

    #[test]
    fn one_figure_alt_covers_several_image_mcids() {
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R/StructTreeRoot 5 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
5 0 obj <</Type/StructTreeRoot/K 6 0 R>> endobj
6 0 obj <</Type/StructElem/S/Figure/Alt (pair)/Pg 3 0 R/K[0 1]>> endobj
";
        let alts = figure_alts_of(pdf);
        assert_eq!(alts.get(&(0, 0)).map(String::as_str), Some("pair"));
        assert_eq!(alts.get(&(0, 1)).map(String::as_str), Some("pair"));
    }

    #[test]
    fn non_figure_alt_is_ignored_and_rolemap_figure_is_kept() {
        let paragraph = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R/StructTreeRoot 5 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
5 0 obj <</Type/StructTreeRoot/K 6 0 R>> endobj
6 0 obj <</Type/StructElem/S/P/Alt (not a figure)/Pg 3 0 R/K 0>> endobj
";
        assert!(figure_alts_of(paragraph).is_empty());

        let mapped = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R/StructTreeRoot 5 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
5 0 obj <</Type/StructTreeRoot/RoleMap<</Photo/Figure>>/K 6 0 R>> endobj
6 0 obj <</Type/StructElem/S/Photo/Alt (mapped)/Pg 3 0 R/K 0>> endobj
";
        assert_eq!(
            figure_alts_of(mapped).get(&(0, 0)).map(String::as_str),
            Some("mapped")
        );
    }

    #[test]
    fn figure_alt_decodes_utf16_and_indirect_string() {
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R/StructTreeRoot 5 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
5 0 obj <</Type/StructTreeRoot/K[6 0 R 7 0 R]>> endobj
6 0 obj <</Type/StructElem/S/Figure/Alt<FEFF0041006C0074>/Pg 3 0 R/K 0>> endobj
7 0 obj <</Type/StructElem/S/Figure/Alt 8 0 R/Pg 3 0 R/K 1>> endobj
8 0 obj (indirect) endobj
";
        let alts = figure_alts_of(pdf);
        assert_eq!(alts.get(&(0, 0)).map(String::as_str), Some("Alt"));
        assert_eq!(alts.get(&(0, 1)).map(String::as_str), Some("indirect"));
    }
}
