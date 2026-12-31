/* Convert a PDF through the pdfmd cdylib using include/pdfmd.h.
 *
 *   cargo build --release --lib
 *   cc -std=c11 -Wall -Wextra -Werror -I include tests/c/smoke.c \
 *      -L target/release -lpdfmd -Wl,-rpath,"$PWD/target/release" \
 *      -o /tmp/pdfmd-smoke
 *   /tmp/pdfmd-smoke tests/fixtures/sample.pdf
 *
 * Layout asserts keep this file in lockstep with src/ffi.rs: every field
 * is a pointer-sized word, matching #[repr(C)] on LP64 / LLP64 / ILP32.
 */

#include "pdfmd.h"

#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>

_Static_assert(sizeof(void *) == sizeof(size_t), "size_t matches a pointer");
_Static_assert(sizeof(PdfmdImage) == 4 * sizeof(void *), "PdfmdImage words");
_Static_assert(offsetof(PdfmdImage, filename) == 0 * sizeof(void *), "filename");
_Static_assert(
    offsetof(PdfmdImage, filename_len) == 1 * sizeof(void *),
    "filename_len"
);
_Static_assert(offsetof(PdfmdImage, bytes) == 2 * sizeof(void *), "bytes");
_Static_assert(
    offsetof(PdfmdImage, bytes_len) == 3 * sizeof(void *),
    "bytes_len"
);
_Static_assert(sizeof(PdfmdResult) == 10 * sizeof(void *), "PdfmdResult words");
_Static_assert(
    offsetof(PdfmdResult, markdown) == 0 * sizeof(void *),
    "markdown"
);
_Static_assert(
    offsetof(PdfmdResult, markdown_len) == 1 * sizeof(void *),
    "markdown_len"
);
_Static_assert(offsetof(PdfmdResult, images) == 2 * sizeof(void *), "images");
_Static_assert(
    offsetof(PdfmdResult, image_count) == 3 * sizeof(void *),
    "image_count"
);
_Static_assert(offsetof(PdfmdResult, error) == 4 * sizeof(void *), "error");
_Static_assert(
    offsetof(PdfmdResult, error_len) == 5 * sizeof(void *),
    "error_len"
);
_Static_assert(offsetof(PdfmdResult, owner) == 6 * sizeof(void *), "owner");
_Static_assert(
    offsetof(PdfmdResult, empty_pages) == 7 * sizeof(void *),
    "empty_pages"
);
_Static_assert(
    offsetof(PdfmdResult, empty_page_count) == 8 * sizeof(void *),
    "empty_page_count"
);
_Static_assert(
    offsetof(PdfmdResult, page_count) == 9 * sizeof(void *),
    "page_count"
);

static uint8_t *read_all(const char *path, size_t *out_len) {
    FILE *file = fopen(path, "rb");
    if (file == NULL) {
        perror(path);
        return NULL;
    }
    if (fseek(file, 0, SEEK_END) != 0) {
        perror("fseek");
        fclose(file);
        return NULL;
    }
    long n = ftell(file);
    if (n < 0) {
        perror("ftell");
        fclose(file);
        return NULL;
    }
    if (fseek(file, 0, SEEK_SET) != 0) {
        perror("fseek");
        fclose(file);
        return NULL;
    }
    size_t len = (size_t)n;
    uint8_t *buf = (uint8_t *)malloc(len == 0 ? 1 : len);
    if (buf == NULL) {
        fprintf(stderr, "out of memory\n");
        fclose(file);
        return NULL;
    }
    if (len > 0 && fread(buf, 1, len, file) != len) {
        fprintf(stderr, "short read: %s\n", path);
        free(buf);
        fclose(file);
        return NULL;
    }
    fclose(file);
    *out_len = len;
    return buf;
}

static int fail_result(const char *what, PdfmdResult *result, uint8_t *bytes) {
    fprintf(stderr, "%s\n", what);
    if (result != NULL && result->error != NULL) {
        fwrite(result->error, 1, result->error_len, stderr);
        fputc('\n', stderr);
    }
    pdfmd_result_free(result);
    free(bytes);
    return 1;
}

int main(int argc, char **argv) {
    if (argc != 2) {
        fprintf(stderr, "usage: %s FILE.pdf\n", argv[0]);
        return 2;
    }

    const char *version = pdfmd_version();
    if (version == NULL || version[0] == '\0') {
        fprintf(stderr, "pdfmd_version returned empty\n");
        return 1;
    }

    size_t len = 0;
    uint8_t *bytes = read_all(argv[1], &len);
    if (bytes == NULL) {
        return 1;
    }

    PdfmdResult *result = pdfmd_convert(bytes, len, false, NULL);
    if (result == NULL) {
        return fail_result("pdfmd_convert returned NULL", NULL, bytes);
    }
    if (result->error != NULL) {
        return fail_result("conversion failed", result, bytes);
    }
    if (result->markdown == NULL || result->markdown_len == 0) {
        return fail_result("empty markdown", result, bytes);
    }
    if (result->page_count == 0) {
        return fail_result("page_count is 0", result, bytes);
    }
    fwrite(result->markdown, 1, result->markdown_len, stdout);
    size_t page_count = result->page_count;
    pdfmd_result_free(result);

    PdfmdResult *selected = pdfmd_convert_ex(bytes, len, false, NULL, "1");
    if (selected == NULL) {
        return fail_result("pdfmd_convert_ex returned NULL", NULL, bytes);
    }
    if (selected->error != NULL) {
        return fail_result("page selection failed", selected, bytes);
    }
    if (selected->page_count != page_count) {
        fprintf(
            stderr,
            "page_count changed under selection: %zu vs %zu\n",
            selected->page_count,
            page_count
        );
        pdfmd_result_free(selected);
        free(bytes);
        return 1;
    }
    pdfmd_result_free(selected);
    pdfmd_result_free(NULL);
    free(bytes);
    return 0;
}
