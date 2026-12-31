# Contributing

Development commands, layout, and review rules live in [AGENTS.md](AGENTS.md).
`[dependencies]` stays empty, the MSRV is Rust 1.70, and every change
keeps `cargo fmt`, `cargo clippy`, `cargo test`, and `cargo doc` green.
The CI commands are in [AGENTS.md](AGENTS.md).

`profile`, `opendataloader`, and `quality` are dev harnesses behind the
`dev-harness` feature, so `cargo install` does not put them on `PATH`:

```sh
cargo run --release --bin profile --features dev-harness
cargo run --release --bin quality --features dev-harness -- audit tests/fixtures/sample.pdf
```

## Fuzzing

`fuzz/` is a separate cargo-fuzz crate. It is not a workspace member of
the library, it is excluded from `cargo package`, and it does not add
anything to `[dependencies]`. Nightly Rust and `cargo-fuzz` are required:

```sh
rustup toolchain install nightly
cargo +nightly install cargo-fuzz
cargo +nightly fuzz run convert -- -max_len=65536 -timeout=5 -rss_limit_mb=2048
# Image extraction of `sample.pdf` writes tens of megabytes of PNG, and ASan
# makes that several seconds, so this target needs a longer timeout.
cargo +nightly fuzz run convert_images -- -max_len=65536 -timeout=30 -rss_limit_mb=2048
cargo +nightly fuzz run sfnt -- -max_len=65536 -timeout=5 -rss_limit_mb=2048
cargo +nightly fuzz run cff -- -max_len=65536 -timeout=5 -rss_limit_mb=2048
cargo +nightly fuzz run cmap -- -max_len=65536 -timeout=5 -rss_limit_mb=2048
cargo +nightly fuzz run deflate -- -max_len=65536 -timeout=5 -rss_limit_mb=2048
cargo +nightly fuzz run pdf -- -max_len=65536 -timeout=5 -rss_limit_mb=2048
cargo +nightly fuzz run content -- -max_len=65536 -timeout=5 -rss_limit_mb=2048
```

`convert` feeds arbitrary bytes to `convert_pdf_to_markdown` with default
options. `convert_images` does the same with page breaks and image
extraction enabled. `sfnt`, `cff`, and `cmap` call the TrueType/OpenType
`cmap` reader, the CFF charset parser, and the ToUnicode / Encoding CMap
parsers on raw bytes. `deflate` calls the FlateDecode inflater, including
its decompressed-size cap. `pdf` walks object syntax, the xref chain, and
the repair scan. `content` tokenizes a content stream (including `BI` /
`ID` inline images). Seed files live in `fuzz/corpus/<target>/` and include
`tests/fixtures/sample.pdf` plus a few small hand-built inputs. libFuzzer
writes newly discovered cases next to those seeds; only files named
`seed-*` are committed.

A crash, timeout, or OOM is saved under `fuzz/artifacts/<target>/`.
Reproduce and shrink it with:

```sh
cargo +nightly fuzz run convert fuzz/artifacts/convert/crash-<hash>
cargo +nightly fuzz tmin convert fuzz/artifacts/convert/crash-<hash>
```

[`.github/workflows/fuzz.yml`](.github/workflows/fuzz.yml) runs the same
targets weekly (Monday cron) and on `workflow_dispatch`. It installs
nightly and a pinned `cargo-fuzz` (`CARGO_FUZZ_VERSION`), lists targets
with `cargo fuzz list`, and runs each for `-max_total_time=300` seeded
from `fuzz/corpus/<target>/`. A failing job uploads `fuzz/artifacts/` as
the `fuzz-artifacts` workflow artifact.

To reproduce a CI crash locally, download that zip from the Actions run,
unpack it, and pass the crash file to the matching target. CI pins
`cargo-fuzz` 0.13.2; use that version so the binary matches:

```sh
cargo install cargo-fuzz --version 0.13.2 --locked
rustup toolchain install nightly
# unpacking the artifact yields <target>/crash-<hash>
cargo +nightly fuzz run convert path/to/convert/crash-<hash>
cargo +nightly fuzz tmin convert path/to/convert/crash-<hash>
```

Replace `convert` with the directory name under the artifact. After a
fix, add a regression test with the minimized bytes under the normal
`cargo test` suite.

Malformed PDFs must return `PdfError` or degrade; they must not panic,
hang, or allocate without bound.

## First contribution

