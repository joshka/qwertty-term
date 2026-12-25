//! Terminal engine wrapper over `qwertty-term-vt`.
//!
//! A thin adapter around `qwertty_term_vt`'s [`Stream`] + [`Terminal`], exposing only
//! what the AppKit host needs: feed PTY bytes in, drain reply bytes out, take a
//! windowed render snapshot, read the input-affecting modes / kitty flags for
//! the key encoder, read the OSC 7 working directory (for new-tab inheritance),
//! and resize.
//!
//! This mirrors the reference `crates/spike/src/engine.rs` (read-only spike
//! material) — same call sites into `qwertty-term-vt` — but is an independent copy so
//! the app doesn't path-depend on `qwertty-term-spike` (which pulls in eframe). The
//! subset here is what R5 actually exercises.

use crate::config::{GraphemeWidthMethod, ScrollbackLimits};
use qwertty_term_input::key_encode::Options as EncodeOptions;
use qwertty_term_input::mouse_encode::{MouseEvent, MouseFormat};
use qwertty_term_renderer::sync_output::{self, Hold};
use qwertty_term_vt::clipboard::{
    ClipboardAccess, ClipboardRequest, Content, Location, ReadReply, ReadRequest, WriteReply,
    WriteRequest,
};
use qwertty_term_vt::compress::{CompressionMode, CompressionResult};
use qwertty_term_vt::csi::EraseDisplay;
use qwertty_term_vt::kitty::TerminalGeometry;
use qwertty_term_vt::kitty::command::Delete;
use qwertty_term_vt::kitty::image::{Limits, decode_png};
use qwertty_term_vt::modes::Mode;
use qwertty_term_vt::pagelist::Pin;
use qwertty_term_vt::paste::{PasteContents, PasteRequest, PasteSource};
use qwertty_term_vt::point::{Point, Tag};
use qwertty_term_vt::screen::selection::{Adjustment, Selection};
use qwertty_term_vt::snapshot::{SnapshotRow, SnapshotWindow};
use qwertty_term_vt::stream::{ColorScheme, ResizeWindow, Stream, TerminalHandler};
use qwertty_term_vt::terminal::{
    CellSize, Colors, Options, ScrollViewport, Terminal, TerminalResize,
};
use std::time::{Duration, Instant};

use crate::redraw::Revision;
use crate::search::{PaneSearch, Progress};
use crate::selection::ScreenRange;

/// The terminal engine, backed by `qwertty-term-vt`.
pub struct Engine {
    stream: Stream<TerminalHandler>,
    /// A cell in device pixels, once the host has set it.
    cell_size: Option<CellSize>,
    /// Whether the terminal is light or dark, once the app has said so.
    color_scheme: Option<ColorScheme>,
    /// See [`Engine::revision`].
    revision: u64,
    /// The revision whose scrollback is compressed as far as it can be.
    compressed_revision: Option<u64>,
    /// The search of the search bar.
    search: Option<PaneSearch>,
    /// When the clock for Kitty animations started.
    animation_clock: Instant,
    /// The last OSC 7 value seen, so [`Engine::write`] can tell when it changes.
    reported_pwd: Vec<u8>,
    /// The last local directory reported. A report from another host leaves it alone.
    local_pwd: Option<String>,
}

// SAFETY (M2 chunk E, `docs/analysis/termio-hub.md` §3.3): `qwertty-term-vt`'s
// `Terminal`/`Screen`/`PageList` are not auto-`Send` because the pagelist
// threads raw pointers (`*mut Row`, `*mut Cell`, …) through its bump-allocated
// pages. Those pointers reference ONLY memory transitively owned by the
// `Terminal` itself — there is no thread-local, process-global, or externally
// shared state behind them, and they move atomically with the `Terminal` when
// it moves. The app shares the engine as `Arc<Mutex<Engine>>`: the mutex
// serializes every access (the termio parse thread applies output; the main
// pace tick renders + drains replies), so the engine is only ever touched by
// one thread at a time and never observed mid-mutation across threads. Under
// that exclusive-access discipline moving the engine between threads is sound.
// This assertion is scoped to the app's wrapper, not upstream's `Terminal`.
unsafe impl Send for Engine {}

impl Engine {
    /// Create a new engine with the given grid size.
    pub fn new(cols: usize, rows: usize) -> Self {
        Self::with_colors(cols, rows, Colors::default())
    }

    /// Create a new engine with the given grid size and startup dynamic color
    /// state (256-color palette + default fg/bg/cursor). Used to seed a
    /// theme's colors before the first frame; the running program can still
    /// override any of these at runtime via OSC 4/10/11/12, same as with the
    /// default palette. Mirrors the reference `crates/spike/src/engine.rs`'s
    /// `with_colors`.
    pub fn with_colors(cols: usize, rows: usize, colors: Colors) -> Self {
        let terminal = Terminal::new(Options {
            cols: clamp_dim(cols),
            rows: clamp_dim(rows),
            colors,
            ..Default::default()
        })
        .expect("a clamped size is not zero");
        Self::from_terminal(terminal)
    }

    /// Create a new engine with the given grid size, startup colors, and
    /// scrollback limits. A config reload only affects new surfaces, matching
    /// upstream (`Config.zig:1387`).
    pub fn with_options(
        cols: usize,
        rows: usize,
        colors: Colors,
        scrollback: ScrollbackLimits,
    ) -> Self {
        let terminal = Terminal::new(Options {
            cols: clamp_dim(cols),
            rows: clamp_dim(rows),
            colors,
            max_scrollback_bytes: scrollback.bytes,
            max_scrollback_lines: scrollback.lines,
            ..Options::default()
        })
        .expect("a clamped size is not zero");
        Self::from_terminal(terminal)
    }

    /// Set how to count the columns of a symbol that is made of several characters, also after a
    /// reset. Text that is there already stays as it is, so call this for a new engine.
    pub fn set_grapheme_width(&mut self, method: GraphemeWidthMethod) {
        let clusters = method == GraphemeWidthMethod::Unicode;
        let modes = &mut self.terminal_mut().modes;
        modes.set_default(Mode::GraphemeCluster, clusters);
    }

    fn from_terminal(mut terminal: Terminal) -> Self {
        // Kitty images can be PNG, and can come from a file, a temporary file or shared memory, as
        // in upstream's app (`Termio.zig:295`). The alternate screen copies this from the primary.
        let images = &mut terminal.screen_mut().kitty_images;
        images.png_decoder = Some(decode_png);
        images.image_limits = Limits::all_with_temp_dir(std::env::temp_dir());

        let mut handler = TerminalHandler::new(terminal);
        handler.set_terminfo_name(b"qwertty-term");
        Self {
            stream: Stream::new(handler),
            cell_size: None,
            color_scheme: None,
            revision: 0,
            compressed_revision: None,
            search: None,
            animation_clock: Instant::now(),
            reported_pwd: Vec::new(),
            local_pwd: None,
        }
    }

    fn terminal(&self) -> &Terminal {
        &self.stream.handler.terminal
    }

    /// The terminal, to change it.
    fn terminal_mut(&mut self) -> &mut Terminal {
        self.revision += 1;
        &mut self.stream.handler.terminal
    }

    /// Feed PTY output bytes into the parser/terminal.
    pub fn write(&mut self, bytes: &[u8]) {
        self.revision += 1;
        self.stream.feed(bytes);
        self.update_pwd();
    }

    fn update_pwd(&mut self) {
        let reported = self.terminal().get_pwd().unwrap_or_default();
        if reported == self.reported_pwd {
            return;
        }
        let reported = reported.to_vec();
        if reported.is_empty() {
            self.local_pwd = None;
        } else if let Some(path) = pwd_path_from_osc7(&reported, &local_hostname()) {
            self.local_pwd = Some(path);
        }
        self.reported_pwd = reported;
    }

    /// A number that grows whenever something can have changed what the terminal
    /// looks like, except for running animations.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Compress one more page of the scrollback. Returns whether there was anything left to do.
    ///
    /// This doesn't change [`Engine::revision`], because the text stays the same. Reading a
    /// compressed page restores it.
    pub fn compress_scrollback(&mut self) -> bool {
        if self.compressed_revision == Some(self.revision) {
            return false;
        }
        // `terminal_mut` would count this as a change.
        let terminal = &mut self.stream.handler.terminal;
        if terminal.compress(CompressionMode::Incremental) != CompressionResult::Pending {
            self.compressed_revision = Some(self.revision);
        }
        true
    }

    /// What the next frame looks like.
    pub fn frame_revision(&self) -> Revision {
        Revision {
            changes: self.revision,
            images: self.terminal().screen().kitty_images.generation,
        }
    }

    /// Do everything that is due at `now`, before a frame is drawn: turn off
    /// synchronized output that takes too long, and move animations on. Call it
    /// for every frame, drawn or not, as nothing else wakes the pane. `None` if
    /// the program holds back its output.
    pub fn prepare_frame(&mut self, hold: &mut Hold, now: Instant) -> Option<Revision> {
        // Nothing is captured while the program holds back its output, so its
        // changes are still marked when it's done (`generic.zig:1423`).
        let starts = self.synchronized_output_starts();
        match hold.check(self.synchronized_output(), starts, now) {
            sync_output::Frame::Skip => return None,
            sync_output::Frame::Expired => self.reset_synchronized_output(),
            sync_output::Frame::Draw => {}
        }
        self.animate(now);
        Some(self.frame_revision())
    }

    /// Move running Kitty animations on to the frame that is due.
    fn animate(&mut self, now: Instant) {
        let now_ms = now.duration_since(self.animation_clock).as_millis() as u64;
        let images = &mut self.stream.handler.terminal.screen_mut().kitty_images;
        images.animation_tick(now_ms);
    }

    /// Drain any reply bytes (DSR/DA/CPR/DECRQSS/…) queued in response to fed
    /// bytes, destined for the PTY.
    pub fn take_output(&mut self) -> Vec<u8> {
        self.stream.handler.take_output()
    }

