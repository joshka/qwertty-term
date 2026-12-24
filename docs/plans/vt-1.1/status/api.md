# api status

`crates/qwertty-term-vt-compat` has the API of [libghostty-rs](https://github.com/Uzaaft/libghostty-rs)
at `2ebb50de` and runs on `qwertty-term-vt`. Betamax switches engines by changing one line in its
`Cargo.toml`.

## Finished

- The full API compiles. 79 of the C library's 211 functions work: terminal create, write, resize,
  scroll, colors, modes and state; key and mouse encoding; reports, styles, cells and `sys` hooks.
  The rest return `Error::Unsupported`.
- Betamax compiles against it with no source changes. Its `exp/libghostty-1.0` branch used an older
  libghostty-rs, so it first had to move to the 1.1 API. That is a separate local commit, and it
  passes Betamax's tests on the real 1.1.0 library.
- `scripts/vt_compat_conformance.py` runs libghostty-rs's own tests and doctests on this crate. The
  real library passes all of them. Here 137 of 188 fail so far. They are listed in
  `conformance-pending.txt`, and that list only shrinks.

## Next

1. Callbacks, once `stream` lands `Effects`.
2. Render state, once `output` lands it. Betamax can draw a frame after that.
3. Image placements and pixels, once `graphics` lands.
4. The functions Betamax does not call: formatter, selection, search, snapshot, paste, OSC and SGR
   parsers.

## Blocking

Nothing outside this effort. Drawing a frame waits for `output`.

## Decisions to justify

- **libghostty-rs's safe source is copied, and its C library is replaced by Rust functions with C
  signatures** (`src/ffi/`). The API then matches by construction, its tests become our conformance
  suite, and `signatures.rs` fails to compile if a function is missing or has a different type. A
  hand-written copy of the API would drift. The cost is about 200 `unsafe` functions that a pure
  Rust API would not need, plus a pointer round trip per call. To undo it, rewrite the safe
  modules on the engine one at a time; callers would not notice.
- **License.** libghostty-rs is MIT OR Apache-2.0, like this repository. Its license text is kept as
  `LICENSE-libghostty-rs`. `scripts/sync_vt_compat.py` records the commit, copies the files, and
  lists the four lines that differ.
- **The functions export no symbols**, so a program can link this crate and the real library
  together and compare them.
- **Custom allocators** are used only for buffers the caller frees with them. The engine always uses
  the global allocator.
- **libghostty-rs's tests are off in `cargo test`** until they pass, because most need functions that
  are missing. The conformance script runs them.
- **Win32 key input is not supported**, because `qwertty-term-input` does not have it. Turning it on
  returns an error.
