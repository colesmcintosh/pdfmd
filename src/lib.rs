#![warn(missing_docs)]

//! Convert PDF documents into Markdown with zero runtime dependencies.
//!
//! The crate owns the path from bytes to Markdown: xref and object streams,
//! DEFLATE, fonts and ToUnicode CMaps, content operators, and layout
//! heuristics. Positioned spans are reconstructed into columns, GFM tables,
//! headings, lists, emphasis, and URI links. Encrypted PDFs and `LZWDecode` return
//! [`Error`].
//!
//! [`ffi`] exposes the same conversion over a C ABI; the `python/` package
//! binds it with `ctypes`. Call [`convert_pdf_to_markdown`] with the PDF
//! bytes; the CLI and Python bindings read files and URLs themselves.
//!
//! # Example
//!
//! ```
//! use pdfmd::{convert_pdf_to_markdown, ConvertOptions};
//!
//! # let pdf_bytes = b"%PDF-1.4
//! # 1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
//! # 2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
//! # 3 0 obj <</Type/Page/Parent 2 0 R/Resources<</Font<</F1 5 0 R>>>>/MediaBox[0 0 200 200]/Contents 4 0 R>> endobj
//! # 4 0 obj <</Length 26>>
//! # stream
//! # BT /F1 12 Tf (Hello) Tj ET
//! # endstream
//! # endobj
//! # 5 0 obj <</Type/Font/Subtype/Type1/BaseFont/Helvetica>> endobj
//! # ";
//! let result = convert_pdf_to_markdown(pdf_bytes, &ConvertOptions::default())?;
//! assert!(result.markdown.contains("Hello"));
//! # Ok::<(), pdfmd::Error>(())
//! ```

mod extract;
pub mod ffi;
mod heuristics;
mod pages;
mod pdf;
mod util;

/// Parser entry points used by the cargo-fuzz crate.
///
/// Compiled only with the `fuzzing` feature, which the `fuzz/` crate enables.
/// Not part of the published API.
#[cfg(feature = "fuzzing")]
pub mod fuzz_api {
    pub use crate::extract::fuzz_api::*;
    pub use crate::pdf::fuzz_api::*;
}

pub use extract::ExtractedImage;
use extract::{extract_document, IMAGE_ALT_MARK, IMAGE_MARK};
pub use pdf::PdfError;

use heuristics::format_pages_with_indices;

/// Options controlling a PDF → Markdown conversion.
///
/// ```
/// use pdfmd::{convert_pdf_to_markdown, ConvertOptions};
///
/// # let pdf_bytes = b"%PDF-1.4
/// # 1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
/// # 2 0 obj <</Type/Pages/Kids[3 0 R 4 0 R]/Count 2>> endobj
/// # 3 0 obj <</Type/Page/Parent 2 0 R/Resources<</Font<</F1 5 0 R>>>>/MediaBox[0 0 200 200]/Contents 6 0 R>> endobj
/// # 4 0 obj <</Type/Page/Parent 2 0 R/Resources<</Font<</F1 5 0 R>>>>/MediaBox[0 0 200 200]/Contents 7 0 R>> endobj
/// # 5 0 obj <</Type/Font/Subtype/Type1/BaseFont/Helvetica>> endobj
/// # 6 0 obj <</Length 26>>
/// # stream
/// # BT /F1 12 Tf (Hello) Tj ET
/// # endstream
/// # endobj
/// # 7 0 obj <</Length 26>>
/// # stream
/// # BT /F1 12 Tf (World) Tj ET
/// # endstream
/// # endobj
/// # ";
/// let opts = ConvertOptions {
///     include_page_breaks: true,
///     pages: Some("1,2"),
///     ..ConvertOptions::default()
/// };
/// let result = convert_pdf_to_markdown(pdf_bytes, &opts)?;
/// assert!(result.markdown.contains("---"));
/// assert_eq!(result.page_count, 2);
/// # Ok::<(), pdfmd::Error>(())
/// ```
#[derive(Default, Clone, Copy)]
pub struct ConvertOptions<'a> {
    /// Insert a `---` horizontal rule between pages.
    pub include_page_breaks: bool,
    /// If `Some`, supported image XObjects are extracted and referenced in the markdown as
    /// `![alt](DIR/img-NNN.ext)`, where `DIR` is the value provided here. `alt` is the
    /// tagged-PDF `/Alt` string when a `/Figure` (or marked-content property
    /// list) supplies one, otherwise empty. Destinations
    /// that CommonMark cannot parse bare — spaces, unbalanced parentheses,
    /// `<`/`>`, backslash escapes, or line endings — are wrapped as
    /// `![alt](<DIR/img-NNN.ext>)`. If `None`, images are ignored.
    pub image_dir: Option<&'a str>,
    /// 1-based inclusive page selection, or `None` to convert every page.
    ///
    /// Accepts a single page (`3`), a closed range (`3-5`), an open-ended
    /// range (`7-`), and comma lists (`1,3-5`). Whitespace around commas
    /// and range ends is ignored. Selected pages are converted in document
    /// order; duplicates collapse. A page outside `1..=page_count`, page
    /// `0`, an inverted range, or a malformed token returns
    /// [`Error::InvalidPages`]. Unselected pages are skipped before font
    /// parsing and content-stream extraction.
    pub pages: Option<&'a str>,
}

/// Result of a PDF → Markdown conversion.
///
/// ```
/// use pdfmd::{convert_pdf_to_markdown, ConvertOptions};
///
/// # let pdf_bytes = b"%PDF-1.4
/// # 1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
/// # 2 0 obj <</Type/Pages/Kids[3 0 R 4 0 R]/Count 2>> endobj
/// # 3 0 obj <</Type/Page/Parent 2 0 R/Resources<</Font<</F1 5 0 R>>>>/MediaBox[0 0 200 200]/Contents 6 0 R>> endobj
/// # 4 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 200 200]>> endobj
/// # 5 0 obj <</Type/Font/Subtype/Type1/BaseFont/Helvetica>> endobj
/// # 6 0 obj <</Length 26>>
/// # stream
/// # BT /F1 12 Tf (Hello) Tj ET
/// # endstream
/// # endobj
/// # ";
/// let result = convert_pdf_to_markdown(pdf_bytes, &ConvertOptions::default())?;
/// assert!(result.markdown.contains("Hello"));
/// assert_eq!(result.page_count, 2);
/// assert_eq!(result.empty_pages, vec![2]);
/// assert!(result.images.is_empty());
/// # Ok::<(), pdfmd::Error>(())
/// ```
pub struct ConvertResult {
    /// Reconstructed Markdown, always ending in a newline.
    pub markdown: String,
    /// Images extracted alongside the markdown. Empty when
    /// [`ConvertOptions::image_dir`] is `None`. The caller is responsible
    /// for writing each one to `image_dir/filename`.
    pub images: Vec<ExtractedImage>,
    /// 1-based page numbers that produced no extracted text.
    ///
    /// A scanned or image-only page with no text layer is listed here
    /// and adds no text to [`markdown`](Self::markdown). An invisible
    /// OCR layer (`Tr 3`) still counts as text. When image extraction is
    /// on, a Markdown image link for that page is still written. The CLI
    /// prints this list on stderr.
    ///
    /// Numbers are original document pages, including when
    /// [`ConvertOptions::pages`] skipped others.
    pub empty_pages: Vec<usize>,
    /// Total pages in the document, including pages skipped by
    /// [`ConvertOptions::pages`].
    pub page_count: usize,
}

