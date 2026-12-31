//! End-to-end coverage for the public API and the CLI binary. Anything that
//! requires a real PDF on disk lives here so that the library unit tests can
//! stay focused on small in-process invariants.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{Command, Output};

fn reference_pdf() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample.pdf")
}

fn binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_pdfmd"))
}

fn run_cli(args: impl IntoIterator<Item = OsString>) -> Output {
    Command::new(binary()).args(args).output().expect("spawn")
}

/// Assert the CLI exited successfully, and hand back its stdout.
fn assert_cli_ok(args: impl IntoIterator<Item = OsString>) -> String {
    let output = run_cli(args);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Assert the CLI exited non-zero and said `needle` on stderr.
fn assert_cli_error(args: impl IntoIterator<Item = OsString>, needle: &str) {
    let output = run_cli(args);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(needle),
        "stderr lacked {needle:?}: {stderr}"
    );
}

// ---- Library surface -------------------------------------------------------

#[test]
fn converts_the_bundled_reference_pdf() {
    let bytes = std::fs::read(reference_pdf()).expect("read fixture");
    let opts = pdfmd::ConvertOptions::default();
    let out = pdfmd::convert_pdf_to_markdown(&bytes, &opts).expect("convert");
    assert!(!out.markdown.is_empty());
    assert!(out.markdown.contains("INTRODUCTION") || out.markdown.contains("Introduction"));
    assert!(out.markdown.ends_with('\n'));
    assert!(out.page_count > 0);
}

