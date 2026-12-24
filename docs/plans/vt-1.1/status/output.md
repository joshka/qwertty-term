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
- **Search** (`search/`): `ScreenSearch`, `TerminalSearch` and the 1.1 changes to the sliding window,
  page list, active area and viewport searches. `highlight.zig` didn't change in 1.1.
- **Review** of the render state and search by a fresh Claude Opus agent. It found no use after free
  or double release. Fixed: an overflow when pruning left one byte less than the needle, a render
  state reused for another terminal keeping its rows, and two panics when a caller replaces rows in
  `row_data`. Fuzzing the fixed code against fresh states and searches leaves only the two
  differences listed below, which upstream has too.

## Next

1. Explain the rest of the render differences below, once `proof` lands its comparison.
2. Speed of the formatter and render state, measured by `proof`.

## Blocking

Nothing.

## Known gaps

- `proof` compared the render state with the reference after every step of 30,313 cases. In 27 it
  differs while the engine state agrees. That was before `core` landed its image hooks, which fix one
  known cause: images didn't move on a scroll that adds no scrollback. In another, the placements
  generation doesn't change on `ED 2` with an image shown. The other causes are unknown until
  `proof` runs the comparison again.
- "render update retries rows after OOM" isn't ported: allocation failure aborts in Rust. The tests
  of upstream's image caches have no counterpart, because there is no such cache here.
- Seven search tests aren't ported. Three inject allocation failures or count allocations: the two
  "reloadActive partial history cleanup" tests and "fingerprint only allocates on changes". Four
  need features `PageList` doesn't have yet, compressed pages and restored history: "compressed
  history match spanning page boundary remains compressed", "feed discovers pages prepended after
  exhaustion", "feed after complete discovers prepended history pages" and "feed after complete
  discovers prepended snapshot history".
- `TerminalSearch::viewport_matches` can miss text that was written in the active area and then
  scrolled out of it between two feeds, while the viewport didn't move. Upstream has the same logic.
  Fuzzing found no other wrong result.
- Writing over a wide character that wrapped clears the spacer it left on the row above without
  marking that row dirty, as upstream does, so an incremental render state keeps the old spacer.
  Both draw as a blank.
- Moving a search between two live terminals leaves its pins in the first one. It is documented, and
  upstream requires the same terminal on every call.
- Modes 2033, 5522 and 9001 are missing from the VT output until the stream lane's mode table lands.
  The formatter walks that table, so it needs no change.
- The formatter reads the cursor's cell and pin, and a tracked selection's pins, through raw pointers.
  `Cursor::page_cell`, `Cursor::page_pin` and `Selection::track` are public, so safe code can hand it
  a dangling one, as it already can to the rest of `Screen`. Closing that means making those fields
  private, which is the memory lane's call.

## Decisions to justify

- The active search reads its pages top to bottom, without the wrapped page above them. Upstream adds
  that page, newest first, and finds every match on it again in the history: one wrapped line with
  7,029 matches reports 13,795 in libghostty 1.1.0.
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
  instead, and let the render state land before that review
  because `api` and `proof` were waiting for it.
