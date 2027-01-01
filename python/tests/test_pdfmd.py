"""Tests for the ctypes bindings.

Run from the repository root after `cargo build --release`:

    PYTHONPATH=python python3 -m unittest discover -s python/tests
"""

from __future__ import annotations

import concurrent.futures
import contextlib
import http.server
import importlib.util
import io
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import typing
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import pdfmd  # noqa: E402
from pdfmd import _binding, __main__ as cli  # noqa: E402

FIXTURE = Path(__file__).resolve().parents[2] / "tests" / "fixtures" / "sample.pdf"


class ConvertTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.data = FIXTURE.read_bytes()

    def test_converts_bytes_to_markdown(self) -> None:
        result = pdfmd.convert(self.data)
        self.assertIsInstance(result.markdown, str)
        self.assertTrue(result.markdown.startswith("# "))
        self.assertTrue(result.markdown.endswith("\n"))
        self.assertEqual(result.images, [])
        self.assertEqual(result.empty_pages, [])
        self.assertGreater(result.page_count, 0)

    def test_empty_pages_lists_a_page_with_no_text_layer(self) -> None:
        result = pdfmd.convert(_blank_pdf())
        self.assertEqual(result.markdown.strip(), "")
        self.assertEqual(result.empty_pages, [1])

    def test_empty_pages_skip_pages_that_have_text(self) -> None:
        result = pdfmd.convert(_text_then_blank_pdf())
        self.assertIn("Hello", result.markdown)
        self.assertEqual(result.empty_pages, [2, 3])
        self.assertEqual(result.page_count, 3)

    def test_pages_selects_a_subset_and_keeps_original_numbers(self) -> None:
        data = _text_then_blank_pdf()
        text_only = pdfmd.convert(data, pages="1")
        self.assertIn("Hello", text_only.markdown)
        self.assertEqual(text_only.empty_pages, [])
        self.assertEqual(text_only.page_count, 3)

        blanks = pdfmd.convert(data, pages="2-")
        self.assertEqual(blanks.markdown.strip(), "")
        self.assertEqual(blanks.empty_pages, [2, 3])
        self.assertEqual(blanks.page_count, 3)

        with self.assertRaises(pdfmd.PdfError) as caught:
            pdfmd.convert(data, pages="9")
        self.assertIn("out of range", str(caught.exception))

    def test_accepts_bytearray_and_memoryview(self) -> None:
        expected = pdfmd.convert(self.data).markdown
        for payload in (bytearray(self.data), memoryview(self.data)):
            with self.subTest(kind=type(payload).__name__):
                self.assertEqual(pdfmd.convert(payload).markdown, expected)

    def test_convert_file_matches_convert(self) -> None:
        self.assertEqual(
            pdfmd.convert_file(FIXTURE).markdown, pdfmd.convert(self.data).markdown
        )

    def test_convert_file_accepts_a_string_path(self) -> None:
        self.assertTrue(pdfmd.convert_file(str(FIXTURE)).markdown)

    def test_page_breaks_insert_rules(self) -> None:
        self.assertNotIn("\n---\n", pdfmd.convert(self.data).markdown)
        self.assertIn("\n---\n", pdfmd.convert(self.data, page_breaks=True).markdown)

    def test_image_dir_extracts_images_and_rewrites_links(self) -> None:
        result = pdfmd.convert(self.data, image_dir="figs")
        self.assertTrue(result.images)
        for image in result.images:
            self.assertTrue(image.filename.startswith("img-"))
            self.assertTrue(image.data)
            self.assertIn(f"![](figs/{image.filename})", result.markdown)

    def test_image_dir_with_spaces_uses_an_escaped_destination(self) -> None:
        result = pdfmd.convert(self.data, image_dir="my figures")
        self.assertTrue(result.images)
        for image in result.images:
            self.assertIn(f"![](<my figures/{image.filename}>)", result.markdown)

    def test_write_images_creates_the_directory(self) -> None:
        result = pdfmd.convert(self.data, image_dir="figs")
        with tempfile.TemporaryDirectory() as tmp:
            target = Path(tmp) / "nested" / "figs"
            written = result.write_images(target)
            self.assertEqual(len(written), len(result.images))
            for path, image in zip(written, result.images):
                self.assertEqual(path.read_bytes(), image.data)

    def test_write_images_with_no_images_only_creates_the_directory(self) -> None:
        result = pdfmd.convert(self.data)
        with tempfile.TemporaryDirectory() as tmp:
            target = Path(tmp) / "figs"
            self.assertEqual(result.write_images(target), [])
            self.assertTrue(target.is_dir())

    def test_rejects_non_pdf_input(self) -> None:
        with self.assertRaises(pdfmd.PdfError) as caught:
            pdfmd.convert(b"not a pdf at all")
        self.assertIn("does not look like a PDF", str(caught.exception))

    def test_rejects_empty_input(self) -> None:
        with self.assertRaises(pdfmd.PdfError):
            pdfmd.convert(b"")

    def test_rejects_a_missing_file(self) -> None:
        with self.assertRaises(FileNotFoundError):
            pdfmd.convert_file(FIXTURE.with_name("absent.pdf"))

    def test_converts_from_several_threads(self) -> None:
        # ctypes releases the GIL, so these overlap rather than serialize.
        with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool:
            results = list(pool.map(lambda _: pdfmd.convert(self.data), range(4)))
        self.assertEqual(len({r.markdown for r in results}), 1)


class ConvertManyTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.data = FIXTURE.read_bytes()
        cls.expected = pdfmd.convert(cls.data).markdown

    def test_converts_a_batch_in_input_order(self) -> None:
        sources = [FIXTURE, self.data, str(FIXTURE)]
        results = pdfmd.convert_many(sources)
        self.assertEqual([r.markdown for r in results], [self.expected] * 3)

    def test_empty_input_needs_no_workers(self) -> None:
        self.assertEqual(pdfmd.convert_many([]), [])

    def test_a_single_worker_stays_on_this_thread(self) -> None:
        results = pdfmd.convert_many([self.data, self.data], workers=1)
        self.assertEqual([r.markdown for r in results], [self.expected] * 2)

    def test_options_reach_every_conversion(self) -> None:
        results = pdfmd.convert_many(
            [self.data, FIXTURE], page_breaks=True, image_dir="figs"
        )
        for result in results:
            self.assertIn("\n---\n", result.markdown)
            self.assertTrue(result.images)

    def test_pages_reach_every_conversion(self) -> None:
        results = pdfmd.convert_many([self.data, FIXTURE], pages="1")
        for result in results:
            self.assertEqual(result.page_count, pdfmd.convert(self.data).page_count)
            self.assertNotIn("\n---\n", result.markdown)
            self.assertTrue(result.markdown)

    def test_a_bad_source_raises(self) -> None:
        with self.assertRaises(pdfmd.PdfError):
            pdfmd.convert_many([self.data, b"not a pdf at all"])

    def test_rejects_a_worker_count_below_one(self) -> None:
        with self.assertRaises(ValueError):
            pdfmd.convert_many([self.data], workers=0)

    def test_accepts_an_iterator_of_sources(self) -> None:
        results = pdfmd.convert_many(iter([self.data]))
        self.assertEqual(len(results), 1)


class CommandLineTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.data = FIXTURE.read_bytes()

    def run_cli(self, *argv: str, stdin: bytes = b"") -> tuple[int, str, str]:
        """Run the CLI in-process; returns (exit code, stdout, stderr)."""
        out, err = io.BytesIO(), io.StringIO()
        with contextlib.redirect_stderr(err):
            code = cli.main(list(argv), stdin=io.BytesIO(stdin), stdout=out)
        return code, out.getvalue().decode("utf-8"), err.getvalue()

    def test_writes_markdown_to_stdout(self) -> None:
        code, markdown, _ = self.run_cli(str(FIXTURE))
        self.assertEqual(code, 0)
        self.assertEqual(markdown, pdfmd.convert(self.data).markdown)

    def test_dash_prefixed_input_after_end_of_options(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            previous = Path.cwd()
            try:
                os.chdir(directory)
                Path("-dash.pdf").write_bytes(self.data)
                code, markdown, stderr = self.run_cli("--", "-dash.pdf")
            finally:
                os.chdir(previous)
        self.assertEqual(code, 0, stderr)
        self.assertEqual(markdown, pdfmd.convert(self.data).markdown)

    def test_reads_a_pdf_from_stdin(self) -> None:
        code, markdown, _ = self.run_cli("-", stdin=self.data)
        self.assertEqual(code, 0)
        self.assertTrue(markdown.startswith("# "))

    def test_page_breaks_flag(self) -> None:
        _, markdown, _ = self.run_cli(str(FIXTURE), "--page-breaks")
        self.assertIn("\n---\n", markdown)

    def test_pages_flag_selects_a_subset(self) -> None:
        code, markdown, stderr = self.run_cli(
            "-", "--pages", "1", stdin=_text_then_blank_pdf()
        )
        self.assertEqual(code, 0)
        self.assertIn("Hello", markdown)
        self.assertNotIn("no text extracted", stderr)

        code, markdown, stderr = self.run_cli(
            "-", "--pages", "2-3", stdin=_text_then_blank_pdf()
        )
        self.assertEqual(code, 0)
        self.assertEqual(markdown.strip(), "")
        self.assertIn("pages 2-3", stderr)

        code, _, stderr = self.run_cli("-", "--pages", "9", stdin=_text_then_blank_pdf())
        self.assertEqual(code, 1)
        self.assertIn("out of range", stderr)

    def test_output_and_extract_images_write_files(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "out.md"
            figs = Path(tmp) / "figs"
            code, stdout, _ = self.run_cli(
                str(FIXTURE), "-o", str(out), "--extract-images", str(figs)
            )
            self.assertEqual((code, stdout), (0, ""))
            self.assertIn(f"![]({figs}/", out.read_text(encoding="utf-8"))
            self.assertTrue(list(figs.iterdir()))

    def test_extract_images_escapes_a_directory_with_spaces(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "out.md"
            figs = Path(tmp) / "my figures"
            code, stdout, _ = self.run_cli(
                str(FIXTURE), "-o", str(out), "--extract-images", str(figs)
            )
            self.assertEqual((code, stdout), (0, ""))
            markdown = out.read_text(encoding="utf-8")
            self.assertIn("![](<", markdown)
            self.assertIn("my figures/", markdown)
            self.assertTrue(list(figs.iterdir()))

    def test_reports_an_unreadable_input(self) -> None:
        code, stdout, stderr = self.run_cli(str(FIXTURE.with_name("absent.pdf")))
        self.assertEqual((code, stdout), (1, ""))
        self.assertIn("failed to read", stderr)

    def test_reports_a_conversion_failure(self) -> None:
        code, stdout, stderr = self.run_cli("-", stdin=b"not a pdf at all")
        self.assertEqual((code, stdout), (1, ""))
        self.assertIn("does not look like a PDF", stderr)

    def test_reports_an_unwritable_output_path(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            target = Path(tmp) / "missing" / "out.md"
            code, _, stderr = self.run_cli(str(FIXTURE), "-o", str(target))
            self.assertEqual(code, 1)
            self.assertIn("failed to write output", stderr)

    def test_warns_on_stderr_for_pages_with_no_text(self) -> None:
        code, stdout, stderr = self.run_cli("-", stdin=_text_then_blank_pdf())
        self.assertEqual(code, 0)
        self.assertIn("Hello", stdout)
        self.assertNotIn("warning", stdout)
        self.assertEqual(
            stderr.strip(),
            "warning: no text extracted from pages 2-3 "
            "(no text layer; scanned or image-only PDFs produce no text)",
        )

    def test_stays_quiet_when_every_page_has_text(self) -> None:
        code, stdout, stderr = self.run_cli(str(FIXTURE))
        self.assertEqual(code, 0)
        self.assertTrue(stdout)
        self.assertNotIn("no text extracted", stderr)

    def test_empty_page_warning_collapses_ranges(self) -> None:
        self.assertIsNone(cli._empty_page_warning([]))
        self.assertEqual(
            cli._empty_page_warning([2]),
            "warning: no text extracted from page 2 "
            "(no text layer; scanned or image-only PDFs produce no text)",
        )
        self.assertEqual(
            cli._empty_page_warning([5, 3, 4, 1, 3]),
            "warning: no text extracted from pages 1, 3-5 "
            "(no text layer; scanned or image-only PDFs produce no text)",
        )

    def test_version_flag_prints_the_crate_version(self) -> None:
        printed = io.StringIO()
        with contextlib.redirect_stdout(printed):
            with self.assertRaises(SystemExit) as caught:
                self.run_cli("--version")
        self.assertEqual(caught.exception.code, 0)
        self.assertEqual(printed.getvalue().strip(), f"pdfmd {pdfmd.__version__}")


class UrlFetchTests(unittest.TestCase):
    def test_fetch_url_rejects_non_http_schemes(self) -> None:
        with self.assertRaises(OSError) as caught:
            cli._fetch_url("file:///etc/passwd")
        self.assertIn("http", str(caught.exception))
        with self.assertRaises(OSError):
            cli._fetch_url("ftp://example.com/x.pdf")

    def test_fetch_url_passes_a_timeout(self) -> None:
        class _Opener:
            def __init__(self) -> None:
                self.timeout: object = None

            def open(self, url: str, timeout: object = None) -> typing.NoReturn:
                self.timeout = timeout
                raise OSError("stop")

        opener = _Opener()
        with self.assertRaises(OSError):
            cli._fetch_url("https://example.invalid/x.pdf", opener=opener)
        self.assertEqual(opener.timeout, cli._FETCH_TIMEOUT_SECS)

    def test_read_capped_rejects_content_length_over_the_limit(self) -> None:
        response = _FakeResponse(b"abc", content_length="100")
        with self.assertRaises(OSError) as caught:
            cli._read_capped(response, 10)
        self.assertIn("size limit", str(caught.exception))
        self.assertEqual(response.reads, 0)

    def test_read_capped_rejects_a_body_over_the_limit(self) -> None:
        with self.assertRaises(OSError) as caught:
            cli._read_capped(_FakeResponse(b"abcdefghij"), 4)
        self.assertIn("size limit", str(caught.exception))

    def test_read_capped_returns_a_body_within_the_limit(self) -> None:
        self.assertEqual(cli._read_capped(_FakeResponse(b"%PDF-1.4"), 1024), b"%PDF-1.4")

    def test_read_capped_ignores_a_non_numeric_content_length(self) -> None:
        self.assertEqual(
            cli._read_capped(_FakeResponse(b"ok", content_length="n/a"), 1024),
            b"ok",
        )

    def test_fetch_returns_bytes_from_an_http_url(self) -> None:
        with _http_server(_OkHandler) as base:
            self.assertEqual(cli._fetch_url(f"{base}/ok"), b"%PDF-1.4")

    def test_fetch_follows_an_http_redirect(self) -> None:
        with _http_server(_HttpRedirectHandler) as base:
            self.assertEqual(cli._fetch_url(f"{base}/redir"), b"%PDF-1.4")

    def test_fetch_refuses_a_redirect_to_file(self) -> None:
        with _http_server(_FileRedirectHandler) as base:
            with self.assertRaises(OSError) as caught:
                cli._fetch_url(f"{base}/to-file")
            self.assertIn("file://", str(caught.exception).lower())

    def test_fetch_refuses_a_redirect_to_ftp(self) -> None:
        with _http_server(_FtpRedirectHandler) as base:
            with self.assertRaises(OSError) as caught:
                cli._fetch_url(f"{base}/to-ftp")
            self.assertIn("ftp://", str(caught.exception).lower())

    def test_opener_cannot_open_a_file_url(self) -> None:
        with tempfile.NamedTemporaryFile() as handle:
            handle.write(b"%PDF-1.4")
            handle.flush()
            url = Path(handle.name).as_uri()
            with self.assertRaises(OSError):
                cli._url_opener().open(url)

    def test_cli_reports_a_rejected_url_fetch(self) -> None:
        with _http_server(_FileRedirectHandler) as base:
            out, err = io.BytesIO(), io.StringIO()
            with contextlib.redirect_stderr(err):
                code = cli.main(
                    [f"{base}/to-file"], stdin=io.BytesIO(), stdout=out
                )
            self.assertEqual((code, out.getvalue()), (1, b""))
            self.assertIn("failed to read", err.getvalue())


class MetadataTests(unittest.TestCase):
    def test_version_matches_the_crate(self) -> None:
        manifest = FIXTURE.parents[2] / "Cargo.toml"
        version = next(
            line.split('"')[1]
            for line in manifest.read_text().splitlines()
            if line.startswith("version = ")
        )
        self.assertEqual(pdfmd.__version__, version)

    def test_library_path_points_at_a_real_file(self) -> None:
        self.assertTrue(pdfmd.library_path().is_file())

    def test_repr_summarises_results_and_images(self) -> None:
        result = pdfmd.convert(FIXTURE.read_bytes(), image_dir="figs")
        self.assertIn("images", repr(result))
        self.assertIn("bytes", repr(result.images[0]))

    def test_py_typed_marker_ships_with_the_package(self) -> None:
        marker = Path(pdfmd.__file__).resolve().parent / "py.typed"
        self.assertTrue(marker.is_file(), marker)

    def test_public_api_exposes_precise_type_hints(self) -> None:
        convert = typing.get_type_hints(pdfmd.convert)
        self.assertEqual(convert["return"], pdfmd.ConvertResult)
        self.assertEqual(convert["data"], pdfmd.Data)
        self.assertEqual(convert["page_breaks"], bool)
        self.assertEqual(convert["image_dir"], typing.Optional[str])
        self.assertEqual(convert["pages"], typing.Optional[str])

        convert_file = typing.get_type_hints(pdfmd.convert_file)
        self.assertEqual(convert_file["return"], pdfmd.ConvertResult)
        self.assertEqual(convert_file["path"], pdfmd.StrPath)

        convert_many = typing.get_type_hints(pdfmd.convert_many)
        self.assertEqual(convert_many["return"], typing.List[pdfmd.ConvertResult])
        self.assertEqual(convert_many["sources"], typing.Iterable[pdfmd.Source])
        self.assertEqual(convert_many["workers"], typing.Optional[int])

        self.assertEqual(typing.get_type_hints(pdfmd.library_path)["return"], Path)
        self.assertEqual(typing.get_type_hints(pdfmd.Image)["filename"], str)
        self.assertEqual(typing.get_type_hints(pdfmd.Image)["data"], bytes)
        result_hints = typing.get_type_hints(pdfmd.ConvertResult)
        self.assertEqual(result_hints["markdown"], str)
        self.assertEqual(result_hints["images"], typing.List[pdfmd.Image])
        self.assertEqual(result_hints["empty_pages"], typing.List[int])
        self.assertEqual(result_hints["page_count"], int)
        self.assertEqual(
            typing.get_type_hints(pdfmd.ConvertResult.write_images)["return"],
            typing.List[Path],
        )
        self.assertTrue(issubclass(pdfmd.PdfError, Exception))
        self.assertEqual(typing.get_type_hints(pdfmd)["__version__"], str)

    def test_usage_example_typechecks_when_a_checker_is_available(self) -> None:
        command = _type_checker_command()
        if command is None:
            self.skipTest("no type checker is installed")
        example = Path(__file__).resolve().parent / "typing_usage.py"
        env = os.environ.copy()
        package_root = str(Path(pdfmd.__file__).resolve().parent.parent)
        env["PYTHONPATH"] = os.pathsep.join(
            [package_root, env["PYTHONPATH"]] if env.get("PYTHONPATH") else [package_root]
        )
        completed = subprocess.run(
            [*command, str(example)],
            check=False,
            capture_output=True,
            text=True,
            env=env,
        )
        self.assertEqual(
            completed.returncode,
            0,
            completed.stdout + completed.stderr,
        )


class LibraryDiscoveryTests(unittest.TestCase):
    def test_env_override_wins(self) -> None:
        actual = pdfmd.library_path()
        os.environ["PDFMD_LIBRARY"] = str(actual)
        try:
            self.assertEqual(_binding.library_path(), actual)
        finally:
            del os.environ["PDFMD_LIBRARY"]

    def test_env_override_accepts_native_separators(self) -> None:
        actual = pdfmd.library_path()
        os.environ["PDFMD_LIBRARY"] = os.path.normpath(str(actual))
        try:
            found = _binding.library_path()
            self.assertTrue(found.is_file())
            self.assertEqual(found.resolve(), actual.resolve())
        finally:
            del os.environ["PDFMD_LIBRARY"]

    def test_env_override_accepts_forward_slashes(self) -> None:
        # Windows runners and Git Bash often pass `D:/a/...` mixed paths.
        actual = pdfmd.library_path()
        os.environ["PDFMD_LIBRARY"] = str(actual).replace("\\", "/")
        try:
            self.assertTrue(_binding.library_path().is_file())
        finally:
            del os.environ["PDFMD_LIBRARY"]

    def test_missing_library_reports_what_was_tried(self) -> None:
        os.environ["PDFMD_LIBRARY"] = str(FIXTURE.with_name("nope.so"))
        try:
            with self.assertRaises(ImportError) as caught:
                _binding.library_path()
            self.assertIn("nope.so", str(caught.exception))
        finally:
            del os.environ["PDFMD_LIBRARY"]

    def test_discovered_library_uses_a_platform_filename(self) -> None:
        self.assertIn(pdfmd.library_path().name, _binding._filenames())

    def test_filenames_match_the_cargo_cdylib(self) -> None:
        cases = (
            ("darwin", "posix", ("libpdfmd.dylib",)),
            ("win32", "nt", ("pdfmd.dll", "libpdfmd.dll")),
            ("linux", "posix", ("libpdfmd.so",)),
        )
        for platform, os_name, expected in cases:
            with self.subTest(platform=platform):
                with patch.object(_binding.sys, "platform", platform):
                    with patch.object(_binding.os, "name", os_name):
                        self.assertEqual(_binding._filenames(), expected)

    def test_candidates_search_the_package_dir_then_cargo_targets(self) -> None:
        override = os.environ.pop("PDFMD_LIBRARY", None)
        try:
            here = Path(_binding.__file__).resolve().parent
            crate = here.parents[1]
            names = _binding._filenames()
            expected = [
                root / name
                for root in (
                    here,
                    crate / "target" / "release",
                    crate / "target" / "debug",
                )
                for name in names
            ]
            self.assertEqual(_binding._candidates(), expected)
        finally:
            if override is not None:
                os.environ["PDFMD_LIBRARY"] = override

    def test_setup_py_copies_the_preferred_cdylib_name(self) -> None:
        source = (Path(__file__).resolve().parents[1] / "setup.py").read_text(
            encoding="utf-8"
        )
        self.assertIn('return "libpdfmd.dylib"', source)
        self.assertIn('return "pdfmd.dll"', source)
        self.assertIn('return "libpdfmd.so"', source)


class _FakeResponse:
    def __init__(self, body: bytes, content_length: str | None = None) -> None:
        self._buf = io.BytesIO(body)
        self.headers: dict[str, str] = {}
        if content_length is not None:
            self.headers["Content-Length"] = content_length
        self.reads = 0

    def read(self, n: int = -1) -> bytes:
        self.reads += 1
        return self._buf.read(n)


class _QuietHandler(http.server.BaseHTTPRequestHandler):
    def log_message(self, format: str, *args: object) -> None:
        return


class _OkHandler(_QuietHandler):
    def do_GET(self) -> None:
        body = b"%PDF-1.4"
        self.send_response(200)
        self.send_header("Content-Type", "application/pdf")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


class _HttpRedirectHandler(_QuietHandler):
    def do_GET(self) -> None:
        if self.path == "/redir":
            self.send_response(302)
            self.send_header("Location", "/ok")
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        body = b"%PDF-1.4"
        self.send_response(200)
        self.send_header("Content-Type", "application/pdf")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


class _FileRedirectHandler(_QuietHandler):
    def do_GET(self) -> None:
        self.send_response(302)
        self.send_header("Location", "file:///etc/passwd")
        self.send_header("Content-Length", "0")
        self.end_headers()


class _FtpRedirectHandler(_QuietHandler):
    def do_GET(self) -> None:
        self.send_response(302)
        self.send_header("Location", "ftp://example.com/x.pdf")
        self.send_header("Content-Length", "0")
        self.end_headers()


@contextlib.contextmanager
def _http_server(handler_cls: type[http.server.BaseHTTPRequestHandler]) -> typing.Iterator[str]:
    server = http.server.HTTPServer(("127.0.0.1", 0), handler_cls)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        host, port = server.server_address
        yield f"http://{host}:{port}"
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=5)


def _type_checker_command() -> list[str] | None:
    """Return a checker invocation if one is already installed."""
    if importlib.util.find_spec("mypy") is not None:
        return [sys.executable, "-m", "mypy", "--strict"]
    mypy = shutil.which("mypy")
    if mypy:
        return [mypy, "--strict"]
    pyright = shutil.which("pyright")
    if pyright:
        return [pyright]
    if importlib.util.find_spec("pyright") is not None:
        return [sys.executable, "-m", "pyright"]
    return None


def _xref_pdf(body: bytes) -> bytes:
    found = {}
    for number in range(1, 200):
        offset = body.find(f"{number} 0 obj".encode())
        if offset >= 0:
            found[number] = offset
    max_id = max(found, default=0)
    lines = [f"xref\n0 {max_id + 1}\n", "0000000000 65535 f \n"]
    for number in range(1, max_id + 1):
        if number in found:
            lines.append(f"{found[number]:010d} 00000 n \n")
        else:
            lines.append("0000000000 00000 f \n")
    lines.append(
        f"trailer <</Size {max_id + 1}/Root 1 0 R>>\n"
        f"startxref\n{len(body)}\n%%EOF\n"
    )
    return body + "".join(lines).encode()


def _blank_pdf() -> bytes:
    return _xref_pdf(
        b"%PDF-1.4\n"
        b"1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj\n"
        b"2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj\n"
        b"3 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 1 1]>> endobj\n"
    )


def _text_then_blank_pdf() -> bytes:
    content = b"BT /F1 12 Tf (Hello) Tj ET"
    body = (
        b"%PDF-1.4\n"
        b"1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj\n"
        b"2 0 obj <</Type/Pages/Kids[3 0 R 4 0 R 6 0 R]/Count 3>> endobj\n"
        b"3 0 obj <</Type/Page/Parent 2 0 R/Resources<</Font<</F1 5 0 R>>>>"
        b"/MediaBox[0 0 200 200]/Contents 7 0 R>> endobj\n"
        b"4 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 200 200]>> endobj\n"
        b"5 0 obj <</Type/Font/Subtype/Type1/BaseFont/Helvetica>> endobj\n"
        b"6 0 obj <</Type/Page/Parent 2 0 R/Resources<<>>/MediaBox[0 0 200 200]>> endobj\n"
        + f"7 0 obj <</Length {len(content)}>>\nstream\n".encode()
        + content
        + b"\nendstream\nendobj\n"
    )
    return _xref_pdf(body)


if __name__ == "__main__":
    unittest.main()