fn fixture_markdown(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    pdfmd::convert_pdf_to_markdown(&bytes, &pdfmd::ConvertOptions::default())
        .unwrap_or_else(|e| panic!("convert {name}: {e}"))
        .markdown
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// Locks fixture Markdown so tokenizer and layout optimizations stay
/// behavior-preserving.
#[test]
fn fixture_markdown_output_is_stable() {
    assert_eq!(
        fixture_markdown("tagged-structure.pdf"),
        "\
# Tagged Structure Fixture

This tagged PDF checks heading roles, lists, and a simple table.

## Overview

The converter should keep section order and recover the list items below.

- Collect page dictionaries from the catalog.
- Decode content streams and font CMaps.
- Emit Markdown headings, lists, and tables.

## Procedure

1. Open the document catalog.
2. Walk the page tree in order.
3. Write the reconstructed Markdown.

### Limits

Nested list indentation is recorded separately from this fixture.

## Results

| Stage | Owner | Status |
| --- | --- | --- |
| Parse | Reader | Ready |
| Layout | Heuristics | Ready |
| Emit | Writer | Ready |
"
    );
    assert_eq!(
        fixture_markdown("cjk-tounicode.pdf"),
        "\
## 多语言字体样例

CJK ToUnicode Fixture 本文使用 Type 0 字体与 ToUnicode 映射，确保中文可以还原为 Unicode。

**要点**

- 提取汉字：你好世界

- 保留混排：PDF 与 Markdown

- 识别标点：句号、逗号。

English sentence after the Chinese list: the quick brown fox.
"
    );
    assert_eq!(
        fixture_markdown("nested-lists.pdf"),
        "\
# Nested Lists Fixture

A short note before the lists so the first heading is not the only block.

- Parse the file header
  - Check the PDF magic bytes
  - Locate the startxref offset
    - Fall back to a full-file object scan
- Walk the page tree
  - Load fonts once per document
  - Interpret each content stream
- Write Markdown

1. Collect spans
   1. Measure glyph widths
   2. Group spans into lines
2. Reconstruct layout

Closing sentence after the nested lists.
"
    );
    assert_eq!(
        fixture_markdown("table-footnotes.pdf"),
        "\
### Table and Footnotes Fixture

Body text cites a measurement.<sup>1</sup> A second sentence carries another note.<sup>2</sup>

| Metric | Count | Share |
| --- | --- | --- |
| Inflate | 12 | 21% |
| Extract | 28 | 48% |
| Format | 18 | 31% |

Table 1: Stage timings for the fixture document. Closing paragraph after the table and footnotes.

1The first footnote explains the measurement source. 2The second footnote records the rounding rule.
"
    );
    let sample = fixture_markdown("sample.pdf");
    assert_eq!(sample.len(), 64264);
    assert_eq!(fnv1a64(sample.as_bytes()), 0x83fc746b9b427f8);
}

#[test]
fn converts_a_page_selection_and_keeps_original_empty_pages() {
    let bytes = text_then_blank_pdf();
    let selected = pdfmd::convert_pdf_to_markdown(
        &bytes,
        &pdfmd::ConvertOptions {
            pages: Some("2-"),
            ..pdfmd::ConvertOptions::default()
        },
    )
    .expect("convert");
    assert!(selected.markdown.trim().is_empty());
    assert_eq!(selected.empty_pages, vec![2, 3]);
    assert_eq!(selected.page_count, 3);

    let err = match pdfmd::convert_pdf_to_markdown(
        &bytes,
        &pdfmd::ConvertOptions {
            pages: Some("9"),
            ..pdfmd::ConvertOptions::default()
        },
    ) {
        Ok(_) => panic!("expected out-of-range error"),
        Err(e) => e,
    };
    assert!(err.to_string().contains("out of range"), "{err}");
}

#[test]
fn sample_pdf_emits_uri_annotation_links() {
    let bytes = std::fs::read(reference_pdf()).expect("read fixture");
    let out =
        pdfmd::convert_pdf_to_markdown(&bytes, &pdfmd::ConvertOptions::default()).expect("convert");
    let md = &out.markdown;
    assert!(
        md.contains("](https://arxiv.org/abs/2605.08070v1)"),
        "arXiv stamp URI missing:\n{md}"
    );
    assert!(
        md.contains("](https://ai.meta.com/blog/meta-llama-3-1/)"),
        "bibliography URL missing:\n{md}"
    );
    assert!(
        md.contains("](https://arxiv.org/abs/arXiv:2503.05980)"),
        "linked reference title missing:\n{md}"
    );
    let link_count = md.matches("](http").count();
    assert!(
        link_count >= 20,
        "expected sample.pdf URI links in Markdown, found {link_count}:\n{md}"
    );
    // Internal GoTo citations stay plain text.
    assert!(!md.contains("cite."), "{md}");
}

fn linked_text_pdf(uri: &str) -> Vec<u8> {
    let content = "BT /F1 12 Tf 1 0 0 1 40 100 Tm (Click here) Tj ET";
    let body = format!(
        "\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<</Font<</F1 5 0 R>>>>/MediaBox[0 0 300 200]/Contents 4 0 R/Annots[6 0 R]>> endobj
4 0 obj <</Length {}>>
stream
{content}
endstream
endobj
5 0 obj <</Type/Font/Subtype/Type1/BaseFont/Helvetica>> endobj
6 0 obj <</Type/Annot/Subtype/Link/Rect[40 96 140 114]/A<</S/URI/URI({uri})>>>> endobj
",
        content.len()
    );
    let mut pdf = body.into_bytes();
    // Classic xref is enough for these one-page fixtures.
    let mut offsets = Vec::new();
    for n in 1..=6 {
        let needle = format!("{n} 0 obj");
        let off = pdf
            .windows(needle.len())
            .position(|w| w == needle.as_bytes())
            .expect("object");
        offsets.push(off);
    }
    let xref_off = pdf.len();
    pdf.extend_from_slice(b"xref\n0 7\n0000000000 65535 f \n");
    for off in offsets {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!("trailer <</Size 7/Root 1 0 R>>\nstartxref\n{xref_off}\n%%EOF\n").as_bytes(),
    );
    pdf
}

#[test]
fn uri_scheme_allowlist_and_destination_escaping() {
    let convert = |uri: &str| {
        pdfmd::convert_pdf_to_markdown(&linked_text_pdf(uri), &pdfmd::ConvertOptions::default())
            .expect("convert")
            .markdown
    };

    for uri in [
        "javascript:alert(1)",
        "  JaVaScRiPt:alert(1)",
        "data:text/html,hi",
        "file:///etc/passwd",
        "example.com/relative",
    ] {
        let md = convert(uri);
        assert!(md.contains("Click here"), "{uri}: {md}");
        assert!(!md.contains("]("), "{uri}: {md}");
        assert!(
            !md.to_ascii_lowercase().contains("javascript:"),
            "{uri}: {md}"
        );
    }

    let md = convert("https://example.com/a\\) b");
    assert!(
        md.contains("[Click here](<https://example.com/a) b>)"),
        "{md}"
    );
}

#[test]
fn page_breaks_insert_horizontal_rules() {
    let bytes = std::fs::read(reference_pdf()).expect("read fixture");
    let with = pdfmd::convert_pdf_to_markdown(
        &bytes,
        &pdfmd::ConvertOptions {
            include_page_breaks: true,
            image_dir: None,
            pages: None,
        },
    )
    .expect("convert");
    let without =
        pdfmd::convert_pdf_to_markdown(&bytes, &pdfmd::ConvertOptions::default()).expect("convert");
    assert!(with.markdown.contains("\n\n---\n\n"));
    assert!(!without.markdown.contains("\n\n---\n\n"));
}

#[test]
fn extract_images_returns_pass_through_payloads() {
    let bytes = std::fs::read(reference_pdf()).expect("read fixture");
    let result = pdfmd::convert_pdf_to_markdown(
        &bytes,
        &pdfmd::ConvertOptions {
            include_page_breaks: false,
            image_dir: Some("figs"),
            pages: None,
        },
    )
    .expect("convert");
    // The reference PDF stores images as FlateDecode, not DCT/JPX, so no
    // pass-through extraction happens. We still want this code path
    // exercised end-to-end with `image_dir = Some(...)`.
    for img in &result.images {
        assert!(!img.bytes.is_empty());
        assert!(img.filename.starts_with("img-"));
    }
}

#[test]
fn rejects_non_pdf_input() {
    let err = match pdfmd::convert_pdf_to_markdown(b"not a pdf", &pdfmd::ConvertOptions::default())
    {
        Ok(_) => panic!("expected error"),
        Err(e) => e,
    };
    assert!(err.to_string().contains("does not look like a PDF"));
}

#[test]
fn converts_page_without_contents_to_empty_markdown() {
    let bytes = build_xref_pdf(
        b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj
",
    );
    let out =
        pdfmd::convert_pdf_to_markdown(&bytes, &pdfmd::ConvertOptions::default()).expect("convert");
    assert!(out.markdown.trim().is_empty());
    assert!(out.images.is_empty());
    assert_eq!(out.empty_pages, vec![1]);
}

#[test]
fn converts_stored_flate_content_stream() {
    let content = b"BT /F1 12 Tf (Hi) Tj ET";
    let compressed = zlib_stored(content);
    let bytes = flate_text_pdf(&compressed);
    let out =
        pdfmd::convert_pdf_to_markdown(&bytes, &pdfmd::ConvertOptions::default()).expect("convert");
    assert!(out.markdown.contains("Hi"));
}

#[test]
fn converts_multi_block_stored_flate_content_stream() {
    let compressed = zlib_two_stored_blocks(b"BT /F1 12 Tf ", b"(Hi) Tj ET");
    let bytes = flate_text_pdf(&compressed);
    let out =
        pdfmd::convert_pdf_to_markdown(&bytes, &pdfmd::ConvertOptions::default()).expect("convert");
    assert!(out.markdown.contains("Hi"));
}

#[test]
fn tolerates_truncated_stored_flate_content_streams() {
    for raw in [
        &[0x01][..],
        &[0x01, 0x00][..],
        &[0x01, 0x05, 0x00, 0xFA, 0xFF, b'A', b'B'][..],
    ] {
        let mut compressed = vec![0x78, 0x01];
        compressed.extend_from_slice(raw);
        compressed.extend_from_slice(&[0, 0, 0, 1]);
        let bytes = flate_text_pdf(&compressed);
        let out = pdfmd::convert_pdf_to_markdown(&bytes, &pdfmd::ConvertOptions::default())
            .expect("convert");
        assert!(out.markdown.trim().is_empty());
    }
}

// ---- CLI binary ------------------------------------------------------------

#[test]
fn cli_writes_markdown_to_file() {
    let tmp = tempdir();
    let out = tmp.join("out.md");
    assert_cli_ok([reference_pdf().into(), "-o".into(), out.clone().into()]);
    assert!(!std::fs::read_to_string(&out)
        .expect("read output")
        .is_empty());
}

#[test]
fn cli_converts_a_file_after_end_of_options() {
    assert!(!assert_cli_ok(["--".into(), reference_pdf().into()]).is_empty());
}

#[test]
fn cli_converts_a_dash_prefixed_file_after_end_of_options() {
    let tmp = tempdir();
    std::fs::copy(reference_pdf(), tmp.join("-dash.pdf")).expect("copy fixture");
    let output = Command::new(binary())
        .current_dir(&tmp)
        .args(["--", "-dash.pdf"])
        .output()
        .expect("spawn");
    std::fs::remove_dir_all(tmp).expect("remove temporary fixture");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!output.stdout.is_empty());
}

