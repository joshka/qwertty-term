# qwertty-term

[![CI](https://github.com/joshka/qwertty-term/actions/workflows/ci.yml/badge.svg)](https://github.com/joshka/qwertty-term/actions/workflows/ci.yml)

A Rust rewrite of [Ghostty](https://ghostty.org): a terminal for macOS, and crates to put a terminal
in your own program.

**This is experimental.** The macOS app works well enough for daily use, but expect bugs, missing
features and breaking changes. If you want a finished terminal, use Ghostty. If you want its engine
in Rust, [libghostty-rs](https://github.com/Uzaaft/libghostty-rs) wraps the original.

## Which Ghostty this matches

As of 2026-12-25, on `main`:

| Part                          | Based on                                | How close                                                 |
| ----------------------------- | --------------------------------------- | --------------------------------------------------------- |
| Engine and key encoding       | [libghostty 1.1.0][engine] (2026-12-10) | Same output, except [these][differ]                       |
| App, fonts, drawing and shell | [Ghostty `44d45fd`][app] (2026-12-24)   | Most fixes, [many features][coverage], [some left][drift] |

The crates on crates.io are still 0.4.0, from July, and match an older Ghostty.

"Same output" is tested: both engines get the same input, and their screens and replies must match.

## Speed

Measured on 2026-12-25 on an M2 Max ([details](docs/benchmarks/2026-12-25.md)):

| Compared                                                   | Result                                             |
| ---------------------------------------------------------- | -------------------------------------------------- |
| App and Ghostty 1.4.0, reading output (vtebench, 12 tests) | 3% to 25% less time                                |
| App and Ghostty 1.4.0, frames per second (DOOM-fire)       | About the same: 1,073 and 1,088                    |
| Engine and libghostty 1.1.0, the same 12 inputs            | From 7% less time to 14% more, and 27% for Unicode |

## Try the app

You need macOS 13 or later, Rust and the Xcode command line tools.

```sh
git clone https://github.com/joshka/qwertty-term
cd qwertty-term
cargo xtask install   # puts qwertty-term.app in /Applications
```

The [app's README](crates/qwertty-term/README.md) has the settings, updating and removing. There is
also an early Linux app, `qwertty-term-gtk`. It ignores the config, and shows no emoji.

## Use the crates

| Crate                                                                       | For                                             |
| --------------------------------------------------------------------------- | ----------------------------------------------- |
| [`qwertty-term-vt`](https://crates.io/crates/qwertty-term-vt)               | The engine: bytes in, screen out                |
| [`qwertty-term-vt-compat`](https://crates.io/crates/qwertty-term-vt-compat) | The engine with the API of libghostty-rs        |
| [`qwertty-term-renderer`](https://crates.io/crates/qwertty-term-renderer)   | Drawing with Metal, OpenGL or in software       |
| [`qwertty-term-font`](https://crates.io/crates/qwertty-term-font)           | Finding, shaping and drawing fonts              |
| [`qwertty-term-sprite`](https://crates.io/crates/qwertty-term-sprite)       | Box drawing and other symbols that need no font |
| [`qwertty-term-input`](https://crates.io/crates/qwertty-term-input)         | Encoding of keys, mouse and paste               |
| [`qwertty-term-termio`](https://crates.io/crates/qwertty-term-termio)       | Running a shell in a pseudoterminal             |

They work without a window. [Embedding](docs/embedding.md) shows how to go from bytes to a picture.

## More

- [Feature coverage](docs/feature-coverage.md), compared with Ghostty
- [Benchmarks](docs/benchmarks)
- [Architecture](docs/architecture.md) and [decisions](docs/adr)
- [Changelog](CHANGELOG.md)

## License

MIT. This is a port of Ghostty, © Mitchell Hashimoto and contributors, also MIT. It isn't affiliated
with the Ghostty project.

[engine]: https://github.com/ghostty-org/ghostty/commit/58deb5fb92503433c9da25047f9e7932b0ef1a2c
[app]: https://github.com/ghostty-org/ghostty/commit/44d45fd828674ec65077366c9aa725a7e4741c71
[differ]: crates/qwertty-term-vt/README.md#differences-from-libghostty
[drift]: docs/upstream/drift.md#the-app-up-to-44d45fd82
[coverage]: docs/feature-coverage.md
