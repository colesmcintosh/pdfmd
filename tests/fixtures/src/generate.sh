#!/bin/sh
# Rebuild tests/fixtures/*.pdf from the sources in this directory.
# Requires: LibreOffice Writer, XeLaTeX with xeCJK, pdfLaTeX, qpdf,
# and the Noto Serif CJK SC family (fonts-noto-cjk).
set -eu

SRC=$(CDPATH= cd -- "$(dirname "$0")" && pwd)
OUT=$(CDPATH= cd -- "$SRC/.." && pwd)
WORKDIR=$(mktemp -d)
trap 'rm -rf "$WORKDIR"' EXIT

need() {
  command -v "$1" >/dev/null 2>&1 || {
    echo "missing required tool: $1" >&2
    exit 1
  }
}

need soffice
need xelatex
need pdflatex
need qpdf
need kpsewhich
kpsewhich xeCJK.sty >/dev/null

odt_to_pdf() {
  name=$1
  cp "$SRC/$name.odt" "$WORKDIR/"
  (
    cd "$WORKDIR"
    soffice --headless --norestore --convert-to \
      'pdf:writer_pdf_Export:{"UseTaggedPDF":{"type":"boolean","value":"true"}}' \
      "$name.odt"
  )
}

odt_to_pdf tagged-structure
odt_to_pdf nested-lists

(
  cd "$WORKDIR"
  cp "$SRC/cjk-tounicode.tex" .
  xelatex -interaction=nonstopmode -halt-on-error cjk-tounicode.tex >/dev/null
)

(
  cd "$WORKDIR"
  cp "$SRC/table-footnotes.tex" .
  pdflatex -interaction=nonstopmode -halt-on-error table-footnotes.tex >/dev/null
)

for name in tagged-structure cjk-tounicode nested-lists table-footnotes; do
  qpdf --deterministic-id "$WORKDIR/$name.pdf" "$OUT/$name.pdf"
  echo "wrote $OUT/$name.pdf ($(wc -c < "$OUT/$name.pdf") bytes)"
done
