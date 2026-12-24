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

Nothing was abandoned or rewritten. Every other non-empty change was compared with `vt-1.1` by the
added lines it still carries; those not listed are copies of work that already landed.

| Change     | What it is                             | Why it was left                              |
| ---------- | -------------------------------------- | -------------------------------------------- |
| `ttorspzr` | `joshka/snapshot-resume-wip`           | input for the `snapshot` lane                |
| `yospypoo` | PR #328, chunked image display         | the `graphics` lane has it                   |
| `tqxuvqlp` | 107 extra sprite glyphs and generators | Ghostty does not draw them; pages landed     |
| `ontsytyx` | cell compositing design note           | unrelated to 1.1; maintainer's call          |
| `woqpxkps` | real-tmux test, conflicted             | `tests/tmux_real.rs` is already on the trunk |
| `pmzoxtpx` | tmux app code, conflicted              | superseded by PR #292                        |
| `ozkzwwpz` | deletes 869 files                      | looks like an accidental snapshot            |

Candidates for the maintainer to remove: the rows `woqpxkps`, `pmzoxtpx` and `ozkzwwpz`, the landed
copies, and the old `work/` workspaces whose working change is empty.

PR #333's Linux job passes as of this writing, so no fix is needed.
