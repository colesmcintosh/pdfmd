# AGENTS.md

Operating manual for coding agents working in this repo. Read
`VISION.md` for why the project exists, `README.md` for architecture
and published numbers.

## Project

`pdfmd` — a Rust crate + CLI that converts PDFs to Markdown with **zero
runtime dependencies**. The whole stack (xref/object-stream reader,
DEFLATE/zlib decoder, font + ToUnicode CMap handling, content-stream
interpreter, heuristics, argv parser) is implemented in this crate.

- Library entry: `src/lib.rs` (`convert_pdf_to_markdown`)
- CLI entry: `src/main.rs` → `src/cli.rs`
- C ABI: `src/ffi.rs` (cdylib); Python bindings: `python/`
- Errors: `pdf::PdfError`, re-exported as `Error`
- Vision: `VISION.md`

## Map

```
src/pdf/          byte-level PDF reader (xref, objects, filters, deflate,
                  xref repair for damaged files)
src/extract/      fonts, CMaps, content-stream interpreter, images, layout
src/heuristics/   columns, tables, TOC, headings, lists, emphasis → Markdown
src/lib.rs        public API + title promotion + image-mark rewrite
src/cli.rs        argv parser, file/URL/stdin I/O (no clap)
src/ffi.rs        C ABI over convert_pdf_to_markdown (cdylib)
src/util.rs       parallel_map (std::thread::scope worker pool)
src/bin/          profile.rs, opendataloader.rs, quality.rs — dev harnesses (`dev-harness`)
python/           ctypes bindings over src/ffi.rs, CLI, packaging, tests
tests/            integration + CLI + real fixtures only
fuzz/             cargo-fuzz crate (nightly; not a workspace member)
```

Public surface stays small: `convert_pdf_to_markdown`, `ConvertOptions`,
`ConvertResult`, `ExtractedImage`, `Error` / `Result`, plus the `ffi`
entry points (`pdfmd_convert`, `pdfmd_convert_ex`, `pdfmd_result_free`,
`pdfmd_version`). `pdfmd_convert_ex` adds a page selection; `pdfmd_convert`
stays for callers built against the older signature. The Python package
re-exports that same surface as
`convert`, `convert_file`, `convert_many`, `ConvertResult`, `Image`,
`PdfError`, and `library_path`, with `pdfmd/__main__.py` as the CLI
behind `python -m pdfmd` and the wheel's `pdfmd` script. The package
ships `py.typed` and inline annotations for that surface.

## Commands

```sh
cargo build --release                         # LTO release binary
cargo test --all-targets --all-features       # full suite, including harnesses
cargo test --doc --all-features               # public API examples
cargo fmt --all --check                       # CI gate
cargo clippy --all-targets --all-features -- -D warnings
RUSTFLAGS="-D warnings" cargo build           # what CI compiles with
RUSTDOCFLAGS="-D warnings" cargo doc --all-features --no-deps
cargo llvm-cov --summary-only --ignore-filename-regex 'src/bin/'
cargo run --release --bin profile --features dev-harness
cargo build --release && \
  python -m unittest discover -s python/tests # Python bindings
cargo +nightly fuzz run convert -- -max_len=65536 -timeout=5
cargo +nightly fuzz run sfnt -- -max_len=65536 -timeout=5
cargo +nightly fuzz run deflate -- -max_len=65536 -timeout=5
cargo +nightly fuzz run pdf -- -max_len=65536 -timeout=5
cargo +nightly fuzz run content -- -max_len=65536 -timeout=5
```

Run `fmt`, `clippy`, `test --all-targets --all-features`, `test --doc`,
and `cargo doc --all-features --no-deps` before pushing. CI runs that
set on Ubuntu for every PR, plus `cargo test --locked --all-targets
--all-features` and the doctests on the `rust-version` in `Cargo.toml`.
macOS and Windows tests, including the Python wheel job, run on `main`.
`--all-features` compiles the dev harnesses. `cargo package --locked` is
the publish-tarball check.
`#![warn(missing_docs)]` plus `RUSTDOCFLAGS="-D warnings"` keep the
docs.rs surface complete. `.github/workflows/fuzz.yml` runs every
cargo-fuzz target weekly; reproducing a CI crash is in
`CONTRIBUTING.md`.

## Hard rules

