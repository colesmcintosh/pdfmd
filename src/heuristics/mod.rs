//! Heuristics that turn extracted PDF content into structured Markdown.
//!
//! `format_page` keeps the original string-only path (used by unit tests).
//! `format_pages` consumes positioned spans so convert can recover columns,
//! font-size headings, tables, and running headers.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use crate::extract::layout::{PageLayout, PathRect, Span, SpanKind};
use crate::extract::structure::{Role, RoleMap};
use crate::extract::{OutlineHeadings, IMAGE_MARK};

use lines::{
    format_list_item, heading_level, is_all_caps_heading, is_bullet_item, is_numbered_heading,
    is_ordered_item, named_section, short_title_case, strip_heading_prefix,
};

mod columns;
mod escape;
mod lines;
mod tables;

use escape::{escape_inline, escape_paragraph};

/// Format a single page of raw text into a Markdown fragment.
#[cfg(test)]
pub fn format_page(raw: &str) -> String {
    let layout = layout_from_raw(raw);
    let compounds = collect_hyphen_compounds(std::slice::from_ref(&layout));
    format_page_layout(
        &layout,
        0,
        &HashMap::new(),
        &OutlineHeadings::default(),
        &[],
        &[],
        &compounds,
    )
}

/// Format each page from positioned spans. Empty pages stay empty strings.
#[cfg(test)]
pub fn format_pages(pages: &[PageLayout], roles: &RoleMap) -> Vec<String> {
    format_pages_with_indices(pages, roles, None, &OutlineHeadings::default())
}

/// Like [`format_pages`], but `page_indices` names the original 0-based
/// document page for each layout so tagged-PDF roles still resolve after a
/// page selection dropped the others. `outline` supplies bookmark heading
/// levels when the structure tree has no heading roles.
pub fn format_pages_with_indices(
    pages: &[PageLayout],
    roles: &RoleMap,
    page_indices: Option<&[usize]>,
    outline: &OutlineHeadings,
) -> Vec<String> {
    let (headers, footers) = running_margins(pages);
    // Unwrapped `foo-bar` anywhere in the document is evidence that a
    // line-end `foo-` / `bar` wrap is a compound, not a soft hyphen.
    let compounds = collect_hyphen_compounds(pages);
    let n = pages.len();
    let original = |i: usize| page_indices.map(|idx| idx[i]).unwrap_or(i);
    if n <= 4 {
        return pages
            .iter()
            .enumerate()
            .map(|(i, page)| {
                format_page_layout(
                    page,
                    original(i),
                    roles,
                    outline,
                    &headers,
                    &footers,
                    &compounds,
                )
            })
            .collect();
    }
    crate::util::parallel_map(pages, |i, page| {
        format_page_layout(
            page,
            original(i),
            roles,
            outline,
            &headers,
            &footers,
            &compounds,
        )
    })
}

#[cfg(test)]
fn layout_from_raw(raw: &str) -> PageLayout {
    let mut y = 1000.0;
    let mut spans = Vec::new();
    for line in raw.lines() {
        if line.trim().is_empty() {
            y -= 24.0;
            continue;
        }
        let text = line.trim().to_string();
        let width = text.len() as f32 * 6.0;
        spans.push(Span {
            text,
            x: 0.0,
            y,
            width,
            height: 12.0,
            font_size: 12.0,
            bold: false,
            italic: false,
            mono: false,
            kind: SpanKind::Text,
            mcid: None,
            space_before: false,
            uri: None,
        });
        y -= 14.0;
    }
    PageLayout {
        text: raw.to_string(),
        spans,
        rects: Vec::new(),
    }
}

fn format_page_layout(
    page: &PageLayout,
    page_idx: usize,
    roles: &RoleMap,
    outline: &OutlineHeadings,
    headers: &[String],
    footers: &[String],
    compounds: &HashSet<String>,
) -> String {
    if page.spans.is_empty() {
        return String::new();
    }
    let skip: std::collections::HashSet<&str> = headers
        .iter()
        .chain(footers.iter())
        .map(String::as_str)
        .collect();
    let mut spans: Vec<&Span> = page.spans.iter().collect();
    if !skip.is_empty() {
        let cols = vec![0usize; spans.len()];
        let lines = visual_lines(&spans, &cols);
        let drop_y: Vec<f32> = lines
            .iter()
            .filter(|l| skip.contains(plain_line(l).as_str()))
            .map(|l| l.y)
            .collect();
        if !drop_y.is_empty() {
            spans.retain(|s| {
                s.kind == SpanKind::Image || drop_y.iter().all(|y| (s.y - y).abs() > 2.0)
            });
        }
    }
    if spans.is_empty() {
        return String::new();
    }
    // Text set along the page edge (an arXiv stamp) has no horizontal
    // extent; left in, it lands on whatever prose line shares its baseline.
    // A page that is mostly rotated is read as it is.
    let (rotated, upright): (Vec<&Span>, Vec<&Span>) =
        spans.iter().copied().partition(|s| is_rotated(s));
    let margin_notes = if rotated.len() * 2 < spans.len() {
        spans = upright;
        rotated
    } else {
        Vec::new()
    };

    let median = median_size(&spans);
    let (gaps, bands) = columns::page_bands(&spans);

    let mut parts = Vec::new();
    for (i, band) in bands.iter().enumerate() {
        // Only a banded page clips rects, so a single-band page keeps every rule.
        let rects: Vec<PathRect> = if bands.len() == 1 {
            page.rects.clone()
        } else {
            let top = if i == 0 {
                f32::MAX
            } else {
                bands[i - 1].bottom
            };
            let bottom = bands.get(i + 1).map_or(f32::MIN, |b| b.top);
            let (top, bottom) = ((top + band.top) / 2.0, (bottom + band.bottom) / 2.0);
            page.rects
                .iter()
                .copied()
                .filter(|r| r.y < top && r.y + r.h > bottom)
                .collect()
        };
        let band_gaps: &[f32] = if band.split { &gaps } else { &[] };
        for col_spans in columns::split_columns(&band.spans, band_gaps) {
            let md = format_column(
                &col_spans, &rects, page_idx, roles, outline, median, compounds,
            );
            if !md.is_empty() {
                parts.push(md);
            }
        }
    }
    let notes: Vec<String> = margin_notes
        .iter()
        .map(|s| wrap_span_text(s, &escape_inline(s.text.trim())))
        .collect();
    parts.push(escape_paragraph(notes.join(" ")));
    join_blocks(parts)
}

/// Text whose pen moved along y rather than x: several glyphs, no width.
fn is_rotated(s: &Span) -> bool {
    s.kind == SpanKind::Text && s.width < s.font_size * 0.25 && s.text.trim().chars().count() >= 2
}

