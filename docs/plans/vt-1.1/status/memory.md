# Memory lane

The 1.1 port covers page allocation, sets and maps, style conversion, physical line and byte
limits, generation checks, mixed-width pins, resize and reflow. Core can use
`resize_with_options`, `set_max_bytes`, `set_max_lines`, `mark_written`, `clear_cells_with_blank`,
`set_graphemes` and `IncreaseCapacity::HyperlinkCells`. Graphemes allow 64 extra codepoints.

Main already has the guard and regression test from `qsnqxwom`. Leave that change untouched.
The new reuse path rebuilds the requested layout. The original stale-width test still runs.

## Compression and history import

History import landed in `1e7cb66372cc` and compression in `8c2cc9f21657`.
`PageList::from_pages` installs decoded pages oldest first. `prepend_history` enforces
both budgets. `Terminal::compress` operates on primary history and `compression_activity`
reports the scheduling token. The API lane owns the C entry points. Snapshot owns capture
through `Node::preserved_page`, which also lets search leave compressed history cold.

- Release and slow safety each passed 2,564 unit tests with two existing skips. The release run
  included the extended LZ4 suite and 25 integration tests. Reference comparison passed.
  Miri with tree borrows passed 28 distinct tests in two batches (24 and 5, one overlap).
  Native checks ran on Darwin. Linux, FreeBSD and Windows reclamation need host coverage.
- For 1,800-line plain, truecolor, Unicode and OSC 8 histories, cold and resident terminals
  matched on snapshots and text dumps, then on snapshots after reflow to 47, 132 and 80 columns.
- Proof has the paired `target/mem-perf-{old,new}` feed binaries for quiet timing. They
  compare 36696512 with the port on 20,000 plain and CRLF-terminated lines.
- Direct Zig 0.17.1 comparison of `compress/lz4.zig` at the frozen tag against Rust produced
  identical blocks for all 3,350 inputs. Both decoded each other's output and rejected short
  buffers. Cases include sizes 0–260, the 64 KiB boundary, random and periodic data, mutated
  patterns and a 393,216-byte page. The local probe is `target/check-codec.{rs,zig}`.
- With 10,000 identical text lines at 80×24, 16 of 17 pages compressed to 74,735 bytes.
  Estimated resident backing plus encoded storage fell from 6,684,672 to 467,951 bytes.
  Virtual bytes stayed at 6,684,672. This measures page accounting, not process RSS.
- Opus checked the codec, padding, traversal and restoration against 1.1. Fixed the FreeBSD
  remap failure path, erase activity and a second decode on wrapped search. Sent the snapshot
  and compatibility findings to those owners. Four search tests exercise cold matches and
  prepended pages, including delivery to a completed terminal search one page at a time.

## Scrollback retention follow-up

The standard style set now budgets 104 packed items at 32 bytes each. Rust's 28-byte
items previously left 416 extra bytes for rows. At 41 columns this moved eviction by one
row per page. Native macOS arm64 matched all 432 row counts in the API retention probe
(12 sizes, six workloads, six checkpoints). The pool reserves untouched mappings and
accounts for them on reset, clone and import. Erase and prune mark activity once each.

With the API compression wrapper from `tuuqqswu`, all 840 randomized steps agreed on
rows, page counts, virtual bytes, compressed page counts, activity, result and drain steps.
Snapshot encoding was stubbed in this replay. Encoded lengths and derived resident bytes
can differ because native field layouts differ. See `production_page_row_counts_match_reference`,
`virtual_bytes_follow_builder_clone_and_reset` and `erase_and_prune_mark_activity_once_per_operation`.

## Resident page access

Neither engine compresses during output. The 1.1 renderer schedules an incremental step
after 250 ms idle (`renderer/Thread.zig:773–850`). Embedders request compression explicitly.
Rust now checks residency before borrowing the encoded block and resolves row and cell
pointers from a single base. Against the same pre-compression binary, the median time ratio
on 20,000 lines fell from 1.14 to 1.03–1.04 for scrolling and 1.04 to 1.00–1.01 for plain
output. Proof ran alternating pairs on macOS with some unrelated compiler activity.
Inlining page growth gave no clear further gain and was left out.

## Verification and remaining work

- Release, slow safety and reference gates passed. After core landed at `feff9eed`, the
  10,000 wide cases had 217 scrollback differences, down from 744. The full fuzz set had none.
  Each reduced case involved one missing stream dispatch (98 DECDC, 40 DECIC, 79 DECSTR).
  A local probe reproduced all 217 and cleared all 217 by dispatching those three commands
  to the existing Terminal methods. Stream owns that change.
- Snapshot findings fixed in `00842753021a`. See `column_shrink_clears_split_wide_character`
  for non-reflow shrink and `grapheme_length_limits` for append and batch writes of 100
  suffixes retaining the first 64. Both live probes matched decoded 1.1 headers and screens
  on `f1f2241d` (alternate 10×4 to 5×4 after four 界, and a with 100 U+0301).
- On 5,000 extra sequences of resizes, CRLF, ASCII and wide text on grids 1–15 columns wide,
  scrollback differences fell from 227 to zero after core landed pending-wrap handling.
