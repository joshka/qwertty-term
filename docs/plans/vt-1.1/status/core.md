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

The comparison finds no difference from 1.1.0 in any area over 30,313 cases.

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
- `Screen` methods that take a `Pin` are safe functions but trust the pin, and `Pin::default()` is
  null. A review pointed this out for `select_word`. It is older than this work and applies to the
  whole pin API, so it stays until pins become a checked type.
- The unlanded changes `tuwtyutr` and `zorkqzsv` are the same diff, a tighter loop for writing wide
  cells. That loop had already landed, and the 1.1 fill has replaced it at the same cost. Both can
  be abandoned.
- `Options::max_scrollback` stays a byte count, where Zig has a byte and a line limit that can both
  be absent. `set_scrollback_max_bytes` and `set_scrollback_max_lines` cover the rest. Changing the
  option would break every caller, so do it with the next breaking release.
- `promptClickMove` is not ported. No C function needs it, only the app does.
- A style on a row of 65,535 cells overflows its 16-bit reference count, in `print` as in batches.
  1.1.0 has the same limit.
