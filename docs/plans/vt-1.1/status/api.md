# api status

`crates/qwertty-term-vt-compat` has the API of [libghostty-rs](https://github.com/Uzaaft/libghostty-rs)
at `2ebb50de` and runs on `qwertty-term-vt`. Betamax switches engines by changing one line in its
`Cargo.toml`.

## Finished

- Betamax draws frames with this crate, and its whole test suite passes at `39e65b8f77da`
  (369 passed, 11 ignored by Betamax). `proof` is comparing frames on both engines.
- The programs from the review of `119a0380` give the same output on this crate and on the real
  library: terminal options, callbacks and replies, resizing, grid references, Kitty images and
  render state. The only differences are options that are still missing and cells made of random bits.
- 192 of the C library's 211 functions work: terminal, callbacks, render state, Kitty images, grid
  references, selections and selection gestures, search, formatter, SGR, OSC and paste parsers, key
  and mouse encoding, reports, styles, cells and `sys` hooks. The rest return `Error::Unsupported`.
- The formatter, parsers, selection gestures and search give the same output as the real library on
  random input (3,000 screens, 54,000 parser inputs, 4,000 gesture sessions, 1,500 search sessions).
- 20 of libghostty-rs's 24 example programs that need no window or nightly compiler print the same as
  with the real library. The compression, clipboard, paste and snapshot ones need the parts below.
- `scripts/vt_compat_conformance.py` runs libghostty-rs's own tests and doctests on this crate. The
  real library passes all 188. Here 155 pass. `conformance-pending.txt` gives the reason for each of
  the other 33: 32 need the engine parts below, and one cannot pass by design.

## Next

All of the remaining 1.1.0 features are being ported now, each by the lane in the plan's table. This
lane adds the libghostty-rs side of each one as its engine part becomes usable. Nothing lands until
the current engine is on `main`.

| Feature                                | Engine lane    | Functions here                          | Tests waiting |
| -------------------------------------- | -------------- | --------------------------------------- | ------------- |
| Clipboard and paste                    | protocols      | `ghostty_terminal_paste`, two callbacks | 15            |
| Restoring snapshots, and continuations | snapshot       | 14                                      | 15            |
| Page compression                       | memory         | 2, and `compress_history`               | 1             |
| Glyph protocol                         | graphics       | one option                              | 1             |
| Drag and drop, tmux control mode       | stream, output | none: 1.1.0 has no API for them         | 0             |

libghostty 1.1.0 has no function that reads registered glyphs, and none for drag and drop or tmux
control mode. libghostty-rs has none either. For Betamax to use those three, this crate needs
additions of its own. The plan is a separate module behind a Cargo feature that is off by default, so
the normal API stays the same as libghostty-rs.

## Changes Betamax needs

These belong to Betamax's own move to 1.1. libghostty-rs at `2ebb50de` needs exactly the same ones:
the same source passes Betamax's tests on the real 1.1.0 library. They are in local commit
`c07fb40b` of the Betamax repository, not pushed, based on `exp/libghostty-1.0`.

- Callbacks are traits on one value. Replace `on_pty_write`, `on_size`, `on_device_attributes`,
  `on_color_scheme`, `on_render_hold` and `on_title_changed` closures with a struct that implements
  `OnPtyWrite` and so on, then call `register_effects(value)?.with_on_pty_write()?` and the rest once.
- Title capture was installed later than the other callbacks. Registering again would replace them
  all, so it is always registered and has an `enabled` flag.
- `Terminal<'static, 'static>` has one lifetime: `Terminal<'_>`.
- `terminal.cursor_style()` is now `cursor_visual_style()`.

- The minimum Rust version goes from 1.93 to 1.96, which libghostty-rs at `2ebb50de` needs.

After that, switching engines is one line:
`libghostty-vt = { package = "qwertty-term-vt-compat", ... }`, without the `[patch.crates-io]` entry.

## What Betamax would change to use each feature

None of this is needed to switch engines, and nothing in Betamax has been changed for it. The file
names are in `crates/betamax-core/src`.

- **Paste.** `Paste` in a tape writes the text straight to the program (`runner/mod.rs`, two places).
  Add a `paste` method to `TerminalSession` that calls `Terminal::paste`. The bytes come back through
  the existing `on_pty_write` reply. Programs that turn on bracketed paste would then get it, and
  other programs get newlines as carriage returns. Text that could run commands is refused unless
  `with_allow_unsafe(true)` is set, which a tape probably wants. This changes what existing tapes send.
- **Clipboard.** Implement `OnClipboardWrite` and `OnClipboardRead` on `SessionEffects`
  (`ghostty/engine.rs`), and move the tape's clipboard from a local variable in `runner/mod.rs` to
  where they can reach it. A program's copy could then be pasted or checked by the tape, and a program
  could read what the tape copied. Decide whether reads are allowed by default. Installing the read
  callback also turns on paste events for programs that ask for them.
- **Snapshots.** A new way to open `GhosttySession` from a saved terminal, and a command or option to
  save one. Call `set_continuation_max_bytes` before the first write, or saving in the middle of a
  sequence fails. Callbacks, theme and limits must be set again after restoring. The state of
  `InlineImages` (Sixel and iTerm2 images) is Betamax's own and is not in the snapshot.
- **Page compression.** Call `Terminal::compress(CompressionMode::Incremental)` when a recording is
  idle, until it stops returning `Pending`. Betamax keeps at most 10,000 rows, so expect little gain.
- **Glyph protocol.** `enable_glyph_protocol(true)` is one line, but do not add only that: programs
  would be told that their glyphs are supported, and Betamax would draw the font's own. It first needs
  the addition above to read the outlines, and `ghostty/renderer.rs` has to draw them.
- **Drag and drop.** Needs the addition above, and tape commands to drop text or files on a program.
- **tmux control mode.** Needs the addition above, and a way to draw several panes. Recording tmux in
  its normal mode already works and needs none of this.

## Blocking

Nothing outside this effort.

## Decisions to justify

- **libghostty-rs's safe source is copied, and its C library is replaced by Rust functions with C
  signatures** (`src/ffi/`). The API then matches by construction, its tests become our conformance
  suite, and `signatures.rs` fails to compile if a function is missing or has a different type. A
  hand-written copy of the API would drift. The cost is about 200 `unsafe` functions that a pure
  Rust API would not need, plus a pointer round trip per call. To undo it, rewrite the safe
  modules on the engine one at a time; callers would not notice.
- **License.** libghostty-rs is MIT OR Apache-2.0, like this repository. Its license text is kept as
  `LICENSE-libghostty-rs`. `scripts/sync_vt_compat.py` records the commit, copies the files, and
  lists every line that differs.
- **The copied word and line selection options hold their own codepoints.** In libghostty-rs,
  `with_whitespace` and `with_boundary_codepoints` keep a pointer to a slice they do not borrow, so
  safe code can free it before `finish`. The signatures are the same.
- **References to freed pages are never returned or kept.** 1.1.0 leaves these cases to the caller,
  but the copied safe API lets safe code reach them, so ours checks:
  - Reading search matches feeds the search first if a match is on a page that is gone. Otherwise
    results stay as of the last feed, as in 1.1.0.
  - The viewport search also watches the neighboring pages that it reads. 1.1.0 only watches the
    viewport's own pages, and can return matches on freed pages even after a feed.
  - A gesture remembers its terminal. An event on another terminal starts a new gesture, and
    freeing the gesture releases its reference in the terminal.
  - Gesture events and `set_selection` reject references that are not on the terminal's active
    screen, with "invalid value".
- **Parser limits cannot be set from inside a callback.** The write that made the callback is using
  the parser, so this returns "invalid value". Only the C-style functions can get here.
- **The Kitty graphics handle is the terminal's handle**, and the images are looked up on each use.
  A pointer to the images would not stay valid under Rust's aliasing rules.
- **The functions export no symbols**, so a program can link this crate and the real library
  together and compare them.
- **Custom allocators** are used only for buffers the caller frees with them. The engine always uses
  the global allocator.
- **libghostty-rs's tests are off in `cargo test`** until they pass, because most need functions that
  are missing. The conformance script runs them.
- **Win32 key input is not supported**, because `qwertty-term-input` does not have it. Turning it on
  returns an error.
- **Image and row iterators copy their placements** when they are filled. The C library hands out
  pointers that a later update invalidates.
- **Image order.** The C library lists images in hash table order, which it does not specify. Ours
  differs.
- **The log hook is stored but never called**, because the engine writes no log messages.
- **`ImageStorage::temporary_directory` and `raw_pin`** are small additions to the engine for this
  crate. Grid references hold a page pointer, as in C, so the engine needs a way to make one.
- **UTF-8 mouse reports for a cell at 0xD7DF to 0xDFDE are dropped.** Those values are not
  codepoints. 1.1.0 treats them as unreachable, which stops the process or is undefined.
- **Queues for embedders that poll are emptied after each write**, as nothing here reads them.
- **Overscan rows are current here and can be stale in 1.1.0.** After the overscan request changes,
  the C library can return rows from before the change. That is a bug, so ours differs on purpose.
  Betamax does not use overscan.
- **Formatted output with the working directory has a NUL before the string terminator**, because
  1.1.0 prints the terminator of its stored string. It looks like a bug there. We match it, and
  parsers ignore the byte. `terminal_vt_pwd` now expects it.
- **`invalid_utf8_title_is_ignored` moved from the OSC parser to the stream.** The parser reports such
  a title, as in 1.1.0, and the stream ignores it.
- **`ghostty_type_json` stays unsupported.** It describes the C headers to callers that cannot read
  them, such as WebAssembly hosts. The Rust API has no way to call it.
- **`image_iterator_allocation_failure_is_reported` cannot pass by design.** It expects the
  iterator to come from the caller's allocator. See "Custom allocators".
- **Memory usage counts every page as resident**, because the engine does not compress pages, and it
  leaves out idle pooled pages.
