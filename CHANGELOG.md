# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

Releases before 0.5.0 are the `v*` git tags. This file starts at 0.5.0,
covering changes since `v0.4.1`.

## [Unreleased]

### Added

- `/Link` annotations with a `/URI` action are emitted as Markdown links. Painted text whose box falls inside the annotation `/Rect` becomes `[text](uri)`, including wrapped multi-line runs of the same URI. Only `http`, `https`, and `mailto` destinations are kept; other or missing schemes stay plain text. Destinations use the CommonMark `<...>` escaping from image links. Internal `/GoTo` and `/Dest` links are skipped.
- Tagged PDFs use `/StructTreeRoot` heading roles (`/H`, `/H1`–`/H6`, and producer names such as `/Heading 1`) when marked content is linked by `/MCID`. `/RoleMap` remaps custom structure types onto those heading roles. Untagged PDFs keep the existing font-size, bold, numbered, and named-section heuristics.
- The Python package is typed for downstream checkers. `ConvertResult` and `Image` declare their attributes, the wheel is marked `Typing :: Typed`, and tests assert `py.typed` is installed. When a type checker is already present, a small usage example covering `convert`, `convert_file`, `convert_many`, `ConvertResult`, `Image`, and `PdfError` is type-checked.
- The public Rust API is documented for docs.rs: runnable examples on `ConvertOptions`, `convert_pdf_to_markdown`, `ConvertResult`, `ExtractedImage`, `Error`, and `PdfError`. `PdfError` is re-exported so its variants appear on the `Error` page. `#![warn(missing_docs)]` covers every public item, and CI builds `cargo doc --all-features --no-deps` with warnings denied.
- Page-range conversion. `ConvertOptions.pages` accepts a 1-based inclusive selection: a single page (`3`), a closed range (`3-5`), an open-ended range (`7-`), and comma lists (`1,3-5`). Unselected pages are skipped before font parsing and content-stream extraction. Out-of-range pages, page `0`, inverted ranges, and malformed tokens return `PdfError` (`pages: …`). `empty_pages` keeps original document page numbers. Images extracted from a selection are numbered from `img-001` among the pages that were converted. `ConvertResult.page_count` is the document total, including skipped pages.
- The Rust CLI and `python -m pdfmd` take `--pages SPEC`. The C ABI adds `pdfmd_convert_ex(..., pages)` so `pdfmd_convert` stays binary-compatible, and appends `page_count` to `PdfmdResult`. Python `convert(..., pages=...)`, `convert_file`, and `convert_many` pass the same selection through.
- Composite (Type 0 / CID) fonts without a usable ToUnicode map recover text from an embedded `/Encoding` CMap, the descendant font program (TrueType `cmap` or CFF charset names), and `/CIDSystemInfo` UCS orderings.
- Type 0 fonts whose `/Encoding` is a predefined Unicode CJK CMap (`UniGB-UCS2-H/V`, `UniGB-UTF16-H/V`, `UniJIS-UCS2-H/V`, `UniJIS-UTF16-H`, `UniCNS-*`, `UniKS-*`, and the matching UTF-8 / UTF-32 names) decode character codes as UCS-2, UTF-16BE, UTF-32BE, or UTF-8 when `/ToUnicode` is missing. Non-Unicode predefined CMaps such as `GBK-EUC-H` still need those tables and remain unsupported.

### Fixed