    /// Set what programs may ask of the clipboard, and the most bytes one Kitty clipboard write may
    /// have (`None` is unlimited).
    pub fn set_clipboard_access(&mut self, access: ClipboardAccess, max_bytes: Option<usize>) {
        self.stream.handler.set_clipboard_queue(Some(access));
        // The engine takes `None` for its own default.
        let max_bytes = Some(max_bytes.unwrap_or(usize::MAX));
        self.stream.handler.set_clipboard_write_max_bytes(max_bytes);
    }

    /// The most bytes one Kitty clipboard write may have.
    #[cfg(test)]
    pub fn clipboard_write_max_bytes(&self) -> usize {
        self.stream.handler.clipboard_write_max_bytes()
    }

    /// Take what programs asked of the clipboard since the last call.
    pub fn take_clipboard_requests(&mut self) -> Vec<ClipboardRequest> {
        self.stream.handler.take_clipboard_requests()
    }

    /// Whether an answer would still reach the program that asked.
    pub fn is_clipboard_request_current(&self, request: &ClipboardRequest) -> bool {
        self.stream.handler.is_clipboard_request_current(request)
    }

    /// Answer a clipboard read. The caller has checked that the program may have the contents.
    pub fn answer_clipboard_read(&mut self, request: ReadRequest, reply: ReadReply<'_>) {
        self.stream.handler.answer_clipboard_read(request, reply);
    }

    /// Answer a clipboard write.
    pub fn answer_clipboard_write(&mut self, request: WriteRequest, reply: WriteReply) {
        self.stream.handler.answer_clipboard_write(request, reply);
    }

    /// Whether the program wants to hear of a paste (mode 5522) instead of getting its text.
    pub fn wants_paste_events(&self) -> bool {
        self.terminal().modes.get(Mode::KittyPasteEvents)
    }

    /// Tell the program that the user pastes and which MIME types there are. It gets no data, but
    /// may then read the clipboard once. Returns false if it didn't want to know.
    pub fn paste_event(&mut self, mimes: &[String]) -> bool {
        // As upstream does, stand in empty data, which is no paste at all if the mode is off.
        let contents: Vec<_> = mimes
            .iter()
            .map(|mime| Content {
                mime: mime.as_bytes(),
                data: b"",
            })
            .collect();
        let request = PasteRequest {
            source: PasteSource::Clipboard(Location::Standard),
            contents: PasteContents::Memory(&contents),
            allow_unsafe: true,
        };
        self.stream.handler.paste(request).unwrap_or(false)
    }

    /// The window size that a program has asked for (`CSI 8 t`) since the last call.
    pub fn take_resize_window(&mut self) -> Option<ResizeWindow> {
        self.stream.handler.take_resize_window()
    }

    /// Drain the pending-bell flag: `true` if a BEL was received since the
    /// last drain. The app polls this each pace tick to fire its configured
    /// `bell-features` (see `crate::bell`).
    pub fn take_bell(&mut self) -> bool {
        self.stream.handler.take_bell()
    }

    /// Drain the most recent pending desktop notification `(title, body)` if
    /// one arrived (OSC 9 / OSC 777) since the last drain. The app polls this
    /// each pace tick, gates it on `desktop-notifications`, rate-limits, and
    /// delivers (see `crate::notify`).
    pub fn take_notification(&mut self) -> Option<(String, String)> {
        self.stream.handler.take_notification()
    }

    /// Drain the OSC 133 command boundaries (`C`/`D`) observed since the last
    /// drain, in order. The app pairs each `OutputStart` with the following
    /// `End` to time a command for `notify-on-command-finish`.
    pub fn take_command_boundaries(&mut self) -> Vec<qwertty_term_vt::stream::CommandBoundary> {
        self.stream.handler.take_command_boundaries()
    }

    /// Drain the tmux control-mode notifications decoded on the DCS `1000p`
    /// seam (`\eP1000p … \e\\`) since the last drain, in order. Empty unless the
    /// pane is running `tmux -CC`. The app feeds these to a per-surface
    /// [`TmuxSession`](crate::tmux_session::TmuxSession) which drives the native
    /// tab/split reconciliation and writes tmux commands back to this pane's pty
    /// (ADR 006 slice 5c). Mirrors the other `take_*` event drains.
    pub fn take_tmux_notifications(&mut self) -> Vec<qwertty_term_vt::tmux::Notification> {
        self.stream.handler.take_tmux_notifications()
    }

    /// Whether grid painting is currently suppressed (diagnostic/test).
    pub fn tmux_suppress_print(&self) -> bool {
        self.stream.handler.suppress_print()
    }

    /// Drop ground-state printing into this engine's grid while a `tmux -CC`
    /// control session is live on this surface (ADR 006 gap 5 — exit-flash).
    /// The control-mode `tmux%` prompt and stray `%…` lines arrive outside the
    /// DCS wrapper and would paint the (hidden) control surface's grid, flashing
    /// into view on restore. Control sequences, DCS/tmux interception, and
    /// replies are unaffected. Set `true` on the control-mode `Enter`, `false`
    /// on `%exit`.
    pub fn set_tmux_suppress_print(&mut self, suppress: bool) {
        self.stream.handler.set_suppress_print(suppress);
    }

    /// Drain the most recent OSC 9;4 ConEmu progress report, if one arrived
    /// since the last drain. The app renders it as an in-surface progress bar
    /// (gated by `progress-style`; see `crate::progress`).
    pub fn take_progress_report(&mut self) -> Option<qwertty_term_vt::osc::ProgressReport> {
        self.stream.handler.take_progress_report()
    }

    /// Whether the cursor is currently at a shell prompt (OSC 133 semantic
    /// state): `false` on the alternate screen or mid-command-output, `true` at
    /// a prompt/input. With no shell integration the cursor stays in the
    /// `output` state, so this returns `false` (i.e. "a process may be
    /// running"). Drives `confirm-close-surface`.
    pub fn cursor_is_at_prompt(&self) -> bool {
        self.terminal().cursor_is_at_prompt()
    }

    /// Resize the grid.
    pub fn resize(&mut self, cols: usize, rows: usize) {
        self.revision += 1;
        let result = self.stream.handler.resize(TerminalResize {
            cols: clamp_dim(cols),
            rows: clamp_dim(rows),
            cell_size_px: self.cell_size,
        });
        // The terminal then keeps its old size, and works on.
        if let Err(err) = result {
            eprintln!("cannot resize the terminal to {cols}x{rows}: {err}");
        }
    }

    /// Set the size of a cell in device pixels. Until this is set, the terminal draws no Kitty
    /// images and doesn't answer the size queries (`CSI 14 t`, `16 t`, `18 t`). Call it at startup
    /// and whenever the font changes.
    pub fn set_cell_size(&mut self, width: u32, height: u32) {
        self.cell_size = Some(CellSize { width, height });
        self.stream.handler.set_cell_size(width, height);
        let terminal = self.terminal_mut();
        terminal.width_px = u32::from(terminal.cols()).saturating_mul(width);
        terminal.height_px = u32::from(terminal.rows()).saturating_mul(height);
    }

    /// Replace the terminal's colors (256-palette + default fg/bg/cursor) live —
    /// used by `config-reload` to apply a new `theme` without recreating the
    /// engine — and mark the whole active screen dirty so the next render
    /// repaints every cell with the new palette (a palette swap changes no cell
    /// contents, so it wouldn't otherwise re-dirty anything). Any OSC-set dynamic
    /// colors are replaced by the config's, matching a config re-derive.
    pub fn set_colors(&mut self, colors: Colors) {
        let terminal = self.terminal_mut();
        terminal.colors = colors;
        terminal.screen_mut().mark_all_dirty();
    }

    /// Enable or disable answering the window-title report query (`CSI 21 t`),
    /// disabled by default. Apply the config at startup and on reload.
    pub fn set_title_reporting(&mut self, enabled: bool) {
        self.stream.handler.set_title_reporting(enabled);
    }

    /// Set the ENQ (`0x05`) answerback string (`enquiry-response` config).
    /// Empty (the default) makes ENQ produce no reply. Applied on startup and
    /// on reload.
    pub fn set_enquiry_response(&mut self, response: &[u8]) {
        self.stream.handler.set_enquiry_response(response);
    }

    /// Set the OSC 4/10/11 color-query reply format (`osc-color-report-format`
    /// config). Applied on startup and on reload.
    pub fn set_osc_color_report_format(
        &mut self,
        format: qwertty_term_vt::stream::OscColorReportFormat,
    ) {
        self.stream.handler.set_osc_color_report_format(format);
    }

    /// Set whether the terminal is light or dark, which programs can ask for with `CSI ? 996 n`.
    /// Until this is set, they get no answer.
    pub fn set_color_scheme(&mut self, scheme: ColorScheme) {
        self.color_scheme = Some(scheme);
        self.stream.handler.set_color_scheme(scheme);
    }

