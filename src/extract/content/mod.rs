//! Content-stream interpreter for PDF text extraction.
//!
//! Walks the text-showing operators (`Tj`, `TJ`, `'`, `"`), tracks the text
//! matrix enough to recover line breaks, and applies a simple width-based
//! heuristic to recover inter-word spaces that PDF producers express as
//! horizontal displacements rather than literal ASCII space characters.
//!
//! The tokenizer in [`super::parser`] hands us one operator at a time with
//! its operands borrowed from the input bytes, so this module never sees a
//! heap-allocated `String` operator name or a `Vec<Object>` operand list.

use std::borrow::Cow;
use std::collections::HashMap;

#[cfg(test)]
use crate::pdf::Object;
use crate::pdf::{Dictionary, ObjectId};

use super::font::{Advance, PdfFont};
#[cfg(test)]
use super::image::PageImages;
use super::layout::{font_style, PageLayout, PathRect, Span, SpanKind};
use super::orient::{orient_page_layout, PageGeom, SpanGeom};
use super::parser::{Parser, Token};
use super::FormXObject;

mod forms;
mod matrix;

use forms::{FormExecution, FormExecutionLimits, FORM_EXECUTION_LIMITS};
use matrix::{text_direction_changed, Matrix};

/// Map from a page's font-resource name (e.g. `b"F1"`) to a borrowed handle
/// on the parsed font in the document-wide cache.
pub type PageFonts<'a> = HashMap<Vec<u8>, &'a PdfFont>;

/// Extracted image filename keyed by the image XObject's object ID. Resource
/// names remain context-local and resolve through `ContentResources` first.
pub(super) type ImageFilenames<'a> = HashMap<ObjectId, &'a str>;

struct ContentResources<'a, 'fonts> {
    fonts: &'a PageFonts<'fonts>,
    xobjects: &'a HashMap<Vec<u8>, ObjectId>,
}

struct FormContext<'a, 'fonts> {
    forms: &'a HashMap<ObjectId, FormXObject>,
    fonts: &'a HashMap<ObjectId, PageFonts<'fonts>>,
    images: &'a ImageFilenames<'a>,
}

/// Sentinel that wraps image-reference filenames in the extracted text.
/// The markdown layer rewrites `\u{0001}NAME\u{0001}` into `![alt](DIR/NAME)`.
/// Chosen because `\u{0001}` never appears in normal PDF text content.
pub(crate) const IMAGE_MARK: char = '\u{0001}';
/// Separates an optional alt string from the filename inside an image sentinel.
pub(crate) const IMAGE_ALT_MARK: char = '\u{0002}';

/// Threshold below which a positive `TJ` displacement is treated as kerning
/// rather than a word-break. PDF expresses these values in thousandths of
/// the current text-space unit, so 100 ≈ a tenth of an em.
const TJ_SPACE_THRESHOLD: f32 = 100.0;

/// Figure drawings can emit tens of thousands of segments. Table detection
/// only needs a handful of axis-aligned rules.
const MAX_PATH_RECTS: usize = 256;

struct PageExtractCfg<'a> {
    limits: FormExecutionLimits,
    keep_text: bool,
    geom: PageGeom,
    link_rects: &'a [(f32, f32, f32, f32)],
}

/// Operand stack for a single content-stream operator. PDF operators take at
/// most six numeric operands (`Tm`), and at most one name/string/array
/// operand each, so a fixed-size buffer comfortably holds the worst case
/// without ever touching the heap on the hot path.
#[derive(Default)]
struct Operands<'a> {
    nums: [f32; 6],
    num_count: u8,
    name: Option<&'a [u8]>,
    string: Option<Cow<'a, [u8]>>,
    array: Vec<ArrayItem<'a>>,
    has_array: bool,
}

impl Operands<'_> {
    fn push_num(&mut self, v: f32) {
        if let Some(slot) = self.nums.get_mut(self.num_count as usize) {
            *slot = v;
        }
        self.num_count = self.num_count.saturating_add(1);
    }
    fn nums(&self) -> &[f32] {
        let n = (self.num_count as usize).min(self.nums.len());
        &self.nums[..n]
    }
    fn reset(&mut self) {
        self.num_count = 0;
        self.name = None;
        self.string = None;
        self.array.clear();
        self.has_array = false;
    }
}

enum ArrayItem<'a> {
    Num(f32),
    Str(Cow<'a, [u8]>),
}

/// Extract the page's text. Newlines mark new lines; pages are returned as
/// independent strings so the caller can splice page breaks between them.
#[cfg(test)]
pub fn extract_page_text(
    content_bytes: &[u8],
    fonts: &PageFonts<'_>,
    images: &PageImages<'_>,
) -> String {
    let mut xobjects = HashMap::new();
    let mut image_filenames = ImageFilenames::new();
    let mut next_object_number = 1u32;
    for (name, &filename) in images {
        let id = ObjectId(next_object_number, 0);
        next_object_number = next_object_number.saturating_add(1);
        xobjects.insert(name.clone(), id);
        image_filenames.insert(id, filename);
    }
    let forms = HashMap::new();
    let form_fonts = HashMap::new();
    extract_page_text_with_forms(
        content_bytes,
        fonts,
        &xobjects,
        &forms,
        &form_fonts,
        &image_filenames,
        FORM_EXECUTION_LIMITS,
    )
}

struct PageBuilder {
    out: String,
    layout: PageLayout,
    ctm: Matrix,
    ctm_stack: Vec<(Matrix, f32)>,
    path_x: f32,
    path_y: f32,
    mcid: Option<u32>,
    mcid_stack: Vec<Option<u32>>,
    /// Innermost `/ActualText` replacements currently covering painted glyphs.
    actual_text_stack: Vec<Option<String>>,
    actual_text_depth: usize,
    /// `/Alt` from enclosing marked-content property lists (`None` = inherit).
    alt_stack: Vec<Option<String>>,
    actual_origin: Option<(f32, f32, f32)>,
    scratch: String,
    keep_text: bool,
    last_ws: bool,
    last_alnum: bool,
    emitted: usize,
    /// Parallel to `layout.spans`: writing direction and baseline length.
    span_geom: Vec<SpanGeom>,
    link_rects: Vec<(f32, f32, f32, f32)>,
}

impl PageBuilder {
    #[cfg(test)]
    fn new(cap: usize) -> Self {
        Self::create(cap, true)
    }

    fn create(content_len: usize, keep_text: bool) -> Self {
        let mut layout = PageLayout::default();
        layout.spans.reserve(content_len / 32);
        let mut span_geom = Vec::new();
        span_geom.reserve(content_len / 32);
        Self {
            out: if keep_text {
                String::with_capacity(content_len)
            } else {
                String::new()
            },
            layout,
            ctm: Matrix::identity(),
            ctm_stack: Vec::new(),
            path_x: 0.0,
            path_y: 0.0,
            mcid: None,
            mcid_stack: Vec::new(),
            actual_text_stack: Vec::new(),
            actual_text_depth: 0,
            alt_stack: Vec::new(),
            actual_origin: None,
            scratch: String::new(),
            keep_text,
            last_ws: true,
            link_rects: Vec::new(),
            last_alnum: false,
            emitted: 0,
            span_geom,
        }
    }

    fn apply(&self, x: f32, y: f32) -> (f32, f32) {
        self.ctm.apply(x, y)
    }

    fn current_alt(&self) -> Option<String> {
        self.alt_stack.iter().rev().find_map(|a| a.clone())
    }

    fn push_rect(&mut self, x: f32, y: f32, w: f32, h: f32) {
        let (x0, y0) = self.apply(x, y);
        let (x1, y1) = self.apply(x + w, y + h);
        self.record_rect(x0.min(x1), y0.min(y1), (x1 - x0).abs(), (y1 - y0).abs());
    }

    fn push_segment(&mut self, x1: f32, y1: f32, x2: f32, y2: f32) {
        let (ax, ay) = self.apply(x1, y1);
        let (bx, by) = self.apply(x2, y2);
        let dx = (bx - ax).abs();
        let dy = (by - ay).abs();
        // Figures emit dense polylines; only axis-aligned rules feed tables.
        if dx > 1.5 && dy > 1.5 {
            return;
        }
        self.record_rect(ax.min(bx), ay.min(by), dx.max(0.5), dy.max(0.5));
    }

    fn record_rect(&mut self, x: f32, y: f32, w: f32, h: f32) {
        if self.layout.rects.len() >= MAX_PATH_RECTS {
            return;
        }
        let rule = (h < 2.5 && w > 16.0) || (w < 2.5 && h > 16.0);
        let cell = w > 8.0 && h > 8.0 && w < 280.0 && h < 80.0;
        if !rule && !cell {
            return;
        }
        self.layout.rects.push(PathRect { x, y, w, h });
    }
}

pub(super) struct LayoutForms<'a, 'fonts> {
    pub xobjects: &'a HashMap<ObjectId, FormXObject>,
    pub fonts: &'a HashMap<ObjectId, PageFonts<'fonts>>,
    pub images: &'a ImageFilenames<'a>,
    pub link_rects: &'a [(f32, f32, f32, f32)],
    pub geom: PageGeom,
}

pub(super) fn extract_page_layout<'fonts>(
    content_bytes: &[u8],
    fonts: &PageFonts<'fonts>,
    xobjects: &HashMap<Vec<u8>, ObjectId>,
    forms: &LayoutForms<'_, 'fonts>,
    keep_text: bool,
) -> (PageLayout, super::orient::PageMap) {
    extract_page_with_form_limits(
        content_bytes,
        fonts,
        xobjects,
        forms.xobjects,
        forms.fonts,
        forms.images,
        PageExtractCfg {
            limits: FORM_EXECUTION_LIMITS,
            keep_text,
            geom: forms.geom,
            link_rects: forms.link_rects,
        },
    )
}

