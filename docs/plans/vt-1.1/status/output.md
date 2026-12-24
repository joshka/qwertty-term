# Output lane

Render state, formatter, search and highlights. Plan: [README](../README.md).

## Done

- **Formatter** (`formatter.rs`), all of `formatter.zig` at 1.1.0: `ECH` and `CUF` for blank
  cells, OSC 8 links, trailing blank rows, pending wrap, origin mode, selections, the HTML link
  allowlist, the byte-to-pin map, and every "extra". Landing it removed 50 of the listed corpus and
  seed differences and cut the generated ones from 14,381 to 3,221 for VT. In 30,313 cases, none
  differs only in the formatter's output: wherever it differs, so do the cells, cursor or pen.
- **Render state** (`render.rs`), a field-for-field port of `render.zig` with overscan, row IDs,
  highlights, link cells and image placements. Placements come from
  `kitty::render::resolve_captured`.

## Next

1. Fix what the review of the render state and search finds. This has to happen before `vt-1.1` goes
   to `main`.
2. `search/`: written, landing after that review. `highlight.zig` didn't change in 1.1.
3. Explain the rest of the render differences below, once `proof` lands its comparison.
4. Speed of the formatter and render state, measured by `proof`.

## Blocking

Nothing.

## Known gaps

- `proof` compared the render state with the reference after every step of 30,313 cases. In 27 it
  differs while the engine state agrees. Two causes are known: images don't move on a scroll that
  adds no scrollback, which needs the hook below, and the placements generation doesn't change on
  `ED 2` with an image shown, probably because `core` doesn't clear images there yet. How many of
  the 27 these explain is unknown.
- Two render tests are ignored until `core` lands the hooks they name:
  `overscan_row_ids_on_in_place_rewrite` needs `invalidateNodeLayout` in the `Screen` scroll
  functions, and `region_scroll_moves_placements` needs `scrollMarginsBegin` in `Terminal::index`.
- "render update retries rows after OOM" isn't ported: allocation failure aborts in Rust. The tests
  of upstream's image caches have no counterpart, because there is no such cache here.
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
- The render state finds image placements again whenever they may have changed, where upstream
  caches everything but the position. It does nothing on a frame without images, or when only text
  changed and no placement is virtual. Undo by porting `Kitty.Data` if a benchmark shows it matters.
- `image_placements_generation` changes only when the list of placements does. Upstream also changes
  it for some updates that leave the list the same, which its documentation allows.
- Each `PageList` has an ID from a process-wide counter. A search checks it before following its
  pins, because another list can reuse a pin's address. Upstream relies on the caller here.
- Changing the overscan request always redraws. Upstream compares only the number of rows, so moving
  rows from above to below keeps the old ones when no overscan rows exist.
- Codex didn't review the render state and search, though the plan asks for it because they add
  `unsafe`. OpenAI's safety filter stopped it twice. The coordinator chose a fresh Claude Opus agent
  instead, which also runs the tests under Miri, and let the render state land before that review
  because `api` and `proof` were waiting for it.