- Damaged cross-reference data no longer drops objects or panics. Off-by-N offsets are repaired only at token-boundary headers, and a dangling in-use entry is filled from one object scan without replacing the xref document or its trailer. Hybrid-reference files overlay `/XRefStm` onto free entries from the same section, including generation 65535, and keep the classic table if the companion stream cannot be read. A wrong `startxref`, truncated trailer, or broken `/Prev` chain still falls back to a full scan. A `startxref` that does not fit in memory returns `PdfError`.
- Page `/Rotate` (90/180/270, inherited from the Pages tree, and non-multiples of 90 snapped to the nearest quadrant) and rotated text matrices are applied before line grouping, so landscape and rotated pages emit Markdown in reading order. Sideways margin stamps on an otherwise upright page stay out of the flow.
- Nested bullet lists whose markers sit in a hanging indent are reconstructed as nested Markdown lists. Borderless-table detection no longer treats those aligned marker/text columns as a GFM table. Nested numbered lists were already indented; genuine two-column borderless tables are unchanged.
- Wrapped lines now rejoin compounds, dates, and URLs without inserting a space after a line-end hyphen (`Density-Based`, `2025-10-20`) and without dropping a real compound hyphen when the same `foo-bar` form appears unwrapped elsewhere in the document (`inference-time`, `min-centroid`). Soft hyphenation (`hyphen-` / `ation` → `hyphenation`) is unchanged. URLs that wrap mid-token are concatenated with no space.
- Image links now emit a valid CommonMark destination when `--extract-images` / `image_dir` contains spaces or other characters that cannot appear in a bare destination. Paths that were already valid stay unchanged, so `![](figs/img-001.png)` does not churn. The library, CLI, C ABI, and Python bindings share this rewrite. ([#83](https://github.com/colesmcintosh/pdfmd/issues/83))
- Extracted PDF text is escaped when it would otherwise become Markdown or HTML: literal `*`, `_`, links, `<tag>`, autolinks, `&amp;`, `+` / `>` line starts, thematic breaks, and table-cell markup. Citations like `[1]`, spaced `*`, and `<sup>` / `<sub>` are unchanged.

### Changed

- Content-stream numbers are parsed from the operand bytes. Short integers and decimals skip `from_utf8` and `f32::from_str`; longer mantissas still use the standard parser so token values stay the same.
- Contributor docs record that GitHub Actions are pinned to a full commit SHA with a `# vX.Y.Z` comment, and a test fails if a workflow unpins an action, drops Dependabot coverage, or widens the default `contents: read` token.
- **Breaking change for Python users.** The bindings now require Python 3.11 or later, and building them needs setuptools 84.1.0 or newer. The Rust CLI is unchanged. ([#84](https://github.com/colesmcintosh/pdfmd/pull/84))

## [0.5.0] - 2026-12-04

### Added

- `ConvertResult.empty_pages` lists the 1-based page numbers that produced no extracted text. A scanned or image-only page is included and contributes no text to the Markdown. With image extraction on, a Markdown image link for that page is still written; image sentinels are not treated as a text layer. ([#71](https://github.com/colesmcintosh/pdfmd/pull/71))
- The Rust CLI and `python -m pdfmd` print one stderr line when any page had no text layer, and still exit 0. Example: `warning: no text extracted from pages 2-3 (no text layer; scanned or image-only PDFs produce no text)`. Consecutive numbers collapse into ranges. A document whose pages all have text stays quiet. ([#71](https://github.com/colesmcintosh/pdfmd/pull/71))
- The C ABI appends `empty_pages` and `empty_page_count` to `PdfmdResult` (a null pointer when the count is 0), so earlier field offsets stay the same. Python `ConvertResult.empty_pages` mirrors that list; the constructor defaults the new argument to an empty list. ([#71](https://github.com/colesmcintosh/pdfmd/pull/71))
- README badges for the crates.io version and docs.rs. ([#71](https://github.com/colesmcintosh/pdfmd/pull/71))
- README install steps for a prebuilt CLI archive that check `SHA256SUMS` before unpacking, including macOS `shasum` and Windows `Get-FileHash`. The binaries stay unsigned; the checksum shows the archive matches the GitHub release. ([#71](https://github.com/colesmcintosh/pdfmd/pull/71))
- `SECURITY.md`. Vulnerabilities go through GitHub private vulnerability reporting. The file notes that pdfmd parses untrusted PDF input. The issue-template config links to the same advisory form. ([#71](https://github.com/colesmcintosh/pdfmd/pull/71))
- When the release workflow creates a GitHub release, it fills the Highlights block in `.github/release-notes.md` from pull requests merged since the previous tag (GitHub's generate-notes API, via `.github/scripts/fill-release-notes.sh`). An existing release body is left as written, and only the archives are uploaded. If note generation fails, the placeholder stays and the archives still publish. ([#71](https://github.com/colesmcintosh/pdfmd/pull/71))

### Changed

- README and `VISION.md` state that pdfmd targets born-digital PDFs with a text layer. A scanned or image-only page produces no text, and OCR is out of scope. ([#71](https://github.com/colesmcintosh/pdfmd/pull/71))
- The corpus Token F1 and NID figures are tied to Poppler `pdftotext -layout` on the Apple Silicon machine already named in that section. Reproduction uses the `quality` harness against `pdftotext` when it is on `PATH`, and `hyperfine` for wall time. ([#71](https://github.com/colesmcintosh/pdfmd/pull/71))
- `actions/download-artifact` 4.3.0 → 8.0.2 in the release workflow. ([#62](https://github.com/colesmcintosh/pdfmd/pull/62))
- `actions/upload-artifact` 4.6.2 → 7.0.2 in the release workflow. ([#63](https://github.com/colesmcintosh/pdfmd/pull/63))

### Removed

- The unattributed "Published comparison targets" table. Those timings named no tool, corpus, or machine. ([#71](https://github.com/colesmcintosh/pdfmd/pull/71))

[Unreleased]: https://github.com/colesmcintosh/pdfmd/compare/v0.5.0...HEAD
[0.5.0]: https://github.com/colesmcintosh/pdfmd/compare/v0.4.1...v0.5.0
