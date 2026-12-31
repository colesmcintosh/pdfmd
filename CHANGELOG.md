# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

Releases before 0.5.0 are the `v*` git tags. This file starts at 0.5.0,
covering changes since `v0.4.1`.

## [Unreleased]

### Security

- Hostile PDFs can no longer size allocations from declared counts that exceed the bytes actually present. Xref stream `/W` field widths are capped (ISO byte counts, not gigabyte slices), `/Size` and `/Index` must fit in `u32` and a subsection cannot request more rows than the payload holds, image `/Width`/`/Height` are refused before raster decode (65536 per side, 64 megapixels), and a PNG predictor with fewer than one scanline no longer allocates a 128 MiB previous row from `/Columns`. Classic xref subsection counts, object-stream `/N`/`/First`, CMap `beginbfrange`/`begincidrange` spans, CID `/W` ranges, and dictionary entry counts were already bounded; each site now has a hand-built PDF regression test.
- CLI URL fetches are limited to `http`/`https`. The Rust CLI passes curl `--proto =http,https`, `--proto-redir =http,https`, `--max-redirs 10`, `--max-time 120`, and `--max-filesize` 2 GiB (generous relative to in-scope PDFs; curl honors the size cap when `Content-Length` is sent). The Python CLI's urllib opener uses a 120-second timeout, the same redirect and size caps, and refuses redirects onto `file://`, `ftp://`, or any other non-http(s) scheme. ([#123](https://github.com/colesmcintosh/pdfmd/pull/123))

### Added

- Tagged-PDF `/Figure` `/Alt` (and marked-content `/Alt` property lists) is emitted as Markdown image alt text. `[` / `]` and newlines in that string are escaped so the link stays a single CommonMark image. Missing or empty `/Alt` still produces `![](dir/file)`. A figure that paints several images shares one alt. Untagged PDFs are unchanged.

### Changed

- README: pdfmd does not OCR image-only pages, but it keeps an existing invisible text layer (`Tr 3`, for example from ocrmypdf or Acrobat). Pages with only a scan and no text layer still produce no text and are listed in `empty_pages`.

### Fixed

- Table-of-contents pages that use dot leaders (`1 Introduction ........ 3`), right-aligned page numbers, nested indentation, or wrapped titles no longer merge into one paragraph, keep a run of dots, or become a borderless GFM table. Each entry is one line with the leaders removed, leaving the title and page number.
- Table cells that contain citations such as `[1]` no longer hang while
  escaping Markdown. `escape_cell` used to treat a non-link `[` as a
  zero-length skip and spin forever on academic PDFs with numbered
  references in tables.
- When two URI link annotations cover the same glyphs equally, the
  smaller `/Rect` is the one emitted. A page-wide link no longer steals
  text that also sits inside a tighter annotation.
- The v0.6.0 GitHub Release has no CLI archives. `package-cli.sh` listed the Windows zip with Git Bash GNU `tar`, which cannot read zip files (`tar: This does not look like a tar archive`). crates.io `0.6.0` published. Zip listing now uses 7-Zip (`7z l -slt`), Windows `tar.exe` (bsdtar), or PowerShell `System.IO.Compression`, which `windows-latest` actually has.

### Internal

