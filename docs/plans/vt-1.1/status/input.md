# input and sprite lanes

Finished. Key, mouse and paste encoding and the sprite goldens match `vt-1.1.0`.

Waiting on `proof`: a direct comparison of the three encoders with the reference library. A source
review against 1.1.0 found no other divergence after its three findings were fixed.

## Decisions to justify

- win32-input-mode (`win32.zig`, `KeyEvent`'s Windows key data) is not ported: Windows only. To
  undo, port the file and add the two fields.
- Upstream's `Action` text-format fixes are not ported: our `Binding` has no formatter.
- Sprites keep our inner stroke (fill mask times a double-width stroke) instead of z2d 0.12.1's
  path inset. The 1.1.0 goldens pass within the existing tolerances.
- `mouse_encode::Size` gained `padding`, a breaking change to a public struct. Reports were wrong
  by the padding without it.
- `\r` now makes a paste unsafe in the app too (`app` lane file), as upstream does.

## Leftover work outside the lanes

Every other non-empty change was compared with `vt-1.1` by the
added lines it still carries; those not listed are copies of work that already landed.

| Change     | What it is                             | Outcome                                          |
| ---------- | -------------------------------------- | ------------------------------------------------ |
| `ttorspzr` | `joshka/snapshot-resume-wip`           | kept, input for the `snapshot` lane              |
| `yospypoo` | PR #328, chunked image display         | landed by the `graphics` lane as `a8596201`      |
| `tqxuvqlp` | 107 extra sprite glyphs and generators | kept; Ghostty does not draw them, pages landed   |
| `ontsytyx` | cell compositing design note           | kept, unrelated to 1.1                           |
| `woqpxkps` | real-tmux test, conflicted             | kept until its second-window test lands (output) |
| `pmzoxtpx` | tmux app code, conflicted              | removed, superseded by PR #292                   |
| `ozkzwwpz` | deleted 869 files                      | removed, an accidental snapshot                  |

The landed copies and the old `work/` workspaces with an empty change are checked one by one and
removed after the merge to `main`. No decision is waiting here.

PR #333's Linux job passes as of this writing, so no fix is needed.
