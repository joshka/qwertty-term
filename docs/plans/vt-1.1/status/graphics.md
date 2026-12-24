# Kitty graphics at vt-1.1.0

The engine now handles chunked uploads, media limits, eviction, pending payloads, relative
placements, animation and captured image geometry.
Screen reset and the first alternate screen inherit the image limits, including the temporary
directory. A zero limit discards pending uploads. Output uses `kitty::render::resolve_captured`
and the API adapter exposes `animation_tick`. The native app still needs to tick before
rendering and schedule the returned delay.

## Verification

- All 261 graphics tests passed in debug and release, covering the 199 applicable upstream cases.
  The compositor matched Wuffs for 65,536 alpha pairs.
- `cargo test -p vt-diff --release --features reference --test kitty_graphics` compares pixels,
  placement geometry, replies, cursor and scrollback after each of 27 commands. All matched.
- The integrated baseline at 68888b61 has zero known graphics differences, down from 1,302.
  Proof owns the final speed measurements and Betamax comparison.
- Both `keeps_temporary_directory` tests check the inherited path. Where the system temp
  directory is outside the built-in locations, they also check EINVAL and file preservation.

[PR #328](https://github.com/joshka/qwertty-term/pull/328) matches
`graphics_exec.zig:1140,1194,1215`. Its original patch and authorship are preserved separately.
The 1.1 library produced no reply or placement on the first two chunks and one placement with
bytes 00 through 08 on the last. The replacement case also guards release builds against
displaying the old image on an intermediate chunk. The PR and issue were left untouched.

## Decisions to justify

- Rust API change matching `graphics_image.zig:81`: use `Limits::all_with_temp_dir(path)`
  in place of `Limits::ALL`. Set `Limits::temporary_directory` to enable temporary files,
  replacing the separate flag and storage path. Limits now clone a shared path and
  `LoadingImage::init` borrows them. This keeps directory restrictions with the permission.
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
