# core status

Owns `terminal/`, `screen/` and `tabstops.rs`.

## Finished

- Printing: character sets and single shifts, codepoints past the character set range, pending
  wrap, variation selectors and grapheme widening.
- Cursor movement with margins, `DECIC`, `DECDC`, `DECBI`, `DECFI`, `DECSTR` and `RIS`.
- Terminal options and setters for the default cursor and `DECRQCRA` variant, `resize_with`, and the
  SGR and `modifyOtherKeys` reports.

## Next

1. `IL` and `DL` wrap handling, erase, and `ED 2` at a prompt.
2. Resize with a pending wrap and prompt redraw, then the remaining `Screen` changes.
3. Selection, selection gestures and tab stops.
4. Memory and graphics interfaces: blank rows, scrollback limits, scroll margins, image state.
5. Print fast paths, with before and after numbers.

## Blocking

Nothing.

## Decisions to justify

- `Terminal::new` still panics on zero dimensions, and the new `Terminal::try_new` returns an error.
  This keeps every existing caller working. To undo it, make `new` fallible.
- The unlanded changes `tuwtyutr` and `zorkqzsv` are the same diff, a tighter loop for writing wide
  cells. It is not applied yet. Settle it with the 1.1 print fast paths, which rewrite that loop:
  measure both, then either keep it or abandon both changes.