    /// What to send to the program after the colors have changed, if it has asked to be told
    /// (mode 2031). Nothing while `tmux -CC` runs, even if the mode was on before: tmux would take
    /// the report for part of a command.
    pub fn color_scheme_report(&self) -> Option<&'static [u8]> {
        if !self.mode(Mode::ReportColorScheme) || self.tmux_suppress_print() {
            return None;
        }
        Some(match self.color_scheme? {
            ColorScheme::Dark => b"\x1b[?997;1n",
            ColorScheme::Light => b"\x1b[?997;2n",
        })
    }

    /// Set the per-screen image-storage byte limit (`image-storage-limit`
    /// config; `0` disables image protocols). Applied on startup and on reload.
    pub fn set_kitty_graphics_size_limit(&mut self, limit: usize) {
        self.terminal_mut().set_kitty_graphics_size_limit(limit);
    }

    /// Whether the running program has enabled KAM (ANSI mode 2,
    /// `disable_keyboard`). Combined with the `vt-kam-allowed` config, the app
    /// suppresses keyboard input to the pty while both hold (upstream
    /// `Surface.zig:2699`).
    pub fn keyboard_disabled(&self) -> bool {
        self.mode(Mode::DisableKeyboard)
    }

    /// Whether synchronized output (mode 2026) is currently active. When set,
    /// a program has asked the terminal to buffer rendering until it clears the
    /// mode. [`qwertty_term_renderer::sync_output`] limits how long that can take.
    pub fn synchronized_output(&self) -> bool {
        self.mode(Mode::SynchronizedOutput)
    }

    /// How many times the program has turned on synchronized output.
    pub fn synchronized_output_starts(&self) -> u64 {
        self.stream.handler.synchronized_output_starts()
    }

    /// Turn off synchronized output (mode 2026), so that a program that crashed
    /// or hangs can't freeze its pane.
    pub fn reset_synchronized_output(&mut self) {
        self.terminal_mut()
            .modes
            .set(Mode::SynchronizedOutput, false);
    }

    pub fn cols(&self) -> usize {
        self.terminal().cols() as usize
    }

    pub fn rows(&self) -> usize {
        self.terminal().rows() as usize
    }

    /// The current window title (OSC 0/2), if set and valid UTF-8.
    pub fn title(&self) -> Option<String> {
        let title = self.terminal().get_title()?;
        std::str::from_utf8(title).ok().map(str::to_owned)
    }

    /// A cheap, windowed snapshot containing only the rows needed to render the
    /// viewport `scrollback_offset` rows up from the bottom (0 = live active
    /// area). Read-only: reports every row dirty and leaves the terminal's
    /// dirty state untouched. Use [`Engine::snapshot_window_tracking`] on the
    /// per-frame render path so incremental redraw can skip clean rows.
    pub fn snapshot_window(&self, scrollback_offset: usize) -> SnapshotWindow {
        self.terminal().snapshot_window(scrollback_offset)
    }

    /// The per-frame render capture: like [`Engine::snapshot_window`] but reads
    /// and *clears* the terminal's per-row / global dirty state so the renderer
    /// rebuilds only the rows (or the whole frame, on a global change) that
    /// actually changed since the last frame. This is the incremental-redraw
    /// path; call it once per frame drawn.
    ///
    /// It also moves running Kitty animations on to the frame that is due, as upstream does when
    /// it updates a frame (`renderer/generic.zig`, `aee7bf347`).
    pub fn snapshot_window_tracking(&mut self, scrollback_offset: usize) -> SnapshotWindow {
        self.animate(Instant::now());
        self.stream
            .handler
            .terminal
            .snapshot_window_tracking(scrollback_offset)
    }

    /// A plain-text dump of the visible screen (used by smoke modes).
    pub fn screen_dump(&self) -> String {
        self.terminal().plain_string()
    }

    /// A plain-text dump of the **full scrollback + active screen** (soft-wrap
    /// boundaries kept as newlines). Backs the `write_scrollback_file` keybind.
    /// The visible screen as plain text (no styling). Diagnostic/test helper —
    /// used by the tmux lifecycle smoke to report what a pane actually shows.
    pub fn plain_string(&self) -> String {
        self.terminal().plain_string()
    }

    pub fn scrollback_string(&self) -> String {
        self.terminal()
            .screen()
            .dump_string(qwertty_term_vt::point::Tag::Screen, false)
    }

    // -- selection -------------------------------------------------------

    /// Resolve a `(col, row)` cell coordinate in the currently-rendered
    /// viewport (row 0 = top of the visible window this frame rendered) to a
    /// [`Pin`], or `None` if it's out of the grid. The app currently always
    /// renders `snapshot_window(0)` (no scrollback UI wired yet — see
    /// `docs/analysis/renderer-r5.md`'s deferrals), so "viewport" and
    /// "currently visible" coincide; this is the seam a future scrollback
    /// offset would thread through.
    pub fn pin_at(&self, col: usize, row: usize) -> Option<Pin> {
        if col >= self.cols() || row >= self.rows() {
            return None;
        }
        let point = Point::viewport(col as qwertty_term_vt::page::size::CellCountInt, row as u32);
        self.terminal().screen().pages().pin(point)
    }

    /// Set (replace) the engine's selection. `Screen::select` tracks it from
    /// here on, so it follows the text.
    pub fn select(&mut self, start: Pin, end: Pin, rectangle: bool) {
        let sel = Selection::init(start, end, rectangle);
        self.terminal_mut().screen_mut().select(Some(sel));
    }

    /// Clear the current selection, if any.
    pub fn clear_selection(&mut self) {
        self.terminal_mut().screen_mut().clear_selection();
    }

    /// The current selection's pins (start, end, rectangle), if any is set.
    /// Used by the render path to compute which cells to tint.
    pub fn selection(&self) -> Option<(Pin, Pin, bool)> {
        let sel = self.terminal().screen().selection()?;
        Some((sel.start(), sel.end(), sel.rectangle))
    }

    /// Resolve a pair of pins (as returned by [`Engine::selection`]) to an
    /// ordered [`ScreenRange`] in absolute screen coordinates, the pin-free
    /// geometry the per-frame tint pass consumes. `None` only if a pin
    /// somehow doesn't resolve to a screen point (shouldn't happen for a live
    /// selection's own pins).
    pub fn screen_range(
        &self,
        start: Pin,
        end: Pin,
        rectangle: bool,
    ) -> Option<crate::selection::ScreenRange> {
        let sel = Selection::init(start, end, rectangle);
        let pages = self.terminal().screen().pages();
        let tl = pages
            .point_from_pin(qwertty_term_vt::point::Tag::Screen, sel.top_left(pages))?
            .coord();
        let br = pages
            .point_from_pin(qwertty_term_vt::point::Tag::Screen, sel.bottom_right(pages))?
            .coord();
        Some(crate::selection::ScreenRange {
            top_left: (tl.x as usize, tl.y as usize),
            bottom_right: (br.x as usize, br.y as usize),
            rectangle,
        })
    }

    /// The current selection's text (trimmed trailing whitespace per row), or
    /// `None` if there is no selection. This may reach above the currently
    /// rendered window into scrollback; `Screen::selection_string` walks the
    /// pagelist directly rather than needing a full `Snapshot`. Always trims
    /// (the default copy path); use [`Engine::selection_string_opt`] to control
    /// trimming per `clipboard-trim-trailing-spaces`.
    pub fn selection_string(&self) -> Option<String> {
        self.selection_string_opt(true)
    }

    /// Like [`Engine::selection_string`] but with explicit trailing-whitespace
    /// trimming (`trim`), so the copy path can honor
    /// `clipboard-trim-trailing-spaces`.
    pub fn selection_string_opt(&self, trim: bool) -> Option<String> {
        let sel = self.terminal().screen().selection()?;
        Some(self.terminal().screen().selection_string(&sel, trim))
    }

    // -- shortcuts ---------------------------------------------------------

    /// Clear the screen and its history, or return `None` on the alternate screen, where the
    /// program would lose track of the cursor. At a shell prompt this returns `true`: the shell
    /// must be sent a form feed to draw its prompt again. Port of `clearScreen`
    /// (`termio/Termio.zig:604`).
    pub fn clear_screen(&mut self) -> Option<bool> {
        if self.alt_screen_active() {
            return None;
        }
        self.clear_selection();
        let terminal = self.terminal_mut();
        if terminal.cursor_is_at_prompt() {
            // A complete erase can move the screen into the history, so the history goes last.
            terminal.erase_display(EraseDisplay::Complete, false);
            terminal.erase_display(EraseDisplay::Scrollback, false);
            return Some(true);
        }

        terminal.erase_display(EraseDisplay::Scrollback, false);
        let geometry = TerminalGeometry::new(
            terminal.cols(),
            terminal.rows(),
            terminal.width_px,
            terminal.height_px,
        );
        let screen = terminal.screen_mut();
        if screen.cursor().y > 0 {
            screen.erase_active(screen.cursor().y - 1);
        }
        screen.delete_images(&geometry, Delete::All(true));
        Some(false)
    }

    /// Reset the terminal, as `ESC c` does.
    pub fn reset(&mut self) {
        self.terminal_mut().full_reset();
    }

    /// Select everything but the blank space around it. Returns whether there is anything.
    pub fn select_all(&mut self) -> bool {
        let screen = self.terminal_mut().screen_mut();
        let Some(all) = screen.select_all() else {
            return false;
        };
        screen.select(Some(all));
        true
    }

    /// Move the end of the selection, and return the row in the screen and its history that the
    /// end is on now. `None` if nothing is selected.
    pub fn adjust_selection(&mut self, adjustment: Adjustment) -> Option<usize> {
        let screen = self.terminal_mut().screen_mut();
        let mut selection = screen.selection()?;
        selection.adjust(screen.pages(), adjustment);
        let end = selection.end();
        screen.select(Some(selection));
        let end = screen.pages().point_from_pin(Tag::Screen, end)?;
        Some(end.coord().y as usize)
    }

    /// The scrollback offset that shows the prompt `delta` prompts below the top of the view, or
    /// above it if `delta` is negative. Without such a prompt the offset stays the same.
    pub fn prompt_offset(&mut self, scrollback_offset: usize, delta: isize) -> usize {
        let len = self.scrollback_len();
        let top = len.saturating_sub(scrollback_offset);
        // The app keeps the offset itself, so the terminal's own view is only borrowed for this.
        let terminal = self.terminal_mut();
        terminal.scroll_viewport(ScrollViewport::Row(top));
        terminal.scroll_viewport(ScrollViewport::DeltaPrompt(delta));
        let pages = terminal.screen().pages();
        let row = pages
            .point_from_pin(Tag::Screen, pages.get_top_left(Tag::Viewport))
            .map_or(top, |point| point.coord().y as usize);
        terminal.scroll_viewport(ScrollViewport::Bottom);
        len.saturating_sub(row)
    }

    // -- selection gestures (absolute-screen space) ------------------------
    //
    // The selection-gesture state machine (`crate::gesture`, port of upstream
    // `SelectionGesture.zig`) works in *absolute screen* coordinates — the
    // `Tag::Screen` space covering scrollback + active area, the same space
    // [`Engine::screen_range`] and the tint pass use. These accessors are the
    // engine boundary: they resolve screen points to pins, call the ported
    // `Screen` selection primitives, and hand back pin-free geometry.

    /// Map a cell coordinate in the *rendered window* (`row` 0 = the top row
    /// the frame at `scrollback_offset` shows) to an absolute screen
    /// coordinate. Uses the same windowing math as `snapshot_window`: the
    /// window is exactly `rows` rows ending `offset` rows up from the bottom
    /// (offset clamped to history), top-padded with blank rows when less than
    /// a full grid has been written. `None` for cells outside the grid or on
    /// a blank pad row (nothing is written there to select).
    ///
    /// This is the mapping [`Engine::pin_at`] lacks: `pin_at` resolves
    /// against the pagelist's own viewport (pinned to the active area — the
    /// app never scrolls it), so it is only correct at offset 0.
    pub fn window_to_screen_point(
        &self,
        col: usize,
        row: usize,
        scrollback_offset: usize,
    ) -> Option<(usize, usize)> {
        let (cols, rows) = (self.cols(), self.rows());
        if col >= cols || row >= rows {
            return None;
        }
        let total = self.terminal().screen().pages().total_rows();
        let scrollback_len = total.saturating_sub(rows);
        let offset = scrollback_offset.min(scrollback_len);
        // `offset <= scrollback_len <= total`, so this cannot underflow.
        let window_len = rows.min(total - offset);
        let pad = rows - window_len;
        if row < pad {
            return None;
        }
        let window_top = total.saturating_sub(offset + rows);
        Some((col, window_top + (row - pad)))
    }

    /// Every row of the wrapped line at a cell of the window that is `scrollback_offset` rows up,
    /// and the index of the cell's row among them. Unlike the window, it also has the rows that
    /// are scrolled out of view, so a URL in it is whole.
    pub fn line_at(
        &self,
        col: usize,
        row: usize,
        scrollback_offset: usize,
    ) -> Option<(Vec<SnapshotRow>, usize)> {
        /// Far longer than any real URL. A line itself has no maximum length.
        const MAX_CELLS: usize = 64 * 1024;
        let (_, y) = self.window_to_screen_point(col, row, scrollback_offset)?;
        let max_rows = MAX_CELLS.div_ceil(self.cols().max(1));
        self.terminal().screen().snapshot_line(y, max_rows)
    }

    /// Resolve an absolute screen coordinate to a [`Pin`], or `None` if it
    /// lies beyond the written screen space.
    pub fn pin_at_screen(&self, x: usize, y: usize) -> Option<Pin> {
        let point = Point::screen(x as qwertty_term_vt::page::size::CellCountInt, y as u32);
        self.terminal().screen().pages().pin(point)
    }

    /// Whether an absolute screen coordinate resolves to a written cell
    /// location (used by the gesture's threshold math for pin-wrap bounds).
    pub fn screen_cell_exists(&self, x: usize, y: usize) -> bool {
        self.pin_at_screen(x, y).is_some()
    }

    /// Set the selection from a pair of absolute screen points in anchor →
    /// active order. Returns `false` (selection untouched) if either point
    /// doesn't resolve to a written cell.
    pub fn select_screen_points(
        &mut self,
        a: (usize, usize),
        b: (usize, usize),
        rectangle: bool,
    ) -> bool {
        let (Some(start), Some(end)) = (self.pin_at_screen(a.0, a.1), self.pin_at_screen(b.0, b.1))
        else {
            return false;
        };
        self.select(start, end, rectangle);
        true
    }

    /// A selection's `(start, end)` endpoints as absolute screen points, in
    /// the selection's own start→end order (callers that need top-left /
    /// bottom-right ordering use [`Engine::screen_range`] instead).
    fn selection_endpoints(&self, sel: &Selection) -> Option<((usize, usize), (usize, usize))> {
        let pages = self.terminal().screen().pages();
        let s = pages
            .point_from_pin(qwertty_term_vt::point::Tag::Screen, sel.start())?
            .coord();
        let e = pages
            .point_from_pin(qwertty_term_vt::point::Tag::Screen, sel.end())?
            .coord();
        Some(((s.x as usize, s.y as usize), (e.x as usize, e.y as usize)))
    }

    /// The word under the screen point (upstream `selectWord` semantics: a
    /// run of exclusively-boundary or exclusively-non-boundary cells, across
    /// soft-wraps), as `(start, end)` screen points. `None` on an unwritten
    /// cell.
    pub fn select_word_bounds(
        &self,
        x: usize,
        y: usize,
        boundary_codepoints: &[u32],
    ) -> Option<((usize, usize), (usize, usize))> {
        let pin = self.pin_at_screen(x, y)?;
        let sel = self
            .terminal()
            .screen()
            .select_word(pin, boundary_codepoints)?;
        self.selection_endpoints(&sel)
    }

    /// The soft-wrapped line under the screen point (upstream `selectLine`
    /// semantics, semantic-prompt boundaries respected), as `(start, end)`
    /// screen points. `trim_whitespace` selects the default whitespace-trim
    /// behavior; `false` keeps blank ends (the triple-click-drag fallback for
    /// an all-blank line, upstream `dragSelectionLine`'s `.whitespace = null`
    /// retry).
    pub fn select_line_bounds(
        &self,
        x: usize,
        y: usize,
        trim_whitespace: bool,
    ) -> Option<((usize, usize), (usize, usize))> {
        use qwertty_term_vt::screen::SelectLine;
        let pin = self.pin_at_screen(x, y)?;
        let opts = if trim_whitespace {
            SelectLine::new(pin)
        } else {
            SelectLine {
                pin,
                whitespace: None,
                semantic_prompt_boundary: true,
            }
        };
        let sel = self.terminal().screen().select_line(opts)?;
        self.selection_endpoints(&sel)
    }

    /// The shell-integration command output under the screen point (upstream
    /// `selectOutput`), as `(start, end)` screen points. `None` if the point
    /// is not on output.
    pub fn select_output_bounds(
        &self,
        x: usize,
        y: usize,
    ) -> Option<((usize, usize), (usize, usize))> {
        let pin = self.pin_at_screen(x, y)?;
        let sel = self.terminal().screen().select_output(pin)?;
        self.selection_endpoints(&sel)
    }

    /// The nearest word to `from` walking toward `to` (inclusive), as
    /// `(start, end)` screen points — upstream `selectWordBetween`, the
    /// word-granular drag primitive.
    pub fn select_word_between_bounds(
        &self,
        from: (usize, usize),
        to: (usize, usize),
        boundary_codepoints: &[u32],
    ) -> Option<((usize, usize), (usize, usize))> {
        let start = self.pin_at_screen(from.0, from.1)?;
        let end = self.pin_at_screen(to.0, to.1)?;
        let sel = self
            .terminal()
            .screen()
            .select_word_between(start, end, boundary_codepoints)?;
        self.selection_endpoints(&sel)
    }

    // -- search ----------------------------------------------------------

    /// Search the scrollback and the screen for `needle`, ignoring ASCII case. This replaces the
    /// last search, and an empty needle ends it. [`Engine::search_step`] does the work.
    pub fn search_start(&mut self, needle: &[u8]) {
        // None of the search methods count as a change, because the text stays the same.
        self.search = (!needle.is_empty()).then(|| PaneSearch::new(needle));
    }

    /// Search on for up to `limit`, and look at what changed since the last step. This costs next
    /// to nothing if there is nothing to do.
    pub fn search_step(&mut self, limit: Duration) -> Progress {
        let terminal = &mut self.stream.handler.terminal;
        match &mut self.search {
            Some(search) => search.step(terminal, self.revision, limit),
            None => Progress::default(),
        }
    }

    /// Go to the next match below the current one, or above it. See [`PaneSearch::select`].
    pub fn search_select(&mut self, forward: bool) -> Option<ScreenRange> {
        let terminal = &mut self.stream.handler.terminal;
        let search = self.search.as_mut()?;
        search.select(terminal, self.revision, forward)
    }

    /// The matches in a part of the screen, and which one of them is the current one. See
    /// [`PaneSearch::visible`].
    pub fn search_visible(&mut self, top: usize, rows: usize) -> (Vec<ScreenRange>, Option<usize>) {
        let terminal = &mut self.stream.handler.terminal;
        match &mut self.search {
            Some(search) => search.visible(terminal, self.revision, top, rows),
            None => (Vec::new(), None),
        }
    }

    /// The working directory that the shell last reported for this machine (OSC 7), if any. Used to
    /// start a new tab, split or restored session in the same directory.
    pub fn pwd(&self) -> Option<String> {
        self.local_pwd.clone()
    }

    // -- input-affecting modes ------------------------------------------------

    pub fn bracketed_paste(&self) -> bool {
        self.mode(Mode::BracketedPaste)
    }

    pub fn focus_reporting(&self) -> bool {
        self.mode(Mode::FocusEvent)
    }

    /// How the program wants keys encoded right now. `macos_option_as_alt` is left at its
    /// default here; the input path overlays the user's config value.
    pub fn key_encode_options(&self) -> EncodeOptions {
        self.terminal().key_encode_options()
    }

    /// The program's runtime XTSHIFTESCAPE shift-capture request
    /// (`Null` unless it set `CSI > Ps s`). Combined with the
    /// `mouse-shift-capture` config to decide whether shift overrides mouse
    /// reporting for selection.
    pub fn mouse_shift_capture(&self) -> qwertty_term_vt::terminal::MouseShiftCapture {
        self.stream.handler.terminal.flags.mouse_shift_capture
    }

    /// The terminal's requested mouse reporting mode (`None` if off).
    pub fn mouse_event(&self) -> MouseEvent {
        self.terminal().flags.mouse_event
    }

    /// Whether the program gets mouse events.
    pub fn mouse_reporting(&self) -> bool {
        self.mouse_event() != MouseEvent::None
    }

    /// The terminal's requested mouse report format.
    pub fn mouse_format(&self) -> MouseFormat {
        self.terminal().flags.mouse_format
    }

    /// Whether the alternate screen is currently active (a full-screen program
    /// like vim/htop is running). Drives the wheel-scroll alternate-scroll
    /// path. Mirrors upstream `terminal.screens.active_key == .alternate`.
    pub fn alt_screen_active(&self) -> bool {
        self.terminal().screens.active_key() == qwertty_term_vt::terminal::ScreenKey::Alternate
    }

    /// Whether mode 1007 (`mouse_alternate_scroll`) is set. Combined with
    /// [`Engine::alt_screen_active`] and mouse reporting being off, this turns
    /// wheel events into cursor-key presses. Default is `true` (upstream's
    /// mode-table default).
    pub fn mouse_alternate_scroll(&self) -> bool {
        self.mode(Mode::MouseAlternateScroll)
    }

    /// The total number of scrollback rows above the active area (history the
    /// viewport can be scrolled up into). Used to clamp a wheel-driven
    /// scrollback offset at the top of history.
    pub fn scrollback_len(&self) -> usize {
        let total = self.terminal().screen().pages().total_rows();
        total.saturating_sub(self.rows())
    }

    fn mode(&self, mode: Mode) -> bool {
        self.terminal().modes.get(mode)
    }
}