/// Extract page text while resolving Form XObjects at each `Do` paint.
#[cfg(test)]
fn extract_page_text_with_forms<'fonts>(
    content_bytes: &[u8],
    fonts: &PageFonts<'fonts>,
    xobjects: &HashMap<Vec<u8>, ObjectId>,
    forms: &HashMap<ObjectId, FormXObject>,
    form_fonts: &HashMap<ObjectId, PageFonts<'fonts>>,
    image_filenames: &ImageFilenames<'_>,
    limits: FormExecutionLimits,
) -> String {
    extract_page_with_form_limits(
        content_bytes,
        fonts,
        xobjects,
        forms,
        form_fonts,
        image_filenames,
        PageExtractCfg {
            limits,
            keep_text: true,
            geom: PageGeom::upright(),
            link_rects: &[],
        },
    )
    .0
    .text
}

fn extract_page_with_form_limits<'fonts>(
    content_bytes: &[u8],
    fonts: &PageFonts<'fonts>,
    xobjects: &HashMap<Vec<u8>, ObjectId>,
    forms: &HashMap<ObjectId, FormXObject>,
    form_fonts: &HashMap<ObjectId, PageFonts<'fonts>>,
    image_filenames: &ImageFilenames<'_>,
    cfg: PageExtractCfg<'_>,
) -> (PageLayout, super::orient::PageMap) {
    let mut page = PageBuilder::create(content_bytes.len(), cfg.keep_text);
    page.link_rects = cfg.link_rects.to_vec();
    let resources = ContentResources { fonts, xobjects };
    let form_context = FormContext {
        forms,
        fonts: form_fonts,
        images: image_filenames,
    };
    let mut state = TextState::default();
    let mut form_execution = FormExecution::new(cfg.limits);
    extract_content_into(
        content_bytes,
        &resources,
        &form_context,
        &mut state,
        &mut form_execution,
        &mut page,
    );
    let PageBuilder {
        out,
        mut layout,
        keep_text,
        mut span_geom,
        ..
    } = page;
    if keep_text {
        layout.text = out;
    }
    let map = orient_page_layout(&mut layout, &mut span_geom, cfg.geom);
    (layout, map)
}

fn extract_content_into<'fonts>(
    content_bytes: &[u8],
    resources: &ContentResources<'_, 'fonts>,
    form_context: &FormContext<'_, 'fonts>,
    state: &mut TextState<'fonts>,
    form_execution: &mut FormExecution,
    page: &mut PageBuilder,
) {
    let mut parser = Parser::new(content_bytes);
    let mut ops: Operands<'_> = Operands::default();

    loop {
        if form_execution.is_nested() && form_execution.output_exhausted() {
            break;
        }
        match parser.next_token() {
            Token::Eof => break,
            Token::Num(n) => ops.push_num(n),
            Token::Name(n) => ops.name = Some(n),
            Token::Str(s) => ops.string = Some(s),
            Token::ArrayStart => {
                ops.array.clear();
                loop {
                    match parser.next_token() {
                        Token::Num(n) => ops.array.push(ArrayItem::Num(n)),
                        Token::Str(s) => ops.array.push(ArrayItem::Str(s)),
                        Token::ArrayEnd | Token::Eof => break,
                        _ => {}
                    }
                }
                ops.has_array = true;
            }
            Token::ArrayEnd => {}
            Token::Op(op) => {
                if op == b"BDC" {
                    page.mcid_stack.push(page.mcid);
                    if let Some(id) = parser.pending_mcid.take() {
                        page.mcid = Some(id);
                    }
                    let actual = parser.pending_actual_text.take();
                    if actual.is_some() {
                        page.actual_text_depth = page.actual_text_depth.saturating_add(1);
                    }
                    page.actual_text_stack.push(actual);
                    page.alt_stack.push(parser.pending_alt.take());
                } else if op == b"BMC" {
                    page.mcid_stack.push(page.mcid);
                    page.actual_text_stack.push(None);
                    page.alt_stack.push(None);
                } else if op == b"EMC" {
                    if let Some(Some(text)) = page.actual_text_stack.pop() {
                        page.actual_text_depth = page.actual_text_depth.saturating_sub(1);
                        if page.actual_text_depth == 0 {
                            emit_actual_text(state, page, &text);
                        }
                    }
                    page.alt_stack.pop();
                    page.mcid = page.mcid_stack.pop().flatten();
                }
                let charge_output = form_execution.is_nested();
                let output_start = if page.keep_text {
                    page.out.len()
                } else {
                    page.emitted
                };
                let charged_start = form_execution.charged();
                dispatch(
                    op,
                    &ops,
                    state,
                    resources,
                    form_context,
                    form_execution,
                    page,
                );
                if charge_output {
                    let added = if page.keep_text {
                        page.out.len().saturating_sub(output_start)
                    } else {
                        page.emitted.saturating_sub(output_start)
                    };
                    let nested_charge = form_execution.charged().saturating_sub(charged_start);
                    let extra = added.saturating_sub(nested_charge);
                    if page.keep_text {
                        form_execution.charge_output(Some(&mut page.out), extra);
                    } else {
                        form_execution.charge_output(None, extra);
                    }
                }
                if op == b"BI" {
                    skip_inline_image(&mut parser);
                }
                ops.reset();
            }
        }
    }
}

fn skip_inline_image(parser: &mut Parser<'_>) {
    loop {
        match parser.next_token() {
            Token::Op(op) if op == b"ID" => {
                parser.skip_inline_image();
                return;
            }
            Token::Eof => return,
            _ => {}
        }
    }
}

#[derive(Default)]
struct TextState<'a> {
    in_text_object: bool,
    text_matrix: Option<Matrix>,
    line_matrix: Option<Matrix>,
    /// Currently selected font; resolved once at each `Tf` so the per-glyph
    /// hot path avoids hashing the page's font name on every text-show.
    font: Option<&'a PdfFont>,
    font_size: f32,
    rise: f32,
    leading: f32,
    char_spacing: f32,
    word_spacing: f32,
    /// `Tz` as a fraction; 0.0 means unset (100%).
    horizontal_scaling: f32,
    /// Where the last show left the pen, when the font's real widths put
    /// it there. It outlives `ET` so a word split across text objects
    /// (an underlined word, a font change) is still measured. Estimated
    /// pens only locate spans, never word gaps.
    pen_end_x: Option<f32>,
    pen_end_y: Option<f32>,
    last_y: Option<f32>,
    last_x: Option<f32>,
    pending_space: bool,
    pending_form_word_boundary: bool,
    bold: bool,
    italic: bool,
    mono: bool,
    /// Exponential moving average of the vertical distance between
    /// consecutive lines on this page. Used to tell a normal line wrap
    /// (≈ this value) from a paragraph break (significantly more).
    typical_line_height: Option<f32>,
    /// Cached `|line_matrix|` so `Tj`/`TJ` skip `hypot` per show.
    hx: f32,
    vx: f32,
}

impl TextState<'_> {
    fn inherited_for_form(caller: &Self) -> Self {
        Self {
            font: caller.font,
            font_size: caller.font_size,
            rise: caller.rise,
            leading: caller.leading,
            char_spacing: caller.char_spacing,
            word_spacing: caller.word_spacing,
            horizontal_scaling: caller.horizontal_scaling,
            bold: caller.bold,
            italic: caller.italic,
            mono: caller.mono,
            hx: caller.hx,
            vx: caller.vx,
            ..Self::default()
        }
    }

    fn hscale(&self) -> f32 {
        if self.hx > 0.0 {
            self.hx
        } else {
            1.0
        }
    }

    fn vscale(&self) -> f32 {
        if self.vx > 0.0 {
            self.vx
        } else {
            1.0
        }
    }

    fn tz(&self) -> f32 {
        if self.horizontal_scaling > 0.0 {
            self.horizontal_scaling
        } else {
            1.0
        }
    }

    /// Move the pen along the baseline by `tx` unscaled text-space units.
    fn advance_pen(&mut self, tx: f32) {
        let tx = tx * self.tz();
        if let Some(m) = self.text_matrix.as_mut() {
            m.translate(tx, 0.0);
        }
    }

    fn set_line_matrix(&mut self, m: Matrix) {
        (self.hx, self.vx) = m.basis_lengths();
        self.text_matrix = Some(m);
        self.line_matrix = Some(m);
    }
}

