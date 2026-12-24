# Kitty graphics at vt-1.1.0

The engine now handles chunked uploads, media limits, eviction, pending payloads, relative
placements, animation and captured image geometry. Core owns the terminal hooks for scroll
margins, history and screen clears, and preserving settings and dirty counters across screen
switches and reset. Core also needs to discard `Screen::kitty_loading` on a zero limit, or
the next upload after re-enabling can complete an old one. These hooks must land before main.
Output uses `kitty::render::resolve_captured`. The API adapter must drive `animation_tick` for
Betamax. The native app still needs to tick before rendering and schedule the returned delay.

## Verification

- All 261 graphics tests passed in debug and release, covering the 199 applicable upstream cases.
  The compositor matched Wuffs for 65,536 alpha pairs.
- `cargo test -p vt-diff --release --features reference --test kitty_graphics` compares pixels,
  placement geometry, replies, cursor and scrollback after each of 27 commands. All matched.
- The old comparison stayed at 54/181 curated, 5/94 seeds and 14,390 generated differences.
  With the expanded comparison on ad4f6cff, image differences fell from 1,302 to 964 in 30,308
  cases. The remaining corpus case is `clear_then_replace` (ED2). The 963 generated cases
  include clears, margin scrolling, resize and cursor differences. Recheck with the core and
  memory hooks using `cargo run -p vt-diff --release --features reference --example triage -- graphics`.
  Proof owns the final speed measurements and Betamax comparison.

[PR #328](https://github.com/joshka/qwertty-term/pull/328) matches
`graphics_exec.zig:1140,1194,1215`. Its original patch and authorship are preserved separately.
The 1.1 library produced no reply or placement on the first two chunks and one placement with
bytes 00 through 08 on the last. The replacement case also guards release builds against
displaying the old image on an intermediate chunk. The PR and issue were left untouched.

## Decisions to justify

- The renderer test `kitty_live_ids_track_storage_deletes` now checks that `d=A` retains
  unplaced images and frees visible ones. Both steps were verified with the pinned library.
- The PNG callback is a per-screen function pointer. It defaults to absent as in the library.
  The API adapter can dispatch to its own callback without global state in the engine.
- Promoted existing `flate2` and `png` dependencies for bounded decompression and optional PNG
  decoding. Either can be replaced through `ImageDecoder`.
- Unix `libc` calls cover descriptor paths and POSIX shared memory. File and shared-memory
  access default to off. Only macOS and Linux have local readers. The 13 Windows path and
  device tests are outside the plan.
- Resolve placement pointers through the page list, indexing large walks once. Use placement
  keys across scroll operations so removed placements cannot leave dangling pointers.
- The renderer orders fixed and relative placements deterministically after placeholder runs.
  Revisit the ordering if a comparison finds ties that affect overlapping images.
- `delete_range_commands` covers parser cases 1 through 6, including reversed and empty ranges.
  `delete_single_image_range_preserves_both_neighbors` covers storage cases 3 and 4 with both
  deletion modes and an additional neighbor. The 1.1 range is inclusive.
