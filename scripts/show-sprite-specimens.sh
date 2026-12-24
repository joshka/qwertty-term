#!/bin/sh
# Print the sprite specimen pages in the current terminal, to compare how a
# terminal draws every sprite block (e.g. Ghostty vs qwertty-term).
# The pages are the ones used for the VS Code editor custom-glyphs work.
#
# Usage: scripts/show-sprite-specimens.sh [page...]
#   page: a file name without .txt, e.g. b5-powerline. Default: all pages.
set -eu
dir=$(cd "$(dirname "$0")/../crates/qwertty-term-sprite/specimens" && pwd)
if [ $# -eq 0 ]; then
  set -- $(cd "$dir" && ls *.txt | sort -V | sed 's/\.txt$//')
fi
for page in "$@"; do
  printf '\n\033[1m== %s ==\033[0m\n\n' "$page"
  cat "$dir/$page.txt"
done
