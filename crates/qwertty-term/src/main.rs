//! `qwertty-term` entry point.
//!
//! Modes:
//!
//! - (default) / `--window`: launch the native AppKit window host. On a machine
//!   with a Metal device this renders the terminal; native tabs (Cmd-T), a menu
//!   bar, and typing all work. See `docs/analysis/renderer-r5.md` for manual
//!   test steps.
//! - `--offscreen-smoke`: run the headless full-stack smoke (engine + PTY +
//!   renderer → IOSurface readback), print the result, and exit `0` on success
//!   (or on a graceful skip when no Metal device is present), non-zero on
//!   failure. No window.
//! - `--tmux-smoke`: run the headless tmux control-mode smoke (ADR 006 slice
//!   5c) — drive a synthetic `tmux -CC` byte stream through a real engine +
//!   `TmuxSession`, assert the native tab/split reconciliation and `%output`
//!   routing, and exit `0`/`1`. No GPU or window, so it runs on any platform.
//!
//! The `QWERTTY_TERM_SMOKE_MS` environment variable, if set to a positive integer
//! in window mode, schedules a clean auto-exit after that many milliseconds —
//! used to smoke-test app startup/teardown without a human closing the window.
//!
//! Debug env vars (window mode):
//! - `QWERTTY_TERM_DUMP_FRAME=<prefix>` — after every Nth present, read the
//!   presented IOSurface back and write it to `<prefix>-NNNN.png`. The decisive
//!   probe for "blank window" bugs: if the PNGs contain glyphs but the window
//!   doesn't, it's a presentation-geometry bug (contentsScale); if the PNGs are
//!   blank too, it's the pump/draw path.
//! - `QWERTTY_TERM_DUMP_EVERY=<n>` — dump cadence (default 30 presents).
//! - `QWERTTY_TERM_ASSERT_PRESENT=1` — with `QWERTTY_TERM_SMOKE_TYPE`, also assert
//!   the *presented* frame has glyph coverage (not just the engine buffer).
//! - `QWERTTY_TERM_SMOKE_TABKEYS=1` — run the tab-navigation keybind smoke: open
//!   3 tabs, drive the built-in tab chords (ctrl+tab, ctrl+shift+tab, cmd+1..9,
//!   cmd+shift+[/]) through the real `performKeyEquivalent:` path, assert the
//!   active-tab index after each, and check the pty-encoding regression, then
//!   exit 0/1.
//! - `QWERTTY_TERM_SMOKE_SPLITS=1` — run the splits smoke: split the pane right
//!   then down (3 panes), assert 3 isolated shells (each marker only in its own
//!   pane), directional focus navigation, divider-driven per-pane resize,
//!   poison-resilience (crash one pane's engine → it alone dies + banners, app +
//!   siblings survive), and close-collapse (middle pane close → 2 panes; close
//!   all → tab closes), then exit 0/1. Pair with `QWERTTY_TERM_ASSERT_PRESENT=1`
//!   to also assert each pane presented real ink in its own rect.
//! - `QWERTTY_TERM_SMOKE_KEYBIND=1` — run the keybind smoke: seed the maintainer's
//!   `shift+enter=text:...` binding, drive Shift+Return + plain Return through the
//!   real key path, and assert shift+enter's `text:` bytes reached the focused
//!   pane's pty while plain enter still submitted (CR), then exit 0/1.
//! - `QWERTTY_TERM_SMOKE_FOCUS=1` — run the per-pane focus-reporting smoke: two
//!   `cat -v` panes with mode 1004 enabled; focus-switch and assert the focus-in
//!   (`CSI I`) / focus-out (`CSI O`) bytes reach the correct per-surface ptys,
//!   then exit 0/1.
//! - `QWERTTY_TERM_SMOKE_SEARCH=1` — run the scrollback-search smoke: fill the
//!   focused pane's scrollback with 3 marker lines, drive Cmd+F (opening the
//!   overlay), set the needle, assert the match counter reads 3, navigate
//!   next/next/prev asserting the viewport offset lands on each match's row, and
//!   assert Escape closes the bar and restores PTY input, then exit 0/1.
//! - `QWERTTY_TERM_SMOKE_SELECTION=1` — run the selection-gestures smoke: feed
//!   deterministic screen content, then drive synthetic mouse NSEvents through
//!   the real window event path asserting double-click selects a word (with
//!   the upstream boundary set), triple-click selects the line, a fresh single
//!   click clears, press-drag-release selects by cell, shift-click extends,
//!   and a drag parked past the top edge autoscrolls the viewport into
//!   scrollback while extending the selection, then exit 0/1.
//! - `QWERTTY_TERM_SMOKE_TITLE=1` — run the tab-title smoke: feed OSC 2 titles
//!   into two tabs' engines and assert each tab's window title (= its native
//!   tab label) tracks its own title live, updates on change, and falls back
//!   to the name of the app when a title is cleared, then
//!   exit 0/1.
//! - `QWERTTY_TERM_SMOKE_TABSTRIP=1` — run the tab strip smoke: click, drag, tear off
//!   and close tabs in the title bar, and check that macOS doesn't show its own.
//!   With `fullscreen` instead of `1` and `QWERTTY_TERM_BACKGROUND=0`, full screen and the
//!   tab overview too;
//! - `QWERTTY_TERM_SMOKE_QUICKTERM=1` — run the quick-terminal smoke: toggle the
//!   dropdown in (assert it becomes visible, its window frame lands at the
//!   configured screen edge, and its shell echoes typed input), toggle it out
//!   (assert hidden), and toggle back in (assert re-shown), then exit 0/1.
//! - `QWERTTY_TERM_SMOKE_BELL=1` — run the bell smoke: feed a BEL into the
//!   focused pane's engine, tick, and assert the tab shows the 🔔 title
//!   indicator (default `bell-features` = attention+title); then refocus the
//!   window and assert the indicator clears, then exit 0/1.
//! - `QWERTTY_TERM_SMOKE_MOUSE=1` — run the mouse-behaviors smoke: assert the
//!   right-click context menu's items for the focused pane (Paste/splits/close,
//!   Copy only with a selection), then invoke Split Right (assert 2 panes) and
//!   Close Pane (assert back to 1), then exit 0/1.
//! - `QWERTTY_TERM_SMOKE_CLIPBOARD=1` — run the clipboard-hardening smoke:
//!   assert paste-protection classifies multiline pastes as unsafe (gated by a
//!   confirmation) while single-line pastes pass, and that typing clears the
//!   selection (`selection-clear-on-typing`), then exit 0/1. Uses `cat` as the
//!   child so pastes echo deterministically.
//! - `QWERTTY_TERM_SMOKE_WINDOWSTATE=1` — run the window-state smoke: with
//!   `window-width`/`window-height` cells configured, assert the first window's
//!   content size matches the requested cell grid (later windows keep the
//!   default), then exit 0/1.
//! - `QWERTTY_TERM_SMOKE_NOTIFY=1` — run the desktop-notification smoke: feed
//!   OSC 9 and OSC 777 to the focused surface and assert each is parsed,
//!   drained, gated, throttled, and delivered to the notification seam, then
//!   exit 0/1.
//! - `QWERTTY_TERM_SMOKE_NOTIFYCMD=1` — run the command-finish smoke: feed
//!   OSC 133 `C`/`D` marks and assert the app times the command and delivers
//!   the exit-status finish notification (`notify-on-command-finish`), then
//!   exit 0/1. Needs a temp config with `notify-on-command-finish = always`.
//! - `QWERTTY_TERM_SMOKE_PROGRESS=1` — run the progress-bar smoke: feed OSC 9;4
//!   set/error/remove reports and assert the app tracks the derived progress-bar
//!   display state (fraction + category), clearing on remove, then exit 0/1.
//! - `QWERTTY_TERM_SMOKE_CONFIRMCLOSE=1` — run the confirm-close smoke: drive the
//!   OSC 133 prompt state and assert `confirm-close-surface` needs confirmation
//!   only when a process is running (or shell integration is absent), and that
//!   the modal answer gates the close, then exit 0/1.
//! - `QWERTTY_TERM_SMOKE_RESIZE=1` — run the resize-overlay smoke: with
//!   `resize-overlay = always` configured, resize the window and assert the
//!   `cols ⨯ rows` HUD shows the new grid and auto-clears after its duration,
//!   then exit 0/1.
//! - `QWERTTY_TERM_SMOKE_IMAGES=1` — run the image smoke: draw two Kitty images,
//!   and assert their size and place in the surface's pixels before and after a
//!   zoom, and that an animation plays, then exit 0/1.
//! - `QWERTTY_TERM_SMOKE_MOUSE2=1` — run the mouse slice-2 smoke: assert a
//!   middle-click primary-pastes the current selection (echoed by `cat`), and
//!   that with `focus-follows-mouse` the hovered pane takes focus, then exit
//!   0/1. Needs a temp config with `focus-follows-mouse = true`.
//! - `QWERTTY_TERM_SMOKE_SAVESTATE=1` — run the window-save-state smoke: with
//!   `window-save-state = never` configured, assert the window is non-restorable
//!   and `NSQuitAlwaysKeepsWindows` was set false, then exit 0/1.
//! - `QWERTTY_TERM_SMOKE_CLEARCOPY=1` — run the selection-clear-on-copy smoke:
//!   with `copy-on-select = true` + `selection-clear-on-copy = true`, assert a
//!   copy-on-select drag keeps the selection but an explicit Copy clears it,
//!   then exit 0/1.
//! - `QWERTTY_TERM_SMOKE_MOUSESHIFT=1` — run the mouse-shift-capture smoke: with
//!   `mouse-shift-capture = always`, assert a shift-drag under mouse reporting
//!   does not select (shift is captured), while a plain drag with reporting off
//!   does, then exit 0/1.
//! - `QWERTTY_TERM_SMOKE_WORDCHARS=1` — run the selection config smoke: with a
//!   config setting `selection-word-chars = " -"` + `click-repeat-interval =
//!   1234`, assert a double-click selects "beta" (hyphen is now a boundary) and
//!   the resolved click interval matches, then exit 0/1.
//! - `QWERTTY_TERM_SMOKE_SESSION=1` — run the window-session smoke: capture a
//!   tab's split tree + per-pane cwd, round-trip the JSON, capture a split as
//!   two leaves, and restore a single-pane session into a fresh tab, then exit
//!   0/1.

