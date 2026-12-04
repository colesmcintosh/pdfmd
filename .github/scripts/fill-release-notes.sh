#!/usr/bin/env bash
# Splice a highlights file into .github/release-notes.md and write the
# release body to stdout.
#
# The highlights file is the "what changed" text, typically the body from
# GitHub's generate-notes API (pull requests merged since the previous
# tag). An empty or whitespace-only file leaves the placeholder between
# the pdfmd:highlights markers in place.
#
# Usage: fill-release-notes.sh <highlights-file>
set -euo pipefail

highlights=${1:?usage: fill-release-notes.sh <highlights-file>}
if [ ! -f "$highlights" ]; then
    echo "not a file: $highlights" >&2
    exit 1
fi

root=$(unset CDPATH; cd -- "$(dirname "$0")/../.." && pwd)
template="${root}/.github/release-notes.md"

if ! grep -qx '<!-- pdfmd:highlights -->' "$template" \
    || ! grep -qx '<!-- /pdfmd:highlights -->' "$template"; then
    echo "release notes are missing the pdfmd:highlights markers" >&2
    exit 1
fi

if ! grep -q '[^[:space:]]' "$highlights"; then
    cat "$template"
    exit 0
fi

lead=$(sed -n '1,/<!-- pdfmd:highlights -->/p' "$template")
tail=$(sed -n '/<!-- \/pdfmd:highlights -->/,$p' "$template")
printf '%s\n\n' "$lead"
cat "$highlights"
if [ -n "$(tail -c 1 "$highlights")" ]; then
    printf '\n'
fi
printf '\n%s\n' "$tail"
