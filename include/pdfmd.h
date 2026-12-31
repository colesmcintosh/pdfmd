/* Hand-written C ABI for pdfmd. Must match src/ffi.rs field-for-field. */

#ifndef PDFMD_H
#define PDFMD_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/*
 * One extracted image: a borrowed view into the owning PdfmdResult.
 * filename and bytes are not NUL-terminated; use the matching *_len.
 * Do not free these pointers. Call pdfmd_result_free on the result.
 */
typedef struct PdfmdImage {
    const uint8_t *filename; /* img-NNN.ext, UTF-8 */
    size_t filename_len;
    const uint8_t *bytes; /* encoded file bytes */
    size_t bytes_len;
} PdfmdImage;

/*
 * Outcome of one conversion. Exactly one of markdown and error is non-NULL.
 * images is non-NULL only when image_count > 0. empty_pages is non-NULL only
 * when empty_page_count > 0. owner is an opaque handle: do not dereference
 * it; pass the whole result to pdfmd_result_free.
 *
 * Every buffer is a (pointer, length) pair with no implied NUL, because
 * extracted text may contain any byte. empty_pages and page_count were
 * appended so earlier field offsets stay valid for callers built against
 * an older layout. page_count is 0 on failure.
 *
 * Free every non-NULL result exactly once with pdfmd_result_free.
 */
typedef struct PdfmdResult {
    const uint8_t *markdown; /* UTF-8 Markdown; NULL when error is set */
    size_t markdown_len;
    const PdfmdImage *images;
    size_t image_count;
    const uint8_t *error; /* UTF-8 message; NULL on success */
    size_t error_len;
    void *owner; /* opaque; do not dereference */
    const size_t *empty_pages; /* 1-based page numbers with no text */
    size_t empty_page_count;
    size_t page_count; /* document total, including skipped pages */
} PdfmdResult;

/* Crate version as a static NUL-terminated string. Do not free. */
const char *pdfmd_version(void);

/*
 * Convert `len` bytes of PDF at `bytes` into Markdown.
 *
 * page_breaks inserts a page marker between pages. image_dir is either NULL
 * (images ignored) or a NUL-terminated UTF-8 path used as the prefix of
 * `![](dir/file)` links; the images themselves come back in the result for
 * the caller to write. Never returns NULL. Release with pdfmd_result_free.
 *
 * bytes must point to `len` readable bytes, or be NULL (reported as an
 * error). image_dir, when non-NULL, must stay valid for this call.
 */
PdfmdResult *pdfmd_convert(
    const uint8_t *bytes,
    size_t len,
    bool page_breaks,
    const char *image_dir
);

/*
 * Convert with an optional 1-based page selection.
 *
 * pages is either NULL (every page) or a NUL-terminated UTF-8 spec: `3`,
 * `3-5`, `7-`, or `1,3-5`. Out-of-range pages are reported on the result.
 * Never returns NULL. Release with pdfmd_result_free.
 *
 * Same pointer rules as pdfmd_convert. pdfmd_convert stays for callers
 * built against the older signature.
 */
PdfmdResult *pdfmd_convert_ex(
    const uint8_t *bytes,
    size_t len,
    bool page_breaks,
    const char *image_dir,
    const char *pages
);

/*
 * Release a result from pdfmd_convert or pdfmd_convert_ex. NULL is ignored.
 * Do not use the result after this call.
 */
void pdfmd_result_free(PdfmdResult *result);

#ifdef __cplusplus
}
#endif

#endif /* PDFMD_H */
