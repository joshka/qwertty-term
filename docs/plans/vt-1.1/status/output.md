# Output lane

Render state, formatter, search, highlights and tmux control mode. Plan: [README](../README.md).

## Done

- **Formatter** (`formatter.rs`), all of `formatter.zig` at 1.1.0: `ECH` and `CUF` for blank
  cells, OSC 8 links, trailing blank rows, pending wrap, origin mode, selections, the HTML link
  allowlist, the byte-to-pin map, and every "extra". `proof` compared plain, VT and HTML output with
  the reference in 34,249 cases, also untrimmed, unwrapped, for selections and with every extra, and
  found no difference.
- **Render state** (`render.rs`), a field-for-field port of `render.zig` with overscan, row IDs,
  highlights, link cells and image placements. Placements come from
  `kitty::render::resolve_captured`. `proof` finds no difference from the reference, including which
  rows are dirty and the row IDs. An earlier run over 30,313 cases had 27. Two causes were
  seen, both in the engine: images didn't move on a scroll that adds no scrollback, and `ED 2`
  probably didn't clear them.
  The other cases weren't traced one by one; all 27 matched after `core`'s image changes.
- **Search** (`search/`): `ScreenSearch`, `TerminalSearch` and the 1.1 changes to the sliding window,
  page list, active area and viewport searches. `highlight.zig` didn't change in 1.1.
- **Review** of the render state and search by a fresh Claude Opus agent. It found no use after free
  or double release. Fixed: an overflow when pruning left one byte less than the needle, a render
  state reused for another terminal keeping its rows, and two panics when a caller replaces rows in
  `row_data`. `core` fixed a style reference bug that its fuzzing found. Fuzzing the fixed
  code against fresh states and searches leaves only the two differences listed below, which upstream
  has too.
  `api` later found a case that it missed: matches could start on a freed page next to the viewport,
  and following one read freed memory. Upstream has the same bug. Fixed, with
  `TerminalSearch::refresh` for callers that follow matches after changing the terminal.
- **tmux** (`tmux/`): the control mode parser, layouts, variables and viewer at 1.1.0. The viewer
  moved here from the app, so that Betamax can use it. Every upstream test that changed is ported.
  `tests/tmux_attach.rs` attaches to a real tmux, and compares the text, cursor and history size of
  three panes with what tmux reports: one with history, one without, and one on its alternate screen
  in another window. The app's window lifecycle smokes pass too.
- **Speed**: `proof` measured this lane's work faster than `main`, except formatting wide text. That
  is fixed, and now takes about half the time it did on `main`, as long as in 1.1.0. Updating a
  screen with many styles takes about 1.25 times as long as in 1.1.0, down from 1.6.
- **Miri** found no error in 130 of the 133 render and search tests, with permissive provenance. Some
  of the slowest ran with fewer repetitions. The other three, and the two tests added with
  `TerminalSearch::refresh`, haven't finished.

## Next

1. Record the last five Miri results, and run the formatter's new `unsafe` code under Miri.

## Blocking

Nothing.

## Known gaps

- The app doesn't follow `Action::ActiveWindow`, when another client selects a window. Upstream's app
  doesn't either.
- "render update retries rows after OOM" isn't ported: allocation failure aborts in Rust. The tests
  of upstream's image caches have no counterpart, because there is no such cache here.
- Three search tests aren't ported, because they inject allocation failures or count allocations: the
  two "reloadActive partial history cleanup" tests and "fingerprint only allocates on changes". The
  four that need compressed pages or restored history are in the memory lane's change.
- `TerminalSearch::viewport_matches` can miss text that was written in the active area and then
  scrolled out of it between two feeds, while the viewport didn't move. Upstream has the same logic.
  Fuzzing found no other wrong result.
- Writing over a wide character that wrapped clears the spacer it left on the row above without
  marking that row dirty, as upstream does, so an incremental render state keeps the old spacer.
  Both draw as a blank.
- Moving a search between two live terminals leaves its pins in the first one. It is documented, and
  upstream requires the same terminal on every call.
- The formatter reads the cursor's cell and pin, and a tracked selection's pins, through raw pointers.
  `Cursor::page_cell`, `Cursor::page_pin` and `Selection::track` are public, so safe code can hand it
  a dangling one, as it already can to the rest of `Screen`. Closing that means making those fields
  private, which is the memory lane's call.

## Decisions to justify

- The active search reads its pages top to bottom, and has every match that touches them, including
  one that starts on the wrapped page above. The history search has the rest. Upstream adds that page
  last, and finds every match on it again in the history: one wrapped line with 7,029 matches reports
  13,795 in libghostty 1.1.0.
- Formatters write to `Output` (a `Vec<u8>` with an optional pin map) instead of a generic writer.
  One type keeps bytes and pins in step, and nothing streams the output yet.
- The formatter has two `unsafe` steps for speed. It writes runs of plain text without a capacity
  check for each cell, and `format` doesn't check its own text for invalid UTF-8 again. It checks
  the parts a program sent, which are links and the working directory. Wide text took 1.1 times as
  long as on `main` before this, and takes about half as long now.
- `Terminal::format` and `Screen::format` still return a `String` and replace invalid UTF-8. Use
  `TerminalFormatter` or `ScreenFormatter` for exact bytes.
- `Content::Range` is now `Content::Selection`, as upstream has it. Only tests used it.
- The render state finds image placements again whenever they may have changed, where upstream
  caches everything but the position. It does nothing on a frame without images, or when only text
  changed and no placement is virtual. Undo by porting `Kitty.Data` if a benchmark shows it matters.
- Each `PageList` has an ID from a process-wide counter. A search checks it before following its
  pins, because another list can reuse a pin's address. Upstream relies on the caller here.
- Changing the overscan request always redraws. Upstream compares only the number of rows, so moving
  rows from above to below keeps the old ones when no overscan rows exist.
- Codex didn't review the render state and search, though the plan asks for it because they add
  `unsafe`. OpenAI's safety filter stopped it twice. The coordinator chose a fresh Claude Opus agent
  instead, and let the render state land before that review because `api` and `proof` were waiting
  for it.
- The tmux viewer moved from the app to `qwertty_term_vt::tmux::viewer`, though ADR 006 had it in the
  app. Upstream has it there, and Betamax can use it without the app. It can move back until the
  crate is published.
- The tmux viewer differs from upstream where upstream shows the wrong thing with a real tmux. Undo
  any of these if upstream settles on something else:
  - `%output` is decoded. `Notification::Output` has the escaped bytes, as upstream's does, and
    `unescape_output` decodes them.
  - Captured lines start in the first column. tmux separates them with a bare line feed, so they made
    a staircase, in our app too.
  - Plain `capture-pane` returns the alternate screen while a program uses it, and `-a` returns the
    primary one. Upstream assumes the opposite.
  - tmux returns the first visible line as the history of a pane without any. A single line of
    history that equals the first visible line is dropped, which can also drop a real one. Upstream's
    "two pane flow with pane state" test has that case for its second pane, so our port of it uses two
    lines there.
  - `list-panes` has `-s`, so that panes outside the current window also get their state.
  - A line of `list-panes` that can't be parsed is skipped. Upstream ends the session.
  - Panes don't answer queries, because tmux does.
  - The alternate screen isn't created until it is used, so the raw startup test accepts that it is
    missing.
