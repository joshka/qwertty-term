# Memory lane

The 1.1 port covers page allocation, sets and maps, style conversion, physical line and byte
limits, generation checks, mixed-width pins, resize and reflow. Core can use
`resize_with_options`, `set_max_bytes`, `set_max_lines`, `mark_written`, `clear_cells_with_blank`,
`set_graphemes` and `IncreaseCapacity::HyperlinkCells`. Graphemes allow 64 extra codepoints.

Main already has the guard and regression test from `qsnqxwom`. Leave that change untouched.
The new reuse path rebuilds the requested layout. The original stale-width test still runs.

## Verification and remaining work

- Release and slow safety suites passed. The 1.1 differential gate lowered generated scrollback
  failures from 1,123 to 763 and full fuzz scrollback failures from 40 to 13. Curated prompt
  row and alternate cursor differences cleared. Recheck after core lands pending wrap, prompt
  handling and editing commands. Graphics placement movement is included in these counts.
- Opus review caught independent link-map growth, fragmented URI cloning and blank tracking.
  Regression tests cover all three and a discarded placement pin on resize from 10×6 to 17×4.
- Review measurements on 20k lines before final fixes, best release times in ms, parent to port.
  Plain feed 2.05 to 2.08, styled 15.6 to 8.0, two resizes plain 0.97 to 0.15 and styled
  1.11 to 0.39. Proof owns quiet-machine measurements and the coordinator runs workspace floors.
- Wait for core's write tracking before skipping work on blank rows. Blank flags are checked by
  integrity scans. Normal clears and scans still run.
- Defer compression, cold-memory reclamation and their tests until Betamax parity. Snapshot uses
  logical pages, so raw builder and detached page allocation tests wait for a consumer. Rust
  has no Zig allocator failure injection, Wasm pool or platform decommit APIs. The app's queues,
  split trees and unrelated compile-time helpers are outside the page engine.

## Decisions to justify

- Preserve Rust style fields and pointer access. Pack to canonical 128-bit values for hashing and
  interchange. Changing physical storage would require migrating field and pointer consumers.
- Keep infallible resize. Exhausting the absolute page limit can panic where Zig returns OOM.
  A fallible API would require propagating errors through the screen and terminal.
- Pool up to four standard buffers per list and zero them on reuse. Compaction alone requests
  exact backing. The pool can be replaced with OS decommit if later RSS measurements warrant it.
- The style hash matrix in `hash_distinguishes_same_value_in_different_fields` replaces
  `hash_distinguishes_styles`. It includes default, bold, palette, RGB and round-trip hashes.
- The former standard-page compaction test now checks shrinkage followed by a no-op, as in 1.1.
  The grapheme reflow test spreads data across cells to respect the new per-cell cap.
