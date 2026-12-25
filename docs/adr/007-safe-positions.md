# ADR 007: positions that can't read freed memory

- Status: **ACCEPTED**
- Date: 2026-12-24
- Upstream: `src/terminal/PageList.zig`, `Selection.zig` and `highlight.zig` at `vt-1.1.0`

## Context

Upstream names a cell with a `Pin`: a raw pointer to a page, plus a row and a column. A tracked pin
is a pointer that the page list updates as the contents move, and the caller gives it back exactly
once. The caller also has to stop using either kind when the page or the list is gone.

The port kept that model in its public API. Safe Rust could then keep a `Cell`, a `Pin` or a copied
`Selection` past the life of its terminal and read freed memory.

## Decision

Each kind of position is made safe in the way that suits its use:

| Kind                                         | Use                         | What makes it safe                                        |
| -------------------------------------------- | --------------------------- | --------------------------------------------------------- |
| `Cell<'t>`, `GridRef<'t>`                    | reading a cell now          | borrows the terminal, so late use doesn't compile         |
| `Pin`, `Selection`, `Untracked`, `Flattened` | passing a position around   | a plain value; public calls that follow it check it       |
| `TrackedPin`                                 | keeping a position for long | owned; read through the list, released when it is dropped |

- `Selection` has no lifetime, because `screen.select(selection)` needs the screen mutably while
  the selection exists.
- `PageList::find_pin` does the check. It looks the page up in the list without following the
  pointer.
- Dropping a `TrackedPin` puts its address in a queue that it shares with its list. The drop
  therefore needs no access to the list, which may be in use or gone.
- The list frees those pins when it next tracks one, adds a page or resizes. It has to happen before
  a resize, which keeps blank rows that have a tracked pin.
- The raw calls (`track_pin`, `untrack_pin`) stay inside the engine, where the ported code uses
  them as upstream does.

## Consequences

- A stale `Pin` whose page was freed and whose address was then reused by a new page of the same
  list can name the wrong cell. It can't read freed memory.
- `Screen::pages` and `Screen::cursor` are read-only methods. `Screen` and `Terminal` have methods
  for the changes that callers need.