#[test]
fn cli_rejects_extra_inputs_after_end_of_options() {
    assert_cli_error(
        ["--", "a.pdf", "b.pdf"].map(OsString::from),
        "unexpected positional argument: b.pdf",
    );
}

#[test]
fn cli_converts_multi_block_stored_flate_pdf() {
    let tmp = tempdir();
    let input = tmp.join("multi-block.pdf");
    let out = tmp.join("out.md");
    let pdf = flate_text_pdf(&zlib_two_stored_blocks(b"BT /F1 12 Tf ", b"(Hi) Tj ET"));
    std::fs::write(&input, pdf).unwrap();

    assert_cli_ok([input.into(), "-o".into(), out.clone().into()]);
    assert!(std::fs::read_to_string(&out).unwrap().contains("Hi"));
}

#[test]
fn cli_streams_from_stdin_to_stdout() {
    let bytes = std::fs::read(reference_pdf()).expect("read fixture");
    for args in [&["-"][..], &["--", "-"][..]] {
        let mut child = Command::new(binary())
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("spawn");
        use std::io::Write;
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(&bytes)
            .expect("write stdin");
        let output = child.wait_with_output().expect("wait");
        assert!(output.status.success());
        assert!(!output.stdout.is_empty());
    }
}

#[cfg(unix)]
#[test]
fn cli_reports_stdout_write_error_when_pipe_is_closed() {
    // Windows pipe-close timing can let the child write before the parent
    // observes the closed reader; Unix gives us the deterministic error.
    let mut child = Command::new(binary())
        .arg(reference_pdf())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn");
    drop(child.stdout.take());
    let output = child.wait_with_output().expect("wait");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("failed to write to stdout"));
}