/// The local path in an OSC 7 value, or `None` if it isn't one or names a host other than
/// `local_host`. Any program can send OSC 7, including one at the other end of an ssh session.
///
/// Like upstream's `reportPwd` (`termio/stream_handler.zig:1551`), this takes `file://`, with
/// percent-escapes, and `kitty-shell-cwd://`, with the path as it is. It also takes `file:///path`
/// and a bare absolute path, which upstream refuses.
pub fn pwd_path_from_osc7(value: &[u8], local_host: &[u8]) -> Option<String> {
    if value.starts_with(b"/") {
        return String::from_utf8(value.to_vec()).ok();
    }
    let (rest, encoded) = if let Some(rest) = value.strip_prefix(b"kitty-shell-cwd://") {
        (rest, false)
    } else {
        (value.strip_prefix(b"file://")?, true)
    };
    let (host, path) = rest.split_at(rest.iter().position(|&b| b == b'/')?);
    let host = percent_decode(host);
    if !(host.is_empty() || host == b"localhost" || host == local_host) {
        return None;
    }
    let path = if encoded {
        // A query or fragment isn't part of the path.
        let end = path.iter().position(|b| matches!(b, b'?' | b'#'));
        percent_decode(&path[..end.unwrap_or(path.len())])
    } else {
        path.to_vec()
    };
    String::from_utf8(path).ok()
}

