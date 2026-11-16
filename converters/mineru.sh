#!/usr/bin/env bash
# stacks converter: PDF -> markdown via MinerU (local).
# Contract: mineru.sh <input.pdf> <out-dir>  => <out-dir>/content.md + <out-dir>/images/*
# Override the MinerU binary with STACKS_MINERU (default: mineru-kit on PATH or ~/.local/bin).
set -euo pipefail
in="$1"; out="$2"
# Local processing only; never send usage telemetry.
export MINERU_TELEMETRY_DISABLED=1
mineru="${STACKS_MINERU:-$(command -v mineru-kit || echo "$HOME/.local/bin/mineru-kit")}"
[ -x "$mineru" ] || { echo "mineru-kit not found (install: uv tool install mineru)" >&2; exit 127; }
work="$(mktemp -d "${TMPDIR:-/tmp}/stacks-mineru.XXXXXX")"
trap 'rm -rf "$work"' EXIT
"$mineru" parse "$in" -o "$work/out" -p all -f zip ${STACKS_MINERU_ARGS:-} >&2
zip="$(find "$work/out" -name '*.zip' | head -n1)"
[ -n "$zip" ] || { echo "MinerU produced no output" >&2; exit 1; }
mkdir -p "$work/unz"
unzip -q -o "$zip" -d "$work/unz"
md="$(find "$work/unz" -maxdepth 2 -name 'markdown.md' | head -n1)"
[ -n "$md" ] || md="$(find "$work/unz" -maxdepth 2 -name '*.md' | head -n1)"
[ -n "$md" ] || { echo "MinerU zip has no markdown" >&2; exit 1; }
mkdir -p "$out"
cp "$md" "$out/content.md"
if [ -d "$(dirname "$md")/images" ]; then cp -R "$(dirname "$md")/images" "$out/images"; fi
