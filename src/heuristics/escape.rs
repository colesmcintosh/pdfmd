//! Targeted Markdown/HTML escaping for extracted PDF text.
//!
//! Only characters that can open a construct in context are escaped, so
//! ordinary prose (`2 * 3`, `[1]`, `snake_case`, `a < b`) stays unchanged.
//! Intentional markup — emphasis wrappers, `<sup>`/`<sub>`, list markers,
//! headings, fences — is applied after this pass or skipped by the caller.

/// Escape inline syntax in a run of extracted text.
pub(super) fn escape_inline(text: &str) -> String {
    if !needs_inline_escape(text) {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len() + 8);
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        let prev = i.checked_sub(1).map(|j| chars[j]);
        let next = chars.get(i + 1).copied();
        match ch {
            '\\' => out.push_str("\\\\"),
            '`' => out.push_str("\\`"),
            '*' if left_flanking(prev, next) || right_flanking(prev, next) => {
                out.push_str("\\*");
            }
            '_' if underscore_can_delimit(prev, next) => out.push_str("\\_"),
            '[' if opens_link(&chars, i) => out.push_str("\\["),
            '!' if next == Some('[') && opens_link(&chars, i + 1) => out.push_str("\\!"),
            '<' if opens_html_or_autolink(next) => out.push_str("\\<"),
            // GFM autolinks bare URLs; keep `<http://...>` and `[x](http://...)` literal.
            ':' if scheme_colon_in_literal_url(&chars, i) => out.push_str("\\:"),
            '&' if opens_entity(&chars, i) => out.push_str("&amp;"),
            '~' if tilde_run_len(&chars, i) >= 2 => out.push_str("\\~"),
            _ => out.push(ch),
        }
        i += 1;
    }
    out
}

/// Escape a body paragraph so a leading marker cannot open a block.
///
/// `text` is already inline-escaped. Reconstructed lists, headings, tables,
/// and fences must not pass through here.
pub(super) fn escape_paragraph(text: String) -> String {
    if text.is_empty() {
        return text;
    }
    let indent = leading_spaces(&text);
    if indent >= 4 || text.starts_with('\t') {
        return format!("&#32;{}", &text[1..]);
    }
    let rest = &text[indent..];
    if rest.starts_with('#') || rest.starts_with('>') {
        return insert_backslash(text, indent);
    }
    if opens_plus_list(rest) {
        return insert_backslash(text, indent);
    }
    if is_thematic_break(rest) {
        return escape_thematic(text, indent);
    }
    text
}

/// Escape a GFM table cell: inline syntax, then `|`. `<sup>` / `<sub>` stay.
pub(super) fn escape_cell(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        if let Some(tag) = script_tag_prefix(rest) {
            out.push_str(tag);
            rest = &rest[tag.len()..];
            continue;
        }
        if let Some(link_len) = markdown_link_prefix(rest) {
            // Links we emitted are already destination-escaped.
            out.push_str(&rest[..link_len].replace('|', "\\|"));
            rest = &rest[link_len..];
            continue;
        }
        // `[1]` citations and other non-link `[` must not yield a zero-length
        // chunk: that used to spin forever on table cells with references.
        let next = match next_special_cell_markup(rest) {
            Some(0) => rest.chars().next().map(char::len_utf8).unwrap_or(1),
            Some(n) => n,
            None => rest.len(),
        };
        let chunk = &rest[..next];
        for ch in escape_inline(chunk).chars() {
            if ch == '|' {
                out.push_str("\\|");
            } else {
                out.push(ch);
            }
        }
        rest = &rest[next..];
    }
    out
}

fn next_special_cell_markup(s: &str) -> Option<usize> {
    let script = next_script_tag(s);
    let link = s.find('[');
    match (script, link) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

fn markdown_link_prefix(s: &str) -> Option<usize> {
    if !s.starts_with('[') {
        return None;
    }
    let bytes = s.as_bytes();
    let mut i = 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b']' if bytes.get(i + 1) == Some(&b'(') => {
                let dest = &s[i + 2..];
                let dest_len = markdown_destination_len(dest)?;
                return Some(i + 2 + dest_len);
            }
            b']' => return None,
            _ => i += 1,
        }
    }
    None
}

