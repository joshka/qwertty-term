# core status

Owns `terminal/`, `screen/` and `tabstops.rs`.

## Finished

- Printing: character sets and single shifts, codepoints past the character set range, pending
  wrap, variation selectors and grapheme widening.
- Cursor movement with margins, `DECIC`, `DECDC`, `DECBI`, `DECFI`, `DECSTR` and `RIS`. The stream
  lane dispatches them.
- Moving and erasing rows: wraps and spacer heads next to `IL` and `DL`, erase, `ED 2` at a prompt.
- Resize: pending wrap, prompt redraw, `resize_pull_scrollback`, and the saved cursor.
- Images: scroll margins, history and screen erases, reset, and settings for a new screen.
- Blank rows are skipped when printing, clearing and looking for a prompt.
- Tab stops.
- Word and line selection, `SGR` sequences applied as a whole, and `REP` in batches.

- Batched printing: ASCII from bytes, text inside links, mapped character sets, text that mixes wide
  and narrow characters, and text with grapheme clustering on. It is in `terminal/print_slice.rs`.
- Scrolling between prompts, and which media images may load from.

The comparison finds no difference from 1.1.0 in any area over 34,224 cases. An earlier version of
this file said so too soon: 1,576 cases then differed in `dirty` and 22 in `row-ids`. They had four
causes:

- A row that scrolling puts back into use was marked blank, so erasing it did not mark it dirty.
- `resize` did not hold an extra reference to the cursor's style and link, which decides whether the
  page grows when they are added again.
- The hash of a link was not Zig's (see the decisions below).
- `image_placements_generation` did not change for rows with Kitty placeholders that draw nothing.

All 17 tests in `terminal/tests_print_slice.rs` pass under Miri, which found no undefined behavior.
There the two fuzz tests run a 25th of their rounds, and the two tests that print onto a new page
run only the batched path, with one scrollback size. To repeat it with a nightly that has Miri:
`cargo miri test -p qwertty-term-vt --lib -- terminal::tests_print_slice`.

Batched printing, in millions of instructions for 16 MiB of `profile_streams` input:

| Stream       | Before | After |
| ------------ | -----: | ----: |
| ascii        |   2552 |  2484 |
| utf8         |   3981 |  3652 |
| cjk          |   2821 |  2915 |
| cjk-mixed    |   4274 |  4081 |
| linked       |   7748 |  4936 |
| line-drawing |   5550 |  2862 |
| clustered    |   5440 |  4223 |
| sgr          |   4825 |  4486 |

### Compared with `main` and 1.1.0

Instructions per input byte of `profile_streams`, the lowest of three runs. They vary by about 3% on
a busy machine.

| Stream        | `main` |  Ours | 1.1.0 |
| ------------- | -----: | ----: | ----: |
| ascii         |   28.8 |  15.0 |  14.5 |
| utf8          |   73.6 |  50.8 |  43.1 |
| sgr           |  165.9 | 126.7 |  99.5 |
| dense         |  116.4 |  60.9 |  46.9 |
| cursor        |  116.6 |  85.5 |  74.7 |
| cjk           |   38.4 |  40.2 |  22.9 |
| cjk-mixed     |        |  57.4 |  34.8 |
| clustered     |        |  66.0 |  38.0 |
| erase         |   39.9 |  17.7 |  20.8 |
| redraw        |   33.6 |  17.5 |  13.8 |
| scrolling     |  312.4 | 318.6 | 278.2 |
| scroll-region |  306.0 | 310.3 | 265.2 |

`utf8` had become slower than `main` (80.8) because the stream ended a run of text at every ASCII
byte, so `héllo` took three print calls. 1.1.0 decodes everything up to the next ESC at once. The
stream now decodes ASCII runs shorter than 16 bytes together with the text next to them.

Ideas for the rest of the gap, largest first by profile. None is started:

- `sgr`, `dense`: `Emitted::from_action` copies each CSI sequence with all its parameters out of the
  parser before dispatch. Lending the parser's own buffers would avoid that. It needs the parser and
  the handler borrowed apart from each other.
- `sgr`, `dense`: `Style` is a struct of enums that is packed again for each hash. 1.1.0 keeps it as
  128 packed bits. Only comparing it as bits did not help.
- `cjk`: 1.1.0 decodes UTF-8 with SIMD. A loop for three-byte sequences would be the first step.
- `cjk`, `clustered`: every codepoint looks up its properties in three tables, and some do it twice.

## Next

Timings from the proof lane on a quiet machine. The table above only counts instructions.

The 1.1 tests without a port are the ones that make Zig's allocator fail, the ones that pass a value
the terminal owns back to its own setter (Rust does not allow that call), and `promptClickMove`.

## Blocking

Nothing.

## Decisions to justify

- `Terminal::new` still panics on zero dimensions, and the new `Terminal::try_new` returns an error.
  This keeps every existing caller working. To undo it, make `new` fallible.
- `Terminal::new` leaves `shell_redraws_prompt` on, as Zig's `Terminal.init` does. The C constructor
  turns it off, so `vt-diff` does too. The embedder API has to do the same.
- Three `pagelist/` changes came with the resize work: the prompt iterator accepts a continuation row
  with no prompt above it, `ResizeBlank::start` is a tracked pin, and marking a row dirty no longer
  marks it as written.
- The entry points of this work that take a caller's pins check them first:
  `SelectionGesture::press` and `drag`, `Content::Selection` in the formatter, and
  `Screen.selection` in the render state. The `select_word`, `select_word_between`, `select_line`
  and `select_output` methods do too. A pin that is null, stale, out of bounds or from another
  terminal selects nothing and formats as no content. The check (`PageList::find_pin`) compares page
  pointers in one walk over the pages and returns the pin with the list's own pointer, so nothing
  reads through the caller's. If a new page reuses the address of an old one, an old pin can point
  to other text. Likewise, a tracked selection that was released is accepted if the same list has
  reused its slots for other pins. Both read live memory, but the position can be wrong.
- The rest of the pin API, such as `Screen::select`, `PageList::track_pin` and the snapshot's use of
  the public field `Screen.selection`, still consists of safe functions that trust the pin. That is
  older than this work, and it stays until pins become a checked type.
- The unlanded changes `tuwtyutr` and `zorkqzsv` are the same diff, a tighter loop for writing wide
  cells. That loop had already landed, and the 1.1 fill has replaced it at the same cost. Both can
  be abandoned.
- `Options::max_scrollback` stays a byte count, where Zig has a byte and a line limit that can both
  be absent. `set_scrollback_max_bytes` and `set_scrollback_max_lines` cover the rest. Changing the
  option would break every caller, so do it with the next breaking release.
- `promptClickMove` is not ported. No C function needs it, only the app does.
- A style on a row of 65,535 cells overflows its 16-bit reference count, in `print` as in batches.
  1.1.0 has the same limit.
- Links are hashed with a port of Zig's Wyhash. Which hashes collide decides when the link set is
  full. The page then grows and every row is redrawn, so any other hash redraws at other times than
  1.1.0. `hash_is_the_same_as_in_zig` checks it. Styles already had Zig's hash. Map keys don't, as
  only the number of entries makes a map grow.
- Shrinking the height gives the cursor's page a new serial if it trims a blank row. `resize` then
  takes the page for a new one and does not release its extra references, so that style and link stay
  in the page until it is freed. 1.1.0 does the same, and it affects when the page grows.
- `image_placements_generation` also changes when a smaller overscan request drops the only
  placeholder row. 1.1.0 misses this and keeps the old value, although its list of placements has
  changed. A frame would then keep an image that is gone, so this one difference stays. No case in
  the comparison changes the overscan.