/// Top-level error returned from [`convert_pdf_to_markdown`].
///
/// This is [`PdfError`]. Match on the variants to distinguish a non-PDF
/// input, encryption, a bad page selection, and parse failures.
///
/// ```
/// use pdfmd::{convert_pdf_to_markdown, ConvertOptions, Error};
///
/// let err = convert_pdf_to_markdown(b"not a pdf", &ConvertOptions::default())
///     .err()
///     .expect("non-PDF input");
/// assert!(matches!(err, Error::NotPdf));
///
/// # let pdf_bytes = b"%PDF-1.4
/// # 1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
/// # 2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
/// # 3 0 obj <</Type/Page/Parent 2 0 R/Resources<</Font<</F1 5 0 R>>>>/MediaBox[0 0 200 200]/Contents 4 0 R>> endobj
/// # 4 0 obj <</Length 26>>
/// # stream
/// # BT /F1 12 Tf (Hello) Tj ET
/// # endstream
/// # endobj
/// # 5 0 obj <</Type/Font/Subtype/Type1/BaseFont/Helvetica>> endobj
/// # ";
/// let err = convert_pdf_to_markdown(
///     pdf_bytes,
///     &ConvertOptions {
///         pages: Some("9"),
///         ..ConvertOptions::default()
///     },
/// )
/// .err()
/// .expect("page 9 is outside a one-page document");
/// assert!(matches!(err, Error::InvalidPages(_)));
/// ```
pub type Error = PdfError;
/// Convenience alias used throughout the public API.
pub type Result<T> = std::result::Result<T, Error>;

/// Convert the byte contents of a PDF into a Markdown document.
///
/// The first paragraph is promoted to `#` when it is a single line and not
/// already a heading or image. With [`ConvertOptions::image_dir`] set,
/// supported image XObjects are returned in [`ConvertResult::images`] and
/// referenced inline as `![alt](dir/filename)`, with tagged-PDF `/Alt` as
/// the alt text when present and the destination escaped
/// when CommonMark requires it. Pages with no text layer are
/// listed in [`ConvertResult::empty_pages`] and contribute no text;
/// an invisible OCR layer (`Tr 3`) is extracted and is not listed.
/// [`ConvertOptions::pages`] limits conversion to a 1-based selection;
/// [`ConvertResult::page_count`] is still the document's total page count.
/// Pass the PDF bytes; the CLI and Python `convert_file` read paths for you.
///
/// ```
/// use pdfmd::{convert_pdf_to_markdown, ConvertOptions};
///
/// # let pdf_bytes = b"%PDF-1.4
/// # 1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
/// # 2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
/// # 3 0 obj <</Type/Page/Parent 2 0 R/Resources<</Font<</F1 5 0 R>>>>/MediaBox[0 0 200 200]/Contents 4 0 R>> endobj
/// # 4 0 obj <</Length 26>>
/// # stream
/// # BT /F1 12 Tf (Hello) Tj ET
/// # endstream
/// # endobj
/// # 5 0 obj <</Type/Font/Subtype/Type1/BaseFont/Helvetica>> endobj
/// # ";
/// let result = convert_pdf_to_markdown(pdf_bytes, &ConvertOptions::default())?;
/// assert_eq!(result.markdown, "# Hello\n");
/// # Ok::<(), pdfmd::Error>(())
/// ```
///
/// # Errors
///
/// Returns [`Error::NotPdf`] when the bytes are not a PDF,
/// [`Error::Encrypted`] for encrypted files, [`Error::InvalidPages`] for a
/// bad [`ConvertOptions::pages`] spec, and the parse variants when the
/// document cannot be read even after xref repair.
pub fn convert_pdf_to_markdown(pdf_bytes: &[u8], opts: &ConvertOptions) -> Result<ConvertResult> {
    let extracted = extract_document(pdf_bytes, opts.image_dir.is_some(), opts.pages)?;

    let mut empty_pages = Vec::new();
    let mut pages = Vec::new();
    for (index, page) in format_pages_with_indices(
        &extracted.layouts,
        &extracted.roles,
        Some(&extracted.page_indices),
    )
    .into_iter()
    .enumerate()
    {
        if !page_has_extracted_text(&page) {
            empty_pages.push(extracted.page_indices[index] + 1);
        }
        if !page.trim().is_empty() {
            pages.push(page);
        }
    }

    let joiner = if opts.include_page_breaks {
        "\n\n---\n\n"
    } else {
        "\n\n"
    };
    let mut markdown = pages.join(joiner);

    if let Some(dir) = opts.image_dir {
        rewrite_image_marks(&mut markdown, dir);
    }

    merge_continued_links(&mut markdown);
    promote_document_title(&mut markdown);
    ensure_trailing_newline(&mut markdown);
    Ok(ConvertResult {
        markdown,
        images: extracted.images,
        empty_pages,
        page_count: extracted.page_count,
    })
}

// Image sentinels are not a text layer. Stripping them keeps a scan that
// only paints an image on `empty_pages` while its Markdown image link stays.
fn page_has_extracted_text(page: &str) -> bool {
    if !page.contains(IMAGE_MARK) {
        return !page.trim().is_empty();
    }
    let mut rest = page;
    let mut text = String::new();
    while let Some(start) = rest.find(IMAGE_MARK) {
        text.push_str(&rest[..start]);
        let after = &rest[start + IMAGE_MARK.len_utf8()..];
        let Some(end) = after.find(IMAGE_MARK) else {
            // An unclosed sentinel is not a filename. Keep the tail so a
            // stray mark cannot hide real text from the warning.
            text.push_str(after);
            rest = "";
            break;
        };
        rest = &after[end + IMAGE_MARK.len_utf8()..];
    }
    text.push_str(rest);
    !text.trim().is_empty()
}