fn dispatch<'fonts>(
    op: &[u8],
    ops: &Operands<'_>,
    state: &mut TextState<'fonts>,
    resources: &ContentResources<'_, 'fonts>,
    form_context: &FormContext<'_, 'fonts>,
    form_execution: &mut FormExecution,
    page: &mut PageBuilder,
) {
    match op {
        b"BT" => {
            state.in_text_object = true;
            state.set_line_matrix(Matrix::identity());
        }
        b"ET" => {
            state.in_text_object = false;
        }
        b"Tf" => {
            if let (Some(name), [size, ..]) = (ops.name, ops.nums()) {
                state.font = resources.fonts.get(name).copied();
                state.font_size = *size;
                let (b1, i1, m1) = font_style(name);
                let (b2, i2, m2) = state
                    .font
                    .map(|f| font_style(&f.base_font))
                    .unwrap_or((false, false, false));
                state.bold = b1 || b2;
                state.italic = i1 || i2;
                state.mono = m1 || m2;
            }
        }
        b"Ts" => {
            if let [rise, ..] = ops.nums() {
                state.rise = *rise;
            }
        }
        b"TL" => {
            if let [v, ..] = ops.nums() {
                state.leading = *v;
            }
        }
        b"Tc" => {
            if let [v, ..] = ops.nums() {
                state.char_spacing = *v;
            }
        }
        b"Tw" => {
            if let [v, ..] = ops.nums() {
                state.word_spacing = *v;
            }
        }
        b"Tz" => {
            if let [v, ..] = ops.nums() {
                state.horizontal_scaling = *v / 100.0;
            }
        }
        b"Tm" => {
            if let Some(m) = Matrix::from_nums(ops.nums()) {
                let direction_changed = state
                    .line_matrix
                    .map(|previous| text_direction_changed(previous, m))
                    .unwrap_or(false);
                let pen_x = state.pen_end_x;
                // Measure the jump in the previous writing direction so a
                // turn onto a rotated run is a word break, not a new line.
                position_changed(state, m.e, m.f, pen_x, form_execution.output_floor(), page);
                state.set_line_matrix(m);
                if direction_changed {
                    state.pending_space = true;
                }
            }
        }
        b"Td" | b"TD" => {
            if let [tx, ty, ..] = ops.nums() {
                if op == b"TD" {
                    state.leading = -*ty;
                }
                translate_line(state, *tx, *ty, form_execution.output_floor(), page);
            }
        }
        // `'` and `"` are `T*` followed by `Tj`; `"` also takes word/char
        // spacing operands, which we don't model.
        b"Tj" | b"T*" | b"'" | b"\"" => {
            if op != b"Tj" {
                let leading = state.leading;
                translate_line(state, 0.0, -leading, form_execution.output_floor(), page);
            }
            if op != b"T*" {
                if let Some(s) = ops.string.as_deref() {
                    emit(state, s, page);
                }
            }
        }
        b"Do" => {
            if let Some(name) = ops.name {
                if let Some(id) = resources.xobjects.get(name).copied() {
                    if let Some(filename) = form_context.images.get(&id) {
                        if emit_image_marker(filename, form_execution, page) {
                            state.pending_space = false;
                            state.pending_form_word_boundary = false;
                        }
                        return;
                    }
                    let start = page.out.len();
                    let span_start = page.layout.spans.len();
                    let prev_alnum = page.last_alnum;
                    let prev_ws = page.last_ws;
                    if emit_form(id, state, resources, form_context, form_execution, page) {
                        join_form_output(state, page, start, span_start, prev_ws, prev_alnum);
                    }
                }
            }
        }
        b"TJ" if ops.has_array => {
            for item in &ops.array {
                match item {
                    ArrayItem::Str(s) => emit(state, s, page),
                    ArrayItem::Num(v) => {
                        if *v <= -TJ_SPACE_THRESHOLD {
                            state.pending_space = true;
                        }
                        let size = state.font_size;
                        state.advance_pen(-*v / 1000.0 * size);
                        if state.pen_end_x.is_some() {
                            state.pen_end_x = state.text_matrix.map(|m| m.e);
                            state.pen_end_y = state.text_matrix.map(|m| m.f);
                        }
                    }
                }
            }
        }
        b"q" => page.ctm_stack.push((page.ctm, state.rise)),
        b"Q" => {
            if let Some((saved, rise)) = page.ctm_stack.pop() {
                page.ctm = saved;
                state.rise = rise;
            }
        }
        b"cm" => {
            if let Some(n) = Matrix::from_nums(ops.nums()) {
                page.ctm = n.concat(page.ctm);
            }
        }
        b"re" => {
            if let [x, y, w, h, ..] = ops.nums() {
                page.push_rect(*x, *y, *w, *h);
            }
        }
        b"m" => {
            if let [x, y, ..] = ops.nums() {
                page.path_x = *x;
                page.path_y = *y;
            }
        }
        b"l" => {
            if let [x, y, ..] = ops.nums() {
                page.push_segment(page.path_x, page.path_y, *x, *y);
                page.path_x = *x;
                page.path_y = *y;
            }
        }
        _ => {}
    }
}

/// Shift the text-line matrix and report the move to the line/word-break
/// heuristics. Shared by `Td`, `TD`, `T*`, `'`, and `"`.
fn translate_line(
    state: &mut TextState<'_>,
    tx: f32,
    ty: f32,
    output_floor: usize,
    page: &mut PageBuilder,
) {
    let Some(mut line) = state.line_matrix else {
        return;
    };
    line.translate(tx, ty);
    let pen_x = state.pen_end_x;
    state.set_line_matrix(line);
    position_changed(state, line.e, line.f, pen_x, output_floor, page);
}

/// Recover a word break at the seam between the caller's output and the text
/// a Form XObject just painted. `start` / `span_start` mark that seam, and
/// `prev_ws` / `prev_alnum` describe the byte before it.
fn join_form_output(
    state: &mut TextState<'_>,
    page: &mut PageBuilder,
    start: usize,
    span_start: usize,
    prev_ws: bool,
    prev_alnum: bool,
) {
    if page.keep_text {
        let previous = page.out[..start].chars().next_back();
        let first = page.out[start..].chars().next();
        let adjacent_words = previous
            .zip(first)
            .map(|(left, right)| left.is_alphanumeric() && right.is_alphanumeric())
            .unwrap_or(false);
        let boundary_is_tight = previous.map(|ch| !ch.is_whitespace()).unwrap_or(false)
            && first.map(|ch| !ch.is_whitespace()).unwrap_or(false);
        if boundary_is_tight && (state.pending_space || adjacent_words) {
            page.out.insert(start, ' ');
        }
        state.pending_form_word_boundary = page
            .out
            .chars()
            .next_back()
            .map(|ch| ch.is_alphanumeric())
            .unwrap_or(false);
    } else if let Some(first) = page.layout.spans.get_mut(span_start) {
        let leading = first.text.chars().next();
        let first_ws = leading.map(char::is_whitespace).unwrap_or(true);
        let first_alnum = leading.map(char::is_alphanumeric).unwrap_or(false);
        if !prev_ws && !first_ws && (state.pending_space || (prev_alnum && first_alnum)) {
            first.space_before = true;
        }
        state.pending_form_word_boundary = page.last_alnum;
    }
    state.pending_space = false;
}

fn emit_image_marker(
    filename: &str,
    form_execution: &FormExecution,
    page: &mut PageBuilder,
) -> bool {
    if page.actual_text_depth > 0 {
        return true;
    }
    let marker_len = IMAGE_MARK.len_utf8() * 2 + filename.len() + 2;
    if page.keep_text {
        let out = &mut page.out;
        let output_floor = form_execution.output_floor().min(out.len());
        if form_execution.is_nested() {
            let (removable_breaks, missing_breaks) =
                trailing_break_adjustment(out, 2, output_floor);
            let Some(final_len) = out
                .len()
                .checked_sub(removable_breaks)
                .and_then(|len| len.checked_add(missing_breaks))
                .and_then(|len| len.checked_add(marker_len))
            else {
                return false;
            };
            let added = final_len.saturating_sub(out.len());
            if added > form_execution.output_remaining() {
                return false;
            }
        }

        ensure_trailing_breaks(out, 2, output_floor);
        out.push(IMAGE_MARK);
        out.push_str(filename);
        out.push(IMAGE_MARK);
        out.push_str("\n\n");
    } else if form_execution.is_nested() && marker_len > form_execution.output_remaining() {
        return false;
    }
    page.emitted += marker_len;
    page.last_ws = true;
    page.last_alnum = false;
    let (x, y) = page.apply(0.0, 0.0);
    page.layout.spans.push(Span {
        text: filename.to_string(),
        x,
        y,
        width: 1.0,
        height: 1.0,
        font_size: 1.0,
        bold: false,
        italic: false,
        mono: false,
        kind: SpanKind::Image,
        mcid: page.mcid,
        alt: page.current_alt(),
        space_before: false,
        uri: None,
    });
    page.span_geom.push(SpanGeom::horizontal(1.0));
    true
}

fn emit_form<'fonts>(
    id: ObjectId,
    caller_state: &TextState<'fonts>,
    caller_resources: &ContentResources<'_, 'fonts>,
    form_context: &FormContext<'_, 'fonts>,
    form_execution: &mut FormExecution,
    page: &mut PageBuilder,
) -> bool {
    let Some(form) = form_context.forms.get(&id) else {
        return false;
    };
    let start = page.out.len();
    let emitted_start = page.emitted;
    if !form_execution.try_enter(id, form.content.len(), start) {
        return false;
    }
    let mut state = TextState::inherited_for_form(caller_state);
    if let (Some(fonts), Some(xobjects)) = (form_context.fonts.get(&id), form.xobject_refs.as_ref())
    {
        let resources = ContentResources { fonts, xobjects };
        extract_content_into(
            &form.content,
            &resources,
            form_context,
            &mut state,
            form_execution,
            page,
        );
    } else {
        extract_content_into(
            &form.content,
            caller_resources,
            form_context,
            &mut state,
            form_execution,
            page,
        );
    }
    form_execution.leave();
    if page.keep_text {
        page.out
            .get(start..)
            .map(|text| text.chars().any(|ch| !ch.is_whitespace()))
            .unwrap_or(false)
    } else {
        page.emitted > emitted_start
    }
}