/// Join markdown blocks with a blank line between them, dropping empties.
fn join_blocks(parts: impl IntoIterator<Item = String>) -> String {
    parts
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn format_column(
    spans: &[&Span],
    rects: &[crate::extract::layout::PathRect],
    page_idx: usize,
    roles: &RoleMap,
    outline: &OutlineHeadings,
    median: f32,
    compounds: &HashSet<String>,
) -> String {
    let x0 = spans.iter().map(|s| s.x).fold(f32::MAX, f32::min);
    let x1 = spans.iter().map(|s| s.x + s.width).fold(f32::MIN, f32::max);
    if rects.len() >= 3 {
        let col_rects: Vec<_> = rects
            .iter()
            .copied()
            .filter(|r| r.x < x1 && r.x + r.w > x0)
            .collect();
        if col_rects.len() >= 3 {
            let ruled = tables::ruled_tables(spans, &col_rects);
            if !ruled.is_empty() {
                let mut parts = Vec::new();
                let mut outside: Vec<&Span> = spans
                    .iter()
                    .copied()
                    .filter(|s| {
                        s.kind == SpanKind::Image
                            || ruled.iter().all(|(_, b)| {
                                s.x + s.width < b[0] - 1.0
                                    || s.x > b[2] + 1.0
                                    || s.y + s.height < b[1] - 1.0
                                    || s.y > b[3] + 1.0
                            })
                    })
                    .collect();
                for (table_md, bbox) in ruled {
                    let (above, rest): (Vec<&Span>, Vec<&Span>) =
                        outside.into_iter().partition(|s| s.y > bbox[3]);
                    if !above.is_empty() {
                        let md =
                            format_column_text(&above, page_idx, roles, outline, median, compounds);
                        if !md.is_empty() {
                            parts.push(md);
                        }
                    }
                    parts.push(table_md);
                    outside = rest;
                }
                if !outside.is_empty() {
                    let md =
                        format_column_text(&outside, page_idx, roles, outline, median, compounds);
                    if !md.is_empty() {
                        parts.push(md);
                    }
                }
                return join_blocks(parts);
            }
        }
    }
    format_column_text(spans, page_idx, roles, outline, median, compounds)
}

fn format_column_text(
    spans: &[&Span],
    page_idx: usize,
    roles: &RoleMap,
    outline: &OutlineHeadings,
    median: f32,
    compounds: &HashSet<String>,
) -> String {
    let cols = vec![0usize; spans.len()];
    let lines = visual_lines(spans, &cols);
    if lines.is_empty() {
        return String::new();
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let start_plain = plain_line(&lines[i]);
        // Nested bullets line up like a 2-column table (marker | text, then
        // indented children). List reconstruction owns those blocks.
        if !is_list_starter(&start_plain) {
            if let Some((n, table)) = tables::table_at(&lines, i) {
                out.push(table);
                i += n;
                continue;
            }
        }
        let start = i;
        let start_list = is_list_starter(&start_plain);
        i += 1;
        while i < lines.len() {
            let dy = (lines[i - 1].y - lines[i].y).abs();
            let size = lines[i]
                .spans
                .iter()
                .map(|s| s.font_size)
                .fold(12.0f32, f32::max);
            if dy > size * 1.5 {
                break;
            }
            // A heading set larger than the text under it is its own block.
            let (above, here) = (text_size(&lines[i - 1]), text_size(&lines[i]));
            if above > here * 1.15 || here > above * 1.15 {
                break;
            }
            if is_bold_line(&lines[i - 1]) && !is_bold_line(&lines[i]) {
                break;
            }
            let cur_plain = plain_line(&lines[i]);
            if !is_bold_line(&lines[i - 1])
                && is_bold_line(&lines[i])
                && is_numbered_heading(&cur_plain)
            {
                break;
            }
            // Mixed nested lists keep going; a list that starts after prose does not.
            if !start_list && is_list_starter(&cur_plain) {
                break;
            }
            // A quoted Markdown heading line stays on its own.
            if opens_with_hash(&lines[i - 1]) || opens_with_hash(&lines[i]) {
                break;
            }
            if !is_list_starter(&cur_plain) && tables::table_at(&lines, i).is_some() {
                break;
            }
            i += 1;
        }
        let block = format_line_block(
            &lines[start..i],
            page_idx,
            roles,
            outline,
            median,
            compounds,
        );
        if !block.is_empty() {
            out.push(block);
        }
    }
    join_blocks(out)
}

fn format_line_block(
    lines: &[VLine<'_>],
    page_idx: usize,
    roles: &RoleMap,
    outline: &OutlineHeadings,
    median: f32,
    compounds: &HashSet<String>,
) -> String {
    if lines.is_empty() {
        return String::new();
    }
    if lines.iter().all(line_is_blank) {
        return image_block(lines);
    }
    let first_plain = plain_line(&lines[0]);
    if is_bullet_item(&first_plain) {
        return format_wrapped_list(lines, page_idx, roles, compounds);
    }
    if is_ordered_item(&first_plain) {
        let ordered_count = lines
            .iter()
            .filter(|l| is_ordered_item(&plain_line(l)))
            .count();
        let nested_bullet = lines.iter().any(|l| is_bullet_item(&plain_line(l)));
        if ordered_count >= 2
            || nested_bullet
            || (lines.len() == 1
                && !is_bold_line(&lines[0])
                && text_size(&lines[0]) < median * 1.15
                && line_role(&lines[0], page_idx, roles).is_none())
        {
            return format_wrapped_list(lines, page_idx, roles, compounds);
        }
    }
    if lines.len() >= 2 && lines.iter().all(is_mono_line) {
        let mut body = String::new();
        for (i, line) in lines.iter().enumerate() {
            if i > 0 {
                body.push('\n');
            }
            body.push_str(&plain_line(line));
        }
        return format!("```\n{body}\n```");
    }
    if lines.len() == 1 {
        if let Some(level) =
            heading_for_line(&lines[0], &first_plain, page_idx, roles, outline, median)
        {
            return format!(
                "{} {}",
                "#".repeat(level),
                heading_text(&lines[0], &first_plain)
            );
        }
        return escape_paragraph(style_line(&lines[0]));
    }
    if (2..=3).contains(&lines.len()) {
        let joined = join_plain_lines(lines, compounds);
        if let Some(level) = wrapped_heading_level(lines, &joined, page_idx, roles, outline, median)
        {
            let body = if lines.iter().any(|l| {
                let styled = style_line(l);
                styled.contains("<sub>")
                    || styled.contains("<sup>")
                    || l.spans.iter().any(|s| s.uri.is_some())
            }) {
                strip_heading_prefix(&join_paragraph(lines, compounds))
            } else {
                escape_inline(&strip_heading_prefix(&joined))
            };
            return format!("{} {}", "#".repeat(level), body);
        }
    }
    escape_paragraph(join_paragraph(lines, compounds))
}

/// em-fraction of starter jitter that still counts as the same nest level.
const LIST_NEST_TOLERANCE_EM: f32 = 0.6;

fn is_list_starter(line: &str) -> bool {
    is_bullet_item(line) || is_ordered_item(line)
}

fn format_wrapped_list(
    lines: &[VLine<'_>],
    page_idx: usize,
    roles: &RoleMap,
    compounds: &HashSet<String>,
) -> String {
    let mut chunks: Vec<(usize, usize)> = Vec::new();
    let mut start = 0usize;
    while start < lines.len() {
        let mut end = start + 1;
        while end < lines.len() && !is_list_starter(&plain_line(&lines[end])) {
            end += 1;
        }
        chunks.push((start, end));
        start = end;
    }

    let tagged_depths: Vec<Option<u8>> = chunks
        .iter()
        .map(|&(s, _)| tagged_list_depth(&lines[s], page_idx, roles))
        .collect();
    let tagged_base = tagged_depths.iter().copied().flatten().min();
    let base_x = chunks
        .iter()
        .map(|&(s, _)| line_x(&lines[s]))
        .fold(f32::MAX, f32::min);
    let mut x_levels = vec![base_x];
    let mut marker_widths: Vec<usize> = Vec::new();
    let mut items: Vec<String> = Vec::new();

    for (i, &(start, end)) in chunks.iter().enumerate() {
        let chunk = &lines[start..end];
        let styled = join_paragraph(chunk, compounds);
        let formatted = if is_list_starter(&styled) {
            format_list_item(&styled)
        } else {
            format_list_item(&escape_inline(&join_plain_lines(chunk, compounds)))
        };
        let size = text_size(&lines[start]).max(1.0);
        let tol = size * LIST_NEST_TOLERANCE_EM;
        let level = if let (Some(depth), Some(base)) = (tagged_depths[i], tagged_base) {
            (depth.saturating_sub(base) as usize).min(marker_widths.len())
        } else {
            nest_level_from_x(line_x(&lines[start]), tol, &mut x_levels).min(marker_widths.len())
        };
        while marker_widths.len() > level {
            marker_widths.pop();
        }
        let indent: usize = marker_widths.iter().sum();
        let width = list_marker_columns(&formatted);
        let mut item = String::with_capacity(indent + formatted.len());
        for _ in 0..indent {
            item.push(' ');
        }
        item.push_str(&formatted);
        items.push(item);
        if marker_widths.len() == level {
            marker_widths.push(width);
        } else {
            marker_widths[level] = width;
        }
    }
    items.join("\n")
}

fn tagged_list_depth(line: &VLine<'_>, page_idx: usize, roles: &RoleMap) -> Option<u8> {
    match line_role(line, page_idx, roles) {
        Some(Role::List(d) | Role::ListItem(d)) => Some(d.max(1)),
        _ => None,
    }
}

fn line_x(line: &VLine<'_>) -> f32 {
    line.spans
        .iter()
        .find(|s| s.kind == SpanKind::Text && !s.text.trim().is_empty())
        .map(|s| s.x)
        .unwrap_or(0.0)
}

fn nest_level_from_x(x: f32, tol: f32, levels: &mut Vec<f32>) -> usize {
    if levels.is_empty() {
        levels.push(x);
        return 0;
    }
    while levels.len() > 1 && x + tol < levels[levels.len() - 1] {
        levels.pop();
    }
    let current = levels[levels.len() - 1];
    if x > current + tol {
        levels.push(x);
    }
    levels.len() - 1
}

/// CommonMark content column: `- ` is 2, `1. ` is 3, `10. ` is 4.
fn list_marker_columns(item: &str) -> usize {
    if item.starts_with("- ") {
        return 2;
    }
    let digits = item.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0
        && item
            .get(digits..)
            .is_some_and(|rest| rest.starts_with(". "))
    {
        digits + 2
    } else {
        2
    }
}

// Detection stays on the plain text; the rendered title keeps scripts and links.
fn heading_text(line: &VLine<'_>, plain: &str) -> String {
    let styled = style_line(line);
    if styled.contains("<sub>")
        || styled.contains("<sup>")
        || line.spans.iter().any(|s| s.uri.is_some())
    {
        strip_heading_prefix(&styled)
    } else {
        escape_inline(&strip_heading_prefix(plain))
    }
}

fn join_plain_lines(lines: &[VLine<'_>], compounds: &HashSet<String>) -> String {
    let mut out = String::new();
    for (i, line) in lines.iter().enumerate() {
        let t = plain_line(line);
        if i == 0 {
            out.push_str(&t);
            continue;
        }
        append_wrapped(&mut out, &t, compounds);
    }
    out
}

fn wrapped_heading_level(
    lines: &[VLine<'_>],
    joined: &str,
    page_idx: usize,
    roles: &RoleMap,
    outline: &OutlineHeadings,
    median: f32,
) -> Option<usize> {
    if joined.len() > 120 || joined.ends_with('.') || joined.ends_with(',') || is_bold_label(joined)
    {
        return None;
    }
    if let Some(Role::Heading(n)) = line_role(&lines[0], page_idx, roles) {
        return Some((n as usize).clamp(1, 6));
    }
    if let Some(level) = outline.level_for(page_idx, joined) {
        return Some(level.clamp(1, 6));
    }
    let size = text_size(&lines[0]);
    if median > 0.1 && lines.iter().all(|l| text_size(l) >= median * 1.4) {
        return Some(if size >= median * 1.8 { 1 } else { 2 });
    }
    let emphasized = lines.iter().all(is_bold_line)
        || (median > 0.1 && lines.iter().all(|l| text_size(l) >= median * 1.15));
    if emphasized && (is_numbered_heading(joined) || is_all_caps_heading(joined)) {
        return heading_level(joined);
    }
    None
}

/// Largest text size on a line; 0 for a line of images.
fn text_size(line: &VLine<'_>) -> f32 {
    line.spans
        .iter()
        .filter(|s| s.kind == SpanKind::Text)
        .map(|s| s.font_size)
        .fold(0.0f32, f32::max)
}

fn opens_with_hash(line: &VLine<'_>) -> bool {
    line.spans
        .iter()
        .find(|s| s.kind == SpanKind::Text && !s.text.trim().is_empty())
        .is_some_and(|s| s.text.trim_start().starts_with('#'))
}

fn is_bold_line(line: &VLine<'_>) -> bool {
    let mut text = line
        .spans
        .iter()
        .filter(|s| s.kind == SpanKind::Text && !s.text.trim().is_empty())
        .peekable();
    text.peek().is_some() && text.all(|s| s.bold)
}

fn line_is_blank(line: &VLine<'_>) -> bool {
    line.spans
        .iter()
        .all(|s| s.kind == SpanKind::Image || s.text.trim().is_empty())
}

fn heading_for_line(
    vline: &VLine<'_>,
    line: &str,
    page_idx: usize,
    roles: &RoleMap,
    outline: &OutlineHeadings,
    median: f32,
) -> Option<usize> {
    if let Some(Role::Heading(n)) = line_role(vline, page_idx, roles) {
        return Some((n as usize).clamp(1, 6));
    }
    if let Some(level) = outline.level_for(page_idx, line) {
        return Some(level.clamp(1, 6));
    }
    let size = vline
        .spans
        .iter()
        .filter(|s| s.kind == SpanKind::Text)
        .map(|s| s.font_size)
        .fold(0.0f32, f32::max);
    if median > 0.1 && size >= median * 1.8 && line.len() <= 120 {
        return Some(1);
    }
    if median > 0.1 && size >= median * 1.4 && line.len() <= 120 {
        return Some(2);
    }
    let bold = vline.spans.iter().any(|s| s.bold);
    if median > 0.1 && (size >= median * 1.15 || bold) && !is_bold_label(line) {
        if let Some(level) = heading_level(line) {
            return Some(level);
        }
        if bold && short_title_case(line) {
            return Some(3);
        }
    }
    if is_numbered_heading(line) {
        return heading_level(line);
    }
    if let Some(level) = named_section(line) {
        return Some(level);
    }
    // Body-size Title Case lines are ordinary prose; all-caps stays a heading.
    if is_all_caps_heading(line) {
        return Some(2);
    }
    None
}

/// Emphasised text that is a label rather than a title: `Cluster ID: 6`,
/// `Given answer: {answer}`, or a bare `{placeholder}`.
fn is_bold_label(line: &str) -> bool {
    if !line.starts_with(|c: char| c.is_uppercase() || c.is_ascii_digit()) {
        return true;
    }
    line.rsplit_once(": ")
        .is_some_and(|(_, value)| !value.starts_with(char::is_uppercase))
}

fn line_role(line: &VLine<'_>, page_idx: usize, roles: &RoleMap) -> Option<Role> {
    for s in &line.spans {
        if let Some(mcid) = s.mcid {
            if let Some(r) = roles.get(&(page_idx, mcid)) {
                return Some(*r);
            }
        }
    }
    None
}

fn join_paragraph(lines: &[VLine<'_>], compounds: &HashSet<String>) -> String {
    let mut out = String::new();
    for (i, line) in lines.iter().enumerate() {
        let t = style_line(line);
        if i == 0 {
            out.push_str(&t);
            continue;
        }
        // Carry an emphasis run across the line break before joining, so a
        // word hyphenated inside italics still rejoins.
        let wrap = ["***", "**", "*"]
            .into_iter()
            .find(|w| t.starts_with(w) && !t[w.len()..].starts_with('*'));
        let rest = match wrap {
            Some(w) if continue_emphasis(&mut out, w) => &t[w.len()..],
            _ => t.as_str(),
        };
        append_wrapped(&mut out, rest, compounds);
    }
    out
}

/// Collect hyphenated tokens that sit whole on one extracted line or span.
/// A trailing `foo-` wrap is not a compound; `foo-bar` is.
fn collect_hyphen_compounds(pages: &[PageLayout]) -> HashSet<String> {
    let mut out = HashSet::new();
    for page in pages {
        for span in &page.spans {
            if span.kind == SpanKind::Text {
                take_hyphen_compounds(&span.text, &mut out);
            }
        }
        take_hyphen_compounds(&page.text, &mut out);
    }
    out
}

fn take_hyphen_compounds(text: &str, out: &mut HashSet<String>) {
    let mut start = None;
    for (i, c) in text.char_indices() {
        if is_compound_char(c) {
            if start.is_none() {
                start = Some(i);
            }
        } else if let Some(s) = start.take() {
            remember_compound(&text[s..i], out);
        }
    }
    if let Some(s) = start {
        remember_compound(&text[s..], out);
    }
}

fn remember_compound(token: &str, out: &mut HashSet<String>) {
    if is_complete_compound(token) {
        out.insert(token.to_ascii_lowercase());
    }
}

fn is_compound_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-'
}

fn is_complete_compound(token: &str) -> bool {
    if token.len() < 3 || token.starts_with('-') || token.ends_with('-') || !token.contains('-') {
        return false;
    }
    token
        .split('-')
        .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn append_wrapped(out: &mut String, rest: &str, compounds: &HashSet<String>) {
    if rest.is_empty() {
        return;
    }
    if out.is_empty() {
        out.push_str(rest);
        return;
    }
    if url_wrap(out, rest) {
        // A URL hyphen (`meta-` / `llama`) is part of the path, not a wrap hyphen.
        out.push_str(rest);
        return;
    }
    if out.ends_with('-') {
        if rest.starts_with(char::is_lowercase) {
            if !keep_compound_hyphen(out, rest, compounds) {
                out.pop();
            }
            out.push_str(rest);
            return;
        }
        if rest.starts_with(|c: char| c.is_uppercase() || c.is_ascii_digit()) {
            out.push_str(rest);
            return;
        }
    }
    if !out.ends_with(' ') && !rest.starts_with(' ') {
        out.push(' ');
    }
    out.push_str(rest);
}

fn keep_compound_hyphen(out: &str, rest: &str, compounds: &HashSet<String>) -> bool {
    let left = trailing_compound_token(out);
    let right = leading_compound_token(rest);
    if left.is_empty() || right.is_empty() {
        return false;
    }
    let mut key = String::with_capacity(left.len() + 1 + right.len());
    key.push_str(left);
    key.push('-');
    key.push_str(right);
    compounds.contains(&key.to_ascii_lowercase())
}

fn trailing_compound_token(out: &str) -> &str {
    let body = out.trim_end_matches('-').trim_end_matches('*');
    let start = body
        .char_indices()
        .rev()
        .find(|(_, c)| !is_compound_char(*c))
        .map(|(i, c)| i + c.len_utf8())
        .unwrap_or(0);
    &body[start..]
}

fn leading_compound_token(rest: &str) -> &str {
    let body = rest.trim_start_matches('*');
    let end = body
        .char_indices()
        .find(|(_, c)| !is_compound_char(*c))
        .map(|(i, _)| i)
        .unwrap_or(body.len());
    &body[..end]
}

fn url_wrap(out: &str, rest: &str) -> bool {
    let Some(url) = trailing_url_token(out) else {
        return false;
    };
    let next = rest.trim_start_matches('*').trim_start();
    let Some(first) = next.chars().next() else {
        return false;
    };
    if !is_url_continue_char(first) {
        return false;
    }
    if url.ends_with("://") || url.ends_with("\\://") || url.eq_ignore_ascii_case("www.") {
        return true;
    }
    if first == '/' || first == '.' {
        return true;
    }
    if url.ends_with('.') {
        return first.is_ascii_lowercase() || first.is_ascii_digit();
    }
    if url_ends_open(url) {
        return url_continuation_token(next);
    }
    false
}

fn trailing_url_token(out: &str) -> Option<&str> {
    let tok = out.rsplit(char::is_whitespace).next()?;
    let tok = tok.trim_start_matches(['(', '[', '{', '"', '\'', '<', '*']);
    // Inline escaping rewrites `https://` to `https\://` before paragraph join.
    if starts_with_ignore_ascii(tok, "http://")
        || starts_with_ignore_ascii(tok, "https://")
        || starts_with_ignore_ascii(tok, "http\\://")
        || starts_with_ignore_ascii(tok, "https\\://")
        || starts_with_ignore_ascii(tok, "www.")
    {
        Some(tok)
    } else {
        None
    }
}

fn starts_with_ignore_ascii(s: &str, prefix: &str) -> bool {
    s.len() >= prefix.len() && s.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
}

fn url_ends_open(url: &str) -> bool {
    url.ends_with('/')
        || url.ends_with('-')
        || url.ends_with('?')
        || url.ends_with('&')
        || url.ends_with('=')
        || url.ends_with('#')
        || url.ends_with('%')
        || url.ends_with('_')
}

fn is_url_continue_char(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || matches!(
            c,
            '/' | '.' | '-' | '_' | '?' | '#' | '%' | '=' | '&' | '~' | '+'
        )
}

fn url_continuation_token(next: &str) -> bool {
    let token = next
        .split(|c: char| c.is_whitespace())
        .next()
        .unwrap_or(next);
    let token = token.trim_end_matches(['.', ',', ';', ':', ')', ']']);
    if token.is_empty() {
        return false;
    }
    let Some(first) = token.chars().next() else {
        return false;
    };
    if first.is_ascii_lowercase() || first.is_ascii_digit() || first == '/' || first == '.' {
        return true;
    }
    // Path segments such as `Llama-3.3-70B-Instruct` start uppercase but
    // still belong to the URL; a following prose word (`Accessed`) does not.
    token.contains('/')
        || token.contains('.')
        || (token.contains('-') && token.bytes().any(|b| b.is_ascii_digit()))
}

/// Reopen the emphasis run `out` just closed with `wrap`, so neighbouring
/// runs in one style read `**a b**` rather than `**a** **b**`.
fn continue_emphasis(out: &mut String, wrap: &str) -> bool {
    if wrap.is_empty() {
        return false;
    }
    let body = out.trim_end_matches(' ');
    let Some(before) = body.strip_suffix(wrap) else {
        return false;
    };
    // A trailing `*` after `\` is a literal asterisk, not an emphasis closer.
    if before.is_empty() || before.ends_with('*') || before.ends_with('\\') {
        return false;
    }
    let cut = before.len();
    out.replace_range(cut..cut + wrap.len(), "");
    true
}

// Only attach to a nearby base on the same line. A font change alone
// (e.g. a small digit in a heading) is not evidence of a script.
fn script_tags(base: &Span, s: &Span, baseline: f32) -> Option<(&'static str, &'static str)> {
    let size = base.font_size;
    let shift = s.y - baseline;
    let gap = s.x - (base.x + base.width);
    if base.kind != SpanKind::Text
        || s.space_before
        || s.font_size > size * 0.85
        || (base.y - baseline).abs() > size * 0.1
        // TeX subscript drop is ~0.15 em, and coordinate rounding can land a
        // real script just under that. Same-baseline small type stays below.
        || !(0.10..0.45).contains(&(shift.abs() / size))
        || gap.abs() > size * 0.35
        || s.text.trim().is_empty()
    {
        return None;
    }
    Some(if shift > 0.0 {
        ("<sup>", "</sup>")
    } else {
        ("<sub>", "</sub>")
    })
}

fn push_script(out: &mut String, text: &str, (open, close): (&str, &str)) {
    out.push_str(open);
    // Keep literal symbols (including bold footnote stars) inside the tag.
    for ch in text.chars() {
        match ch {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '*' => out.push_str("&#42;"),
            _ => out.push(ch),
        }
    }
    out.push_str(close);
}

fn style_line(line: &VLine<'_>) -> String {
    wrap_linked_runs(&line.spans, |chunk, i, s| {
        if s.kind == SpanKind::Image {
            push_image_mark(chunk, &s.text);
            return;
        }
        if i > 0 {
            if let Some(tags) = script_tags(line.spans[i - 1], s, line.y) {
                push_script(chunk, &s.text, tags);
                return;
            }
        }
        push_span(chunk, s, true);
    })
}

/// Append one span, restoring the word break the extractor recorded but did
/// not emit as a glyph. Emphasis markers are optional so the plain-text
/// callers (line matching, running-margin detection) share the same joiner.
fn push_span(out: &mut String, s: &Span, styled: bool) {
    if s.space_before && !out.is_empty() && !out.ends_with(' ') {
        out.push(' ');
    }
    let t = s.text.as_str();
    let wrap = match (styled && !t.trim().is_empty(), s.bold, s.italic) {
        (true, true, true) => "***",
        (true, true, false) => "**",
        (true, false, true) => "*",
        _ => "",
    };
    if wrap.is_empty() {
        if styled {
            out.push_str(&escape_inline(t));
        } else {
            out.push_str(t);
        }
        return;
    }
    // Markers hug the text: `** Bold**` does not render as bold.
    let core = t.trim();
    let lead = &t[..t.len() - t.trim_start().len()];
    let trail = &t[t.trim_end().len()..];
    let reopened = continue_emphasis(out, wrap);
    out.push_str(lead);
    if !reopened {
        out.push_str(wrap);
    }
    out.push_str(&escape_inline(core));
    out.push_str(wrap);
    out.push_str(trail);
}

fn image_block(lines: &[VLine<'_>]) -> String {
    let mut out = String::new();
    for line in lines {
        for s in &line.spans {
            if s.kind == SpanKind::Image {
                push_image_mark(&mut out, &s.text);
            }
        }
    }
    out
}

fn push_image_mark(out: &mut String, filename: &str) {
    out.push(IMAGE_MARK);
    out.push_str(filename);
    out.push(IMAGE_MARK);
}

fn is_mono_line(line: &VLine<'_>) -> bool {
    let text: Vec<_> = line
        .spans
        .iter()
        .filter(|s| s.kind == SpanKind::Text)
        .collect();
    !text.is_empty() && text.iter().all(|s| s.mono)
}

fn median_size(spans: &[&Span]) -> f32 {
    let mut items: Vec<(f32, usize)> = spans
        .iter()
        .filter(|s| s.kind == SpanKind::Text && s.font_size > 0.1)
        .map(|s| (s.font_size, s.text.len().max(1)))
        .collect();
    if items.is_empty() {
        return 12.0;
    }
    items.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(Ordering::Equal));
    let total: usize = items.iter().map(|(_, n)| n).sum();
    let mut acc = 0usize;
    for (size, n) in items {
        acc += n;
        if acc * 2 >= total {
            return size;
        }
    }
    12.0
}

fn running_margins(pages: &[PageLayout]) -> (Vec<String>, Vec<String>) {
    if pages.len() < 3 {
        return (Vec::new(), Vec::new());
    }
    let mut heads: HashMap<String, usize> = HashMap::new();
    let mut foots: HashMap<String, usize> = HashMap::new();
    for page in pages {
        let (first, last) = first_last(page);
        if let Some(t) = first {
            if !t.is_empty() && t.len() < 80 {
                *heads.entry(t).or_insert(0) += 1;
            }
        }
        if let Some(t) = last {
            if !t.is_empty() && t.len() < 80 {
                *foots.entry(t).or_insert(0) += 1;
            }
        }
    }
    let keep = |freq: HashMap<String, usize>| {
        freq.into_iter()
            .filter(|(_, n)| *n >= 3)
            .map(|(t, _)| t)
            .collect()
    };
    (keep(heads), keep(foots))
}

fn first_last(page: &PageLayout) -> (Option<String>, Option<String>) {
    let mut max_y = f32::MIN;
    let mut min_y = f32::MAX;
    let mut n = 0usize;
    for s in &page.spans {
        if s.kind != SpanKind::Text {
            continue;
        }
        n += 1;
        max_y = max_y.max(s.y);
        min_y = min_y.min(s.y);
    }
    if n == 0 {
        return (None, None);
    }
    (
        Some(band_text(&page.spans, max_y)),
        Some(band_text(&page.spans, min_y)),
    )
}

fn band_text(spans: &[Span], y: f32) -> String {
    let mut band: Vec<&Span> = spans
        .iter()
        .filter(|s| s.kind == SpanKind::Text && (s.y - y).abs() < 6.0)
        .collect();
    band.sort_by(|a, b| a.x.partial_cmp(&b.x).unwrap_or(Ordering::Equal));
    let mut out = String::new();
    for s in band {
        push_span(&mut out, s, false);
    }
    out.trim().to_string()
}

pub(super) struct VLine<'a> {
    y: f32,
    col: usize,
    spans: Vec<&'a Span>,
}

fn visual_lines<'a>(spans: &[&'a Span], cols: &[usize]) -> Vec<VLine<'a>> {
    let mut order: Vec<usize> = (0..spans.len()).collect();
    order.sort_by(|&i, &j| {
        cols[i]
            .cmp(&cols[j])
            .then_with(|| {
                spans[j]
                    .y
                    .partial_cmp(&spans[i].y)
                    .unwrap_or(Ordering::Equal)
            })
            .then_with(|| {
                spans[i]
                    .x
                    .partial_cmp(&spans[j].x)
                    .unwrap_or(Ordering::Equal)
            })
    });
    let mut lines: Vec<VLine<'a>> = Vec::new();
    let mut line_size = 0.0f32;
    for i in order {
        let s = spans[i];
        let col = cols[i];
        if let Some(last) = lines.last_mut() {
            // Measure against the larger text so a superscript joins its line.
            let thresh = (s.font_size.max(line_size) * 0.45).max(2.0);
            if last.col == col && (last.y - s.y).abs() < thresh {
                last.spans.push(s);
                // The baseline is the main text's, not a raised exponent's.
                if s.font_size > line_size {
                    last.y = s.y;
                    line_size = s.font_size;
                }
                continue;
            }
        }
        line_size = s.font_size;
        lines.push(VLine {
            y: s.y,
            col,
            spans: vec![s],
        });
    }
    rehome_scripts(&mut lines);
    for line in &mut lines {
        line.spans
            .sort_by(|a, b| a.x.partial_cmp(&b.x).unwrap_or(Ordering::Equal));
    }
    lines.retain(|line| !line.spans.is_empty());
    lines
}

fn line_font_size(line: &VLine<'_>) -> f32 {
    line.spans
        .iter()
        .map(|s| s.font_size)
        .fold(0.0f32, f32::max)
}

/// A raised equation number can sit closer to a superscript than the formula
/// baseline does, so the first top-to-bottom pass parks the script on the
/// number. Move it onto the nearer line once every baseline exists.
fn rehome_scripts(lines: &mut [VLine<'_>]) {
    let sizes: Vec<f32> = lines.iter().map(line_font_size).collect();
    let n = lines.len();
    let mut moved: Vec<Vec<&Span>> = (0..n).map(|_| Vec::new()).collect();
    for (li, line) in lines.iter().enumerate() {
        for &s in &line.spans {
            let mut dest = li;
            if s.kind == SpanKind::Text && s.font_size <= sizes[li] * 0.85 {
                let mut best_dy = (line.y - s.y).abs();
                for (oi, other) in lines.iter().enumerate() {
                    if oi == li || other.col != line.col {
                        continue;
                    }
                    let thresh = (s.font_size.max(sizes[oi]) * 0.45).max(2.0);
                    let dy = (other.y - s.y).abs();
                    if dy < thresh && dy < best_dy {
                        dest = oi;
                        best_dy = dy;
                    }
                }
            }
            moved[dest].push(s);
        }
    }
    for (line, spans) in lines.iter_mut().zip(moved) {
        line.spans = spans;
    }
}

pub(super) fn plain_line(line: &VLine<'_>) -> String {
    let mut out = String::new();
    for s in &line.spans {
        if s.kind != SpanKind::Image {
            push_span(&mut out, s, false);
        }
    }
    let trimmed = out.trim();
    if trimmed.len() == out.len() {
        out
    } else {
        trimmed.to_string()
    }
}

pub(super) fn linked_cell_text(spans: &[&Span]) -> String {
    wrap_linked_runs(spans, |out, _, s| {
        if s.space_before && !out.is_empty() && !out.ends_with(' ') {
            out.push(' ');
        }
        out.push_str(s.text.trim());
    })
}

fn wrap_span_text(span: &Span, text: &str) -> String {
    match span.uri.as_deref() {
        Some(uri) if !text.is_empty() => crate::markdown_link(text, uri),
        _ => text.to_string(),
    }
}

/// Style or join a run of spans, wrapping consecutive spans that share a URI.
fn wrap_linked_runs(spans: &[&Span], mut push: impl FnMut(&mut String, usize, &Span)) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < spans.len() {
        let uri = spans[i].uri.as_deref();
        let mut j = i + 1;
        while j < spans.len() && spans[j].uri.as_deref() == uri {
            j += 1;
        }
        if spans[i].space_before && !out.is_empty() && !out.ends_with(' ') {
            out.push(' ');
        }
        let mut chunk = String::new();
        for (k, span) in spans.iter().enumerate().take(j).skip(i) {
            push(&mut chunk, k, span);
        }
        match uri {
            Some(uri) if !chunk.trim().is_empty() => {
                out.push_str(&crate::markdown_link(chunk.trim(), uri));
            }
            _ => out.push_str(&chunk),
        }
        i = j;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::layout::PathRect;

    #[test]
    fn named_section_titles_are_headings() {
        assert_eq!(
            format_page("Abstract\n\nBody copy goes here."),
            "### Abstract\n\nBody copy goes here."
        );
        assert_eq!(
            format_page("Introduction\n\nBody copy goes here."),
            "# Introduction\n\nBody copy goes here."
        );
        for title in [
            "References",
            "Bibliography",
            "Conclusion",
            "Conclusions",
            "Acknowledgements",
            "Acknowledgments",
            "Related Work",
            "Related Works",
        ] {
            let md = format_page(&format!("{title}\n\nBody copy goes here."));
            assert!(md.starts_with(&format!("## {title}")), "{title} -> {md}");
        }
    }

    fn sp(text: &str, x: f32, y: f32, size: f32) -> Span {
        Span {
            text: text.into(),
            x,
            y,
            width: text.chars().count() as f32 * size * 0.5,
            height: size,
            font_size: size,
            bold: false,
            italic: false,
            mono: false,
            kind: SpanKind::Text,
            mcid: None,
            space_before: false,
            uri: None,
        }
    }

    #[test]
    fn paragraph_lines_are_rejoined() {
        let raw = "This is a paragraph\nthat wraps across\ntwo lines.";
        assert_eq!(
            format_page(raw),
            "This is a paragraph that wraps across two lines."
        );
    }

    #[test]
    fn all_caps_short_line_becomes_h2() {
        let raw = "INTRODUCTION\n\nBody copy goes here.";
        assert_eq!(format_page(raw), "## INTRODUCTION\n\nBody copy goes here.");
    }

    #[test]
    fn numbered_heading_levels() {
        assert_eq!(heading_level("1. Overview"), Some(1));
        assert_eq!(heading_level("1.2 Details"), Some(2));
        assert_eq!(heading_level("1.2.3 Sub-detail"), Some(3));
    }

    #[test]
    fn bullets_become_markdown_list() {
        let raw = "- apples\n- oranges\n- pears";
        assert_eq!(format_page(raw), "- apples\n- oranges\n- pears");
    }

    #[test]
    fn unicode_bullets_become_markdown_list() {
        let raw = "\u{2022} alpha\n\u{2022} beta";
        assert_eq!(format_page(raw), "- alpha\n- beta");
    }

    #[test]
    fn ordered_list_is_preserved() {
        let raw = "1. first\n2. second\n3. third";
        assert_eq!(format_page(raw), "1. first\n2. second\n3. third");
    }

    #[test]
    fn empty_blocks_produce_no_markdown() {
        assert_eq!(format_page("\n\n"), "");
    }

    #[test]
    fn font_size_promotes_title() {
        let page = PageLayout {
            text: String::new(),
            spans: vec![
                sp("Big Title", 50.0, 700.0, 24.0),
                sp(
                    "Body text that is long enough to stay a paragraph.",
                    50.0,
                    660.0,
                    12.0,
                ),
            ],
            rects: Vec::new(),
        };
        let md = format_pages(&[page], &HashMap::new());
        assert!(md[0].starts_with("# Big Title"), "{}", md[0]);
        assert!(md[0].contains("Body text"));
    }

    #[test]
    fn hyphenation_joins_wrapped_words() {
        let page = PageLayout {
            text: String::new(),
            spans: vec![
                sp("hyphen-", 50.0, 700.0, 12.0),
                sp("ation works", 50.0, 686.0, 12.0),
            ],
            rects: Vec::new(),
        };
        let md = format_pages(&[page], &HashMap::new());
        assert_eq!(md[0], "hyphenation works");
    }

    #[test]
    fn line_end_hyphen_keeps_compound_before_uppercase_or_digit() {
        let md = page_of(vec![
            sp("Density-", 50.0, 700.0, 12.0),
            sp("Based clustering", 50.0, 686.0, 12.0),
        ]);
        assert_eq!(md, "Density-Based clustering");

        let md = page_of(vec![
            sp("see DB-", 50.0, 700.0, 12.0),
            sp("SCAN requires", 50.0, 686.0, 12.0),
        ]);
        assert_eq!(md, "see DB-SCAN requires");

        let md = page_of(vec![
            sp("Accessed: 2025-10-", 50.0, 700.0, 12.0),
            sp("20.", 50.0, 686.0, 12.0),
        ]);
        assert_eq!(md, "Accessed: 2025-10-20.");
    }

    #[test]
    fn wrapped_compound_keeps_hyphen_when_seen_unwrapped() {
        let md = page_of(vec![
            sp("scaling inference-time reasoning", 50.0, 714.0, 12.0),
            sp("and later inference-", 50.0, 700.0, 12.0),
            sp("time samples help", 50.0, 686.0, 12.0),
        ]);
        assert!(md.contains("inference-time samples"), "{md}");
        assert!(!md.contains("inferencetime"), "{md}");
    }

    #[test]
    fn wrapped_compound_uses_unwrapped_form_from_another_page() {
        let pages = vec![
            PageLayout {
                text: String::new(),
                spans: vec![sp("use min-centroid selection", 50.0, 700.0, 12.0)],
                rects: Vec::new(),
            },
            PageLayout {
                text: String::new(),
                spans: vec![
                    sp("the min-", 50.0, 700.0, 12.0),
                    sp("centroid trace wins", 50.0, 686.0, 12.0),
                ],
                rects: Vec::new(),
            },
        ];
        let md = format_pages(&pages, &HashMap::new());
        assert!(md[1].contains("min-centroid trace"), "{}", md[1]);
        assert!(!md[1].contains("mincentroid"), "{}", md[1]);
    }

    #[test]
    fn wrapped_url_rejoins_without_a_space() {
        let md = page_of(vec![
            sp("see https://ai.meta.", 50.0, 728.0, 12.0),
            sp("com/blog/meta-llama-3-1/.", 50.0, 714.0, 12.0),
        ]);
        assert_eq!(md, "see https://ai.meta.com/blog/meta-llama-3-1/.");

        let md = page_of(vec![
            sp("see https://", 50.0, 728.0, 12.0),
            sp(
                "huggingface.co/mistralai/Mistral-7B-v0.1.",
                50.0,
                714.0,
                12.0,
            ),
        ]);
        assert_eq!(md, "see https://huggingface.co/mistralai/Mistral-7B-v0.1.");

        let md = page_of(vec![
            sp("see https://huggingface.co/meta-llama/", 50.0, 728.0, 12.0),
            sp("Llama-3.3-70B-Instruct.", 50.0, 714.0, 12.0),
        ]);
        assert_eq!(
            md,
            "see https://huggingface.co/meta-llama/Llama-3.3-70B-Instruct."
        );
    }

    #[test]
    fn finished_url_still_takes_a_space_before_the_next_word() {
        let md = page_of(vec![
            sp("see https://example.com/foo", 50.0, 700.0, 12.0),
            sp("Accessed later.", 50.0, 686.0, 12.0),
        ]);
        assert_eq!(md, "see https://example.com/foo Accessed later.");
    }

    #[test]
    fn columns_read_left_then_right() {
        let mut spans = Vec::new();
        for i in 0..4 {
            spans.push(sp("L", 20.0, 700.0 - i as f32 * 14.0, 12.0));
            spans.push(sp("R", 320.0, 700.0 - i as f32 * 14.0, 12.0));
        }
        let page = PageLayout {
            text: String::new(),
            spans,
            rects: Vec::new(),
        };
        let md = format_pages(&[page], &HashMap::new());
        let left_at = md[0].find('L').unwrap();
        let right_at = md[0].rfind('R').unwrap();
        assert!(left_at < right_at, "{}", md[0]);
    }

    #[test]
    fn two_column_prose_is_not_a_table() {
        let left = [
            "of tokens, and show that it is possible to train",
            "state-of-the-art models using publicly available",
            "datasets exclusively, without resorting to closed",
            "sources that would prevent a full release.",
        ];
        let right = [
            "that the performance of a 7B model continues to",
            "improve even after 1T tokens of extra training.",
            "The focus of this work is to train a series of",
            "language models that achieve strong results.",
        ];
        let mut spans = Vec::new();
        for i in 0..4 {
            spans.push(sp(left[i], 20.0, 700.0 - i as f32 * 14.0, 12.0));
            spans.push(sp(right[i], 320.0, 700.0 - i as f32 * 14.0, 12.0));
        }
        let page = PageLayout {
            text: String::new(),
            spans,
            rects: Vec::new(),
        };
        let md = format_pages(&[page], &HashMap::new());
        assert!(!md[0].contains("| --- |"), "{}", md[0]);
        let l = md[0].find("of tokens").expect(&md[0]);
        let r = md[0].find("7B model").expect(&md[0]);
        assert!(l < r, "{}", md[0]);
    }

    #[test]
    fn running_headers_are_stripped() {
        let pages: Vec<PageLayout> = (0..3)
            .map(|i| PageLayout {
                text: String::new(),
                spans: vec![
                    sp("CONFIDENTIAL", 50.0, 780.0, 9.0),
                    sp(&format!("Page body {i}"), 50.0, 700.0, 12.0),
                ],
                rects: Vec::new(),
            })
            .collect();
        let md = format_pages(&pages, &HashMap::new());
        for page in &md {
            assert!(!page.contains("CONFIDENTIAL"), "{page}");
            assert!(page.contains("Page body"));
        }
    }

    #[test]
    fn tagged_heading_wins() {
        let mut span = sp("Tagged", 50.0, 700.0, 12.0);
        span.mcid = Some(1);
        let page = PageLayout {
            text: String::new(),
            spans: vec![span],
            rects: Vec::new(),
        };
        let mut roles = RoleMap::new();
        roles.insert((0, 1), Role::Heading(2));
        let md = format_pages(&[page], &roles);
        assert_eq!(md[0], "## Tagged");
    }

    #[test]
    fn outline_title_sets_heading_level() {
        let page = PageLayout {
            text: String::new(),
            spans: vec![
                sp("Background", 50.0, 700.0, 12.0),
                sp(
                    "This is a paragraph of body text that should remain a paragraph.",
                    50.0,
                    660.0,
                    12.0,
                ),
            ],
            rects: Vec::new(),
        };
        let outline = OutlineHeadings::from_titles(&[(Some(0), "Background", 1)]);
        let md = format_pages_with_indices(&[page], &HashMap::new(), None, &outline);
        assert!(md[0].starts_with("# Background"), "{}", md[0]);
        assert!(
            md[0].contains("This is a paragraph of body text that should remain a paragraph."),
            "{}",
            md[0]
        );
    }

    #[test]
    fn outline_dest_page_does_not_match_other_pages() {
        let page = |text: &str| PageLayout {
            text: String::new(),
            spans: vec![sp(text, 50.0, 700.0, 12.0)],
            rects: Vec::new(),
        };
        let outline = OutlineHeadings::from_titles(&[(Some(0), "Background", 2)]);
        let md = format_pages_with_indices(
            &[page("Background"), page("Background")],
            &HashMap::new(),
            None,
            &outline,
        );
        assert_eq!(md[0], "## Background");
        assert_eq!(md[1], "Background");
    }

    #[test]
    fn format_pages_with_indices_uses_original_page_for_roles() {
        let mut span = sp("Tagged", 50.0, 700.0, 12.0);
        span.mcid = Some(1);
        let page = PageLayout {
            text: String::new(),
            spans: vec![span],
            rects: Vec::new(),
        };
        let mut roles = RoleMap::new();
        roles.insert((4, 1), Role::Heading(2));
        let md = format_pages_with_indices(
            std::slice::from_ref(&page),
            &roles,
            Some(&[4]),
            &OutlineHeadings::default(),
        );
        assert_eq!(md[0], "## Tagged");
        let missed = format_pages(&[page], &roles);
        assert_eq!(missed[0], "Tagged");
    }

    #[test]
    fn bold_and_italic_wrap() {
        let mut bold = sp("bold word.", 50.0, 700.0, 12.0);
        bold.bold = true;
        let mut italic = sp("italic word.", 50.0, 660.0, 12.0);
        italic.italic = true;
        let page = PageLayout {
            text: String::new(),
            spans: vec![bold, italic],
            rects: Vec::new(),
        };
        let md = format_pages(&[page], &HashMap::new());
        assert!(md[0].contains("**bold word.**"), "{}", md[0]);
        assert!(md[0].contains("*italic word.*"), "{}", md[0]);
    }

    #[test]
    fn bold_italic_and_image_spans() {
        let mut both = sp("both.", 50.0, 700.0, 12.0);
        both.bold = true;
        both.italic = true;
        let image = Span {
            text: "img-001.jpg".into(),
            x: 50.0,
            y: 640.0,
            width: 1.0,
            height: 1.0,
            font_size: 1.0,
            bold: false,
            italic: false,
            mono: false,
            kind: SpanKind::Image,
            mcid: None,
            space_before: false,
            uri: None,
        };
        let page = PageLayout {
            text: String::new(),
            spans: vec![both, image],
            rects: Vec::new(),
        };
        let md = format_pages(&[page], &HashMap::new());
        assert!(md[0].contains("***both.***"), "{}", md[0]);
        assert!(md[0].contains('\u{0001}'));
    }

    #[test]
    fn running_footers_are_stripped() {
        let pages: Vec<PageLayout> = (0..3)
            .map(|i| PageLayout {
                text: String::new(),
                spans: vec![
                    sp(&format!("Page body {i}"), 50.0, 700.0, 12.0),
                    sp("Page 1 of 3", 50.0, 40.0, 9.0),
                ],
                rects: Vec::new(),
            })
            .collect();
        let md = format_pages(&pages, &HashMap::new());
        for page in &md {
            assert!(!page.contains("Page 1 of 3"), "{page}");
            assert!(page.contains("Page body"));
        }
    }

    #[test]
    fn monospace_block_is_fenced() {
        let mut a = sp("fn main() {", 50.0, 700.0, 10.0);
        a.mono = true;
        let mut b = sp("}", 50.0, 686.0, 10.0);
        b.mono = true;
        let page = PageLayout {
            text: String::new(),
            spans: vec![a, b],
            rects: Vec::new(),
        };
        let md = format_pages(&[page], &HashMap::new());
        assert!(md[0].starts_with("```"));
        assert!(md[0].contains("fn main() {"));
    }

    #[test]
    fn borderless_aligned_columns_become_table() {
        let page = PageLayout {
            text: String::new(),
            spans: vec![
                sp("Name", 20.0, 700.0, 12.0),
                sp("Age", 200.0, 700.0, 12.0),
                sp("Ada", 20.0, 686.0, 12.0),
                sp("36", 200.0, 686.0, 12.0),
            ],
            rects: Vec::new(),
        };
        let md = format_pages(&[page], &HashMap::new());
        assert!(md[0].contains("| Name | Age |"), "{}", md[0]);
        assert!(md[0].contains("| Ada | 36 |"), "{}", md[0]);
    }

    #[test]
    fn ruled_rects_become_table() {
        let page = PageLayout {
            text: String::new(),
            spans: vec![
                sp("A", 10.0, 28.0, 10.0),
                sp("B", 60.0, 28.0, 10.0),
                sp("C", 10.0, 8.0, 10.0),
                sp("D", 60.0, 8.0, 10.0),
            ],
            rects: vec![
                PathRect {
                    x: 0.0,
                    y: 0.0,
                    w: 100.0,
                    h: 40.0,
                },
                PathRect {
                    x: 0.0,
                    y: 0.0,
                    w: 50.0,
                    h: 40.0,
                },
                PathRect {
                    x: 0.0,
                    y: 20.0,
                    w: 100.0,
                    h: 20.0,
                },
            ],
        };
        let md = format_pages(&[page], &HashMap::new());
        assert!(md[0].contains("| A | B |"), "{}", md[0]);
        assert!(md[0].contains("| C | D |"), "{}", md[0]);
    }

    fn page_of(spans: Vec<Span>) -> String {
        let page = PageLayout {
            text: String::new(),
            spans,
            rects: Vec::new(),
        };
        format_pages(&[page], &HashMap::new()).remove(0)
    }

    /// Marker and item text as separate spans, with a hanging-indent gap
    /// wide enough that borderless-table detection would otherwise split them.
    fn hung(marker: &str, mx: f32, text: &str, tx: f32, y: f32) -> [Span; 2] {
        let mut item = sp(text, tx, y, 10.0);
        item.space_before = true;
        [sp(marker, mx, y, 10.0), item]
    }

    fn styled(mut span: Span, bold: bool, italic: bool) -> Span {
        span.bold = bold;
        span.italic = italic;
        span
    }

    /// Two columns of prose, then a table spanning both under a caption.
    fn two_columns_over_a_table() -> Vec<Span> {
        let mut spans = Vec::new();
        for i in 0..6 {
            let y = 700.0 - i as f32 * 14.0;
            spans.push(sp(
                &format!("left column prose line number {i} reads on"),
                20.0,
                y,
                10.0,
            ));
            spans.push(sp(
                &format!("right column prose line number {i} reads on"),
                300.0,
                y,
                10.0,
            ));
        }
        spans.push(sp(
            "Table 1: a caption that runs the full width of the page under the prose",
            20.0,
            600.0,
            10.0,
        ));
        for (r, row) in [
            ["Model", "Score", "Cost"],
            ["Base", "27.3", "3.3"],
            ["Big", "28.4", "2.3"],
        ]
        .iter()
        .enumerate()
        {
            let y = 580.0 - r as f32 * 14.0;
            for (c, cell) in row.iter().enumerate() {
                spans.push(sp(cell, 20.0 + c as f32 * 200.0, y, 10.0));
            }
        }
        spans
    }

    #[test]
    fn full_width_table_under_two_columns_stays_whole() {
        let md = page_of(two_columns_over_a_table());
        assert!(md.contains("| Model | Score | Cost |"), "{md}");
        assert!(md.contains("| Big | 28.4 | 2.3 |"), "{md}");
        let left = md.find("left column prose line number 5").expect(&md);
        let right = md.find("right column prose line number 0").expect(&md);
        let table = md.find("| Model").expect(&md);
        assert!(left < right && right < table, "{md}");
    }

    #[test]
    fn table_rows_may_leave_cells_empty() {
        let mut spans = Vec::new();
        let rows: [&[(&str, f32)]; 4] = [
            &[("Dataset", 20.0), ("Method", 120.0), ("Score", 260.0)],
            &[("CISC", 120.0), ("13.0", 260.0)],
            &[("AQuA", 20.0), ("Vec", 120.0), ("8.9", 260.0)],
            &[("CISC", 120.0), ("11.0", 260.0)],
        ];
        for (r, row) in rows.iter().enumerate() {
            for &(text, x) in row.iter() {
                spans.push(sp(text, x, 700.0 - r as f32 * 12.0, 10.0));
            }
        }
        let md = page_of(spans);
        assert!(md.contains("|  | CISC | 13.0 |"), "{md}");
        assert!(md.contains("| AQuA | Vec | 8.9 |"), "{md}");
    }

    #[test]
    fn a_label_between_rows_folds_into_the_nearer_one() {
        let mut spans = vec![
            sp("Set", 20.0, 714.0, 10.0),
            sp("Method", 120.0, 714.0, 10.0),
            sp("Score", 260.0, 714.0, 10.0),
        ];
        for r in 0..4 {
            let y = 700.0 - r as f32 * 14.0;
            spans.push(sp(&format!("m{r}"), 120.0, y, 10.0));
            spans.push(sp(&format!("{r}.5"), 260.0, y, 10.0));
        }
        // A multirow label centred between the middle rows, nearer the third.
        spans.push(sp("Group", 20.0, 700.0 - 14.0 * 1.6, 10.0));
        let md = page_of(spans);
        assert!(md.contains("| Group | m2 | 2.5 |"), "{md}");
        // Header, separator, and four rows: the label took no row of its own.
        assert_eq!(md.lines().count(), 6, "{md}");
    }

    #[test]
    fn justified_prose_is_not_a_table() {
        // Loose justification opens word gaps wider than a table gutter;
        // the next line's words ignore those gutters.
        let first = ["We", "computed", "the", "reduction", "for", "each"];
        let second = ["(dataset, model)", "combination by", "running"];
        let mut spans = Vec::new();
        for (i, w) in first.iter().enumerate() {
            spans.push(sp(w, 20.0 + i as f32 * 45.0, 700.0, 10.0));
        }
        for (i, w) in second.iter().enumerate() {
            spans.push(sp(w, 20.0 + i as f32 * 95.0, 686.0, 10.0));
        }
        let md = page_of(spans);
        assert!(!md.contains("| --- |"), "{md}");
    }

    #[test]
    fn section_numbers_and_equations_are_not_tables() {
        let md = page_of(vec![
            sp("3", 20.0, 700.0, 10.0),
            sp("Experiments", 40.0, 700.0, 10.0),
            sp("3.1", 20.0, 686.0, 10.0),
            sp("Datasets", 40.0, 686.0, 10.0),
        ]);
        assert!(!md.contains("| --- |"), "{md}");
        let md = page_of(vec![
            sp("x = y", 120.0, 700.0, 10.0),
            sp("(11)", 300.0, 700.0, 10.0),
            sp("a + b", 120.0, 686.0, 10.0),
            sp("(12)", 300.0, 686.0, 10.0),
        ]);
        assert!(!md.contains("| --- |"), "{md}");
    }

    #[test]
    fn math_stacked_under_a_numbered_equation_is_not_a_table() {
        let md = page_of(vec![
            sp("c = exp", 120.0, 700.0, 10.0),
            sp("(11)", 300.0, 700.0, 10.0),
            sp("P K", 110.0, 690.0, 10.0),
            sp("c j", 160.0, 690.0, 10.0),
            sp("j=1 exp", 110.0, 680.0, 8.0),
            sp("T", 160.0, 680.0, 8.0),
        ]);
        assert!(!md.contains("| --- |"), "{md}");
    }

    #[test]
    fn script_symbols_are_literal_even_in_bold_text() {
        let base = sp("A", 0.0, 100.0, 12.0);
        let note = styled(sp("*<&>", 6.0, 103.0, 8.0), true, false);
        let line = VLine {
            y: 100.0,
            col: 0,
            spans: vec![&base, &note],
        };
        assert_eq!(style_line(&line), "A<sup>&#42;&lt;&amp;&gt;</sup>");
    }

    #[test]
    fn scripts_require_a_nearby_base_and_a_clear_shift() {
        let base = sp("H", 0.0, 100.0, 12.0);
        let tags = |x, y, size| script_tags(&base, &sp("2", x, y, size), 100.0);
        assert_eq!(tags(6.0, 103.0, 8.0), Some(("<sup>", "</sup>")));
        assert_eq!(tags(6.0, 97.0, 8.0), Some(("<sub>", "</sub>")));
        // TeX's ~0.15 em subscript drop, including a rounded 0.14996 em miss.
        assert_eq!(tags(6.0, 98.2005, 8.0), Some(("<sub>", "</sub>")));
        assert_eq!(tags(6.0, 100.0, 8.0), None);
        assert_eq!(tags(6.0, 100.5, 8.0), None);
        assert_eq!(tags(6.0, 103.0, 12.0), None);
        assert_eq!(tags(60.0, 103.0, 8.0), None);
        // Same-size raised text and a distant footnote marker stay flat.
        assert_eq!(script_tags(&base, &sp("2", 6.0, 97.0, 12.0), 100.0), None);
        let mut far = sp("1", 40.0, 97.0, 8.0);
        far.space_before = true;
        assert_eq!(script_tags(&base, &far, 100.0), None);
    }

    #[test]
    fn superscript_joins_the_formula_rather_than_the_equation_number() {
        // Equation (3) in sample.pdf: the number sits between the two formula
        // lines, so a top-to-bottom pass first parks `d` on `(3)`.
        let md = page_of(vec![
            sp("P = {(ri, Emb(ri))},", 80.0, 626.0, 10.91),
            sp("(3)", 200.0, 616.87, 10.91),
            sp("d", 160.0, 612.35, 7.97),
            sp("Emb(ri) ∈ R", 100.0, 607.84, 10.91),
        ]);
        assert!(md.contains("Emb(ri) ∈ R<sup>d</sup>"), "{md}");
        assert!(!md.contains("d(3)"), "{md}");
        assert!(!md.contains("<sup>d</sup>(3)"), "{md}");
    }

    #[test]
    fn headings_keep_script_tags() {
        let md = page_of(vec![
            sp("Prompt for LLM", 20.0, 700.0, 14.0),
            sp("gen", 118.0, 698.4, 9.0),
            sp(
                "Body copy that is long enough to stay a paragraph under the heading.",
                20.0,
                670.0,
                10.0,
            ),
        ]);
        assert!(md.contains("LLM<sub>gen</sub>"), "{md}");
        assert!(!md.contains("LLMgen"), "{md}");
        assert!(
            md.lines()
                .any(|l| l.starts_with('#') && l.contains("<sub>")),
            "{md}"
        );
    }

    #[test]
    fn same_baseline_small_digits_are_not_scripts() {
        let md = page_of(vec![
            sp("H", 20.0, 700.0, 12.0),
            sp("2", 26.0, 700.0, 8.0),
            sp("O in 2026", 32.0, 700.0, 12.0),
        ]);
        assert!(!md.contains("<sub>"), "{md}");
        assert!(!md.contains("<sup>"), "{md}");
        assert!(md.contains("H2O in 2026"), "{md}");
    }

    #[test]
    fn superscripts_join_their_line() {
        let md = page_of(vec![
            sp("Model", 20.0, 700.0, 10.0),
            sp("Cost", 200.0, 700.0, 10.0),
            sp("Base", 20.0, 686.0, 10.0),
            sp("3.3 · 10", 200.0, 686.0, 10.0),
            sp("18", 240.0, 689.6, 7.0),
            sp("Big", 20.0, 672.0, 10.0),
            sp("2.3 · 10", 200.0, 672.0, 10.0),
            sp("19", 240.0, 675.6, 7.0),
        ]);
        assert!(md.contains("| Base | 3.3 · 10<sup>18</sup> |"), "{md}");
        assert!(md.contains("| Big | 2.3 · 10<sup>19</sup> |"), "{md}");
    }

    #[test]
    fn body_text_opening_with_a_hash_is_escaped() {
        let md = page_of(vec![sp("# of calls in the pipeline", 20.0, 700.0, 10.0)]);
        assert_eq!(md, "\\# of calls in the pipeline");
    }

    #[test]
    fn ordinary_text_does_not_become_markdown_syntax() {
        // Before → after HTML, verified with cmark-gfm / pandoc GFM:
        // `+ item` was <ul>; `\+ item` stays a paragraph.
        assert_eq!(
            page_of(vec![sp("+ plus list lookalike", 20.0, 700.0, 10.0)]),
            "\\+ plus list lookalike"
        );
        // `> quote` was <blockquote>.
        assert_eq!(
            page_of(vec![sp("> quoted line", 20.0, 700.0, 10.0)]),
            "\\> quoted line"
        );
        // `---` was <hr>.
        assert_eq!(page_of(vec![sp("---", 20.0, 700.0, 10.0)]), "\\---");
        // `*stars*` was <em>; flanking `*` is escaped. Spaced `*` is not.
        assert_eq!(
            page_of(vec![sp("See *literal stars* here.", 20.0, 700.0, 10.0)]),
            "See \\*literal stars\\* here."
        );
        assert_eq!(
            page_of(vec![sp("Area is 2 * 3 * 4 units.", 20.0, 700.0, 10.0)]),
            "Area is 2 * 3 * 4 units."
        );
        // `[docs](url)` was a link; `[1]` citations stay bare.
        assert_eq!(
            page_of(vec![sp(
                "See [docs](http://example.com) and [1].",
                20.0,
                700.0,
                10.0
            )]),
            "See \\[docs](http\\://example.com) and [1]."
        );
        // `<tag>` / `<http://...>` were HTML / autolink; `a < b` stays.
        assert_eq!(
            page_of(vec![sp(
                "Literal <tag> and <http://example.com>.",
                20.0,
                700.0,
                10.0
            )]),
            "Literal \\<tag> and \\<http\\://example.com>."
        );
        assert_eq!(
            page_of(vec![sp("Compare a < b and c > d.", 20.0, 700.0, 10.0)]),
            "Compare a < b and c > d."
        );
        // `&amp;` decoded to `&`; `Tom & Jerry` stays.
        assert_eq!(
            page_of(vec![sp("Token &amp; stays.", 20.0, 700.0, 10.0)]),
            "Token &amp;amp; stays."
        );
        assert_eq!(
            page_of(vec![sp("Tom & Jerry were here.", 20.0, 700.0, 10.0)]),
            "Tom & Jerry were here."
        );
        // Detected `-` / `*` / `1.` lists are still reconstructed.
        assert_eq!(
            page_of(vec![
                sp("- apples", 20.0, 700.0, 10.0),
                sp("- oranges", 20.0, 686.0, 10.0)
            ]),
            "- apples\n- oranges"
        );
        assert_eq!(
            page_of(vec![sp("1. standalone item", 20.0, 700.0, 10.0)]),
            "1. standalone item"
        );
    }

    #[test]
    fn heading_and_table_literal_markup_is_escaped() {
        let md = page_of(vec![
            sp("Title with *stars* inside", 20.0, 700.0, 18.0),
            sp(
                "Body paragraph after the heading stays body.",
                20.0,
                660.0,
                10.0,
            ),
        ]);
        assert!(md.contains("\\*stars\\*"), "{md}");
        assert!(!md.contains("Title with *stars*"), "{md}");

        let md = page_of(vec![
            sp("Name", 20.0, 700.0, 12.0),
            sp("Value", 200.0, 700.0, 12.0),
            sp("*star*", 20.0, 686.0, 12.0),
            sp("<tag>", 200.0, 686.0, 12.0),
        ]);
        assert!(md.contains("| \\*star\\* | \\<tag> |"), "{md}");
        assert!(!md.contains("| *star* |"), "{md}");
    }

    #[test]
    fn superscripts_still_emit_html_tags() {
        let mut exp = sp("20", 70.0, 703.6, 8.0);
        exp.space_before = false;
        let md = page_of(vec![
            sp("Value 10", 20.0, 700.0, 12.0),
            exp,
            sp("watts.", 82.0, 700.0, 12.0),
        ]);
        assert!(md.contains("10<sup>20</sup>"), "{md}");
    }

    #[test]
    fn neighbouring_runs_share_one_emphasis() {
        let mut second = styled(sp("words", 90.0, 700.0, 10.0), true, false);
        second.space_before = true;
        let mut tail = sp("mid sentence.", 120.0, 700.0, 10.0);
        tail.space_before = true;
        let md = page_of(vec![
            sp("We set", 20.0, 700.0, 10.0),
            styled(sp(" Bold", 50.0, 700.0, 10.0), true, false),
            second,
            tail,
        ]);
        assert_eq!(md, "We set **Bold words** mid sentence.");
    }

    #[test]
    fn hyphenated_italic_word_rejoins_across_lines() {
        let md = page_of(vec![
            sp("In", 20.0, 700.0, 10.0),
            styled(sp("Pro-", 40.0, 700.0, 10.0), false, true),
            styled(sp("ceedings of ACL", 20.0, 686.0, 10.0), false, true),
        ]);
        assert!(md.contains("*Proceedings of ACL*"), "{md}");
    }

    #[test]
    fn rotated_margin_text_leaves_the_flow() {
        let mut stamp = sp("arXiv:1706.03762v7", 5.0, 700.0, 20.0);
        stamp.width = 0.0;
        let md = page_of(vec![
            stamp,
            sp("First line of the abstract text.", 60.0, 700.0, 10.0),
            sp("Second line of the abstract text.", 60.0, 686.0, 10.0),
        ]);
        assert_eq!(
            md,
            "First line of the abstract text. Second line of the abstract text.\n\narXiv:1706.03762v7"
        );
    }

    #[test]
    fn a_larger_or_bold_heading_line_is_its_own_block() {
        let md = page_of(vec![
            sp("References", 20.0, 700.0, 12.0),
            sp("Samir Abdaljalil and others. 2025.", 20.0, 684.0, 10.0),
            sp("Sindex: semantic inconsistency.", 20.0, 672.0, 10.0),
        ]);
        assert!(md.starts_with("### References\n\n"), "{md}");
        let md = page_of(vec![
            styled(
                sp("A.1 Model Hyperparameters", 20.0, 700.0, 10.0),
                true,
                false,
            ),
            sp("For all our experiments, we set n = 20.", 20.0, 686.0, 10.0),
        ]);
        assert!(md.starts_with("## Model Hyperparameters\n\n"), "{md}");
    }

    #[test]
    fn a_blank_line_or_a_long_run_ends_a_table() {
        let mut spans = Vec::new();
        for r in 0..70 {
            let y = 1200.0 - r as f32 * 14.0;
            spans.push(sp(&format!("r{r}"), 20.0, y, 10.0));
            spans.push(sp(&format!("{r}.0"), 200.0, y, 10.0));
        }
        let md = page_of(spans);
        // Tables cap at 64 rows; the rest start a fresh table.
        assert_eq!(md.matches("| --- |").count(), 2, "{md}");
        let md = page_of(vec![
            sp("a", 20.0, 700.0, 10.0),
            sp("1", 200.0, 700.0, 10.0),
            sp("b", 20.0, 686.0, 10.0),
            sp("2", 200.0, 686.0, 10.0),
            sp("c", 20.0, 600.0, 10.0),
            sp("3", 200.0, 600.0, 10.0),
        ]);
        assert!(
            md.contains("| b | 2 |") && !md.contains("| c | 3 |"),
            "{md}"
        );
    }

    #[test]
    fn a_mostly_rotated_page_is_read_as_is() {
        let mut spans = Vec::new();
        for i in 0..3 {
            let mut s = sp(
                &format!("sideways {i}"),
                20.0 + i as f32 * 30.0,
                700.0,
                10.0,
            );
            s.width = 0.0;
            s.space_before = i > 0;
            spans.push(s);
        }
        let md = page_of(spans);
        assert_eq!(md, "sideways 0 sideways 1 sideways 2");
    }

    #[test]
    fn bold_labels_are_not_headings() {
        let md = page_of(vec![styled(
            sp("Cluster ID: 6", 20.0, 700.0, 10.0),
            true,
            false,
        )]);
        assert_eq!(md, "**Cluster ID: 6**");
        let md = page_of(vec![styled(
            sp("{question}", 20.0, 700.0, 10.0),
            true,
            false,
        )]);
        assert_eq!(md, "**{question}**");
    }

    #[test]
    fn wrapped_headings_cover_tagged_large_and_prose_followed_by_numbered_bold() {
        // Tagged 2-line heading.
        let mut h1 = sp("Tagged Title Line", 20.0, 700.0, 10.0);
        h1.mcid = Some(4);
        let mut h2 = sp("Continued Here", 20.0, 688.0, 10.0);
        h2.mcid = Some(4);
        let mut roles = RoleMap::new();
        roles.insert((0, 4), Role::Heading(2));
        let page = PageLayout {
            text: String::new(),
            spans: vec![h1, h2],
            rects: Vec::new(),
        };
        assert_eq!(
            format_pages(&[page], &roles)[0],
            "## Tagged Title Line Continued Here"
        );

        // Large 2-line title followed by body prose and a tightly spaced bold numbered heading.
        let md = page_of(vec![
            sp("A Very Large Two-Line", 20.0, 760.0, 22.0),
            sp("Document Banner", 20.0, 734.0, 22.0),
            sp(
                "Body paragraph line sits directly above a heading.",
                20.0,
                700.0,
                10.0,
            ),
            styled(sp("2.1 Tight Section", 20.0, 688.0, 10.0), true, false),
            sp("Section body text.", 20.0, 676.0, 10.0),
        ]);
        assert!(
            md.starts_with("# A Very Large Two-Line Document Banner\n\n"),
            "{md}"
        );
        assert!(md.contains("\n\n## Tight Section\n\n"), "{md}");
    }

    #[test]
    fn wrapped_list_handles_bold_bullet_and_single_ordered_item() {
        let mut text = sp("Bold bullet first line", 32.0, 700.0, 10.0);
        text.space_before = true;
        let md = page_of(vec![
            styled(sp("\u{2022}", 20.0, 700.0, 10.0), true, false),
            text,
            sp("and wrapped second line", 32.0, 688.0, 10.0),
        ]);
        assert_eq!(md, "- Bold bullet first line and wrapped second line");

        let single_ordered = page_of(vec![sp("1. standalone item", 20.0, 700.0, 10.0)]);
        assert_eq!(single_ordered, "1. standalone item");
    }

    #[test]
    fn nested_bullets_indent_from_starter_x() {
        let md = page_of(vec![
            sp("\u{2022} Parent one", 20.0, 700.0, 10.0),
            sp("\u{2022} Nested A", 38.0, 686.0, 10.0),
            sp("\u{2022} Nested B", 38.0, 672.0, 10.0),
            sp("\u{2022} Parent two", 20.0, 658.0, 10.0),
        ]);
        assert_eq!(md, "- Parent one\n  - Nested A\n  - Nested B\n- Parent two");
    }

    #[test]
    fn hung_nested_bullets_are_lists_not_tables() {
        let mut spans = Vec::new();
        spans.extend(hung("\u{2022}", 20.0, "Parent one", 48.0, 700.0));
        spans.extend(hung("\u{2022}", 48.0, "Nested A", 76.0, 686.0));
        spans.extend(hung("\u{2022}", 48.0, "Nested B", 76.0, 672.0));
        spans.extend(hung("\u{2022}", 20.0, "Parent two", 48.0, 658.0));
        let md = page_of(spans);
        assert_eq!(md, "- Parent one\n  - Nested A\n  - Nested B\n- Parent two");
        assert!(!md.contains('|'), "{md}");
    }

    #[test]
    fn hung_three_level_bullets_are_lists_not_tables() {
        let mut spans = Vec::new();
        spans.extend(hung("\u{2022}", 20.0, "Level one", 48.0, 700.0));
        spans.extend(hung("\u{25E6}", 48.0, "Level two", 76.0, 686.0));
        spans.extend(hung("-", 76.0, "Level three", 104.0, 672.0));
        spans.extend(hung("\u{2022}", 20.0, "Level one again", 48.0, 658.0));
        let md = page_of(spans);
        assert_eq!(
            md,
            "- Level one\n  - Level two\n    - Level three\n- Level one again"
        );
        assert!(!md.contains('|'), "{md}");
    }

    #[test]
    fn hung_mixed_bullets_and_numbers_are_lists_not_tables() {
        let mut spans = Vec::new();
        spans.extend(hung("1.", 20.0, "Ordered parent", 48.0, 700.0));
        spans.extend(hung("\u{2022}", 48.0, "Bullet child", 76.0, 686.0));
        spans.extend(hung("1.", 76.0, "Ordered grandchild", 104.0, 672.0));
        spans.extend(hung("2.", 20.0, "Ordered sibling", 48.0, 658.0));
        let md = page_of(spans);
        assert_eq!(
            md,
            "1. Ordered parent\n   - Bullet child\n     1. Ordered grandchild\n2. Ordered sibling"
        );
        assert!(!md.contains('|'), "{md}");
    }

    #[test]
    fn two_column_borderless_table_stays_a_table() {
        let md = page_of(vec![
            sp("Model", 20.0, 700.0, 10.0),
            sp("Score", 120.0, 700.0, 10.0),
            sp("Base", 20.0, 686.0, 10.0),
            sp("27.3", 120.0, 686.0, 10.0),
            sp("Big", 20.0, 672.0, 10.0),
            sp("28.4", 120.0, 672.0, 10.0),
        ]);
        assert!(md.contains("| Model | Score |"), "{md}");
        assert!(md.contains("| Base | 27.3 |"), "{md}");
        assert!(md.contains("| Big | 28.4 |"), "{md}");
        assert!(!md.contains("\n- "), "{md}");
    }

    #[test]
    fn three_level_nested_lists_use_commonmark_indent() {
        let md = page_of(vec![
            sp("1. Ordered parent", 20.0, 700.0, 10.0),
            sp("\u{2022} Bullet child", 40.0, 686.0, 10.0),
            sp("1. Ordered grandchild", 60.0, 672.0, 10.0),
            sp("2. Ordered sibling", 20.0, 658.0, 10.0),
        ]);
        assert_eq!(
            md,
            "1. Ordered parent\n   - Bullet child\n     1. Ordered grandchild\n2. Ordered sibling"
        );
    }

    #[test]
    fn wrapped_nested_item_joins_continuation() {
        let md = page_of(vec![
            sp("\u{2022} Parent wraps onto", 20.0, 700.0, 10.0),
            sp("a second parent line", 32.0, 686.0, 10.0),
            sp("\u{2022} Nested wraps onto", 40.0, 672.0, 10.0),
            sp("a second nested line", 52.0, 658.0, 10.0),
        ]);
        assert_eq!(
            md,
            "- Parent wraps onto a second parent line\n  - Nested wraps onto a second nested line"
        );
    }

    #[test]
    fn indented_paragraph_is_not_a_list() {
        let md = page_of(vec![
            sp("This paragraph starts at the margin.", 20.0, 700.0, 10.0),
            sp(
                "This indented line is still prose, not a list.",
                48.0,
                686.0,
                10.0,
            ),
            sp(
                "And it wraps once more at the same indent.",
                48.0,
                672.0,
                10.0,
            ),
        ]);
        assert!(!md.contains("\n- "), "{md}");
        assert!(!md.starts_with("- "), "{md}");
        assert!(md.contains("indented line is still prose"), "{md}");
    }

    #[test]
    fn tagged_list_depth_nests_even_when_x_matches() {
        let mut parent = sp("\u{2022} Tagged parent", 20.0, 700.0, 10.0);
        parent.mcid = Some(1);
        let mut child = sp("\u{2022} Tagged child", 20.0, 686.0, 10.0);
        child.mcid = Some(2);
        let page = PageLayout {
            text: String::new(),
            spans: vec![parent, child],
            rects: Vec::new(),
        };
        let mut roles = RoleMap::new();
        roles.insert((0, 1), Role::ListItem(1));
        roles.insert((0, 2), Role::ListItem(2));
        let md = format_pages(&[page], &roles);
        assert_eq!(md[0], "- Tagged parent\n  - Tagged child");
    }
}