#[test]
fn cli_url_input_reports_fetch_errors() {
    let url = "http://127.0.0.1:1/pdfmd-nope.pdf";
    assert_cli_error([url.into()], "fetch failed");
    assert_cli_error([url.into()], "127.0.0.1");
}

#[cfg(unix)]
#[test]
fn cli_url_input_reports_missing_curl() {
    // Windows searches system directories for executables even with PATH
    // cleared, so this subprocess-only assertion is Unix-specific.
    let output = Command::new(binary())
        .arg("http://example.invalid/pdfmd-nope.pdf")
        .env("PATH", "")
        .output()
        .expect("spawn");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("could not run `curl`"));
}

#[test]
fn cli_extract_images_reports_write_error() {
    let tmp = tempdir();
    let blocker = tmp.join("not-a-dir");
    std::fs::write(&blocker, b"file").unwrap();
    assert_cli_error(
        [
            reference_pdf().into(),
            "--extract-images".into(),
            blocker.into(),
            "-o".into(),
            tmp.join("out.md").into(),
        ],
        "failed to write images",
    );
}

#[cfg(unix)]
#[test]
fn cli_extract_images_rejects_non_utf8_path() {
    use std::os::unix::ffi::OsStringExt;

    assert_cli_error(
        [
            reference_pdf().into(),
            "--extract-images".into(),
            OsString::from_vec(vec![0xFF]),
        ],
        "must be valid UTF-8",
    );
}

