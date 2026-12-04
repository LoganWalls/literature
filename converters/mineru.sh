#!/usr/bin/env bash
# stacks converter: PDF -> markdown via MinerU (local).
# Contract: mineru.sh <input.pdf> <out-dir>  => <out-dir>/content.md + <out-dir>/images/*
# MinerU lookup: $STACKS_MINERU (a mineru-kit binary), else $STACKS_MINERU_PROJECT
# (a uv project such as <repo>/tools/mineru, run via `uv run --frozen`), else mineru-kit on PATH.
set -euo pipefail
in="$1"; out="$2"
# Local processing only; never send usage telemetry.
export MINERU_TELEMETRY_DISABLED=1
# Load model weights on one thread. transformers loads them on several threads by
# default, and with safetensors 0.8.0 on Apple GPUs (MPS) two threads can deadlock,
# leaving MinerU idle until the converter time limit.
export HF_DEACTIVATE_ASYNC_LOAD=1
if [ -n "${STACKS_MINERU:-}" ]; then
  [ -x "$STACKS_MINERU" ] || { echo "STACKS_MINERU=$STACKS_MINERU is not executable" >&2; exit 127; }
  mineru=("$STACKS_MINERU")
elif [ -n "${STACKS_MINERU_PROJECT:-}" ]; then
  command -v uv >/dev/null || { echo "uv not found (needed for STACKS_MINERU_PROJECT)" >&2; exit 127; }
  mineru=(uv run --project "$STACKS_MINERU_PROJECT" --frozen --quiet mineru-kit)
elif command -v mineru-kit >/dev/null; then
  mineru=(mineru-kit)
else
  echo "MinerU not found: set STACKS_MINERU_PROJECT=<stacks repo>/tools/mineru (nix develop does this) or STACKS_MINERU" >&2
  exit 127
fi
work="$(mktemp -d "${TMPDIR:-/tmp}/stacks-mineru.XXXXXX")"
trap 'rm -rf "$work"' EXIT
"${mineru[@]}" parse "$in" -o "$work/out" -p all -f zip ${STACKS_MINERU_ARGS:-} >&2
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
