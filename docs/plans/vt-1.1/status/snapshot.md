# Snapshots

`qwertty_term_vt::snapshot_format` reads and writes the vt-1.1.0 binary snapshot, restores it into a
terminal, and saves half-parsed input so that a stream can continue from it.

## How to use it

| Need                                      | Call                                                                  |
| ----------------------------------------- | --------------------------------------------------------------------- |
| Save a terminal                           | `State::capture(&terminal).encode()`                                  |
| Save a stream, with half-parsed input     | `State::capture_stream(&stream)?.encode()`                            |
| Restore in one go                         | `State::decode(&bytes)?`, then `restore()` or `resume(max_bytes)`     |
| Show the screen first, history afterwards | `LiveDecoder::ready(&mut reader, options)?`, then `advance` in a loop |
| Keep half-parsed input for later saving   | `Stream::set_continuation_max_bytes`; 0 turns it off                  |

`advance` returns `None` after the end record and leaves later bytes unread. It reports zero rows or
bytes for a record that no longer applies, for example history after a change of width.

To compare hidden state with 1.1.0, compare `header` and `screens` of two `State` values. The C
constructor sets `shell_redraws_prompt` to false, so set that on the Rust side first.

## Finished

- Encoder, one-shot and live restore, continuations, Kitty images, animations and placements.
- The damaged snapshot that only Rust accepted (`dis1601.bin` from the first review, now
  `testdata/damaged-cursor-style.hex`). Rerun on 2026-12-24: 1.1.0 rejects it, and so do both of our
  decoders, with the "cursor style capacity" error added in change `qtxkukpz`. Its cursor has a
  style, but its page only has room for one.
- Snapshots from each engine restored in the other, then more output written to both and compared.
- `DecodeOptions::compress_history` compresses history pages as they arrive.
- Fuzzing of the decoder, both kinds of restore, and output, resizes, image deletion and animation
  after a restore: `cargo +nightly fuzz run snapshot` in `crates/qwertty-term-vt/fuzz`.

## Next

Nothing. Allocator failures are not tested.

## Decisions to justify

- **Restored pages take the terminal's width.** Rows are padded or cut like a resize without reflow.
  1.1.0 keeps the width of each page in the snapshot, but its renderer asserts that they match
  (`render.zig:1208`) and other readers index past the end of a narrow page. Safe Rust must not do
  that. 1.1.0 itself only writes another width if a resize runs out of memory halfway. What differs:
  text past the terminal's width is lost, a narrow row that wraps gets blanks before the next row,
  and a snapshot taken after such a restore has the new widths. Decoding a snapshot and encoding it
  again still gives the same bytes. Undo: `native` in `grid/restore.rs`, after making every reader
  in the crate use the width of the page.
- **A page with more than 65,534 cells becomes several pages,** at restore and when a resize packs
  rows into a large page. Reference counts for styles and links are 16 bits wide, and 1.1.0 lets them
  overflow. The pages are added all or none, but use more bytes of the scrollback limit. Undo:
  `Capacity::limit_rows`. A terminal over 49,000 columns wide can still overflow them without a
  snapshot, as in 1.1.0.
- **Restored pages may own 256 MiB, plus what the snapshot's rows pay for.** Otherwise a few KB can
  declare over 1 GB of nearly empty pages. 1.1.0 has no such limit. A row pays for its own cells up
  to 512 columns, plus 64 bytes for each stored cell and 192 for the row. So history of any length
  fits in a terminal up to 512 columns wide. In a wider one, a history over 256 MiB with short lines
  loses its oldest rows, as at a scrollback limit. `LiveDecoder` then reports zero rows for those
  pages, but `restore` doesn't say so. Too much active area returns `LimitExceeded`. Undo: `Budget`
  in `grid/restore.rs`. Small inputs can still claim a lot: 852 KiB with one letter in each of
  200,000 rows of 512 columns took 791 MiB. The terminal that wrote it needs as much. Callers who
  don't trust the source should limit the input's size, or `max_scrollback_bytes` in its header.
- **Decoding has its own limits.** One page may not need more than 256 MiB when decoded, and
  `LiveDecoder` reads at most 512 MiB before READY. Going over returns `LimitExceeded`, never
  `Invalid`. A decoded cell takes 64 bytes and can come from one byte, so decoding used about 45
  times the input in one measurement. Callers who don't trust the source should limit its size.
  `decode` holds every row, so use `LiveDecoder` for a large history. Undo: the constants in
  `snapshot_format/mod.rs`.
- **Pages are sized from their contents, not from the capacities in the snapshot.** Those can't be
  trusted. When history already fills its byte limit and is rich in links, the new pages can be
  larger, and the oldest rows are dropped: 3,779 rows became 3,372 with one unique link per line and
  a 4 MiB limit. Undo: use the capacity from the wire in `grid/restore.rs`.
- **A row of 65,535 cells that all share one style or link is rejected** with `LimitExceeded` in the
  active area, and dropped with older rows in history. The 16-bit count has no room for the cursor.
- **Reflow drops the style and link of a background-colour cell,** and the colour if the cell is part
  of a wide character. Terminal output never makes such a cell, but a snapshot can. 1.1.0 copies the
  IDs without counting them (`PageList.zig:2425`), so they later refer to nothing, and it can
  separate the halves of a wide character. Undo: `write_cell` in `pagelist/reflow.rs`, by copying
  everything properly.
- **Page counts and page boundaries are not compared.** Rows, resolved styles and links are.
