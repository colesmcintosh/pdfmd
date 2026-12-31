//! A C ABI over [`crate::convert_pdf_to_markdown`], for callers outside Rust.
//!
//! The Python package in `python/` binds this with `ctypes`; anything that
//! can call C can use it too. Keeping the boundary at plain pointers and
//! lengths is what lets the crate ship bindings without taking on a
//! binding-generator dependency. The crate package includes `include/pdfmd.h`,
//! which must stay in lockstep with the `#[repr(C)]` types in this module.
//!
//! Every buffer handed out is `(pointer, length)` — no NUL terminator is
//! implied, because extracted text may legitimately contain any byte.
//! [`pdfmd_convert`] always returns a non-null [`PdfmdResult`] that the
//! caller must hand back to [`pdfmd_result_free`] exactly once.
//! [`pdfmd_convert_ex`] is the same conversion with a page selection;
//! `pdfmd_convert` stays for callers built against the older signature.
//!
//! ```c
//! #include "pdfmd.h"
//!
//! PdfmdResult *r = pdfmd_convert(bytes, len, 0, NULL);
//! if (r->error) { fwrite(r->error, 1, r->error_len, stderr); }
//! else          { fwrite(r->markdown, 1, r->markdown_len, stdout); }
//! pdfmd_result_free(r);
//! ```

use std::ffi::c_void;
use std::os::raw::c_char;

use crate::{convert_pdf_to_markdown, ConvertOptions, ExtractedImage};

/// One extracted image: a borrowed view into the owning [`PdfmdResult`].
#[repr(C)]
pub struct PdfmdImage {
    /// `img-NNN.ext`, UTF-8, not NUL-terminated.
    pub filename: *const u8,
    /// Length of [`filename`](Self::filename) in bytes.
    pub filename_len: usize,
    /// Encoded file bytes, ready to write to `dir/filename`.
    pub bytes: *const u8,
    /// Length of [`bytes`](Self::bytes).
    pub bytes_len: usize,
}

/// The outcome of one conversion. Exactly one of `markdown` and `error` is
/// non-null; `images` is non-null only when `image_count` is greater than 0.
#[repr(C)]
pub struct PdfmdResult {
    /// UTF-8 Markdown, not NUL-terminated. Null when [`error`](Self::error) is set.
    pub markdown: *const u8,
    /// Length of [`markdown`](Self::markdown) in bytes.
    pub markdown_len: usize,
    /// Extracted images. Null when [`image_count`](Self::image_count) is 0.
    pub images: *const PdfmdImage,
    /// Number of entries at [`images`](Self::images).
    pub image_count: usize,
    /// UTF-8 message, not NUL-terminated. Null when the conversion succeeded.
    pub error: *const u8,
    /// Length of [`error`](Self::error) in bytes.
    pub error_len: usize,
    /// Opaque handle owning every buffer above. Do not dereference; pass the
    /// whole result back to [`pdfmd_result_free`].
    owner: *mut c_void,
    /// 1-based page numbers that produced no text. Null when
    /// `empty_page_count` is 0. Appended so the fields above keep their
    /// offsets for callers built against an older header.
    pub empty_pages: *const usize,
    /// Number of entries at [`empty_pages`](Self::empty_pages).
    pub empty_page_count: usize,
    /// Total pages in the document, including pages skipped by a selection.
    /// Appended so earlier field offsets stay the same. 0 on failure.
    pub page_count: usize,
}

/// Backing storage for the pointers in a [`PdfmdResult`]. Boxed before any
/// pointer is taken, so the heap buffers stay put for the caller's lifetime.
struct Owned {
    /// Markdown on success, the error message on failure.
    text: String,
    images: Vec<ExtractedImage>,
    views: Vec<PdfmdImage>,
    empty_pages: Vec<usize>,
}

/// The crate version as a NUL-terminated C string.
///
/// The returned pointer is static and must not be freed.
#[no_mangle]
pub extern "C" fn pdfmd_version() -> *const c_char {
    concat!(env!("CARGO_PKG_VERSION"), "\0").as_ptr() as *const c_char
}

