# ADR 008: a flat tab strip in the title bar

- Status: **ACCEPTED**
- Date: 2026-12-25
- Upstream: `macos/Sources/Features/Terminal/Window Styles/` and `macos-titlebar-style`

## Context

macOS draws the tabs of a window that belongs to a tab group, and gives an app almost no say in how
they look. We want flat tabs in the title bar instead: one row, tabs as wide as their titles, and a
line in the accent color under the selected one.

Every tab has its own `NSWindow`, as upstream does it. The tab overview, full screen, "Move Tab to
New Window", window restoration and the tabs of `tmux -CC` (ADR 006) all build on that.

## Options

| Option                                           | Result                                                                          |
| ------------------------------------------------ | ------------------------------------------------------------------------------- |
| Keep the tab groups, hide the tab bar, draw ours | the look we want; we write dragging and accessibility, and rely on one hook     |
| One window that holds all of its tabs            | the look we want, but every feature above has to be written again               |
| Move the tab bar of macOS into the title bar     | what upstream's `tabs` style does; one row, but still the tabs that macOS draws |

## Decision

We keep the tab groups and draw our own strip.

- `TabStripWindow` overrides `addTitlebarAccessoryViewController:`, which is how macOS adds its tab
  bar, and sets `isHidden` on what it adds at the bottom. Both are public. That the tab bar arrives
  this way isn't documented, but upstream relies on it too, from macOS 12 to 26.
- Every window has a strip, and all strips of a group show the same tabs. Selecting a tab brings
  another window to the front, whose strip looks the same.
- The strip is a view in the contents of the window, exactly as high as the title bar. It is
  therefore still there in full screen, where macOS hides the title bar.
- `macos-titlebar-style = native` gives back what macOS draws. The default is `tabs`. Upstream's
  default, `transparent`, and `hidden` count as `tabs`, so an imported config works.
- What the strip shows, the widths and the colors are plain Rust in `tab_strip.rs`. The strip
  doesn't know that tabs are windows, so it would also fit the second option.

The colors come from the terminal's background, so that the strip goes with any theme. The accent
is `#4fe0c8`, or `#0a8573` on a light background.

## Consequences

- If a version of macOS adds its tab bar in another way, both show. `macos-titlebar-style = native`
  is the way out until that is fixed, and `tab_strip_smoke` finds it.
- A tab can be dragged within its strip, to the strip of another window, or out to a new window. A
  lone tab moves its window instead, so it can't be dropped on another strip. "Merge All Windows"
  does that.
- `window-subtitle` shows after the title of a lone tab, and in the tooltip.