- CI runs `actionlint` and `zizmor` on pull requests and pushes to `main`. Both are pinned GitHub release binaries with SHA-256 verification. The job is `actionlint`; it is not a required check.
- CI runs the Python wheel build, install, import, unit tests, `py.typed` check, and CLI smoke on macOS and Windows for `main` pushes and `workflow_dispatch`, matching the Rust test job. Pull requests still use Ubuntu only. Ubuntu check names stay `python (3.11)` and `python (3.13)`.
- Dependabot watches `cargo` in `/fuzz` (`libfuzzer-sys`) and `pip` in `/python` (the setuptools build-system floor), grouped on the same weekly schedule as Actions. There is no root `cargo` entry: `[dependencies]` is empty. `tests/workflows.rs` fails if those directories drop out of `.github/dependabot.yml`.
- Weekly GitHub Actions workflow runs each cargo-fuzz target for five minutes, seeded from `fuzz/corpus/<target>/`, and uploads crash artifacts on failure. How to reproduce a CI crash locally is in `CONTRIBUTING.md`. ([#116](https://github.com/colesmcintosh/pdfmd/pull/116))
- Regression tests keep `Tr 3` (invisible OCR) and `Tr 7` (clip) text extracted, including OCR-style one-`Tm`-per-word layout, and keep those pages off `empty_pages`.
- Pull requests run `cargo-semver-checks` against the latest crates.io
  version. The job is advisory (`semver-checks`) and does not rename the
  required checks. ([#117](https://github.com/colesmcintosh/pdfmd/pull/117))
- The `fuzz/` crate adds `deflate`, `pdf`, and `content` targets for the
  FlateDecode inflater (including the decompressed-size cap), the object /
  xref / repair parsers, and the content-stream tokenizer. Entry points stay
  behind the default-off `fuzzing` feature.
- CI runs `package-cli.sh` for `x86_64-pc-windows-msvc` and `x86_64-unknown-linux-musl` on pull requests that touch `.github/scripts/**`, `.github/workflows/release.yml`, `.github/workflows/ci.yml`, `Cargo.toml`, or `src/bin/**`, and on every push to `main`.
- `x86_64-apple-darwin` stays a cross-compile on `macos-latest` (Apple Silicon, universal SDK, Rosetta 2 for the packager smoke test). GitHub has retired the Intel `macos-13` runners.

## [0.6.0] - 2026-12-30

### Added

- `/Link` annotations with a `/URI` action are emitted as Markdown links. Painted text whose box falls inside the annotation `/Rect` becomes `[text](uri)`, including wrapped multi-line runs of the same URI. Only `http`, `https`, and `mailto` destinations are kept; other or missing schemes stay plain text. Destinations use the CommonMark `<...>` escaping from image links. Internal `/GoTo` and `/Dest` links are skipped. ([#102](https://github.com/colesmcintosh/pdfmd/pull/102))
- Page-range conversion. `ConvertOptions.pages` accepts a 1-based inclusive selection: a single page (`3`), a closed range (`3-5`), an open-ended range (`7-`), and comma lists (`1,3-5`). Unselected pages are skipped before font parsing and content-stream extraction. Out-of-range pages, page `0`, inverted ranges, and malformed tokens return `PdfError` (`pages: …`). `empty_pages` keeps original document page numbers. Images extracted from a selection are numbered from `img-001` among the pages that were converted. `ConvertResult.page_count` is the document total, including skipped pages. ([#95](https://github.com/colesmcintosh/pdfmd/pull/95))
- The Rust CLI and `python -m pdfmd` take `--pages SPEC`. The C ABI adds `pdfmd_convert_ex(..., pages)` so `pdfmd_convert` stays binary-compatible, and appends `page_count` to `PdfmdResult`. Python `convert(..., pages=...)`, `convert_file`, and `convert_many` pass the same selection through. ([#95](https://github.com/colesmcintosh/pdfmd/pull/95))
- Type 0 fonts whose `/Encoding` is a predefined Unicode CJK CMap (`UniGB-UCS2-H/V`, `UniGB-UTF16-H/V`, `UniJIS-UCS2-H/V`, `UniJIS-UTF16-H`, `UniCNS-*`, `UniKS-*`, and the matching UTF-8 / UTF-32 names) decode character codes as UCS-2, UTF-16BE, UTF-32BE, or UTF-8 when `/ToUnicode` is missing. Non-Unicode predefined CMaps such as `GBK-EUC-H` still need those tables and remain unsupported. ([#105](https://github.com/colesmcintosh/pdfmd/pull/105))
- Composite (Type 0 / CID) fonts without a usable ToUnicode map recover text from an embedded `/Encoding` CMap, the descendant font program (TrueType `cmap` or CFF charset names), and `/CIDSystemInfo` UCS orderings. ([#101](https://github.com/colesmcintosh/pdfmd/pull/101))
- Tagged PDFs use `/StructTreeRoot` heading roles (`/H`, `/H1`–`/H6`, and producer names such as `/Heading 1`) when marked content is linked by `/MCID`. `/RoleMap` remaps custom structure types onto those heading roles. Untagged PDFs keep the existing font-size, bold, numbered, and named-section heuristics. ([#108](https://github.com/colesmcintosh/pdfmd/pull/108))
- Image extraction keeps more than 8-bit DeviceGray/RGB/CMYK. `/Indexed` images with a Gray/RGB/CMYK base are written as palette PNGs; 1-, 2-, and 4-bit samples are unpacked; `/ImageMask` stencils become grayscale and honor `/Decode [1 0]`; 16-bit samples are downsampled to 8. `/ICCBased` spaces with `/N` 1, 3, or 4 map to those device spaces. Soft masks and full ICC profiles are still skipped. ([#93](https://github.com/colesmcintosh/pdfmd/pull/93))
- Marked-content `BDC` dictionaries capture `/ActualText`. When a span carries replacement text, the interpreter suppresses the covered glyphs and emits the decoded string instead. PDFDocEncoding and UTF-16BE (BOM) strings are both accepted. ([#99](https://github.com/colesmcintosh/pdfmd/pull/99))
- Nested lists are reconstructed from starter indent (and tagged-PDF `/L` `/LI` roles when present), including wrapped multi-line items and mixed bullet/ordered parents. ([#94](https://github.com/colesmcintosh/pdfmd/pull/94))
- Smaller runs clearly raised or lowered next to body text are rendered as inline HTML, e.g. `10<sup>20</sup>` and `H<sub>2</sub>O`. ([#82](https://github.com/colesmcintosh/pdfmd/pull/82))
- The Rust CLI treats a bare `--` as the end of options, so a file named `-report.pdf` can be passed as `pdfmd -- -report.pdf`. A lone `-` still reads from stdin. ([#78](https://github.com/colesmcintosh/pdfmd/pull/78))
- The Python package is typed for downstream checkers. `ConvertResult` and `Image` declare their attributes, the wheel is marked `Typing :: Typed`, and tests assert `py.typed` is installed. When a type checker is already present, a small usage example covering `convert`, `convert_file`, `convert_many`, `ConvertResult`, `Image`, and `PdfError` is type-checked. ([#106](https://github.com/colesmcintosh/pdfmd/pull/106))
- The public Rust API is documented for docs.rs: runnable examples on `ConvertOptions`, `convert_pdf_to_markdown`, `ConvertResult`, `ExtractedImage`, `Error`, and `PdfError`. `PdfError` is re-exported so its variants appear on the `Error` page. `#![warn(missing_docs)]` covers every public item, and CI builds `cargo doc --all-features --no-deps` with warnings denied. ([#107](https://github.com/colesmcintosh/pdfmd/pull/107))

### Changed

- **BREAKING:** The Python bindings now require Python 3.11 or later, and building them needs setuptools 84.1.0 or newer. Users on Python 3.9 or 3.10 need to upgrade Python before installing. The setuptools floor includes the fixes for GHSA-5rjg-fvgr-3xxf, GHSA-h35f-9h28-mq5c, and GHSA-xmj3-9gf7-h52w. This Python change does not affect the Rust CLI or the crate. The Python package still has zero runtime dependencies. ([#84](https://github.com/colesmcintosh/pdfmd/pull/84))
- **BREAKING:** Rust callers that construct `ConvertOptions` or `ConvertResult` with an exhaustive struct literal, or that match those structs with an exhaustive pattern, need updating. `ConvertOptions` gained the public field `pages`, and `ConvertResult` gained `page_count`. Prefer `ConvertOptions { pages: Some("1,3-5"), ..ConvertOptions::default() }` (or `..Default::default()`). ([#95](https://github.com/colesmcintosh/pdfmd/pull/95))
- **BREAKING:** `Error` / `PdfError` gained the `InvalidPages` variant for a bad `--pages` / `ConvertOptions.pages` selection. Exhaustive matches on the error enum need a new arm. ([#95](https://github.com/colesmcintosh/pdfmd/pull/95))
- Content-stream numbers are parsed from the operand bytes. Short integers and decimals skip `from_utf8` and `f32::from_str`; longer mantissas still use the standard parser so token values stay the same. ([#111](https://github.com/colesmcintosh/pdfmd/pull/111))

### Fixed

- Damaged cross-reference data no longer drops objects or panics. Off-by-N offsets are repaired only at token-boundary headers, and a dangling in-use entry is filled from one object scan without replacing the xref document or its trailer. Hybrid-reference files overlay `/XRefStm` onto free entries from the same section, including generation 65535, and keep the classic table if the companion stream cannot be read. A wrong `startxref`, truncated trailer, or broken `/Prev` chain still falls back to a full scan. A `startxref` that does not fit in memory returns `PdfError`. ([#109](https://github.com/colesmcintosh/pdfmd/pull/109))
- Page `/Rotate` (90/180/270, inherited from the Pages tree, and non-multiples of 90 snapped to the nearest quadrant) and rotated text matrices are applied before line grouping, so landscape and rotated pages emit Markdown in reading order. Sideways margin stamps on an otherwise upright page stay out of the flow. ([#110](https://github.com/colesmcintosh/pdfmd/pull/110))
- Nested bullet lists whose markers sit in a hanging indent are reconstructed as nested Markdown lists. Borderless-table detection no longer treats those aligned marker/text columns as a GFM table. Nested numbered lists were already indented; genuine two-column borderless tables are unchanged. ([#103](https://github.com/colesmcintosh/pdfmd/pull/103))
- Wrapped lines now rejoin compounds, dates, and URLs without inserting a space after a line-end hyphen (`Density-Based`, `2025-10-20`) and without dropping a real compound hyphen when the same `foo-bar` form appears unwrapped elsewhere in the document (`inference-time`, `min-centroid`). Soft hyphenation (`hyphen-` / `ation` → `hyphenation`) is unchanged. URLs that wrap mid-token are concatenated with no space. ([#96](https://github.com/colesmcintosh/pdfmd/pull/96))
- Extracted PDF text is escaped when it would otherwise become Markdown or HTML: literal `*`, `_`, links, `<tag>`, autolinks, `&amp;`, `+` / `>` line starts, thematic breaks, and table-cell markup. Citations like `[1]`, spaced `*`, and `<sup>` / `<sub>` are unchanged. ([#91](https://github.com/colesmcintosh/pdfmd/pull/91))
- Image links now emit a valid CommonMark destination when `--extract-images` / `image_dir` contains spaces or other characters that cannot appear in a bare destination. Paths that were already valid stay unchanged, so `![](figs/img-001.png)` does not churn. The library, CLI, C ABI, and Python bindings share this rewrite. ([#86](https://github.com/colesmcintosh/pdfmd/pull/86))
- Simple-font decoding uses the MacExpertEncoding table, the full Symbol encoding, and ZapfDingbats. Fonts whose `/BaseFont` is `Symbol` or `ZapfDingbats` (including subset prefixes) keep those built-in encodings when `/Encoding` is omitted. ([#92](https://github.com/colesmcintosh/pdfmd/pull/92))
- TeX subscript drop that rounds under a 0.15 em shift is tagged instead of being merged into the baseline. A superscript that a raised equation number had stolen is moved onto the nearer formula line, and headings keep script tags. ([#97](https://github.com/colesmcintosh/pdfmd/pull/97))
- Wrapped `Figure N:` / `Table N:` / `Fig.` captions on two-column pages stay in the caption’s full-width band instead of splitting onto a short last line that sat in the left column. ([#100](https://github.com/colesmcintosh/pdfmd/pull/100))

### Security

- Hostile font and CMap values no longer overflow or wrap: format 12 `cmap` ranges check `start_gid + offset` (and `start + offset`), negative CFF CharStrings offsets are rejected, and CIDs wider than `u32` are rejected instead of truncating. Regression tests cover those cases. ([#112](https://github.com/colesmcintosh/pdfmd/pull/112))

### Internal

- A separate `fuzz/` cargo-fuzz crate feeds arbitrary bytes to `convert_pdf_to_markdown` (plain and with image extraction) and, behind a default-off `fuzzing` feature, to the TrueType/OpenType `cmap`, CFF charset, and ToUnicode/Encoding CMap parsers. The crate stays out of the library workspace, `[dependencies]`, and `cargo package`. How to run it is in `CONTRIBUTING.md`. ([#112](https://github.com/colesmcintosh/pdfmd/pull/112))
- Contributor docs record that GitHub Actions are pinned to a full commit SHA with a `# vX.Y.Z` comment, and a test fails if a workflow unpins an action, drops Dependabot coverage, or widens the default `contents: read` token. ([#104](https://github.com/colesmcintosh/pdfmd/pull/104))
- CI cancels in-progress runs only for `pull_request` events. Pages grants `pages: write` and `id-token: write` only on the deploy job. ([#85](https://github.com/colesmcintosh/pdfmd/pull/85))
- Binary release build jobs no longer request `actions: write`. ([#80](https://github.com/colesmcintosh/pdfmd/pull/80))
- `actions/upload-pages-artifact` 5.0.0 → 5.0.1 in the Pages workflow. ([#81](https://github.com/colesmcintosh/pdfmd/pull/81))
- Four small redistributable regression fixtures cover tagged structure, Type 0/ToUnicode CJK, nested lists, and a ruled table with footnotes. ([#98](https://github.com/colesmcintosh/pdfmd/pull/98))
- README documents CLI exit status and errors, including the Python CLI argparse usage exit of 2. ([#76](https://github.com/colesmcintosh/pdfmd/pull/76), [#90](https://github.com/colesmcintosh/pdfmd/pull/90))
- `CONTRIBUTING.md` adds a first-contribution path, and the README links to it. ([#73](https://github.com/colesmcintosh/pdfmd/pull/73))
- User-facing docs were synced to the Python 3.11 / setuptools 84.1.0 floors, CLI exits, C ABI example, and test counts. ([#90](https://github.com/colesmcintosh/pdfmd/pull/90))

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

[Unreleased]: https://github.com/colesmcintosh/pdfmd/compare/v0.6.0...HEAD
[0.6.0]: https://github.com/colesmcintosh/pdfmd/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/colesmcintosh/pdfmd/compare/v0.4.1...v0.5.0