- **No new dependencies.** `[dependencies]` in `Cargo.toml` must stay
  empty. If a task seems to require one, stop. Pulling in `serde`,
  `clap`, `anyhow`, `flate2`, or a PDF crate defeats the project. This
  covers bindings too: the Python package is `ctypes` over the C ABI,
  not PyO3, and it has no runtime requirements of its own.
- **MSRV is 1.70** (`rust-version` in `Cargo.toml`). No language or std
  features added after 1.70.
- **Warnings are errors** in CI (`RUSTFLAGS=-D warnings`). Fix them;
  don't `#[allow(...)]` them.
- **Coverage is ~99%.** New code needs tests. Prefer
  `#[cfg(test)] mod tests` next to the code. Use
  `tests/integration.rs` only when a real PDF or the CLI binary is
  required.
- **One error type.** Everything flows through `pdf::PdfError`. Don't
  introduce a second.
- **Fuzz crate stays isolated.** `fuzz/` is its own cargo-fuzz workspace.
  Do not add it to a root `[workspace]`, do not list `libfuzzer-sys` on
  the library, and keep `fuzz/**` in `Cargo.toml` `exclude`. The library
  `fuzzing` feature only exposes parser entry points for those targets
  and stays off by default. How to run it is in `CONTRIBUTING.md`.

## Hot-path discipline

The DEFLATE decoder and the content-stream tokenizer borrow operand
slices out of the source bytes — they do not allocate per operator or
per Huffman code. Fonts are parsed once and cached document-wide. Pages
and multi-page Markdown formatting extract in parallel via
`util::parallel_map` (`std::thread::scope`). Don't regress any of these.

If a change touches `src/pdf/deflate.rs`, `src/extract/parser.rs`,
`src/extract/content/`, or `src/util.rs`, benchmark with
`cargo run --release --bin profile --features dev-harness` before calling it done.

Faster without a crate beats cleaner with a crate.

## Conventions

- Comments: terse, explain *why* the code looks unusual, not what it
  does. Don't reference PR numbers, issue IDs, or "added for X".
- Don't add doc comments to private helpers unless there's a real
  subtlety.
- Don't create new top-level files (READMEs, design docs, CHANGELOGs)
  unless asked. `README.md`, `VISION.md`, `AGENTS.md`, `CLAUDE.md`, and
  `CONTRIBUTING.md` are the docs to keep in sync when behavior or the
  release process changes.
- Commit subjects use a `module: lowercase summary` prefix —
  e.g. `pdf: cap dictionary entry count to avoid quadratic insert hang`.
- Don't push to `main`; open a PR. Use
  `.github/PULL_REQUEST_TEMPLATE.md`. File issues with the forms in
  `.github/ISSUE_TEMPLATE/` (bug, feature, performance). Do not open
  issues that ask for a runtime crate, encryption, or `LZWDecode`.

## Gotchas

- `*.pdf` is gitignored **except** `tests/fixtures/*.pdf`. New fixtures
  must still match the negated rule.
- `Cargo.lock` has to parse on the MSRV toolchain. Lockfile v4 needs
  Cargo 1.78; 1.70 rejects it, and `--locked` then fails the `msrv`
  job. Cargo 1.83+ writes v4 for a new lockfile unless `rust-version`
  is 1.82 or below, in which case it writes v3 and leaves an existing
  v3 file alone. It does not downgrade a v4 file already in the tree.
  Regenerating with `--ignore-rust-version` bumps the file to v4.
- URL inputs are fetched by shelling out to `curl` — no HTTP client
  lives in the crate. Only http/https are allowed, including on
  redirects (`--proto` / `--proto-redir`), with a redirect cap, a
  120s timeout, and a 2 GiB `--max-filesize`. Tests that hit URLs skip
  when `curl` is missing.
- `LZWDecode` and encrypted PDFs are unsupported by design. Return
  `PdfError` cleanly (`PdfError::Encrypted` for encryption); don't add
  stubs.
- Scanned and image-only pages have no text layer and are not OCR'd.
  `ConvertResult::empty_pages` lists their 1-based numbers. The CLI
  prints that list on stderr and still exits 0. Markdown on stdout is
  unchanged. The C ABI exposes the same list as `empty_pages` /
  `empty_page_count` appended to `PdfmdResult`; `python/pdfmd/_binding.py`
  mirrors those fields. `ConvertOptions::pages` / `--pages` selects a
  1-based inclusive subset (`3`, `3-5`, `7-`, `1,3-5`). Out-of-range
  pages return `PdfError`. `empty_pages` keeps original document numbers.
  `ConvertResult::page_count` is the document total; the C ABI appends
  that field after `empty_page_count`.