/// Append a `\n` if the string doesn't already end in one. Extracted so the
/// tests can hit the both-already-has-newline and append-needed paths
/// without having to construct PDFs whose extracted text incidentally
/// terminates either way.
fn ensure_trailing_newline(s: &mut String) {
    if !s.ends_with('\n') {
        s.push('\n');
    }
}

/// Rewrite each `\u{0001}filename\u{0001}` sentinel emitted by the content
/// extractor into a Markdown image reference. An optional alt string is
/// `\u{0001}filename\u{0002}alt\u{0001}`.
fn rewrite_image_marks(markdown: &mut String, dir: &str) {
    if !markdown.contains(IMAGE_MARK) {
        return;
    }
    let trimmed_dir = dir.trim_end_matches('/');
    let mut out = String::with_capacity(markdown.len());
    let mut rest = markdown.as_str();
    while let Some(start) = rest.find(IMAGE_MARK) {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + IMAGE_MARK.len_utf8()..];
        let Some(end) = after_open.find(IMAGE_MARK) else {
            // Unterminated marker — keep what we have and bail.
            out.push_str(&rest[start..]);
            rest = "";
            break;
        };
        let payload = &after_open[..end];
        let (filename, alt) = match payload.find(IMAGE_ALT_MARK) {
            Some(i) => (&payload[..i], &payload[i + IMAGE_ALT_MARK.len_utf8()..]),
            None => (payload, ""),
        };
        out.push_str("![");
        out.push_str(&markdown_image_alt(alt));
        out.push_str("](");
        out.push_str(&markdown_link_destination(&format!(
            "{trimmed_dir}/{filename}"
        )));
        out.push(')');
        rest = &after_open[end + IMAGE_MARK.len_utf8()..];
    }
    out.push_str(rest);
    *markdown = out;
}

/// Wrap `label` as a CommonMark link to `dest`.
pub(crate) fn markdown_link(label: &str, dest: &str) -> String {
    format!(
        "[{}]({})",
        markdown_link_label(label),
        markdown_link_destination(dest)
    )
}

/// Escape image alt text so it is a single-line CommonMark link label.
fn markdown_image_alt(alt: &str) -> String {
    if alt.is_empty() {
        return String::new();
    }
    let mut buf = String::with_capacity(alt.len());
    let mut chars = alt.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            buf.push(' ');
            continue;
        }
        if c == '\n' {
            buf.push(' ');
            continue;
        }
        buf.push(c);
    }
    markdown_link_label(&buf)
}

fn markdown_link_label(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    let mut chars = label.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            out.push('\\');
            if let Some(next) = chars.next() {
                out.push(next);
            }
            continue;
        }
        if matches!(c, '[' | ']') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Format `path` as a CommonMark link destination.
///
/// Bare destinations cannot contain spaces, ASCII controls, a leading `<`,
/// unbalanced parentheses, or a backslash that would escape the next
/// character. Those paths use the `<...>` form. Paths that already parse as
/// a bare destination are returned unchanged so ordinary output stays put.
pub(crate) fn markdown_link_destination(path: &str) -> String {
    if is_bare_commonmark_destination(path) {
        return path.to_string();
    }
    let mut out = String::with_capacity(path.len() + 2);
    out.push('<');
    for c in path.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '<' => out.push_str("\\<"),
            '>' => out.push_str("\\>"),
            // Angle-bracket destinations cannot contain line endings.
            '\n' => out.push_str("&#10;"),
            '\r' => out.push_str("&#13;"),
            _ => out.push(c),
        }
    }
    out.push('>');
    out
}

fn is_bare_commonmark_destination(path: &str) -> bool {
    if path.is_empty() || path.starts_with('<') {
        return false;
    }
    let mut depth = 0usize;
    let mut chars = path.chars();
    while let Some(c) = chars.next() {
        match c {
            ' ' => return false,
            c if c.is_ascii_control() => return false,
            '(' => depth += 1,
            ')' => {
                if depth == 0 {
                    return false;
                }
                depth -= 1;
            }
            '\\' => {
                // `\(` and `\/` are escapes, so the parsed destination would
                // not match the path that was written to disk.
                if matches!(chars.clone().next(), Some(next) if next.is_ascii_punctuation()) {
                    return false;
                }
            }
            _ => {}
        }
    }
    depth == 0
}

/// Join `[a](u) [b](u)` pairs left by wrapped lines of one URI link.
fn merge_continued_links(markdown: &mut String) {
    if !markdown.contains("](") {
        return;
    }
    let src = std::mem::take(markdown);
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < src.len() {
        let Some(rel) = src[i..].find("](") else {
            out.push_str(&src[i..]);
            break;
        };
        let close = i + rel;
        out.push_str(&src[i..close]);
        let after = &src[close + 2..];
        let Some((dest, consumed)) = read_link_destination(after) else {
            out.push_str("](");
            i = close + 2;
            continue;
        };
        let mut end = close + 2 + consumed;
        let mut label_extra = String::new();
        loop {
            let tail = &src[end..];
            let next = if let Some(stripped) = tail.strip_prefix(" [") {
                Some((" ", stripped, 2usize))
            } else {
                tail.strip_prefix('[')
                    .map(|stripped| ("", stripped, 1usize))
            };
            let Some((_gap, rest, skip)) = next else {
                break;
            };
            let Some(label_end) = rest.find("](") else {
                break;
            };
            let next_after = &rest[label_end + 2..];
            let Some((dest2, consumed2)) = read_link_destination(next_after) else {
                break;
            };
            if dest2 != dest {
                break;
            }
            let next_label = &rest[..label_end];
            append_merged_label(&mut out, &mut label_extra, next_label, &src);
            end += skip + label_end + 2 + consumed2;
        }
        out.push_str(&label_extra);
        out.push_str("](");
        out.push_str(dest);
        out.push(')');
        i = end;
    }
    *markdown = out;
}

fn append_merged_label(out: &mut String, extra: &mut String, next: &str, src: &str) {
    let left = if extra.is_empty() {
        label_tail(out)
    } else {
        extra.as_str()
    };
    if url_label_wrap(left, next) {
        extra.push_str(next);
        return;
    }
    if left.ends_with('-') && next.starts_with(char::is_lowercase) {
        if !keep_merged_compound(src, left, next) {
            if extra.ends_with('-') {
                extra.pop();
            } else if out.ends_with('-') {
                out.pop();
            }
        }
        extra.push_str(next);
        return;
    }
    if !left.is_empty() && !left.ends_with(' ') && !next.starts_with(' ') {
        extra.push(' ');
    }
    extra.push_str(next);
}

