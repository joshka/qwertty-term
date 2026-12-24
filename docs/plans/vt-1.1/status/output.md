# Output lane

Render state, formatter, search and highlights. Plan: [README](../README.md).

## Done

- **Formatter** (`formatter.rs`), all of `formatter.zig` at 1.1.0: `ECH` and `CUF` for blank
  cells, OSC 8 links, trailing blank rows, pending wrap, origin mode, selections, the HTML link
  allowlist, the byte-to-pin map, and every "extra". The comparison went from 54 to 10 curated
  cases, 5 to 0 fuzzer seeds and 14,390 to 3,243 generated cases. The curated ones left are
  `DECSTR`, `DECRQM` and other replies, which belong to `stream` and `core`.

## Next

1. `render/`, a field-for-field port of `render.zig`, for `api`. Image placements come from
   `kitty::render::resolve_captured` in the `graphics` lane.
2. Ask `proof` to compare the formatter's extras with the reference.
3. `search/` and `highlight.rs`.

## Blocking

Nothing.

## Known gaps

- The OSC parser replaces invalid UTF-8 in hyperlink URIs, where upstream keeps the bytes. The
  formatter handles raw bytes; `osc::Command::HyperlinkStart` holds a `String`.

- Modes 2033, 5522 and 9001 are missing from the VT output until the stream lane's mode table lands.
  The formatter walks that table, so it needs no change.
- The formatter reads the cursor's cell and pin, and a tracked selection's pins, through raw pointers.
  `Cursor::page_cell`, `Cursor::page_pin` and `Selection::track` are public, so safe code can hand it
  a dangling one, as it already can to the rest of `Screen`. Closing that means making those fields
  private, which is the memory lane's call.

## Decisions to justify

- Formatters write to `Output` (a `Vec<u8>` with an optional pin map) instead of a generic writer.
  One type keeps bytes and pins in step, and nothing streams the output yet.
- `Terminal::format` and `Screen::format` still return a `String` and replace invalid UTF-8. Use
  `TerminalFormatter` or `ScreenFormatter` for exact bytes.
- `Content::Range` is now `Content::Selection`, as upstream has it. Only tests used it.