fn markdown_destination_len(s: &str) -> Option<usize> {
    if let Some(inner) = s.strip_prefix('<') {
        let bytes = inner.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'\\' => i += 2,
                b'>' if bytes.get(i + 1) == Some(&b')') => return Some(i + 3),
                _ => i += 1,
            }
        }
        return None;
    }
    let mut depth = 0usize;
    for (i, c) in s.char_indices() {
        match c {
            '(' => depth += 1,
            ')' if depth == 0 => return Some(i + 1),
            ')' => depth -= 1,
            _ => {}
        }
    }
    None
}

fn needs_inline_escape(text: &str) -> bool {
    text.contains("://")
        || text.bytes().any(|b| {
            matches!(
                b,
                b'\\' | b'`' | b'*' | b'_' | b'[' | b'!' | b'<' | b'&' | b'~'
            )
        })
}

fn leading_spaces(text: &str) -> usize {
    text.bytes().take_while(|&b| b == b' ').count()
}

fn insert_backslash(mut text: String, at: usize) -> String {
    text.insert(at, '\\');
    text
}

fn escape_thematic(text: String, indent: usize) -> String {
    let mut out = String::with_capacity(text.len() + 1);
    out.push_str(&text[..indent]);
    let mut escaped = false;
    for ch in text[indent..].chars() {
        if !escaped && matches!(ch, '-' | '*' | '_') {
            out.push('\\');
            escaped = true;
        }
        out.push(ch);
    }
    out
}

fn opens_plus_list(rest: &str) -> bool {
    let mut chars = rest.chars();
    chars.next() == Some('+') && chars.next().is_some_and(char::is_whitespace)
}

fn is_thematic_break(rest: &str) -> bool {
    let mut marker = None;
    let mut n = 0usize;
    for ch in rest.chars() {
        if ch == ' ' {
            continue;
        }
        if !matches!(ch, '-' | '*' | '_') {
            return false;
        }
        match marker {
            None => marker = Some(ch),
            Some(m) if m != ch => return false,
            Some(_) => {}
        }
        n += 1;
    }
    n >= 3
}

fn script_tag_prefix(s: &str) -> Option<&'static str> {
    ["<sup>", "</sup>", "<sub>", "</sub>"]
        .into_iter()
        .find(|tag| s.starts_with(tag))
}

fn next_script_tag(s: &str) -> Option<usize> {
    ["<sup>", "</sup>", "<sub>", "</sub>"]
        .into_iter()
        .filter_map(|tag| s.find(tag))
        .min()
}

fn underscore_can_delimit(prev: Option<char>, next: Option<char>) -> bool {
    let left = left_flanking(prev, next);
    let right = right_flanking(prev, next);
    (left && (!right || is_punct(prev))) || (right && (!left || is_punct(next)))
}

fn left_flanking(prev: Option<char>, next: Option<char>) -> bool {
    if is_space(next) {
        return false;
    }
    !is_punct(next) || is_space(prev) || is_punct(prev)
}

fn right_flanking(prev: Option<char>, next: Option<char>) -> bool {
    if is_space(prev) {
        return false;
    }
    !is_punct(prev) || is_space(next) || is_punct(next)
}

fn is_space(c: Option<char>) -> bool {
    c.map(char::is_whitespace).unwrap_or(true)
}

fn is_punct(c: Option<char>) -> bool {
    match c {
        Some(c) => c.is_ascii_punctuation() || (!c.is_alphanumeric() && !c.is_whitespace()),
        None => false,
    }
}

fn opens_link(chars: &[char], i: usize) -> bool {
    let mut depth = 0i32;
    let mut j = i;
    while j < chars.len() {
        match chars[j] {
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    return matches!(chars.get(j + 1), Some('(') | Some('['));
                }
            }
            _ => {}
        }
        j += 1;
    }
    false
}

fn opens_html_or_autolink(next: Option<char>) -> bool {
    matches!(next, Some(c) if c == '/' || c == '!' || c == '?' || c.is_ascii_alphabetic())
}

