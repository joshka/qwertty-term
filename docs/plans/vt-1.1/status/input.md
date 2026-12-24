# input and sprite lanes

Finished: every `input` and `sprite` ledger row is `done`, `na` or `later`.

- Key, mouse and paste encoding match `vt-1.1.0`. `win32.zig` and `KeyEvent`'s Windows key data
  are `na`.
- Sprite goldens are the `vt-1.1.0` files. Parity is within the existing tolerances; we still use
  our own inner stroke (fill mask times double-width stroke) instead of z2d 0.12.1's path inset.

Waiting on others:

- `proof`: a direct comparison of the key, mouse and paste encoders with the reference library.
- `app`: `crates/qwertty-term/src/paste.rs` now treats `\r` as unsafe to paste, like upstream.