#[cfg(unix)]
#[test]
fn cli_handles_non_utf8_positional_args_without_panicking() {
    use std::os::unix::ffi::OsStringExt;

    let bad_path = OsString::from_vec(vec![0xFF]);
    assert_cli_error([bad_path.clone()], "failed to read");
    assert_cli_error([reference_pdf().into(), bad_path], "unexpected positional");
}

#[test]
fn cli_help_exits_clean() {
    let help = assert_cli_ok(["--help".into()]);
    assert!(help.contains("USAGE"));
    assert!(help.contains("JPEG 2000"));
    assert!(help.contains("PNG"));
    assert!(help.contains("--pages"));
    assert_cli_ok(["-h".into()]);
}

#[test]
fn cli_pages_selects_a_subset_and_rejects_out_of_range() {
    let tmp = tempdir();
    let input = tmp.join("mixed.pdf");
    std::fs::write(&input, text_then_blank_pdf()).unwrap();

    let selected = assert_cli_ok([input.clone().into(), "--pages".into(), "1".into()]);
    assert!(selected.contains("Hello"));

    let equals = assert_cli_ok([input.clone().into(), "--pages=1,3".into()]);
    assert!(equals.contains("Hello"));

    let output = run_cli([input.clone().into(), "--pages".into(), "2-3".into()]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("warning: no text extracted from pages 2-3"),
        "{stderr}"
    );

    assert_cli_error([input.into(), "--pages".into(), "9".into()], "out of range");
    assert_cli_error(
        [reference_pdf().into(), "--pages".into()],
        "missing value for --pages",
    );
}

#[cfg(unix)]
#[test]
fn cli_pages_rejects_non_utf8_value() {
    use std::os::unix::ffi::OsStringExt;

    assert_cli_error(
        [
            reference_pdf().into(),
            "--pages".into(),
            OsString::from_vec(vec![0xFF]),
        ],
        "must be valid UTF-8",
    );
}

#[test]
fn cli_version_prints_pkg_version() {
    assert!(assert_cli_ok(["--version".into()]).starts_with("pdfmd "));
    assert_cli_ok(["-V".into()]);
}

#[test]
fn cli_extract_images_escapes_directory_with_spaces() {
    let tmp = tempdir();
    let input = tmp.join("image.pdf");
    std::fs::write(&input, painted_jpeg_pdf()).unwrap();
    let figs = tmp.join("my figures");
    let markdown = assert_cli_ok([input.into(), "--extract-images".into(), figs.clone().into()]);
    // The rewrite always joins with `/`. A space forces the angle-bracket
    // form; Windows paths also pick up escaped backslashes inside it.
    assert!(
        markdown.contains("![](<") && markdown.contains("my figures/img-001.jpg>"),
        "markdown lacked an escaped image destination: {markdown}"
    );
    assert!(figs.join("img-001.jpg").is_file());
}