/// Convert `len` bytes of PDF at `bytes` into Markdown.
///
/// `page_breaks` mirrors [`ConvertOptions::include_page_breaks`]. `image_dir`
/// is either null (images ignored) or a NUL-terminated UTF-8 path used as the
/// prefix of the `![](dir/file)` links (escaped when CommonMark requires it);
/// the images themselves come back in the result for the caller to write.
///
/// Never returns null. The result must be released with
/// [`pdfmd_result_free`].
///
/// # Safety
///
/// `bytes` must point to `len` readable bytes (or be null, which is reported
/// as an error), and `image_dir`, when non-null, must point to a
/// NUL-terminated string. Both only need to stay valid for this call.
#[no_mangle]
pub unsafe extern "C" fn pdfmd_convert(
    bytes: *const u8,
    len: usize,
    page_breaks: bool,
    image_dir: *const c_char,
) -> *mut PdfmdResult {
    pdfmd_convert_ex(bytes, len, page_breaks, image_dir, std::ptr::null())
}

/// Convert with an optional 1-based page selection.
///
/// `pages` is either null (every page) or a NUL-terminated UTF-8 spec in the
/// same form as [`ConvertOptions::pages`]: `3`, `3-5`, `7-`, or `1,3-5`.
/// Out-of-range pages are reported as an error on the result.
///
/// Never returns null. The result must be released with
/// [`pdfmd_result_free`].
///
/// # Safety
///
/// Same as [`pdfmd_convert`]. `pages`, when non-null, must point to a
/// NUL-terminated string that stays valid for this call.
#[no_mangle]
pub unsafe extern "C" fn pdfmd_convert_ex(
    bytes: *const u8,
    len: usize,
    page_breaks: bool,
    image_dir: *const c_char,
    pages: *const c_char,
) -> *mut PdfmdResult {
    if bytes.is_null() && len != 0 {
        return failure("null input pointer".to_string());
    }

    let dir = if image_dir.is_null() {
        None
    } else {
        match std::ffi::CStr::from_ptr(image_dir).to_str() {
            Ok(s) => Some(s),
            Err(_) => return failure("image_dir is not valid UTF-8".to_string()),
        }
    };

    let page_spec = if pages.is_null() {
        None
    } else {
        match std::ffi::CStr::from_ptr(pages).to_str() {
            Ok(s) => Some(s),
            Err(_) => return failure("pages is not valid UTF-8".to_string()),
        }
    };

    let input = if bytes.is_null() {
        &[][..]
    } else {
        std::slice::from_raw_parts(bytes, len)
    };
    let opts = ConvertOptions {
        include_page_breaks: page_breaks,
        image_dir: dir,
        pages: page_spec,
    };

    match convert_pdf_to_markdown(input, &opts) {
        Ok(result) => success(
            result.markdown,
            result.images,
            result.empty_pages,
            result.page_count,
        ),
        Err(e) => failure(e.to_string()),
    }
}

/// Release a result returned by [`pdfmd_convert`] or [`pdfmd_convert_ex`].
///
/// # Safety
///
/// `result` must be a pointer from [`pdfmd_convert`] or [`pdfmd_convert_ex`]
/// that has not already been freed. Null is accepted and ignored.
#[no_mangle]
pub unsafe extern "C" fn pdfmd_result_free(result: *mut PdfmdResult) {
    if result.is_null() {
        return;
    }
    let result = Box::from_raw(result);
    drop(Box::from_raw(result.owner as *mut Owned));
}

fn success(
    markdown: String,
    images: Vec<ExtractedImage>,
    empty_pages: Vec<usize>,
    page_count: usize,
) -> *mut PdfmdResult {
    // Box first: the pointers below have to name the final heap addresses.
    let mut owned = Box::new(Owned {
        text: markdown,
        images,
        views: Vec::new(),
        empty_pages,
    });
    owned.views = owned
        .images
        .iter()
        .map(|img| PdfmdImage {
            filename: img.filename.as_ptr(),
            filename_len: img.filename.len(),
            bytes: img.bytes.as_ptr(),
            bytes_len: img.bytes.len(),
        })
        .collect();

    // An empty `Vec` still yields a dangling non-null pointer; hand out null
    // instead so callers can branch on the pointer alone.
    let images = if owned.views.is_empty() {
        std::ptr::null()
    } else {
        owned.views.as_ptr()
    };
    // An empty `Vec` still yields a dangling non-null pointer.
    let (empty_pages, empty_page_count) = if owned.empty_pages.is_empty() {
        (std::ptr::null(), 0)
    } else {
        (owned.empty_pages.as_ptr(), owned.empty_pages.len())
    };
    let result = PdfmdResult {
        markdown: owned.text.as_ptr(),
        markdown_len: owned.text.len(),
        images,
        image_count: owned.views.len(),
        error: std::ptr::null(),
        error_len: 0,
        owner: Box::into_raw(owned) as *mut c_void,
        empty_pages,
        empty_page_count,
        page_count,
    };
    Box::into_raw(Box::new(result))
}

