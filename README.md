# pdfmd

[![CI](https://github.com/colesmcintosh/pdfmd/actions/workflows/ci.yml/badge.svg)](https://github.com/colesmcintosh/pdfmd/actions/workflows/ci.yml)
[![crates.io](https://img.shields.io/crates/v/pdfmd)](https://crates.io/crates/pdfmd)
[![docs.rs](https://docs.rs/pdfmd/badge.svg)](https://docs.rs/pdfmd)
[![Coverage](https://img.shields.io/badge/coverage-99%25-brightgreen)](#testing--quality)
[![Dependencies](https://img.shields.io/badge/dependencies-0-brightgreen)](Cargo.toml)
[![Rust](https://img.shields.io/badge/rust-1.70%2B-blue)](https://www.rust-lang.org)
[![License](https://img.shields.io/badge/license-MIT-blue)](LICENSE)
[![Site](https://img.shields.io/badge/site-github.io-blue)](https://colesmcintosh.github.io/pdfmd/)

A fast, **zero-dependency** PDF → Markdown converter written in Rust.

`pdfmd` owns the entire stack from PDF bytes to Markdown — xref and object-stream reader, zlib/DEFLATE decoder, fonts and `ToUnicode` CMaps, content-stream interpreter, layout heuristics, and CLI parser — with an empty `[dependencies]` table. It extracts an existing text layer, including invisible OCR text (`Tr 3` from tools such as ocrmypdf or Acrobat). It does not OCR: a scanned or image-only page with no text layer produces no text. See [`VISION.md`](VISION.md) for the design principles and [colesmcintosh.github.io/pdfmd](https://colesmcintosh.github.io/pdfmd/) for an overview.

## Install

From source, with Rust 1.70 or newer:

```sh
cargo install pdfmd          # crates.io
cargo install --path .       # from a checkout
```

### Prebuilt binary

Tagged releases also attach CLI binaries and `SHA256SUMS`. The binaries are **unsigned**; the checksum only shows that the archive matches the GitHub release. Linux archives are static musl (`x86_64` and `aarch64`). macOS archives target 11 or newer (`x86_64` and `arm64`). The Windows archive is `x86_64` MSVC with the CRT linked statically.

```sh
# Replace VERSION and ARCHIVE. The tag is v plus the version.
VERSION=0.6.0
ARCHIVE=pdfmd-x86_64-unknown-linux-musl.tar.gz
BASE="https://github.com/colesmcintosh/pdfmd/releases/download/v${VERSION}"
curl -fsSL -o "$ARCHIVE" "${BASE}/${ARCHIVE}"
curl -fsSL -o SHA256SUMS "${BASE}/SHA256SUMS"
grep " ${ARCHIVE}\$" SHA256SUMS | sha256sum -c -
tar -xzf "$ARCHIVE"
```

Other archives: `pdfmd-aarch64-unknown-linux-musl.tar.gz`, `pdfmd-x86_64-apple-darwin.tar.gz`, `pdfmd-aarch64-apple-darwin.tar.gz`, and `pdfmd-x86_64-pc-windows-msvc.zip` (unzip that one). On macOS, check the same `SHA256SUMS` line with `shasum -a 256 -c -`. On Windows, compare `Get-FileHash -Algorithm SHA256` with that line.

## CLI

```sh
pdfmd input.pdf                             # markdown to stdout
pdfmd input.pdf -o out.md                   # write to file
pdfmd input.pdf --page-breaks               # insert `---` between pages
pdfmd input.pdf --pages 1,3-5               # convert only these 1-based pages
pdfmd -- -report.pdf                       # convert a filename starting with a dash
pdfmd input.pdf --extract-images figs -o out.md
cat input.pdf | pdfmd -                     # read from stdin
pdfmd https://example.com/x.pdf             # fetched via `curl` on PATH
```

### URL input

`http://` and `https://` inputs are fetched before conversion. Other schemes, including `file://` and `ftp://`, are treated as paths, not downloads. The Rust CLI shells out to `curl` on `PATH` with `--fail --location`, a 120-second `--max-time`, at most 10 redirects, and `--proto` / `--proto-redir` limited to `http,https` so a `Location` header cannot jump to `file://` or another scheme curl supports. Downloads are capped at 2 GiB (`--max-filesize`): hundred-megabyte documents are in scope, born-digital PDFs sit well under 2 GiB, and the CLI already holds the whole file in memory. `curl` only applies that cap when the server sends `Content-Length`.

The Python CLI (`python -m pdfmd`) uses `urllib` instead of `curl`, with the same scheme, redirect, timeout, and size limits. It also refuses `file://` / `ftp://` redirects and does not install urllib's file or FTP handlers.

Image extraction passes through JPEG (`DCTDecode`) and JPEG 2000 (`JPXDecode`) verbatim, and encodes other supported rasters to PNG with the in-crate encoder. That includes DeviceGray, DeviceRGB, and DeviceCMYK at 1, 2, 4, 8, or 16 bits per component (16-bit samples are downsampled to 8), `/Indexed` images with a Gray/RGB/CMYK base (written as palette PNGs), `/ImageMask` 1-bit stencils as grayscale, and `/ICCBased` spaces whose `/N` is 1, 3, or 4. Soft masks and full ICC profiles are skipped. Extraction follows nested Form XObjects and deduplicates shared images by object ID. Markdown image links use `![alt](DIR/img-NNN.ext)`, or `![alt](<DIR/img-NNN.ext>)` when the path needs a CommonMark angle-bracket destination. `alt` is the tagged-PDF `/Figure` `/Alt` string (or `/Alt` on the marked-content property list), escaped for CommonMark brackets and newlines, and empty when that string is missing.

`--pages` takes a 1-based inclusive selection: a single page (`3`), a closed range (`3-5`), an open-ended range (`7-`), or a comma list (`1,3-5`). Pages outside the document are an error. Unselected pages are skipped before extraction. `empty_pages` still uses original document page numbers. Images from the selected pages are numbered from `img-001`.

### Exit status and errors

`pdfmd` exits with status 0 on success, including `--help` and `--version`. Pages without a text layer are omitted from the Markdown and listed in a warning on stderr. This warning also leaves the exit status at 0.

A failure exits with status 1 and writes the diagnostic to stderr, so `pdfmd in.pdf > out.md` keeps error messages out of the Markdown. Check the exit status before using the redirected file.

| Failure | When it happens |
| --- | --- |
| Arguments | An option is unknown, a required value or input is missing, or an extra input is given. |
| Input file | The file is missing or cannot be read. |
| PDF parsing | The input is not a PDF. |
| Page selection | `--pages` is malformed, names page 0, or names a page outside the document. |
| Output path | The Markdown file or extracted images cannot be written to the requested `--output` path or `--extract-images` directory. |
| Output pipe | Writing to stdout fails because the reader closed the pipe. |
| URL input | `curl` cannot be found on `PATH`, the fetch fails, a redirect leaves http(s), too many redirects, or the download exceeds 2 GiB. |

## Library

### Rust

```rust
use pdfmd::{convert_pdf_to_markdown, ConvertOptions};

let result = convert_pdf_to_markdown(&pdf_bytes, &ConvertOptions::default())?;
print!("{}", result.markdown); // result.images is populated when image_dir is set
// result.empty_pages lists 1-based pages that yielded no text
// result.page_count is the document total, including pages skipped by `pages`
// ConvertOptions { pages: Some("1,3-5"), ..ConvertOptions::default() }
```

The [docs.rs](https://docs.rs/pdfmd) pages for those types include runnable examples.

### Python

The bindings require Python 3.11 or later. Building the package needs setuptools 84.1.0 or newer. The installed package ships `py.typed` and inline annotations for `convert`, `convert_file`, `convert_many`, `ConvertResult`, `Image`, and `PdfError`.

The crate builds a `cdylib` (`src/ffi.rs`) bound from `python/` via `ctypes` — no PyO3, no maturin, and no runtime packages. The PyPI name `pdfmd` belongs to an unrelated project, so install from a checkout:

```sh
pip install ./python
```

```python
import pdfmd

result = pdfmd.convert_file("paper.pdf", page_breaks=True, image_dir="figs", pages="1,3-5")
print(result.markdown)
print(result.empty_pages)  # 1-based pages with no text layer
print(result.page_count)   # document total, including skipped pages
result.write_images("figs")

# Batch conversion across a thread pool (returns results in input order)
batch = pdfmd.convert_many(["a.pdf", "b.pdf", raw_bytes], workers=8)
```

An installed wheel also exposes the `pdfmd` CLI (or `python -m pdfmd` from a checkout) with the same flags as the Rust binary, using `urllib` for URL inputs (http/https only; see [URL input](#url-input)). Set `PDFMD_LIBRARY` to point at an explicit shared library. That Python CLI uses argparse, so a usage error exits with status 2; conversion and I/O failures still exit 1.

### C ABI

```c
PdfmdResult *r = pdfmd_convert(bytes, len, 0, NULL);
if (r->error) fwrite(r->error, 1, r->error_len, stderr);
else          fwrite(r->markdown, 1, r->markdown_len, stdout);
pdfmd_result_free(r);

/* Page selection: NULL converts every page. pdfmd_convert stays available. */
PdfmdResult *sel = pdfmd_convert_ex(bytes, len, false, NULL, "1,3-5");
pdfmd_result_free(sel);
```

All buffers are `(pointer, length)` pairs with no implied NUL; free every result once with `pdfmd_result_free`. `empty_pages` / `empty_page_count` is the same kind of pair: 1-based page numbers that yielded no text, or a null pointer when the count is 0. `page_count` is the document total, including pages skipped by a selection.

## Markdown reconstruction

`pdfmd` walks positioned spans measured from real font glyph widths (`/Widths`, `/W`):

- **Columns & bands:** reads multi-column pages left-to-right, top-to-bottom, keeping full-width titles, captions, and tables whole in place while separating side-by-side column tables.
- **Tables:** emits GFM tables from connected ruled grids and aligned borderless/booktabs columns — handling narrow numeric columns, empty cells, centered `\multirow` labels, staggered headers, and `\rowcolor` shaded bands while filtering underlines, callouts, and justified prose.
- **Table of contents:** born-digital TOC pages that use dot leaders (`1 Introduction ........ 3`), right-aligned page numbers, nested indentation, or wrapped titles emit one entry per line with the leaders collapsed. Borderless-table detection does not treat those rows as a GFM table.
- **Headings:** recovers hierarchy from tagged-PDF roles (`/H`, `/H1`–`/H6`, producer names such as `/Heading 1`, and `/RoleMap` aliases), font size, bold (including wrapped multi-line headings), numbered sections (`3.1`, `A.1`), and named sections (`Abstract`, `Introduction`). Untagged PDFs still use the visual heuristics alone.
- **Text & margins:** reconstructs nested bullet and ordered lists from starter indent (and tagged-PDF `/L` `/LI` roles when present), including wrapped multi-line items and mixed list types, plus bold/italic emphasis, monospace fenced code blocks, hyphenated word breaks, compound hyphens and URLs that wrap across lines, repeating header/footer stripping, and rotated margin stamps.
- **Rotated pages:** honours inheritable `/Rotate` (including values that are not a multiple of 90) and rotated text matrices so line grouping follows the displayed reading order on landscape pages.
- **Escaping:** extracted text is escaped only where CommonMark/GFM would otherwise treat it as syntax (`\<tag>`, `\*stars\*`, `\+ item`, `\|` in tables). Intentional markup — headings, lists, emphasis, fenced code, and `<sup>` / `<sub>` — is left intact.
- **Links:** `/Link` annotations with a `/URI` action become `[text](uri)` when painted text falls inside the annotation `/Rect`. Only `http`, `https`, and `mailto` destinations are emitted; other schemes stay plain text. Wrapped multi-line runs of the same URI merge into one link. Internal `/GoTo` and `/Dest` links are omitted: Markdown has no PDF named-destination target.

## Performance

End-to-end CLI benchmark on a 1.05 MB, 17-page arXiv paper (Apple Silicon, release build, `hyperfine --warmup 5 --runs 20 -N`):

| metric | value |
| --- | --- |
| mean (min) | 4.4 ms ± 0.3 ms (3.8 ms min) |
| in-process (`profile`, 100 iters) | ~2.8 ms/iter (~6,100 pages/sec) |
| throughput (CLI) | ~240 MB/s (~3,900 pages/sec) |
| release binary | ~700 KB |

Pages and multi-page Markdown formatting fan out on `std::thread::scope`, fonts are parsed once and cached document-wide, and both the DEFLATE decoder and content-stream tokenizer borrow operands straight from the input bytes.

### Corpus benchmark & text fidelity

Across 10 public PDFs (1,120 pages, 19.6 MB spanning arXiv papers, W3C CSS 2.1, RFC 9110, NIST specs, NASA handbook, IRS W-9, US Constitution), on the Apple Silicon machine from the benchmark above. Those files are not in this repository; the figures are that local run.

- **Batch CLI wall time:** `158.8 ms ± 12.1 ms` for all 10 documents (`hyperfine --warmup 3 --runs 20`).
- **Text fidelity vs. Poppler `pdftotext -layout`:** `0.976` mean Token F1 and `0.923` mean reading-order NID, with `0` invalid/replacement characters and `0` unconverted Unicode bullets.

### Reproducing a comparison

Text fidelity against another extractor is measured with the `quality` harness. Poppler `pdftotext` is the reference when it is on `PATH`. It is not a CI dependency. A `.txt` reference (what `pdftotext` writes) scores NID and Token F1. A `.md` reference also scores tables, headings, lists, and code.

```sh
mkdir -p /tmp/pdfmd-cmp/pdfs /tmp/pdfmd-cmp/ref
cp tests/fixtures/sample.pdf /tmp/pdfmd-cmp/pdfs/
pdftotext -layout /tmp/pdfmd-cmp/pdfs/sample.pdf /tmp/pdfmd-cmp/ref/sample.txt
cargo run --release --bin quality --features dev-harness -- \
  eval /tmp/pdfmd-cmp/pdfs /tmp/pdfmd-cmp/ref
```

Wall time on the same file, when `hyperfine` is installed:

```sh
hyperfine --warmup 5 --runs 20 -N \
  'pdfmd tests/fixtures/sample.pdf' \
  'pdftotext -layout tests/fixtures/sample.pdf -'
```

`quality` reports fidelity. Measure speed with `hyperfine` against a named tool and a file you have.

## Testing & quality

866 Rust tests (700 library unit + 33 CLI + 39 integration + 65 end-to-end quality + 5 scorer unit tests + 17 workflow policy tests + 7 doctests) plus 63 Python binding tests, at **98.3% line coverage** (`cargo llvm-cov --all-targets --summary-only --ignore-filename-regex 'src/bin/'`). Three additional quality tests are `#[ignore]`d known gaps on the fixtures in [`tests/fixtures/`](tests/fixtures/README.md).

```sh
cargo test --all-targets --all-features
cargo test --doc --all-features
RUSTDOCFLAGS="-D warnings" cargo doc --all-features --no-deps
cargo test --test quality
cargo build --release --lib && python -m unittest discover -s python/tests
```

Dev-only harnesses live in `src/bin/` behind `--features dev-harness` (excluded from `cargo install`):

```sh
cargo run --release --bin profile --features dev-harness -- tests/fixtures/sample.pdf 100
cargo run --release --bin quality --features dev-harness -- audit tests/fixtures/sample.pdf
cargo run --release --bin quality --features dev-harness -- eval <pdfs-dir> <ref-dir> --min-teds 0.90 --min-nid 0.95
```

`quality` computes NID (reading order), Token F1, TEDS / TEDS-Struct and Cell F1 for GFM tables, MHS for headings, List/Code F1, and structural hygiene audits without external dependencies.

## Architecture

- `src/pdf/` — xref tables/streams, object & object-stream parser, DEFLATE/zlib & stream filters, damaged-file xref repair
- `src/extract/` — encodings, glyph tables, `ToUnicode` and encoding CMaps, predefined Unicode CJK CMaps, TrueType/CFF font-program maps, font cache, streaming content-stream & Form XObject interpreter, image extraction & PNG encoder, tagged-PDF structure tree
- `src/heuristics/` — column banding, ruled & borderless GFM tables, TOC leader collapse, headings, lists, emphasis, running-margin stripping
- `src/lib.rs`, `src/cli.rs`, `src/ffi.rs`, `src/util.rs` — public Rust API, CLI, C ABI (`cdylib`), `std::thread::scope` worker pool

## Limitations

- Smaller runs clearly raised or lowered next to body text are rendered as inline HTML, e.g. `10<sup>20</sup>` and `H<sub>2</sub>O`. Same-size or ambiguous shifts may still be flattened.
- pdfmd does not OCR. A scanned or image-only page with no text layer adds nothing to the Markdown, and the CLI prints those page numbers on stderr. An existing invisible text layer (`Tr 3`, for example from ocrmypdf or Acrobat) is extracted like visible text.
- Targets academic and prose documents; forms, invoices, spanned cells, nested tables, and complex math stay best-effort reflow.
- Simple fonts without a `ToUnicode` CMap, standard encoding, or `/Differences` array drop glyphs. Composite (Type 0) fonts without ToUnicode recover text from an embedded `/Encoding` CMap plus the descendant font program (TrueType `cmap`, or CFF charset glyph names). Identity-H/V with `/CIDSystemInfo` Ordering `UCS` / `UCS2` / `UCS4` treats the CID as Unicode. Predefined Unicode CJK CMaps (`UniGB-UCS2-H`, `UniJIS-UTF16-H`, and the other `Uni*-UCS2/UTF8/UTF16/UTF32-H/V` names) decode character codes directly as Unicode. Non-Unicode predefined CMaps such as `GBK-EUC-H`, `90ms-RKSJ-H`, and `ETen-B5-H` need large code-to-CID tables that are not bundled; those fonts still need ToUnicode. Collections such as Adobe-Japan1 are not loaded.
- Encrypted PDFs (`PdfError::Encrypted`) and `LZWDecode` streams are unsupported by design. Damaged PDFs (broken xrefs, truncated trailers, hybrid `/XRefStm` files, truncated DEFLATE) are repaired best-effort. Malformed input returns `PdfError`.
- URI links come from `/Link` annotations. Internal `/GoTo` / `/Dest` jumps, other annotation subtypes, and a general annotation toolkit are out of scope.

## Contributing & License

For a first PR, start with the [first-contribution guide](CONTRIBUTING.md#first-contribution).
Full project rules and release steps are in [`AGENTS.md`](AGENTS.md) and
[`CONTRIBUTING.md`](CONTRIBUTING.md). Security reports use [GitHub private vulnerability reporting](SECURITY.md).
Licensed under [MIT](LICENSE).