fn emit(state: &mut TextState<'_>, bytes: &[u8], page: &mut PageBuilder) {
    let Some(font) = state.font else { return };
    let pen = state.text_matrix;
    let measured = font.advance(bytes);
    // Fonts without widths keep the old half-em-per-glyph estimate.
    let advance = measured.unwrap_or(Advance {
        width: bytes.len() as f32 * 0.5,
        glyphs: bytes.len(),
        spaces: 0,
    });
    state.advance_pen(
        advance.width * state.font_size
            + advance.glyphs as f32 * state.char_spacing
            + advance.spaces as f32 * state.word_spacing,
    );
    state.pen_end_x = state
        .text_matrix
        .filter(|_| measured.is_some())
        .map(|m| m.e);
    state.pen_end_y = state
        .text_matrix
        .filter(|_| measured.is_some())
        .map(|m| m.f);

    if page.actual_text_depth > 0 {
        if page.actual_origin.is_none() {
            if let Some(m) = pen {
                let (x, y) = page.apply(m.e, m.f);
                page.actual_origin = Some((x, y, state.font_size.abs().max(0.1)));
            }
        }
        return;
    }

    page.scratch.clear();
    font.decode_into(bytes, &mut page.scratch);
    if page.scratch.is_empty() {
        return;
    }

    let added_space = if page.keep_text {
        state.pending_space && !ends_with_ascii_whitespace(&page.out) && !page.out.is_empty()
    } else {
        state.pending_space && !page.last_ws && page.emitted > 0
    };
    let form_space = if !added_space && state.pending_form_word_boundary {
        let previous_is_word = if page.keep_text {
            page.out
                .chars()
                .next_back()
                .map(|ch| ch.is_alphanumeric())
                .unwrap_or(false)
        } else {
            page.last_alnum
        };
        let first_is_word = page
            .scratch
            .chars()
            .next()
            .map(|ch| ch.is_alphanumeric())
            .unwrap_or(false);
        previous_is_word && first_is_word
    } else {
        false
    };
    state.pending_space = false;
    state.pending_form_word_boundary = false;

    if page.keep_text {
        if added_space || form_space {
            page.out.push(' ');
        }
        page.out.push_str(&page.scratch);
    }
    page.emitted += page.scratch.len() + usize::from(added_space || form_space);
    page.last_ws = ends_with_ascii_whitespace(&page.scratch);
    page.last_alnum = page
        .scratch
        .chars()
        .next_back()
        .map(|ch| ch.is_alphanumeric())
        .unwrap_or(false);

    let hx = state.hscale();
    let vx = state.vscale();
    let font_size = (state.font_size.abs() * vx).max(0.1);
    let (x, y, extra_w, geom) = match (pen, state.text_matrix) {
        (Some(start), Some(end)) => {
            // Rise affects painted glyphs, never the pen or line matrix.
            let dx = start.c * state.rise;
            let dy = start.d * state.rise;
            let (x0, y0) = page.apply(start.e + dx, start.f + dy);
            let (x1, y1) = page.apply(end.e + dx, end.f + dy);
            let (ux, uy) = writing_dir(page, start);
            let advance = (x1 - x0).hypot(y1 - y0);
            (x0, y0, (x1 - x0).max(0.0), SpanGeom { ux, uy, advance })
        }
        _ => {
            let raw_x = state.last_x.unwrap_or(0.0);
            let raw_y = state.last_y.unwrap_or(0.0);
            let (x, y) = page.apply(raw_x, raw_y);
            let extra_w = page.scratch.len() as f32 * font_size * 0.5 * hx.max(0.1);
            (x, y, extra_w, SpanGeom::horizontal(extra_w))
        }
    };
    let space = added_space || form_space;
    if merge_span(page, x, y, font_size, space, state, geom) {
        return;
    }
    page.layout.spans.push(Span {
        text: std::mem::take(&mut page.scratch),
        x,
        y,
        width: extra_w,
        height: font_size,
        font_size,
        bold: state.bold,
        italic: state.italic,
        mono: state.mono,
        kind: SpanKind::Text,
        mcid: page.mcid,
        alt: None,
        space_before: space,
        uri: None,
    });
    page.span_geom.push(geom);
}

fn link_rect_id(rects: &[(f32, f32, f32, f32)], x: f32, y: f32, h: f32) -> Option<usize> {
    if rects.is_empty() {
        return None;
    }
    let cy = y + h.max(0.1) * 0.35;
    rects.iter().position(|&(x0, y0, x1, y1)| {
        x >= x0 - 1.0 && x <= x1 + 1.0 && cy >= y0 - 1.0 && cy <= y1 + 1.0
    })
}

fn run_stays_in_link(rects: &[(f32, f32, f32, f32)], id: Option<usize>, x: f32, w: f32) -> bool {
    let Some(i) = id else {
        return true;
    };
    let (_, _, x1, _) = rects[i];
    x + w <= x1 + 2.0
}

fn emit_actual_text(state: &mut TextState<'_>, page: &mut PageBuilder, text: &str) {
    if text.is_empty() {
        page.actual_origin = None;
        return;
    }
    page.scratch.clear();
    page.scratch.push_str(text);

    let added_space = if page.keep_text {
        state.pending_space && !ends_with_ascii_whitespace(&page.out) && !page.out.is_empty()
    } else {
        state.pending_space && !page.last_ws && page.emitted > 0
    };
    state.pending_space = false;
    state.pending_form_word_boundary = false;

    if page.keep_text {
        if added_space {
            page.out.push(' ');
        }
        page.out.push_str(text);
    }
    page.emitted += text.len() + usize::from(added_space);
    page.last_ws = ends_with_ascii_whitespace(text);
    page.last_alnum = text
        .chars()
        .next_back()
        .map(|ch| ch.is_alphanumeric())
        .unwrap_or(false);

    let (x, y, font_size) = page.actual_origin.take().unwrap_or_else(|| {
        let raw_x = state
            .text_matrix
            .map(|m| m.e)
            .or(state.last_x)
            .unwrap_or(0.0);
        let raw_y = state
            .text_matrix
            .map(|m| m.f)
            .or(state.last_y)
            .unwrap_or(0.0);
        let (x, y) = page.apply(raw_x, raw_y);
        (x, y, state.font_size.abs().max(0.1))
    });
    let extra_w = text.len() as f32 * font_size * 0.5;
    let geom = state
        .text_matrix
        .or(state.line_matrix)
        .map(|m| {
            let (ux, uy) = writing_dir(page, m);
            SpanGeom {
                ux,
                uy,
                advance: extra_w,
            }
        })
        .unwrap_or_else(|| SpanGeom::horizontal(extra_w));
    if merge_span(page, x, y, font_size, added_space, state, geom) {
        return;
    }
    page.layout.spans.push(Span {
        text: text.to_string(),
        x,
        y,
        width: extra_w,
        height: font_size,
        font_size,
        bold: state.bold,
        italic: state.italic,
        mono: state.mono,
        kind: SpanKind::Text,
        mcid: page.mcid,
        alt: None,
        space_before: added_space,
        uri: None,
    });
    page.span_geom.push(geom);
}

fn writing_dir(page: &PageBuilder, tm: Matrix) -> (f32, f32) {
    let (x0, y0) = page.apply(tm.e, tm.f);
    let (x1, y1) = page.apply(tm.e + tm.a, tm.f + tm.b);
    let dx = x1 - x0;
    let dy = y1 - y0;
    let len = dx.hypot(dy);
    if len <= f32::EPSILON {
        (1.0, 0.0)
    } else {
        (dx / len, dy / len)
    }
}

fn merge_span(
    page: &mut PageBuilder,
    x: f32,
    y: f32,
    font_size: f32,
    space: bool,
    state: &TextState<'_>,
    geom: SpanGeom,
) -> bool {
    let extra_w = if geom.ux > 0.94 && geom.uy.abs() < 0.35 {
        geom.advance
    } else {
        0.0
    };
    let mcid = page.mcid;
    let last_geom = page.span_geom.last().copied();
    let Some(last) = page.layout.spans.last() else {
        return false;
    };
    let horizontal = geom.ux > 0.94 && geom.uy.abs() < 0.35;
    let baseline_shift = if horizontal {
        (last.y - y).abs()
    } else {
        let dx = x - last.x;
        let dy = y - last.y;
        (-geom.uy * dx + geom.ux * dy).abs()
    };
    if last.kind != SpanKind::Text
        || last.bold != state.bold
        || last.italic != state.italic
        || last.mono != state.mono
        || last.mcid != mcid
        || baseline_shift > font_size * 0.35
        // TeX subscript drop is ~0.15 em; rounding lands some runs just under
        // that, so split a size change once the baseline has clearly moved.
        || (last.font_size.min(font_size) <= 0.85 * last.font_size.max(font_size)
            && baseline_shift >= 0.10 * last.font_size.max(font_size))
    {
        return false;
    }
    // Same paint origin, or a continuation on this line. Loose justified
    // word gaps reach ~0.5 em; tight table gutters run from ~0.7 em.
    let close = if horizontal {
        (x - last.x).abs() < 1.0 || x <= last.x + last.width + font_size * 0.6
    } else {
        let along = geom.ux * (x - last.x) + geom.uy * (y - last.y);
        let prev = last_geom.map(|g| g.advance).unwrap_or(last.width);
        along.abs() < 1.0 || along <= prev + font_size * 0.6
    };
    if !close {
        return false;
    }
    // Keep a URI-link run from swallowing neighbouring unlinked glyphs.
    let last_link = link_rect_id(&page.link_rects, last.x, last.y, last.height);
    let next_link = link_rect_id(&page.link_rects, x, y, font_size);
    let run_w = if horizontal { extra_w } else { geom.advance };
    if last_link != next_link || !run_stays_in_link(&page.link_rects, last_link, x, run_w) {
        return false;
    }
    let last_x = last.x;
    let last_y = last.y;
    let last_width = last.width;
    let Some(last) = page.layout.spans.last_mut() else {
        return false;
    };
    if space && !last.text.ends_with(' ') {
        last.text.push(' ');
    }
    last.text.push_str(&page.scratch);
    if horizontal {
        last.width = (x + extra_w - last_x).max(last_width + extra_w);
    } else {
        last.width = (x + extra_w - last_x).max(0.0);
    }
    if let Some(slot) = page.span_geom.last_mut() {
        let along = geom.ux * (x - last_x) + geom.uy * (y - last_y);
        slot.advance = (along + geom.advance).max(slot.advance + geom.advance);
        slot.ux = geom.ux;
        slot.uy = geom.uy;
    }
    true
}

fn ends_with_ascii_whitespace(out: &str) -> bool {
    matches!(out.as_bytes().last(), Some(b' ' | b'\n' | b'\t' | b'\r'))
}