- Damaged input degrades, it doesn't fail: `Document::load` falls back
  to `pdf/repair.rs` (full-file `N G obj` scan) when the xref chain is
  unusable or yields no pages. A live uncompressed entry that fails to
  parse is filled from one scan without replacing the xref document or
  trailer. Nearby off-by-N offsets are retried only at token-boundary
  headers, with a document-wide probe budget, and never on the scan
  path. Hybrid-reference files overlay `/XRefStm` onto free entries from
  the same section only. A broken object stream costs only its own
  objects, and `FlateDecode` keeps whatever inflated before corruption.
  Tokenizers must always advance — a stray `)`/`{`/`}` once hung the
  content and CMap lexers. Malformed offsets must return `PdfError`,
  never panic.
- Image XObject extraction is pass-through for JPEG / JPEG 2000, plus
  PNG encoding for decoded rasters (Gray/RGB/CMYK, `/Indexed`, 1–16 bit,
  `/ImageMask`). The content extractor emits
  `\u{0001}filename\u{0001}` sentinels at paint position, or
  `\u{0001}filename\u{0002}alt\u{0001}` when a tagged-PDF `/Alt` is
  present; `lib::rewrite_image_marks` rewrites them into
  `![alt](dir/filename)`, wrapping the destination as
  `![alt](<dir/filename>)` when CommonMark cannot parse it bare. Keep
  both sides in sync.
- The first paragraph is promoted to `# H1` in
  `lib::promote_document_title`, not in `heuristics.rs`. Leave it there.
- `src/bin/profile.rs`, `src/bin/opendataloader.rs`, and `src/bin/quality.rs`
  are dev-only, behind the `dev-harness` feature so `cargo install` does not
  put dev binaries on `PATH`. Don't import them from the library. Coverage
  still ignores `src/bin/`.
- Releases are tags. `.github/workflows/release.yml` publishes to
  crates.io with the `CARGO_REGISTRY_TOKEN` secret and attaches static
  Linux, macOS, and Windows CLI archives plus `SHA256SUMS`. A missing
  token fails only the publish job. The tag is `v` plus the
  `Cargo.toml` version, on a commit that contains the workflow. Do not
  publish the Python package: the PyPI name is taken. Steps are in
  `CONTRIBUTING.md`.
- Every buffer crossing `src/ffi.rs` is a `(pointer, length)` pair with
  no implied NUL — extracted text may contain any byte. A `PdfmdResult`
  owns its buffers through an opaque handle and must be released once
  with `pdfmd_result_free`.
- `python/pdfmd/_binding.py` mirrors the `#[repr(C)]` structs field for
  field. Change one side and you must change the other.
- `python/pdfmd/__main__.py` mirrors the flags in `src/cli.rs` over the
  same library. Add a flag to one and add it to the other, or say in the
  README why it only exists on one side. URL input is the one deliberate
  split: `curl` in Rust, `urllib` in Python. Both refuse non-http(s)
  schemes (including `file://` on redirect) and share the timeout,
  redirect, and size caps.
- Coverage under `--all-targets` under-reports `src/ffi.rs`: the cdylib's
  never-executed copy of the exported symbols is merged in. Check the
  module with `cargo llvm-cov --lib`.

## Decision guide

| Situation | Do this |
|-----------|---------|
| Need a crate to parse argv, JSON, HTTP, or PDFs | Stop. Implement the slice you need, or ask. |
| Feature needs encryption or LZW | Return `PdfError`. Do not stub. |
| Unsure where a helper belongs | Put PDF syntax in `src/pdf/`, glyphs/layout in `src/extract/`, Markdown reconstruction in `src/heuristics/`. Shared thread pool stays in `src/util.rs`. |
| Changing reconstruction of titles | Edit `promote_document_title` in `lib.rs`, not heuristics. |
| Only the public API or CLI needs a real file | Add to `tests/integration.rs`. Otherwise unit-test beside the code. |
| Binding another language | Call the C ABI in `src/ffi.rs`. Don't add a binding-generator crate. |
| Adding to the Python package | Stdlib only, both at build and run time. Test it in `python/tests/`. |
| Trade-off is speed vs. readability on the hot path | Keep the fast version. Comment *why*. |
| Cutting a release | Tag `v` plus the `Cargo.toml` version. See `CONTRIBUTING.md`. Do not publish to PyPI. |
