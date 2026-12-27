#!/usr/bin/env bash
# Install the font that some tests need, for CI. See docs/ci.md.
set -euo pipefail

version=v3.5.1
sha256=68e3bd6164864b8b514605bc34e3a87ac401c8c48682fcce6478c70263340207

case "$(uname -s)" in
Darwin) fonts="$HOME/Library/Fonts" ;;
*) fonts="${XDG_DATA_HOME:-$HOME/.local/share}/fonts" ;;
esac

archive="$(mktemp)"
trap 'rm -f "$archive"' EXIT
curl --fail --silent --show-error --location --retry 3 --output "$archive" \
  "https://github.com/ryanoasis/nerd-fonts/releases/download/$version/FiraCode.tar.xz"
echo "$sha256  $archive" | shasum -a 256 --check

mkdir -p "$fonts"
tar -xJf "$archive" -C "$fonts" \
  FiraCodeNerdFontMono-Regular.ttf FiraCodeNerdFontMono-Bold.ttf