/// Decode `%XX` escapes. Anything that isn't a valid escape stays as it is.
fn percent_decode(bytes: &[u8]) -> Vec<u8> {
    let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if let [b'%', hi, lo, ..] = bytes[i..]
            && let (Some(hi), Some(lo)) = (hex(hi), hex(lo))
        {
            out.push(hi << 4 | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

/// This machine's name, as `gethostname` returns it. Shells put the same name in OSC 7.
fn local_hostname() -> Vec<u8> {
    #[cfg(unix)]
    return rustix::system::uname().nodename().to_bytes().to_vec();
    #[cfg(not(unix))]
    Vec::new()
}

/// Clamp a requested dimension into the engine's supported `u16` range (at least
/// one cell; the engine panics on a zero dimension).
fn clamp_dim(value: usize) -> u16 {
    value.clamp(1, u16::MAX as usize) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_and_dumps_text() {
        let mut engine = Engine::new(20, 3);
        engine.write(b"hello");
        assert!(engine.screen_dump().contains("hello"));
    }

    /// An 80x24 terminal that got this many lines, with 10 MB of scrollback.
    fn history(lines: usize) -> Engine {
        limited_history(lines, 10_000_000)
    }

    fn limited_history(lines: usize, bytes: usize) -> Engine {
        let limits = ScrollbackLimits {
            bytes: Some(bytes),
            lines: None,
        };
        let mut engine = Engine::with_options(80, 24, Colors::default(), limits);
        for i in 0..lines {
            engine.write(format!("line {i}\r\n").as_bytes());
        }
        engine
    }

    #[test]
    fn compressing_the_scrollback_does_not_count_as_a_change() {
        let mut engine = history(5000);
        engine.snapshot_window_tracking(0);
        let resident = |engine: &Engine| {
            let pages = engine.terminal().screen().pages();
            pages.memory_usage().resident_bytes
        };
        let (before, revision) = (resident(&engine), engine.frame_revision());

        let mut steps = 0;
        while engine.compress_scrollback() {
            steps += 1;
            assert!(steps < 1000, "it never ends");
        }
        assert_eq!(engine.frame_revision(), revision);
        let window = engine.snapshot_window_tracking(0);
        assert!(!window.row_dirty.contains(&true));
        if !qwertty_term_vt::compress::can_reclaim() {
            return;
        }
        assert!(steps > 2, "one page at a time");
        let after = resident(&engine);
        assert!(after < before / 2, "{before} bytes, then {after}");

        // Reading restores the text, and is no change either.
        assert!(engine.scrollback_string().starts_with("line 0\nline 1\n"));
        assert_eq!(engine.frame_revision(), revision);
        assert!(!engine.compress_scrollback());

        // Output starts it again.
        engine.write(b"x");
        assert!(engine.compress_scrollback());
    }

    #[test]
    fn drains_dsr_reply() {
        let mut engine = Engine::new(80, 24);
        engine.write(b"\x1b[6n");
        assert_eq!(engine.take_output(), b"\x1b[1;1R");
    }

    /// Programs can leave one mouse mode on while they use another. The last one they set or reset
    /// decides, as in Ghostty, not the one that reports the most.
    #[test]
    fn the_last_mouse_mode_decides() {
        for (input, event) in [
            (&b"\x1b[?1003h\x1b[?1000h"[..], MouseEvent::Normal),
            (b"\x1b[?1003h\x1b[?1000h\x1b[?1000l", MouseEvent::None),
        ] {
            let mut engine = Engine::new(80, 24);
            engine.write(input);
            assert_eq!(engine.mouse_event(), event);
        }
    }

    #[test]
    fn programs_can_ask_for_the_color_scheme_and_follow_it() {
        let mut engine = Engine::new(80, 24);
        engine.write(b"\x1b[?996n");
        assert_eq!(engine.take_output(), b"");

        engine.set_color_scheme(ColorScheme::Dark);
        engine.write(b"\x1b[?996n");
        assert_eq!(engine.take_output(), b"\x1b[?997;1n");
        assert_eq!(engine.color_scheme_report(), None);

        engine.write(b"\x1b[?2031h");
        engine.set_color_scheme(ColorScheme::Light);
        assert_eq!(engine.color_scheme_report(), Some(&b"\x1b[?997;2n"[..]));

        // The app sets this for as long as a surface has a tmux session.
        engine.set_tmux_suppress_print(true);
        assert_eq!(engine.color_scheme_report(), None);
        engine.set_tmux_suppress_print(false);
        assert!(engine.color_scheme_report().is_some());

        engine.write(b"\x1b[?2031l");
        assert_eq!(engine.color_scheme_report(), None);
    }

    #[test]
    fn grapheme_width_decides_the_columns_of_a_joined_emoji() {
        let columns = |method, before: &str| {
            let mut engine = Engine::new(20, 5);
            engine.set_grapheme_width(method);
            engine.write(before.as_bytes());
            engine.write("👩‍🚀".as_bytes());
            engine.terminal().screen().cursor().x
        };
        for reset in ["", "\x1bc"] {
            assert_eq!(columns(GraphemeWidthMethod::Unicode, reset), 2);
            assert_eq!(columns(GraphemeWidthMethod::Legacy, reset), 4);
        }
        // A program can turn it on itself.
        assert_eq!(columns(GraphemeWidthMethod::Legacy, "\x1b[?2027h"), 2);
    }

    #[test]
    fn resize_changes_dims() {
        let mut engine = Engine::new(80, 24);
        engine.resize(100, 30);
        assert_eq!((engine.cols(), engine.rows()), (100, 30));
    }

    #[test]
    fn kitty_images_need_a_cell_size_and_follow_a_resize() {
        let mut engine = Engine::new(20, 5);
        engine.write(b"\x1b_Ga=T,f=24,s=1,v=1,i=1;/wAA\x1b\\");
        assert!(engine.snapshot_window(0).kitty_placements.is_empty());
        engine.set_cell_size(10, 20);
        assert_eq!(engine.snapshot_window(0).kitty_placements.len(), 1);

        engine.resize(40, 10);
        let terminal = engine.terminal();
        assert_eq!((terminal.width_px, terminal.height_px), (400, 200));
        assert_eq!(engine.snapshot_window(0).kitty_placements.len(), 1);
    }

    #[test]
    fn size_reports_use_the_cell_size() {
        let mut engine = Engine::new(20, 5);
        engine.write(b"\x1b[14t\x1b[16t\x1b[18t");
        assert_eq!(engine.take_output(), b"");
        engine.set_cell_size(10, 20);
        engine.write(b"\x1b[14t\x1b[16t\x1b[18t");
        assert_eq!(
            engine.take_output(),
            b"\x1b[4;100;200t\x1b[6;20;10t\x1b[8;5;20t"
        );
        // Mode 2048 reports at once, then on each resize.
        engine.write(b"\x1b[?2048h");
        assert_eq!(engine.take_output(), b"\x1b[48;5;20;100;200t");
        engine.set_cell_size(12, 24);
        engine.resize(20, 5);
        assert_eq!(engine.take_output(), b"\x1b[48;5;20;120;240t");
    }

    #[test]
    fn kitty_animations_play_as_frames_are_drawn() {
        let mut engine = Engine::new(20, 5);
        engine.set_cell_size(10, 20);
        // A red frame, then a blue one, 20 ms each, repeating.
        for command in [
            "a=T,f=24,s=1,v=1,i=1;/wAA",
            "a=f,i=1,f=24,s=1,v=1,z=20;AAD/",
            "a=a,i=1,r=1,z=20,s=3",
        ] {
            engine.write(format!("\x1b_G{command}\x1b\\").as_bytes());
        }
        let mut seen = Vec::new();
        let start = Instant::now();
        while seen.len() < 3 && start.elapsed().as_secs() < 5 {
            let color = engine.snapshot_window_tracking(0).kitty_images[0].rgba[..3].to_vec();
            if seen.last() != Some(&color) {
                seen.push(color);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(seen.len(), 3, "the animation stayed on {seen:?}");
        assert_ne!(seen[0], seen[1]);
        assert_eq!(seen[0], seen[2]);
    }

    #[test]
    fn kitty_images_can_be_png_and_come_from_a_file() {
        use base64::Engine as _;
        let base64 = |data: &[u8]| base64::engine::general_purpose::STANDARD.encode(data);

        let mut png = Vec::new();
        image::RgbaImage::from_pixel(1, 1, image::Rgba([1, 2, 3, 255]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let path = std::env::temp_dir().join(format!("qt-kitty-{}.png", std::process::id()));
        std::fs::write(&path, &png).unwrap();

        // On both screens, because the alternate one is only made when it's first used.
        for screen in ["", "\x1b[?1049h"] {
            let mut engine = Engine::new(20, 5);
            engine.set_cell_size(10, 20);
            engine.write(screen.as_bytes());
            for command in [
                format!("a=T,f=100,i=1;{}", base64(&png)),
                format!(
                    "a=T,f=100,t=f,i=2;{}",
                    base64(path.to_str().unwrap().as_bytes())
                ),
            ] {
                engine.write(format!("\x1b_G{command}\x1b\\").as_bytes());
            }
            assert_eq!(
                String::from_utf8(engine.take_output()).unwrap(),
                "\x1b_Gi=1;OK\x1b\\\x1b_Gi=2;OK\x1b\\"
            );
            let images = engine.snapshot_window(0).kitty_images;
            assert_eq!(images.len(), 2);
            assert!(images.iter().all(|i| i.rgba[..] == [1, 2, 3, 255]));
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn reports_title() {
        let mut engine = Engine::new(80, 24);
        engine.write(b"\x1b]0;hi\x07");
        assert_eq!(engine.title().as_deref(), Some("hi"));
    }

    #[test]
    fn tracks_pwd_via_osc7() {
        let mut engine = Engine::new(80, 24);
        engine.write(b"\x1b]7;file://localhost/Users/me/proj\x1b\\");
        assert_eq!(engine.pwd().as_deref(), Some("/Users/me/proj"));
    }

    #[test]
    fn osc7_path_extraction() {
        let path = |value: &str| pwd_path_from_osc7(value.as_bytes(), b"my host");
        for (value, expected) in [
            ("file:///Users/me", Some("/Users/me")),
            ("file://localhost/Users/me", Some("/Users/me")),
            ("file://my%20host/a/b%20c", Some("/a/b c")),
            (
                "file://localhost/caf%C3%A9/100%25/%23%3f",
                Some("/café/100%/#?"),
            ),
            ("file://localhost/50%/%zz", Some("/50%/%zz")),
            ("file://localhost/a?query", Some("/a")),
            ("kitty-shell-cwd://my host/a b", Some("/a b")),
            // The path isn't encoded, so nothing in it is special.
            ("kitty-shell-cwd://my host/a%20b?c#d", Some("/a%20b?c#d")),
            ("/bare/path", Some("/bare/path")),
            ("file://elsewhere/tmp", None),
            ("kitty-shell-cwd://elsewhere/tmp", None),
            ("https://localhost/tmp", None),
            ("file://localhost", None),
            ("relative", None),
            ("", None),
        ] {
            assert_eq!(path(value).as_deref(), expected, "{value}");
        }
        assert_eq!(pwd_path_from_osc7(b"file://localhost/%ff", b""), None);
    }

    #[test]
    fn pwd_accepts_this_host_and_keeps_the_last_local_directory() {
        let mut engine = Engine::new(80, 24);
        let host = String::from_utf8(local_hostname()).unwrap();
        assert!(!host.is_empty());
        engine.write(format!("\x1b]7;kitty-shell-cwd://{host}/a b\x07").as_bytes());
        assert_eq!(engine.pwd().as_deref(), Some("/a b"));

        // As in an ssh session.
        engine.write(b"\x1b]7;file://elsewhere.example/tmp\x07");
        assert_eq!(engine.pwd().as_deref(), Some("/a b"));

        engine.write(b"\x1b]7;\x07");
        assert_eq!(engine.pwd(), None);
    }

    #[test]
    fn with_colors_seeds_startup_palette_and_default_fg_bg() {
        let mut colors = Colors::default();
        colors.palette.current[1] = qwertty_term_vt::color::Rgb::new(0x11, 0x22, 0x33);
        colors
            .foreground
            .set(qwertty_term_vt::color::Rgb::new(0xaa, 0xbb, 0xcc));
        colors
            .background
            .set(qwertty_term_vt::color::Rgb::new(0x00, 0x11, 0x22));

        let engine = Engine::with_colors(10, 3, colors);
        let window = engine.snapshot_window(0);
        assert_eq!(
            window.palette[1],
            qwertty_term_vt::color::Rgb::new(0x11, 0x22, 0x33)
        );
        assert_eq!(
            window.default_fg,
            Some(qwertty_term_vt::color::Rgb::new(0xaa, 0xbb, 0xcc))
        );
        assert_eq!(
            window.default_bg,
            Some(qwertty_term_vt::color::Rgb::new(0x00, 0x11, 0x22))
        );
    }

    #[test]
    fn set_colors_swaps_palette_live() {
        // The live palette / default bg swap on `set_colors` (the dirty-marking
        // half is covered by `pagelist::tests::mark_all_dirty_is_the_inverse_of_clear_dirty`).
        let mut engine = Engine::new(10, 3);
        let mut colors = Colors::default();
        colors.palette.current[1] = qwertty_term_vt::color::Rgb::new(0x44, 0x55, 0x66);
        colors
            .background
            .set(qwertty_term_vt::color::Rgb::new(0x77, 0x88, 0x99));
        engine.set_colors(colors);

        let window = engine.snapshot_window(0);
        assert_eq!(
            window.palette[1],
            qwertty_term_vt::color::Rgb::new(0x44, 0x55, 0x66)
        );
        assert_eq!(
            window.default_bg,
            Some(qwertty_term_vt::color::Rgb::new(0x77, 0x88, 0x99))
        );
    }

    #[test]
    fn pin_at_out_of_grid_returns_none() {
        let engine = Engine::new(10, 3);
        assert!(engine.pin_at(10, 0).is_none());
        assert!(engine.pin_at(0, 3).is_none());
        assert!(engine.pin_at(9, 2).is_some());
    }

    #[test]
    fn select_and_selection_string_round_trip_single_row() {
        let mut engine = Engine::new(20, 3);
        engine.write(b"hello world");
        let start = engine.pin_at(0, 0).unwrap();
        let end = engine.pin_at(4, 0).unwrap();
        engine.select(start, end, false);
        assert_eq!(engine.selection_string().as_deref(), Some("hello"));
    }

    #[test]
    fn selection_string_opt_controls_trailing_space_trim() {
        // A selection over "abc" plus trailing blanks: trim=true drops the
        // trailing spaces (clipboard-trim-trailing-spaces), trim=false keeps
        // them.
        let mut engine = Engine::new(10, 3);
        // Explicit trailing space characters (written cells), not blank
        // unwritten cells (which produce nothing either way).
        engine.write(b"abc   ");
        let start = engine.pin_at(0, 0).unwrap();
        let end = engine.pin_at(5, 0).unwrap();
        engine.select(start, end, false);
        assert_eq!(engine.selection_string_opt(true).as_deref(), Some("abc"));
        assert_eq!(
            engine.selection_string_opt(false).as_deref(),
            Some("abc   ")
        );
    }

    #[test]
    fn select_handles_backwards_drag() {
        // A drag from a later cell back to an earlier one (end before start in
        // press order) must still produce the same forward-ordered text —
        // `Screen::selection_string` orders the selection itself.
        let mut engine = Engine::new(20, 3);
        engine.write(b"hello world");
        let anchor = engine.pin_at(4, 0).unwrap();
        let active = engine.pin_at(0, 0).unwrap();
        engine.select(anchor, active, false);
        assert_eq!(engine.selection_string().as_deref(), Some("hello"));
    }

    #[test]
    fn select_spans_multiple_rows() {
        let mut engine = Engine::new(5, 3);
        engine.write(b"abcde\r\nfghij");
        let start = engine.pin_at(0, 0).unwrap();
        let end = engine.pin_at(4, 1).unwrap();
        engine.select(start, end, false);
        assert_eq!(engine.selection_string().as_deref(), Some("abcde\nfghij"));
    }

    #[test]
    fn clear_selection_removes_it() {
        let mut engine = Engine::new(10, 3);
        engine.write(b"hello");
        let start = engine.pin_at(0, 0).unwrap();
        let end = engine.pin_at(4, 0).unwrap();
        engine.select(start, end, false);
        assert!(engine.selection().is_some());
        engine.clear_selection();
        assert!(engine.selection().is_none());
        assert!(engine.selection_string().is_none());
    }

    /// Every match of a finished search, from the top.
    fn search_all(engine: &mut Engine, needle: &str) -> Vec<ScreenRange> {
        engine.search_start(needle.as_bytes());
        while engine.search_step(Duration::ZERO).running {}
        engine.search_visible(0, usize::MAX).0
    }

    #[test]
    fn a_search_finds_every_match_from_the_top() {
        let mut engine = Engine::new(20, 5);
        engine.write(b"the quick fox\r\nlazy dog\r\nFOX again\r\n");
        let places = |found: Vec<ScreenRange>| -> Vec<_> {
            found.iter().map(|m| (m.top_left, m.bottom_right)).collect()
        };
        let found = search_all(&mut engine, "fox");
        assert_eq!(places(found), [((10, 0), (12, 0)), ((0, 2), (2, 2))]);
        assert!(search_all(&mut engine, "").is_empty());
        assert!(search_all(&mut engine, "cat").is_empty());
    }

    #[test]
    fn a_search_runs_in_steps_and_reaches_the_top() {
        let mut engine = history(2000);
        let revision = engine.frame_revision();
        engine.search_start(b"line");
        let mut last = engine.search_step(Duration::ZERO);
        let mut steps = 1;
        while last.running {
            let next = engine.search_step(Duration::ZERO);
            assert!(next.count >= last.count);
            (last, steps) = (next, steps + 1);
        }
        assert!(steps > 5, "{steps} steps");
        assert_eq!((last.count, last.current), (2000, None));
        // Another needle starts over.
        engine.search_start(b"line 1234");
        assert!(engine.search_step(Duration::ZERO).running);
        assert_eq!(search_all(&mut engine, "line 1234").len(), 1);
        assert_eq!(
            engine.frame_revision(),
            revision,
            "searching changes nothing"
        );
    }

    #[test]
    fn going_through_matches_counts_from_the_top_and_wraps() {
        let mut engine = history(1000);
        assert_eq!(search_all(&mut engine, "line 99").len(), 11);
        let mut go = |forward| {
            let row = engine.search_select(forward).unwrap().top_left.1;
            (row, engine.search_step(Duration::ZERO).current.unwrap())
        };
        assert_eq!(go(true), (99, 0));
        assert_eq!(go(true), (990, 1));
        assert_eq!(go(false), (99, 0));
        assert_eq!(go(false), (999, 10));
        assert_eq!(go(true), (99, 0));
    }

    #[test]
    fn only_visible_matches_are_returned() {
        let mut engine = history(1000);
        search_all(&mut engine, "line");
        engine.search_select(true);
        engine.search_select(true);
        let rows = |(found, current): (Vec<ScreenRange>, _)| {
            let rows: Vec<_> = found.iter().map(|m| m.top_left.1).collect();
            (rows, current)
        };
        assert_eq!(rows(engine.search_visible(0, 3)), (vec![0, 1, 2], Some(1)));
        assert_eq!(rows(engine.search_visible(1, 2)), (vec![1, 2], Some(0)));
        assert_eq!(rows(engine.search_visible(500, 2)), (vec![500, 501], None));
        assert_eq!(rows(engine.search_visible(5000, 2)), (vec![], None));

        // A match that wraps counts for both of its rows.
        let mut engine = Engine::new(10, 5);
        engine.write(b"xxxxxxxneedle");
        search_all(&mut engine, "needle");
        for top in 0..2 {
            assert_eq!(rows(engine.search_visible(top, 1)).0, [0]);
        }
    }

    /// The results stay right while output arrives, also when it removes the oldest lines.
    #[test]
    fn a_search_follows_the_output() {
        let mut engine = limited_history(1000, 1_000_000);
        engine.search_start(b"line");
        engine.search_step(Duration::ZERO);
        for i in 1000..6000 {
            engine.write(format!("line {i}\r\n").as_bytes());
            if i % 50 == 0 {
                engine.search_step(Duration::from_micros(200));
            }
        }
        while engine.search_step(Duration::ZERO).running {}
        let rows = engine.scrollback_len() + 24;
        let text = engine.scrollback_string();
        assert!(!text.contains("line 1\n"), "nothing was removed");
        let (found, _) = engine.search_visible(0, rows);
        let expected: Vec<_> = text.lines().enumerate().map(|(row, _)| row).collect();
        let found: Vec<_> = found.iter().map(|m| m.top_left.1).collect();
        assert_eq!(found.len(), text.matches("line").count());
        assert_eq!(found, expected[..found.len()]);

        // The current match stays on its text.
        engine.search_select(false);
        let before = engine.search_step(Duration::ZERO).current.unwrap();
        engine.write(b"line\r\nline\r\n");
        let after = engine.search_step(Duration::from_secs(1));
        assert_eq!(after.current, Some(before));
        assert_eq!(after.count, before + 3);
    }

    #[test]
    fn a_search_leaves_the_scrollback_compressed() {
        let mut engine = history(5000);
        while engine.compress_scrollback() {}
        let resident = |engine: &Engine| {
            let pages = engine.terminal().screen().pages();
            pages.memory_usage().resident_bytes
        };
        let before = resident(&engine);
        assert_eq!(search_all(&mut engine, "line").len(), 5000);
        assert_eq!(engine.search_select(true).unwrap().top_left.1, 0);
        assert_eq!(engine.search_visible(100, 1).0.len(), 1);
        assert_eq!(resident(&engine), before);
    }

    #[test]
    fn scrollback_string_includes_history_beyond_the_viewport() {
        // A 3-row viewport pushes the top line into scrollback; `scrollback_string`
        // (Tag::Screen) must include it, unlike `screen_dump` (viewport only).
        let mut engine = Engine::new(20, 3);
        engine.write(b"MARKER-top\r\n");
        for _ in 0..20 {
            engine.write(b"filler\r\n");
        }
        engine.write(b"MARKER-bot\r\n");

        let full = engine.scrollback_string();
        assert!(
            full.contains("MARKER-top"),
            "scrollback missing top: {full:?}"
        );
        assert!(full.contains("MARKER-bot"), "scrollback missing bottom");
        // The viewport dump only has the last few rows, not the scrolled-off top.
        assert!(!engine.screen_dump().contains("MARKER-top"));
    }

    // ---- selection-gesture accessors (absolute-screen space) ------------

    /// Boundary set for the tests: the ported upstream default.
    const BOUNDARY: &[u32] = &qwertty_term_vt::screen::DEFAULT_WORD_BOUNDARIES;

    /// History, then a screen with two lines of text and the cursor below them.
    fn with_history() -> Engine {
        let mut e = Engine::new(10, 4);
        e.write(b"1\r\n2\r\n3\r\n4\r\n5\r\n");
        assert_eq!(e.scrollback_len(), 2);
        e
    }

    #[test]
    fn clear_screen_keeps_only_the_cursor_line() {
        let mut e = with_history();
        e.write(b"last");
        assert!(e.select_all());
        assert_eq!(e.clear_screen(), Some(false));
        assert_eq!(e.scrollback_len(), 0);
        assert_eq!(e.plain_string().trim_end(), "last");
        assert!(e.selection().is_none());
    }

    #[test]
    fn clear_screen_at_a_prompt_clears_everything() {
        let mut e = with_history();
        e.write(b"\x1b]133;A\x07$ \x1b]133;B\x07");
        assert_eq!(e.clear_screen(), Some(true));
        assert_eq!(e.scrollback_len(), 0);
        assert_eq!(e.plain_string().trim_end(), "");
    }

    #[test]
    fn clear_screen_leaves_the_alternate_screen_alone() {
        let mut e = with_history();
        e.write(b"\x1b[?1049hvim");
        assert_eq!(e.clear_screen(), None);
        assert!(e.plain_string().contains("vim"));
    }

    #[test]
    fn select_all_includes_the_history() {
        let mut e = Engine::new(10, 4);
        assert!(!e.select_all());
        e = with_history();
        assert!(e.select_all());
        assert_eq!(e.selection_string().unwrap(), "1\n2\n3\n4\n5");
    }

    #[test]
    fn adjust_selection_moves_its_end() {
        let mut e = with_history();
        assert_eq!(e.adjust_selection(Adjustment::Down), None);
        assert!(e.select_screen_points((0, 1), (0, 1), false));
        assert_eq!(e.adjust_selection(Adjustment::Down), Some(2));
        assert_eq!(e.selection_string().unwrap(), "2\n3");
        assert_eq!(e.adjust_selection(Adjustment::Home), Some(0));
        assert_eq!(e.selection_string().unwrap(), "1\n2");
    }

    #[test]
    fn prompt_offset_finds_the_prompts_around_the_view() {
        let mut e = Engine::new(10, 3);
        for _ in 0..3 {
            e.write(b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\r\n\x1b]133;C\x07out\r\nout\r\n");
        }
        // Prompts are on rows 0, 3 and 6 of 10, and the last three rows are the screen.
        assert_eq!(e.scrollback_len(), 7);
        assert_eq!(e.prompt_offset(0, -1), 1);
        assert_eq!(e.prompt_offset(1, -1), 4);
        assert_eq!(e.prompt_offset(0, -3), 7);
        assert_eq!(e.prompt_offset(7, -1), 7);
        assert_eq!(e.prompt_offset(7, 1), 4);
        // The terminal's own view hasn't moved.
        let top = e.pin_at(0, 0).unwrap();
        assert_eq!(e.screen_range(top, top, false).unwrap().top_left.1, 7);
    }

    #[test]
    fn window_to_screen_point_maps_offsets() {
        let mut engine = Engine::new(5, 3);
        // 5 lines → total 5 rows, scrollback_len 2.
        engine.write(b"aaa\r\nbbb\r\nccc\r\nddd\r\neee");
        assert_eq!(engine.scrollback_len(), 2);
        // Offset 0: the visible window is rows ccc/ddd/eee (screen rows 2..4).
        assert_eq!(engine.window_to_screen_point(0, 0, 0), Some((0, 2)));
        assert_eq!(engine.window_to_screen_point(4, 2, 0), Some((4, 4)));
        // Offset 2 (top of history): visible aaa/bbb/ccc (screen rows 0..2).
        assert_eq!(engine.window_to_screen_point(0, 0, 2), Some((0, 0)));
        assert_eq!(engine.window_to_screen_point(0, 2, 2), Some((0, 2)));
        // Offset beyond history clamps (same as the snapshot).
        assert_eq!(engine.window_to_screen_point(0, 0, 99), Some((0, 0)));
        // Out of grid → None.
        assert_eq!(engine.window_to_screen_point(5, 0, 0), None);
        assert_eq!(engine.window_to_screen_point(0, 3, 0), None);
    }

    #[test]
    fn select_screen_points_round_trips_when_scrolled() {
        let mut engine = Engine::new(5, 3);
        engine.write(b"aaa\r\nbbb\r\nccc\r\nddd\r\neee");
        // Scrolled to the top (offset 2), select the visible top row ("aaa"):
        // window (0,0)..(2,0) maps to screen (0,0)..(2,0).
        let a = engine.window_to_screen_point(0, 0, 2).unwrap();
        let b = engine.window_to_screen_point(2, 0, 2).unwrap();
        assert!(engine.select_screen_points(a, b, false));
        assert_eq!(engine.selection_string().as_deref(), Some("aaa"));
    }

    #[test]
    fn select_word_bounds_finds_word_and_rejects_empty() {
        let mut engine = Engine::new(20, 3);
        engine.write(b"hello beta-gamma");
        // Word under (7,0): "beta-gamma" — '-' is not a boundary codepoint.
        assert_eq!(
            engine.select_word_bounds(7, 0, BOUNDARY),
            Some(((6, 0), (15, 0)))
        );
        // Unwritten cell → None.
        assert_eq!(engine.select_word_bounds(19, 2, BOUNDARY), None);
    }

    #[test]
    fn select_line_bounds_trims_and_falls_back() {
        let mut engine = Engine::new(20, 3);
        engine.write(b"  hi there  \r\n");
        // Trimmed: leading/trailing whitespace dropped.
        assert_eq!(
            engine.select_line_bounds(5, 0, true),
            Some(((2, 0), (9, 0)))
        );
        // A blank line has no trimmed selection…
        assert_eq!(engine.select_line_bounds(0, 1, true), None);
        // …but the untrimmed fallback selects it.
        assert!(engine.select_line_bounds(0, 1, false).is_some());
    }

    #[test]
    fn select_word_between_bounds_walks_toward_target() {
        let mut engine = Engine::new(10, 3);
        engine.write(b"ABC  DEF");
        // From the unwritten cell (9,0) toward (0,0): nearest word is "DEF".
        assert_eq!(
            engine.select_word_between_bounds((9, 0), (0, 0), BOUNDARY),
            Some(((5, 0), (7, 0)))
        );
    }

    #[test]
    fn screen_range_resolves_ordered_bounds() {
        let mut engine = Engine::new(10, 3);
        engine.write(b"hello");
        let start = engine.pin_at(4, 0).unwrap();
        let end = engine.pin_at(0, 0).unwrap();
        engine.select(start, end, false);
        let (s, e, rect) = engine.selection().unwrap();
        let range = engine.screen_range(s, e, rect).unwrap();
        // Backwards drag (4 -> 0): the range is still reported top-left to
        // bottom-right.
        assert_eq!(range.top_left, (0, 0));
        assert_eq!(range.bottom_right, (4, 0));
    }

    #[test]
    fn xtgettcap_preserves_app_identity() {
        let mut engine = Engine::new(80, 24);
        engine.write(b"\x1bP+q544E\x1b\\");
        assert_eq!(
            engine.take_output(),
            b"\x1bP1+r544E=717765727474792D7465726D\x1b\\"
        );
    }

    #[test]
    fn set_title_reporting_gates_csi_21t() {
        let mut engine = Engine::new(80, 24);
        engine.write(b"\x1b]2;hi\x07\x1b[21t");
        assert!(engine.take_output().is_empty());

        engine.set_title_reporting(true);
        engine.write(b"\x1b[21t");
        assert_eq!(engine.take_output(), b"\x1b]lhi\x1b\\");

        engine.set_title_reporting(false);
        engine.write(b"\x1b[21t");
        assert!(engine.take_output().is_empty());
    }

    #[test]
    fn set_enquiry_response_answers_enq() {
        let mut engine = Engine::new(80, 24);
        // Default empty → ENQ (0x05) produces no reply.
        engine.write(b"\x05");
        assert!(engine.take_output().is_empty());
        engine.set_enquiry_response(b"PONG");
        engine.write(b"\x05");
        assert_eq!(engine.take_output(), b"PONG");
    }

    #[test]
    fn set_osc_color_report_format_controls_reply() {
        use qwertty_term_vt::stream::OscColorReportFormat;
        // Query palette index 1 (always resolvable). `none` suppresses the reply.
        let mut engine = Engine::new(80, 24);
        engine.set_osc_color_report_format(OscColorReportFormat::None);
        engine.write(b"\x1b]4;1;?\x07");
        assert!(engine.take_output().is_empty());
        // 8-bit replies with unscaled `rgb:rr/gg/bb` (two hex digits per channel).
        engine.set_osc_color_report_format(OscColorReportFormat::Bit8);
        engine.write(b"\x1b]4;1;?\x07");
        let reply8 = engine.take_output();
        let text8 = String::from_utf8_lossy(&reply8);
        assert!(
            text8.contains("rgb:"),
            "expected an rgb: reply, got {text8:?}"
        );
        let first8 = text8
            .split("rgb:")
            .nth(1)
            .unwrap_or("")
            .split('/')
            .next()
            .unwrap_or("");
        assert_eq!(
            first8.len(),
            2,
            "8-bit channel should be 2 hex digits: {text8:?}"
        );
        // 16-bit replies with scaled channels (four hex digits per channel).
        engine.set_osc_color_report_format(OscColorReportFormat::Bit16);
        engine.write(b"\x1b]4;1;?\x07");
        let reply16 = engine.take_output();
        let text16 = String::from_utf8_lossy(&reply16);
        let first16 = text16
            .split("rgb:")
            .nth(1)
            .unwrap_or("")
            .split('/')
            .next()
            .unwrap_or("");
        assert_eq!(
            first16.len(),
            4,
            "16-bit channel should be 4 hex digits: {text16:?}"
        );
    }

    #[test]
    fn set_kitty_graphics_size_limit_zero_disables_images() {
        // A zero storage limit disables the image protocol (upstream
        // `image-storage-limit = 0`): the storage reports `enabled() == false`
        // and a transmit stores nothing.
        let mut engine = Engine::new(80, 24);
        engine.set_kitty_graphics_size_limit(0);
        assert!(
            !engine
                .stream
                .handler
                .terminal
                .screen()
                .kitty_images
                .enabled()
        );
        // Minimal RGB 1x1 transmit-and-display (a=T), base64 of 3 bytes.
        engine.write(b"\x1b_Ga=T,f=24,s=1,v=1;AAAA\x1b\\");
        assert!(
            engine
                .stream
                .handler
                .terminal
                .screen()
                .kitty_images
                .images
                .is_empty(),
            "a zero storage limit should reject the transmit"
        );
        // A generous limit re-enables the protocol.
        engine.set_kitty_graphics_size_limit(320 * 1000 * 1000);
        assert!(
            engine
                .stream
                .handler
                .terminal
                .screen()
                .kitty_images
                .enabled()
        );
    }

    #[test]
    fn with_options_sets_scrollback_limit() {
        // A tiny limit prunes history fast, an ample one retains it.
        let limits = |bytes, lines| ScrollbackLimits { bytes, lines };
        let write_rows = |engine: &mut Engine| {
            for i in 0..5000 {
                engine.write(format!("line{i}\r\n").as_bytes());
            }
        };
        let mut small = Engine::with_options(20, 3, Colors::default(), limits(Some(0), None));
        write_rows(&mut small);
        let mut ample =
            Engine::with_options(20, 3, Colors::default(), limits(Some(10_000_000), None));
        write_rows(&mut ample);
        assert!(
            ample.scrollback_len() > small.scrollback_len(),
            "ample scrollback ({}) should retain more history than none ({})",
            ample.scrollback_len(),
            small.scrollback_len()
        );
        assert_eq!(small.scrollback_len(), 0, "zero limit keeps no scrollback");

        let mut few_lines = Engine::with_options(20, 3, Colors::default(), limits(None, Some(10)));
        write_rows(&mut few_lines);
        // Only whole pages are dropped, so more than ten lines stay.
        assert!((10..ample.scrollback_len()).contains(&few_lines.scrollback_len()));
    }

    #[test]
    fn take_tmux_notifications_drains_control_mode_seam() {
        use qwertty_term_vt::tmux::Notification;
        let mut engine = Engine::new(80, 24);
        // No control mode entered yet.
        assert!(engine.take_tmux_notifications().is_empty());
        // `ESC P 1000 p` enters control mode; a `%output %1 hi` line; ST exits.
        engine.write(b"\x1bP1000p%output %1 hi\n\x1b\\");
        assert_eq!(
            engine.take_tmux_notifications(),
            vec![
                Notification::Enter,
                Notification::Output {
                    pane_id: 1,
                    data: b"hi".to_vec(),
                },
                Notification::Exit,
            ]
        );
        // Drained.
        assert!(engine.take_tmux_notifications().is_empty());
    }

    #[test]
    fn keyboard_disabled_tracks_kam_mode() {
        // ANSI mode 2 (KAM) → `disable_keyboard`. `CSI 2 h` sets, `CSI 2 l` clears.
        let mut engine = Engine::new(80, 24);
        assert!(!engine.keyboard_disabled());
        engine.write(b"\x1b[2h");
        assert!(engine.keyboard_disabled());
        engine.write(b"\x1b[2l");
        assert!(!engine.keyboard_disabled());
    }
}
