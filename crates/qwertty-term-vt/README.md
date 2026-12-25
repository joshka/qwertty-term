# qwertty-term-vt

The terminal engine of [qwertty-term](https://github.com/joshka/qwertty-term), a Rust rewrite of
[Ghostty](https://ghostty.org). Feed it bytes, and read back a grid of styled cells. It has no global
state, no async and no window.

**This is experimental:** the API still changes between releases.

As of 2026-12-25, `main` matches
[libghostty 1.1.0](https://github.com/ghostty-org/ghostty/commit/58deb5fb92503433c9da25047f9e7932b0ef1a2c)
(2026-12-10), except for [these differences](#differences-from-libghostty). Tests give both engines
the same input and compare their screens and replies. Version 0.4.0 matches an older Ghostty.

## What it does

- **Parser**: CSI / OSC / DCS / APC / ESC state machine, UTF-8 decode, param
  overflow policy.
- **Screen / grid**: pages, scrollback, wide chars, graphemes, ref-counted
  styles; Unicode grapheme break + width (UAX #29 / #11, exact).
- **State**: cursor movement, scroll regions, erase/insert/delete, SGR, modes,
  mouse tracking, alt-screen, charsets, kitty graphics + keyboard protocols.
- **Embedding seam**: `Terminal::snapshot` / `snapshot_window` (owned styled
  cells) and the `formatter` module (plain / VT / HTML dumps).

## Usage

```rust
use qwertty_term_vt::stream::{Stream, TerminalHandler};
use qwertty_term_vt::terminal::{Options, Terminal};

let terminal = Terminal::new(Options { cols: 80, rows: 24, ..Default::default() }).unwrap();
let mut stream = Stream::new(TerminalHandler::new(terminal));
stream.feed(b"\x1b[1mhello\x1b[0m");
assert_eq!(stream.terminal().plain_string().trim_end(), "hello");
```

For the full "bytes in, pixels out" embedding story (this crate + the font and
renderer crates), see [`docs/embedding.md`](../../docs/embedding.md) and the
`examples/frame-capture` crate.

## Differences from libghostty

The goal is the same screen and the same replies as libghostty 1.1.0. These differences are on
purpose.

### Limits

- **Restoring a snapshot has a memory limit.** A snapshot is a saved terminal, and a small file can
  ask for a lot of memory. The restored pages may use 256 MiB, plus an allowance for the rows and
  cells that the file really has. libghostty has no limit.
  - Up to 512 columns, history of any length fits.
  - In a wider terminal, the oldest rows of a very long history can be dropped.
  - `LimitExceeded` means that the visible screen doesn't fit, that one page needs more than 256 MiB,
    or that `LiveDecoder` has read 512 MiB before the screen was complete.
  - If you don't trust the source of a snapshot, limit the size of the file too.
- **A restore can drop the oldest rows when the scrollback was full.** Pages get their size from their
  contents, and not from what the file asks for, so they can be larger than before. In a test with a
  link on each line and 4 MiB of scrollback, 3,779 rows became 3,372.
- **Restored rows get the terminal's width.** They are cut or filled with blanks if the snapshot has
  others.

### Errors

- **Running out of memory** usually ends the program, as in most Rust programs. libghostty returns an
  error.
- **A resize checks for memory first.** It returns `ResizeError::OutOfMemory` and changes nothing if
  the system doesn't have the memory for the new size, or if the links and graphemes of one row
  could need more than a page of text can hold, which is 4 GiB. If the memory is used up by something
  else during the resize, it panics.
- **A position whose text is gone selects nothing.** libghostty leaves it to the caller not to use
  such a position. This covers selections and the formatter. Other functions that take a `Pin` still
  trust it.

### Behavior

- **The tmux viewer** differs where a real tmux doesn't behave as libghostty expects: output is
  unescaped, captured lines start in the first column, the primary and alternate screens aren't
  swapped, and a line that can't be read is skipped. A single line of history that equals the first
  visible line is dropped, because tmux sends the same for a pane without history.

### Bugs in libghostty 1.1.0 that this crate doesn't have

We found these while comparing the two.

- **An accent that arrives late isn't drawn,** if its letter was drawn already and grapheme clustering
  (mode 2027) is off.
  [Ghostty PR #15676](https://github.com/ghostty-org/ghostty/pull/15676) (redraw for a combining mark)
  proposes the same fix.
- **A default color is ignored** in the render state unless both the foreground and the background are
  set.
- **Moving an overscan row** from above the screen to below it doesn't always redraw, so old rows can
  stay in the render state.
- **The number that says that the list of images has changed** can stay the same when an image leaves
  the rows that are shown. A renderer that relies on it keeps drawing the image.
- **Search near the start of a page** can count a match twice, miss one, or return them out of order.
- **Search on blank pages** can stop the program with an integer overflow, in builds with safety
  checks.
- **Two security-sensitive bugs.** Details follow once Ghostty has fixed them.

Ghostty's own code for Linux has one too: the last output of a program that exits at once can be lost.
[`qwertty-term-termio`](https://crates.io/crates/qwertty-term-termio) reads it before it stops.

### Not included

- **Your own allocator.** The engine uses Rust's global one.
- **Image files and shared memory outside macOS and Linux.** Images that are sent as data work.
- **Symbols and C headers.** For the API of libghostty-rs, use
  [`qwertty-term-vt-compat`](https://crates.io/crates/qwertty-term-vt-compat).

## Verification

About 2,800 in-crate tests, a differential corpus against `libghostty-vt` (screen
text, cursor, and formatter output), resize-interleaved fuzzing, and Miri.

## License

MIT OR Apache-2.0
