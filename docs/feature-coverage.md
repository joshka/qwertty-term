# Feature coverage — qwertty-term vs Ghostty

Module-by-module feature matrix, built from Ghostty's own feature catalog (its ~230
`Config.zig` options, `Binding.zig` keybind actions, and terminal modes) cross-referenced
against what qwertty-term has shipped. The VT engine section is measured against the tag
`vt-1.1.0`, and the others against the older commit `2da015cd6`. Curated, not
per-sequence-exhaustive — each section can be deepened to individual-sequence granularity
by a dedicated audit thread.

Legend: `[x]` parity / working · `[~]` partial or reduced · `[ ]` not yet · `[—]`
deliberately not planned (deviation / non-goal).

**Read the percentages honestly — three caveats that make them smaller than they look:**

1. **Outside the engine, the percentages count the features of 2026-07-06.** The engine matches
   `vt-1.1.0` (2026-12-10). The changes to the app, renderer, fonts and config up to 2026-12-24
   (`44d45fd82`) were compared later, and most that matter here are ported.
   `docs/upstream/drift.md` lists what was left out.
2. **A single number per section averages two platforms that have diverged.** macOS (Metal +
   CoreText + AppKit) and Linux (OpenGL + FreeType + GTK) are now materially different
   completeness stories. Sections where that matters carry split figures. **Unless a line says
   otherwise, assume a `[x]` was built and verified on macOS**; the Linux column of the same
   feature may be absent, partial, or (for emoji) not working at all.
3. **`[x]` means the behavior works, not that it is configurable.** Several features are ported
   and hardcoded to upstream's default with no config key (`tab-inherit-working-directory`,
   `shell-integration-features`). Those are `[~]` and say so — but the
   distinction is easy to miss when planning "what's left".

Last audited **2026-07-16** (per-section adversarial audit against the code; corrections
below). The engine section, and what the 1.1 work changed elsewhere, were checked again on
**2026-12-24**. Sections are otherwise updated by each thread at closeout, so freshness varies —
a section not listed in that audit may lag its code.

## At a glance

| Area                | macOS | Linux | Notes                                                 |
| ------------------- | ----- | ----- | ----------------------------------------------------- |
| VT engine           | ~99%  | ~99%  | Platform-free; compared with libghostty-vt 1.1.0      |
| Fonts & shaping     | ~70%  | ~55%  | Linux: no emoji/color, glyph constraints no-op        |
| Rendering           | ~70%  | ~55%  | Linux: `display-p3` would mis-render                  |
| Input encoders      | ~78%  | ~78%  | Platform-free                                         |
| Keybind system      | ~85%  | ~10%  | GTK doesn't use the `Set` yet — bespoke table         |
| Config surface      | ~35%  | ~0%   | 75 keys wired; **the GTK app reads none of them**     |
| App chrome / window | ~50%  | ~25%  | Linux has tabs + headerbar; no splits, no IME         |
| Embeddability       | ~90%  | ~90%  | A qwertty-term goal beyond Ghostty; 8 crates at 0.4.0 |

**The honest one-liner:** the engine matches libghostty-vt 1.1.0 and is platform-free; the *app* is
much further along on macOS than Linux; and config is the thinnest layer everywhere — most ported
behavior is reachable only at its default.

**Biggest gaps, in the order they hurt:**

1. **The GTK app ignores user config entirely** — font family/size, theme, and keybinds are
   hardcoded (`Face::load_embedded`, no theme wired, bespoke key table). Every config key
   listed as `[x]` below is macOS-only in practice. This is the single largest honesty gap
   between "what the doc says" and "what a Linux user gets".
2. **Emoji do not render on Linux** at all (four independent causes — see Fonts).
3. **Linux app chrome**: no splits (the *model* is portable and done — only a GTK view is
   missing), no IME/compose, no HiDPI scale.
4. **Kitty images** work on Metal and OpenGL — not Software.
5. **Config breadth** (~200 keys upstream, 75 wired) — and each new key needs wiring twice
   now that a second apprt exists.

**Cheap wins hiding in here:** `splits.rs`, `tabs.rs`, `quickterm.rs`, `selection.rs`,
`paste.rs`, `gesture.rs`, `context_menu.rs`, and `session.rs` are all **un-gated,
platform-free model code** the GTK app can consume today — Linux needs view layers, not ports.

## Terminal / VT engine (`src/terminal`, ~99% of `vt-1.1.0`, differential-proven)

What is compared with libghostty-vt 1.1.0, and the few known differences, are in
`docs/plans/vt-1.1/status/proof.md`. Several features are for embedders to switch on, and the app
does not use them yet. Those lines say so.

