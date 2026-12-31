//! Minimal TrueType / OpenType table reader.
//!
//! Recovers GID → Unicode from the `cmap` table so Identity-encoded CID
//! fonts can emit text without a ToUnicode map. Only the tables needed
//! for that reverse lookup are parsed.

use std::collections::HashMap;

use super::encoding::BaseEncoding;
use super::glyphs::glyph_to_string;

const MAX_CMAP_MAPPINGS: usize = 0x20000;
const MAX_TABLES: usize = 64;

/// Reverse `cmap`: glyph id → Unicode text. Empty when the program has no
/// usable Unicode (or Mac Roman) cmap.
pub fn gid_to_unicode(data: &[u8]) -> HashMap<u32, String> {
    let Some(cmap) = table(data, b"cmap") else {
        return HashMap::new();
    };
    reverse_cmap(cmap)
}

/// Locate an sfnt table by tag. `None` if `data` is not an sfnt or the
/// table is missing / truncated.
pub fn table<'a>(data: &'a [u8], tag: &[u8; 4]) -> Option<&'a [u8]> {
    if data.len() < 12 {
        return None;
    }
    let magic = &data[0..4];
    if magic != [0x00, 0x01, 0x00, 0x00] && magic != b"OTTO" && magic != b"true" && magic != b"typ1"
    {
        return None;
    }
    let num_tables = read_u16(data, 4)? as usize;
    if num_tables == 0 || num_tables > MAX_TABLES {
        return None;
    }
    let mut offset = 12;
    for _ in 0..num_tables {
        let entry = data.get(offset..offset + 16)?;
        offset += 16;
        if &entry[0..4] != tag {
            continue;
        }
        let start = read_u32(entry, 8)? as usize;
        let len = read_u32(entry, 12)? as usize;
        return data.get(start..start.checked_add(len)?);
    }
    None
}

fn reverse_cmap(cmap: &[u8]) -> HashMap<u32, String> {
    let Some(num) = read_u16(cmap, 2) else {
        return HashMap::new();
    };
    let mut best: Option<(u8, &[u8])> = None;
    for i in 0..num as usize {
        let Some(rec) = i.checked_mul(8).and_then(|n| n.checked_add(4)) else {
            break;
        };
        let Some(platform) = read_u16(cmap, rec) else {
            break;
        };
        let Some(encoding) = read_u16(cmap, rec.saturating_add(2)) else {
            break;
        };
        let Some(offset) = read_u32(cmap, rec.saturating_add(4)) else {
            break;
        };
        let Some(sub) = cmap.get(offset as usize..) else {
            continue;
        };
        let rank = cmap_rank(platform, encoding);
        if rank == 0 {
            continue;
        }
        if best.map(|(r, _)| rank > r).unwrap_or(true) {
            best = Some((rank, sub));
        }
    }
    let Some((rank, sub)) = best else {
        return HashMap::new();
    };
    let mac_roman = rank == 1;
    let mut gid_char: HashMap<u32, char> = HashMap::new();
    visit_cmap(sub, |code, gid| {
        if gid == 0 {
            return;
        }
        let Some(ch) = scalar_from_cmap(code, mac_roman) else {
            return;
        };
        gid_char
            .entry(gid)
            .and_modify(|prev| {
                if better_scalar(ch, *prev) {
                    *prev = ch;
                }
            })
            .or_insert(ch);
    });
    gid_char
        .into_iter()
        .map(|(gid, ch)| (gid, ch.to_string()))
        .collect()
}

/// Higher is better. 0 means skip (symbol / unknown).
fn cmap_rank(platform: u16, encoding: u16) -> u8 {
    match (platform, encoding) {
        (3, 10) | (0, 4) | (0, 6) => 4,                  // UCS-4
        (3, 1) | (0, 3) | (0, 2) | (0, 1) | (0, 0) => 3, // BMP Unicode
        (1, 0) => 1,                                     // Mac Roman
        _ => 0,
    }
}

fn scalar_from_cmap(code: u32, mac_roman: bool) -> Option<char> {
    if mac_roman {
        if code > 0xFF {
            return None;
        }
        let name = BaseEncoding::MacRoman.glyph(code as u8)?;
        let text = glyph_to_string(name)?;
        let mut chars = text.chars();
        let ch = chars.next()?;
        return chars.next().is_none().then_some(ch);
    }
    let ch = char::from_u32(code)?;
    if ch.is_control() {
        return None;
    }
    Some(ch)
}

