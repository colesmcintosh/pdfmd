"""Convert PDF documents into Markdown.

Python bindings for the ``pdfmd`` Rust crate, over its C ABI:

    >>> import pdfmd
    >>> result = pdfmd.convert_file("paper.pdf")
    >>> print(result.markdown)

:func:`convert_many` converts a whole batch on a thread pool, and
``python -m pdfmd`` (or the ``pdfmd`` script an installed wheel puts on
PATH) runs the same conversion from a shell.

Images are extracted only when ``image_dir`` is given. That value is the
directory the Markdown links point at; writing the files is the caller's
job, either directly or with :meth:`ConvertResult.write_images`.
"""

from __future__ import annotations

import concurrent.futures
import ctypes
import os
from pathlib import Path
from typing import Any, Iterable, Iterator, List, Optional, Union

from . import _binding

__all__ = [
    "ConvertResult",
    "Image",
    "PdfError",
    "convert",
    "convert_file",
    "convert_many",
    "library_path",
    "__version__",
]

StrPath = Union[str, os.PathLike[str]]
Data = Union[bytes, bytearray, memoryview]
Source = Union[StrPath, Data]
"""One input to :func:`convert_many`: a path, or the bytes of a PDF."""


class PdfError(Exception):
    """Raised when a PDF cannot be converted.

    Mirrors the crate's single error type: malformed files, unsupported
    filters (``LZWDecode``), and encrypted documents all arrive here.
    """


class Image:
    """One image extracted from the PDF, ready to be written to disk."""

    __slots__ = ("filename", "data")

    filename: str
    """``img-NNN.ext``, matching the link already in the Markdown."""
    data: bytes
    """Encoded file bytes — JPEG, JPEG 2000, or PNG."""

    def __init__(self, filename: str, data: bytes) -> None:
        self.filename = filename
        self.data = data

    def __repr__(self) -> str:
        return f"Image(filename={self.filename!r}, {len(self.data)} bytes)"


class ConvertResult:
    """Markdown plus any images extracted alongside it.

    ``empty_pages`` is the 1-based list of pages that yielded no text
    (typical of a scan). Those pages add no text to ``markdown``. An
    image link is still present when ``image_dir`` was set. Numbers are
    original document pages even when ``pages`` skipped others.
    ``page_count`` is the document's total page count.
    """

    __slots__ = ("markdown", "images", "empty_pages", "page_count")

    markdown: str
    images: List[Image]
    empty_pages: List[int]
    page_count: int

    def __init__(
        self,
        markdown: str,
        images: List[Image],
        empty_pages: Optional[List[int]] = None,
        page_count: int = 0,
    ) -> None:
        self.markdown = markdown
        self.images = images
        self.empty_pages = list(empty_pages or [])
        self.page_count = page_count

    def __repr__(self) -> str:
        return (
            f"ConvertResult({len(self.markdown)} chars, "
            f"{len(self.images)} images, {len(self.empty_pages)} empty pages, "
            f"{self.page_count} pages)"
        )

    def write_images(self, directory: StrPath) -> List[Path]:
        """Write every extracted image into ``directory``, creating it.

        Pass the same directory given as ``image_dir`` (or a path ending in
        it) so the links in the Markdown resolve.
        """
        target = Path(directory)
        target.mkdir(parents=True, exist_ok=True)
        written: List[Path] = []
        for image in self.images:
            path = target / image.filename
            path.write_bytes(image.data)
            written.append(path)
        return written


def library_path() -> Path:
    """Path of the shared library backing these bindings."""
    return _binding.library_path()


def _buffer(pointer: Any, length: int) -> bytes:
    return ctypes.string_at(pointer, length) if length else b""


