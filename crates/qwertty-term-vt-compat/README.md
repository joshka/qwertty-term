# qwertty-term-vt-compat

The Rust API of [libghostty-rs](https://github.com/Uzaaft/libghostty-rs) (the `libghostty-vt`
crate), running on [`qwertty-term-vt`](https://crates.io/crates/qwertty-term-vt) instead of the
libghostty-vt C library. It needs no Zig and no C library to build.

It has the API for libghostty 1.1.0, from libghostty-rs at commit `2ebb50de`. This is not an
official crate of Ghostty or libghostty-rs.

**This is a pre-release.** libghostty-rs has not released that API yet, so it can still change, and
this crate changes with it. The first normal release will match a released version of libghostty-rs.

## Usage

```toml
[dependencies]
qwertty-term-vt-compat = "0.5.0-alpha.1"
```

```rust
use qwertty_term_vt_compat::Terminal;

let mut terminal = Terminal::new(80, 24).unwrap();
terminal.vt_write(b"Hello, \x1b[1;32mworld\x1b[0m!\r\n");
```

Code that already uses libghostty-rs doesn't have to change. Keep the name of the dependency, and
point it at this crate:

```toml
[dependencies]
libghostty-vt = { package = "qwertty-term-vt-compat", version = "0.5.0-alpha.1" }
```

One thing to change: with `TracingLogger`, log messages have the target `qwertty_term_vt`, the engine
that they come from. Update filters for `libghostty_vt`.

Cargo only picks a pre-release if the version names one. It then also takes later ones, which can have
breaking changes. Write `=0.5.0-alpha.1` to stay on this one.

For new code, prefer [`qwertty-term-vt`](https://crates.io/crates/qwertty-term-vt). It has the same
features, with a native Rust API.

## Features

- `kitty-graphics` (default), `png`, `log`, `tracing` and `allocator_api` are those of
  libghostty-rs.
- `extra` adds what the engine can do and libghostty 1.1.0 has no API for. Code that uses it can't
  switch back to libghostty-rs.
- `link-dynamic` and `vendored` are accepted and do nothing.

## Differences

- `ghostty_type_json` is the only C function without an implementation.
- Iterators don't use the allocator that you pass in.

The tests of libghostty-rs run against this crate, and its output is compared with that of the
original library.

The minimum Rust version is 1.93, and 1.100 for `allocator_api`.

## License

MIT OR Apache-2.0. The safe API is copied from libghostty-rs, whose license is in
`LICENSE-libghostty-rs`.
