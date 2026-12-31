//! Positioned page content collected while interpreting a content stream.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpanKind {
    Text,
    Image,
}

#[derive(Debug, Clone)]
pub struct Span {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub font_size: f32,
    pub bold: bool,
    pub italic: bool,
    pub mono: bool,
    pub kind: SpanKind,
    pub mcid: Option<u32>,
    /// Word-break recovered before this span (`TJ` gap / `Td`), not a glyph.
    pub space_before: bool,
    /// URI from a `/Link` annotation whose `/Rect` covers this span.
    pub uri: Option<String>,
}

#[derive(Debug, Clone, Copy)]
pub struct PathRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Debug, Clone, Default)]
pub struct PageLayout {
    pub text: String,
    pub spans: Vec<Span>,
    pub rects: Vec<PathRect>,
}

/// Infer bold/italic/mono from a PDF font name (`/BaseFont` or resource name).
pub fn font_style(name: &[u8]) -> (bool, bool, bool) {
    // Shortest marker is 4 bytes (`bold`, `ital`, `medi`, `mono`).
    if name.len() < 4 {
        return (false, false, false);
    }
    let bold = contains_ci(name, b"bold")
        || contains_ci(name, b"black")
        || contains_ci(name, b"heavy")
        || contains_ci(name, b"demibold")
        || contains_ci(name, b"semibold")
        // URW's Times clone (`NimbusRomNo9L-Medi`) spells bold "Medi".
        || contains_ci(name, b"medi");
    let italic = contains_ci(name, b"ital") || contains_ci(name, b"oblique");
    let mono = contains_ci(name, b"courier")
        || contains_ci(name, b"mono")
        || contains_ci(name, b"consolas")
        || contains_ci(name, b"menlo")
        || contains_ci(name, b"monaco")
        || contains_ci(name, b"lucidaconsole");
    (bold, italic, mono)
}

fn contains_ci(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn font_style_detects_common_names() {
        assert_eq!(font_style(b"Times-Bold"), (true, false, false));
        assert_eq!(font_style(b"Helvetica-Oblique"), (false, true, false));
        assert_eq!(font_style(b"Courier"), (false, false, true));
        assert_eq!(font_style(b"Menlo-BoldItalic"), (true, true, true));
        assert_eq!(font_style(b"Helv"), (false, false, false));
        assert_eq!(font_style(b"NimbusRomNo9L-Medi"), (true, false, false));
        assert_eq!(font_style(b"NimbusRomNo9L-ReguItal"), (false, true, false));
        assert_eq!(font_style(b"TIMES-BOLD"), (true, false, false));
        assert_eq!(font_style(b"F1"), (false, false, false));
        assert_eq!(font_style(b"TT2"), (false, false, false));
    }
}