def convert(
    data: Data,
    *,
    page_breaks: bool = False,
    image_dir: Optional[str] = None,
    pages: Optional[str] = None,
) -> ConvertResult:
    """Convert the bytes of a PDF into Markdown.

    ``page_breaks`` inserts a ``---`` rule between pages. ``image_dir`` is
    the directory name embedded in ``![](dir/img-NNN.ext)`` links, wrapped as
    ``![](<dir/img-NNN.ext>)`` when CommonMark cannot parse the path bare;
    when it is ``None`` images are ignored entirely. ``pages`` is a 1-based
    selection such as ``3``, ``3-5``, ``7-``, or ``1,3-5``; ``None`` converts
    every page. Out-of-range pages raise :class:`PdfError`. ``empty_pages``
    on the result lists original 1-based pages that had no text layer.
    ``page_count`` is the document total, including skipped pages.
    """
    # `bytes(...)` is a no-op for bytes input, and the cast below hands the
    # pointer over without a second copy of what may be a large file.
    raw = data if isinstance(data, bytes) else bytes(data)
    lib = _binding.library()

    encoded_dir = image_dir.encode("utf-8") if image_dir is not None else None
    encoded_pages = pages.encode("utf-8") if pages is not None else None
    buffer = ctypes.cast(ctypes.c_char_p(raw), ctypes.POINTER(ctypes.c_ubyte))
    result = lib.pdfmd_convert_ex(
        buffer, len(raw), page_breaks, encoded_dir, encoded_pages
    )
    if not result:
        raise PdfError("pdfmd_convert_ex returned no result")

    try:
        payload = result.contents
        if payload.error:
            raise PdfError(_buffer(payload.error, payload.error_len).decode("utf-8"))

        markdown = _buffer(payload.markdown, payload.markdown_len).decode("utf-8")
        images = [
            Image(
                _buffer(image.filename, image.filename_len).decode("utf-8"),
                _buffer(image.bytes, image.bytes_len),
            )
            for image in _image_views(payload)
        ]
        empty_pages = _empty_pages(payload)
        page_count = int(payload.page_count)
    finally:
        lib.pdfmd_result_free(result)

    return ConvertResult(markdown, images, empty_pages, page_count)


def _image_views(payload: "_binding.PdfmdResult") -> Iterator["_binding.PdfmdImage"]:
    for index in range(payload.image_count):
        yield payload.images[index]


def _empty_pages(payload: "_binding.PdfmdResult") -> List[int]:
    count = int(payload.empty_page_count)
    if count == 0 or not payload.empty_pages:
        return []
    return [int(payload.empty_pages[index]) for index in range(count)]


def convert_file(
    path: StrPath,
    *,
    page_breaks: bool = False,
    image_dir: Optional[str] = None,
    pages: Optional[str] = None,
) -> ConvertResult:
    """Read a PDF from disk and convert it. See :func:`convert`."""
    return convert(
        Path(path).read_bytes(),
        page_breaks=page_breaks,
        image_dir=image_dir,
        pages=pages,
    )


def convert_many(
    sources: Iterable[Source],
    *,
    page_breaks: bool = False,
    image_dir: Optional[str] = None,
    pages: Optional[str] = None,
    workers: Optional[int] = None,
) -> List[ConvertResult]:
    """Convert several PDFs at once, returning results in input order.

    Each source is a path or the bytes of a PDF, converted as
    :func:`convert_file` or :func:`convert` would. The work runs on a
    thread pool: the shared library releases the GIL for the length of
    every call, so conversions overlap on all cores instead of queueing
    behind each other.

    ``workers`` defaults to one per CPU, capped at the number of sources.
    A single conversion already fans its pages out across cores, so a
    larger pool mostly helps when the documents are short.

    The first source that fails raises, exactly as converting it alone
    would; the rest of the batch is abandoned.
    """
    if workers is not None and workers < 1:
        raise ValueError(f"workers must be at least 1, got {workers}")

    items = list(sources)
    if not items:
        return []

    def one(source: Source) -> ConvertResult:
        if isinstance(source, (bytes, bytearray, memoryview)):
            return convert(
                source, page_breaks=page_breaks, image_dir=image_dir, pages=pages
            )
        return convert_file(
            source, page_breaks=page_breaks, image_dir=image_dir, pages=pages
        )

    count = min(len(items), workers or (os.cpu_count() or 1))
    if count == 1:
        return [one(item) for item in items]
    with concurrent.futures.ThreadPoolExecutor(max_workers=count) as pool:
        # `map` yields in input order and re-raises the first failure.
        return list(pool.map(one, items))


def _version() -> str:
    raw: object = _binding.library().pdfmd_version()
    if not isinstance(raw, bytes):
        raise OSError("pdfmd_version returned no version")
    return raw.decode("utf-8")


__version__: str
try:
    __version__ = _version()
except (ImportError, OSError):  # pragma: no cover - library missing at import
    __version__ = "unknown"
