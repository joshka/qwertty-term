# qwertty-term

[![CI](https://github.com/joshka/qwertty-term/actions/workflows/ci.yml/badge.svg)](https://github.com/joshka/qwertty-term/actions/workflows/ci.yml)

A full Rust rewrite of [Ghostty](https://ghostty.org) — terminal emulator engine, font
stack, Metal renderer, and native macOS app — ported subsystem-by-subsystem from the Zig
source with differential testing against the original as the
correctness oracle.

Status: **daily-drivable on macOS.** Native AppKit app with tabs, splits (zoom, dimming,
equalize), Cmd+F search, scrollback, IME, kitty + legacy keyboard protocols, mouse
reporting, shell integration, themes, ligatures, Apple Color Emoji, and nerd-font glyph
sizing at parity with upstream. Performance is competitive but not yet optimized:
[vtebench](https://github.com/alacritty/vtebench) puts it ahead of Ghostty 1.3.1 on most
suites but behind current Ghostty `main` (whose recent perf work is substantially faster);
no dedicated perf tuning has happened yet. See `docs/benchmarks/` for the honest numbers.

```sh
cargo run -p qwertty-term --release          # the terminal
cargo build -p qwertty-term --profile dist  # to install: smaller and faster, slow to build
cargo run -p frame-capture -- --help        # headless VT-bytes → PNG (embeddability demo)
cargo test --workspace                      # ~1500 engine tests + differential + smokes
```

## Design highlights

- `qwertty-term-vt` — the VT engine: page-based scrollback, ref-counted styles, kitty
  graphics/keyboard, verified by a 176-case differential corpus against `libghostty-vt`,
  fuzzing (incl. resize-interleaved), and Miri.
- `qwertty-term-font` — CoreText faces + discovery, rustybuzz shaping, procedural sprite glyphs
  (`qwertty-term-sprite`, pixel-identical to upstream goldens), emoji + nerd-font constraints.
- `qwertty-term-renderer` — Metal, IOSurface-backed presentation, upstream's shaders verbatim,
  run-based shaping with caching, per-row dirty tracking (equality-proven vs full redraw).
- `qwertty-term-termio` — rustix PTY + upstream's two-stage read pipeline (no async runtime;
  see `docs/adr/002`).
- Embeddable by construction: `examples/frame-capture` renders deterministic PNGs from
  bytes through public APIs only. See `docs/embedding.md` for the embedding guide.

Docs: `docs/rewrite-prompt.md` (mission/constitution), `docs/roadmap.md` (work breakdown),
`docs/analysis/` (~30 commit-stamped subsystem analyses), `docs/adr/` (decisions).

## Relationship to upstream

Not affiliated with the Ghostty project. Ported code preserves upstream semantics and
attribution (MIT, see LICENSE); deliberate deviations (TOML config, no tokio, native-Rust
app shell) are recorded as ADRs. Upstream bugs found during porting are reported back
(`work/upstream/`).