fn main() {
    apply_cli_command_override(std::env::args().skip(1));
    let mode = parse_mode(std::env::args().skip(1));

    match mode {
        Mode::OffscreenSmoke => run_offscreen_smoke(),
        Mode::TmuxSmoke => run_tmux_smoke(),
        Mode::Window => run_window(),
        Mode::ImportGhosttyConfig { path } => run_import_ghostty_config(path),
    }
}

/// What to run.
enum Mode {
    Window,
    OffscreenSmoke,
    /// The headless tmux control-mode smoke (ADR 006 slice 5c). No GPU/window.
    TmuxSmoke,
    /// Convert a Ghostty config to qwertty-term TOML on stdout. `path` is the
    /// source file; `None` means the default Ghostty config location.
    ImportGhosttyConfig {
        path: Option<String>,
    },
}

/// `--command <cmdline>` / `--command=<cmdline>`: run `cmdline` (via
/// `/bin/sh -c`) in each pane instead of the default `$SHELL` — e.g.
/// `qwertty-term --command "tmux -CC"`. Threaded through the existing
/// `QWERTTY_TERM_COMMAND` mechanism (see `termio::TabIo::spawn`) by setting that
/// env var early in `main`, before any surface spawns. An explicit
/// `QWERTTY_TERM_COMMAND` already in the environment is left untouched.
fn apply_cli_command_override(args: impl Iterator<Item = String>) {
    if std::env::var_os("QWERTTY_TERM_COMMAND").is_some() {
        return;
    }
    let mut args = args.peekable();
    while let Some(arg) = args.next() {
        let value = arg
            .strip_prefix("--command=")
            .map(str::to_string)
            .or_else(|| (arg == "--command").then(|| args.next()).flatten());
        if let Some(value) = value {
            // Safety: called at the very top of `main`, before any threads or
            // surface spawns, so there is no concurrent env access.
            unsafe { std::env::set_var("QWERTTY_TERM_COMMAND", value) };
            return;
        }
    }
}