fn scheme_colon_in_literal_url(chars: &[char], i: usize) -> bool {
    if chars.get(i + 1) != Some(&'/') || chars.get(i + 2) != Some(&'/') {
        return false;
    }
    let mut start = i;
    while start > 0 && is_scheme_char(chars[start - 1]) {
        start -= 1;
    }
    if start == i || !chars[start].is_ascii_alphabetic() {
        return false;
    }
    if start > 0 && chars[start - 1] == '<' {
        return true;
    }
    start >= 2 && chars[start - 1] == '(' && chars[start - 2] == ']'
}

fn is_scheme_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')
}

fn opens_entity(chars: &[char], i: usize) -> bool {
    let mut j = i + 1;
    if chars.get(j) == Some(&'#') {
        j += 1;
        if matches!(chars.get(j), Some('x') | Some('X')) {
            j += 1;
        }
        let start = j;
        while chars.get(j).is_some_and(char::is_ascii_hexdigit) {
            j += 1;
        }
        return j > start && chars.get(j) == Some(&';');
    }
    let start = j;
    while chars.get(j).is_some_and(char::is_ascii_alphanumeric) {
        j += 1;
    }
    j > start && chars.get(j) == Some(&';')
}

fn tilde_run_len(chars: &[char], i: usize) -> usize {
    let mut start = i;
    while start > 0 && chars[start - 1] == '~' {
        start -= 1;
    }
    let mut end = i;
    while end < chars.len() && chars[end] == '~' {
        end += 1;
    }
    end - start
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_prose_is_unchanged() {
        for s in [
            "2 * 3 * 4 units.",
            "As shown in [1] and [2, 3].",
            "Use snake_case_name here.",
            "Compare a < b and c > d.",
            "Tom & Jerry and AT&T and q&a.",
            "Issue #66 is mentioned mid-line.",
            "About ~10 samples.",
            "Array [0] without a link.",
            "+plus without space",
            "===",
        ] {
            assert_eq!(escape_inline(s), s, "{s}");
            assert_eq!(escape_paragraph(s.to_string()), s, "{s}");
        }
    }

    #[test]
    fn inline_markers_that_would_render_are_escaped() {
        // Before: *asterisk emphasis* → italic. After: literal asterisks.
        assert_eq!(
            escape_inline("This has *asterisk emphasis* in the PDF."),
            "This has \\*asterisk emphasis\\* in the PDF."
        );
        // Before: _underscore emphasis_ → italic.
        assert_eq!(
            escape_inline("This has _underscore emphasis_ in the PDF."),
            "This has \\_underscore emphasis\\_ in the PDF."
        );
        // Before: **bold markers** → strong.
        assert_eq!(
            escape_inline("This has **bold markers** in the PDF."),
            "This has \\*\\*bold markers\\*\\* in the PDF."
        );
        // Before: `code` → code span, once a real backtick is extracted.
        assert_eq!(escape_inline("Use `code` here."), "Use \\`code\\` here.");
        // Before: [docs](http://example.com) → link.
        assert_eq!(
            escape_inline("See [docs](http://example.com) for more."),
            "See \\[docs](http\\://example.com) for more."
        );
        // Before: ![alt](url) → image.
        assert_eq!(
            escape_inline("See ![alt](http://example.com/x.png) here."),
            "See \\!\\[alt](http\\://example.com/x.png) here."
        );
        // Before: <tag> / <http://...> → HTML or autolink.
        assert_eq!(
            escape_inline("Literal <tag> and <http://example.com>."),
            "Literal \\<tag> and \\<http\\://example.com>."
        );
        // Bare URLs stay autolinkable; a colon in prose is unchanged.
        assert_eq!(
            escape_inline("See http://example.com for details."),
            "See http://example.com for details."
        );
        assert_eq!(escape_inline("Note: see below."), "Note: see below.");
        // Before: &amp; / &#42; decode to & / *.
        assert_eq!(
            escape_inline("Tokens &amp; and &#42; stay."),
            "Tokens &amp;amp; and &amp;#42; stay."
        );
        // Before: ~~struck~~ → strikethrough.
        assert_eq!(
            escape_inline("This is ~~struck~~ text."),
            "This is \\~\\~struck\\~\\~ text."
        );
        // Backslash would otherwise eat the next punctuation.
        assert_eq!(
            escape_inline("Path C:\\Users\\*"),
            "Path C:\\\\Users\\\\\\*"
        );
    }

    #[test]
    fn paragraph_block_markers_are_escaped() {
        // Before: + item → unordered list. After: literal plus.
        assert_eq!(
            escape_paragraph("+ this looks like a plus list".into()),
            "\\+ this looks like a plus list"
        );
        // Before: > quote → blockquote.
        assert_eq!(
            escape_paragraph("> this looks like a quote".into()),
            "\\> this looks like a quote"
        );
        assert_eq!(
            escape_paragraph("  > indented quote marker".into()),
            "  \\> indented quote marker"
        );
        // Before: --- / *** / ___ → thematic break.
        assert_eq!(escape_paragraph("---".into()), "\\---");
        assert_eq!(escape_paragraph("***".into()), "\\***");
        assert_eq!(escape_paragraph("___".into()), "\\___");
        // Before: leading # → heading. Hash escape stays.
        assert_eq!(
            escape_paragraph("# of calls in the pipeline".into()),
            "\\# of calls in the pipeline"
        );
        assert_eq!(
            escape_paragraph("## Instructions".into()),
            "\\## Instructions"
        );
        // Before: four leading spaces → indented code.
        assert_eq!(
            escape_paragraph("    indented like a code block".into()),
            "&#32;   indented like a code block"
        );
    }

    #[test]
    fn table_cells_escape_markup_but_keep_scripts_and_pipes() {
        assert_eq!(escape_cell("a | b"), "a \\| b");
        // Before: *star* → italic inside the cell.
        assert_eq!(escape_cell("*star*"), "\\*star\\*");
        // Before: <tag> → HTML inside the cell.
        assert_eq!(escape_cell("<tag>"), "\\<tag>");
        assert_eq!(
            escape_cell("3.3 · 10<sup>18</sup>"),
            "3.3 · 10<sup>18</sup>"
        );
        assert_eq!(escape_cell("H<sub>2</sub>O"), "H<sub>2</sub>O");
    }

    #[test]
    fn table_cells_keep_citations_and_emitted_links() {
        // A citation is not a Markdown link; it must not hang and must stay
        // literal so `[1]` in a table cell still reads as a citation.
        assert_eq!(escape_cell("[1]"), "[1]");
        assert_eq!(escape_cell("see [2, 3] and [4]"), "see [2, 3] and [4]");
        // Links we already emitted keep their destination, with `|` escaped.
        assert_eq!(
            escape_cell("[docs](https://example.com/a|b)"),
            "[docs](https://example.com/a\\|b)"
        );
        assert_eq!(
            escape_cell("[docs](<https://example.com/a b>)"),
            "[docs](<https://example.com/a b>)"
        );
        assert_eq!(
            escape_cell("[a(b)](https://example.com/x(y))"),
            "[a(b)](https://example.com/x(y))"
        );
        assert_eq!(escape_cell("10<sup>18</sup> [1]"), "10<sup>18</sup> [1]");
        // A backslash in the label is part of the link, not a cell split.
        assert_eq!(
            escape_cell("[a\\]b](https://example.com)"),
            "[a\\]b](https://example.com)"
        );
    }

    #[test]
    fn paragraph_tab_indent_is_not_a_code_block() {
        assert_eq!(
            escape_paragraph("\tindented like a code block".into()),
            "&#32;indented like a code block"
        );
    }

    #[test]
    fn html_comments_processing_instructions_and_hex_entities_are_escaped() {
        assert_eq!(escape_inline("<!-- secret -->"), "\\<!-- secret -->");
        assert_eq!(escape_inline("<?xml version?>"), "\\<?xml version?>");
        assert_eq!(escape_inline("code &#x2A; here"), "code &amp;#x2A; here");
        assert_eq!(escape_inline("code &#X2a; here"), "code &amp;#X2a; here");
    }

    #[test]
    fn mixed_thematic_markers_and_scheme_without_name_stay_literal() {
        assert_eq!(escape_paragraph("*-*-*".into()), "*-*-*");
        assert_eq!(escape_inline("://example.com"), "://example.com");
        assert_eq!(
            escape_inline("See https://example.com/a?b=c&d=1."),
            "See https://example.com/a?b=c&d=1."
        );
    }
}
