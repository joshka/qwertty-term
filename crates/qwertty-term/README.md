# qwertty-term

A fast, native **macOS terminal emulator** — and the application crate of the
[qwertty-term](https://github.com/joshka/qwertty-term) project, a full
subsystem-by-subsystem Rust rewrite of [Ghostty](https://ghostty.org) (Zig source pinned at
commit `2da015cd6`) with differential testing against the original as the correctness
oracle.

This crate is the AppKit app itself: it wires the reusable engine crates
(`qwertty-term-vt`, `-font`, `-renderer`, `-termio`, `-input`) into a real terminal window
with a Metal renderer, tabs in the title bar, splits, and the full VT/keyboard/mouse stack.

## What it is / does / achieves

**Daily-drivable on macOS**, at parity with upstream Ghostty for the everyday surface:

- **Windowing**: native NSWindow tabs, splits (create / navigate / resize / zoom / equalize,
  unfocused-pane dimming), quick-terminal dropdown, IME, retina Metal rendering.
- **Text**: CoreText fonts with ligatures, Apple Color Emoji, nerd-font glyph sizing,
  procedural box/braille/powerline sprites — pixel-matched to upstream's goldens.
- **Terminal**: the certified VT engine — kitty graphics *and* image rendering, kitty +
  legacy keyboard protocols, mouse reporting, OSC 8 hyperlinks, OSC color queries,
  bracketed paste, scrollback with wheel + `Cmd+F` search.
- **Integration**: shell integration (bash/zsh/fish, OSC 133 prompt marks, cwd inheritance),
  bell + desktop notifications, `notify-on-command-finish`, clipboard hardening.
- **Config**: a small TOML config (a deliberate deviation, ADR'd) with live reload
  (`Cmd+Shift+,`), a full ported keybind system (leader keys, chains, `text:` actions), and
  a growing option surface plus a `+import-ghostty-config` converter for onboarding.

**How it achieves it**: the engine is a byte-faithful port verified by a 176-case
differential corpus against `libghostty-vt`, resize-interleaved fuzzing, and Miri; the
renderer runs upstream's shaders verbatim with equality-proven per-row dirty tracking. It
is *correct first* — performance is competitive but not yet dedicated-tuned (see the repo's
`docs/benchmarks/`).

## Run

Requires **macOS 13+** (Metal). Linux support is in progress (headless/software backend
groundwork only; no Linux app shell yet).

```sh
cargo install qwertty-term      # or: cargo run -p qwertty-term --release  (from a checkout)
qwertty-term
```

### As a Mac app

From a checkout, this builds `qwertty-term.app` and puts it in the Applications folder. It takes a
few minutes, and needs Rust and the Xcode command line tools.

```sh
cargo xtask install
```

- **Update:** pull, run the same command again, then quit and reopen the app.
- **Options:** `--dir ~/Applications` installs it for you alone, and `--profile release` builds
  faster, for a larger and slightly slower app.
- **Permissions:** macOS asks once before programs in the terminal use the camera, your Documents
  folder and so on. By default the app isn't signed with a certificate, so macOS asks again after
  each update. To avoid that, sign with one of your own, for example the "Apple Development" one
  that Xcode makes. `security find-identity -v -p codesigning` lists them.

  ```sh
  cargo xtask install --sign "Apple Development: you@example.com (ABCDE12345)"
  ```

  The first time, macOS asks whether `codesign` may use the key: choose Always Allow. Use the same
  certificate for each update.
- **Messages:** warnings, for example about the config, go nowhere when Finder starts the app. To see
  them, run `/Applications/qwertty-term.app/Contents/MacOS/qwertty-term` in another terminal.
- **Remove:** quit the app and move it from the Applications folder to the Trash. To remove its
  settings and permissions too:

  ```sh
  rm -r ~/.config/qwertty-term
  defaults delete net.joshka.qwertty-term
  tccutil reset All net.joshka.qwertty-term
  ```

The app is for the Mac that built it. It isn't notarized, so other Macs refuse to open it.

### Configuration

Config lives at `~/.config/qwertty-term/config.toml`. Import an existing Ghostty config with
`qwertty-term +import-ghostty-config`.

## The crate family

`qwertty-term` is the app; the pieces are reusable, published crates with no global state —
so the engine, fonts, and renderer can be embedded headlessly (VT bytes in, RGBA/PNG frames
out; see `examples/frame-capture` and `docs/embedding.md`):

| Crate                                                                     | Role                                                 |
| ------------------------------------------------------------------------- | ---------------------------------------------------- |
| [`qwertty-term-vt`](https://crates.io/crates/qwertty-term-vt)             | terminal emulation core (parser, screen, scrollback) |
| [`qwertty-term-font`](https://crates.io/crates/qwertty-term-font)         | font discovery, shaping, glyph rasterization         |
| [`qwertty-term-renderer`](https://crates.io/crates/qwertty-term-renderer) | Metal (and software) cell renderer                   |
| [`qwertty-term-termio`](https://crates.io/crates/qwertty-term-termio)     | PTY + read/write pipeline                            |
| [`qwertty-term-input`](https://crates.io/crates/qwertty-term-input)       | key/mouse encoding + keybind model                   |
| [`qwertty-term-sprite`](https://crates.io/crates/qwertty-term-sprite)     | procedural box/braille/powerline glyphs              |

## License & attribution

MIT. A port of Ghostty (© Mitchell Hashimoto and contributors, MIT); ported code preserves
upstream semantics and attribution. Not affiliated with the Ghostty project. See
[`LICENSE`](https://github.com/joshka/qwertty-term/blob/main/LICENSE).
