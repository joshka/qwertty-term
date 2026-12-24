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
- Fuzzing of the decoder, both kinds of restore, and output, resizes, image deletion and animation
  after a restore: `cargo +nightly fuzz run snapshot` in `crates/qwertty-term-vt/fuzz`.

## Next

- `DecodeOptions::compress_history` has no effect until `memory` lands page compression. One
  libghostty-rs test waits for it.
- Allocator failures are not tested.

## Decisions to justify

- **Narrow history is widened when it reaches the active area.** A snapshot can hold history pages
  narrower than the terminal, and adding rows can pull one down. 1.1.0 then indexes past the end of
  the page. We must not do that from safe Rust. Undo: remove `widen_active_pages` in
  `pagelist/resize.rs`.
- **A page with more than 65,534 cells becomes several pages.** Reference counts for styles and links
  are 16 bits wide, and 1.1.0 lets them overflow. The pages are added all or none, but use more bytes
  of the scrollback limit. Undo: build one page in `grid/restore.rs`.
- **A snapshot whose active area has a page narrower than the terminal is rejected.** 1.1.0 accepts
  it for a resize that stopped halfway. Undo: widen the page in `restore.rs`.
- **One page may not need more than 256 MiB,** because a few bytes can declare a huge page. 1.1.0 has
  no such limit. History as a whole is bounded only by the terminal's scrollback limits. `decode`
  holds every row in memory, so use `LiveDecoder` for a large history. Undo: raise `MAX_PAGE_BYTES`
  in `snapshot_format/mod.rs`. Going over it returns `LimitExceeded`, never `Invalid`.
- **Page counts and page boundaries are not compared.** Rows, resolved styles and links are.