fn label_tail(out: &str) -> &str {
    out.rsplit('[').next().unwrap_or(out)
}

fn url_label_wrap(left: &str, next: &str) -> bool {
    let left = left.trim_end();
    let next = next.trim_start();
    let Some(first) = next.chars().next() else {
        return false;
    };
    if !(first.is_ascii_alphanumeric() || matches!(first, '/' | '.' | '-' | '_' | '?' | '#')) {
        return false;
    }
    let token = left.rsplit(char::is_whitespace).next().unwrap_or(left);
    let token = token.trim_start_matches(['(', '[', '<']);
    let url = token.to_ascii_lowercase();
    if !(url.starts_with("http://")
        || url.starts_with("https://")
        || url.starts_with("http\\://")
        || url.starts_with("https\\://")
        || url.starts_with("www."))
    {
        return false;
    }
    url.ends_with("://")
        || url.ends_with('/')
        || url.ends_with('.')
        || url.ends_with('-')
        || url.ends_with('?')
        || url.ends_with('&')
        || url.ends_with('=')
        || first == '/'
        || first == '.'
}

fn keep_merged_compound(src: &str, left: &str, next: &str) -> bool {
    let left = left.trim_end_matches('-');
    let l = left
        .rsplit(|c: char| !c.is_ascii_alphanumeric())
        .next()
        .unwrap_or("");
    let r = next
        .split(|c: char| !c.is_ascii_alphanumeric())
        .next()
        .unwrap_or("");
    if l.is_empty() || r.is_empty() {
        return false;
    }
    let compound = format!("{l}-{r}");
    src.to_ascii_lowercase()
        .contains(&compound.to_ascii_lowercase())
}

fn read_link_destination(s: &str) -> Option<(&str, usize)> {
    if s.starts_with('<') {
        let bytes = s.as_bytes();
        let mut i = 1;
        while i < bytes.len() {
            match bytes[i] {
                b'\\' => i += 2,
                b'>' if bytes.get(i + 1) == Some(&b')') => {
                    return Some((&s[..i + 1], i + 2));
                }
                _ => i += 1,
            }
        }
        return None;
    }
    let mut depth = 0usize;
    let mut chars = s.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '(' => depth += 1,
            ')' if depth == 0 => return Some((&s[..i], i + 1)),
            ')' => depth -= 1,
            '\\' => {
                let _ = chars.next();
            }
            _ => {}
        }
    }
    None
}

