//! A C ABI over [`crate::convert_pdf_to_markdown`], for callers outside Rust.
//!
//! The Python package in `python/` binds this with `ctypes`; anything that
//! can call C can use it too. Keeping the boundary at plain pointers and
//! lengths is what lets the crate ship bindings without taking on a
//! binding-generator dependency.
//!
//! Every buffer handed out is `(pointer, length)` — no NUL terminator is
//! implied, because extracted text may legitimately contain any byte.
//! [`pdfmd_convert`] always returns a non-null [`PdfmdResult`] that the
//! caller must hand back to [`pdfmd_result_free`] exactly once.
//! [`pdfmd_convert_ex`] is the same conversion with a page selection;
//! `pdfmd_convert` stays for callers built against the older signature.
//!
//! ```c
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
/// prefix of the `![alt](dir/file)` links (escaped when CommonMark requires it);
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
}