#[test]
fn cli_extract_images_creates_directory() {
    let tmp = tempdir();
    let figs = tmp.join("figs");
    assert_cli_ok([
        reference_pdf().into(),
        "--page-breaks".into(),
        "--extract-images".into(),
        figs.clone().into(),
        "-o".into(),
        tmp.join("out.md").into(),
    ]);
    assert!(figs.exists());
    // Equals-form should work too.
    assert_cli_ok([
        reference_pdf().into(),
        format!("--output={}", tmp.join("out2.md").display()).into(),
        format!("--extract-images={}", figs.display()).into(),
    ]);
}

#[test]
fn cli_rejects_malformed_invocations() {
    assert_cli_error([], "missing");
    assert_cli_error(["--no-such-flag".into()], "unknown flag");
    assert_cli_error(["-o".into()], "missing value for --output");
    assert_cli_error(
        ["--extract-images".into()],
        "missing value for --extract-images",
    );
    assert_cli_error(
        [reference_pdf().into(), "also-this.pdf".into()],
        "unexpected positional",
    );
}

#[test]
fn cli_propagates_io_error_for_missing_file() {
    assert_cli_error(["/definitely/does/not/exist.pdf".into()], "failed to read");
}

#[test]
fn cli_reports_output_write_error_for_unwritable_path() {
    let tmp = tempdir();
    let out_dir = tmp.join("out.md");
    std::fs::create_dir(&out_dir).unwrap();
    assert_cli_error(
        [reference_pdf().into(), "-o".into(), out_dir.into()],
        "failed to write",
    );
}

#[test]
fn cli_propagates_pdf_error_for_garbage_input() {
    let path = tempdir().join("not.pdf");
    std::fs::write(&path, b"not even close").unwrap();
    assert_cli_error([path.into()], "does not look like a PDF");
}

#[test]
fn cli_warns_on_stderr_for_pages_with_no_text_and_leaves_stdout_alone() {
    let tmp = tempdir();
    let input = tmp.join("mixed.pdf");
    std::fs::write(&input, text_then_blank_pdf()).unwrap();
    let output = run_cli([input.into()]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stdout.contains("Hello"));
    assert!(!stdout.contains("warning"));
    assert!(
        stderr.contains(
            "warning: no text extracted from pages 2-3 \
             (no text layer; scanned or image-only PDFs produce no text)"
        ),
        "{stderr}"
    );
}

#[test]
fn cli_stays_quiet_when_every_page_has_text() {
    let tmp = tempdir();
    let input = tmp.join("text.pdf");
    let pdf = flate_text_pdf(&zlib_stored(b"BT /F1 12 Tf (Hi) Tj ET"));
    std::fs::write(&input, pdf).unwrap();
    let output = run_cli([input.into()]);
    assert!(output.status.success());
    assert!(!String::from_utf8_lossy(&output.stderr).contains("no text extracted"));
    assert!(String::from_utf8_lossy(&output.stdout).contains("Hi"));
}

// ---- Tiny private tempdir helper (no extra dependency) --------------------

fn tempdir() -> PathBuf {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let p = std::env::temp_dir().join(format!("pdfmd-tests-{nanos}-{}", std::process::id()));
    std::fs::create_dir_all(&p).expect("mk tempdir");
    p
}

fn build_xref_pdf(body: &[u8]) -> Vec<u8> {
    let mut out = body.to_vec();
    let xref_offset = out.len();
    let mut found: Vec<(u32, usize)> = Vec::new();
    for n in 1u32..200 {
        let needle = format!("{n} 0 obj");
        if let Some(off) = (0..=out.len().saturating_sub(needle.len()))
            .find(|&i| out[i..i + needle.len()] == *needle.as_bytes())
        {
            found.push((n, off));
        }
    }

    let max = found.iter().map(|(n, _)| *n).max().unwrap_or(0);
    let mut xref = String::from("xref\n");
    xref.push_str(&format!("0 {}\n", max + 1));
    xref.push_str("0000000000 65535 f \n");
    for n in 1..=max {
        match found.iter().find(|(m, _)| *m == n) {
            Some((_, off)) => xref.push_str(&format!("{off:010} 00000 n \n")),
            None => xref.push_str("0000000000 00000 f \n"),
        }
    }
    xref.push_str(&format!(
        "trailer <</Size {}/Root 1 0 R>>\nstartxref\n{xref_offset}\n%%EOF\n",
        max + 1
    ));
    out.extend_from_slice(xref.as_bytes());
    out
}