fn failure(message: String) -> *mut PdfmdResult {
    let owned = Box::new(Owned {
        text: message,
        images: Vec::new(),
        views: Vec::new(),
        empty_pages: Vec::new(),
    });
    let result = PdfmdResult {
        markdown: std::ptr::null(),
        markdown_len: 0,
        images: std::ptr::null(),
        image_count: 0,
        error: owned.text.as_ptr(),
        error_len: owned.text.len(),
        owner: Box::into_raw(owned) as *mut c_void,
        empty_pages: std::ptr::null(),
        empty_page_count: 0,
        page_count: 0,
    };
    Box::into_raw(Box::new(result))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::ErrorKind;
    use std::mem::{align_of, size_of, MaybeUninit};
    use std::path::Path;
    use std::process::Command;

    fn fixture() -> Vec<u8> {
        std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/sample.pdf"
        ))
        .expect("read fixture")
    }

    /// Read a result's markdown / error pair back into Rust for assertions.
    unsafe fn parts(result: *const PdfmdResult) -> (Option<String>, Option<String>) {
        let r = &*result;
        let read = |ptr: *const u8, len: usize| {
            (!ptr.is_null())
                .then(|| String::from_utf8(std::slice::from_raw_parts(ptr, len).to_vec()).unwrap())
        };
        (read(r.markdown, r.markdown_len), read(r.error, r.error_len))
    }

    #[test]
    fn version_is_the_crate_version() {
        let s = unsafe { std::ffi::CStr::from_ptr(pdfmd_version()) };
        assert_eq!(s.to_str().unwrap(), env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn convert_returns_markdown_and_no_error() {
        let bytes = fixture();
        unsafe {
            let result = pdfmd_convert(bytes.as_ptr(), bytes.len(), false, std::ptr::null());
            let (markdown, error) = parts(result);
            assert!(error.is_none());
            assert!(markdown.unwrap().ends_with('\n'));
            assert_eq!((*result).image_count, 0);
            assert_eq!((*result).empty_page_count, 0);
            assert!((*result).empty_pages.is_null());
            assert!((*result).page_count > 0);
            pdfmd_result_free(result);
        }
    }

    #[test]
    fn convert_reports_page_breaks_and_image_dir() {
        let bytes = fixture();
        let dir = std::ffi::CString::new("figs").unwrap();
        unsafe {
            let result = pdfmd_convert(bytes.as_ptr(), bytes.len(), true, dir.as_ptr());
            let (markdown, error) = parts(result);
            assert!(error.is_none());
            assert!(!markdown.unwrap().is_empty());
            // Every image view has to point at the owning result's buffers.
            let views = std::slice::from_raw_parts((*result).images, (*result).image_count);
            for view in views {
                assert!(!view.filename.is_null() && view.filename_len > 0);
                assert!(!view.bytes.is_null());
            }
            pdfmd_result_free(result);
        }
    }

    #[test]
    fn convert_escapes_image_dir_with_spaces() {
        let bytes = fixture();
        let dir = std::ffi::CString::new("my figures").unwrap();
        unsafe {
            let result = pdfmd_convert(bytes.as_ptr(), bytes.len(), false, dir.as_ptr());
            let (markdown, error) = parts(result);
            assert!(error.is_none());
            let markdown = markdown.unwrap();
            assert!(
                markdown.contains("![](<my figures/"),
                "markdown lacked an escaped image destination: {markdown}"
            );
            pdfmd_result_free(result);
        }
    }

    #[test]
    fn convert_surfaces_conversion_errors() {
        let bytes = b"not a pdf at all";
        unsafe {
            let result = pdfmd_convert(bytes.as_ptr(), bytes.len(), false, std::ptr::null());
            let (markdown, error) = parts(result);
            assert!(markdown.is_none());
            assert_eq!(error.unwrap(), crate::Error::NotPdf.to_string());
            assert_eq!((*result).empty_page_count, 0);
            assert!((*result).empty_pages.is_null());
            assert_eq!((*result).page_count, 0);
            pdfmd_result_free(result);
        }
    }

    #[test]
    fn convert_rejects_a_null_pointer_with_a_length() {
        unsafe {
            let result = pdfmd_convert(std::ptr::null(), 12, false, std::ptr::null());
            let (_, error) = parts(result);
            assert_eq!(error.unwrap(), "null input pointer");
            pdfmd_result_free(result);
        }
    }

    #[test]
    fn convert_treats_a_null_pointer_with_zero_length_as_empty_input() {
        unsafe {
            let result = pdfmd_convert(std::ptr::null(), 0, false, std::ptr::null());
            let (_, error) = parts(result);
            assert_eq!(error.unwrap(), crate::Error::NotPdf.to_string());
            pdfmd_result_free(result);
        }
    }

    #[test]
    fn convert_rejects_non_utf8_image_dir() {
        let bytes = fixture();
        let dir = std::ffi::CString::new(vec![0xff, 0xfe]).unwrap();
        unsafe {
            let result = pdfmd_convert(bytes.as_ptr(), bytes.len(), false, dir.as_ptr());
            let (_, error) = parts(result);
            assert_eq!(error.unwrap(), "image_dir is not valid UTF-8");
            pdfmd_result_free(result);
        }
    }

    #[test]
    fn result_free_ignores_null() {
        unsafe { pdfmd_result_free(std::ptr::null_mut()) };
    }

    #[test]
    fn convert_reports_pages_with_no_text() {
        let pdf = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
";
        let bytes = crate::pdf::test_pdf::build_xref_pdf(pdf);
        unsafe {
            let result = pdfmd_convert(bytes.as_ptr(), bytes.len(), false, std::ptr::null());
            let (markdown, error) = parts(result);
            assert!(error.is_none());
            assert!(markdown.unwrap().trim().is_empty());
            assert_eq!((*result).empty_page_count, 1);
            let pages = std::slice::from_raw_parts((*result).empty_pages, 1);
            assert_eq!(pages, &[1]);
            assert_eq!((*result).page_count, 1);
            pdfmd_result_free(result);
        }
    }

    #[test]
    fn convert_ex_selects_pages_and_keeps_the_legacy_entry_point() {
        let bytes = fixture();
        let pages = std::ffi::CString::new("1").unwrap();
        unsafe {
            let selected = pdfmd_convert_ex(
                bytes.as_ptr(),
                bytes.len(),
                false,
                std::ptr::null(),
                pages.as_ptr(),
            );
            let (markdown, error) = parts(selected);
            assert!(error.is_none());
            assert!(!markdown.unwrap().is_empty());
            assert!((*selected).page_count > 1);
            pdfmd_result_free(selected);

            let all = pdfmd_convert(bytes.as_ptr(), bytes.len(), false, std::ptr::null());
            assert!((*all).page_count > 1);
            pdfmd_result_free(all);
        }
    }

    #[test]
    fn convert_ex_reports_out_of_range_pages() {
        let bytes = fixture();
        let pages = std::ffi::CString::new("9999").unwrap();
        unsafe {
            let result = pdfmd_convert_ex(
                bytes.as_ptr(),
                bytes.len(),
                false,
                std::ptr::null(),
                pages.as_ptr(),
            );
            let (markdown, error) = parts(result);
            assert!(markdown.is_none());
            assert!(error.unwrap().contains("out of range"));
            pdfmd_result_free(result);
        }
    }

    #[test]
    fn convert_ex_rejects_non_utf8_pages() {
        let bytes = fixture();
        let pages = std::ffi::CString::new(vec![0xff, 0xfe]).unwrap();
        unsafe {
            let result = pdfmd_convert_ex(
                bytes.as_ptr(),
                bytes.len(),
                false,
                std::ptr::null(),
                pages.as_ptr(),
            );
            let (_, error) = parts(result);
            assert_eq!(error.unwrap(), "pages is not valid UTF-8");
            pdfmd_result_free(result);
        }
    }

    fn header_path() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("include/pdfmd.h")
    }

    fn header_text() -> String {
        let path = header_path();
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
    }

    fn strip_c_comments(src: &str) -> String {
        let bytes = src.as_bytes();
        let mut out = String::with_capacity(src.len());
        let mut i = 0;
        let mut in_string = false;
        while i < bytes.len() {
            if in_string {
                out.push(bytes[i] as char);
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    out.push(bytes[i + 1] as char);
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    in_string = false;
                }
                i += 1;
                continue;
            }
            if bytes[i] == b'"' {
                in_string = true;
                out.push('"');
                i += 1;
                continue;
            }
            if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = i.saturating_add(2).min(bytes.len());
                out.push(' ');
                continue;
            }
            out.push(bytes[i] as char);
            i += 1;
        }
        out
    }

    fn squeezed(src: &str) -> String {
        let mut out = String::new();
        for ch in src.chars() {
            if ch.is_ascii_whitespace() {
                if !out.ends_with(' ') {
                    out.push(' ');
                }
            } else {
                out.push(ch);
            }
        }
        out
    }

    fn normalize_c_type(ty: &str) -> String {
        let mut out = String::new();
        for ch in ty.chars() {
            if ch.is_ascii_whitespace() {
                if !out.is_empty() && !out.ends_with(' ') {
                    out.push(' ');
                }
            } else if ch == '*' {
                if !out.is_empty() && !out.ends_with(' ') {
                    out.push(' ');
                }
                out.push('*');
            } else {
                out.push(ch);
            }
        }
        out.trim().to_string()
    }

    fn split_c_decl(line: &str) -> (String, String) {
        let line = line.trim().trim_end_matches(';').trim();
        assert!(!line.is_empty(), "empty C declaration");
        let name_at = line
            .char_indices()
            .rev()
            .find(|(_, c)| !c.is_ascii_alphanumeric() && *c != '_')
            .map(|(i, c)| i + c.len_utf8())
            .unwrap_or(0);
        let name = line[name_at..].to_string();
        assert!(!name.is_empty(), "no field name in `{line}`");
        (name, normalize_c_type(&line[..name_at]))
    }

    fn typedef_struct_fields(src: &str, name: &str) -> Vec<(String, String)> {
        let needle = format!("typedef struct {name} {{");
        let start = src
            .find(&needle)
            .unwrap_or_else(|| panic!("include/pdfmd.h is missing `{needle}`"));
        let rest = &src[start + needle.len()..];
        let end_tag = format!("}} {name};");
        let body_end = rest
            .find(&end_tag)
            .unwrap_or_else(|| panic!("include/pdfmd.h is missing `{end_tag}`"));
        rest[..body_end]
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(split_c_decl)
            .collect()
    }

    /// Byte offset of `$field` in `$ty` without `offset_of!` (Rust 1.77+).
    macro_rules! field_offset {
        ($ty:ty, $field:ident) => {{
            let base = MaybeUninit::<$ty>::uninit();
            let ptr = base.as_ptr();
            let field = unsafe { std::ptr::addr_of!((*ptr).$field) };
            let delta = unsafe { field.cast::<u8>().offset_from(ptr.cast::<u8>()) };
            usize::try_from(delta).expect("field offset underflow")
        }};
    }

    fn image_fields() -> Vec<(&'static str, &'static str, usize)> {
        vec![
            (
                "filename",
                "const uint8_t *",
                field_offset!(PdfmdImage, filename),
            ),
            (
                "filename_len",
                "size_t",
                field_offset!(PdfmdImage, filename_len),
            ),
            ("bytes", "const uint8_t *", field_offset!(PdfmdImage, bytes)),
            ("bytes_len", "size_t", field_offset!(PdfmdImage, bytes_len)),
        ]
    }

    fn result_fields() -> Vec<(&'static str, &'static str, usize)> {
        vec![
            (
                "markdown",
                "const uint8_t *",
                field_offset!(PdfmdResult, markdown),
            ),
            (
                "markdown_len",
                "size_t",
                field_offset!(PdfmdResult, markdown_len),
            ),
            (
                "images",
                "const PdfmdImage *",
                field_offset!(PdfmdResult, images),
            ),
            (
                "image_count",
                "size_t",
                field_offset!(PdfmdResult, image_count),
            ),
            (
                "error",
                "const uint8_t *",
                field_offset!(PdfmdResult, error),
            ),
            ("error_len", "size_t", field_offset!(PdfmdResult, error_len)),
            ("owner", "void *", field_offset!(PdfmdResult, owner)),
            (
                "empty_pages",
                "const size_t *",
                field_offset!(PdfmdResult, empty_pages),
            ),
            (
                "empty_page_count",
                "size_t",
                field_offset!(PdfmdResult, empty_page_count),
            ),
            (
                "page_count",
                "size_t",
                field_offset!(PdfmdResult, page_count),
            ),
        ]
    }

    fn word() -> usize {
        size_of::<*const u8>()
    }

    fn assert_header_struct(name: &str, expected: &[(&str, &str, usize)]) {
        let fields = typedef_struct_fields(&strip_c_comments(&header_text()), name);
        assert_eq!(
            fields.len(),
            expected.len(),
            "{name}: header has {} fields, Rust ABI has {}",
            fields.len(),
            expected.len()
        );
        for (i, ((got_name, got_ty), (want_name, want_ty, offset))) in
            fields.iter().zip(expected).enumerate()
        {
            assert_eq!(
                got_name, want_name,
                "{name} field {i}: header `{got_name}`, Rust `{want_name}`"
            );
            assert_eq!(
                got_ty, want_ty,
                "{name}.{want_name}: header type `{got_ty}`, expected `{want_ty}`"
            );
            assert_eq!(
                *offset,
                i * word(),
                "{name}.{want_name}: Rust offset {offset}, expected {} (word-packed)",
                i * word()
            );
        }
    }

    #[test]
    fn c_header_matches_repr_c_layout() {
        let w = word();
        assert_eq!(size_of::<PdfmdImage>(), 4 * w);
        assert_eq!(align_of::<PdfmdImage>(), align_of::<*const u8>());
        assert_eq!(size_of::<PdfmdResult>(), 10 * w);
        assert_eq!(align_of::<PdfmdResult>(), align_of::<*const u8>());
        assert_header_struct("PdfmdImage", &image_fields());
        assert_header_struct("PdfmdResult", &result_fields());
    }

    #[test]
    fn c_header_declares_the_exported_functions() {
        let text = squeezed(&strip_c_comments(&header_text()));
        for proto in [
            "const char *pdfmd_version(void);",
            "PdfmdResult *pdfmd_convert( const uint8_t *bytes, size_t len, bool page_breaks, const char *image_dir );",
            "PdfmdResult *pdfmd_convert_ex( const uint8_t *bytes, size_t len, bool page_breaks, const char *image_dir, const char *pages );",
            "void pdfmd_result_free(PdfmdResult *result);",
        ] {
            let want = squeezed(proto);
            assert!(
                text.contains(&want),
                "include/pdfmd.h is missing `{want}`\n{text}"
            );
        }
    }

    fn cc_or_skip() -> Option<&'static str> {
        match Command::new("cc").arg("-v").output() {
            Ok(_) => Some("cc"),
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(e) => panic!("could not invoke cc: {e}"),
        }
    }

    fn push_layout_asserts(src: &mut String, ty: &str, size: usize, align: usize) {
        src.push_str(&format!(
            "_Static_assert(sizeof({ty}) == {size}, \"sizeof {ty}\");\n"
        ));
        src.push_str(&format!(
            "_Static_assert(_Alignof({ty}) == {align}, \"alignof {ty}\");\n"
        ));
    }

    #[test]
    fn c_header_static_asserts_match_rust_offsets() {
        let Some(cc) = cc_or_skip() else {
            return;
        };

        let mut src = String::from("#include \"pdfmd.h\"\n#include <stddef.h>\n\n");
        push_layout_asserts(
            &mut src,
            "PdfmdImage",
            size_of::<PdfmdImage>(),
            align_of::<PdfmdImage>(),
        );
        for (name, _, offset) in image_fields() {
            src.push_str(&format!(
                "_Static_assert(offsetof(PdfmdImage, {name}) == {offset}, \"{name}\");\n"
            ));
        }
        push_layout_asserts(
            &mut src,
            "PdfmdResult",
            size_of::<PdfmdResult>(),
            align_of::<PdfmdResult>(),
        );
        for (name, _, offset) in result_fields() {
            src.push_str(&format!(
                "_Static_assert(offsetof(PdfmdResult, {name}) == {offset}, \"{name}\");\n"
            ));
        }
        src.push_str("int pdfmd_abi_layout_ok(void) { return 0; }\n");

        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/pdfmd-c-abi");
        std::fs::create_dir_all(&dir).unwrap();
        let c_path = dir.join("abi_layout.c");
        let o_path = dir.join("abi_layout.o");
        std::fs::write(&c_path, src).unwrap();

        let include = header_path().parent().expect("include dir").to_owned();
        let output = Command::new(cc)
            .args(["-std=c11", "-Wall", "-Wextra", "-Werror", "-c"])
            .arg("-I")
            .arg(&include)
            .arg(&c_path)
            .arg("-o")
            .arg(&o_path)
            .output()
            .unwrap_or_else(|e| panic!("run {cc}: {e}"));
        assert!(
            output.status.success(),
            "{cc} failed to compile the C ABI layout check:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
