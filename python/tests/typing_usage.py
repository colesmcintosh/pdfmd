"""Small downstream usage example for an optional type checker."""

from __future__ import annotations

from pathlib import Path

import pdfmd


def example(data: bytes, path: Path) -> str:
    result: pdfmd.ConvertResult = pdfmd.convert(
        data, page_breaks=True, image_dir="figs", pages="1"
    )
    markdown: str = result.markdown
    images: list[pdfmd.Image] = result.images
    empty: list[int] = result.empty_pages
    count: int = result.page_count
    written: list[Path] = result.write_images("figs")
    if images:
        name: str = images[0].filename
        payload: bytes = images[0].data
        _ = (name, payload, written)
    file_result: pdfmd.ConvertResult = pdfmd.convert_file(path)
    batch: list[pdfmd.ConvertResult] = pdfmd.convert_many(
        [path, data, bytearray(data), memoryview(data)], workers=1
    )
    err: type[pdfmd.PdfError] = pdfmd.PdfError
    lib: Path = pdfmd.library_path()
    version: str = pdfmd.__version__
    _ = (file_result, batch, err, lib, version, empty, count)
    return markdown


try:
    pdfmd.convert(b"not a pdf")
except pdfmd.PdfError as exc:
    message: str = str(exc)
    _ = message