1. Start with an open [good first issue](https://github.com/colesmcintosh/pdfmd/issues?q=is%3Aissue+is%3Aopen+label%3A%22good+first+issue%22)
   or [help wanted issue](https://github.com/colesmcintosh/pdfmd/issues?q=is%3Aissue+is%3Aopen+label%3A%22help+wanted%22).
   Read [VISION.md](VISION.md) first: runtime crates, encryption, `LZWDecode`, OCR, and
   general PDF-toolkit work are outside the project scope.
2. Keep the project rules in mind: `[dependencies]` stays empty; use only Rust
   1.70-compatible language and standard-library features; add tests for new code; and
   do not push to `main`.
3. Before opening a PR, run:

   ```sh
   cargo fmt --all --check
   cargo clippy --all-targets --all-features -- -D warnings
   cargo test --all-targets --all-features
   cargo test --doc --all-features
   RUSTDOCFLAGS="-D warnings" cargo doc --all-features --no-deps
   ```

4. `profile`, `quality`, and `opendataloader` are development harnesses and require
   `--features dev-harness`. Follow [AGENTS.md](AGENTS.md) for the code layout and
   detailed review rules. Use the [bug](.github/ISSUE_TEMPLATE/bug.yml),
   [feature](.github/ISSUE_TEMPLATE/feature.yml), or
   [performance](.github/ISSUE_TEMPLATE/performance.yml) issue form when needed, and
   the [pull request template](.github/PULL_REQUEST_TEMPLATE.md) for your PR.

## GitHub Actions

Third-party actions in [`.github/workflows/`](.github/workflows/) are pinned
to a full commit SHA, with the release tag in a trailing comment
(`owner/action@<40-char-sha> # vX.Y.Z`). Do not replace a pin with a
floating tag such as `@v7`. Dependabot watches `github-actions` at `/`,
`cargo` at `/fuzz` (`libfuzzer-sys` in the isolated cargo-fuzz crate),
and `pip` at `/python` (the setuptools build-system floor). Those entries
are grouped on a weekly schedule. There is no root `cargo` entry:
`[dependencies]` is empty, so it would open updates against nothing.
Workflows default to `permissions: contents: read`; grant a wider token
only on the job that needs it.

CI also runs `actionlint` (workflow YAML, expressions, and shellcheck on
`run:` blocks) and `zizmor` (Actions security) on every pull request and
push to `main`. The job is `actionlint`; it is not a required check. Both
tools are pinned GitHub release binaries with SHA-256 checks in
[`.github/workflows/ci.yml`](.github/workflows/ci.yml)
(`ACTIONLINT_VERSION` / `ACTIONLINT_SHA256`, `ZIZMOR_VERSION` /
`ZIZMOR_SHA256`). Dependabot does not bump those pins; update the version
and checksum together. When a finding is real, fix it: pass expressions
into `run:` through `env:`, keep `persist-credentials: false` on
`actions/checkout`, and grant write tokens only on the job that needs
them. When a finding is an intentional exception, suppress it with a
narrow `# zizmor: ignore[rule] reason` comment on the flagged line.

Pull requests also run `cargo-semver-checks` against the latest `pdfmd`
on crates.io. The job is `semver-checks`; it is not a required check.
Do not rename `lint`, `test (ubuntu-latest)`, `python (3.11)`, or
`python (3.13)` — those names are the merge gate. The tool is a pinned
prebuilt binary with a SHA-256 check in
[`.github/workflows/ci.yml`](.github/workflows/ci.yml)
(`CARGO_SEMVER_CHECKS_VERSION` / `CARGO_SEMVER_CHECKS_SHA256`). Dependabot
does not bump that pin; when a newer rustc needs a newer tool, update
both the version and the checksum together.

## API compatibility

`cargo-semver-checks` sees the public Rust surface:
`convert_pdf_to_markdown`, `ConvertOptions`, `ConvertResult`,
`ExtractedImage`, `Error` / `PdfError`, and `ffi`. It uses default
features, so the `fuzzing` entry points are not part of the comparison.
It does not cover the Python package or C ABI field offsets; those stay
on the python job and the `repr(C)` append rule.

When the job fails:

1. **Unintentional.** Revert the public-API change. A new field on a
   public struct, a new `PdfError` variant, or a rename that downstream
   matches on is a break.
2. **Intentional.** Bump `version` in `Cargo.toml` in the same PR (the
   Python package reads that field). Do not pass `--release-type` or
   change the crates.io baseline to silence it.

While the crate is `0.y.z`, Cargo treats a minor bump as breaking and a
patch bump as additive:

| Change | `0.y.z` bump | After 1.0 |
| --- | --- | --- |
| Breaking (new public field or `PdfError` variant, removed item, signature change) | `0.(y+1).0` | major |
| Additive public API (new function or type that existing code can ignore) | `0.y.(z+1)` | minor |
| Bugfix with no API change | `0.y.(z+1)` | patch |

Record the break or addition in `CHANGELOG.md`. After the bump, the same
PR should go green because the version delta allows the change. Then tag
and publish so crates.io matches, as in [Releasing](#releasing).

## Releasing

Releases are git tags. [`.github/workflows/release.yml`](.github/workflows/release.yml)
runs on `v*` and does two independent jobs: build the CLI archives, and
`cargo publish` the crate. The tag has to be on a commit that already
contains that workflow. GitHub reads the workflow from the tagged
commit, not from `main` after the fact.

`v0.3.0` was tagged before this workflow existed. Do not move that tag.
Bump `version` and tag the new value.

1. Bump `version` in `Cargo.toml`. The Python package reads that field;
   do not keep a second copy. If `semver-checks` reported a break or an
   addition, that bump must follow the [API compatibility](#api-compatibility)
   table.
2. Open a PR and merge it to `main`. `cargo package --locked` in CI
   checks the crate tarball. `cargo publish --dry-run --locked` is the
   same check plus the registry, and it starts failing once that exact
   version is already on crates.io, so it is not a standing CI step.
3. On the merge commit:

   ```sh
   git tag vX.Y.Z
   git push origin vX.Y.Z
   ```

   The tag is `v` plus the `version` string (`v0.4.0` for `0.4.0`,
   `v0.4.0-rc.1` for `0.4.0-rc.1`). Anything else fails before upload.
   A pre-release version is marked as a GitHub pre-release when this
   workflow creates the release.
4. Optional: create the GitHub release yourself first if the notes
   should be hand-written, which is how v0.1.0–v0.3.0 were cut. The
   workflow uploads the archives and `SHA256SUMS` onto that release
   and does not replace the body. If no release exists yet, it creates
   one from [`.github/release-notes.md`](.github/release-notes.md). The
   Highlights block in that file is filled from pull requests merged
   since the previous tag (GitHub's generate-notes API). The Install
   section stays as written. A hand-written release should replace the
   placeholder between the `pdfmd:highlights` markers.

### crates.io

`publish` runs `cargo publish --locked` with the `CARGO_REGISTRY_TOKEN`
repository secret (Settings → Secrets and variables → Actions).

The first publish needs a crates.io token that is allowed to create a
new crate (`publish-new`). A token scoped to the `pdfmd` crate can only
be created after that crate exists; later releases can use one. The
workflow passes the token in the environment, not on the command line.

If the secret is missing or crates.io rejects it, that job fails and
the workflow run is red. The binary jobs do not depend on it, so the
GitHub release still receives its archives. Fix the token and re-run
the `publish` job. Re-running the whole workflow uploads the same
archives again (`--clobber`) and `cargo publish` fails if that version
is already on crates.io.

### Binaries

| archive | runner |
| --- | --- |
| `pdfmd-x86_64-unknown-linux-musl.tar.gz` | `ubuntu-latest` |
| `pdfmd-aarch64-unknown-linux-musl.tar.gz` | `ubuntu-24.04-arm` |
| `pdfmd-x86_64-apple-darwin.tar.gz` | `macos-latest` (cross-compile) |
| `pdfmd-aarch64-apple-darwin.tar.gz` | `macos-latest` |
| `pdfmd-x86_64-pc-windows-msvc.zip` | `windows-latest` |

Each Unix archive contains one `pdfmd` binary. The zip contains
`pdfmd.exe`. `SHA256SUMS` is the `sha256sum` output for those five
files. Linux binaries are static musl. macOS targets 11 or newer.
The x86_64 macOS archive is cross-compiled on Apple Silicon
`macos-latest` and smoke-tested under Rosetta 2. The Windows zip is
listed with 7-Zip, Windows `tar.exe`, or PowerShell — Git Bash GNU
`tar` cannot read zip files. The Windows build links the CRT
statically. Nothing is code-signed.

The release is built with the runner's stable toolchain, not with the
1.70 MSRV. 1.70 is the floor for people compiling from source.

### PyPI

Do not publish the Python package. The `pdfmd` name on PyPI belongs to
an unrelated project. The bindings require Python 3.11 or later, and
building them needs setuptools 84.1.0 or newer. The installed package
ships `py.typed`. Bindings stay `pip install ./python` from a checkout.