fn better_scalar(candidate: char, current: char) -> bool {
    let cand_pua = is_pua(candidate);
    let cur_pua = is_pua(current);
    if cand_pua != cur_pua {
        return cur_pua;
    }
    candidate < current
}

fn is_pua(ch: char) -> bool {
    matches!(ch, '\u{E000}'..='\u{F8FF}')
}

fn visit_cmap(sub: &[u8], mut emit: impl FnMut(u32, u32)) {
    let Some(format) = read_u16(sub, 0) else {
        return;
    };
    match format {
        0 => visit_format0(sub, &mut emit),
        4 => visit_format4(sub, &mut emit),
        6 => visit_format6(sub, &mut emit),
        12 => visit_format12(sub, &mut emit),
        _ => {}
    }
}

fn visit_format0(sub: &[u8], emit: &mut impl FnMut(u32, u32)) {
    let Some(glyphs) = sub.get(6..262) else {
        return;
    };
    for (code, &gid) in glyphs.iter().enumerate() {
        emit(code as u32, gid as u32);
    }
}

fn visit_format6(sub: &[u8], emit: &mut impl FnMut(u32, u32)) {
    let Some(first) = read_u16(sub, 6) else {
        return;
    };
    let Some(count) = read_u16(sub, 8) else {
        return;
    };
    for i in 0..count as usize {
        let Some(pos) = i.checked_mul(2).and_then(|n| n.checked_add(10)) else {
            break;
        };
        let Some(gid) = read_u16(sub, pos) else {
            break;
        };
        let Some(code) = (first as u32).checked_add(i as u32) else {
            break;
        };
        emit(code, gid as u32);
    }
}

fn visit_format4(sub: &[u8], emit: &mut impl FnMut(u32, u32)) {
    let Some(seg_x2) = read_u16(sub, 6) else {
        return;
    };
    let seg_count = (seg_x2 / 2) as usize;
    if seg_count == 0 {
        return;
    }
    let end_base = 14;
    let start_base = end_base + seg_count * 2 + 2;
    let delta_base = start_base + seg_count * 2;
    let range_base = delta_base + seg_count * 2;
    let mut emitted = 0usize;
    for i in 0..seg_count {
        let Some(end) = read_u16(sub, end_base + i * 2) else {
            return;
        };
        let Some(start) = read_u16(sub, start_base + i * 2) else {
            return;
        };
        let Some(delta) = read_u16(sub, delta_base + i * 2) else {
            return;
        };
        let Some(range_off) = read_u16(sub, range_base + i * 2) else {
            return;
        };
        if start > end {
            continue;
        }
        for code in start..=end {
            if emitted >= MAX_CMAP_MAPPINGS {
                return;
            }
            if code == 0xFFFF {
                continue;
            }
            let gid = if range_off == 0 {
                (code.wrapping_add(delta)) as u32
            } else {
                // Spec: glyphId = *(idRangeOffset[i]/2 + (c - start) + &idRangeOffset[i])
                let range_pos = range_base + i * 2;
                let glyph_pos = range_pos
                    .saturating_add(range_off as usize)
                    .saturating_add((code - start) as usize * 2);
                let Some(raw) = read_u16(sub, glyph_pos) else {
                    continue;
                };
                if raw == 0 {
                    continue;
                }
                raw.wrapping_add(delta) as u32
            };
            if gid != 0 {
                emit(code as u32, gid);
                emitted += 1;
            }
        }
    }
}

fn visit_format12(sub: &[u8], emit: &mut impl FnMut(u32, u32)) {
    let Some(n_groups) = read_u32(sub, 12) else {
        return;
    };
    // Each group is 12 bytes after the 16-byte header. Cap the declared
    // count so a hostile nGroups cannot walk billions of missing records.
    let max_groups = sub.len().saturating_sub(16) / 12;
    let n_groups = (n_groups as usize).min(max_groups);
    let mut emitted = 0usize;
    for i in 0..n_groups {
        let Some(base) = i.checked_mul(12).and_then(|n| n.checked_add(16)) else {
            return;
        };
        let (Some(start), Some(end), Some(start_gid)) = (
            read_u32(sub, base),
            read_u32(sub, base.saturating_add(4)),
            read_u32(sub, base.saturating_add(8)),
        ) else {
            return;
        };
        if end < start {
            continue;
        }
        let span = (end - start) as u64;
        if span >= MAX_CMAP_MAPPINGS as u64 {
            continue;
        }
        for offset in 0..=(end - start) {
            if emitted >= MAX_CMAP_MAPPINGS {
                return;
            }
            // `start` / `start_gid` are attacker-controlled u32s; adding
            // `offset` panics in debug when either is near u32::MAX.
            let (Some(code), Some(gid)) =
                (start.checked_add(offset), start_gid.checked_add(offset))
            else {
                break;
            };
            emit(code, gid);
            emitted += 1;
        }
    }
}