/// Promote the first paragraph of the document to an H1 — that's the
/// document title, but our generic heuristics skip long lines as headings
/// because they could be regular prose. The very first paragraph is a
/// safe special case.
fn promote_document_title(markdown: &mut String) {
    let trimmed = markdown.trim_start();
    if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with("![") {
        return;
    }
    let leading_ws = markdown.len() - trimmed.len();
    let end = trimmed.find("\n\n").unwrap_or(trimmed.len());
    let title = trimmed[..end].trim();
    if title.is_empty() || title.contains('\n') {
        return;
    }
    // A heading carries its own weight; drop emphasis wrapping the whole title.
    let title = ["***", "**", "*"]
        .into_iter()
        .find_map(|w| {
            let inner = title.strip_prefix(w)?.strip_suffix(w)?;
            (!inner.contains('*')).then_some(inner)
        })
        .unwrap_or(title);
    let replacement = format!("# {title}");
    markdown.replace_range(leading_ws..leading_ws + end, &replacement);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrite_image_marks_is_no_op_without_sentinels() {
        let mut s = String::from("nothing to rewrite here\n");
        rewrite_image_marks(&mut s, "figs");
        assert_eq!(s, "nothing to rewrite here\n");
    }

    #[test]
    fn rewrite_image_marks_swaps_each_sentinel_pair() {
        let mut s =
            "before\u{0001}img-001.jpg\u{0001}after\u{0001}img-002.jpg\u{0001}.".to_string();
        rewrite_image_marks(&mut s, "figs/");
        assert_eq!(s, "before![](figs/img-001.jpg)after![](figs/img-002.jpg).");
    }

    #[test]
    fn rewrite_image_marks_tolerates_unterminated_sentinel() {
        let mut s = "before\u{0001}img-001.jpg and never closed".to_string();
        rewrite_image_marks(&mut s, "figs");
        // We keep the partial chunk verbatim rather than crashing.
        assert!(s.contains("img-001.jpg"));
    }

    #[test]
    fn rewrite_image_marks_wraps_destinations_that_commonmark_cannot_parse_bare() {
        let mut spaced = "\u{0001}img-001.png\u{0001}".to_string();
        rewrite_image_marks(&mut spaced, "my figures");
        assert_eq!(spaced, "![](<my figures/img-001.png>)");

        let mut punct = "\u{0001}img-001.png\u{0001}".to_string();
        rewrite_image_marks(&mut punct, "figs(");
        assert_eq!(punct, "![](<figs(/img-001.png>)");
    }

    #[test]
    fn rewrite_image_marks_uses_alt_after_stx_separator() {
        let mut s = format!(
            "{mark}img-001.jpg{alt}a cat{mark}",
            mark = IMAGE_MARK,
            alt = IMAGE_ALT_MARK
        );
        rewrite_image_marks(&mut s, "figs");
        assert_eq!(s, "![a cat](figs/img-001.jpg)");
    }

    #[test]
    fn markdown_image_alt_escapes_brackets_and_newlines() {
        assert_eq!(markdown_image_alt(""), "");
        assert_eq!(markdown_image_alt("a cat"), "a cat");
        assert_eq!(markdown_image_alt("see [fig]"), "see \\[fig\\]");
        assert_eq!(markdown_image_alt("line1\nline2"), "line1 line2");
        assert_eq!(markdown_image_alt("line1\r\nline2"), "line1 line2");
        assert_eq!(markdown_image_alt("line1\rline2"), "line1 line2");
    }

    #[test]
    fn markdown_link_escapes_label_and_destination() {
        assert_eq!(
            markdown_link("docs", "https://example.com"),
            "[docs](https://example.com)"
        );
        assert_eq!(
            markdown_link("see [docs]", "https://example.com/a b"),
            "[see \\[docs\\]](<https://example.com/a b>)"
        );
        assert_eq!(
            markdown_link("see \\[docs\\]", "https://example.com/a) b"),
            "[see \\[docs\\]](<https://example.com/a) b>)"
        );
        assert_eq!(
            markdown_link("docs", "https://example.com/a) b"),
            "[docs](<https://example.com/a) b>)"
        );
    }

    #[test]
    fn merge_continued_links_joins_wrapped_runs_of_one_uri() {
        let mut s = String::from(
            "see [linked title](https://example.com/p) [continues](https://example.com/p) now",
        );
        merge_continued_links(&mut s);
        assert_eq!(s, "see [linked title continues](https://example.com/p) now");
        let mut different = String::from("[a](https://a.example) [b](https://b.example)");
        merge_continued_links(&mut different);
        assert_eq!(different, "[a](https://a.example) [b](https://b.example)");

        let mut url = String::from(
            "[https://ai.meta.](https://ai.meta.com/blog) [com/blog](https://ai.meta.com/blog)",
        );
        merge_continued_links(&mut url);
        assert_eq!(url, "[https://ai.meta.com/blog](https://ai.meta.com/blog)");

        let mut compound = String::from(
            "Efficient test-time scaling [Efficient test-](https://example.com/p) [time scaling](https://example.com/p)",
        );
        merge_continued_links(&mut compound);
        assert!(
            compound.contains("[Efficient test-time scaling](https://example.com/p)"),
            "{compound}"
        );

        let mut adjacent = String::from("[ab](https://e.example)[cd](https://e.example)");
        merge_continued_links(&mut adjacent);
        assert_eq!(adjacent, "[ab cd](https://e.example)");

        let mut angled =
            String::from("[docs](<https://example.com/a b>) [more](<https://example.com/a b>)");
        merge_continued_links(&mut angled);
        assert_eq!(angled, "[docs more](<https://example.com/a b>)");

        let mut www = String::from("[www.ex.](https://www.ex.com) [com](https://www.ex.com)");
        merge_continued_links(&mut www);
        assert_eq!(www, "[www.ex.com](https://www.ex.com)");

        let mut hyphen = String::from("[well-](https://e.example) [known](https://e.example)");
        merge_continued_links(&mut hyphen);
        assert_eq!(hyphen, "[wellknown](https://e.example)");

        let mut broken = String::from("see ](not-a-dest");
        merge_continued_links(&mut broken);
        assert_eq!(broken, "see ](not-a-dest");
    }

    #[test]
    fn markdown_link_destination_leaves_plain_paths_unchanged() {
        assert_eq!(
            markdown_link_destination("figs/img-001.png"),
            "figs/img-001.png"
        );
        assert_eq!(
            markdown_link_destination("figs(1)/img-001.png"),
            "figs(1)/img-001.png"
        );
        assert_eq!(
            markdown_link_destination(r"C:\Users\me\figs/img-001.png"),
            r"C:\Users\me\figs/img-001.png"
        );
        assert_eq!(markdown_link_destination(""), "<>");
    }

    #[test]
    fn markdown_link_destination_escapes_characters_commonmark_rejects() {
        assert_eq!(
            markdown_link_destination("my figures/img-001.png"),
            "<my figures/img-001.png>"
        );
        // `>` is legal in a bare destination; `<` is not, and a wrapped
        // destination still has to escape both.
        assert_eq!(
            markdown_link_destination("figs>/img-001.png"),
            "figs>/img-001.png"
        );
        assert_eq!(
            markdown_link_destination("<figs/img-001.png"),
            "<\\<figs/img-001.png>"
        );
        assert_eq!(
            markdown_link_destination("my figures>/img-001.png"),
            "<my figures\\>/img-001.png>"
        );
        assert_eq!(
            markdown_link_destination("figs)/img-001.png"),
            "<figs)/img-001.png>"
        );
        assert_eq!(
            markdown_link_destination(r"figs\/img-001.png"),
            r"<figs\\/img-001.png>"
        );
        assert_eq!(
            markdown_link_destination("my\nfigures/img-001.png"),
            "<my&#10;figures/img-001.png>"
        );
        assert_eq!(
            markdown_link_destination("my\rfigures/img-001.png"),
            "<my&#13;figures/img-001.png>"
        );
        assert_eq!(
            markdown_link_destination("my\tfigures/img-001.png"),
            "<my\tfigures/img-001.png>"
        );
    }

    #[test]
    fn promote_document_title_inserts_h1_for_first_paragraph() {
        let mut s = String::from("Some Title\n\nFirst paragraph.\n");
        promote_document_title(&mut s);
        assert!(s.starts_with("# Some Title"));
    }

    #[test]
    fn promote_document_title_skips_when_already_heading_or_image() {
        let cases = ["# Already a heading\n", "![Img](path)\n", "", "   "];
        for c in cases {
            let mut s = String::from(c);
            promote_document_title(&mut s);
            assert!(!s.starts_with("# ") || c.starts_with("# "));
        }
    }

    #[test]
    fn promote_document_title_skips_multi_line_first_block() {
        // The "first paragraph" contains an internal newline — not a title.
        let mut s = String::from("First line\nSecond line\n\nBody.\n");
        promote_document_title(&mut s);
        assert!(s.starts_with("First line"));
    }

    #[test]
    fn ensure_trailing_newline_appends_only_when_missing() {
        let mut s = String::from("no newline");
        ensure_trailing_newline(&mut s);
        assert_eq!(s, "no newline\n");
        let mut already = String::from("yes\n");
        ensure_trailing_newline(&mut already);
        assert_eq!(already, "yes\n");
    }

    #[test]
    fn convert_appends_trailing_newline_when_missing() {
        // Round-trip via the public API on a real PDF.
        let bytes = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/sample.pdf"
        ))
        .expect("read fixture");
        let result = convert_pdf_to_markdown(&bytes, &ConvertOptions::default()).unwrap();
        assert!(result.markdown.ends_with('\n'));
    }

    #[test]
    fn page_has_extracted_text_ignores_image_sentinels() {
        assert!(!page_has_extracted_text(""));
        assert!(!page_has_extracted_text(" \n\t"));
        assert!(page_has_extracted_text("Hello"));
        let mark = IMAGE_MARK;
        assert!(!page_has_extracted_text(&format!(
            "{mark}img-001.jpg{mark}"
        )));
        assert!(!page_has_extracted_text(&format!(
            "\n\n{mark}img-001.jpg{mark}\n"
        )));
        assert!(page_has_extracted_text(&format!(
            "Hi {mark}img-001.jpg{mark}"
        )));
        // Unclosed sentinel: the tail is text, not a hidden filename.
        assert!(page_has_extracted_text(&format!("{mark}img-001.jpg")));
        assert!(!page_has_extracted_text(&mark.to_string()));
    }

    #[test]
    fn convert_lists_pages_that_have_no_text_layer() {
        let bytes = text_then_blank_pdf();
        let result = convert_pdf_to_markdown(&bytes, &ConvertOptions::default()).unwrap();
        assert!(result.markdown.contains("Hello"));
        assert!(!result.markdown.contains("---"));
        assert_eq!(result.empty_pages, vec![2, 3]);
        assert_eq!(result.page_count, 3);
        assert!(result.images.is_empty());
    }

    #[test]
    fn convert_pages_keeps_original_empty_page_numbers() {
        let bytes = text_then_blank_pdf();
        let result = convert_pdf_to_markdown(
            &bytes,
            &ConvertOptions {
                pages: Some("2-3"),
                ..ConvertOptions::default()
            },
        )
        .unwrap();
        assert!(result.markdown.trim().is_empty());
        assert_eq!(result.empty_pages, vec![2, 3]);
        assert_eq!(result.page_count, 3);

        let only_text = convert_pdf_to_markdown(
            &bytes,
            &ConvertOptions {
                pages: Some("1"),
                ..ConvertOptions::default()
            },
        )
        .unwrap();
        assert!(only_text.markdown.contains("Hello"));
        assert!(only_text.empty_pages.is_empty());
        assert_eq!(only_text.page_count, 3);
    }

    #[test]
    fn convert_pages_out_of_range_is_an_error() {
        let bytes = text_then_blank_pdf();
        let err = convert_pdf_to_markdown(
            &bytes,
            &ConvertOptions {
                pages: Some("4"),
                ..ConvertOptions::default()
            },
        )
        .err()
        .expect("out-of-range page");
        assert!(err.to_string().contains("out of range"), "{err}");
    }

    #[test]
    fn convert_pages_numbers_images_from_the_selection() {
        let bytes = text_and_image_pdf();
        let result = convert_pdf_to_markdown(
            &bytes,
            &ConvertOptions {
                include_page_breaks: false,
                image_dir: Some("figs"),
                pages: Some("2"),
            },
        )
        .unwrap();
        assert!(!result.markdown.contains("Hello"));
        assert!(result.markdown.contains("![](figs/img-001.jpg)"));
        assert_eq!(result.empty_pages, vec![2]);
        assert_eq!(result.page_count, 2);
        assert_eq!(result.images.len(), 1);
        assert_eq!(result.images[0].filename, "img-001.jpg");
        assert_eq!(result.images[0].bytes, b"JPG");
    }

    #[test]
    fn convert_reports_image_only_pages_and_keeps_the_image_link() {
        let bytes = text_and_image_pdf();
        let plain = convert_pdf_to_markdown(&bytes, &ConvertOptions::default()).unwrap();
        assert!(plain.markdown.contains("Hello"));
        assert!(!plain.markdown.contains("![]("));
        assert_eq!(plain.empty_pages, vec![2]);

        let with_images = convert_pdf_to_markdown(
            &bytes,
            &ConvertOptions {
                include_page_breaks: false,
                image_dir: Some("figs"),
                pages: None,
            },
        )
        .unwrap();
        assert!(with_images.markdown.contains("Hello"));
        assert!(with_images.markdown.contains("![](figs/img-001.jpg)"));
        assert_eq!(with_images.empty_pages, vec![2]);
        assert_eq!(with_images.images.len(), 1);
        assert_eq!(with_images.images[0].filename, "img-001.jpg");

        let spaced = convert_pdf_to_markdown(
            &bytes,
            &ConvertOptions {
                include_page_breaks: false,
                image_dir: Some("my figures"),
                pages: None,
            },
        )
        .unwrap();
        assert!(spaced.markdown.contains("![](<my figures/img-001.jpg>)"));
    }

    fn convert_images(bytes: &[u8]) -> ConvertResult {
        convert_pdf_to_markdown(
            bytes,
            &ConvertOptions {
                include_page_breaks: false,
                image_dir: Some("figs"),
                pages: None,
            },
        )
        .unwrap()
    }

    fn pdf_literal(s: &str) -> String {
        let mut out = String::from("(");
        for c in s.chars() {
            match c {
                '(' | ')' | '\\' => {
                    out.push('\\');
                    out.push(c);
                }
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                _ => out.push(c),
            }
        }
        out.push(')');
        out
    }

    /// One-page tagged PDF that paints `n` JPEG XObjects inside `/Figure`
    /// marked content. `struct_alt` is `None` to omit `/Alt`, `Some("")` for
    /// an empty string, and `Some(text)` otherwise. `bdc_alt` is copied into
    /// each property list when set. `n == 0` is treated as one image.
    fn tagged_figure_pdf(
        struct_tree: bool,
        struct_alt: Option<&str>,
        bdc_alt: Option<&str>,
        n: usize,
    ) -> Vec<u8> {
        let n = n.max(1);
        let mut xobjects = String::new();
        let mut image_objs = String::new();
        let mut content = String::new();
        let mut kids = String::new();
        for i in 1..=n {
            let name = format!("Im{i}");
            let id = 10 + i as u32;
            if i > 1 {
                xobjects.push(' ');
                kids.push(' ');
            }
            xobjects.push_str(&format!("/{name} {id} 0 R"));
            image_objs.push_str(&format!(
                "{id} 0 obj <</Type/XObject/Subtype/Image/Filter/DCTDecode/Length 3>>\n\
                 stream\nJPG\nendstream\nendobj\n"
            ));
            content.push_str("/Figure << /MCID ");
            content.push_str(&(i - 1).to_string());
            if let Some(alt) = bdc_alt {
                content.push_str(" /Alt ");
                content.push_str(&pdf_literal(alt));
            }
            content.push_str(" >> BDC /");
            content.push_str(&name);
            content.push_str(" Do EMC\n");
            kids.push_str(&(i - 1).to_string());
        }
        let catalog = if struct_tree {
            "<</Type/Catalog/Pages 2 0 R/StructTreeRoot 8 0 R>>"
        } else {
            "<</Type/Catalog/Pages 2 0 R>>"
        };
        let alt_entry = match struct_alt {
            Some(s) => format!("/Alt {}", pdf_literal(s)),
            None => String::new(),
        };
        let struct_objs = if struct_tree {
            format!(
                "8 0 obj <</Type/StructTreeRoot/K 9 0 R>> endobj\n\
                 9 0 obj <</Type/StructElem/S/Figure{alt_entry}/Pg 3 0 R/K[{kids}]>> endobj\n"
            )
        } else {
            String::new()
        };
        let mut body = format!(
            "%PDF-1.4\n\
             1 0 obj {catalog} endobj\n\
             2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj\n\
             3 0 obj <</Type/Page/Parent 2 0 R/Resources<</XObject<<{xobjects}>>>>\
             /MediaBox[0 0 200 200]/Contents 4 0 R>> endobj\n\
             4 0 obj <</Length {}>>\nstream\n",
            content.len()
        )
        .into_bytes();
        body.extend_from_slice(content.as_bytes());
        body.extend_from_slice(b"\nendstream\nendobj\n");
        body.extend_from_slice(image_objs.as_bytes());
        body.extend_from_slice(struct_objs.as_bytes());
        crate::pdf::test_pdf::build_xref_pdf(&body)
    }

    #[test]
    fn tagged_figure_alt_becomes_markdown_image_alt() {
        let result = convert_images(&tagged_figure_pdf(true, Some("a cat"), None, 1));
        assert!(
            result.markdown.contains("![a cat](figs/img-001.jpg)"),
            "{}",
            result.markdown
        );
    }

    #[test]
    fn tagged_figure_missing_or_empty_alt_stays_empty() {
        let missing = convert_images(&tagged_figure_pdf(true, None, None, 1));
        assert!(
            missing.markdown.contains("![](figs/img-001.jpg)"),
            "{}",
            missing.markdown
        );
        let empty = convert_images(&tagged_figure_pdf(true, Some(""), None, 1));
        assert!(
            empty.markdown.contains("![](figs/img-001.jpg)"),
            "{}",
            empty.markdown
        );
    }

    #[test]
    fn tagged_figure_with_several_images_shares_alt() {
        let result = convert_images(&tagged_figure_pdf(true, Some("pair"), None, 2));
        assert!(
            result.markdown.contains("![pair](figs/img-001.jpg)"),
            "{}",
            result.markdown
        );
        assert!(
            result.markdown.contains("![pair](figs/img-002.jpg)"),
            "{}",
            result.markdown
        );
        assert_eq!(result.images.len(), 2);
    }

    #[test]
    fn marked_content_alt_is_used_without_a_structure_tree() {
        let result = convert_images(&tagged_figure_pdf(false, None, Some("from bdc"), 1));
        assert!(
            result.markdown.contains("![from bdc](figs/img-001.jpg)"),
            "{}",
            result.markdown
        );
    }

    #[test]
    fn marked_content_alt_wins_over_figure_alt() {
        let result = convert_images(&tagged_figure_pdf(
            true,
            Some("from struct"),
            Some("from bdc"),
            1,
        ));
        assert!(
            result.markdown.contains("![from bdc](figs/img-001.jpg)"),
            "{}",
            result.markdown
        );
        assert!(!result.markdown.contains("from struct"));
    }

    #[test]
    fn figure_alt_escapes_brackets_and_newlines_in_markdown() {
        let result = convert_images(&tagged_figure_pdf(true, Some("see [fig]\nnext"), None, 1));
        assert!(
            result
                .markdown
                .contains("![see \\[fig\\] next](figs/img-001.jpg)"),
            "{}",
            result.markdown
        );
    }

    #[test]
    fn convert_extracts_tr3_ocr_layer_over_an_image() {
        let bytes =
            image_and_content_pdf(b"/Im1 Do BT 3 Tr /F1 12 Tf 1 0 0 1 72 100 Tm (OCR layer) Tj ET");
        let out = convert_pdf_to_markdown(&bytes, &ConvertOptions::default()).unwrap();
        assert!(out.markdown.contains("OCR layer"), "{}", out.markdown);
        assert!(out.empty_pages.is_empty(), "{:?}", out.empty_pages);
    }

    #[test]
    fn convert_extracts_tr7_clip_text() {
        let bytes = content_pdf(b"BT 7 Tr /F1 12 Tf 1 0 0 1 72 100 Tm (Clip text) Tj ET");
        let out = convert_pdf_to_markdown(&bytes, &ConvertOptions::default()).unwrap();
        assert!(out.markdown.contains("Clip text"), "{}", out.markdown);
        assert!(out.empty_pages.is_empty(), "{:?}", out.empty_pages);
    }

    #[test]
    fn convert_joins_tr3_words_placed_with_one_tm_each() {
        let bytes = image_and_content_pdf(
            b"/Im1 Do BT 3 Tr /F1 12 Tf \
              1 0 0 1 72 100 Tm (Hello) Tj \
              1 0 0 1 110 100 Tm (world) Tj \
              1 0 0 1 72 80 Tm (from) Tj \
              1 0 0 1 100 80 Tm (OCR) Tj ET",
        );
        let out = convert_pdf_to_markdown(&bytes, &ConvertOptions::default()).unwrap();
        assert!(out.markdown.contains("Hello world"), "{}", out.markdown);
        assert!(out.markdown.contains("from OCR"), "{}", out.markdown);
        assert!(out.empty_pages.is_empty(), "{:?}", out.empty_pages);
    }

    fn text_then_blank_pdf() -> Vec<u8> {
        let content = b"BT /F1 12 Tf (Hello) Tj ET";
        let mut body = format!(
            "\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R 4 0 R 6 0 R]/Count 3>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<</Font<</F1 5 0 R>>>>/MediaBox[0 0 200 200]/Contents 7 0 R>> endobj
4 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 200 200]>> endobj
5 0 obj <</Type/Font/Subtype/Type1/BaseFont/Helvetica>> endobj
6 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 200 200]>> endobj
7 0 obj <</Length {}>>
stream
",
            content.len()
        )
        .into_bytes();
        body.extend_from_slice(content);
        body.extend_from_slice(b"\nendstream\nendobj\n");
        crate::pdf::test_pdf::build_xref_pdf(&body)
    }

    fn text_and_image_pdf() -> Vec<u8> {
        let text = b"BT /F1 12 Tf (Hello) Tj ET";
        let paint = b"/Im1 Do";
        let mut body = format!(
            "\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R 6 0 R]/Count 2>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<</Font<</F1 5 0 R>>>>/MediaBox[0 0 200 200]/Contents 4 0 R>> endobj
4 0 obj <</Length {}>>
stream
",
            text.len()
        )
        .into_bytes();
        body.extend_from_slice(text);
        body.extend_from_slice(b"\nendstream\nendobj\n");
        body.extend_from_slice(
            format!(
                "\
5 0 obj <</Type/Font/Subtype/Type1/BaseFont/Helvetica>> endobj
6 0 obj <</Type/Page/Parent 2 0 R/Resources<</XObject<</Im1 7 0 R>>>>/MediaBox[0 0 200 200]/Contents 8 0 R>> endobj
7 0 obj <</Type/XObject/Subtype/Image/Filter/DCTDecode/Length 3>>
stream
JPG
endstream
endobj
8 0 obj <</Length {}>>
stream
",
                paint.len()
            )
            .as_bytes(),
        );
        body.extend_from_slice(paint);
        body.extend_from_slice(b"\nendstream\nendobj\n");
        crate::pdf::test_pdf::build_xref_pdf(&body)
    }

    fn encoded_text_pdf(base_font: &str, encoding: Option<&str>, shown: &[u8]) -> Vec<u8> {
        let encoding_entry = encoding
            .map(|name| format!("/Encoding/{name}"))
            .unwrap_or_default();
        let mut content = b"BT /F1 12 Tf (".to_vec();
        for &b in shown {
            match b {
                b'(' | b')' | b'\\' => {
                    content.push(b'\\');
                    content.push(b);
                }
                0x20..=0x7E => content.push(b),
                _ => content.extend_from_slice(format!("\\{b:03o}").as_bytes()),
            }
        }
        content.extend_from_slice(b") Tj ET");
        let mut body = format!(
            "\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<</Font<</F1 5 0 R>>>>/MediaBox[0 0 200 200]/Contents 4 0 R>> endobj
4 0 obj <</Length {}>>
stream
",
            content.len()
        )
        .into_bytes();
        body.extend_from_slice(&content);
        body.extend_from_slice(b"\nendstream\nendobj\n");
        body.extend_from_slice(
            format!(
                "5 0 obj <</Type/Font/Subtype/Type1/BaseFont/{base_font}{encoding_entry}>> endobj\n"
            )
            .as_bytes(),
        );
        crate::pdf::test_pdf::build_xref_pdf(&body)
    }

    fn image_and_content_pdf(content: &[u8]) -> Vec<u8> {
        let mut body = format!(
            "\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<</Font<</F1 5 0 R>>/XObject<</Im1 6 0 R>>>>/MediaBox[0 0 200 200]/Contents 4 0 R>> endobj
4 0 obj <</Length {}>>
stream
",
            content.len()
        )
        .into_bytes();
        body.extend_from_slice(content);
        body.extend_from_slice(
            b"\nendstream\nendobj\n\
5 0 obj <</Type/Font/Subtype/Type1/BaseFont/Helvetica>> endobj\n\
6 0 obj <</Type/XObject/Subtype/Image/Width 1/Height 1/ColorSpace/DeviceGray/BitsPerComponent 8/Filter/DCTDecode/Length 3>>\n\
stream\nJPG\nendstream\nendobj\n",
        );
        crate::pdf::test_pdf::build_xref_pdf(&body)
    }

    fn content_pdf(content: &[u8]) -> Vec<u8> {
        let mut body = format!(
            "\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<</Font<</F1 5 0 R>>>>/MediaBox[0 0 200 200]/Contents 4 0 R>> endobj
4 0 obj <</Length {}>>
stream
",
            content.len()
        )
        .into_bytes();
        body.extend_from_slice(content);
        body.extend_from_slice(b"\nendstream\nendobj\n");
        body.extend_from_slice(b"5 0 obj <</Type/Font/Subtype/Type1/BaseFont/Helvetica>> endobj\n");
        crate::pdf::test_pdf::build_xref_pdf(&body)
    }

    #[test]
    fn convert_symbol_font_without_encoding_emits_greek_and_math() {
        let bytes = encoded_text_pdf("Symbol", None, &[0x41, 0x70, 0xA5]);
        let out = convert_pdf_to_markdown(&bytes, &ConvertOptions::default()).unwrap();
        assert!(
            out.markdown.contains('\u{0391}')
                && out.markdown.contains('\u{03C0}')
                && out.markdown.contains('\u{221E}'),
            "{}",
            out.markdown
        );
    }

    #[test]
    fn convert_zapf_dingbats_without_encoding_emits_dingbats() {
        let bytes = encoded_text_pdf("ZapfDingbats", None, &[0x33, 0x6C]);
        let out = convert_pdf_to_markdown(&bytes, &ConvertOptions::default()).unwrap();
        assert!(out.markdown.contains('\u{2713}'), "{}", out.markdown);
        assert!(out.markdown.contains('\u{25CF}'), "{}", out.markdown);
        assert!(!out.markdown.contains('3'));
    }

    #[test]
    fn convert_mac_expert_encoding_emits_small_caps_figures_fractions_ligatures() {
        let bytes = encoded_text_pdf(
            "Times-Roman",
            Some("MacExpertEncoding"),
            &[0x61, 0x31, 0x48, 0x57],
        );
        let out = convert_pdf_to_markdown(&bytes, &ConvertOptions::default()).unwrap();
        assert!(out.markdown.contains("A1\u{00BD}fi"), "{}", out.markdown);
    }

    #[test]
    fn convert_actual_text_replaces_glyph_sequence() {
        let bytes =
            content_pdf(b"BT /F1 12 Tf /Span << /ActualText (fi) >> BDC (f) Tj (i) Tj EMC ET");
        let out = convert_pdf_to_markdown(&bytes, &ConvertOptions::default()).unwrap();
        assert!(out.markdown.contains("fi"), "{}", out.markdown);
        assert!(!out.markdown.contains("fi fi"));
    }

    #[test]
    fn convert_actual_text_utf16be_and_nested_spans() {
        let bytes = content_pdf(
            b"BT /F1 12 Tf /Span << /ActualText <FEFF00410042> >> BDC (xx) Tj EMC \
              /Span << /ActualText (OUTER) >> BDC /Span << /ActualText (INNER) >> BDC (z) Tj EMC EMC ET",
        );
        let out = convert_pdf_to_markdown(&bytes, &ConvertOptions::default()).unwrap();
        assert!(out.markdown.contains("AB"), "{}", out.markdown);
        assert!(out.markdown.contains("OUTER"), "{}", out.markdown);
        assert!(!out.markdown.contains("INNER"), "{}", out.markdown);
        assert!(!out.markdown.contains("xx"), "{}", out.markdown);
    }
}
