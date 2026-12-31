//! Table-of-contents lines: collapse dot leaders, keep title and page.

use super::escape::escape_inline;
use super::lines::{
    is_bullet_item, is_caption_line, is_numbered_heading, is_ordered_item, named_section,
};
use super::{plain_line, text_size, VLine};
use crate::extract::layout::SpanKind;

/// Consecutive TOC entries starting at `lines[i]`, formatted one per line
/// with leaders removed. Needs two entries so a lone "Wait... 3" stays prose.
pub(super) fn toc_at(lines: &[VLine<'_>], i: usize) -> Option<(usize, String)> {
    let mut j = i;
    let mut entries: Vec<(usize, usize)> = Vec::new();
    while j < lines.len() {
        if j > i {
            let size = text_size(&lines[j]).max(text_size(&lines[j - 1])).max(1.0);
            if (lines[j - 1].y - lines[j].y).abs() > size * 2.5 {
                break;
            }
        }
        if is_toc_entry_line(&lines[j]) {
            entries.push((j, j + 1));
            j += 1;
            continue;
        }
        let in_run = !entries.is_empty();
        if j + 1 < lines.len() && is_toc_wrap(&lines[j], &lines[j + 1], in_run) {
            let size = text_size(&lines[j + 1]).max(text_size(&lines[j])).max(1.0);
            if (lines[j].y - lines[j + 1].y).abs() > size * 2.5 {
                break;
            }
            entries.push((j, j + 2));
            j += 2;
            continue;
        }
        break;
    }
    if entries.len() < 2 {
        return None;
    }
    Some((j - i, format_entries(lines, &entries)))
}

/// True when a borderless-table candidate is really a TOC (leaders or
/// numbered titles with a page-number column).
pub(super) fn looks_like_toc_lines(lines: &[VLine<'_>]) -> bool {
    if lines.len() < 2 {
        return false;
    }
    let hits = lines.iter().filter(|l| is_toc_entry_line(l)).count();
    hits * 5 >= lines.len() * 4
}

fn format_entries(lines: &[VLine<'_>], entries: &[(usize, usize)]) -> String {
    let mut out = String::new();
    for (k, &(start, end)) in entries.iter().enumerate() {
        if k > 0 {
            out.push('\n');
        }
        out.push_str(&format_entry(&lines[start..end]));
    }
    out
}

fn format_entry(lines: &[VLine<'_>]) -> String {
    let mut titles: Vec<String> = Vec::new();
    let mut page = None;
    for line in lines {
        if let Some((title, p)) = toc_parts(line) {
            if !title.is_empty() {
                titles.push(escape_inline(&title));
            }
            page = Some(escape_inline(&p));
        } else {
            let plain = plain_line(line);
            if !plain.is_empty() {
                titles.push(escape_inline(&plain));
            }
        }
    }
    let title = titles.join(" ");
    match page {
        Some(p) if title.is_empty() => p,
        Some(p) => format!("{title} {p}"),
        None => title,
    }
}

fn is_toc_entry_line(line: &VLine<'_>) -> bool {
    toc_parts(line).is_some()
}

fn toc_parts(line: &VLine<'_>) -> Option<(String, String)> {
    let plain = plain_line(line);
    if let Some((title, page)) = split_toc_entry(&plain) {
        return Some((title.to_string(), page.to_string()));
    }
    gap_toc_entry(line)
}

/// Wrap of a long TOC title onto the line that holds the leaders / page.
fn is_toc_wrap(prev: &VLine<'_>, next: &VLine<'_>, in_run: bool) -> bool {
    if is_toc_entry_line(prev) || !is_toc_entry_line(next) {
        return false;
    }
    let prev_plain = plain_line(prev);
    if prev_plain.is_empty()
        || prev_plain.len() > 80
        || prev_plain.ends_with('.')
        || prev_plain.ends_with('?')
        || prev_plain.ends_with('!')
        || is_bullet_item(&prev_plain)
        || is_ordered_item(&prev_plain)
        || is_caption_line(&prev_plain)
    {
        return false;
    }
    let next_title = match toc_parts(next) {
        Some((title, _)) => title,
        None => return false,
    };
    // A new numbered entry is its own row, not a continuation.
    if is_numbered_heading(&next_title) {
        return false;
    }
    in_run || is_numbered_heading(&prev_plain)
}

fn split_toc_entry(text: &str) -> Option<(&str, &str)> {
    let t = text.trim();
    let (page_at, page) = trailing_page_number(t)?;
    let before = t[..page_at].trim_end();
    let leader_at = trailing_leader_start(before)?;
    let title = before[..leader_at].trim_end();
    if title.is_empty() {
        return None;
    }
    Some((title, page))
}

fn gap_toc_entry(line: &VLine<'_>) -> Option<(String, String)> {
    let spans: Vec<_> = line
        .spans
        .iter()
        .copied()
        .filter(|s| s.kind == SpanKind::Text && !s.text.trim().is_empty())
        .collect();
    if spans.len() < 2 {
        return None;
    }
    let last = spans[spans.len() - 1];
    let page = last.text.trim();
    if !is_page_number(page) {
        return None;
    }
    if spans
        .iter()
        .take(spans.len() - 1)
        .any(|s| is_leader_text(s.text.trim()))
    {
        // Leaders are a text-pattern job (`split_toc_entry`); mixed leftover
        // dots without a trailing page pattern are not a gap TOC.
        return None;
    }
    let mut title = String::new();
    for s in &spans[..spans.len() - 1] {
        if s.space_before && !title.is_empty() && !title.ends_with(' ') {
            title.push(' ');
        }
        let t = s.text.trim();
        if !title.is_empty() && !title.ends_with(' ') && !t.starts_with(' ') {
            title.push(' ');
        }
        title.push_str(t);
    }
    let title = title.trim();
    if title.is_empty() || !looks_like_toc_title(title) {
        return None;
    }
    let prev = spans[spans.len() - 2];
    let gap = last.x - (prev.x + prev.width);
    let em = prev.font_size.max(last.font_size).max(1.0);
    if gap < em * 2.0 {
        return None;
    }
    Some((title.to_string(), page.to_string()))
}

fn looks_like_toc_title(title: &str) -> bool {
    is_numbered_heading(title) || named_section(title).is_some()
}

fn trailing_page_number(s: &str) -> Option<(usize, &str)> {
    let bytes = s.as_bytes();
    let mut end = s.len();
    while end > 0 && bytes[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    let mut i = end;
    while i > 0 && bytes[i - 1].is_ascii_digit() {
        i -= 1;
    }
    let digits = end - i;
    if !(1..=4).contains(&digits) {
        return None;
    }
    if i > 0 {
        let prev = s[..i].chars().next_back()?;
        if !prev.is_whitespace() && leader_weight(prev) == 0 {
            return None;
        }
    }
    Some((i, &s[i..end]))
}

fn trailing_leader_start(s: &str) -> Option<usize> {
    let chars: Vec<(usize, char)> = s.char_indices().collect();
    if chars.is_empty() {
        return None;
    }
    let mut n = 0u32;
    let mut start = s.len();
    let mut i = chars.len();
    while i > 0 {
        i -= 1;
        let (off, c) = chars[i];
        let w = leader_weight(c);
        if w > 0 {
            n += w;
            start = off;
        } else if c.is_whitespace() && n > 0 {
            start = off;
        } else {
            break;
        }
    }
    (n >= 3).then_some(start)
}

fn is_leader_text(s: &str) -> bool {
    let mut n = 0u32;
    for c in s.chars() {
        let w = leader_weight(c);
        if w > 0 {
            n += w;
        } else if !c.is_whitespace() {
            return false;
        }
    }
    n >= 3
}

fn is_page_number(s: &str) -> bool {
    let n = s.len();
    (1..=4).contains(&n) && s.bytes().all(|b| b.is_ascii_digit())
}

fn leader_weight(c: char) -> u32 {
    match c {
        '…' | '\u{22EF}' => 3,
        '\u{2025}' => 2,
        '.' | '·' | '•' | '\u{2024}' | '\u{2027}' => 1,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::layout::{PageLayout, Span, SpanKind};
    use crate::pdf::test_pdf::build_xref_pdf;
    use crate::{convert_pdf_to_markdown, ConvertOptions};
    use std::collections::HashMap;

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
            alt: None,
            space_before: false,
            uri: None,
        }
    }

    fn page_of(spans: Vec<Span>) -> String {
        let page = PageLayout {
            text: String::new(),
            spans,
            rects: Vec::new(),
        };
        crate::heuristics::format_pages(&[page], &HashMap::new()).remove(0)
    }

    fn letter_pdf(content: &str) -> Vec<u8> {
        let mut body = format!(
            "\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<</Font<</F1 5 0 R>>>>/MediaBox[0 0 612 792]/Contents 4 0 R>> endobj
4 0 obj <</Length {}>>
stream
",
            content.len()
        )
        .into_bytes();
        body.extend_from_slice(content.as_bytes());
        body.extend_from_slice(b"\nendstream\nendobj\n");
        body.extend_from_slice(b"5 0 obj <</Type/Font/Subtype/Type1/BaseFont/Helvetica>> endobj\n");
        build_xref_pdf(&body)
    }

    fn markdown_of(content: &str) -> String {
        convert_pdf_to_markdown(&letter_pdf(content), &ConvertOptions::default())
            .unwrap()
            .markdown
            .trim()
            .to_string()
    }

    #[test]
    fn split_toc_entry_collapses_dot_and_ellipsis_leaders() {
        assert_eq!(
            split_toc_entry("1 Introduction ................................ 3"),
            Some(("1 Introduction", "3"))
        );
        assert_eq!(
            split_toc_entry("2 Methods . . . . . . 12"),
            Some(("2 Methods", "12"))
        );
        assert_eq!(split_toc_entry("3 Results…20"), Some(("3 Results", "20")));
        assert!(split_toc_entry("Wait... later").is_none());
        assert!(split_toc_entry("See Fig. 3").is_none());
        assert!(split_toc_entry("Version 1.2.3").is_none());
        assert!(split_toc_entry("1 Introduction 3").is_none());
    }

    #[test]
    fn single_span_leaders_emit_one_entry_per_line() {
        let md = page_of(vec![
            sp(
                "1 Introduction ................................ 3",
                72.0,
                700.0,
                12.0,
            ),
            sp(
                "2 Methods ..................................... 12",
                72.0,
                686.0,
                12.0,
            ),
            sp(
                "3 Results ..................................... 20",
                72.0,
                672.0,
                12.0,
            ),
        ]);
        assert_eq!(md, "1 Introduction 3\n2 Methods 12\n3 Results 20");
        assert!(!md.contains("..."));
        assert!(!md.contains('|'));

        assert_eq!(
            crate::heuristics::format_page(
                "1 Introduction ................................ 3\n2 Methods ..................................... 12\n3 Results ..................................... 20"
            ),
            "1 Introduction 3\n2 Methods 12\n3 Results 20"
        );
    }

    #[test]
    fn right_aligned_leaders_are_not_a_table() {
        let md = page_of(vec![
            sp("1 Introduction", 72.0, 700.0, 12.0),
            sp("................", 200.0, 700.0, 12.0),
            sp("3", 500.0, 700.0, 12.0),
            sp("2 Methods", 72.0, 686.0, 12.0),
            sp("................", 200.0, 686.0, 12.0),
            sp("12", 500.0, 686.0, 12.0),
            sp("3 Results", 72.0, 672.0, 12.0),
            sp("................", 200.0, 672.0, 12.0),
            sp("20", 500.0, 672.0, 12.0),
        ]);
        assert_eq!(md, "1 Introduction 3\n2 Methods 12\n3 Results 20");
        assert!(!md.contains('|'));
        assert!(!md.contains("..."));
    }

    #[test]
    fn nested_toc_indent_keeps_one_line_per_entry() {
        let md = page_of(vec![
            sp("1 Introduction", 72.0, 700.0, 12.0),
            sp("................", 220.0, 700.0, 12.0),
            sp("3", 500.0, 700.0, 12.0),
            sp("1.1 Background", 90.0, 686.0, 12.0),
            sp("................", 220.0, 686.0, 12.0),
            sp("4", 500.0, 686.0, 12.0),
            sp("1.2 Related Work", 90.0, 672.0, 12.0),
            sp("................", 220.0, 672.0, 12.0),
            sp("8", 500.0, 672.0, 12.0),
            sp("2 Methods", 72.0, 658.0, 12.0),
            sp("................", 220.0, 658.0, 12.0),
            sp("12", 500.0, 658.0, 12.0),
        ]);
        assert_eq!(
            md,
            "1 Introduction 3\n1.1 Background 4\n1.2 Related Work 8\n2 Methods 12"
        );
        assert!(!md.contains('|'));
    }

    #[test]
    fn wrapped_toc_title_joins_before_the_page_number() {
        let md = page_of(vec![
            sp("1 A Very Long Chapter Title That", 72.0, 700.0, 12.0),
            sp("Wraps Onto The Next Line", 72.0, 686.0, 12.0),
            sp("................", 220.0, 686.0, 12.0),
            sp("3", 500.0, 686.0, 12.0),
            sp("2 Methods", 72.0, 672.0, 12.0),
            sp("................", 220.0, 672.0, 12.0),
            sp("12", 500.0, 672.0, 12.0),
        ]);
        assert_eq!(
            md,
            "1 A Very Long Chapter Title That Wraps Onto The Next Line 3\n2 Methods 12"
        );
        assert!(!md.contains('|'));
        assert!(!md.contains("..."));
    }

    #[test]
    fn gap_only_numbered_titles_are_not_a_table() {
        let md = page_of(vec![
            sp("1 Introduction", 72.0, 700.0, 12.0),
            sp("3", 500.0, 700.0, 12.0),
            sp("2 Methods", 72.0, 686.0, 12.0),
            sp("12", 500.0, 686.0, 12.0),
            sp("3 Results", 72.0, 672.0, 12.0),
            sp("20", 500.0, 672.0, 12.0),
        ]);
        assert_eq!(md, "1 Introduction 3\n2 Methods 12\n3 Results 20");
        assert!(!md.contains('|'));
    }

    #[test]
    fn dotted_section_numbers_are_not_left_as_a_list() {
        let md = page_of(vec![
            sp("1. Introduction", 72.0, 700.0, 12.0),
            sp("................", 220.0, 700.0, 12.0),
            sp("3", 500.0, 700.0, 12.0),
            sp("2. Methods", 72.0, 686.0, 12.0),
            sp("................", 220.0, 686.0, 12.0),
            sp("12", 500.0, 686.0, 12.0),
        ]);
        assert_eq!(md, "1. Introduction 3\n2. Methods 12");
        assert!(!md.starts_with("1. Introduction ........"), "{md}");
        assert!(!md.contains('|'));
    }

    #[test]
    fn prose_above_a_toc_stays_a_paragraph() {
        let md = page_of(vec![
            sp("This paper is organized as follows", 72.0, 714.0, 12.0),
            sp("1 Introduction", 72.0, 700.0, 12.0),
            sp("................", 220.0, 700.0, 12.0),
            sp("3", 500.0, 700.0, 12.0),
            sp("2 Methods", 72.0, 686.0, 12.0),
            sp("................", 220.0, 686.0, 12.0),
            sp("12", 500.0, 686.0, 12.0),
        ]);
        assert!(md.contains("This paper is organized as follows"), "{md}");
        assert!(md.contains("1 Introduction 3\n2 Methods 12"), "{md}");
        assert!(!md.contains("as follows 1 Introduction"), "{md}");
    }

    #[test]
    fn real_borderless_tables_are_unchanged() {
        let md = page_of(vec![
            sp("Name", 20.0, 700.0, 12.0),
            sp("Age", 200.0, 700.0, 12.0),
            sp("Ada", 20.0, 686.0, 12.0),
            sp("36", 200.0, 686.0, 12.0),
        ]);
        assert!(md.contains("| Name | Age |"), "{md}");
        assert!(md.contains("| Ada | 36 |"), "{md}");
    }

    #[test]
    fn handmade_pdfs_match_span_cases() {
        let leaders = "\
BT /F1 12 Tf
1 0 0 1 72 700 Tm (1 Introduction ................................ 3) Tj
1 0 0 1 72 686 Tm (2 Methods ..................................... 12) Tj
1 0 0 1 72 672 Tm (3 Results ..................................... 20) Tj
ET";
        assert_eq!(
            markdown_of(leaders),
            "1 Introduction 3\n2 Methods 12\n3 Results 20"
        );

        let aligned = "\
BT /F1 12 Tf
1 0 0 1 72 700 Tm (1 Introduction) Tj
1 0 0 1 200 700 Tm (................) Tj
1 0 0 1 500 700 Tm (3) Tj
1 0 0 1 72 686 Tm (2 Methods) Tj
1 0 0 1 200 686 Tm (................) Tj
1 0 0 1 500 686 Tm (12) Tj
1 0 0 1 72 672 Tm (3 Results) Tj
1 0 0 1 200 672 Tm (................) Tj
1 0 0 1 500 672 Tm (20) Tj
ET";
        assert_eq!(
            markdown_of(aligned),
            "1 Introduction 3\n2 Methods 12\n3 Results 20"
        );

        let nested = "\
BT /F1 12 Tf
1 0 0 1 72 700 Tm (1 Introduction) Tj
1 0 0 1 220 700 Tm (................) Tj
1 0 0 1 500 700 Tm (3) Tj
1 0 0 1 90 686 Tm (1.1 Background) Tj
1 0 0 1 220 686 Tm (................) Tj
1 0 0 1 500 686 Tm (4) Tj
1 0 0 1 90 672 Tm (1.2 Related Work) Tj
1 0 0 1 220 672 Tm (................) Tj
1 0 0 1 500 672 Tm (8) Tj
1 0 0 1 72 658 Tm (2 Methods) Tj
1 0 0 1 220 658 Tm (................) Tj
1 0 0 1 500 658 Tm (12) Tj
ET";
        assert_eq!(
            markdown_of(nested),
            "1 Introduction 3\n1.1 Background 4\n1.2 Related Work 8\n2 Methods 12"
        );

        let wrapped = "\
BT /F1 12 Tf
1 0 0 1 72 700 Tm (1 A Very Long Chapter Title That) Tj
1 0 0 1 72 686 Tm (Wraps Onto The Next Line) Tj
1 0 0 1 220 686 Tm (................) Tj
1 0 0 1 500 686 Tm (3) Tj
1 0 0 1 72 672 Tm (2 Methods) Tj
1 0 0 1 220 672 Tm (................) Tj
1 0 0 1 500 672 Tm (12) Tj
ET";
        assert_eq!(
            markdown_of(wrapped),
            "1 A Very Long Chapter Title That Wraps Onto The Next Line 3\n2 Methods 12"
        );
    }

    #[test]
    fn looks_like_toc_lines_needs_a_run() {
        let a = sp(
            "1 Introduction ................................ 3",
            0.0,
            10.0,
            12.0,
        );
        let b = sp(
            "2 Methods ..................................... 12",
            0.0,
            0.0,
            12.0,
        );
        let line_a = VLine {
            y: 10.0,
            col: 0,
            spans: vec![&a],
        };
        let line_b = VLine {
            y: 0.0,
            col: 0,
            spans: vec![&b],
        };
        assert!(!looks_like_toc_lines(&[]));
        assert!(!looks_like_toc_lines(std::slice::from_ref(&line_a)));
        assert!(looks_like_toc_lines(&[line_a, line_b]));
    }
}