fn read_u16(data: &[u8], offset: usize) -> Option<u16> {
    let bytes = data.get(offset..offset + 2)?;
    Some(u16::from_be_bytes([bytes[0], bytes[1]]))
}

fn read_u32(data: &[u8], offset: usize) -> Option<u32> {
    let bytes = data.get(offset..offset + 4)?;
    Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

#[cfg(test)]
pub(crate) fn minimal_ttf(mappings: &[(u16, u16)]) -> Vec<u8> {
    // One format-4 cmap with an identity-delta segment per mapping, plus
    // the required 0xFFFF terminator segment.
    let mut segs: Vec<(u16, u16)> = mappings.to_vec();
    segs.sort_unstable_by_key(|&(code, _)| code);
    segs.push((0xFFFF, 0));
    let seg_count = segs.len();
    let mut cmap_sub = Vec::new();
    cmap_sub.extend_from_slice(&4u16.to_be_bytes()); // format
    let length_pos = cmap_sub.len();
    cmap_sub.extend_from_slice(&0u16.to_be_bytes()); // length patched later
    cmap_sub.extend_from_slice(&0u16.to_be_bytes()); // language
    cmap_sub.extend_from_slice(&(seg_count as u16 * 2).to_be_bytes());
    cmap_sub.extend_from_slice(&0u16.to_be_bytes()); // searchRange
    cmap_sub.extend_from_slice(&0u16.to_be_bytes()); // entrySelector
    cmap_sub.extend_from_slice(&0u16.to_be_bytes()); // rangeShift
    for &(code, _) in &segs {
        cmap_sub.extend_from_slice(&code.to_be_bytes());
    }
    cmap_sub.extend_from_slice(&0u16.to_be_bytes()); // reservedPad
    for &(code, _) in &segs {
        cmap_sub.extend_from_slice(&code.to_be_bytes());
    }
    for &(code, gid) in &segs {
        let delta = gid.wrapping_sub(code);
        cmap_sub.extend_from_slice(&delta.to_be_bytes());
    }
    for _ in &segs {
        cmap_sub.extend_from_slice(&0u16.to_be_bytes());
    }
    let len = cmap_sub.len() as u16;
    cmap_sub[length_pos..length_pos + 2].copy_from_slice(&len.to_be_bytes());

    let mut cmap = Vec::new();
    cmap.extend_from_slice(&0u16.to_be_bytes()); // version
    cmap.extend_from_slice(&1u16.to_be_bytes()); // numTables
    cmap.extend_from_slice(&3u16.to_be_bytes()); // platform Windows
    cmap.extend_from_slice(&1u16.to_be_bytes()); // encoding Unicode BMP
    cmap.extend_from_slice(&12u32.to_be_bytes()); // offset to subtable
    cmap.extend_from_slice(&cmap_sub);

    pack_sfnt(b"\x00\x01\x00\x00", &[(b"cmap", cmap)])
}

#[cfg(test)]
pub(crate) fn pack_sfnt(magic: &[u8; 4], tables: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
    let num = tables.len() as u16;
    let mut out = Vec::new();
    out.extend_from_slice(magic);
    out.extend_from_slice(&num.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    let mut offset = 12 + tables.len() * 16;
    let mut payloads = Vec::new();
    for (tag, payload) in tables {
        out.extend_from_slice(*tag);
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&(offset as u32).to_be_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        payloads.push(payload);
        offset += payload.len();
        while offset % 4 != 0 {
            offset += 1;
        }
    }
    for payload in payloads {
        out.extend_from_slice(payload);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reverse_format4_cmap() {
        let ttf = minimal_ttf(&[(0x41, 1), (0x42, 2)]);
        let map = gid_to_unicode(&ttf);
        assert_eq!(map.get(&1).map(String::as_str), Some("A"));
        assert_eq!(map.get(&2).map(String::as_str), Some("B"));
        assert!(!map.contains_key(&0));
    }

    #[test]
    fn table_rejects_non_sfnt_and_missing_tag() {
        assert!(table(b"not a font!!!!", b"cmap").is_none());
        let ttf = minimal_ttf(&[(0x41, 1)]);
        assert!(table(&ttf, b"glyf").is_none());
        assert!(table(&ttf, b"cmap").is_some());
    }

    #[test]
    fn format0_and_mac_roman_cmap() {
        let mut sub = vec![0u8; 262];
        sub[0..2].copy_from_slice(&0u16.to_be_bytes());
        sub[2..4].copy_from_slice(&262u16.to_be_bytes());
        sub[6 + 0x41] = 3;
        let mut cmap = Vec::new();
        cmap.extend_from_slice(&0u16.to_be_bytes());
        cmap.extend_from_slice(&1u16.to_be_bytes());
        cmap.extend_from_slice(&1u16.to_be_bytes()); // Mac
        cmap.extend_from_slice(&0u16.to_be_bytes()); // Roman
        cmap.extend_from_slice(&12u32.to_be_bytes());
        cmap.extend_from_slice(&sub);
        let ttf = pack_sfnt(b"\x00\x01\x00\x00", &[(b"cmap", cmap)]);
        let map = gid_to_unicode(&ttf);
        assert_eq!(map.get(&3).map(String::as_str), Some("A"));
    }

    #[test]
    fn format12_maps_supplementary_plane() {
        let mut sub = Vec::new();
        sub.extend_from_slice(&12u16.to_be_bytes());
        sub.extend_from_slice(&0u16.to_be_bytes());
        sub.extend_from_slice(&28u32.to_be_bytes()); // length
        sub.extend_from_slice(&0u32.to_be_bytes()); // language
        sub.extend_from_slice(&1u32.to_be_bytes()); // nGroups
        sub.extend_from_slice(&0x1F600u32.to_be_bytes());
        sub.extend_from_slice(&0x1F600u32.to_be_bytes());
        sub.extend_from_slice(&5u32.to_be_bytes());
        let mut cmap = Vec::new();
        cmap.extend_from_slice(&0u16.to_be_bytes());
        cmap.extend_from_slice(&1u16.to_be_bytes());
        cmap.extend_from_slice(&3u16.to_be_bytes());
        cmap.extend_from_slice(&10u16.to_be_bytes());
        cmap.extend_from_slice(&12u32.to_be_bytes());
        cmap.extend_from_slice(&sub);
        let otto = pack_sfnt(b"OTTO", &[(b"cmap", cmap)]);
        let map = gid_to_unicode(&otto);
        assert_eq!(map.get(&5).map(String::as_str), Some("😀"));
    }

    #[test]
    fn format4_id_range_offset_and_truncated_tables() {
        // Two glyphs: code 0x41 → gid 7 via glyphIdArray; terminator 0xFFFF.
        let mut sub = Vec::new();
        sub.extend_from_slice(&4u16.to_be_bytes());
        sub.extend_from_slice(&32u16.to_be_bytes()); // length, not trusted
        sub.extend_from_slice(&0u16.to_be_bytes());
        sub.extend_from_slice(&4u16.to_be_bytes()); // segCountX2 = 2 segs
        sub.extend_from_slice(&0u16.to_be_bytes());
        sub.extend_from_slice(&0u16.to_be_bytes());
        sub.extend_from_slice(&0u16.to_be_bytes());
        sub.extend_from_slice(&0x0041u16.to_be_bytes());
        sub.extend_from_slice(&0xFFFFu16.to_be_bytes());
        sub.extend_from_slice(&0u16.to_be_bytes()); // reservedPad
        sub.extend_from_slice(&0x0041u16.to_be_bytes());
        sub.extend_from_slice(&0xFFFFu16.to_be_bytes());
        sub.extend_from_slice(&0u16.to_be_bytes()); // delta 0
        sub.extend_from_slice(&1u16.to_be_bytes()); // delta for 0xFFFF
        sub.extend_from_slice(&4u16.to_be_bytes()); // idRangeOffset: next word
        sub.extend_from_slice(&0u16.to_be_bytes());
        sub.extend_from_slice(&7u16.to_be_bytes()); // glyphIdArray
        let mut cmap = Vec::new();
        cmap.extend_from_slice(&0u16.to_be_bytes());
        cmap.extend_from_slice(&1u16.to_be_bytes());
        cmap.extend_from_slice(&3u16.to_be_bytes());
        cmap.extend_from_slice(&1u16.to_be_bytes());
        cmap.extend_from_slice(&12u32.to_be_bytes());
        cmap.extend_from_slice(&sub);
        let ttf = pack_sfnt(b"true", &[(b"cmap", cmap)]);
        assert_eq!(gid_to_unicode(&ttf).get(&7).map(String::as_str), Some("A"));

        assert!(gid_to_unicode(&[]).is_empty());
        assert!(gid_to_unicode(&[0, 1, 0, 0, 0, 1]).is_empty());
        let mut truncated = minimal_ttf(&[(0x41, 1)]);
        truncated.truncate(20);
        assert!(gid_to_unicode(&truncated).is_empty());
    }

    #[test]
    fn format6_trimmed_table() {
        let mut sub = Vec::new();
        sub.extend_from_slice(&6u16.to_be_bytes());
        sub.extend_from_slice(&14u16.to_be_bytes());
        sub.extend_from_slice(&0u16.to_be_bytes());
        sub.extend_from_slice(&0x0041u16.to_be_bytes());
        sub.extend_from_slice(&2u16.to_be_bytes());
        sub.extend_from_slice(&1u16.to_be_bytes());
        sub.extend_from_slice(&2u16.to_be_bytes());
        let mut cmap = Vec::new();
        cmap.extend_from_slice(&0u16.to_be_bytes());
        cmap.extend_from_slice(&1u16.to_be_bytes());
        cmap.extend_from_slice(&3u16.to_be_bytes());
        cmap.extend_from_slice(&1u16.to_be_bytes());
        cmap.extend_from_slice(&12u32.to_be_bytes());
        cmap.extend_from_slice(&sub);
        let ttf = pack_sfnt(b"typ1", &[(b"cmap", cmap)]);
        let map = gid_to_unicode(&ttf);
        assert_eq!(map.get(&1).map(String::as_str), Some("A"));
        assert_eq!(map.get(&2).map(String::as_str), Some("B"));
    }

    #[test]
    fn prefers_non_pua_when_reversing_collisions() {
        let ttf = minimal_ttf(&[(0x41, 1), (0xF041, 1)]);
        let map = gid_to_unicode(&ttf);
        assert_eq!(map.get(&1).map(String::as_str), Some("A"));
    }

    #[test]
    fn too_many_tables_is_rejected() {
        let mut data = vec![0x00, 0x01, 0x00, 0x00, 0x00, 65];
        data.resize(12, 0);
        assert!(table(&data, b"cmap").is_none());
    }

    fn pack_format12(start: u32, end: u32, start_gid: u32) -> Vec<u8> {
        let mut sub = Vec::new();
        sub.extend_from_slice(&12u16.to_be_bytes());
        sub.extend_from_slice(&0u16.to_be_bytes());
        sub.extend_from_slice(&28u32.to_be_bytes());
        sub.extend_from_slice(&0u32.to_be_bytes());
        sub.extend_from_slice(&1u32.to_be_bytes());
        sub.extend_from_slice(&start.to_be_bytes());
        sub.extend_from_slice(&end.to_be_bytes());
        sub.extend_from_slice(&start_gid.to_be_bytes());
        let mut cmap = Vec::new();
        cmap.extend_from_slice(&0u16.to_be_bytes());
        cmap.extend_from_slice(&1u16.to_be_bytes());
        cmap.extend_from_slice(&3u16.to_be_bytes());
        cmap.extend_from_slice(&10u16.to_be_bytes());
        cmap.extend_from_slice(&12u32.to_be_bytes());
        cmap.extend_from_slice(&sub);
        pack_sfnt(b"OTTO", &[(b"cmap", cmap)])
    }

    #[test]
    fn format12_gid_near_u32_max_does_not_panic() {
        // start_gid + offset overflows u32 once the range walks past 1.
        let otto = pack_format12(0x41, 0x43, u32::MAX - 1);
        let map = gid_to_unicode(&otto);
        assert_eq!(map.get(&(u32::MAX - 1)).map(String::as_str), Some("A"));
        assert_eq!(map.get(&u32::MAX).map(String::as_str), Some("B"));
        assert!(!map.contains_key(&0));
    }

    #[test]
    fn format12_codepoint_near_u32_max_does_not_panic() {
        let otto = pack_format12(u32::MAX - 1, u32::MAX, 1);
        // Those codes are not Unicode scalars, so the reverse map stays empty.
        assert!(gid_to_unicode(&otto).is_empty());
    }

    #[test]
    fn format12_huge_group_count_stops_at_buffer_end() {
        let mut otto = pack_format12(0x41, 0x41, 1);
        // Overwrite nGroups with a value far larger than the subtable.
        if let Some(cmap) = table(&otto, b"cmap") {
            let n_groups_at = {
                let cmap_off = otto.windows(cmap.len()).position(|w| w == cmap).unwrap();
                cmap_off + 12 + 12
            };
            otto[n_groups_at..n_groups_at + 4].copy_from_slice(&u32::MAX.to_be_bytes());
        }
        let map = gid_to_unicode(&otto);
        assert_eq!(map.get(&1).map(String::as_str), Some("A"));
    }

    fn pack_cmap(platform: u16, encoding: u16, sub: &[u8]) -> Vec<u8> {
        let mut cmap = Vec::new();
        cmap.extend_from_slice(&0u16.to_be_bytes());
        cmap.extend_from_slice(&1u16.to_be_bytes());
        cmap.extend_from_slice(&platform.to_be_bytes());
        cmap.extend_from_slice(&encoding.to_be_bytes());
        cmap.extend_from_slice(&12u32.to_be_bytes());
        cmap.extend_from_slice(sub);
        pack_sfnt(b"\x00\x01\x00\x00", &[(b"cmap", cmap)])
    }

    #[test]
    fn truncated_and_unknown_cmap_subtables_yield_empty_maps() {
        // Header claims a subtable but the record is cut off.
        let mut cmap = Vec::new();
        cmap.extend_from_slice(&0u16.to_be_bytes());
        cmap.extend_from_slice(&1u16.to_be_bytes());
        cmap.extend_from_slice(&[3, 1]); // truncated record
        let ttf = pack_sfnt(b"\x00\x01\x00\x00", &[(b"cmap", cmap)]);
        assert!(gid_to_unicode(&ttf).is_empty());

        // Symbol cmap (platform 3 encoding 0) is skipped.
        let mut sub = vec![0u8; 262];
        sub[0..2].copy_from_slice(&0u16.to_be_bytes());
        sub[6 + 0x41] = 1;
        assert!(gid_to_unicode(&pack_cmap(3, 0, &sub)).is_empty());

        // Offset past the cmap table.
        let mut cmap = Vec::new();
        cmap.extend_from_slice(&0u16.to_be_bytes());
        cmap.extend_from_slice(&1u16.to_be_bytes());
        cmap.extend_from_slice(&3u16.to_be_bytes());
        cmap.extend_from_slice(&1u16.to_be_bytes());
        cmap.extend_from_slice(&10_000u32.to_be_bytes());
        let ttf = pack_sfnt(b"\x00\x01\x00\x00", &[(b"cmap", cmap)]);
        assert!(gid_to_unicode(&ttf).is_empty());

        // Unknown format is ignored rather than parsed as glyphs.
        let mut sub = Vec::new();
        sub.extend_from_slice(&99u16.to_be_bytes());
        sub.extend_from_slice(&[0u8; 8]);
        assert!(gid_to_unicode(&pack_cmap(3, 1, &sub)).is_empty());

        // Truncated format 0 / 6 / 12 headers.
        assert!(gid_to_unicode(&pack_cmap(3, 1, &[0, 0, 0, 6])).is_empty());
        let mut fmt6 = Vec::new();
        fmt6.extend_from_slice(&6u16.to_be_bytes());
        fmt6.extend_from_slice(&8u16.to_be_bytes());
        assert!(gid_to_unicode(&pack_cmap(3, 1, &fmt6)).is_empty());
        assert!(gid_to_unicode(&pack_cmap(3, 10, &[0, 12, 0, 0])).is_empty());
    }

    #[test]
    fn format4_skips_inverted_segments_and_zero_glyph_ids() {
        // start > end is skipped; a later identity segment still maps A.
        let mut sub = Vec::new();
        sub.extend_from_slice(&4u16.to_be_bytes());
        sub.extend_from_slice(&0u16.to_be_bytes());
        sub.extend_from_slice(&0u16.to_be_bytes());
        sub.extend_from_slice(&6u16.to_be_bytes()); // 3 segments
        sub.extend_from_slice(&0u16.to_be_bytes());
        sub.extend_from_slice(&0u16.to_be_bytes());
        sub.extend_from_slice(&0u16.to_be_bytes());
        sub.extend_from_slice(&0x0020u16.to_be_bytes()); // end 0: inverted
        sub.extend_from_slice(&0x0041u16.to_be_bytes());
        sub.extend_from_slice(&0xFFFFu16.to_be_bytes());
        sub.extend_from_slice(&0u16.to_be_bytes());
        sub.extend_from_slice(&0x0030u16.to_be_bytes()); // start 0 > end
        sub.extend_from_slice(&0x0041u16.to_be_bytes());
        sub.extend_from_slice(&0xFFFFu16.to_be_bytes());
        sub.extend_from_slice(&0u16.to_be_bytes());
        sub.extend_from_slice(&0u16.to_be_bytes());
        sub.extend_from_slice(&1u16.to_be_bytes());
        sub.extend_from_slice(&0u16.to_be_bytes());
        sub.extend_from_slice(&0u16.to_be_bytes());
        sub.extend_from_slice(&0u16.to_be_bytes());
        let map = gid_to_unicode(&pack_cmap(3, 1, &sub));
        assert_eq!(map.get(&0x41).map(String::as_str), Some("A"));
        assert!(!map.contains_key(&0x20));
    }

    #[test]
    fn format12_skips_inverted_and_oversized_groups() {
        assert!(gid_to_unicode(&pack_format12(0x50, 0x40, 1)).is_empty());
        let huge = pack_format12(0, MAX_CMAP_MAPPINGS as u32, 1);
        assert!(gid_to_unicode(&huge).is_empty());
    }

    #[test]
    fn control_codepoints_and_mac_roman_out_of_range_are_dropped() {
        let ttf = minimal_ttf(&[(0x09, 1), (0x41, 2)]);
        let map = gid_to_unicode(&ttf);
        assert!(!map.contains_key(&1));
        assert_eq!(map.get(&2).map(String::as_str), Some("A"));

        // Mac Roman format 6 with a code above 0xFF cannot be a Mac glyph.
        let mut sub = Vec::new();
        sub.extend_from_slice(&6u16.to_be_bytes());
        sub.extend_from_slice(&14u16.to_be_bytes());
        sub.extend_from_slice(&0u16.to_be_bytes());
        sub.extend_from_slice(&0x0100u16.to_be_bytes());
        sub.extend_from_slice(&1u16.to_be_bytes());
        sub.extend_from_slice(&3u16.to_be_bytes());
        assert!(gid_to_unicode(&pack_cmap(1, 0, &sub)).is_empty());
    }

    #[test]
    fn later_non_pua_mapping_replaces_an_earlier_pua() {
        // Unsorted format 4: PUA segment first, then ASCII. A PUA scalar
        // already stored for the gid must lose to the later ASCII mapping.
        let mut sub = Vec::new();
        sub.extend_from_slice(&4u16.to_be_bytes());
        sub.extend_from_slice(&0u16.to_be_bytes());
        sub.extend_from_slice(&0u16.to_be_bytes());
        sub.extend_from_slice(&6u16.to_be_bytes());
        sub.extend_from_slice(&0u16.to_be_bytes());
        sub.extend_from_slice(&0u16.to_be_bytes());
        sub.extend_from_slice(&0u16.to_be_bytes());
        for code in [0xF041u16, 0x0041, 0xFFFF] {
            sub.extend_from_slice(&code.to_be_bytes());
        }
        sub.extend_from_slice(&0u16.to_be_bytes());
        for code in [0xF041u16, 0x0041, 0xFFFF] {
            sub.extend_from_slice(&code.to_be_bytes());
        }
        for &(code, gid) in &[(0xF041u16, 1u16), (0x0041, 1), (0xFFFF, 0)] {
            sub.extend_from_slice(&gid.wrapping_sub(code).to_be_bytes());
        }
        sub.extend_from_slice(&[0u8; 6]);
        let map = gid_to_unicode(&pack_cmap(3, 1, &sub));
        assert_eq!(map.get(&1).map(String::as_str), Some("A"));
    }
}