/// Parse the CLI args into a mode.
///
/// `+import-ghostty-config [PATH]` runs the converter (the next non-flag arg, if
/// any, is the source file). `--offscreen-smoke` / `--window` select those modes;
/// anything else falls through to the window.
fn parse_mode(args: impl Iterator<Item = String>) -> Mode {
    let mut args = args.peekable();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--offscreen-smoke" => return Mode::OffscreenSmoke,
            "--tmux-smoke" => return Mode::TmuxSmoke,
            "--window" => return Mode::Window,
            "+import-ghostty-config" => {
                // An optional positional source path (skip any trailing flags).
                let path = args.by_ref().find(|a| !a.starts_with('-'));
                return Mode::ImportGhosttyConfig { path };
            }
            _ => {}
        }
    }
    Mode::Window
}

/// Read a Ghostty config (from `path`, or the default location) and print the
/// converted qwertty-term TOML to stdout. Exit `0` on success, `1` on an IO error.
fn run_import_ghostty_config(path: Option<String>) {
    let source = match path {
        Some(p) => std::path::PathBuf::from(p),
        None => match default_ghostty_config_path() {
            Some(p) => p,
            None => {
                eprintln!(
                    "could not resolve the default Ghostty config path; pass one explicitly:\n  \
                     qwertty-term +import-ghostty-config <path>"
                );
                std::process::exit(1);
            }
        },
    };
    match std::fs::read_to_string(&source) {
        Ok(contents) => {
            print!("{}", qwertty_term::import::convert(&contents));
        }
        Err(e) => {
            eprintln!("could not read {}: {e}", source.display());
            std::process::exit(1);
        }
    }
}