#[test]
fn preserves_shifted_digits_but_leaves_baseline_numbers_alone() {
    let content = "BT /F1 12 Tf 20 100 Td (Value 10) Tj q /F1 8 Tf 4 Ts (20) Tj Q \
        /F1 12 Tf ( and H) Tj /F1 8 Tf -3 Ts (2) Tj \
        /F1 12 Tf 0 Ts (O in 20) Tj /F1 8 Tf (26) Tj ET";
    let body = format!(
        "%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<</Font<</F1 4 0 R>>>>/MediaBox[0 0 300 200]/Contents 5 0 R>> endobj
4 0 obj <</Type/Font/Subtype/Type1/BaseFont/Helvetica>> endobj
5 0 obj <</Length {}>>
stream
{content}
endstream
endobj
",
        content.len()
    );
    let pdf = build_xref_pdf(body.as_bytes());
    let md = pdfmd::convert_pdf_to_markdown(&pdf, &Default::default())
        .unwrap()
        .markdown;
    assert!(
        md.contains("Value 10<sup>20</sup> and H<sub>2</sub>O in 2026"),
        "{md}"
    );
}

fn painted_jpeg_pdf() -> Vec<u8> {
    let paint = b"/Im1 Do";
    let mut body = format!(
        "\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<</XObject<</Im1 4 0 R>>>>/MediaBox[0 0 200 200]/Contents 5 0 R>> endobj
4 0 obj <</Type/XObject/Subtype/Image/Filter/DCTDecode/Length 3>>
stream
JPG
endstream
endobj
5 0 obj <</Length {}>>
stream
",
        paint.len()
    )
    .into_bytes();
    body.extend_from_slice(paint);
    body.extend_from_slice(b"\nendstream\nendobj\n");
    build_xref_pdf(&body)
}

#[test]
fn tex_style_subscript_drop_is_recovered() {
    // 1.636 / 10.91 ≈ 0.14996 em, the rounded TeX drop that sample.pdf uses.
    let content = "BT /F1 10.91 Tf 20 100 Td (The LLM) Tj \
        /F1 7.97 Tf -1.636 Ts (gen) Tj \
        /F1 10.91 Tf 0 Ts ( model is ready.) Tj ET";
    let body = format!(
        "%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<</Font<</F1 4 0 R>>>>/MediaBox[0 0 300 200]/Contents 5 0 R>> endobj
4 0 obj <</Type/Font/Subtype/Type1/BaseFont/Helvetica>> endobj
5 0 obj <</Length {}>>
stream
{content}
endstream
endobj
",
        content.len()
    );
    let pdf = build_xref_pdf(body.as_bytes());
    let md = pdfmd::convert_pdf_to_markdown(&pdf, &Default::default())
        .unwrap()
        .markdown;
    assert!(md.contains("LLM<sub>gen</sub> model is ready."), "{md}");
}

