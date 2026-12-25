# Port status ledger

Per-file status of the Zig→Rust port. Columns: analysis doc written, code ported, inline
tests ported (count), notes. Reference Zig tree: `~/local/ghostty` (record the commit you
ported against). Extraction candidates from the rewrite prompt are flagged inline.

Status legend: `—` not started · `WIP` · `done`

## Now — 2026-12-24

The engine, `qwertty-term-vt`, matches libghostty-vt 1.1.0 (tag `vt-1.1.0`, `58deb5fb9`).
[#347](https://github.com/joshka/qwertty-term/pull/347) (the rest of libghostty 1.1.0) finished
that work. What was compared, and the few differences that remain, are in
`docs/plans/vt-1.1/status/proof.md`. The other crates are ports of `2da015cd6`,
with most of the later fixes up to `44d45fd82` (see `docs/upstream/drift.md`).

| Subsystem        | State                                                                                                                                        |
| ---------------- | -------------------------------------------------------------------------------------------------------------------------------------------- |
| Terminal engine  | matches 1.1.0, including tmux control mode                                                                                                   |
| Input / keybinds | encoders match 1.1.0, except Win32 input mode, which is not ported; some keybind actions are missing                                         |
| Renderer         | Kitty images and animation, links on Metal; images and animation on OpenGL; background images, custom shaders and display-link pacing remain |
| macOS app        | tabs, splits, quick terminal, notifications, tmux windows as tabs; command palette and inspector remain                                      |
| Fonts            | CoreText complete; FreeType has no color glyphs                                                                                              |
| Config surface   | most of upstream's ~200 keys are not wired                                                                                                   |
| Linux / GTK      | a working terminal with tabs, clipboard and Kitty images; no config, splits or input methods                                                 |

`docs/feature-coverage.md` has the details. The sections and tables below are a record of the first
port, against `2da015cd6`, except where a row says 1.1.

### Recertification — VT-engine completeness tail (2026-07-14, vt-tails)

The `Terminal / VT engine` section of `docs/feature-coverage.md` is now **fully `[x]`/`[—]`
except tmux control mode** (deferred, Josh-gated). Closed this pass (succeeding T5's
lib-layer parity work):

- **XTGETTCAP** (#241) — ported the full ghostty terminfo capability table (268 caps +
  `TN`/`Co`/`RGB` specials) with byte-faithful `xtgettcapMap` encoding (`\E`→ESC, leading
  `^X`→ctrl, `%`-param strings verbatim); `TN` stays `qwertty-term`. Was 6 hardcoded caps.
  Generated from upstream by `crates/qwertty-term-vt/scripts/gen_terminfo.py`; 11 unit tests
  (termio-layer reply, no differential oracle).
- **XTWINOPS** (#244) — report ops 14/16/18/21 t now gated on `params.len()==1` (extra params
  ignored, matching `stream.zig:2003-2030`); title stack 22/23 confirmed a faithful
  apprt-level no-op. Unit test + differential corpus case (agrees vs oracle).
- **DECRQSS** — already at full parity (SGR/DECSCUSR/DECSTBM/DECSLRM); stale checkbox corrected.
- **OSC 21** kitty color protocol — already fully implemented (#28, set/reset/query); checkbox.
- **VT config toggles** (#249) — engine seams for all six (app-tails wires the config keys):
  `set_title_reporting`, `set_kitty_graphics_size_limit` (new); `set_enquiry_response`,
  `set_osc_color_report_format`, `Options::max_scrollback_bytes`, KAM mode-2 via `Terminal::modes`
  (pre-existing). Seam map handed to app-tails' Inbox.
- **Tertiary Device Attributes** — the stream-handler delta's flagged `= c` divergence
  reverified: our `DECRPTUI` reply agrees with the libghostty-vt oracle; locked in with a
  `reply_diffing/tertiary_da_probe` corpus case.

The `docs/analysis/stream-handler-delta.md` table predates T5+this pass; its "missing" rows
for OSC/DCS/mouse/XTWINOPS/XTGETTCAP/DECRQSS are now shipped. Remaining true gaps there are
app/renderer seams (mode-5 reverse, 2026-timer, 1004/2048 initial reports, linefeed-mode) or
Josh-gated (tmux), not VT-engine core.

## Phase 0 — foundations

| Item                                                                         | Status          | Notes                                                                                                                                                                                                                                                 |
| ---------------------------------------------------------------------------- | --------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| jj workspace restructure (`work/default` + chunks)                           | done            | 2026-07-06                                                                                                                                                                                                                                            |
| Cargo workspace skeleton (`crates/qwertty-term-vt`, `crates/spike`, `xtask`) | done            | spike renamed `qwertty-term-spike`, all 67 tests green                                                                                                                                                                                                |
| libghostty-vt reference build (Zig)                                          | done            | tag `vt-1.1.0` (`58deb5fb9`) in `~/local/ghostty-vt-1.1.0`; `mise exec zig@0.17.1 -- zig build -Demit-lib-vt=true -Doptimize=ReleaseFast` → `zig-out/lib/libghostty-vt.a`; note: header docs `max_scrollback` as lines but it is BYTES of page memory |
| Differential harness (`qwertty-term-vt` vs libghostty-vt)                    | done (scaffold) | `crates/vt-diff`, feature `reference` (off by default; trunk green without Zig artifact); `Oracle` trait ready for the Rust side; 7/7 tests incl. 3 spike fixtures matching the reference; analysis: `docs/analysis/libghostty-vt-c-api.md`           |
| Fuzz targets (parser/stream)                                                 | done (target)   | `crates/qwertty-term-vt/fuzz` (own workspace); parser+utf8 no-panic target compiles on nightly; campaign run 2026-07-07: 7.9M runs / 121s, zero crashes                                                                                               |
| Criterion bench skeleton                                                     | done            | baselines: ascii ~108 MiB/s, sgr ~104 MiB/s, utf8_mixed ~437 MiB/s (untuned)                                                                                                                                                                          |
| Unicode table codegen (xtask)                                                | done            | `cargo xtask gen-unicode` (UCD 18.0.0 pinned, downloads gitignored); 3-stage LUT matching ghostty's format; **exact parity: 0 mismatches vs ghostty's generated table over all 1,114,112 codepoints**; analysis: `docs/analysis/unicode.md`           |

## Milestones

### M1 certification (2026-07-08)

The `qwertty-term-vt` engine is certified against ghostty `2da015cd6`:

- **Differential parity**: zero divergences vs ReleaseFast libghostty-vt across 3 replay
  fixtures, 8 hand streams, and the 114-case corpus (11 torture suites + 4 real-app
  captures) — on screen text, cursor, AND formatter output.
- **Tests**: 1,428 lib tests (Terminal 419; every upstream inline test ported or its
  absence justified in the ledger; 2 blocked on marked seams).
- **Fuzz**: 7.9M runs / 121s, zero crashes. **Miri**: clean per module (bounded); caught
  and fixed 3 real bugs during the port (2 Stacked Borrows, 1 UAF).
- **Perf gate**: 0.52-0.63x of ReleaseFast reference on all four streams (gate ≥0.5x).
- **Engine bugs found by the verification net itself**: spacer-tail overwrite panic
  (corpus), wrap-join blank-trim divergence (backfill), grapheme-OOM silent-drop
  infinite loop (backfill glitch fixture) - all fixed with regression tests.
- Known deferrals tracked in the ledger; upstream findings drafted in work/upstream/.

| Milestone                                                       | Status              | Notes                                                                                                                                                                                                                                                                                                                                                         |
| --------------------------------------------------------------- | ------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Differential parity (fixtures + hand streams + 114-case corpus) | **done 2026-07-07** | zero divergences vs libghostty-vt; corpus (11 torture suites + 4 real-app captures) found+fixed 1 engine bug (spacer-tail overwrite panic)                                                                                                                                                                                                                    |
| Spike frontends on qwertty-term-vt engine                       | **done 2026-07-06** | `cargo run -p qwertty-term-spike -- --window`; snapshot read-back API added to qwertty-term-vt (also serves embeddability); spike's old core deleted; was-limitations now closed 2026-07-07: OSC 52 read-back (drainable clipboard events + window auto-copy), dynamic palette (snapshot carries palette/fg/bg, renderer resolves), distinct underline styles |

## Phase 1 — VT core (`src/terminal/` → `crates/qwertty-term-vt`)

| Zig file                                                  | Analysis | Port                | Tests                                                                                                                                                     | Notes                                                                                                                                                                                                                                                                                                                                                                                            |
| --------------------------------------------------------- | -------- | ------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| page.zig                                                  | done     | done                | 26 (Zig 46, consolidated)                                                                                                                                 | Miri clean (85 lib tests, caught+fixed a Stacked Borrows bug); deferred to PageList chunk: verifyIntegrity, clone/cloneBuf+mmap pool, swapCells, Style::bg plumbing; analysis: `docs/analysis/page-memory.md`; **verify consolidation coverage during PageList chunk**                                                                                                                           |
| PageList.zig                                              | done     | done                | 102 (Zig 205; 17 highlight tests → highlight chunk, tripwire-alloc N/A, resize permutations covered by 25 representative)                                 | pools/pins/viewport/scroll/erase/clone/split/compact + full reflow; Miri: pagelist 92/92 + page 73/73 scoped (10 pathological tests normal-runner-only); Page verify_integrity completed (was no-op) — consolidated Page tests held up; analysis: `docs/analysis/pagelist.md`                                                                                                                    |
| Parser.zig                                                | done     | done                | 25/25                                                                                                                                                     | + table test; 14 vte differential tests, 4 divergences pinned (empty params, colon-non-m, param-overflow policy, utf8 ownership); analysis: `docs/analysis/vt-parser.md`                                                                                                                                                                                                                         |
| stream.zig / stream_terminal.zig                          | done     | done                | 20/38 + 13/65 (skips = seam-owned: kitty-kbd/gfx, XTWINOPS, mouse, SIMD, C-ABI)                                                                           | Handler trait + TerminalHandler w/ drainable reply queue; added Terminal resize/deccolm/OSC-133 prompts/DECRQSS printAttributes; **differential: ZERO divergences vs libghostty-vt** (3 fixtures + 8 hand streams + 114-case corpus); perf fast paths (print_slice, bulk CSI params) landed 2026-07-07 at 0.52-0.63x (gate PASSED); analysis: `docs/analysis/stream.md`, `docs/analysis/perf.md` |
| Terminal.zig                                              | done     | done (ops complete) | 76 (Zig 381; rest = edge permutations + stream-driven)                                                                                                    | all tiers: erase/scroll/edit (l/r margins), SGR apply, alt-screen 47/1047/1049, full_reset/DECALN, mode-2027 clustering print; Miri fixed real aliasing bug (node_page_ptr); deferred: DECRQSS printAttributes, deccolm, DECSTR, OSC-133 prompt hooks + stream/kitty-exec seams                                                                                                                  |
| Screen.zig                                                | done     | done                | 93 (Zig 188+5 kitty/key; ~85 deferred by category: Selection ~45, SGR ~13, hyperlink-query 9, promptClickMove 17, cursorCopy)                             | Miri clean on all screen:: tests; testWriteString+dumpString harness ported; placeholders pending: charset stub (unify with charsets.rs), semantic types (unify with osc), Selection scaffold; analysis: `docs/analysis/screen.md`                                                                                                                                                               |
| sgr.zig                                                   | done     | done                | 30 (Zig 31; 1 C-ABI-only N/A)                                                                                                                             | colon/semicolon rules only for params 4/38/48/58; fuzzer crash case `ESC[58:4:m` pinned                                                                                                                                                                                                                                                                                                          |
| csi.zig                                                   | done     | done                | 5 (Zig 0)                                                                                                                                                 | net-new tests                                                                                                                                                                                                                                                                                                                                                                                    |
| osc.zig + osc/parsers/                                    | done     | done                | 269/269 (+12 new)                                                                                                                                         | all 25 Command variants; zero parser changes (seam held); prefix trie flattened to string match (equivalent); X11-name unification in flight (dedup chunk); analysis: `docs/analysis/osc.md`                                                                                                                                                                                                     |
| dcs.zig / apc.zig                                         | done     | done                | 8/8 + 14/15                                                                                                                                               | XTGETTCAP, DECRQSS (m/r/s/" q"), tmux-enter; APC → kitty-gfx/glyph/tmux seams with TODO(chunk:) markers; kitty max_bytes section-boundary semantics preserved; analysis: `docs/analysis/dcs-apc.md`                                                                                                                                                                                              |
| style.zig / color.zig                                     | done     | done                | 8 + 26                                                                                                                                                    | StyleSet done; full color port (X11 names via embedded rgb.txt, CIELAB 256-cube light/dark logic, RGB.parse grammar); analysis: `docs/analysis/terminal-state.md`                                                                                                                                                                                                                                |
| modes.zig / charsets.zig / Tabstops.zig                   | done     | done                | 12/3/5 (Zig 12/1/5)                                                                                                                                       | modes table via macro_rules!; bitsets → plain arrays (not load-bearing)                                                                                                                                                                                                                                                                                                                          |
| hyperlink.zig                                             | done     | done                | 0 (matches Zig)                                                                                                                                           | PageEntry/HyperlinkSet data model                                                                                                                                                                                                                                                                                                                                                                |
| kitty/graphics_*.zig                                      | done     | done                | 63 model + 10 exec                                                                                                                                        | model + exec (cursor-tracked placements, q-inheritance, quiet replies); base64 trailing-bits fidelity fix; placeholders, file and shared memory images and animation came later (1.1 table below)                                                                                                                                                                                                |
| kitty/key.zig                                             | done     | done                | 5/5                                                                                                                                                       | FlagStack in screen/kitty_key.rs                                                                                                                                                                                                                                                                                                                                                                 |
| Selection.zig / SelectionGesture.zig                      | done     | done                | 18/18 + 46/46 Screen tests                                                                                                                                | pin-based Bounds, clone-with-remap clipping, local selectionString; Miri clean (1 bounded skip); gesture layer since ported (`screen/selection_gesture.rs`); deferred: promptClickMove(17), StringMap pin-map; analysis: `docs/analysis/selection.md`                                                                                                                                            |
| formatter.zig                                             | done     | done                | 49 (Zig 100; consolidation justified: no raw-Page test builder — each behavior asserted at Terminal/Screen level, VT/HTML/plain byte assertions verbatim) | plain/vt/html + Extra re-emission; **formatter differential vs ghostty_formatter_*: no divergences**; deferred: pin_map, rect-selection subsets, HTML anchors; analysis: `docs/analysis/formatter.md`                                                                                                                                                                                            |
| highlight.zig + PageList highlightSemanticContent         | done     | done                | 0/0 + 17/17                                                                                                                                               | upstream bug found: Flattened.init writes nonexistent field (lazily compiled, no callers); pagelist now 119 tests; analysis: `docs/analysis/highlight.md`                                                                                                                                                                                                                                        |
| UTF8Decoder.zig                                           | done     | done                | 3/3                                                                                                                                                       |                                                                                                                                                                                                                                                                                                                                                                                                  |
| unicode/ (grapheme, tables)                               | done     | done                | 13                                                                                                                                                        | ghostty `2da015cd6`; `grapheme_break` FSM (const-evaluated 8 KiB table), `codepoint_width`, VS15/VS16 effects; all inline tests from grapheme.zig/main.zig/c/unicode.zig ported; oracle cross-checks: 188 width + 3,915 break divergences, all classified (terminal tailorings); symbols table deferred to renderer phase                                                                        |
| bitmap_allocator.zig / ref_counted_set.zig / hash_map.zig | done     | done                | 22/0/12 (Zig 21/0/22)                                                                                                                                     | hash_map tests consolidated; unsafe boundaries documented per module                                                                                                                                                                                                                                                                                                                             |

### Added or extended for 1.1

Ported from `vt-1.1.0`. Paths are under `crates/qwertty-term-vt/src/` unless they say otherwise, and
tests are the unit tests in those files on 2026-12-24.

| Zig                                | Rust                                   | Tests | Notes                                                                                     |
| ---------------------------------- | -------------------------------------- | ----- | ----------------------------------------------------------------------------------------- |
| render.zig                         | `render.rs`, `render/`                 | 63    | what to draw, with row identity, dirty rows and image placements; the app does not use it |
| kitty/ graphics                    | `kitty/`                               | 293   | animation, relative placements, files and shared memory; includes the clipboard and keys  |
| snapshot format                    | `saved_state/`                         | 109   | also restores record by record into a running terminal; the app does not use it           |
| compress/, mem.zig                 | `compress/`, `pagelist/compression.rs` | 7     | the embedder has to ask for it, and the app does not; Windows is not covered              |
| clipboard and paste                | `clipboard.rs`, `kitty/clipboard.rs`   |       | OSC 52 and 5522, with grants and paste events; counted in the row for `kitty/`            |
| dnd.zig, kitty/dnd*.zig            | `dnd/`                                 | 24    | through callbacks; the app does not use it                                                |
| apc/glyph/                         | `apc/`                                 | 31    | off by default; the app does not draw registered glyphs                                   |
| tmux/                              | `tmux/`                                | 130   | with the viewer, moved here from the app; also tested against a real tmux                 |
| log messages, c/sys.zig            | `log.rs`                               | 3     | through a sink; allocation failures, tmux and placeholder cells are not reported          |
| C API, through libghostty-rs's API | `crates/qwertty-term-vt-compat`        | 173   | `ghostty_type_json` is missing                                                            |

Upstream tests that were left out, and why, are in `docs/plans/vt-1.1/status/<lane>.md`.

Later phases: add tables as the phase opens (termio, font, renderer, input, config, core,
ffi, macOS).