/// The default Ghostty config path (`$XDG_CONFIG_HOME`/`~/.config` → `ghostty/config`).
fn default_ghostty_config_path() -> Option<std::path::PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config"))
        })?;
    Some(base.join("ghostty").join("config"))
}

#[cfg(target_os = "macos")]
fn run_offscreen_smoke() {
    match qwertty_term::smoke::run() {
        Ok(true) => {
            println!("OK: offscreen smoke rendered a verified frame");
            std::process::exit(0);
        }
        Ok(false) => {
            // Graceful skip (no Metal device): treat as success for CI.
            std::process::exit(0);
        }
        Err(e) => {
            eprintln!("FAIL: offscreen smoke: {e}");
            std::process::exit(1);
        }
    }
}

/// Run the headless tmux control-mode smoke (ADR 006 slice 5c). No GPU or
/// window needed, so it runs on any platform. Exit `0` on success, `1` on a
/// verified failure.
fn run_tmux_smoke() {
    match qwertty_term::smoke_tmux::run() {
        Ok(()) => {
            println!("OK: tmux control-mode smoke reconciled tabs/splits + routed %output");
            std::process::exit(0);
        }
        Err(e) => {
            eprintln!("FAIL: tmux control-mode smoke: {e}");
            std::process::exit(1);
        }
    }
}

