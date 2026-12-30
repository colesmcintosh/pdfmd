## Highlights

<!-- pdfmd:highlights -->
What changed in this release is filled in from pull requests merged
since the previous tag when the release workflow creates the GitHub
release. Replace this paragraph when writing the notes by hand.
<!-- /pdfmd:highlights -->

## Install

From crates.io, with Rust 1.70 or newer:

```sh
cargo install pdfmd
```

Prebuilt CLI binaries and `SHA256SUMS` are attached. Linux builds are
static musl executables (`x86_64` and `aarch64`). macOS builds target
11 or newer (`x86_64` and `arm64`). The Windows `x86_64` build links
the CRT statically. The binaries are unsigned; check `SHA256SUMS`
before copying one onto a machine.

The Python package is not published. The `pdfmd` name on PyPI belongs
to an unrelated project. The bindings require Python 3.11 or later,
and building them needs setuptools 84.1.0 or newer. Install them from
a checkout with `pip install ./python`.