/// Called after `Td`, `Tm`, `T*`, `'`, `"` update the text-line matrix.
/// A vertical change emits a newline (single `\n` for a normal line wrap,
/// `\n\n` for what looks like a paragraph break); a horizontal change
/// defers a space until the next glyph is drawn so trailing position-only
/// operators don't dump stray whitespace.
fn position_changed(
    state: &mut TextState<'_>,
    new_x: f32,
    new_y: f32,
    pen_x: Option<f32>,
    output_floor: usize,
    page: &mut PageBuilder,
) {
    if !state.in_text_object {
        state.last_x = Some(new_x);
        state.last_y = Some(new_y);
        return;
    }
    let axis = state
        .line_matrix
        .map(|m| writing_dir(page, m))
        .unwrap_or((1.0, 0.0));
    if axis.0 <= 0.94 || axis.1.abs() >= 0.35 {
        position_changed_rotated(state, new_x, new_y, axis, output_floor, page);
        return;
    }
    let prev_y = state.last_y.unwrap_or(new_y);
    let dy = (new_y - prev_y).abs();
    // Some producers set `Tf` to 1 and put the visible point size in `Tm`.
    // Measure the transformed text basis so those normal advances are not
    // mistaken for paragraph-sized jumps or word breaks.
    let horizontal_scale = state.hscale();
    let vertical_scale = state.vscale();
    let font_size = state.font_size.abs();
    let effective_font_size = (font_size * vertical_scale).max(1.0);
    let line_threshold = effective_font_size * 0.4;
    if dy > line_threshold {
        // Paragraph break: either we've established a typical line height
        // for this page and this jump is much larger, OR the vertical
        // distance is more than two font sizes (e.g. column reset).
        let is_paragraph = match state.typical_line_height {
            Some(typical) => dy > typical * 1.5,
            None => dy > effective_font_size * 2.0,
        };
        if page.keep_text && !page.out.is_empty() {
            ensure_trailing_breaks(
                &mut page.out,
                if is_paragraph { 2 } else { 1 },
                output_floor,
            );
        }
        if is_paragraph {
            page.last_ws = true;
        }
        state.pending_space = false;
        state.pending_form_word_boundary = false;
        // Train the EMA on line-height-sized jumps only; column/section
        // resets would otherwise blow the running average.
        if !is_paragraph {
            let new_ema = match state.typical_line_height {
                Some(t) => t * 0.7 + dy * 0.3,
                None => dy,
            };
            state.typical_line_height = Some(new_ema);
        }
    } else if let Some(pen_x) = pen_x {
        // The gap after the last glyph: kerning stays under ~0.1 em, and
        // even a squeezed justified space is wider than 0.15 em.
        if new_x - pen_x > (font_size * horizontal_scale).max(1.0) * 0.15 {
            state.pending_space = true;
        }
    } else if let Some(prev_x) = state.last_x {
        let dx = new_x - prev_x;
        // A forward horizontal jump of more than ~20% of an em is too wide
        // to be intra-glyph kerning; treat it as a deferred word break.
        if dx > (font_size * horizontal_scale).max(1.0) * 0.2 {
            state.pending_space = true;
        }
    }
    state.last_x = Some(new_x);
    state.last_y = Some(new_y);
}

/// Same line/word-break rules as [`position_changed`], measured along the
/// writing direction so a 90° text matrix does not treat every glyph as a
/// new line.
fn position_changed_rotated(
    state: &mut TextState<'_>,
    new_x: f32,
    new_y: f32,
    axis: (f32, f32),
    output_floor: usize,
    page: &mut PageBuilder,
) {
    let (ux, uy) = axis;
    let (nx, ny) = page.apply(new_x, new_y);
    let (px, py) = page.apply(state.last_x.unwrap_or(new_x), state.last_y.unwrap_or(new_y));
    let dx = nx - px;
    let dy = ny - py;
    let perp = (-uy * dx + ux * dy).abs();
    let horizontal_scale = state.hscale();
    let vertical_scale = state.vscale();
    let font_size = state.font_size.abs();
    let effective_font_size = (font_size * vertical_scale).max(1.0);
    let line_threshold = effective_font_size * 0.4;
    if perp > line_threshold {
        let is_paragraph = match state.typical_line_height {
            Some(typical) => perp > typical * 1.5,
            None => perp > effective_font_size * 2.0,
        };
        if page.keep_text && !page.out.is_empty() {
            ensure_trailing_breaks(
                &mut page.out,
                if is_paragraph { 2 } else { 1 },
                output_floor,
            );
        }
        if is_paragraph {
            page.last_ws = true;
        }
        state.pending_space = false;
        state.pending_form_word_boundary = false;
        if !is_paragraph {
            let new_ema = match state.typical_line_height {
                Some(t) => t * 0.7 + perp * 0.3,
                None => perp,
            };
            state.typical_line_height = Some(new_ema);
        }
    } else if let (Some(pen_x), Some(pen_y)) = (state.pen_end_x, state.pen_end_y) {
        let (ex, ey) = page.apply(pen_x, pen_y);
        let along = (nx - ex) * ux + (ny - ey) * uy;
        if along > (font_size * horizontal_scale).max(1.0) * 0.15 {
            state.pending_space = true;
        }
    } else {
        let along = dx * ux + dy * uy;
        if along > (font_size * horizontal_scale).max(1.0) * 0.2 {
            state.pending_space = true;
        }
    }
    state.last_x = Some(new_x);
    state.last_y = Some(new_y);
}

/// Normalize Form-owned trailing newlines, then ensure the suffix has at
/// least `count` without modifying caller-owned bytes below `output_floor`.
fn ensure_trailing_breaks(out: &mut String, count: usize, output_floor: usize) {
    let (removable, missing) = trailing_break_adjustment(out, count, output_floor);
    out.truncate(out.len() - removable);
    for _ in 0..missing {
        out.push('\n');
    }
}

fn trailing_break_adjustment(out: &str, count: usize, output_floor: usize) -> (usize, usize) {
    let output_floor = output_floor.min(out.len());
    let removable = out.as_bytes()[output_floor..]
        .iter()
        .rev()
        .take_while(|&&byte| byte == b'\n')
        .count();
    let normalized_len = out.len() - removable;
    let existing = out.as_bytes()[..normalized_len]
        .iter()
        .rev()
        .take(count)
        .take_while(|&&byte| byte == b'\n')
        .count();
    (removable, count - existing)
}

