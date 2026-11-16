#!/usr/bin/env bash
# stacks converter: HTML -> markdown via Defuddle (https://github.com/kepano/defuddle).
# Contract: defuddle.sh <input.html> <out-dir>  => <out-dir>/content.md
# Image links are left as-is; stacks downloads/rewrites them using STACKS_SOURCE_URL.
set -euo pipefail
in="$1"; out="$2"
mkdir -p "$out"
npx --yes "defuddle@${STACKS_DEFUDDLE_VERSION:-0.19.6}" parse "$in" --markdown -o "$out/content.md"