- Removing history now clears the discarded flag on the internal viewport pin. Tests cover
  uncached and cached offsets, surviving anchors and partial erasure.
- Opus review caught independent link-map growth, fragmented URI cloning and blank tracking.
  Regression tests cover all three and a discarded placement pin on resize from 10×6 to 17×4.
- Review measurements on 20k lines before final fixes, best release times in ms, parent to port.
  Plain feed 2.05 to 2.08, styled 15.6 to 8.0, two resizes plain 0.97 to 0.15 and styled
  1.11 to 0.39. Proof owns quiet-machine measurements and the coordinator runs workspace floors.
- Zero clears, trailing blank scans and scroll clear now skip known blank rows. Nonzero fills
  still run. Core landed the screen and terminal skips. Writers must use `mark_written`
  because setting the dirty flag alone now preserves the blank hint.

## Upstream test audit

Counts refer to the 317 cases in the frozen memory list. Ported means a dedicated Rust test.
Grouped means another test exercises the case, often in a loop over both directions or modes.

| Zig file                  | Ported | Grouped | Omitted | Coverage or reason                                                       |
| ------------------------- | -----: | ------: | ------: | ------------------------------------------------------------------------ |
| PageList                  | 57     | 87      | 4       | Breakdown below                                                          |
| page                      | 11     | 15      | 0       | Metadata, grapheme caps, layouts and clone failures share fixtures       |
| bitmap_allocator          | 20     | 0       | 0       | Word crossings, allocation hints and bounds                              |
| hash_map                  | 16     | 11      | 0       | Capacity, churn and oracle tests in offset_map                           |
| ref_counted_set           | 7      | 0       | 0       | Reaping, deduplication and iteration in ref_set                          |
| style                     | 4      | 16      | 0       | VT and HTML color matrices                                               |
| fraction                  | 0      | 1       | 0       | Stream tests color::tests::parse_fraction                                |
| compress/Page             | 1      | 3       | 0       | Round trip, scratch, incompressible input and malformed retry            |
| compress/lz4              | 0      | 12      | 0       | Limits, literal and offset vectors, overlap, lengths and malformed input |
| compress/lz4_differential | 2      | 0       | 0       | Light and GHOSTTY_LZ4_SLOW sweeps, mutations and truncations             |
| mem                       | 0      | 4       | 0       | Dirty prefix, retained mappings and conditional FreeBSD checks           |
| untouched_pool            | 0      | 2       | 3       | Idle and reused buffers tested, no standalone pool API                   |
| wasm_page_pool            | 0      | 0       | 1       | No Wasm allocator                                                        |
| blocking_queue            | 0      | 0       | 3       | App queues outside page engine                                           |
| circ_buf                  | 0      | 0       | 8       | No circular buffer in the page list                                      |
| comptime_int_set          | 0      | 0       | 5       | Zig compile-time lookup helper                                           |
| limited_allocator         | 0      | 0       | 3       | No allocator wrapper, graphics tests allocation limits                   |
| message_data              | 0      | 0       | 2       | App messages outside page engine                                         |
| segmented_list            | 0      | 0       | 2       | No segmented list in the page engine                                     |
| split_tree                | 0      | 0       | 17      | App panes outside page engine                                            |

PageList omits four allocation failure injections for init, grow, builder finish and detached
allocation. Those APIs abort on allocation failure. Compression uses fallible scratch and
retained allocations. Its tests simulate allocation and decommit failures separately.
PageList cases share tests for import, cursor progress, replacement, pruning, viewport
exclusion, lazy restore and accounting. The terminal search fixture supplies decoded pages
directly. The snapshot lane owns the wire decoder.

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
- A resize checks for memory first, and returns `ResizeError::OutOfMemory` without changing
  anything. Zig returns the error at the point where memory runs out, and can leave pages of
  different widths, which safe Rust must not have. The check is an estimate: a row may need an
  eighth of the page limit for its links and graphemes, and the system must give out the memory for
  the wider rows once. If something else takes it in between, the resize panics with a message.
- Port the 1.1 raw LZ4 codec to preserve match choice and the short output limit. A replacement
  must reproduce those vectors. Normalize padded Rust fields in aligned scratch before encoding.
- Dedicated mappings allow strict decommit without replacing allocator pages. Miri simulates
  decommit by zeroing the range. Unmapped allocator fallbacks stay resident.
- Reclaim up to four idle pool mappings. The former idle sentinel test now checks reuse and
  zeroing after reclaim. Zig's untouched sentinel tests the underlying free list separately.
- Keep metadata accessible and restore at the private backing pointer. A temporary page view
  preserves residency for search and capture. Both can be replaced by a node storage enum
  if all direct metadata users migrate.
- The style hash matrix in `hash_distinguishes_same_value_in_different_fields` replaces
  `hash_distinguishes_styles`. It includes default, bold, palette, RGB and round-trip hashes.
- The former standard-page compaction test now checks shrinkage followed by a no-op, as in 1.1.
  The grapheme reflow test spreads data across cells to respect the new per-cell cap.
