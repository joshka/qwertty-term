# Memory lane

The 1.1 port covers page allocation, sets and maps, style conversion, physical line and byte
limits, generation checks, mixed-width pins, resize and reflow. Core can use
`resize_with_options`, `set_max_bytes`, `set_max_lines`, `mark_written`, `clear_cells_with_blank`,
`set_graphemes` and `IncreaseCapacity::HyperlinkCells`. Graphemes allow 64 extra codepoints.

Main already has the guard and regression test from `qsnqxwom`. Leave that change untouched.
The new reuse path rebuilds the requested layout. The original stale-width test still runs.

## Verification and remaining work

- Release and slow safety suites passed. The first landing lowered generated scrollback
  failures from 1,123 to 763 and full fuzz scrollback failures from 40 to 13. Curated prompt
  row and alternate cursor differences cleared. Recheck after core lands pending wrap, prompt
  handling and editing commands. Graphics placement movement is included in these counts.
- Snapshot findings fixed in `00842753021a`. See `column_shrink_clears_split_wide_character`
  for non-reflow shrink and `grapheme_length_limits` for append and batch writes of 100
  suffixes retaining the first 64. Both live probes matched decoded 1.1 headers and screens
  on fa3e39cf plus this change (alternate 10×4 to 5×4 after four 界, and a with 100 U+0301).
- In 5,000 additional resize sequences on grids 1–15 columns wide, 227 scrollback counts
  differed. Applying only the pending-wrap correction from Screen.zig in a local probe
  reduced that to zero. Repeat when core lands resize.
- Removing history now clears the discarded flag on the internal viewport pin. Tests cover
  uncached and cached offsets, surviving anchors and partial erasure.
- Opus review caught independent link-map growth, fragmented URI cloning and blank tracking.
  Regression tests cover all three and a discarded placement pin on resize from 10×6 to 17×4.
- Review measurements on 20k lines before final fixes, best release times in ms, parent to port.
  Plain feed 2.05 to 2.08, styled 15.6 to 8.0, two resizes plain 0.97 to 0.15 and styled
  1.11 to 0.39. Proof owns quiet-machine measurements and the coordinator runs workspace floors.
- Zero clears, trailing blank scans and scroll clear now skip known blank rows. Nonzero fills
  still run. Core owns screen clears, prompt search and printing. Keep dirty writes conservative
  until every writer invalidates the blank hint independently.

## Upstream test audit

Counts refer to the 317 cases in the frozen memory list. Ported means a dedicated Rust test.
Grouped means another test exercises the case, often in a loop over both directions or modes.

| Zig file                  | Ported | Grouped | Omitted | Coverage or reason                                                 |
| ------------------------- | -----: | ------: | ------: | ------------------------------------------------------------------ |
| PageList                  | 57     | 52      | 39      | Breakdown below                                                    |
| page                      | 11     | 15      | 0       | Metadata, grapheme caps, layouts and clone failures share fixtures |
| bitmap_allocator          | 20     | 0       | 0       | Word crossings, allocation hints and bounds                        |
| hash_map                  | 16     | 11      | 0       | Capacity, churn and oracle tests in offset_map                     |
| ref_counted_set           | 7      | 0       | 0       | Reaping, deduplication and iteration in ref_set                    |
| style                     | 4      | 16      | 0       | VT and HTML color matrices                                         |
| fraction                  | 0      | 1       | 0       | Stream tests color::tests::parse_fraction                          |
| compress/Page             | 0      | 0       | 4       | Deferred until Betamax parity                                      |
| compress/lz4              | 0      | 0       | 12      | Same compression dependency                                        |
| compress/lz4_differential | 0      | 0       | 2       | Same compression dependency                                        |
| mem                       | 0      | 0       | 4       | No OS decommit or recommit yet                                     |
| untouched_pool            | 0      | 2       | 3       | Idle and reused buffers tested, no standalone pool API             |
| wasm_page_pool            | 0      | 0       | 1       | No Wasm allocator                                                  |
| blocking_queue            | 0      | 0       | 3       | App queues outside page engine                                     |
| circ_buf                  | 0      | 0       | 8       | No circular buffer in the page list                                |
| comptime_int_set          | 0      | 0       | 5       | Zig compile-time lookup helper                                     |
| limited_allocator         | 0      | 0       | 3       | No allocator wrapper, graphics tests allocation limits             |
| message_data              | 0      | 0       | 2       | App messages outside page engine                                   |
| segmented_list            | 0      | 0       | 2       | No segmented list in the page engine                               |
| split_tree                | 0      | 0       | 17      | App panes outside page engine                                      |

PageList omissions are eight builder and detached allocation cases (snapshot uses logical
pages), 29 compression, pool accounting and residency cases, and two allocation failure
injections (init and grow). The Rust allocation API cannot inject those failures.

- Both pin directions share exact-multiple and maximum-distance tests. The pruning matrix
  covers partial erase, repeated split and front or middle replacement. Line limits exercise
  immediate pruning, raising, page floors, unrounded larger limits and the smaller byte cap.
- Resize matrices cover wide runs, prompt marks, pin backfill, compact and regrow, and
  grapheme retries when the hyperlink allocation fails. The lossy clone matrix checks string
  accounting on strict failure too. Row tests combine style, placeholder, prompt and blank flags.
- Map tests combine removal, reinsertion at maximum load and repeated fetch-remove. The
  random oracle checks live values. Growth tests include sparse links, narrow terminals,
  recycled layouts, split flags and oversized pages that still overlap the active screen.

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