#[test]
fn sample_pdf_recovers_tex_subscripts_consistently() {
    let bytes = std::fs::read(reference_pdf()).expect("read fixture");
    let md = pdfmd::convert_pdf_to_markdown(&bytes, &Default::default())
        .unwrap()
        .markdown;
    assert!(
        md.contains("large language model LLM<sub>gen</sub>"),
        "{md}"
    );
    assert!(
        md.contains("LLM<sub>gen</sub>:") || md.contains("from LLM<sub>gen</sub>"),
        "{md}"
    );
    assert!(
        md.contains("(r<sub>1</sub>, a<sub>1</sub>), . . . (r<sub>n</sub>, a<sub>n</sub>) ∼ LLM<sub>gen</sub>(q)"),
        "{md}"
    );
    assert!(
        md.contains(
            "P = {(r<sub>1</sub>, a<sub>1</sub>), . . . (r<sub>n</sub>, a<sub>n</sub>)} (2)"
        ),
        "{md}"
    );
    assert!(md.contains("V<sub>1</sub> and V<sub>2</sub>"), "{md}");
    assert!(
        md.contains("V<sub>1</sub> and V<sub>2</sub> are clustered together if dist(V<sub>1</sub>, V<sub>2</sub>)"),
        "{md}"
    );
    assert!(md.contains("LLM<sub>critic</sub>"), "{md}");
    assert!(md.contains("Emb(r<sub>i</sub>) ∈ R<sup>d</sup>"), "{md}");
    assert!(md.contains("Base LLM (LLM<sub>gen</sub>)"), "{md}");
    assert!(
        md.contains("Confidence Scoring LLM (LLM<sub>critic</sub>)"),
        "{md}"
    );
    assert!(!md.contains("LLMgen"), "{md}");
    assert!(!md.contains("LLMcritic"), "{md}");
    assert!(!md.contains("dist(V1, V2)"), "{md}");
    // Same-baseline numerals and ordinary LLM mentions stay flat.
    assert!(md.contains("2022"), "{md}");
    assert!(md.contains("sampled from an LLM and"), "{md}");
    assert!(
        md.contains("5.660(-71.72%)"),
        "table percentages must not become scripts:\n{md}"
    );
}

fn text_then_blank_pdf() -> Vec<u8> {
    let content = b"BT /F1 12 Tf (Hello) Tj ET";
    let mut body = format!(
        "\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R 4 0 R 6 0 R]/Count 3>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<</Font<</F1 5 0 R>>>>/MediaBox[0 0 200 200]/Contents 7 0 R>> endobj
4 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 200 200]>> endobj
5 0 obj <</Type/Font/Subtype/Type1/BaseFont/Helvetica>> endobj
6 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 200 200]>> endobj
7 0 obj <</Length {}>>
stream
",
        content.len()
    )
    .into_bytes();
    body.extend_from_slice(content);
    body.extend_from_slice(b"\nendstream\nendobj\n");
    build_xref_pdf(&body)
}

fn flate_text_pdf(compressed: &[u8]) -> Vec<u8> {
    let mut body = b"\
%PDF-1.4
1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
3 0 obj <</Type/Page/Parent 2 0 R/Resources<</Font<</F1 5 0 R>>>>/MediaBox[0 0 1 1]/Contents 4 0 R>> endobj
4 0 obj <</Filter/FlateDecode/Length "
        .to_vec();
    body.extend_from_slice(compressed.len().to_string().as_bytes());
    body.extend_from_slice(b">>\nstream\n");
    body.extend_from_slice(compressed);
    body.extend_from_slice(
        b"\nendstream\nendobj\n5 0 obj <</Type/Font/Subtype/Type1/BaseFont/Helvetica>> endobj\n",
    );
    build_xref_pdf(&body)
}

fn zlib_stored(payload: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    push_stored_block(&mut out, true, payload);
    out.extend_from_slice(&[0, 0, 0, 1]);
    out
}

fn zlib_two_stored_blocks(first: &[u8], second: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    push_stored_block(&mut out, false, first);
    push_stored_block(&mut out, true, second);
    out.extend_from_slice(&[0, 0, 0, 1]);
    out
}

fn push_stored_block(out: &mut Vec<u8>, final_block: bool, payload: &[u8]) {
    assert!(payload.len() <= u16::MAX as usize);
    let len = payload.len() as u16;
    out.push(u8::from(final_block));
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&(!len).to_le_bytes());
    out.extend_from_slice(payload);
}
