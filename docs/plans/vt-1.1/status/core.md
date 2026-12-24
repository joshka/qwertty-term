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

With `DECSTR`, `DECIC`, `DECDC` and the origin mode cursor columns dispatched in a scratch copy, the
comparison found no difference in cells, rows, cursor, pen, scrollback or images over 30,308 cases.

## Next

1. Scrollback limits as options, and jumping between prompts.
2. The remaining 1.1 tests: grapheme width parity, `IL` and `DL` across pages, `printSlice` fuzz.
3. Print fast paths, with before and after numbers.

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
  cells. It is not applied yet. Settle it with the 1.1 print fast paths, which rewrite that loop:
  measure both, then either keep it or abandon both changes.
