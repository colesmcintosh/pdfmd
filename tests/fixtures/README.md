# Test fixtures

These PDFs are committed so `cargo test` can convert real producer output
without LaTeX or LibreOffice on the machine. `.gitignore` allows only
`tests/fixtures/*.pdf`. Rebuild them with `tests/fixtures/src/generate.sh`
when the sources change. Regenerated files are not byte-identical: producers
stamp creation dates, and subset font names can change. The quality tests
read the committed PDFs.

All new fixtures were generated in-tree from original sources. They are
released under the same MIT license as this repository. Embedded fonts keep
their own licenses (SIL Open Font License for Liberation, Noto, and Latin
Modern; Knuth's Computer Modern license for the pdfLaTeX faces).

## `sample.pdf`

Existing arXiv paper used as the long-form regression document.

- Origin: arXiv:2605.08070, "VecCISC: Improving Confidence-Informed
  Self-Consistency with Reasoning Trace Clustering and Candidate Answer
  Selection"
- License: [CC BY 4.0](http://creativecommons.org/licenses/by/4.0/)
- Size: about 1.1 MB, 8 pages
- Covers: two-column academic layout, booktabs tables, Unicode bullets,
  rotated margin stamp, running headers

## `tagged-structure.pdf`

Tagged PDF with headings, lists, and a ruled table.

- Origin: original HTML, imported into LibreOffice Writer, exported as
  tagged PDF
- Sources: `src/tagged-structure.html`, `src/tagged-structure.odt`
- Generator:

  ```sh
  soffice --headless --convert-to odt tagged-structure.html
  soffice --headless --convert-to \
    'pdf:writer_pdf_Export:{"UseTaggedPDF":{"type":"boolean","value":"true"}}' \
    tagged-structure.odt
  qpdf --deterministic-id tagged-structure.pdf tagged-structure.pdf
  ```

- Producer: LibreOffice 24.2
- License: MIT (fixture text and layout)
- Size: about 43 KB, 1 page
- Covers: `/StructTreeRoot`, LibreOffice `/S /Heading 1` role names,
  `/RoleMap`, tagged lists and table cells, Liberation/Noto TrueType fonts

## `cjk-tounicode.pdf`

Type 0 CID fonts with Identity-H encoding and ToUnicode CMaps, including
Simplified Chinese.

- Origin: original XeLaTeX document
- Source: `src/cjk-tounicode.tex`
- Generator: `xelatex cjk-tounicode.tex`
- Producer: XeTeX / xdvipdfmx
- Fonts: Noto Serif CJK (SIL OFL 1.1) and Latin Modern (GUST Font License)
- License: MIT (fixture text)
- Size: about 22 KB, 1 page
- Covers: `/Subtype /Type0`, `/Encoding /Identity-H`, `/ToUnicode`, mixed
  CJK and Latin text

## `nested-lists.pdf`

Three-level bullet list and a nested numbered list.

- Origin: original HTML, imported into LibreOffice Writer, exported as PDF
- Sources: `src/nested-lists.html`, `src/nested-lists.odt`
- Generator: same LibreOffice tagged-PDF export as `tagged-structure.pdf`
- Producer: LibreOffice 24.2
- License: MIT (fixture text and layout)
- Size: about 29 KB, 1 page
- Covers: nested list indentation, Unicode bullets, restarted nested
  numbering

## `table-footnotes.pdf`

A simple ruled table, superscript footnote markers, and footnote bodies.

- Origin: original pdfLaTeX document
- Source: `src/table-footnotes.tex`
- Generator: `pdflatex table-footnotes.tex`
- Producer: pdfTeX 1.40.25
- Fonts: Computer Modern (Knuth / AMS license, redistributable)
- License: MIT (fixture text)
- Size: about 59 KB, 1 page
- Covers: pdfLaTeX ruled tabular, `<sup>` footnote markers, footnote text
  at the page foot
