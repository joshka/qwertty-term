#!/bin/sh
# Render every sprite specimen page with two frame-capture builds and write
# before/after PNGs, for reviewing sprite changes across all blocks.
#
# Usage: scripts/sprite-specimen-shots.sh <before-frame-capture> <after-frame-capture> <out-dir> [font-size]
set -eu
before=$1 after=$2 out=$3 size=${4:-24}
dir=$(cd "$(dirname "$0")/../crates/qwertty-term-sprite/specimens" && pwd)
mkdir -p "$out"
for f in "$dir"/*.txt; do
  page=$(basename "$f" .txt)
  rows=$(($(wc -l < "$f") + 2))
  cols=$(awk '{ n = length($0); if (n > m) m = n } END { print m + 2 }' "$f")
  tmp="$out/$page.vt"
  sed 's/$/\r/' "$f" > "$tmp"
  "$before" --cols "$cols" --rows "$rows" --font-size "$size" --out "$out/$page-before.png" "$tmp" >/dev/null
  "$after" --cols "$cols" --rows "$rows" --font-size "$size" --out "$out/$page-after.png" "$tmp" >/dev/null
  rm "$tmp"
  echo "$page"
done