/// Map a page's `/Resources/Font` entries to their font object IDs without
/// parsing the fonts themselves — the caller looks the parsed fonts up in
/// a document-wide cache to avoid re-parsing the same font across pages.
pub fn page_font_refs(
    doc: &crate::pdf::Document<'_>,
    resources: &Dictionary,
) -> HashMap<Vec<u8>, ObjectId> {
    super::resource_name_refs(doc, resources, b"Font")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn font_map(font: &PdfFont) -> HashMap<Vec<u8>, &PdfFont> {
        let mut m = HashMap::new();
        m.insert(b"F1".to_vec(), font);
        m
    }

    fn form(content: &[u8]) -> FormXObject {
        FormXObject {
            content: content.to_vec(),
            font_refs: None,
            xobject_refs: None,
        }
    }

    #[test]
    fn extract_handles_every_text_show_variant() {
        // Default font decodes ASCII bytes through StandardEncoding so we
        // can read back the output as the literal characters we wrote.
        let font = PdfFont::default();
        let fonts = font_map(&font);
        let images = PageImages::new();
        let stream = b"\
BT
/F1 12 Tf
14 TL
1 0 0 1 50 700 Tm
(line1) Tj
T*
(line2) '
0 -14 Td
(line3) \"
0 -14 TD
[(He) -200 (llo)] TJ
ET
";
        let out = extract_page_text(stream, &fonts, &images);
        // Every literal we emitted ought to appear.
        for needle in ["line1", "line2", "line3", "He", "llo"] {
            assert!(out.contains(needle), "missing {needle}:\n{out}");
        }
    }

    #[test]
    fn extract_drops_position_change_outside_text_object() {
        let font = PdfFont::default();
        let fonts = font_map(&font);
        let images = PageImages::new();
        // `Tm` outside a text object should be a no-op (updates last_x/y
        // but doesn't emit content).
        let stream = b"1 0 0 1 0 0 Tm";
        let out = extract_page_text(stream, &fonts, &images);
        assert!(out.is_empty());
    }

    #[test]
    fn extract_paints_image_xobjects_via_do_op() {
        let font = PdfFont::default();
        let fonts = font_map(&font);
        let mut images = PageImages::new();
        images.insert(b"Im1".to_vec(), "img-001.jpg");
        // `Do` reads the most recent /Name operand and emits an image marker.
        let stream = b"/Im1 Do";
        let out = extract_page_text(stream, &fonts, &images);
        assert!(out.contains("img-001.jpg"));
        // Sentinel character must appear too.
        assert!(out.contains(IMAGE_MARK));
    }

    #[test]
    fn extract_keeps_tr3_text_painted_over_an_image() {
        // Acrobat / ocrmypdf write the OCR layer as `3 Tr` (invisible).
        let font = PdfFont::default();
        let fonts = font_map(&font);
        let mut images = PageImages::new();
        images.insert(b"Im1".to_vec(), "img-001.jpg");
        let stream = b"/Im1 Do BT 3 Tr /F1 12 Tf 1 0 0 1 72 100 Tm (OCR layer) Tj ET";
        let out = extract_page_text(stream, &fonts, &images);
        assert!(out.contains("OCR layer"), "{out}");
        assert!(out.contains("img-001.jpg"), "{out}");
    }

    #[test]
    fn extract_keeps_tr7_clip_text() {
        let font = PdfFont::default();
        let fonts = font_map(&font);
        let images = PageImages::new();
        let stream = b"BT 7 Tr /F1 12 Tf 1 0 0 1 72 100 Tm (Clip text) Tj ET";
        let out = extract_page_text(stream, &fonts, &images);
        assert_eq!(out, "Clip text");
    }

    #[test]
    fn extract_joins_tr3_words_placed_with_one_tm_each() {
        let font = PdfFont::default();
        let fonts = font_map(&font);
        let images = PageImages::new();
        let stream = b"\
BT
3 Tr
/F1 12 Tf
1 0 0 1 72 100 Tm
(Hello) Tj
1 0 0 1 110 100 Tm
(world) Tj
1 0 0 1 72 80 Tm
(from) Tj
1 0 0 1 100 80 Tm
(OCR) Tj
ET
";
        let out = extract_page_text(stream, &fonts, &images);
        assert_eq!(out, "Hello world\nfrom OCR");
    }

    #[test]
    fn unknown_xobject_names_are_ignored() {
        let font = PdfFont::default();
        let fonts = font_map(&font);
        let images = PageImages::new();
        let stream = b"/Unknown Do";
        let out = extract_page_text(stream, &fonts, &images);
        assert!(out.is_empty());
    }

    #[test]
    fn stray_array_end_outside_array_is_ignored() {
        let font = PdfFont::default();
        let fonts = font_map(&font);
        let images = PageImages::new();
        let stream = b"BT /F1 12 Tf 100 700 Td (ok) Tj ] ET";
        let out = extract_page_text(stream, &fonts, &images);
        assert!(out.contains("ok"));
    }

    #[test]
    fn tj_array_ignores_non_text_operands() {
        let font = PdfFont::default();
        let fonts = font_map(&font);
        let images = PageImages::new();
        let stream = b"BT /F1 12 Tf [/Ignored (ok)] TJ ET";
        let out = extract_page_text(stream, &fonts, &images);
        assert_eq!(out, "ok");
    }

    #[test]
    fn pending_space_is_restored_when_decode_emits_nothing() {
        let font = PdfFont::default();
        let fonts = font_map(&font);
        let images = PageImages::new();
        let stream = b"BT /F1 12 Tf [(A) -200 (\x01) (B)] TJ ET";
        let out = extract_page_text(stream, &fonts, &images);
        assert_eq!(out, "A B");
    }

    #[test]
    fn form_word_boundary_waits_for_the_next_decoded_character() {
        let font = PdfFont::default();
        let fonts = font_map(&font);
        let id = ObjectId(1, 0);
        let xobjects = HashMap::from([(b"Fm".to_vec(), id)]);
        let forms = HashMap::from([(id, form(b"BT /F1 12 Tf (word) Tj ET"))]);
        let form_fonts = HashMap::new();
        let image_filenames = ImageFilenames::new();

        let punctuation = extract_page_text_with_forms(
            b"/Fm Do BT /F1 12 Tf (!) Tj ET",
            &fonts,
            &xobjects,
            &forms,
            &form_fonts,
            &image_filenames,
            FORM_EXECUTION_LIMITS,
        );
        assert_eq!(punctuation, "word!");

        let alphanumeric = extract_page_text_with_forms(
            b"/Fm Do BT /F1 12 Tf (\x01) Tj (next) Tj ET",
            &fonts,
            &xobjects,
            &forms,
            &form_fonts,
            &image_filenames,
            FORM_EXECUTION_LIMITS,
        );
        assert_eq!(alphanumeric, "word next");
    }

    #[test]
    fn form_execution_budgets_bound_branching_and_output() {
        let font = PdfFont::default();
        let fonts = font_map(&font);
        let root = ObjectId(1, 0);
        let branch = ObjectId(2, 0);
        let leaf = ObjectId(3, 0);
        let xobjects = HashMap::from([
            (b"Root".to_vec(), root),
            (b"Branch".to_vec(), branch),
            (b"Leaf".to_vec(), leaf),
        ]);
        let forms = HashMap::from([
            (root, form(b"/Branch Do /Branch Do")),
            (branch, form(b"/Leaf Do /Leaf Do")),
            (leaf, form(b"BT /F1 12 Tf (x) Tj ET")),
        ]);
        let form_fonts = HashMap::new();
        let image_filenames = ImageFilenames::new();

        let invocation_limited = extract_page_text_with_forms(
            b"/Root Do",
            &fonts,
            &xobjects,
            &forms,
            &form_fonts,
            &image_filenames,
            FormExecutionLimits {
                invocations: 4,
                input_bytes: usize::MAX,
                output_bytes: usize::MAX,
            },
        );
        assert_eq!(invocation_limited, "x x");

        let output_forms = HashMap::from([(leaf, form(b"BT /F1 12 Tf (abcdef) Tj ET"))]);
        let output_limited = extract_page_text_with_forms(
            b"/Leaf Do /Leaf Do",
            &fonts,
            &xobjects,
            &output_forms,
            &form_fonts,
            &image_filenames,
            FormExecutionLimits {
                invocations: usize::MAX,
                input_bytes: usize::MAX,
                output_bytes: 3,
            },
        );
        assert_eq!(output_limited, "abc");

        let silent = ObjectId(4, 0);
        let marker = ObjectId(5, 0);
        let input_xobjects = HashMap::from([
            (b"Root".to_vec(), root),
            (b"Silent".to_vec(), silent),
            (b"Marker".to_vec(), marker),
        ]);
        let root_content = b"/Silent Do /Silent Do /Marker Do";
        let silent_content = b"q Q";
        let input_forms = HashMap::from([
            (root, form(root_content)),
            (silent, form(silent_content)),
            (marker, form(b"BT /F1 12 Tf (x) Tj ET")),
        ]);
        let input_limited = extract_page_text_with_forms(
            b"/Root Do",
            &fonts,
            &input_xobjects,
            &input_forms,
            &form_fonts,
            &image_filenames,
            FormExecutionLimits {
                invocations: usize::MAX,
                input_bytes: root_content.len() + silent_content.len() * 2,
                output_bytes: usize::MAX,
            },
        );
        assert!(input_limited.is_empty());
    }

    #[test]
    fn form_image_preserves_caller_breaks_at_its_output_floor() {
        let form_id = ObjectId(1, 0);
        let image_id = ObjectId(2, 0);
        let fonts: PageFonts<'_> = HashMap::new();
        let xobjects = HashMap::from([(b"Fm".to_vec(), form_id)]);
        let local_xobjects = HashMap::from([(b"Im".to_vec(), image_id)]);
        let forms = HashMap::from([(
            form_id,
            FormXObject {
                content: b"/Im Do".to_vec(),
                font_refs: Some(HashMap::new()),
                xobject_refs: Some(local_xobjects),
            },
        )]);
        let form_fonts = HashMap::from([(form_id, PageFonts::new())]);
        let image_filenames = HashMap::from([(image_id, "img-001.jpg")]);
        let resources = ContentResources {
            fonts: &fonts,
            xobjects: &xobjects,
        };
        let form_context = FormContext {
            forms: &forms,
            fonts: &form_fonts,
            images: &image_filenames,
        };
        let mut state = TextState {
            pending_space: true,
            ..TextState::default()
        };
        let marker = format!("{mark}img-001.jpg{mark}\n\n", mark = IMAGE_MARK);
        let mut form_execution = FormExecution::new(FormExecutionLimits {
            invocations: usize::MAX,
            input_bytes: usize::MAX,
            output_bytes: marker.len(),
        });
        let mut page = PageBuilder::new(0);
        page.out = String::from("caller\n\n\n");

        extract_content_into(
            b"/Fm Do",
            &resources,
            &form_context,
            &mut state,
            &mut form_execution,
            &mut page,
        );

        assert_eq!(page.out, format!("caller\n\n\n{marker}"));
        assert!(!state.pending_space);
        assert!(!state.pending_form_word_boundary);
    }

    #[test]
    fn form_image_marker_is_atomic_at_the_output_budget() {
        let form_id = ObjectId(1, 0);
        let image_id = ObjectId(2, 0);
        let fonts: PageFonts<'_> = HashMap::new();
        let xobjects = HashMap::from([(b"Fm".to_vec(), form_id)]);
        let forms = HashMap::from([(
            form_id,
            FormXObject {
                content: b"/Im Do".to_vec(),
                font_refs: Some(HashMap::new()),
                xobject_refs: Some(HashMap::from([(b"Im".to_vec(), image_id)])),
            },
        )]);
        let form_fonts = HashMap::from([(form_id, PageFonts::new())]);
        let image_filenames = HashMap::from([(image_id, "img-001.jpg")]);
        let complete = format!("\n\n{mark}img-001.jpg{mark}\n\n", mark = IMAGE_MARK);

        let too_small = extract_page_text_with_forms(
            b"/Fm Do",
            &fonts,
            &xobjects,
            &forms,
            &form_fonts,
            &image_filenames,
            FormExecutionLimits {
                invocations: usize::MAX,
                input_bytes: usize::MAX,
                output_bytes: complete.len() - 1,
            },
        );
        assert!(too_small.is_empty());

        let exact = extract_page_text_with_forms(
            b"/Fm Do",
            &fonts,
            &xobjects,
            &forms,
            &form_fonts,
            &image_filenames,
            FormExecutionLimits {
                invocations: usize::MAX,
                input_bytes: usize::MAX,
                output_bytes: complete.len(),
            },
        );
        assert_eq!(exact, complete);

        let image_xobjects = HashMap::from([(b"Im".to_vec(), image_id)]);
        let resources = ContentResources {
            fonts: &fonts,
            xobjects: &image_xobjects,
        };
        let form_context = FormContext {
            forms: &forms,
            fonts: &form_fonts,
            images: &image_filenames,
        };
        let mut state = TextState {
            pending_space: true,
            pending_form_word_boundary: true,
            ..TextState::default()
        };
        let mut form_execution = FormExecution::new(FormExecutionLimits {
            invocations: usize::MAX,
            input_bytes: usize::MAX,
            output_bytes: complete.len() - 1,
        });
        assert!(form_execution.try_enter(form_id, 0, 0));
        let mut page = PageBuilder::new(0);
        extract_content_into(
            b"/Im Do",
            &resources,
            &form_context,
            &mut state,
            &mut form_execution,
            &mut page,
        );
        assert!(page.out.is_empty());
        assert!(state.pending_space);
        assert!(state.pending_form_word_boundary);
    }

    #[test]
    fn ensure_trailing_breaks_collapses_existing_newlines() {
        let mut s = String::from("abc\n\n\n");
        ensure_trailing_breaks(&mut s, 1, 0);
        assert_eq!(s, "abc\n");
        // No prior newlines: append the requested number.
        let mut s = String::from("abc");
        ensure_trailing_breaks(&mut s, 2, 0);
        assert_eq!(s, "abc\n\n");

        let mut s = String::from("caller\n\n\n");
        let output_floor = s.len();
        ensure_trailing_breaks(&mut s, 2, output_floor);
        assert_eq!(s, "caller\n\n\n");

        let mut s = String::from("caller\n");
        let output_floor = s.len();
        ensure_trailing_breaks(&mut s, 2, output_floor);
        assert_eq!(s, "caller\n\n");

        let mut s = String::from("caller");
        let output_floor = s.len();
        ensure_trailing_breaks(&mut s, 2, output_floor);
        assert_eq!(s, "caller\n\n");
    }

    #[test]
    fn skip_inline_image_exits_on_eof_without_id() {
        // No `ID` keyword in the stream → skip_inline_image must terminate
        // when the outer tokenizer hits EOF.
        let font = PdfFont::default();
        let fonts = font_map(&font);
        let images = PageImages::new();
        let stream = b"BI /W 1";
        // Just exercising the path — should not loop forever.
        let _ = extract_page_text(stream, &fonts, &images);
    }

    #[test]
    fn operands_buffer_caps_at_capacity() {
        // More than 6 numeric operands shouldn't panic; the extras are
        // silently dropped by `push_num`.
        let font = PdfFont::default();
        let fonts = font_map(&font);
        let images = PageImages::new();
        let stream = b"1 2 3 4 5 6 7 8 9 Tm";
        let _ = extract_page_text(stream, &fonts, &images);
    }

    #[test]
    fn position_change_records_paragraph_break_on_big_dy() {
        // First text-show establishes a baseline; the next text-show is
        // shifted vertically by a large dy, triggering ensure_trailing_breaks
        // for a paragraph break.
        let font = PdfFont::default();
        let fonts = font_map(&font);
        let images = PageImages::new();
        let stream = b"\
BT
/F1 12 Tf
1 0 0 1 0 700 Tm
(top) Tj
1 0 0 1 0 100 Tm
(bottom) Tj
ET
";
        let out = extract_page_text(stream, &fonts, &images);
        assert!(out.contains("top"));
        assert!(out.contains("bottom"));
        assert!(out.contains("\n"));
    }

    #[test]
    fn position_change_records_normal_line_break_with_text() {
        let font = PdfFont::default();
        let fonts = font_map(&font);
        let images = PageImages::new();
        let stream = b"\
BT
/F1 12 Tf
1 0 0 1 0 100 Tm
(top) Tj
1 0 0 1 0 88 Tm
(bottom) Tj
ET
";
        let out = extract_page_text(stream, &fonts, &images);
        assert!(out.contains("top\nbottom"), "{out:?}");
    }

    #[test]
    fn line_break_uses_font_size_scaled_by_text_matrix() {
        let font = PdfFont::default();
        let fonts = font_map(&font);
        let images = PageImages::new();
        // Word-generated PDFs commonly select a 1-unit font and scale the
        // text matrix to the visible 12-point size. A one-em line advance is
        // a normal wrap, not the 12x paragraph jump implied by raw `Tf`.
        let stream = b"\
BT
/F1 1 Tf
12 0 0 12 0 100 Tm
(top) Tj
0 -1 Td
(bottom) Tj
ET
";
        let out = extract_page_text(stream, &fonts, &images);
        assert_eq!(out, "top\nbottom");
    }

    #[test]
    fn word_gap_uses_font_size_scaled_by_text_matrix() {
        let font = PdfFont::default();
        let fonts = font_map(&font);
        let images = PageImages::new();
        // Same Tf=1 / Tm-scale-12 setup as the line-break test. A 0.1-em
        // Td is kerning; a 0.3-em Td is a word break. Raw `Tf` would treat
        // both as spaces because 0.1*12 already exceeds 0.2.
        let kerning = b"\
BT
/F1 1 Tf
12 0 0 12 0 100 Tm
(Hello) Tj
0.1 0 Td
(World) Tj
ET
";
        assert_eq!(extract_page_text(kerning, &fonts, &images), "HelloWorld");
        let word_break = b"\
BT
/F1 1 Tf
12 0 0 12 0 100 Tm
(Hello) Tj
0.3 0 Td
(World) Tj
ET
";
        assert_eq!(
            extract_page_text(word_break, &fonts, &images),
            "Hello World"
        );
    }

    #[test]
    fn text_direction_change_preserves_word_boundary() {
        let font = PdfFont::default();
        let fonts = font_map(&font);
        let images = PageImages::new();
        // A rotated production tag follows an upright footer with a small
        // page-space delta. It is a distinct text run even though the scaled
        // vertical threshold correctly does not classify it as a new line.
        let stream = b"\
BT
/F1 1 Tf
6.5 0 0 6.5 25 20 Tm
(932) Tj
0 5 -5 0 22 18 Tm
(cprice) Tj
ET
";
        let out = extract_page_text(stream, &fonts, &images);
        assert_eq!(out, "932 cprice");
    }

    #[test]
    fn position_change_with_empty_output_records_state_only() {
        let font = PdfFont::default();
        let fonts = font_map(&font);
        let images = PageImages::new();
        let stream = b"BT /F1 12 Tf 1 0 0 1 0 100 Tm 1 0 0 1 0 88 Tm ET";
        let out = extract_page_text(stream, &fonts, &images);
        assert!(out.is_empty());
    }

    #[test]
    fn operators_with_missing_operands_are_no_ops() {
        // Every text operator's body is gated on having the right operands.
        // Feeding bare operators without operands exercises the
        // pattern-doesn't-match arm of each `if let` in the dispatch.
        let font = PdfFont::default();
        let fonts = font_map(&font);
        let images = PageImages::new();
        let stream = b"BT Tf TL Tm Td TD T* Tj ' \" TJ Do ET";
        let out = extract_page_text(stream, &fonts, &images);
        assert!(out.is_empty());
    }

    #[test]
    fn emit_without_font_is_a_no_op() {
        // `Tj` runs before any `Tf` — emit returns early because state.font
        // is None.
        let font = PdfFont::default();
        let fonts = font_map(&font);
        let images = PageImages::new();
        let stream = b"BT (no font yet) Tj ET";
        let out = extract_page_text(stream, &fonts, &images);
        assert!(out.is_empty());
    }

    #[test]
    fn inline_image_block_is_skipped_via_id() {
        // BI / ID / EI sequence — the content interpreter should swallow
        // the inline image bytes and resume with the trailing operator.
        let font = PdfFont::default();
        let fonts = font_map(&font);
        let images = PageImages::new();
        let stream = b"BT /F1 12 Tf BI /W 1 /H 1 ID \x00\x01\x02\nEI (after) Tj ET";
        let out = extract_page_text(stream, &fonts, &images);
        assert!(out.contains("after"));
    }

    #[test]
    fn page_font_refs_returns_empty_for_non_dict_font_entry() {
        // /Font set to an integer — neither a Reference nor a Dictionary →
        // page_font_refs returns empty.
        let mut res = crate::pdf::Dictionary::new();
        res.insert(b"Font".to_vec(), Object::Integer(0));
        let bytes = crate::pdf::test_pdf::build_xref_pdf(
            b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
",
        );
        let doc = crate::pdf::Document::load(&bytes).unwrap();
        assert!(page_font_refs(&doc, &res).is_empty());
    }

    #[test]
    fn page_font_refs_returns_empty_when_font_entry_missing() {
        let res = crate::pdf::Dictionary::new();
        let bytes = crate::pdf::test_pdf::build_xref_pdf(
            b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
",
        );
        let doc = crate::pdf::Document::load(&bytes).unwrap();
        assert!(page_font_refs(&doc, &res).is_empty());
    }

    #[test]
    fn page_font_refs_returns_empty_when_font_reference_resolves_to_non_dict() {
        // /Font is a Reference pointing at a non-dict object → empty.
        let mut res = crate::pdf::Dictionary::new();
        res.insert(b"Font".to_vec(), Object::Reference(ObjectId(4, 0)));
        let bytes = crate::pdf::test_pdf::build_xref_pdf(
            b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
4 0 obj 42 endobj
",
        );
        let doc = crate::pdf::Document::load(&bytes).unwrap();
        assert!(page_font_refs(&doc, &res).is_empty());
    }

    #[test]
    fn page_font_refs_handles_each_dict_shape() {
        use crate::pdf::Document;
        // Build a doc with a Font dict referenced indirectly and a direct
        // font ref inside a resources dict.
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources 4 0 R/MediaBox[0 0 1 1]>> endobj
4 0 obj <</Font 5 0 R>> endobj
5 0 obj <</F1 6 0 R>> endobj
6 0 obj <</Type/Font/Subtype/Type1/BaseFont/Helvetica>> endobj
";
        let bytes = crate::pdf::test_pdf::build_xref_pdf(pdf);
        let doc = Document::load(&bytes).unwrap();
        let page_id = doc.pages()[0];
        let res = super::super::page_resources(&doc, page_id).unwrap();
        let refs = page_font_refs(&doc, &res);
        assert!(refs.contains_key(b"F1".as_slice()));
    }

    #[test]
    fn emit_records_positioned_text_and_path_rects() {
        let font = PdfFont::default();
        let fonts = font_map(&font);
        let forms = HashMap::new();
        let form_fonts = HashMap::new();
        let images = HashMap::new();
        let layout = extract_page_layout(
            b"BT /F1 18 Tf 1 0 0 1 50 700 Tm (Hello) Tj ET 10 20 30 40 re",
            &fonts,
            &HashMap::new(),
            &LayoutForms {
                xobjects: &forms,
                fonts: &form_fonts,
                images: &images,
                link_rects: &[],
                geom: PageGeom::upright(),
            },
            true,
        )
        .0;
        assert_eq!(layout.text, "Hello");
        assert_eq!(layout.spans.len(), 1);
        assert!((layout.spans[0].x - 50.0).abs() < 0.1);
        assert!((layout.spans[0].y - 700.0).abs() < 0.1);
        assert!(layout.spans[0].font_size > 10.0);
        assert_eq!(layout.rects.len(), 1);
        assert!((layout.rects[0].w - 30.0).abs() < 0.1);
    }

    fn measured_layout(content: &[u8]) -> PageLayout {
        let font = PdfFont::with_uniform_width(500.0);
        let fonts = font_map(&font);
        let forms = HashMap::new();
        let form_fonts = HashMap::new();
        let images = HashMap::new();
        extract_page_layout(
            content,
            &fonts,
            &HashMap::new(),
            &LayoutForms {
                xobjects: &forms,
                fonts: &form_fonts,
                images: &images,
                link_rects: &[],
                geom: PageGeom::upright(),
            },
            true,
        )
        .0
    }

    #[test]
    fn wide_tj_offset_starts_a_new_span_at_the_pen() {
        let layout = measured_layout(b"BT /F1 10 Tf 1 0 0 1 50 700 Tm [(ab) -2000 (cd)] TJ ET");
        assert_eq!(layout.spans.len(), 2, "{:?}", layout.spans);
        // Two half-em glyphs at 10pt, then a two-em gap.
        assert!((layout.spans[0].width - 10.0).abs() < 0.01);
        assert!((layout.spans[1].x - 80.0).abs() < 0.01);
        assert!(layout.spans[1].space_before);
    }

    #[test]
    fn word_sized_tj_offset_stays_in_the_span() {
        let layout = measured_layout(b"BT /F1 10 Tf 1 0 0 1 50 700 Tm [(ab) -250 (cd)] TJ ET");
        assert_eq!(layout.spans.len(), 1, "{:?}", layout.spans);
        assert_eq!(layout.spans[0].text, "ab cd");
        assert!((layout.spans[0].width - 22.5).abs() < 0.01);
    }

    #[test]
    fn char_word_and_horizontal_scaling_widen_the_advance() {
        let layout = measured_layout(b"BT /F1 10 Tf 2 Tc 3 Tw 50 Tz 1 0 0 1 0 0 Tm (a b) Tj ET");
        // Glyphs 15 + Tc 3x2 + Tw 3 = 24, at 50% horizontal scaling.
        assert!(
            (layout.spans[0].width - 12.0).abs() < 0.01,
            "{:?}",
            layout.spans
        );
    }

    #[test]
    fn measured_gap_spans_text_objects() {
        // TeX closes the text object around an underlined word; the period
        // after it starts a new one exactly at the pen.
        let tight = measured_layout(
            b"BT /F1 10 Tf 1 0 0 1 50 700 Tm (ab) Tj ET BT /F1 10 Tf 1 0 0 1 60 700 Tm (.) Tj ET",
        );
        assert_eq!(tight.text, "ab.");
        let spaced = measured_layout(
            b"BT /F1 10 Tf 1 0 0 1 50 700 Tm (ab) Tj ET BT /F1 10 Tf 1 0 0 1 63 700 Tm (c) Tj ET",
        );
        assert_eq!(spaced.text, "ab c");
    }

    #[test]
    fn text_shown_before_any_text_object_is_placed_by_its_last_position() {
        let layout = measured_layout(b"/F1 10 Tf (ab) Tj");
        assert_eq!(layout.spans.len(), 1);
        assert_eq!(layout.spans[0].x, 0.0);
        assert!((layout.spans[0].width - 10.0).abs() < 0.01);
    }

    #[test]
    fn graphics_state_and_path_ops_are_recorded() {
        let font = PdfFont::default();
        let fonts = font_map(&font);
        let forms = HashMap::new();
        let form_fonts = HashMap::new();
        let images = HashMap::new();
        let layout = extract_page_layout(
            b"q 2 0 0 2 0 0 cm 0 0 m 40 0 l Q 10 20 30 40 re /Span BMC BT /F1 12 Tf (X) Tj ET EMC",
            &fonts,
            &HashMap::new(),
            &LayoutForms {
                xobjects: &forms,
                fonts: &form_fonts,
                images: &images,
                link_rects: &[],
                geom: PageGeom::upright(),
            },
            true,
        )
        .0;
        assert!(layout.rects.len() >= 2);
        assert_eq!(layout.spans[0].text, "X");
        assert_eq!(layout.spans[0].mcid, None);
        // `Q` restores identity so the unscaled `re` is recorded as 30×40.
        assert!(layout.rects.iter().any(|r| (r.w - 30.0).abs() < 0.1));
    }

    #[test]
    fn bdc_attaches_mcid_to_span() {
        let font = PdfFont::default();
        let fonts = font_map(&font);
        let forms = HashMap::new();
        let form_fonts = HashMap::new();
        let images = HashMap::new();
        let layout = extract_page_layout(
            b"BT /F1 12 Tf /P << /MCID 3 >> BDC (Hi) Tj EMC ET",
            &fonts,
            &HashMap::new(),
            &LayoutForms {
                xobjects: &forms,
                fonts: &form_fonts,
                images: &images,
                link_rects: &[],
                geom: PageGeom::upright(),
            },
            true,
        )
        .0;
        assert_eq!(layout.spans[0].text, "Hi");
        assert_eq!(layout.spans[0].mcid, Some(3));
    }

    #[test]
    fn bdc_alt_attaches_to_image_span() {
        let font = PdfFont::default();
        let fonts = font_map(&font);
        let forms = HashMap::new();
        let form_fonts = HashMap::new();
        let image_id = ObjectId(4, 0);
        let xobjects = HashMap::from([(b"Im1".to_vec(), image_id)]);
        let images = HashMap::from([(image_id, "img-001.jpg")]);
        let layout = extract_page_layout(
            b"/Figure << /Alt (a cat) /MCID 0 >> BDC /Im1 Do EMC",
            &fonts,
            &xobjects,
            &LayoutForms {
                xobjects: &forms,
                fonts: &form_fonts,
                images: &images,
                link_rects: &[],
                geom: PageGeom::upright(),
            },
            false,
        )
        .0;
        assert_eq!(layout.spans.len(), 1);
        assert_eq!(layout.spans[0].kind, SpanKind::Image);
        assert_eq!(layout.spans[0].mcid, Some(0));
        assert_eq!(layout.spans[0].alt.as_deref(), Some("a cat"));
    }

    #[test]
    fn nested_bdc_alt_inherits_unless_inner_sets_one() {
        let font = PdfFont::default();
        let fonts = font_map(&font);
        let forms = HashMap::new();
        let form_fonts = HashMap::new();
        let image_id = ObjectId(4, 0);
        let xobjects = HashMap::from([(b"Im1".to_vec(), image_id)]);
        let images = HashMap::from([(image_id, "img-001.jpg")]);
        let inherited = extract_page_layout(
            b"/Figure << /Alt (outer) >> BDC /Span << /MCID 1 >> BDC /Im1 Do EMC EMC",
            &fonts,
            &xobjects,
            &LayoutForms {
                xobjects: &forms,
                fonts: &form_fonts,
                images: &images,
                link_rects: &[],
                geom: PageGeom::upright(),
            },
            false,
        )
        .0;
        assert_eq!(inherited.spans[0].alt.as_deref(), Some("outer"));

        let inner = extract_page_layout(
            b"/Figure << /Alt (outer) >> BDC /Span << /Alt (inner) >> BDC /Im1 Do EMC EMC",
            &fonts,
            &xobjects,
            &LayoutForms {
                xobjects: &forms,
                fonts: &form_fonts,
                images: &images,
                link_rects: &[],
                geom: PageGeom::upright(),
            },
            false,
        )
        .0;
        assert_eq!(inner.spans[0].alt.as_deref(), Some("inner"));
    }

    #[test]
    fn tex_subscript_drop_stays_a_separate_span() {
        // sample.pdf drops TeX subscripts by 1.636 on 10.91 pt type, which
        // rounding can place just under 0.15 em.
        let layout = measured_layout(
            b"BT /F1 10.91 Tf 1 0 0 1 50 700 Tm (LLM) Tj \
              /F1 7.97 Tf 1 0 0 1 66.365 698.364 Tm (gen) Tj \
              /F1 10.91 Tf 1 0 0 1 80 700 Tm (,) Tj ET",
        );
        let texts: Vec<&str> = layout.spans.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(texts, ["LLM", "gen", ","], "{:?}", layout.spans);
    }

    #[test]
    fn smaller_type_on_the_same_baseline_still_merges() {
        let layout = measured_layout(
            b"BT /F1 12 Tf 1 0 0 1 50 700 Tm (10) Tj \
              /F1 8 Tf 1 0 0 1 62 700 Tm (20) Tj ET",
        );
        assert_eq!(layout.spans.len(), 1, "{:?}", layout.spans);
        assert_eq!(layout.spans[0].text, "1020");
    }

    fn layout_of(content: &[u8]) -> PageLayout {
        let font = PdfFont::default();
        let fonts = font_map(&font);
        let forms = HashMap::new();
        let form_fonts = HashMap::new();
        let images = HashMap::new();
        extract_page_layout(
            content,
            &fonts,
            &HashMap::new(),
            &LayoutForms {
                xobjects: &forms,
                fonts: &form_fonts,
                images: &images,
                link_rects: &[],
                geom: PageGeom::upright(),
            },
            true,
        )
        .0
    }

    #[test]
    fn actual_text_replaces_covered_glyphs() {
        let layout =
            layout_of(b"BT /F1 12 Tf /Span << /ActualText (fi) >> BDC (f) Tj (i) Tj EMC ET");
        assert_eq!(layout.text, "fi");
        assert_eq!(layout.spans[0].text, "fi");
    }

    #[test]
    fn actual_text_utf16be_and_pdfdoc_strings() {
        let utf16 =
            layout_of(b"BT /F1 12 Tf /Span << /ActualText <FEFF03B103C0> >> BDC (xx) Tj EMC ET");
        assert_eq!(utf16.text, "\u{03B1}\u{03C0}");
        let pdfdoc = layout_of(b"BT /F1 12 Tf /Span << /ActualText <80> >> BDC (x) Tj EMC ET");
        assert_eq!(pdfdoc.text, "\u{2022}");
    }

    #[test]
    fn nested_actual_text_outer_replacement_wins() {
        let layout = layout_of(
            b"BT /F1 12 Tf /Span << /ActualText (OUTER) >> BDC \
              /Span << /ActualText (INNER) >> BDC (xx) Tj EMC (yy) Tj EMC ET",
        );
        assert_eq!(layout.text, "OUTER");
    }

    #[test]
    fn nested_actual_text_inner_replacement_keeps_outer_glyphs() {
        let layout = layout_of(
            b"BT /F1 12 Tf /Span BMC (A) Tj \
              /Span << /ActualText (fi) >> BDC (xx) Tj EMC (B) Tj EMC ET",
        );
        assert_eq!(layout.text, "AfiB");
    }

    #[test]
    fn empty_actual_text_suppresses_glyphs_and_emits_nothing() {
        let layout =
            layout_of(b"BT /F1 12 Tf /Span << /ActualText () >> BDC (secret) Tj EMC (ok) Tj ET");
        assert_eq!(layout.text, "ok");
    }

    #[test]
    fn actual_text_without_glyphs_still_emits_replacement() {
        let layout =
            layout_of(b"BT /F1 12 Tf 1 0 0 1 10 20 Tm /Span << /ActualText (Hi) >> BDC EMC ET");
        assert_eq!(layout.text, "Hi");
    }
}