#[cfg(target_os = "macos")]
fn run_window() {
    // SAFETY: this is the start of `main`, before any threads.
    unsafe { qwertty_term::launch::prepare() };
    // The other args are config overrides (highest precedence, and replayed on
    // reload).
    let cli_overrides = qwertty_term::config::cli_overrides(std::env::args().skip(1));
    let mut config = qwertty_term::config::load_with_cli(cli_overrides);
    let smoke_ms = std::env::var("QWERTTY_TERM_SMOKE_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    // Synthetic-input smoke: if set, type this string through the real window
    // keyDown path after launch and assert its round-trip (see app::run).
    // `\n` / `\t` escapes in the env value are unescaped for convenience.
    let smoke_type = std::env::var("QWERTTY_TERM_SMOKE_TYPE")
        .ok()
        .map(|v| v.replace("\\n", "\n").replace("\\t", "\t"))
        .unwrap_or_default();
    // Tab-strip geometry smoke: dump + assert window geometry across the
    // 1-tab→2-tab→1-tab transition, then exit (see app::run).
    let smoke_geometry = std::env::var_os("QWERTTY_TERM_SMOKE_GEOMETRY").is_some();
    // Tab-navigation keybind smoke: open 3 tabs, drive the built-in tab chords,
    // assert the active-tab index after each, then exit (see app::run).
    let smoke_tabkeys = std::env::var_os("QWERTTY_TERM_SMOKE_TABKEYS").is_some();
    // Splits smoke: split into 3 panes, assert isolated shells / directional
    // focus / divider resize / close-collapse, then exit (see app::run).
    let smoke_splits = std::env::var_os("QWERTTY_TERM_SMOKE_SPLITS").is_some();
    // Keybind smoke: seed the maintainer's `text:` binding on shift+enter, drive
    // it (and a plain enter) through the real key path, assert the pty round-trip
    // (see app::run). The binding is injected here so the smoke is self-contained
    // (no user config file needed); it uses a visible marker so the assertion can
    // read it off the screen.
    let smoke_keybind = std::env::var_os("QWERTTY_TERM_SMOKE_KEYBIND").is_some();
    if smoke_keybind {
        // A marker-carrying `text:` value so shift+enter's bytes are observable
        // in the pane; the real maintainer binding (`\x1b\r`) is unit-tested for
        // exact bytes in `keybind.rs`.
        config
            .keybind
            .push("shift+enter=text:zzKBMARKERzz".to_string());
    }
    // Focus-reporting smoke: two panes running `cat -v` with mode 1004 enabled;
    // focus-switch between them and assert the focus-in/out bytes reach the right
    // ptys (see app::run).
    let smoke_focus = std::env::var_os("QWERTTY_TERM_SMOKE_FOCUS").is_some();
    // Search smoke: fill scrollback with markers, Cmd+F, type the needle, assert
    // the counter, navigate, and assert Escape restores PTY input (see app::run).
    let smoke_search = std::env::var_os("QWERTTY_TERM_SMOKE_SEARCH").is_some();
    // Selection smoke: drive synthetic mouse gestures (double/triple click,
    // drag, shift-extend, edge autoscroll) and assert the selection text.
    let smoke_selection = std::env::var_os("QWERTTY_TERM_SMOKE_SELECTION").is_some();
    // Title smoke: feed OSC 2 titles into two tabs and assert per-tab window/
    // tab titles + the ghost-emoji fallback.
    let smoke_title = std::env::var_os("QWERTTY_TERM_SMOKE_TITLE").is_some();
    // Quick-terminal smoke: toggle the dropdown in/out and assert visibility,
    // geometry, and a live shell.
    let smoke_quickterm = std::env::var_os("QWERTTY_TERM_SMOKE_QUICKTERM").is_some();
    // Bell smoke: feed a BEL and assert the tab's 🔔 title indicator appears,
    // then clears on refocus.
    let smoke_bell = std::env::var_os("QWERTTY_TERM_SMOKE_BELL").is_some();
    // Mouse smoke: assert the right-click context menu + split/close actions.
    let smoke_mouse = std::env::var_os("QWERTTY_TERM_SMOKE_MOUSE").is_some();
    // Clipboard smoke: paste-protection + selection-clear-on-typing.
    let smoke_clipboard = std::env::var_os("QWERTTY_TERM_SMOKE_CLIPBOARD").is_some();
    // Window-state smoke: assert the first window honors configured initial
    // geometry (window-width/-height cells + window-position).
    let smoke_windowstate = std::env::var_os("QWERTTY_TERM_SMOKE_WINDOWSTATE").is_some();
    // Notify smoke: assert OSC 9/777 desktop notifications reach the delivery seam.
    let smoke_notify = std::env::var_os("QWERTTY_TERM_SMOKE_NOTIFY").is_some();
    // Command-finish smoke: assert OSC 133 command-finish notifications fire.
    let smoke_notifycmd = std::env::var_os("QWERTTY_TERM_SMOKE_NOTIFYCMD").is_some();
    // Progress smoke: assert OSC 9;4 progress-bar state tracking.
    let smoke_progress = std::env::var_os("QWERTTY_TERM_SMOKE_PROGRESS").is_some();
    // Confirm-close smoke: assert confirm-close-surface gating.
    let smoke_confirmclose = std::env::var_os("QWERTTY_TERM_SMOKE_CONFIRMCLOSE").is_some();
    // Resize smoke: assert the resize-overlay HUD shows + clears.
    let smoke_resize = std::env::var_os("QWERTTY_TERM_SMOKE_RESIZE").is_some();
    // Image smoke: Kitty images and animations reach the screen.
    let smoke_images = std::env::var_os("QWERTTY_TERM_SMOKE_IMAGES").is_some();
    // Mouse-2 smoke: middle-click primary-paste + focus-follows-mouse.
    let smoke_mouse2 = std::env::var_os("QWERTTY_TERM_SMOKE_MOUSE2").is_some();
    // Save-state smoke: assert window-save-state wiring.
    let smoke_savestate = std::env::var_os("QWERTTY_TERM_SMOKE_SAVESTATE").is_some();
    // Session smoke: capture/round-trip/restore the window-session tree.
    let smoke_session = std::env::var_os("QWERTTY_TERM_SMOKE_SESSION").is_some();
    // Word-chars smoke: assert selection-word-chars + click-repeat-interval wiring.
    let smoke_wordchars = std::env::var_os("QWERTTY_TERM_SMOKE_WORDCHARS").is_some();
    // Mouse-shift smoke: assert mouse-shift-capture gating.
    let smoke_mouseshift = std::env::var_os("QWERTTY_TERM_SMOKE_MOUSESHIFT").is_some();
    // Clear-copy smoke: assert selection-clear-on-copy.
    let smoke_clearcopy = std::env::var_os("QWERTTY_TERM_SMOKE_CLEARCOPY").is_some();
    // Window-chrome smoke: assert window-show-tab-bar / window-subtitle /
    // window-new-tab-position wiring.
    let smoke_windowchrome = std::env::var_os("QWERTTY_TERM_SMOKE_WINDOWCHROME").is_some();
    qwertty_term::app::run(
        &config,
        smoke_ms,
        smoke_type,
        smoke_geometry,
        smoke_tabkeys,
        smoke_splits,
        smoke_keybind,
        smoke_focus,
        smoke_search,
        smoke_selection,
        smoke_title,
        smoke_quickterm,
        smoke_bell,
        smoke_mouse,
        smoke_clipboard,
        smoke_windowstate,
        smoke_notify,
        smoke_notifycmd,
        smoke_progress,
        smoke_confirmclose,
        smoke_resize,
        smoke_images,
        smoke_mouse2,
        smoke_savestate,
        smoke_session,
        smoke_wordchars,
        smoke_mouseshift,
        smoke_clearcopy,
        smoke_windowchrome,
    );
}

/// The non-macOS message for both entry points: this binary is the **macOS**
/// (AppKit/Metal) app; the Linux terminal is a separate binary in the
/// `qwertty-term-gtk` crate (GTK4 + OpenGL, ADR 005). Point the user there
/// rather than dead-ending — running `qwertty-term` is the natural first thing
/// to try on Linux.
#[cfg(not(target_os = "macos"))]
fn wrong_platform() -> ! {
    eprintln!("qwertty-term (this binary) is the macOS app — AppKit + Metal.");
    eprintln!();
    eprintln!("On Linux, run the GTK4 app instead:");
    eprintln!("    cargo run -p qwertty-term-gtk");
    eprintln!();
    eprintln!("It needs libgtk-4-dev, libadwaita-1-dev, libepoxy-dev and Mesa/GL.");
    std::process::exit(1);
}

#[cfg(not(target_os = "macos"))]
fn run_offscreen_smoke() {
    wrong_platform();
}

#[cfg(not(target_os = "macos"))]
fn run_window() {
    wrong_platform();
}
