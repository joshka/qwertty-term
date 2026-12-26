# qwertty-term

[![CI](https://github.com/joshka/qwertty-term/actions/workflows/ci.yml/badge.svg)](https://github.com/joshka/qwertty-term/actions/workflows/ci.yml)

A Rust rewrite of [Ghostty](https://ghostty.org): a terminal for macOS, and crates to put a terminal
in your own program.

**This is experimental.** The macOS app works well enough for daily use, but expect bugs, missing
features and breaking changes. If you want a finished terminal, use Ghostty. If you want its engine
in Rust, [libghostty-rs](https://github.com/Uzaaft/libghostty-rs) wraps the original.

## Which Ghostty this matches

Version 0.5.0, as of 2026-12-25:

| Part                          | Based on                                | How close                                                 |
| ----------------------------- | --------------------------------------- | --------------------------------------------------------- |
| Engine and key encoding       | [libghostty 1.1.0][engine] (2026-12-10) | Same output, except [these][differ]                       |
| App, fonts, drawing and shell | [Ghostty `44d45fd`][app] (2026-12-24)   | Most fixes, [many features][coverage], [some left][drift] |

"Same output" is tested: both engines get the same input, and their screens and replies must match.

## Speed

Measured on 2026-12-25 on an M2 Max ([details](docs/benchmarks/2026-12-25.md)):

| Compared                                                   | Result                                             |
| ---------------------------------------------------------- | -------------------------------------------------- |
| App and Ghostty 1.4.0, reading output (vtebench, 12 tests) | 3% to 25% less time                                |
| App and Ghostty 1.4.0, frames per second (DOOM-fire)       | About the same: 1,073 and 1,088                    |
| Engine and libghostty 1.1.0, the same 12 inputs            | From 7% less time to 14% more, and 27% for Unicode |

## Try the app

On a Mac with Apple silicon and macOS 13 or later, install it with [Homebrew](https://brew.sh):

```sh
brew install --cask joshka/tap/qwertty-term
```

The app isn't notarized, so macOS blocks it the first time. Open it, close the warning, then click
Open Anyway in System Settings > Privacy & Security.

Or build it, on any Mac with macOS 13 or later, Rust and the Xcode command line tools:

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

## Other Rust ports of Ghostty

Lines of code on 2026-12-25, in thousands, without blank lines and comments:

| Project                                                                         | Covers                         | Follows Ghostty                                                                                                  | Code | Tests | Last commit |
| ------------------------------------------------------------------------------- | ------------------------------ | ---------------------------------------------------------------------------------------------------------------- | ---: | ----: | ----------- |
| qwertty-term (this one)                                                         | macOS app, crates              | [See above](#which-ghostty-this-matches)                                                                         | 118  | 91    | 2026-12-25  |
| [AirelyDev/rustty](https://github.com/AirelyDev/rustty)                         | Linux app, macOS core, library | [`246f702`](https://github.com/ghostty-org/ghostty/commit/246f702876b924a1cb7cade1e99274d1470302fc) (2026-10-09) | 266  | 239   | 2026-10-12  |
| [autistic-computer/ghostty-rs](https://github.com/autistic-computer/ghostty-rs) | Linux app, macOS core, library | [`93967b7`](https://github.com/ghostty-org/ghostty/commit/93967b7f9478e94dcbb42125c8a90f34feb40d75) (2026-10-29) | 183  | 106   | 2026-12-20  |
| [ddidderr/ghostty-rs](https://github.com/ddidderr/ghostty-rs)                   | Linux app, macOS core, library | [1.3.1](https://github.com/ghostty-org/ghostty/releases/tag/v1.3.1) (2026-03-13)                                 | 119  | 65    | 2026-10-29  |
| [hakergeniusz/libphantom](https://github.com/hakergeniusz/libphantom)           | Library, in progress           | [`c4b980b`](https://github.com/ghostty-org/ghostty/commit/c4b980bff796ec248a395241593779c5bfa08a29) (2026-11-28) | 69   | 44    | 2026-11-29  |
| [lassejlv/rustty](https://github.com/lassejlv/rustty)                           | Linux app, macOS core, library | [`93967b7`](https://github.com/ghostty-org/ghostty/commit/93967b7f9478e94dcbb42125c8a90f34feb40d75) (2026-10-29) | 181  | 105   | 2026-11-01  |
| Ghostty itself, in Zig                                                          | Linux app, macOS core, library | [`44d45fd`][app] (2026-12-24)                                                                                    | 171  | 122   | 2026-12-24  |

"macOS core" means that the app around it is Ghostty's own, in Swift, which isn't counted. The
numbers show size, not quality or completeness. [How they were counted](docs/rust-ports.md).

## More

- [Website](https://qwertty-term.joshka.net), with comparisons and how this was made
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
