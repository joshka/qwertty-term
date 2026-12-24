#!/usr/bin/env bash
# Build the program that runs drag and drop scripts on libghostty-vt 1.1.0, and print its path.
#
# Only needed to record or explore results: `cargo test -p vt-diff --test dnd` compares with the
# recorded ones. GHOSTTY_VT_SOURCE is a checkout of vt-1.1.0, ~/local/ghostty-vt-1.1.0 by default.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd -P)
source=$(cd "${GHOSTTY_VT_SOURCE:-$HOME/local/ghostty-vt-1.1.0}" && pwd -P)
mkdir -p "$root/target/dnd-reference"
build=$(cd "$root/target/dnd-reference" && pwd -P)
rm -rf "$build/src"
cp -R "$root/crates/vt-diff/dnd-reference/." "$build"
# A path in build.zig.zon has to be relative.
relative=$(python3 -c 'import os, sys; print(os.path.relpath(*sys.argv[1:]))' "$source" "$build")
cat > "$build/build.zig.zon" <<ZON
.{
    .name = .dnd_reference,
    .version = "0.0.0",
    .fingerprint = 0xe0e52c9eb6ac9e61,
    .minimum_zig_version = "0.17.0",
    .dependencies = .{ .ghostty = .{ .path = "$relative" } },
    .paths = .{ "build.zig", "build.zig.zon", "src" },
}
ZON
(cd "$build" && mise exec zig@0.17.1 -- zig build -Doptimize=ReleaseSafe) >&2
echo "$build/zig-out/bin/dnd-reference"
