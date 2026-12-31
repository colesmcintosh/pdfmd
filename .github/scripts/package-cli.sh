#!/usr/bin/env bash
# Build one release CLI and pack it as a single-file archive under dist/.
#
# Linux musl targets link rustc's bundled musl (`crt-static` is part of
# the target), so the archive does not need a system libc or a cross
# linker. Windows links the CRT statically for the same reason: the exe
# should run on a machine with no toolchain. macOS is pinned to 11, the
# floor of the arm64 target, so the binary is not tied to the runner's
# OS version. Archives are named `pdfmd-<target>.tar.gz` (Windows:
# `.zip`); the README install table has to stay in step with that.
set -euo pipefail

# windows-latest Git Bash has GNU tar, which cannot list a zip. zip and
# zipinfo vanished with Git for Windows 2.56.1.windows.2. Prefer tools
# the image still ships: 7-Zip, System32 bsdtar, or PowerShell.
list_zip_members() {
    dest=$1
    listing=
    if command -v zipinfo >/dev/null 2>&1; then
        listing=$(zipinfo -1 "$dest")
    elif command -v unzip >/dev/null 2>&1; then
        listing=$(unzip -Z1 "$dest")
    elif command -v 7z >/dev/null 2>&1; then
        win_dest=$(cygpath -w "$dest" 2>/dev/null || printf '%s' "$dest")
        listing=$(
            7z l -bd -slt "$win_dest" | tr -d '\r' | awk '
                /^----------$/ { in_files = 1; next }
                in_files && /^Path = / { print substr($0, 8) }
            '
        )
    elif [ -x /c/Windows/System32/tar.exe ]; then
        listing=$(/c/Windows/System32/tar.exe -tf "$dest")
    elif command -v powershell.exe >/dev/null 2>&1; then
        win_dest=$(cygpath -w "$dest")
        listing=$(
            powershell.exe -NoProfile -Command \
                "Add-Type -AssemblyName System.IO.Compression.FileSystem; \$z = [System.IO.Compression.ZipFile]::OpenRead('${win_dest}'); try { foreach (\$e in \$z.Entries) { \$e.FullName } } finally { \$z.Dispose() }"
        )
    else
        echo "cannot list zip ${dest}: need zipinfo, unzip, 7z, Windows tar.exe, or PowerShell" >&2
        return 1
    fi
    # Windows tools emit CR; $(...) keeps it and breaks the inner-name check.
    listing=$(printf '%s' "$listing" | tr -d '\r')
    printf '%s' "$listing"
}

# Sourced by tests/workflows.rs to exercise list_zip_members.
if [ "${BASH_SOURCE[0]}" != "$0" ]; then
    return 0
fi

if [ "$#" -ne 1 ]; then
    echo "usage: package-cli.sh <rustc-target>" >&2
    exit 2
fi

target=$1
root=$(unset CDPATH; cd -- "$(dirname "$0")/../.." && pwd)
cd "$root"

case "$target" in
    *-linux-musl)
        # Already the musl default; say it anyway so a future rustc that
        # flips the default still ships a static binary.
        export RUSTFLAGS="-D warnings -C target-feature=+crt-static"
        inner=pdfmd
        archive="pdfmd-${target}.tar.gz"
        ;;
    *-apple-darwin)
        export MACOSX_DEPLOYMENT_TARGET=11.0
        export RUSTFLAGS="-D warnings"
        inner=pdfmd
        archive="pdfmd-${target}.tar.gz"
        ;;
    *-pc-windows-msvc)
        export RUSTFLAGS="-D warnings -C target-feature=+crt-static"
        inner=pdfmd.exe
        archive="pdfmd-${target}.zip"
        ;;
    *)
        echo "unsupported target: $target" >&2
        exit 2
        ;;
esac

export CARGO_PROFILE_RELEASE_STRIP=symbols
export CARGO_INCREMENTAL=0

rustup target add "$target"
cargo build --release --locked --target "$target" --bin pdfmd

bin="target/${target}/release/${inner}"
if [ ! -f "$bin" ]; then
    echo "missing binary: $bin" >&2
    exit 1
fi

case "$target" in
    *-linux-musl)
        if ! command -v file >/dev/null 2>&1; then
            echo "file(1) is required to check the musl binary" >&2
            exit 1
        fi
        desc=$(file "$bin")
        printf '%s\n' "$desc"
        case "$desc" in
            *"statically linked"*|*"static-pie linked"*) ;;
            *)
                echo "musl binary is not statically linked" >&2
                exit 1
                ;;
        esac
        ;;
    x86_64-apple-darwin)
        # macos-latest is Apple Silicon. rustc cross-compiles this
        # triple with the universal SDK; running it needs Rosetta 2.
        host=$(uname -m 2>/dev/null || true)
        case "$host" in
            arm64|aarch64)
                if ! arch -x86_64 /usr/bin/true >/dev/null 2>&1; then
                    softwareupdate --install-rosetta --agree-to-license
                fi
                ;;
        esac
        ;;
esac

version_out=$("$bin" --version)
case "$version_out" in
    pdfmd\ *) ;;
    *)
        echo "unexpected --version output: ${version_out}" >&2
        exit 1
        ;;
esac
"$bin" tests/fixtures/sample.pdf >/dev/null

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
cp "$bin" "${stage}/${inner}"
mkdir -p dist
dest="${root}/dist/${archive}"
rm -f "$dest"

case "$archive" in
    *.tar.gz)
        tar -C "$stage" -czf "$dest" "$inner"
        listing=$(tar -tzf "$dest")
        ;;
    *.zip)
        if command -v zip >/dev/null 2>&1; then
            (cd "$stage" && zip -q -X "$dest" "$inner")
        elif command -v 7z >/dev/null 2>&1; then
            win_dest=$(cygpath -w "$dest" 2>/dev/null || printf '%s' "$dest")
            (cd "$stage" && 7z a -bd -tzip "$win_dest" "$inner" >/dev/null)
        elif command -v powershell.exe >/dev/null 2>&1; then
            win_src=$(cygpath -w "${stage}/${inner}")
            win_dest=$(cygpath -w "$dest")
            powershell.exe -NoProfile -Command "Compress-Archive -Path '${win_src}' -DestinationPath '${win_dest}' -Force"
        else
            tar -C "$stage" -a -cf "$dest" "$inner"
        fi
        listing=$(list_zip_members "$dest")
        ;;
esac

if [ "$listing" != "$inner" ]; then
    echo "archive ${archive} should contain only ${inner}, found:" >&2
    printf '%s\n' "$listing" >&2
    exit 1
fi

printf 'packed %s\n' "$dest"
