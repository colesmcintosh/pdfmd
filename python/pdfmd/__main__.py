"""Command line front end: ``python -m pdfmd``, and the ``pdfmd`` script.

Mirrors the Rust CLI's flags over the same shared library, so a wheel is
usable from a shell without a Rust toolchain. The one difference is how
URLs are fetched: the crate shells out to ``curl`` to stay dependency
free, while here ``urllib`` is already in the standard library.
"""

from __future__ import annotations

import argparse
import sys
import urllib.error
import urllib.parse
import urllib.request
from email.message import Message
from pathlib import Path
from typing import Any, BinaryIO, List, Optional

from . import PdfError, __version__, convert

USAGE = "pdfmd [OPTIONS] <INPUT>"

# Match the Rust CLI's curl flags: 120s, 10 redirects, 2 GiB. The size cap
# is well above hundred-megabyte documents (VISION.md) and the CLI already
# holds the whole file in memory.
_FETCH_TIMEOUT_SECS = 120
_FETCH_MAX_REDIRECTS = 10
_FETCH_MAX_BYTES = 2 * 1024 * 1024 * 1024
_FETCH_CHUNK = 1024 * 1024


def _parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="pdfmd",
        usage=USAGE,
        description="Convert PDF documents to Markdown.",
    )
    parser.add_argument(
        "input",
        metavar="INPUT",
        help='path to the input PDF, an http(s):// URL, or "-" for stdin (http/https only). '
        'Put -- before a filename starting with a dash, e.g. pdfmd -- -report.pdf',
    )
    parser.add_argument(
        "-o",
        "--output",
        metavar="FILE",
        help="write Markdown to FILE instead of stdout",
    )
    parser.add_argument(
        "--page-breaks",
        action="store_true",
        help="insert `---` between PDF pages",
    )
    parser.add_argument(
        "--extract-images",
        metavar="DIR",
        help="save supported embedded images into DIR and reference them inline",
    )
    parser.add_argument(
        "--pages",
        metavar="SPEC",
        help="convert only these 1-based pages (e.g. 3, 3-5, 7-, or 1,3-5)",
    )
    parser.add_argument(
        "-V",
        "--version",
        action="version",
        version=f"pdfmd {__version__}",
    )
    return parser


def _empty_page_warning(pages: List[int]) -> Optional[str]:
    """Match the Rust CLI's stderr line. ``None`` when every page had text."""
    if not pages:
        return None
    ordered = sorted(set(pages))
    parts: List[str] = []
    index = 0
    while index < len(ordered):
        start = ordered[index]
        end = start
        while index + 1 < len(ordered) and ordered[index + 1] == end + 1:
            index += 1
            end = ordered[index]
        parts.append(str(start) if start == end else f"{start}-{end}")
        index += 1
    noun = "page" if len(ordered) == 1 else "pages"
    listed = ", ".join(parts)
    return (
        f"warning: no text extracted from {noun} {listed} "
        "(no text layer; scanned or image-only PDFs produce no text)"
    )


class _HttpHttpsRedirectHandler(urllib.request.HTTPRedirectHandler):
    """Follow redirects only onto http/https, with a bounded hop count.

    CPython already refuses ``file://`` redirects, but still allows
    ``ftp://``. Tighten that to http/https so a Location header cannot
    jump to another scheme urllib knows how to open.
    """

    max_redirections = _FETCH_MAX_REDIRECTS

    def http_error_302(
        self,
        req: urllib.request.Request,
        fp: Any,
        code: int,
        msg: str,
        headers: Message,
    ) -> Any:
        location = headers.get("location") or headers.get("uri")
        if location is not None:
            scheme = urllib.parse.urlparse(location).scheme.lower()
            if scheme not in ("http", "https", ""):
                raise urllib.error.HTTPError(
                    location,
                    code,
                    f"{msg} - Redirection to url '{location}' is not allowed",
                    headers,
                    fp,
                )
        return super().http_error_302(req, fp, code, msg, headers)

    http_error_301 = http_error_302
    http_error_303 = http_error_302
    http_error_307 = http_error_302
    http_error_308 = http_error_302


def _url_opener() -> urllib.request.OpenerDirector:
    # HTTP/HTTPS only: no FileHandler, FTPHandler, or DataHandler. Proxy
    # support stays so HTTP_PROXY/HTTPS_PROXY still work.
    opener = urllib.request.OpenerDirector()
    for handler in (
        urllib.request.ProxyHandler(),
        urllib.request.UnknownHandler(),
        urllib.request.HTTPHandler(),
        urllib.request.HTTPDefaultErrorHandler(),
        _HttpHttpsRedirectHandler(),
        urllib.request.HTTPSHandler(),
        urllib.request.HTTPErrorProcessor(),
    ):
        opener.add_handler(handler)
    return opener


def _read_capped(response: object, limit: int) -> bytes:
    headers = getattr(response, "headers", None)
    if headers is not None:
        raw_length = headers.get("Content-Length")
        if raw_length is not None:
            try:
                if int(raw_length) > limit:
                    raise OSError(f"download exceeds the {limit}-byte size limit")
            except ValueError:
                pass
    chunks: List[bytes] = []
    total = 0
    read = getattr(response, "read")
    while True:
        chunk = read(min(_FETCH_CHUNK, limit - total + 1))
        if not isinstance(chunk, bytes):
            raise OSError("URL did not return bytes")
        if not chunk:
            break
        total += len(chunk)
        if total > limit:
            raise OSError(f"download exceeds the {limit}-byte size limit")
        chunks.append(chunk)
    return b"".join(chunks)


def _fetch_url(
    url: str,
    opener: Optional[object] = None,
    timeout: Optional[float] = None,
) -> bytes:
    if not url.startswith(("http://", "https://")):
        raise OSError(f"only http(s) URLs can be fetched: {url}")
    if opener is None:
        opener = _url_opener()
    if timeout is None:
        timeout = _FETCH_TIMEOUT_SECS
    open_url = getattr(opener, "open")
    with open_url(url, timeout=timeout) as response:
        return _read_capped(response, _FETCH_MAX_BYTES)


def _read(source: str, stdin: BinaryIO) -> bytes:
    if source == "-":
        return stdin.read()
    if source.startswith(("http://", "https://")):
        return _fetch_url(source)
    return Path(source).read_bytes()


def main(
    argv: Optional[List[str]] = None,
    stdin: Optional[BinaryIO] = None,
    stdout: Optional[BinaryIO] = None,
) -> int:
    """Run one conversion. Returns the process exit code.

    The streams are arguments so the tests can drive this without
    replacing the real stdin and stdout.
    """
    args = _parser().parse_args(argv)
    stdin = stdin if stdin is not None else sys.stdin.buffer
    stdout = stdout if stdout is not None else sys.stdout.buffer

    try:
        data = _read(args.input, stdin)
    except OSError as e:
        print(f"error: failed to read {args.input}: {e}", file=sys.stderr)
        return 1

    try:
        result = convert(
            data,
            page_breaks=args.page_breaks,
            image_dir=args.extract_images,
            pages=args.pages,
        )
    except PdfError as e:
        print(f"error: {e}", file=sys.stderr)
        return 1

    warning = _empty_page_warning(result.empty_pages)
    if warning:
        print(warning, file=sys.stderr)

    try:
        if args.extract_images:
            result.write_images(args.extract_images)
        if args.output:
            Path(args.output).write_text(result.markdown, encoding="utf-8")
        else:
            stdout.write(result.markdown.encode("utf-8"))
    except OSError as e:
        print(f"error: failed to write output: {e}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":  # pragma: no cover - exercised as a subprocess
    raise SystemExit(main())