- [x] Parser: CSI/OSC/DCS/APC/ESC state machine, UTF-8 decode, param overflow policy
- [x] Screen/grid: pages, scrollback, wide chars, graphemes, styles (ref-counted)
- [x] Cursor movement (CUP/CUU/CUD/CUF/CUB/CHA/VPA/HVP), scroll regions (DECSTBM/DECSLRM)
- [x] Erase/insert/delete (ED/EL/ICH/DCH/IL/DL/ECH), REP
- [x] SGR: bold/faint/italic/underline(+styles)/blink/inverse/invisible/strike, 16/256/truecolor
- [x] Modes: DECCKM, DECAWM autowrap, origin, insert, reverse, alt-screen 1047/1049
- [x] Mouse modes 1000/1002/1003/1005/1006/1015/1016, focus 1004, bracketed paste 2004
      (44-entry mode table — matches upstream `modes.zig`'s 44 exactly)
- [x] Synchronized output 2026 (the macOS app doesn't draw while it's on, for one second at
      most), DECSCUSR cursor shapes
- [x] Charsets (G0–G3, DEC special graphics), DECALN
- [x] Kitty graphics protocol (transmit/place/delete; exec path), animation, relative placements,
      and images from files, temporary files and shared memory (off until the embedder allows them)
- [x] Kitty keyboard protocol (progressive enhancement flags)
- [x] Kitty unicode placeholders (U=1)
- [x] OSC 0/1/2 title, 4/104 palette, 7 cwd, 8 hyperlink, 10/11/12 fg/bg/cursor, 52 clipboard
- [x] OSC 133 shell-integration marks, 22 pointer shape
- [x] DCS: DECRQSS (SGR/DECSCUSR/DECSTBM/DECSLRM), XTGETTCAP (full terminfo cap set)
- [x] Scrollback engine + viewport pins; Unicode 18 grapheme break + width (UAX #29/#11, exact)
- [x] Scrollback limits in bytes and in lines, changeable while running
- [x] Compression of idle scrollback pages (`Terminal::compress`). The macOS app
      calls it for panes that haven't changed for 250 ms, if `scrollback-compression` is on
- [x] Selection model + literal-substring search (no regex, matches upstream). The macOS app
      searches in steps of at most 4 ms per tick instead of on a thread as upstream, and follows
      new output
- [x] Snapshot/formatter (owned styled grid + reply queue) — the embeddability seam
- [x] Render state (`render`): what to draw, with row identity, dirty rows and image placements
- [x] Binary snapshot format (`saved_state`): save a terminal, and restore it at once or record
      by record into one that is running (the app does not use it yet)
- [x] `CSI 8 t` resizes the window in the macOS app, if `vt-window-resize-allowed` is on. Not
      in the GTK app, and DECCOLM doesn't resize the window yet
- [x] XTWINOPS size/title reports (14/16/18/21 t, extra-param-guarded); title stack
      push/pop (22/23 t) validated as upstream's apprt-level no-op seam
- [x] XTGETTCAP full terminfo capability set (270 caps + TN/Co/RGB) / DECRQSS at parity
- [x] OSC 9 / 9;4 (ConEmu progress) / 777 desktop notifications, iTerm2 OSC, kitty
      text-sizing / DnD / clipboard protocols, OSC 133 context signals — ~2.3k lines of
      shipped OSC parsers (`src/osc/parsers/`) that this matrix previously left uncredited
- [x] XTVERSION (`CSI > q`), XTSHIFTESCAPE, DECSCA, DECRQM; x11 color names; tabstops;
      hyperlink pages; pagelist reflow
- [x] **APC glyph protocol** (opt in with `Stream::set_glyph_protocol`). The engine decodes
      simple TrueType outlines, maintains session registrations and signals redraws. The app does
      not draw them yet.
- [x] Log messages about ignored input for embedders (`Terminal::set_log`), as in libghostty 1.1.0
- [x] Clipboard for embedders: OSC 52 and OSC 5522 with grants and paste events, through callbacks
- [x] Drag and drop (OSC 72), and OSC 99 notifications and OSC 7501, through callbacks. The app does
      not use them yet.
- [x] tmux control mode: the parsers and the viewer (`tmux/viewer.rs`), compared with a real tmux in
      `tests/tmux_attach.rs`. In the macOS app, windows are native tabs and panes are splits, with
      input, images and OSC 52 copy (ADR 006). The app does not follow another client that selects a
      window; neither does upstream's. The GTK app has no tmux support
- [x] OSC 21 kitty color protocol (set/reset/query, 8-bit `rgb:` replies) — the query
      side is our forward-port of upstream `14c829883` (postdates the pin)
- [x] VT config toggles — wired end-to-end (TOML config key → `ControllerState` →
      engine setter, applied at surface build + live on reload): `title-report`
      (`set_title_reporting`, off by default in the engine and the app),
      `enquiry-response` (`set_enquiry_response`), `osc-color-report-format`
      (`set_osc_color_report_format`), `image-storage-limit`
      (`Engine::set_kitty_graphics_size_limit`, which delegates), `scrollback-limit-bytes`
      (old name `scrollback-limit`, default 50 MB) and `-lines` (new panes only, per upstream),
      `grapheme-width-method` (default `unicode`, new panes only, per upstream),
      `vt-kam-allowed` (KAM mode 2 gates the key-input path in `encode_key_to_surface`/`send_text_to_surface`)

## Fonts & text shaping (`src/font`, ~70% macOS / ~55% Linux)

Checkmarks are CoreText/macOS unless stated. The FreeType+fontconfig stack that ships on
Linux is materially behind — emoji don't render and glyph constraints are a no-op.

- [x] `font-family` (+ discovery of styled members: bold/italic/bold-italic)
- [ ] `font-family-bold`/`-italic`/`-bold-italic` explicit overrides, and a list of families in
      `font-family` (the config takes one name)
- [x] Bold/italic via variable-font `wght` axis + synthetic fallback ladder
- [x] Ligatures (rustybuzz shaping, run-based, live in the render engine)
- [x] Cells of several codepoints on any font: skin tones, joined emoji, flags, VS15/VS16 and
      accents. One font is chosen for the whole cell, and system fonts without readable bytes are
      shaped by CoreText. In the app, mode 2027 is on by default (`grapheme-width-method`)
- [~] Emoji — **macOS only** (Apple Color Emoji discovery, pre-seeded like upstream, color
      atlas). **Not working on Linux/FreeType**, at four independent layers, any one of which
      alone would break it: rasterization hardcodes `RenderMode::Normal` and returns
      `PixelFormat::Alpha8` with no `FT_LOAD_COLOR` (`freetype.rs:401,429,479` — "a later
      slice"); the pre-seed is `cfg`'d off whenever `freetype` is on (`collection.rs:195`);
      upstream's non-Darwin strategy — an embedded NotoColorEmoji fallback
      (`SharedGridSet.zig:357`) — is unported (we vendor only NotoEmoji-Regular, referenced
      solely by a manifest test); and `set_pixel_sizes` (`freetype.rs:139`) fails on
      CBDT strike-only faces, so a discovered emoji face wouldn't even load. Note the
      *resolution* logic (presentation-aware fallback) is well ported — only rasterization
      is missing. The existing `resolver.rs:510` test asserts cmap coverage, never
      rasterization, so it passes while the feature is entirely broken
- [~] Nerd-font glyphs + per-icon constraint sizing (codegen'd table, byte-exact) — the table
      and macOS path are real, but FreeType's `rasterize_constrained` (`freetype.rs:496`)
      **discards the constraint**, so on Linux Nerd icons render unscaled and overflow the cell
- [x] Procedural sprites: box drawing, blocks, braille, powerline, legacy computing
- [x] `font-size`, embedded default fonts (JetBrains Mono + symbols, vendored)
- [x] CoreText face + fallback discovery, byte-backed named faces
- [x] Fallback fonts are resized to match the main font, by the width of an ideograph or else the
      height of an x (Ghostty's `ic_width`), and glyphs are centered in the rounded cell width
- [x] Icons and other symbols get two cells if a blank follows, and shrink to one otherwise (macOS;
      FreeType doesn't fit glyphs to cells yet)
- [ ] `font-feature` (OpenType features passthrough) — **the shaper does not support it**:
      `shaper.rs:198` calls `rustybuzz::shape(&self.face, &[], buf)` with features hardcoded
      empty. rustybuzz can do it; nothing is plumbed. (Was `[~] shaper supports, config
      unwired`, which implied only the last mile was missing)
- [~] `font-variation*` (axes settable internally; config keys unwired) — **macOS only**
      (`coretext.rs:118`); nothing on FreeType, so 0% on Linux
- [ ] `font-thicken` / `font-thicken-strength` (config flags; default-off path matches)
- [x] `adjust-*` metric overrides (13 keys: cell width/height, font-baseline,
      underline/strikethrough/overline pos+thickness, cursor thickness/height,
      box-thickness, icon-height → font `Metrics::apply`; imports + live on reload)
- [ ] `font-codepoint-map`, `font-style*` name overrides config
- [~] FreeType **face** backend (Linux) shipped — load/shape/rasterize/metrics/synthetic
      bold+italic + query parity, cfg-selected `Face` alias (ADR 003 P2). fontconfig
      **discovery wired** (`fontconfig` feature, dlopen; enabled on Linux via the renderer):
      `Descriptor`→`FcPattern`, `FcFontSort`-ranked `discover`/`discover_fallback`/
      `discover_family_style`, `FcDeferredFace`, now consumed by `collection` (styled-family
      members) and `resolver` (codepoint fallback, presentation-aware) — so installed system
      fonts resolve on Linux, not just the embedded + synthetic chain. Verified end-to-end against
      real system fonts. FreeType `Face::load_by_name` (named-family lookup) added via
      `fontconfig::discover_family` with the CoreText family-match + embedded-fallback semantics.
      FreeType `LoadFlags` (`hinting`/`force-autohint`/`autohint`) honored during rasterization
      (upstream `glyphLoadFlags` semantics; config-key parsing awaits the Linux apprt/T3 — FYI
      filed). Deferred: `monochrome` load flag, real wght-variation bold
- [x] Uncredited until now, but shipped and load-bearing: `atlas.rs` (full `Atlas.zig` port —
      reserve/set/grow + generation counters, grayscale **and** BGRA), `constraint.rs` (the
      general constraint engine), `discovery.rs` `Score` ranking, `metrics.rs` cell-metrics
      derivation, and presentation-aware resolution (`PresentationMode`)
- [ ] `font.rs` `Backend` enum is stale: its doc still says "Only `Backend::CoreText` is
      implemented today" and `default_for_platform` is macOS-gated — it contradicts the whole
      FreeType/fontconfig stack above and won't compile on Linux

## Rendering (`src/renderer`, ~70% Metal / ~50% OpenGL)

Checkmarks are Metal unless stated. Three `GpuBackend` implementors now exist behind the
generic `Engine<B>` (`gpu.rs:35`, `engine.rs:168`; default `Metal` on macOS, `Software`
elsewhere):

| Backend  | State                                                                                 |
| -------- | ------------------------------------------------------------------------------------- |
| Metal    | Complete; the only one with a windowed present path on macOS (IOSurface→CALayer)      |
| Software | Partial — kitty images are a no-op, **color/emoji glyphs skipped**, no padding-extend |
| OpenGL   | Near-complete (colour/emoji atlas upload and kitty images work)                       |

- [x] Metal backend, IOSurface-on-CALayer presentation, retina/contentsScale
- [x] Upstream shaders verbatim; frozen wire structs; grayscale + color atlases
- [x] Per-row dirty tracking (equality-proven vs full redraw)
- [x] macOS app: unchanged panes aren't drawn, and hidden ones free the GPU memory of their frames.
      The display link keeps running while nothing changes (Ghostty stops it)
- [x] Run-based shaping cache; `alpha-blending` native, `minimum-contrast`
- [x] `background-opacity`, `display-p3` / `window-colorspace` — **macOS/Metal only**. On
      OpenGL this is a live trap, not merely absent: the `Uniforms.bools` wire packs four
      one-byte bools while the GLSL reads a bit-flag `uint` (`opengl/mod.rs:27-38`). It works
      today *only* because the engine hardcodes three of them to `false`; wiring `display-p3`
      or `linear-blending` would make GL render **wrong**, not fail loudly
- [~] Timer-based frame pacing (CVDisplayLink not yet wired)
- [ ] `background-image` (+ fit/position/repeat/opacity)
- [ ] `background-blur`, `background-opacity-cells`
- [ ] `custom-shader` (shadertoy) + animation
- [x] Kitty image *rendering* (R6 COMPLETE — RGBA transmit→texture→placement quads incl.
      unicode placeholders, scrollback tracking + viewport clip/cull, delete/eviction +
      storage-limit texture reclaim, live-app rendering (kitty data through `SnapshotWindow`),
      and z-order buckets (below-bg / below-text / above-text), animation; offscreen readback +
      dirty-equality-proven. Follow-up perf note in #19: `Image.data`→`Arc` for copy-free)
- [x] Link detection + hover underline + cmd-click open (R7 COMPLETE, T2): OSC8 hyperlinks
      **and** regex-detected URLs underline on hover; cmd(super)+click opens via `open`
      (#181/#184/#189 OSC8, #194/#210 regex, #220 click), after checking the target
      (`crates/qwertty-term/src/links.rs`). A URL can go on over wrapped rows, and a click opens
      all of it, also the part that is scrolled out of view. `link-osc8` turns OSC8 links off,
      also on reload. Deferred: `link-url` config key
      (T3 wiring) + `link-previews` (hover-preview popups) — separate features, not started
- [x] **OpenGL backend (GL 4.3 core, Linux)** — `impl GpuBackend for OpenGL`
      (`opengl/mod.rs:363`), upstream GLSL vendored verbatim, driving the same generic
      `Engine<B>`. Both present paths work: headless (surfaceless EGL) and on-screen (GTK4
      GLArea `glBlitFramebuffer`), with differential pixel-parity against the Software backend
      (`tests/opengl_headless.rs`). Requires **desktop GL 4.3 core** — the shaders are
      `#version 430 core` and bind SSBOs — matching upstream's own floor (`OpenGL.zig:36-38`);
      no GLES path, no fallback
- [x] Kitty images and animation on **OpenGL**, checked in the GTK app by its text smoke
- [ ] Kitty images on **Software**
- [ ] `Backend` enum doc (`backend.rs:1-19`) still claims the crate "doesn't yet pick or link
      against any GPU API" with a `TODO(chunk:R2+ GPU backend)` — false since Metal/OpenGL
      landed

## Colors & theming

- [x] `theme` (Ghostty theme-file format loaded; a name, or a path that can start with `~/`),
      256-color palette + dynamic palette
- [x] `background`/`foreground`/`cursor-color` config overrides (seed startup Colors,
      live on reload; program OSC 10/11/12 still win); imports
- [x] `selection-background`/`-foreground` (theme + config override, per-channel);
      `cursor-text` (theme only — no Colors slot yet)
- [x] `split-divider` (implicit), search highlight colors
- [x] `palette` per-index overrides (`N=color`, on top of theme; OSC 4 still wins; imports)
- [~] `bold-color`, `cursor-opacity`, `faint-opacity` (some wired, some not)
- [x] Light and dark reports (`CSI ? 996 n`, mode 2031): follow `window-theme`, then the
      system. Not in the GTK app, and not in `tmux -CC` panes, where tmux answers
- [x] `set_window_theme` (`config`/`system`/`light`/`dark`) overrides `window-theme` until the app
      quits
- [x] `window-theme` (`auto`/`system`/`light`/`dark`): maps to each window's
      `NSAppearance` (`auto` picks light/dark by terminal-background luminance,
      matching upstream `NSAppearance+Extension.swift`); live on reload; `ghostty`
      (config-colored titlebar) is Linux-only → `system` on macOS (windowchrome smoke)
- [ ] `palette-generate`/`palette-harmonious`
- [ ] `cell-foreground`/`cell-background`, `background-opacity-cells`

## Cursor

- [x] Styles: block, bar, underline (+ `cursor-style`), hollow when unfocused
- [x] Bar-at-prompt via shell integration (DECSCUSR)
- [x] Hidden when scrolled into history
- [~] `cursor-style-blink` (style set; blink *mode* DEC 12 now threads through
      `SnapshotCursor.blinking` + gates via `FrameOptions.cursor_blink_visible` (#57, T2);
      blink *timer* animation still not implemented)
- [x] `cursor-color` config override (seeds startup `Colors.cursor`, live on reload; imports)
- [ ] `cursor-click-to-move`, `cursor-opacity`

## Window & app chrome

- [x] Native AppKit window, content-flush layout
- [ ] `window-padding-x/y` — **not implemented at all** (no config key; `geometry.rs:5`
      states the reduced R5 cut "uses no window padding", and `padding_left` is hardcoded 0).
      Previously listed `[x]`, which was simply wrong
- [ ] `window-decoration` — no config key; the style mask is hardcoded
      `Titled|Closable|Miniaturizable|Resizable` (`app.rs:5799`)
- [x] Native fullscreen (`toggleFullScreen:`)
- [ ] Non-native fullscreen (`macos-non-native-fullscreen`) — no such path exists
- [x] Menu bar (`menu.rs`, `app/menus.rs`): every item runs the action of a shortcut, shows the
      shortcut from the config also after a reload, and is gray while it can't do anything.
      Upstream's items for features that are missing here are left out: command palette, titles,
      read-only, inspector, undo, secure input, float on top, default size, updates
- [x] Tab right-click menu: Close Tabs to the Right, beside the items of macOS. Upstream's
      Rename Tab and tab colors are missing
- [x] Dock menu: New Window, New Tab
- [x] Key-window activation
- [x] `window-height`/`-width`/`-position-x`/`-position-y` (initial geometry: cells → first
      window; note upstream's position is two keys, not one)
- [x] `title` (fixed window/tab title override; forces over OSC 0/2, live on reload; imports)
- [x] `window-save-state` (default/never/always): config-gates macOS native restoration
      (`NSQuitAlwaysKeepsWindows` + per-window `isRestorable`; savestate smoke). Content restore
      complete — a tab's split tree + per-pane cwd captures to a serializable `WindowSession`,
      round-trips through JSON, and rebuilds into a tab: single-pane and multi-pane (full
      structure + per-split ratios, one shell per leaf in its saved cwd). OS wiring in place:
      each restorable window carries a restoration identifier + names the app delegate as its
      `restorationClass`, and the session encodes/decodes through the real `NSCoder` path
      (`willEncodeRestorableState` → JSON `NSString`; `didDecodeRestorableState` → rebuild).
      Session unit tests + smoke cover the tree round-trip and a live `NSKeyedArchiver` coder
      round-trip; macOS actually firing restoration on a real quit+relaunch is manual-verify only
- [x] `window-step-resize`: when true, `NSWindow.contentResizeIncrements` is set
      to the focused cell size so the window resizes in whole-cell steps (upstream
      `BaseTerminalController.swift:884`; windowchrome smoke)
- [x] `window-subtitle` (`false`/`working-directory`): upstream ships this on GTK
      only; mapped natively onto `NSWindow.subtitle`, tracking the focused pane's
      cwd, re-applied on the pace tick (windowchrome smoke)
- [x] `window-new-tab-position` (`current`/`end`): a new tab groups against the
      active tab (`current`) or the last tab in the group (`end`), matching
      upstream `TerminalController.swift:456` (windowchrome smoke)
- [—] `window-titlebar-background`/`-foreground`: GTK-only upstream — both take
      effect only when `window-theme = ghostty`, itself a Linux-only mode
      (`Config.zig:2272`/`2279`); not applicable to the macOS titlebar
- [x] `resize-overlay` (+ `-position`, `-duration`): `cols ⨯ rows` HUD (NSTextField overlay)
      on live resize, positioned per config, auto-hiding after the duration (resize smoke)
- [ ] `command-palette`, undo/redo (`undo-timeout`)

## Tabs

- [x] Native NSWindow tabs, `new_tab`/`close_tab`/`goto_tab` (Cmd+1–9)
- [x] `move_tab_to_new_window`, `window-close-tab-focus` (`right`/`left`)
- [ ] `move_tab` — `Action::MoveTab` parses (`binding/action.rs:847`) but nothing dispatches
      it in the app crate. Was listed inside an `[x]` line
- [~] `tab-inherit-working-directory` (OSC 7 pwd) — behavior works (`tabs.rs:109`) but is
      **hardcoded on**; upstream's key is a settable bool, so `false` is a no-op here
- [x] Flat tab strip in the title bar on macOS (ADR 008): click, middle click, drag to reorder, to
      another window or out of the window, close button, context menu, bell dot, progress line,
      scrolling and a list for many tabs (tab strip smoke). Ctrl+Tab cycling
- [x] Live tab titles from OSC 0/2 (per-tab window/tab-label sync, the app's
      name without one — title smoke)
- [ ] `set_tab_title` keybind action (needs the Binding.zig system — T3)
- [x] `window-show-tab-bar` policy (`auto`/`always`/`never`): mapped onto
      `NSWindowTabbingMode` (`.automatic`/`.preferred`/`.disallowed`) — upstream is
      a GTK feature; macOS gets the same config surface (windowchrome smoke)
- [ ] `gtk-tabs-location`/`gtk-wide-tabs` (Linux)

## Splits (`src/apprt` + Splits, slice 1+2 done)

**Portable:** the whole split *model* (`splits.rs`, 1386 lines — split/close/neighbor/
adjacent/hit_test/resize_dir/toggle_zoom/equalize/layout) is un-gated pure geometry with zero
objc2. Only `splitview.rs` (the NSView container + divider chrome) is AppKit. GTK needs a view
layer, not a port. The same holds for `tabs.rs` and `session.rs` (split-tree save-state).

- [x] `new_split` (Cmd+D / Cmd+Shift+D), `goto_split` directional + prev/next
- [x] `resize_split` chords, `toggle_split_zoom`, equalize
- [x] Divider drag, close-collapse, per-pane io/focus/scrollback isolation
- [x] Unfocused-split dimming (`unfocused-split-opacity`, `-fill`)
- [~] `split-inherit-working-directory` — hardcoded on (`app.rs:5231` calls `inherit_pwd`
      unconditionally); no config key, so upstream's settable bool is not honored
- [ ] `split-preserve-zoom`, `split-divider-color` config, drag-to-reparent

## Quick terminal & extra surfaces

Portability note: `quickterm.rs` (position/size parsing + origin geometry) is un-gated and
reusable, but the *placement* half won't transfer — it assumes AppKit's Y-up
`NSWindow.setFrame` coords, and Wayland has no global window positioning at all.

- [x] Quick terminal (dropdown): borderless key window, `quick-terminal-position`
      (top/bottom/left/right/center), `-size` (%/px per axis), `-animation-duration`,
      `-autohide`; in-app toggle (Cmd-`, View menu). Global hotkey deferred (ADR 0002).
- [ ] `new-window`/`new-tab` from CLI/AppleScript beyond the default first window

## Process, launch & lifecycle

- [x] Spawn `$SHELL`, inherit env/cwd; command override seam (**`QWERTTY_TERM_COMMAND`** —
      the doc previously named `GHOSTTY_RS_COMMAND`, which no longer exists). Started from the
      desktop, the account's shell instead, as upstream does. On macOS it is a login shell
- [x] Started from Finder or the Dock (`launch.rs`): shells start in the home directory, and get a
      `LANG` for the language and region in System Settings. Upstream's `LANGUAGE` isn't needed,
      since the app has no translations
- [x] macOS app bundle for the Mac that builds it (`cargo xtask install`), and a zip for releases
      (`cargo xtask package`). Missing: notarization, and what upstream's offers to other apps
      (services, opening folders and scripts, AppleScript)
- [x] Clicking the app's icon with no window open opens one
- [x] Variables meant for the parent terminal's programs (`VTE_VERSION`, `OSC7577_TOKEN`) and
      files the app has open don't reach the shell (on macOS, `login` closes the files)
- [x] cwd inheritance (OSC 7)
- [ ] `working-directory` config key — no such key exists; only OSC 7 inheritance
- [~] `command` / `-e` initial command (env-override path exists; full `-e` CLI parse partial)
- [ ] `initial-command`, `initial-window`, `wait-after-command`
- [x] `quit-after-last-window-closed` (default false on macOS) + `confirm-close-surface`
      (false/true/always; running-process decided by OSC 133 prompt state, confirm modal on
      Cmd-W / context-menu Close Pane / windowShouldClose / quitting — confirmclose smoke). The GTK
      app asks too, without the setting; without prompt marks it looks at the foreground program
- [ ] `abnormal-command-exit-runtime`, `window-inherit-working-directory`/`-font-size`

## Input & keybindings (`src/input`, ~78% encoders / ~85% bind system, ~90% of actions dispatched)

The old `~10% bind system` headline was a fossil from before the b1–b2 slices: the port is
3,712 lines across `binding/` — 85-action enum, 10-rule `Trigger::parse`, the runtime `Set`,
and 93 upstream-verified macOS defaults (asserted exactly by a test). The real shortfall is
*dispatch* (8 actions still inert) and the gaps named below, not the port.

**Linux caveat:** the GTK app does **not** use the `Set` — it has its own bespoke shortcut
table (`qwertty-term-gtk/src/app.rs:719`). The "all four bespoke key tables are retired"
claim below is true of the **macOS app only**; Linux has since introduced a fifth.

- [x] Kitty keyboard encoding, full legacy encoder, 117-entry macOS keymap (used by the app for
      every key, numeric keypad, F13 to F20, Help and Menu included), X11/Wayland keymap
      for GTK. Missing on Linux: input methods and dead keys
- [x] Bracketed paste, `macos-option-as-alt`
- [x] Byte-emitting keybinds `text:` / `esc:` / `csi:` (e.g. shift+enter, the
      default `alt+left`=esc:b word-motion) — dispatched through the ported
      `Binding.zig` `Set` (`crate::keybind::build_set` / `resolve_text_bytes`)
- [x] Font-size + clipboard keybind actions (`increase`/`decrease`/`reset_font_size`,
      `copy_to_clipboard`/`paste_from_clipboard`) dispatched through the `Set` (rebindable;
      the menu bar runs the same actions). Font-size folds the
      point delta to a fixed step; copy is plain-text (no primary selection on macOS)
- [~] `Binding.zig` port in `qwertty-term-input::binding`: trigger/action/flags model
      + parse layer (10-rule `Trigger::parse`, 85-action enum + `Action::parse`, flag
      prefixes, `=`-splitter, chain + sequence parsing, compat table) **and** the
      runtime `Set` (case-folded `mods.binding()` lookup, 5-probe `get_event`, `put`
      overwrite, **reverse action→trigger map** `get_trigger` for menu accelerators)
      **and** the full macOS `default_set()` (93 upstream-verified default binds)
      **and** `parse_and_put` (config-string application: `>`-sequences/leaders,
      `chain=`, `unbind`, with validate-before-mutate + empty-leader pruning). The
      whole config→`Set` build path is done. **App-crate dispatch (slices b1–b2):**
      all four bespoke key tables are retired — the user `keybind` text seam (b1) and
      the tab/split/search chords (b2) now resolve through one unified `Set`
      (`default_set()` + user config) at the `keyDown:`/`performKeyEquivalent:` seam.
      macOS split/search/tab chords are now upstream's exact defaults. Scroll, font-size,
      clipboard, and window/tab-lifecycle (`new_window`/`new_tab`/`close_surface`/
      `close_tab`/`toggle_quick_terminal`/`toggle_fullscreen`) action categories are now
      dispatched too (e.g. the default cmd+Enter → fullscreen),
      plus the `write_*_file` family and the actions on the terminal below. Remaining: the
      other actions listed below.
- [~] `Binding.zig` runtime: **leader-key sequences** (`ctrl+a>c`) **and `chain=`
      multi-action bindings dispatched** (`handle_key_sequence` + `resolve_actions`
      over the `Set`'s `Leader`/`Leaf`/`LeafChained` storage). Remaining: sequence
      idle-timeout + flush-on-abort, key tables, `global` binds.
- [x] Scroll keybind actions: `scroll_to_top`/`_to_bottom`/`_page_up`/`_page_down`/
      `_page_lines`/`_page_fractional` move the focused pane's scrollback viewport
      (default Cmd/Shift + Home/End/PageUp/PageDown); `config-reload` wired
- [x] `write_scrollback_file`/`write_screen_file`/`write_selection_file` (copy/paste/
      open): dump the focused pane's scrollback / viewport / selection to a temp file,
      then copy/paste/open the path (plain format only; `vt`/`html` fall back to plain)
- [x] Terminal keybind actions: `clear_screen`, `reset`, `select_all`, `adjust_selection`,
      `scroll_to_selection`/`_to_row`, `jump_to_prompt` and `search_selection`. All but the
      last do nothing in a tmux pane
- [x] Closing keybind actions: `close_surface`, `close_tab` (`this`, `other` and `right`),
      `close_window` and `close_all_windows`; `open_config`
- [ ] Keybind *actions* still needing new behavior: `paste_from_selection`, `undo`/`redo`,
      `toggle_command_palette`, `inspector`, `crash`
- [x] `keybind` config parsing — the full trigger/action grammar (not just `text:`)
      parses and, for the wired action categories, dispatches
- [~] Non-macOS `default_set()` — `build_other()` (`binding/defaults.rs:459`) ships 35 default
      binds for Linux/other, dispatched via the `cfg(not(macos))` branch. Partial vs macOS's
      93, and unused by the GTK app (see the caveat above); previously uncredited
- [ ] `key-remap` (`RemapSet` ported but unwired — issue #23)

## Mouse

- [x] Reporting (5 formats), wheel → scrollback / alternate-scroll ladder. The GTK app does this
      for the vertical wheel only; it reports no buttons, movement or horizontal scrolling yet
- [x] `mouse-scroll-multiplier`, shift-to-select over reporting
- [x] Reports of movement without a button (mode 1003), of drags with every button, and of the
      side buttons; the wheel is reported at the mouse
- [ ] A pointer shape for links, and the shapes that programs ask for (OSC 22)
- [x] `context-menu` (right-click menu): Copy (on selection)/Paste/Select All/Find/Split ×4/
      Close/Clear Screen/Reset, per-pane; `right-click-action` (context-menu/paste/copy/copy-or-paste/ignore)
- [x] `mouse-hide-while-typing` (hide on keystroke, reveal on move)
- [x] `focus-follows-mouse` (per-pane NSTrackingArea → `mouseEntered:` focuses the pane)
- [x] `middle-click-action` (`primary-paste` pastes the selection clipboard / `ignore`) — mouse2 smoke
- [x] `mouse-shift-capture` (`false`/`true`/`always`/`never`): gates whether shift overrides
      mouse reporting for selection, combined with the program's runtime XTSHIFTESCAPE request
      (`Surface.mouseShiftCapture` port; config unit tests + mouse-shift smoke)
- [ ] `cursor-click-to-move` (OSC133 zone)

## Clipboard & selection

- [x] `copy-on-select` (`none`/`primary`/`clipboard`/`both`, default `primary`: a selection
      clipboard of the app's own, which Cmd-Shift-V and the middle button paste). Programs
      can't use that clipboard
- [x] OSC 52 and OSC 5522 with `clipboard-read`/`-write`, selection string extraction
- [x] Double-click-drag select (basic); per-pane selection
- [x] Double-click *word* / triple-click *line* gestures (+ shift-click extend,
      ctrl/cmd-triple-click output select, option rectangle select, drag-past-
      edge viewport autoscroll — `SelectionGesture.zig` port, selection smoke)
- [x] `clipboard-paste-protection`/`-bracketed-safe` (confirm unsafe/multiline
      pastes), control characters in pasted text become spaces,
      `clipboard-trim-trailing-spaces`, `selection-clear-on-typing`. The GTK app also cleans
      pasted text and always asks about unsafe text; it has no settings for this yet
- [x] `selection-word-chars` (per-config word-boundary set) + `click-repeat-interval`
      (double/triple-click window) — parsed to codepoints/`Duration` and threaded into the
      gesture layer's `selection_press`/`selection_drag` + click interval (#30, wordchars smoke)
- [x] `selection-clear-on-copy` (clear the selection after an *explicit* copy — the
      `copy_to_clipboard` action / Cmd-C / menu — but not after copy-on-select, matching
      upstream; config unit test + clear-copy smoke)
- [x] `clipboard-write` permission gate
- [x] `clipboard-read` permission gate (OSC 52 and OSC 5522; only OSC 52 in `tmux -CC` panes)
- [x] Primary selection / `primary-paste` (Linux): selecting text copies it to PRIMARY, the
      middle button pastes that, and an explicit copy goes to CLIPBOARD only. The GTK app has
      no `copy-on-select` setting yet
- Portability: `selection.rs` (669 lines), `paste.rs`, `context_menu.rs`'s item model and
  `gesture.rs` are all un-gated and **already consumed by the GTK app** — for Linux this is
  wiring, not porting. Only `clipboard.rs` (NSPasteboard) is macOS-only, and
  `gesture::click_interval()` is macOS-gated with **no non-macOS fallback** (GTK hardcodes its
  own 500ms) — a small real gap

## Shell integration (`src/shell-integration`)

- [x] Vendored bash/zsh/fish/elvish/Nushell scripts (renamed for qwertty-term, sha256 manifest).
      The bash script and `bash-preexec` 0.7.0 match upstream `44d45fd82`
- [x] OSC 133 prompt marks, OSC 7 cwd, bar-cursor-at-prompt
- [x] `shell-integration` auto-detect + injection for zsh, bash, fish, Nushell and Elvish, on macOS
      and Linux; no setting to choose a shell or turn it off. Elvish users load the script in
      `rc.elv`, as upstream
- [~] `shell-integration-features` granular toggles — parsed and emitted into
      `GHOSTTY_SHELL_FEATURES` (`shell_integration.rs:60-90,250`), but **not exposed as a
      config key**: `termio.rs:130` hardcodes upstream defaults, so the toggles are
      unreachable for users
- [x] `jump_to_prompt` navigation (macOS)
- [ ] `ssh-env` / `ssh-terminfo` propagation

## Config system (`src/config`, ~35% of the key surface — the *format* is a deliberate deviation)

The old `~5%` conflated two things: the TOML-instead-of-Ghostty-format decision (a real
non-goal — 100% is not the target) and the breadth of keys wired (which has grown ~7× since).
**The GTK/Linux app reads none of this** — every key below is macOS-only in practice.

- [x] TOML config — **75 Ghostty-named keys** wired (`config.rs`, 2422 lines): theme,
      font + 17 `adjust-*`, palette/colors, 4 `quick-terminal-*`, clipboard/selection,
      bell/notify/progress, 9 `window-*`, macOS chrome, `scrollback-limit`, keybinds
- [x] `theme` resolution via Ghostty theme files
- [—] Ghostty's custom config format (replaced by TOML — ADR)
- [x] `+import-ghostty-config` converter — Ghostty `key = value` → qwertty-term TOML;
      data-driven mapping of every real `Config` field (with a drift-guard test),
      format-mismatch keys flagged as `# needs manual conversion`, unknown keys preserved
      as comments; the maintainer's real config is the acceptance test
- [~] `config-reload` action (default `cmd+shift+,`) — re-reads config and re-applies
      keybinds, copy-on-select, scroll-multiplier, **and the theme live** (palette + fg/bg/
      cursor + selection colors pushed into every surface's engine, forced full repaint
      via `PageList::mark_all_dirty`). Fonts/cursor-style/padding re-apply deferred
      (need font-grid/window rebuild, config-core.md §7)
- [x] `config-file` includes — deferred breadth-first queue, cycle detection,
      `?optional` prefix, relative-to-including-file resolution; generic TOML merge
      (last-wins scalars, append arrays)
- [x] Two-location merge (XDG + macOS App Support, last-wins) + CLI `--key=value`
      overrides (highest precedence; captured in a `OnceLock` so they replay on reload;
      invalid overrides dropped, never fatal)
- [ ] `config-default-files`
- [~] Full option surface (~200 keys) — **75 wired**; the rest map to features listed
      elsewhere here. Note each new key now needs wiring twice (AppKit + GTK)

## Notifications, bell, progress

- [~] Bell (`bell-features`): system beep + dock attention + 🔔 title indicator
      on BEL, cleared on refocus (bell smoke). Deferred: `audio`
      (`bell-audio-path`/`-volume`) + `border` flash
- [~] `desktop-notifications`: OSC 9 / OSC 777 parsed → gated → throttled (1/sec +
      5s-identical, upstream core policy) → delivered (dock attention + log; notify
      smoke). Real `UNUserNotificationCenter` banner deferred to the bundling
      milestone (ADR 0003). `app-notifications` still open
- [~] `notify-on-command-finish` (+ `-action` bell/notify, `-after` threshold): OSC 133
      `C`/`D` boundary tracking in the VT engine → per-surface timing → mode/threshold gate
      → bell and/or notification (notifycmd smoke). `abnormal-command-exit-runtime` still open
- [~] `progress-style` (OSC 9;4 progress bar): ConEmu report → vt hook → gated state
      (set/error/indeterminate/pause/remove, 0–100, 15s auto-clear) → CALayer bottom-strip
      overlay over the pane (progress smoke). Reduced to an on/off toggle (upstream is a style enum)

## Platform: macOS (`macos/Sources`, ~45% reimplemented natively in Rust)

- [x] Native window/tabs/splits/menu, theme, selection
- [x] Input methods (`NSTextInputClient`), dead keys and Unicode Hex Input. Composing text is drawn
      at the cursor, and the list of candidates opens there
- [x] Typed text, key releases and modifier keys go through the key encoder, so programs get every
      key in the form they ask for (Kitty keyboard protocol, `modifyOtherKeys`, application keypad).
      Keys with Command are never sent
- [x] Retina, key-window activation
- [x] `macos-option-as-alt` (true/false/left/right). Unset, Option is Alt on the layouts U.S. and
      U.S. International. Follows layout changes and config reloads
- Scope note: this section's `~45%` is against upstream's *app layer* (window/tabs/splits/
  menu/IME), which is defensible by its own checkbox census. It is **not** 45% of macOS
  *options*: upstream has 20 `macos-*` config keys and we wire 3 (15%)
- [~] `macos-titlebar-style`: `tabs` (the default here, drawn by the app, ADR 008) and `native`.
      `transparent` and `hidden` count as `tabs`
- [ ] `macos-secure-input` (+ indication/auto), `macos-custom-icon`/`-icon*`
- [ ] `macos-menu-bar`, `macos-applescript`, `macos-shortcuts`, `macos-dock-drop-behavior`
- [x] `macos-window-buttons` (`visible`/`hidden`): `hidden` hides the close/
      miniaturize/zoom traffic-light buttons (upstream `TerminalWindow.swift:570`);
      `macos-window-shadow` (default true): drives `NSWindow.hasShadow`
      (upstream `TerminalWindow.swift:476`) — both windowchrome smoke
- [ ] `-glass-*`, `-titlebar-proxy-icon`
- [ ] Sparkle `auto-update`, `macos-hidden`

## Platform: Linux / GTK (windowed app shipped and usable; config unwired)

`cargo run -p qwertty-term-gtk` is a real GTK4/libadwaita terminal — not a scaffold. The
honest summary: **it works as a terminal, and ignores your configuration completely.**

Requires **desktop GL 4.3 core** (`#version 430 core` + SSBOs) — upstream's own floor
(`OpenGL.zig:36-38`), no GLES path, no fallback. In a Mac VM: VMware Fusion supplies 4.3
(software); QEMU/virgl cannot (no core profile) — use `LIBGL_ALWAYS_SOFTWARE=1` (llvmpipe =
GL 4.5). Build floor is GTK 4.6 / libadwaita 1.0 (Debian bookworm = 4.8 / 1.2).

- [x] GTK4 + libadwaita app (`crates/qwertty-term-gtk`, ADR 005 P4): `adw::Application` →
      window → `GLArea` presenting `Engine<OpenGL>`, real shell via termio, FreeType glyphs
- [x] Keyboard input + shell env; mouse; **selection + clipboard copy/paste + PRIMARY +
      right-click context menu**; window resize (re-grid + `TIOCSWINSZ`)
- [x] Tabs (`AdwTabView`: new/close/next/prev/goto, cwd inheritance); headerbar + hamburger
      menu + live terminal titles (OSC 0/2)
- [x] Headless CPU render backend + FreeType font stack (ADR 003 P1/P2) — `Engine<Software>`
      renders terminal frames with no GPU / no CoreText (see Embeddability)
- [ ] **Config — nothing is wired.** Font family/size are hardcoded (`Face::load_embedded`),
      no theme is applied (selection uses inverse video as a stand-in), and keybinds use a
      bespoke table rather than the `Set`. All 75 config keys are macOS-only in practice.
      This is the largest gap between this document and a Linux user's experience
- [ ] Splits — the model (`splits.rs`) is portable and done; only a `gtk::Paned` view is missing
- [ ] IME / compose (`TODO(ime)`: needs `GtkIMMulticontext`), HiDPI scale (`TODO(scale)`:
      widget px == device px), live encode modes (`TODO(modes)`: DECCKM/kitty flags aren't
      threaded, so arrows misbehave in vim), preferences UI (`TODO(prefs)`)
- [x] Kitty images and animation
- [ ] Emoji / color glyphs (blocked in the font layer — see Fonts), dirty-tracked redraw (a 60Hz tick
      redraws unconditionally)
- [ ] `gtk-*` config keys (~10), `linux-cgroup*`, Wayland/X11-specific glue, notifications/portals
- [~] **fontconfig discovery** wired (ADR 003 P2): styled-family members + codepoint fallback
      resolve from installed system fonts via fontconfig (dlopen), enabled on Linux through the
      renderer. `force-autohint`/`freetype-load-flags` FreeType flags still deferred.
- [~] **Linux pixel-test coverage** (#42): the renderer's acceptance pixel tests run on the Linux
      CI lane over the `Software` backend + FreeType — real glyph/sprite/baseline/ligature coverage
      beyond the headless smoke. Un-gated: `bold_italic_pixels`, `sprite_specimen`, `text_baseline`,
      `default_fg_ink` (both cases), `ligature_pixels` (via FreeType `load_by_name`). Deferred
      (need Software color/image compositing): `emoji_pixels`, `kitty_image_pixels`, cursor tests;
      `first_pixels` stays the Metal IOSurface-readback proof.

## Embeddability / library (a qwertty-term goal beyond Ghostty)

- [x] Headless offscreen render + RGBA/PNG readback (`examples/frame-capture`)
- [x] Headless render on **Linux** — no GPU, no window, no CoreText, no Zig (pure cargo):
      `Engine<Software>` (CPU compositor) over the FreeType font stack, run on the Linux CI lane
      (`tests/software_headless.rs`). The betamax headless-Linux artifact — ADR 003 P1/P2
      (PR-1 #135 trait → PR-2 #172 `Software` backend → PR-3 #187 `Engine<B>` → PR-4 #209 un-gate)
- [x] VT / fonts / renderer as plain Rust crates, no global state
- [x] Injectable fonts; deterministic output (betamax reference consumer)
- [x] Embedding guide + one-call render API (`docs/embedding.md`; `Engine::render` →
      `Frame`, `FullSnapshot::capture_live`, `Engine::for_grid`)
- [x] MB4: betamax's offscreen render path (via `qwertty-term-renderer`) is exercised by
      `examples/frame-capture`; betamax's own adoption tracked in the betamax repo
- [x] Injectable clock: deterministic render proven; cursor-blink *phase* injected via
      `FrameOptions.cursor_blink_visible`, and the blink *mode* (DEC 12) now threads through
      `SnapshotCursor.blinking` (#57, T2)
- [x] **crates.io publish — 8 library/bin crates at 0.4.0** (`qwertty-term` + `-vt`/`-font`/
      `-renderer`/`-termio`/`-input`/`-sprite`/`-ffi`; 0.1.0 2026-07-08, 0.2.0 2026-07-13,
      0.3.0 2026-07-14, 0.4.0 2026-07-15 via release-plz + Trusted Publishing, docs.rs built).
      **0.5.0 is queued in an unmerged release-plz PR, not released**
- [x] **`qwertty-term-gtk` is the ninth crate** — reserved at **0.0.0** by a manual publish
      (2026-07-16) and given a trusted publisher matching the other eight, so it releases
      normally from 0.5.0 on. The manual step is unavoidable, not a shortcut: crates.io
      Trusted Publishing can only *update* an existing crate, never create one, so a new
      workspace member must be published once by hand before a trusted publisher can be
      attached. Without it the 0.5.0 release job would have **failed** on this crate. Recipe
      for the next new crate is in `.github/workflows/release-plz.yml`'s header
- [x] MB5 API polish (Display/Error on font errors [already in 0.1.0]; matched `Engine::for_grid`;
      typed `Frame` RGBA readback; one-call `Engine::render`; `Stream::terminal()`;
      `capture_live`) — shipped in #5; docs.rs full-API + quickstart in #51

## Advanced / tooling

- [x] Differential testing vs `libghostty-vt`, resize-interleaved fuzzing, Miri
- [x] vtebench lane — **note the scoreboard predates the #305/#307 print-scan NEON wins**
      (light_cells ~+14%, medium_cells ~+11%, dense_cells ~+9%, redraw ~+24%), so the 6/10
      figure below is a floor; a refresh is the open perf deliverable (`status/perf.md`).
      (T1 perf tuning landed: wins every suite vs Ghostty 1.3.1, and
      win/tie 6/10 vs Ghostty `main` — region scrolls closed from 1.27–1.47× to 1.13–1.20×
      by #204. The `unicode` 0.50× is a whole-app render-pipeline artifact, not an engine
      lead — our wide *engine* is still ~2.6× behind main. See `docs/benchmarks/vtebench-baseline.md`
      + `docs/analysis/stream-throughput-vs-upstream.md`)
- [x] `write_scrollback_file`/`write_screen_file`/`write_selection_file` actions
      (copy/paste/open the dumped path)
- [ ] Inspector / debug overlay
- [ ] `command-palette`, drawing registered glyphs in the native app, animation
      (`resize-overlay` was listed here as `[ ]` a third time — it is done; see Window chrome)
